//! Linux display-idle inhibition for `Power:KeepAwake`.
//!
//! `systemd-inhibit --what=idle` alone only blocks systemd-logind's `IdleAction`; desktop shells
//! such as GNOME (`gnome-shell` / `gsd-power` on Wayland and X11) and KDE PowerDevil track idle
//! independently and still blank the display unless a desktop session inhibitor is held.
//!
//! Runs on one lazily spawned `async-io` worker thread so D-Bus I/O never blocks the UI thread,
//! coalesces bursty toggles, and acquires the first available backend:
//! 1. `org.gnome.SessionManager.Inhibit(app, 0, reason, INHIBIT_IDLE)` (GNOME Wayland/X11, etc.)
//! 2. `org.freedesktop.ScreenSaver.Inhibit(app, reason)` at `/org/freedesktop/ScreenSaver` or
//!    legacy `/ScreenSaver` (KDE Plasma Wayland/X11, Xfce, LXQt, MATE, Cinnamon)
//! 3. `org.freedesktop.portal.Inhibit.Inhibit("", INHIBIT_IDLE, { handle_token, reason })`
//!    (cross-desktop XDG portal, including Flatpak/sandboxed sessions)
//! 4. `org.freedesktop.login1.Manager.Inhibit("idle", app, reason, "block")` over system D-Bus
//!    (holds the returned fd directly with zero child processes; closes automatically on exit)
//! 5. Supervised `systemd-inhibit --what=idle ... sleep infinity` subprocess as final fallback.
//!
//! Every D-Bus inhibitor releases cleanly via `Uninhibit` / `UnInhibit` / `Request.Close` / fd
//! drop when keep-awake turns off, and the bus / kernel releases it automatically if the app
//! exits or crashes.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_channel::{Receiver, Sender, unbounded};
use futures_lite::{FutureExt, StreamExt};
use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

const APP_NAME: &str = "OpenCode";

const GNOME_DEST: &str = "org.gnome.SessionManager";
const GNOME_PATH: &str = "/org/gnome/SessionManager";
const GNOME_IFACE: &str = "org.gnome.SessionManager";

const SCREENSAVER_DEST: &str = "org.freedesktop.ScreenSaver";
const SCREENSAVER_PRIMARY_PATH: &str = "/org/freedesktop/ScreenSaver";
const SCREENSAVER_FALLBACK_PATH: &str = "/ScreenSaver";
const SCREENSAVER_IFACE: &str = "org.freedesktop.ScreenSaver";

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INHIBIT_IFACE: &str = "org.freedesktop.portal.Inhibit";
const PORTAL_REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

const LOGIN1_DEST: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";

/// Bit 3 (`8`) in both `org.gnome.SessionManager.Inhibit` (`GSM_INHIBITOR_FLAG_IDLE`) and
/// `org.freedesktop.portal.Inhibit.Inhibit` (`INHIBIT_IDLE`): prevents the session from being
/// marked idle (stopping display blanking and idle-triggered suspend).
const INHIBIT_IDLE: u32 = 8;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const PORTAL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);

enum Cmd {
    Hold { reason: String },
    Release,
}

