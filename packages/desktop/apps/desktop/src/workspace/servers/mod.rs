//! The servers you add by address (Desktop's `ServerConnection.Http` list, `runtime/server/
//! registry.tsx`): each one's address, optional password and name, saved in the app's database (Desktop's global `server.list`), and
//! its health (`/api/info`, as Desktop's health check reads it). They join the app's registry of
//! servers beside the plugins' sources (`plugin_host::servers::all`), keyed by address as Desktop
//! keys them, one list every window shares: a server is added to the app, not switched to by a
//! window. Add server and Edit server are [`dialog`], over [`machine`]; Remove… asks in [`remove`].

pub mod connect_screen;
pub mod dialog;
mod half;
pub mod health;
pub mod indicator;
pub mod machine;
pub mod pairing;
pub mod registry;
pub mod remove;
pub mod runtime;
#[cfg(not(target_arch = "wasm32"))]
pub mod sidecar;
mod snap;

use std::cell::{Cell, RefCell};
use std::time::Duration;

use serde_json::Value;

use crate::App;

/// Whether launch targeted an explicit server (`--server` or `OPENCODE_SERVER_URL`).
pub fn has_explicit_server() -> bool {
    static EXPLICIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *EXPLICIT.get_or_init(|| {
        if crate::arg("--server").is_some() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::env::var_os("OPENCODE_SERVER_URL")
                .and_then(|v| v.into_string().ok())
                .is_some_and(|v| !v.trim().is_empty())
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    })
}

#[cfg(not(target_arch = "wasm32"))]
const NO_LOCAL_SERVER_MARKER: &str = "no-local-server";

static LOCAL_SERVER_DISABLED_SETTING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static LOCAL_SERVER_VERSION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
static LOCAL_SERVER_BOOT_INIT: std::sync::Once = std::sync::Once::new();

#[cfg(not(target_arch = "wasm32"))]
fn is_truthy_env(val: &str) -> bool {
    let v = val.trim();
    v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
}

#[cfg(not(target_arch = "wasm32"))]
fn boot_marker_path() -> Option<std::path::PathBuf> {
    crate::dirs::data().map(|d| d.join(NO_LOCAL_SERVER_MARKER))
}

#[cfg(not(target_arch = "wasm32"))]
fn init_boot_marker() {
    LOCAL_SERVER_BOOT_INIT.call_once(|| {
        if boot_marker_path().is_some_and(|p| p.is_file()) {
            LOCAL_SERVER_DISABLED_SETTING.store(true, std::sync::atomic::Ordering::Release);
        }
    });
}

/// Whether this run uses the controllable local "This computer" server slot (native desktop
/// without an explicit `--server` / `OPENCODE_SERVER_URL`, `--fixture`, or `--demo`).
pub fn has_local_server_slot() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static HAS_SLOT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *HAS_SLOT.get_or_init(|| {
            !(has_explicit_server() || crate::arg("--fixture").is_some() || crate::demo::requested())
        })
    }
}

/// Whether `--no-local-server` or `OPENCODE_NO_LOCAL_SERVER` forces remote-only mode for this
/// session without mutating saved settings.
pub fn no_local_server_override() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static NO_LOCAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *NO_LOCAL.get_or_init(|| {
            crate::flag("--no-local-server")
                || std::env::var_os("OPENCODE_NO_LOCAL_SERVER")
                    .and_then(|v| v.into_string().ok())
                    .is_some_and(|v| is_truthy_env(&v))
        })
    }
}

/// Whether the local "This computer" server is forced disabled for this session via CLI or env.
pub fn local_server_forced_disabled() -> bool {
    has_local_server_slot() && no_local_server_override()
}

/// Whether the local "This computer" server is currently disabled (by CLI/env override, persisted
/// `Settings::disable_local_server`, or the synchronized boot marker before SQLite loads).
pub fn local_server_disabled() -> bool {
    if !has_local_server_slot() {
        return false;
    }
    if no_local_server_override() {
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    init_boot_marker();
    LOCAL_SERVER_DISABLED_SETTING.load(std::sync::atomic::Ordering::Acquire)
}

/// Monotonic counter bumped whenever the local-server disabled setting changes.
pub fn local_server_version() -> u64 {
    LOCAL_SERVER_VERSION.load(std::sync::atomic::Ordering::Acquire)
}

/// Synchronizes the process-wide cache and on-disk boot marker with `Settings::disable_local_server`.
/// Returns `true` when the cached setting changed.
pub fn sync_local_server_disabled(disabled: bool, persists: bool) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    init_boot_marker();
    let prev = LOCAL_SERVER_DISABLED_SETTING.swap(disabled, std::sync::atomic::Ordering::AcqRel);
    #[cfg(not(target_arch = "wasm32"))]
    if persists && let Some(path) = boot_marker_path() {
        if disabled {
            if !path.is_file() {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&path, b"1");
            }
        } else if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = persists;
    if prev != disabled {
        LOCAL_SERVER_VERSION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        changed();
        true
    } else {
        false
    }
}

