//! Process-wide `browse` hub: owns the single outbound `/in-app` WebSocket connection (shared
//! across all Desktop windows so two windows never `4001 CLOSE_REPLACED` each other), the single
//! discovery/install state machine, and the shared remote-server `client-mcp` bridges.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::client_mcp::{RawDialOutcome, RawWsEvent, RawWsSender, dial_loopback_ws};
use rune::Waker;
use rune::time::Instant;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};

use super::install::{
    InstallEffect, InstallEvent, InstallState, register_fresh_install, run_silent_install,
    step_install,
};
use super::paths::{discover_binary, ensure_relay_running, read_relay_token, resolve_relay_port};
use super::remote_mcp::{FolderKey, RemoteMcpBridge, normalize_folder_key, reconcile_bridges};
use super::sessions::SessionSyncTracker;

const IN_APP_PATH: &str = "/in-app";
const PROTOCOL_VERSION: u64 = 3;
const DRIVER_VERSION: u64 = 1;
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const OUTBOUND_QUEUE_CAP: usize = 2_048;
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
const BACKOFF_MIN: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
const UNSUPPORTED_BACKOFF: Duration = Duration::from_secs(60);
const MAX_VERSION_LEN: usize = 128;

pub const CLOSE_REPLACED: u16 = 4001;
pub const CLOSE_INCOMPATIBLE: u16 = 4003;
pub const CLOSE_USER_DISCONNECT: u16 = 4007;

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);
static GLOBAL_HUB: OnceLock<Arc<BrowseHub>> = OnceLock::new();
/// Lock-free process-wide count of tabs currently owned by the `/in-app` bridge.
static OWNED_TAB_COUNT: AtomicUsize = AtomicUsize::new(0);

pub fn alloc_window_id() -> u64 {
    NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed)
}

pub fn global_hub() -> &'static Arc<BrowseHub> {
    GLOBAL_HUB.get_or_init(|| Arc::new(BrowseHub::new()))
}