/// Active Linux idle inhibitor owned by the background worker while keep-awake is held.
enum ActiveHold {
    GnomeSession { conn: Connection, cookie: u32 },
    ScreenSaver { conn: Connection, path: &'static str, cookie: u32 },
    Portal { conn: Connection, handle: OwnedObjectPath },
    Logind(OwnedFd),
    Systemd(crate::process::Control),
}

/// Explicit state of the background Linux idle-inhibitor worker.
enum WorkerState {
    Idle,
    Held(ActiveHold),
}

static WORKER: OnceLock<Option<Sender<Cmd>>> = OnceLock::new();
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn sender() -> Option<&'static Sender<Cmd>> {
    WORKER
        .get_or_init(|| {
            let (tx, rx) = unbounded::<Cmd>();
            std::thread::Builder::new()
                .name("plugin-power-inhibit".into())
                .spawn(move || async_io::block_on(run_worker(rx)))
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

pub(super) fn hold(on: bool, reason: &str) {
    let Some(tx) = sender() else { return };
    let cmd = if on { Cmd::Hold { reason: reason.to_owned() } } else { Cmd::Release };
    tx.try_send(cmd).ok();
}

async fn timeout<T>(limit: Duration, future: impl Future<Output = T>) -> Option<T> {
    async { Some(future.await) }
        .or(async {
            async_io::Timer::after(limit).await;
            None
        })
        .await
}

fn next_portal_token() -> String {
    let n = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    format!("opencode_inhibit_{n}")
}

fn portal_request_path(unique_name: &str, token: &str) -> Option<String> {
    let sender = unique_name.trim_start_matches(':');
    if sender.is_empty() || token.is_empty() {
        return None;
    }
    let sender = sender.replace('.', "_");
    if !sender.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some(format!("{PORTAL_PATH}/request/{sender}/{token}"))
}

async fn ensure_session(session: &mut Option<Connection>) -> Option<Connection> {
    if let Some(conn) = session.as_ref() {
        return Some(conn.clone());
    }
    let conn = timeout(RPC_TIMEOUT, Connection::session()).await?.ok()?;
    *session = Some(conn.clone());
    Some(conn)
}

async fn try_gnome_session(conn: &Connection, reason: &str) -> Option<ActiveHold> {
    let proxy = timeout(RPC_TIMEOUT, Proxy::new(conn, GNOME_DEST, GNOME_PATH, GNOME_IFACE))
        .await?
        .ok()?;
    let cookie = timeout(
        RPC_TIMEOUT,
        proxy.call::<_, _, u32>("Inhibit", &(APP_NAME, 0u32, reason, INHIBIT_IDLE)),
    )
    .await?
    .ok()?;
    Some(ActiveHold::GnomeSession { conn: conn.clone(), cookie })
}

async fn try_screensaver(conn: &Connection, reason: &str) -> Option<ActiveHold> {
    for path in [SCREENSAVER_PRIMARY_PATH, SCREENSAVER_FALLBACK_PATH] {
        let proxy = match timeout(
            RPC_TIMEOUT,
            Proxy::new(conn, SCREENSAVER_DEST, path, SCREENSAVER_IFACE),
        )
        .await
        {
            Some(Ok(proxy)) => proxy,
            Some(Err(_)) => continue,
            None => break,
        };
        match timeout(RPC_TIMEOUT, proxy.call::<_, _, u32>("Inhibit", &(APP_NAME, reason))).await {
            Some(Ok(cookie)) => {
                return Some(ActiveHold::ScreenSaver { conn: conn.clone(), path, cookie });
            }
            Some(Err(_)) => continue,
            None => break,
        }
    }
    None
}

async fn close_portal(conn: &Connection, handle: &OwnedObjectPath) {
    if let Some(Ok(proxy)) = timeout(
        RPC_TIMEOUT,
        Proxy::new(conn, PORTAL_DEST, handle.as_str().to_owned(), PORTAL_REQUEST_IFACE),
    )
    .await
        && let Some(res) = timeout(RPC_TIMEOUT, proxy.call::<_, _, ()>("Close", &())).await
    {
        res.ok();
    }
}

async fn try_portal(conn: &Connection, reason: &str) -> Option<ActiveHold> {
    let unique = conn.unique_name()?;
    let token = next_portal_token();
    let predicted = portal_request_path(unique.as_str(), &token)?;

    let inhibit = timeout(
        RPC_TIMEOUT,
        Proxy::new(conn, PORTAL_DEST, PORTAL_PATH, PORTAL_INHIBIT_IFACE),
    )
    .await?
    .ok()?;

    let request = timeout(
        RPC_TIMEOUT,
        Proxy::new(conn, PORTAL_DEST, predicted.clone(), PORTAL_REQUEST_IFACE),
    )
    .await?
    .ok()?;
    // Subscribe before calling `Inhibit` so a fast `Response` signal is never missed.
    let mut responses = timeout(RPC_TIMEOUT, request.receive_signal("Response"))
        .await?
        .ok()?;

    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("reason", Value::from(reason));

    let handle = timeout(
        RPC_TIMEOUT,
        inhibit.call::<_, _, OwnedObjectPath>("Inhibit", &("", INHIBIT_IDLE, options)),
    )
    .await?
    .ok()?;

    if handle.as_str() != predicted {
        let actual = timeout(
            RPC_TIMEOUT,
            Proxy::new(conn, PORTAL_DEST, handle.as_str().to_owned(), PORTAL_REQUEST_IFACE),
        )
        .await?
        .ok()?;
        responses = timeout(RPC_TIMEOUT, actual.receive_signal("Response"))
            .await?
            .ok()?;
    }

    match timeout(PORTAL_RESPONSE_TIMEOUT, responses.next()).await {
        Some(Some(message)) => match message.body().deserialize::<(u32, HashMap<String, OwnedValue>)>() {
            Ok((0, _)) => Some(ActiveHold::Portal { conn: conn.clone(), handle }),
            // Non-zero response (1 = cancelled, 2 = failed, e.g. portal backend without a
            // desktop session manager): release handle best-effort and fall through.
            Ok(_) | Err(_) => {
                close_portal(conn, &handle).await;
                None
            }
        },
        Some(None) => None,
        // Older portal backends keep the inhibit open on `handle` without emitting `Response`.
        None => Some(ActiveHold::Portal { conn: conn.clone(), handle }),
    }
}

async fn try_logind(reason: &str) -> Option<ActiveHold> {
    let conn = timeout(RPC_TIMEOUT, Connection::system()).await?.ok()?;
    let proxy = timeout(
        RPC_TIMEOUT,
        Proxy::new(&conn, LOGIN1_DEST, LOGIN1_PATH, LOGIN1_MANAGER_IFACE),
    )
    .await?
    .ok()?;
    let fd = timeout(
        RPC_TIMEOUT,
        proxy.call::<_, _, OwnedFd>("Inhibit", &("idle", APP_NAME, reason, "block")),
    )
    .await?
    .ok()?;
    Some(ActiveHold::Logind(fd))
}

fn spawn_systemd_inhibit(reason: &str) -> crate::process::Control {
    let spec = crate::process::Spec {
        program: "systemd-inhibit".into(),
        args: vec![
            "--what=idle".into(),
            format!("--who={APP_NAME}"),
            format!("--why={reason}"),
            "sleep".into(),
            "infinity".into(),
        ],
        env: Vec::new(),
        cwd: String::new(),
        stdin: Vec::new(),
        keep_stdin: false,
        timeout: None,
        encoding: None,
        stderr_file: false,
        detached: false,
        capture_output: false,
    };
    crate::process::launch(spec, |_| {})
}

async fn acquire(session: &mut Option<Connection>, reason: &str) -> ActiveHold {
    if let Some(conn) = ensure_session(session).await {
        if let Some(hold) = try_gnome_session(&conn, reason).await {
            return hold;
        }
        if let Some(hold) = try_screensaver(&conn, reason).await {
            return hold;
        }
        if let Some(hold) = try_portal(&conn, reason).await {
            return hold;
        }
        // Drop a potentially stale session bus connection so a future Hold retries fresh.
        *session = None;
    }
    if let Some(hold) = try_logind(reason).await {
        return hold;
    }
    ActiveHold::Systemd(spawn_systemd_inhibit(reason))
}

async fn release(hold: ActiveHold) {
    match hold {
        ActiveHold::GnomeSession { conn, cookie } => {
            if let Some(Ok(proxy)) =
                timeout(RPC_TIMEOUT, Proxy::new(&conn, GNOME_DEST, GNOME_PATH, GNOME_IFACE)).await
                && let Some(res) =
                    timeout(RPC_TIMEOUT, proxy.call::<_, _, ()>("Uninhibit", &(cookie,))).await
            {
                res.ok();
            }
        }
        ActiveHold::ScreenSaver { conn, path, cookie } => {
            if let Some(Ok(proxy)) =
                timeout(RPC_TIMEOUT, Proxy::new(&conn, SCREENSAVER_DEST, path, SCREENSAVER_IFACE))
                    .await
                && let Some(res) =
                    timeout(RPC_TIMEOUT, proxy.call::<_, _, ()>("UnInhibit", &(cookie,))).await
            {
                res.ok();
            }
        }
        ActiveHold::Portal { conn, handle } => {
            close_portal(&conn, &handle).await;
        }
        ActiveHold::Logind(fd) => {
            drop(fd);
        }
        ActiveHold::Systemd(control) => {
            control.kill();
        }
    }
}

async fn run_worker(rx: Receiver<Cmd>) {
    let mut state = WorkerState::Idle;
    let mut session: Option<Connection> = None;

    while let Ok(mut cmd) = rx.recv().await {
        while let Ok(newer) = rx.try_recv() {
            cmd = newer;
        }
        loop {
            match (std::mem::replace(&mut state, WorkerState::Idle), cmd) {
                (WorkerState::Idle, Cmd::Hold { reason }) => {
                    state = WorkerState::Held(acquire(&mut session, &reason).await);
                }
                (WorkerState::Held(hold), Cmd::Hold { .. }) => {
                    state = WorkerState::Held(hold);
                }
                (WorkerState::Held(hold), Cmd::Release) => {
                    release(hold).await;
                    state = WorkerState::Idle;
                }
                (WorkerState::Idle, Cmd::Release) => {
                    state = WorkerState::Idle;
                }
            }
            // Reconcile any commands queued while an acquire/release D-Bus RPC was in flight.
            let mut next = None;
            while let Ok(newer) = rx.try_recv() {
                next = Some(newer);
            }
            match next {
                Some(newer) => cmd = newer,
                None => break,
            }
        }
    }

    if let WorkerState::Held(hold) = state {
        release(hold).await;
    }
}