/// A server added by address.
#[derive(Clone, PartialEq, Eq)]
pub struct Server {
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub name: Option<String>,
    pub label: Option<String>,
    pub auth_token: Option<bool>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("url", &opencode_kit::servers::redact_url_userinfo(&self.url))
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("name", &self.name)
            .field("label", &self.label)
            .field("has_auth_token", &self.auth_token.is_some())
            .finish()
    }
}

impl Server {
    fn into_conn(self) -> opencode_servers::registry::ServerConn {
        opencode_servers::registry::ServerConn::Http {
            http: opencode_kit::servers::HttpBase { url: self.url, username: self.username, password: self.password },
            display_name: self.name,
            label: self.label,
            auth_token: self.auth_token,
        }
    }

    /// `serverName`: its name, else its address without the scheme.
    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.url.trim_start_matches("http://").trim_start_matches("https://").trim_end_matches('/').to_owned())
    }
}

/// What a check found (`ServerProbeResult`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Health {
    Healthy,
    /// The server rejects the saved credentials.
    Unauthorized,
    Unreachable,
}

/// The saved address-added server list, shared by every window (they all run on the app's
/// thread). Health probing is owned by [`health`].
#[derive(Default)]
struct Registry {
    loaded: bool,
    list: Vec<Server>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
    static VERSION: Cell<u64> = const { Cell::new(0) };
}

fn with<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    REGISTRY.with_borrow_mut(|r| {
        if !r.loaded {
            r.loaded = true;
            r.list = load();
        }
        f(r)
    })
}

/// Something in the registry changed: every window and plugin reading it draws again.
fn changed() {
    VERSION.set(VERSION.get().wrapping_add(1));
    crate::plugin_host::bump();
}

/// Changes with every change to the list or a server's health.
pub fn version() -> u64 {
    VERSION.get()
}

/// The servers added by address, in the order added.
pub fn list() -> Vec<Server> {
    with(|r| r.list.clone())
}

/// Canonical [`ServerKey`](opencode_kit::servers::ServerKey) for a saved HTTP server `url`.
pub(super) fn key_for_url(url: &str) -> opencode_kit::servers::ServerKey {
    opencode_servers::ServerConn::http_server(url)
        .map_or_else(|| opencode_kit::servers::ServerKey::new(url), |conn| conn.key())
}

/// Borrows the saved server at `url` without cloning every server's credentials.
pub(super) fn find<R>(url: &str, f: impl FnOnce(&Server) -> R) -> Option<R> {
    with(|r| {
        let server = r.list.iter().find(|x| x.url == url)?;
        Some(f(server))
    })
}

/// The saved list: Desktop's global `server.list`, each `{type: "http", http: {url, username?, password?}, displayName}`.
fn load() -> Vec<Server> {
    let Some(raw) = crate::storage::text("opencode.global.dat", "server") else { return Vec::new() };
    opencode_servers::registry::parse_server_list_str(&raw)
        .into_iter()
        .filter_map(|conn| {
            let opencode_servers::registry::ServerConn::Http { http, display_name, label, auth_token } = conn else { return None };
            Some(Server { url: http.url, username: http.username, password: http.password, name: display_name.filter(|s| !s.is_empty()), label, auth_token })
        })
        .collect()
}

fn save(list: &[Server]) {
    let list: Vec<Value> = list
        .iter()
        .map(|s| opencode_servers::registry::saved_http_json(&s.url, s.username.as_deref(), s.password.as_deref(), s.name.as_deref(), s.label.as_deref(), s.auth_token))
        .collect();
    crate::storage::update("opencode.global.dat", "server", |m| {
        m.insert("list".into(), Value::Array(list));
    });
}

/// `checkServerHealth`: `/api/info` with Basic auth (`username` defaulting to `"opencode"`, and
/// `password`), if any. Healthy only on OpenCode's own answer: a sign-in page a captive portal
/// redirects to isn't a server. Blocks: off the app's thread only.
pub async fn check(url: &str, username: Option<&str>, password: Option<&str>, timeout: Duration) -> Health {
    use opencode_kit::servers::probe::{RequestError, info};
    let mut http = opencode_kit::servers::HttpBase {
        url: url.to_owned(),
        username: username.map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned),
        password: password.map(str::to_owned),
    };
    let res = info(&http, timeout).await;
    if let Some(pw) = http.password.as_mut() {
        machine::wipe_string(pw);
    }
    match res {
        Ok(_) => Health::Healthy,
        Err(RequestError::Status(401 | 403)) => Health::Unauthorized,
        Err(_) => Health::Unreachable,
    }
}

pub(super) async fn check_secret(url: &str, username: Option<&str>, password: Option<&machine::SecretString>, timeout: Duration) -> Health {
    let mut pw = password.map(|s| s.expose_secret(str::to_owned));
    let health = check(url, username, pw.as_deref(), timeout).await;
    if let Some(p) = pw.as_mut() {
        machine::wipe_string(p);
    }
    health
}