/// Lock-free O(1) fast check: true when at least one tab in the process is owned by `/in-app`.
#[inline]
pub fn any_owned_tabs() -> bool {
    OWNED_TAB_COUNT.load(Ordering::Acquire) > 0
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Explicit state machine for the single outbound `/in-app` WebSocket connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayState {
    Idle,
    Connecting,
    Handshaking,
    Ready { relay_version: String },
    Backoff { delay: Duration, slow: bool },
    Halted { code: u16, reason: String },
}

enum RelayEvent {
    Start,
    SocketOpen,
    Ready { relay_version: String },
    Unsupported,
    DialFailed,
    Closed { code: Option<u16>, reason: String },
    RetryDue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelayEffect {
    None,
    Dial,
    Wait(Duration),
    Halt,
}

fn step_relay(state: &mut RelayState, event: RelayEvent, cur_delay: &mut Duration) -> RelayEffect {
    match event {
        RelayEvent::Start => {
            if !matches!(*state, RelayState::Idle) {
                return RelayEffect::None;
            }
            *state = RelayState::Connecting;
            RelayEffect::Dial
        }
        RelayEvent::SocketOpen => {
            *state = RelayState::Handshaking;
            RelayEffect::None
        }
        RelayEvent::Ready { relay_version } => {
            *cur_delay = BACKOFF_MIN;
            *state = RelayState::Ready { relay_version };
            RelayEffect::None
        }
        RelayEvent::Unsupported => {
            // Installed `browse` predates `/in-app` (HTTP 404/405/501): back off quietly and retry
            // slowly in case the relay updates/restarts.
            *state = RelayState::Backoff { delay: UNSUPPORTED_BACKOFF, slow: true };
            RelayEffect::Wait(UNSUPPORTED_BACKOFF)
        }
        RelayEvent::DialFailed => {
            let wait = *cur_delay;
            *cur_delay = cur_delay.saturating_mul(2).min(BACKOFF_MAX);
            *state = RelayState::Backoff { delay: wait, slow: false };
            RelayEffect::Wait(wait)
        }
        RelayEvent::Closed { code: Some(code @ (CLOSE_REPLACED | CLOSE_INCOMPATIBLE | CLOSE_USER_DISCONNECT)), reason } => {
            *state = RelayState::Halted { code, reason };
            RelayEffect::Halt
        }
        RelayEvent::Closed { .. } => {
            let wait = *cur_delay;
            *cur_delay = cur_delay.saturating_mul(2).min(BACKOFF_MAX);
            *state = RelayState::Backoff { delay: wait, slow: false };
            RelayEffect::Wait(wait)
        }
        RelayEvent::RetryDue => {
            if !matches!(*state, RelayState::Backoff { .. }) {
                return RelayEffect::None;
            }
            *state = RelayState::Connecting;
            RelayEffect::Dial
        }
    }
}

/// One folder currently active/open in a Desktop window.
#[derive(Clone)]
pub struct BrowseFolder {
    pub server: Server,
    pub directory: String,
    pub is_local: bool,
}

/// Inbound RPC command routed from the `/in-app` relay socket to a Desktop window's UI thread.
pub enum WindowMail {
    OpenTab {
        rpc_id: u64,
        params: Value,
        /// Remaining candidate window IDs to try if this window does not own `sessionId`.
        remaining: Vec<u64>,
    },
    CloseTab { rpc_id: u64, target_id: String, tab_id: u64, caller_session_id: Option<String> },
    ReleaseTab { rpc_id: u64, target_id: String, tab_id: u64, caller_session_id: Option<String> },
    FocusTab { rpc_id: u64, target_id: String, tab_id: u64, caller_session_id: Option<String> },
    CdpSend {
        rpc_id: u64,
        target_id: String,
        tab_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
        caller_session_id: Option<String>,
    },
    /// The `browse` binary became ready (triggers pairing-banner eligibility check).
    BinaryReady(PathBuf),
    /// Silent `browse` install failed; release the banner gate so cookie-import can show.
    InstallUnavailable,
    /// A popup opened from an owned tab; record its `OwnedTab` metadata on the owning window.
    PopupOpened {
        opener_tab_id: u64,
        new_tab_id: u64,
        target_id: String,
    },
    /// The `/in-app` relay socket disconnected; windows clear stale owned-tab bindings.
    RelayDisconnected,
}

struct WindowEntry {
    tx: Sender<WindowMail>,
    waker: Waker,
    has_mail: Arc<AtomicBool>,
    active_seq: u64,
    folders: Vec<BrowseFolder>,
}

impl WindowEntry {
    fn send(&self, mail: WindowMail) -> bool {
        if self.tx.send(mail).is_ok() {
            self.has_mail.store(true, Ordering::Release);
            (self.waker)();
            true
        } else {
            false
        }
    }
}

struct HubInner {
    install: InstallState,
    relay_started: bool,
    relay_state: RelayState,
    relay_sender: Option<RawWsSender>,
    desktop_version: String,
    build_channel: String,
    next_active_seq: u64,
    windows: BTreeMap<u64, WindowEntry>,
    /// `target_id -> (window_id, host_tab_id)`.
    tab_owners: HashMap<String, (u64, u64)>,
    /// `(window_id, host_tab_id) -> target_id` for O(1) CDP-event and close-event forwarding.
    host_to_target: FxHashMap<(u64, u64), String>,
    /// Shared remote-server `client-mcp` bridges keyed by `(endpoint_key, normalized_dir)`.
    remote_bridges: HashMap<FolderKey, RemoteMcpBridge>,
    session_sync: SessionSyncTracker,
}

pub struct BrowseHub {
    inner: Mutex<HubInner>,
    wait_cv: Condvar,
}

impl BrowseHub {
    fn new() -> Self {
        Self {
            inner: Mutex::new(HubInner {
                install: InstallState::Idle,
                relay_started: false,
                relay_state: RelayState::Idle,
                relay_sender: None,
                desktop_version: "0.0.0".into(),
                build_channel: "stable".into(),
                next_active_seq: 1,
                windows: BTreeMap::new(),
                tab_owners: HashMap::new(),
                host_to_target: FxHashMap::default(),
                remote_bridges: HashMap::new(),
                session_sync: SessionSyncTracker::default(),
            }),
            wait_cv: Condvar::new(),
        }
    }

    pub fn register_window(
        &self,
        window_id: u64,
        tx: Sender<WindowMail>,
        waker: Waker,
        has_mail: Arc<AtomicBool>,
    ) {
        let ready_bin = {
            let mut g = lock(&self.inner);
            let seq = g.next_active_seq;
            g.next_active_seq = seq.saturating_add(1);
            let entry = WindowEntry { tx, waker, has_mail, active_seq: seq, folders: Vec::new() };
            let bin = match &g.install {
                InstallState::Ready { bin, .. } => Some(bin.clone()),
                _ => None,
            };
            if let Some(ref b) = bin {
                let _ = entry.send(WindowMail::BinaryReady(b.clone()));
            }
            g.windows.insert(window_id, entry);
            bin
        };
        let _ = ready_bin;
    }

    pub fn unregister_window(&self, window_id: u64) {
        let (closed_targets, dropped_bridges, sync_snap, sender) = {
            let mut g = lock(&self.inner);
            g.windows.remove(&window_id);
            g.session_sync.remove_window(window_id);
            let mut closed = Vec::new();
            g.tab_owners.retain(|tid, (wid, _)| {
                if *wid == window_id { closed.push(tid.clone()); false } else { true }
            });
            g.host_to_target.retain(|(wid, _), _| *wid != window_id);
            OWNED_TAB_COUNT.store(g.tab_owners.len(), Ordering::Release);
            let dropped = reconcile_remote_bridges_locked(&mut g);
            let snap = matches!(g.relay_state, RelayState::Ready { .. })
                .then(|| g.session_sync.take_if_changed())
                .flatten();
            (closed, dropped, snap, g.relay_sender.clone())
        };
        drop(dropped_bridges);
        if let Some(s) = sender {
            for target_id in closed_targets {
                send_event_on(&s, "tabs.closed", json!({ "targetId": target_id }));
            }
            if let Some(snap) = sync_snap {
                send_event_on(&s, "sessions.sync", snap.to_params());
            }
        }
    }

    pub fn update_window_sessions(&self, window_id: u64, prefer_in_app: bool, sessions: Vec<(String, String)>) {
        let (snap, sender) = {
            let mut g = lock(&self.inner);
            g.session_sync.set_window(window_id, prefer_in_app, sessions);
            let snap = matches!(g.relay_state, RelayState::Ready { .. })
                .then(|| g.session_sync.take_if_changed())
                .flatten();
            (snap, g.relay_sender.clone())
        };
        if let (Some(snap), Some(s)) = (snap, sender) {
            send_event_on(&s, "sessions.sync", snap.to_params());
        }
    }

    pub fn update_window_folders(&self, window_id: u64, folders: Vec<BrowseFolder>) {
        let dropped = {
            let mut g = lock(&self.inner);
            if let Some(win) = g.windows.get_mut(&window_id) {
                win.folders = folders;
            }
            reconcile_remote_bridges_locked(&mut g)
        };
        drop(dropped);
    }

    pub fn ready_binary(&self) -> Option<PathBuf> {
        let g = lock(&self.inner);
        match &g.install {
            InstallState::Ready { bin, .. } => Some(bin.clone()),
            _ => None,
        }
    }

    /// Kicks off process-wide `browse` discovery (and silent `--no-setup` install if missing and
    /// `allow_install` is true). Idempotent across windows.
    pub fn start(self: &Arc<Self>, version: &str, build_channel: &str, allow_install: bool) {
        let eff = {
            let mut g = lock(&self.inner);
            g.desktop_version = sanitize_version(version);
            g.build_channel = build_channel.to_owned();
            step_install(&mut g.install, InstallEvent::Start { allow_install })
        };
        self.apply_install_effect(eff);
    }

    /// Retries a previously failed silent install once its backoff deadline has elapsed.
    pub fn maybe_retry_install(self: &Arc<Self>, now: Instant, allow_install: bool) {
        let eff = {
            let mut g = lock(&self.inner);
            if !matches!(g.install, InstallState::Failed { .. }) {
                return;
            }
            step_install(&mut g.install, InstallEvent::RetryTick { now, allow_install })
        };
        self.apply_install_effect(eff);
    }

    pub fn install_retry_at(&self) -> Option<Instant> {
        let g = lock(&self.inner);
        match g.install {
            InstallState::Failed { retry_at, .. } => Some(retry_at),
            _ => None,
        }
    }

    fn apply_install_effect(self: &Arc<Self>, eff: InstallEffect) {
        match eff {
            InstallEffect::None => {}
            InstallEffect::SpawnDiscover { allow_install } => {
                let hub = Arc::clone(self);
                std::thread::Builder::new()
                    .name("browse-discover".into())
                    .spawn(move || {
                        let ev = match discover_binary() {
                            Some(bin) => InstallEvent::Found(bin),
                            None => InstallEvent::Missing { allow_install },
                        };
                        let next = {
                            let mut g = lock(&hub.inner);
                            step_install(&mut g.install, ev)
                        };
                        hub.apply_install_effect(next);
                    })
                    .ok();
            }
            InstallEffect::SpawnInstall => {
                let hub = Arc::clone(self);
                let channel = lock(&self.inner).build_channel.clone();
                std::thread::Builder::new()
                    .name("browse-install".into())
                    .spawn(move || {
                        let ev = match run_silent_install(&channel) {
                            Ok(bin) => InstallEvent::Installed(bin),
                            Err(reason) => {
                                eprintln!("opencode-desktop: silent browse install failed: {reason}");
                                InstallEvent::InstallFailed { reason, now: Instant::now() }
                            }
                        };
                        let failed = matches!(ev, InstallEvent::InstallFailed { .. });
                        let next = {
                            let mut g = lock(&hub.inner);
                            if failed { for win in g.windows.values() { let _ = win.send(WindowMail::InstallUnavailable); } }
                            step_install(&mut g.install, ev)
                        };
                        hub.apply_install_effect(next);
                    })
                    .ok();
            }
            InstallEffect::Ready { bin, register_live } => {
                let (local_folders, start_relay, version, dropped) = {
                    let mut g = lock(&self.inner);
                    let mut locals = Vec::new();
                    if register_live {
                        let mut seen = std::collections::HashSet::new();
                        for win in g.windows.values() {
                            for f in &win.folders {
                                if f.is_local && !f.directory.is_empty() {
                                    let k = normalize_folder_key(&f.server, &f.directory);
                                    if seen.insert(k) {
                                        locals.push((f.server.clone(), f.directory.clone()));
                                    }
                                }
                            }
                        }
                        let _ = step_install(&mut g.install, InstallEvent::Registered);
                    }
                    for win in g.windows.values() {
                        let _ = win.send(WindowMail::BinaryReady(bin.clone()));
                    }
                    let dropped = reconcile_remote_bridges_locked(&mut g);
                    let start_relay = !g.relay_started;
                    if start_relay {
                        g.relay_started = true;
                    }
                    (locals, start_relay, g.desktop_version.clone(), dropped)
                };
                drop(dropped);
                if register_live && !local_folders.is_empty() {
                    register_fresh_install(bin.clone(), local_folders);
                }
                if start_relay {
                    let hub = Arc::clone(self);
                    std::thread::Builder::new()
                        .name("browse-in-app".into())
                        .spawn(move || hub.run_relay_loop(bin, version))
                        .ok();
                }
            }
        }
    }

    pub fn register_tab(&self, window_id: u64, tab_id: u64) -> String {
        let target_id = format!("oc-{window_id}-{tab_id}");
        let mut g = lock(&self.inner);
        g.tab_owners.insert(target_id.clone(), (window_id, tab_id));
        g.host_to_target.insert((window_id, tab_id), target_id.clone());
        OWNED_TAB_COUNT.store(g.tab_owners.len(), Ordering::Release);
        target_id
    }

    pub fn unregister_tab(&self, window_id: u64, tab_id: u64) -> Option<String> {
        let mut g = lock(&self.inner);
        let target_id = g.host_to_target.remove(&(window_id, tab_id))?;
        g.tab_owners.remove(&target_id);
        OWNED_TAB_COUNT.store(g.tab_owners.len(), Ordering::Release);
        Some(target_id)
    }

    pub fn target_for_tab(&self, window_id: u64, tab_id: u64) -> Option<String> {
        if !any_owned_tabs() {
            return None;
        }
        lock(&self.inner).host_to_target.get(&(window_id, tab_id)).cloned()
    }

    pub fn forward_open_to_next(&self, rpc_id: u64, params: Value, mut remaining: Vec<u64>) {
        while let Some(next_id) = remaining.pop() {
            let sent = {
                let g = lock(&self.inner);
                g.windows.get(&next_id).is_some_and(|w| {
                    w.send(WindowMail::OpenTab {
                        rpc_id,
                        params: params.clone(),
                        remaining: remaining.clone(),
                    })
                })
            };
            if sent {
                return;
            }
        }
        let has_sid = params.get("sessionId").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
        let msg = if has_sid {
            "This session isn't open in OpenCode Desktop."
        } else {
            "A sessionId is required to open an in-app browser tab."
        };
        self.reply_err(rpc_id, "refused", msg);
    }

    pub fn notify_popup_opened(&self, window_id: u64, opener_tab_id: u64, new_tab_id: u64, target_id: String) {
        let g = lock(&self.inner);
        if let Some(win) = g.windows.get(&window_id) {
            let _ = win.send(WindowMail::PopupOpened { opener_tab_id, new_tab_id, target_id });
        }
    }

    pub fn reply_ok(&self, rpc_id: u64, result: Value) {
        let sender = lock(&self.inner).relay_sender.clone();
        if let Some(s) = sender {
            let frame = json!({ "id": rpc_id, "result": result }).to_string();
            let _ = s.try_send_text(frame);
        }
    }

    pub fn reply_err(&self, rpc_id: u64, code: &str, message: &str) {
        let sender = lock(&self.inner).relay_sender.clone();
        if let Some(s) = sender {
            let frame = json!({
                "id": rpc_id,
                "error": { "code": code, "message": message },
            })
            .to_string();
            let _ = s.try_send_text(frame);
        }
    }

    pub fn emit_event(&self, event: &str, params: Value) {
        let sender = lock(&self.inner).relay_sender.clone();
        if let Some(s) = sender {
            send_event_on(&s, event, params);
        }
    }

    pub fn emit_cdp_event(&self, window_id: u64, ev: &browser_pane::CdpEvent) {
        if !any_owned_tabs() {
            return;
        }
        let (target_id, sender) = {
            let g = lock(&self.inner);
            let Some(tid) = g.host_to_target.get(&(window_id, ev.tab_id)).cloned() else {
                return;
            };
            let Some(s) = g.relay_sender.clone() else { return };
            (tid, s)
        };
        let mut params = json!({
            "targetId": target_id,
            "method": ev.method,
            "params": ev.params,
        });
        if let Some(ref sid) = ev.session_id
            && !sid.is_empty()
        {
            params["sessionId"] = Value::String(sid.clone());
        }
        send_event_on(&sender, "cdp.event", params);
    }

    fn run_relay_loop(self: Arc<Self>, bin: PathBuf, version: String) {
        let mut delay = BACKOFF_MIN;
        let mut effect = {
            let mut g = lock(&self.inner);
            step_relay(&mut g.relay_state, RelayEvent::Start, &mut delay)
        };

        loop {
            match effect {
                RelayEffect::Halt | RelayEffect::None => return,
                RelayEffect::Wait(dur) => {
                    let g = lock(&self.inner);
                    self.wait_cv.wait_timeout(g, dur).ok();
                    let mut g = lock(&self.inner);
                    effect = step_relay(&mut g.relay_state, RelayEvent::RetryDue, &mut delay);
                }
                RelayEffect::Dial => {
                    ensure_relay_running(&bin);
                    let port = resolve_relay_port();
                    let Some(token) = read_relay_token() else {
                        let mut g = lock(&self.inner);
                        effect = step_relay(&mut g.relay_state, RelayEvent::DialFailed, &mut delay);
                        continue;
                    };
                    match dial_loopback_ws(
                        port,
                        IN_APP_PATH,
                        &token,
                        MAX_MESSAGE_BYTES,
                        OUTBOUND_QUEUE_CAP,
                        DIAL_TIMEOUT,
                    ) {
                        RawDialOutcome::Connected(conn) => {
                            let sender = conn.sender();
                            let hello_sync = {
                                let mut g = lock(&self.inner);
                                let _ = step_relay(&mut g.relay_state, RelayEvent::SocketOpen, &mut delay);
                                g.relay_sender = Some(sender.clone());
                                g.session_sync.take_for_hello()
                            };
                            let hello = json!({
                                "method": "hello",
                                "params": {
                                    "protocolVersion": PROTOCOL_VERSION,
                                    "driverVersion": DRIVER_VERSION,
                                    "version": version,
                                    "capabilities": ["tabs.focus"],
                                    "preferInApp": hello_sync.prefer_in_app,
                                    "sessions": hello_sync.sessions,
                                    "roots": hello_sync.roots,
                                }
                            })
                            .to_string();
                            if !sender.try_send_text(hello) {
                                sender.close();
                            }
                            let mut close_ev = (None, String::new());
                            conn.run(|ev| match ev {
                                RawWsEvent::Text(text) => {
                                    self.handle_relay_frame(&text, &mut delay);
                                    true
                                }
                                RawWsEvent::Closed { code, reason } => {
                                    close_ev = (code, reason);
                                    false
                                }
                            });
                            if close_ev.0 == Some(CLOSE_INCOMPATIBLE) {
                                eprintln!(
                                    "opencode-desktop: browse /in-app protocol incompatible (4003): {}",
                                    close_ev.1
                                );
                            }
                            let mut g = lock(&self.inner);
                            g.relay_sender = None;
                            g.session_sync.on_disconnected();
                            g.tab_owners.clear();
                            g.host_to_target.clear();
                            OWNED_TAB_COUNT.store(0, Ordering::Release);
                            for win in g.windows.values() {
                                let _ = win.send(WindowMail::RelayDisconnected);
                            }
                            effect = step_relay(
                                &mut g.relay_state,
                                RelayEvent::Closed { code: close_ev.0, reason: close_ev.1 },
                                &mut delay,
                            );
                        }
                        RawDialOutcome::Unsupported => {
                            let mut g = lock(&self.inner);
                            effect = step_relay(&mut g.relay_state, RelayEvent::Unsupported, &mut delay);
                        }
                        RawDialOutcome::LocationNotFound
                        | RawDialOutcome::Http(_)
                        | RawDialOutcome::Failed(_) => {
                            let mut g = lock(&self.inner);
                            effect = step_relay(&mut g.relay_state, RelayEvent::DialFailed, &mut delay);
                        }
                    }
                }
            }
        }
    }

    fn handle_relay_frame(&self, text: &str, delay: &mut Duration) {
        let Ok(msg) = serde_json::from_str::<Value>(text) else { return };
        if msg.get("event").and_then(Value::as_str) == Some("relay.ready") {
            let relay_version = msg
                .get("params")
                .and_then(|p| p.get("relayVersion"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let (snap, sender) = {
                let mut g = lock(&self.inner);
                let _ = step_relay(&mut g.relay_state, RelayEvent::Ready { relay_version }, delay);
                (g.session_sync.take_if_changed(), g.relay_sender.clone())
            };
            if let (Some(snap), Some(s)) = (snap, sender) {
                send_event_on(&s, "sessions.sync", snap.to_params());
            }
            return;
        }
        let Some(rpc_id) = msg.get("id").and_then(Value::as_u64) else { return };
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            self.reply_err(rpc_id, "protocol", "Missing RPC method.");
            return;
        };
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        if method == "tabs.open" {
            // Order ascending so `pop()` tries the most recently active window first.
            let mut ordered: Vec<(u64, u64)> = {
                let g = lock(&self.inner);
                g.windows.iter().map(|(&id, w)| (w.active_seq, id)).collect()
            };
            ordered.sort_unstable_by_key(|&(seq, id)| (seq, id));
            let remaining: Vec<u64> = ordered.into_iter().map(|(_, id)| id).collect();
            self.forward_open_to_next(rpc_id, params, remaining);
            return;
        }

        let Some(target_id) = params.get("targetId").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            self.reply_err(rpc_id, "protocol", "Missing targetId.");
            return;
        };
        let target_owned = target_id.to_owned();
        let owner = lock(&self.inner).tab_owners.get(&target_owned).copied();
        let Some((window_id, tab_id)) = owner else {
            self.reply_err(rpc_id, "missing_tab", "In-app browser tab is no longer open.");
            return;
        };

        // Fail closed on empty/non-string `callerSessionId`; only absent/null means relay-internal.
        let caller_session_id = match params.get("callerSessionId") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_str().map_or("", str::trim).to_owned()),
        };
        let mail = match method {
            "tabs.close" => WindowMail::CloseTab { rpc_id, target_id: target_owned, tab_id, caller_session_id },
            "tabs.release" => WindowMail::ReleaseTab { rpc_id, target_id: target_owned, tab_id, caller_session_id },
            "tabs.focus" => WindowMail::FocusTab { rpc_id, target_id: target_owned, tab_id, caller_session_id },
            "cdp.send" => {
                let Some(cdp_method) = params.get("method").and_then(Value::as_str) else {
                    self.reply_err(rpc_id, "protocol", "cdp.send requires a method string.");
                    return;
                };
                let cdp_params = params.get("params").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!({}));
                let session_id = params.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
                WindowMail::CdpSend {
                    rpc_id, target_id: target_owned, tab_id,
                    method: cdp_method.to_owned(), params: cdp_params, session_id, caller_session_id,
                }
            }
            _ => {
                self.reply_err(rpc_id, "unsupported", &format!("Unsupported method '{method}'."));
                return;
            }
        };

        let sent = {
            let g = lock(&self.inner);
            g.windows.get(&window_id).is_some_and(|w| w.send(mail))
        };
        if !sent {
            self.reply_err(rpc_id, "missing_tab", "Owning Desktop window is closed.");
        }
    }
}

fn send_event_on(sender: &RawWsSender, event: &str, params: Value) {
    let frame = json!({ "type": "event", "event": event, "params": params }).to_string();
    let _ = sender.try_send_text(frame);
}

fn sanitize_version(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_VERSION_LEN)
        .collect();
    if clean.is_empty() { "0.0.0".into() } else { clean }
}

fn reconcile_remote_bridges_locked(g: &mut HubInner) -> Vec<RemoteMcpBridge> {
    let bin = match &g.install {
        InstallState::Ready { bin, .. } => Some(bin.clone()),
        _ => None,
    };
    let mut wanted: HashMap<FolderKey, (Server, String)> = HashMap::new();
    if bin.is_some() {
        for win in g.windows.values() {
            for f in &win.folders {
                if !f.is_local && !f.directory.is_empty() {
                    let key = normalize_folder_key(&f.server, &f.directory);
                    wanted.entry(key).or_insert_with(|| (f.server.clone(), f.directory.clone()));
                }
            }
        }
    }
    reconcile_bridges(&mut g.remote_bridges, bin.as_ref(), wanted)
}