/// `servers.add`: by address, replacing the one saved there; `servers::health` picks up the
/// version bump and checks it afresh.
pub fn add(_s: &mut App, server: machine::Saved) {
    let Some(url) = pairing::normalize(&server.http.url) else { return };
    let mut entry = Server {
        url: url.clone(),
        username: server.http.username.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned),
        password: server.http.password.as_ref().map(|pw| pw.expose_secret(str::to_owned)),
        name: server.name,
        label: None,
        auth_token: None,
    };
    with(|r| {
        match r.list.iter_mut().find(|x| x.url == url) {
            Some(x) => {
                if let Some(pw) = x.password.as_mut() {
                    machine::wipe_string(pw);
                }
                entry.label = x.label.take();
                entry.auth_token = x.auth_token;
                *x = entry;
            }
            None => r.list.push(entry),
        }
        save(&r.list);
    });
    changed();
}

/// `servers.remove`.
pub fn remove(url: &str) -> Option<(Server, usize)> {
    let gone = with(|r| {
        let at = r.list.iter().position(|x| x.url == url)?;
        let server = r.list.remove(at);
        save(&r.list);
        Some((server, at))
    });
    changed();
    gone
}

/// A removed server's Undo: listed again at `index`, password and name as they were.
pub fn put_back(server: Server, index: usize) {
    with(|r| {
        r.list.retain(|x| x.url != server.url);
        let at = index.min(r.list.len());
        r.list.insert(at, server);
        save(&r.list);
    });
    changed();
}

/// Removes `url` and offers it back (`crate::undo`).
pub fn remove_offering(s: &mut App, url: &str) {
    if let Some((server, index)) = remove(url) {
        crate::undo::offer(s, opencode_i18n::t!("rune.undo.serverRemoved"), crate::undo::Undoable::Server { server, index });
    }
}

/// Wires desktop's process-wide directory and local-server policy resolvers into [`sidecar`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn init_sidecar() {
    sidecar_adapter::init();
}

#[cfg(not(target_arch = "wasm32"))]
mod sidecar_adapter {
    use std::cell::RefCell;

    use opencode_kit::servers::ServerKey;
    use rune::{LiveRegion, Tx};

    use super::sidecar::VERSION_NOTICE;
    use super::sidecar::host::{
        NoticeToast, NoticeToastKind, SidecarEnv, SidecarHost, WindowNotice, configure,
    };
    use super::{has_local_server_slot, health, local_server_disabled};
    use crate::App;
    use crate::status_toast::{self, DesktopToastAction, Entry, ToastButton, ToastHost};

    pub(super) fn init() {
        configure(SidecarEnv {
            data_dir: crate::dirs::data,
            official_dirs: crate::dirs::official,
            #[cfg(unix)]
            rooted: crate::dirs::rooted,
            managed_allowed: || !crate::headless() && has_local_server_slot(),
            local_server_disabled,
        });
    }

    fn toast_entry(toast: NoticeToast) -> Entry {
        let restart_button = || {
            ToastButton::primary(
                opencode_i18n::t!("rune.sidecar.versionMismatch.restart"),
                DesktopToastAction::RestartLocalServer,
            )
            .with_key("toast-restart-local-server")
        };
        match toast.kind {
            NoticeToastKind::Mismatch | NoticeToastKind::Failed => Entry {
                icon: Some(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION),
                buttons: vec![restart_button()],
                ..Entry::new(toast.title, Some(toast.description), true)
            },
            NoticeToastKind::Restarting => Entry {
                loading: true,
                ..Entry::new(toast.title, Some(toast.description), true)
            },
            NoticeToastKind::Restarted => Entry {
                icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
                ..Entry::new(toast.title, Some(toast.description), false)
            },
        }
    }

    impl SidecarHost for App {
        fn version_notice_slot(&self) -> Option<&RefCell<WindowNotice>> {
            self.kernel.slots.try_untracked(&VERSION_NOTICE)
        }

        fn show_retry_toast(&mut self, title: &str, description: String) {
            status_toast::say(self, title, description);
        }

        fn show_notice_toast(&mut self, replace_id: Option<u64>, toast: NoticeToast) -> Option<u64> {
            let urgent = toast.kind == NoticeToastKind::Failed;
            let secs = (toast.kind == NoticeToastKind::Restarted).then_some(status_toast::DURATION);
            let entry = toast_entry(toast);
            if let Some(id) = replace_id
                && status_toast::update_id(self, id, entry.clone(), secs)
            {
                let Entry { title, description, .. } = entry;
                let words = match description.as_deref() {
                    Some(d) if !d.is_empty() => format!("{title}. {d}"),
                    _ => title,
                };
                ToastHost::announce(self, words, LiveRegion::Polite);
                if urgent {
                    ToastHost::announce_urgent(self);
                }
                return None;
            }
            *self.diag.status = match entry.description.as_deref() {
                Some(d) if !d.is_empty() => format!("{}: {d}", entry.title),
                _ => entry.title.clone(),
            };
            let id = status_toast::show(self, entry, secs);
            if urgent {
                ToastHost::announce_urgent(self);
            }
            Some(id)
        }

        fn dismiss_toast(&mut self, id: u64) {
            status_toast::dismiss_id(self, id);
        }

        fn nudge_sidecar_health(&self, tx: &mut Tx) {
            health::nudge(self, &ServerKey::sidecar(), tx);
        }
    }
}
