//! The servers you add by address (Desktop's `ServerConnection.Http` list, `runtime/server/
//! registry.tsx`): each one's address, optional password and name, saved in the app's database (Desktop's global `server.list`), and
//! its health (`/api/info`, as Desktop's health check reads it). They join the app's registry of
//! servers beside the plugins' sources (`plugin_host::servers::all`), keyed by address as Desktop
//! keys them, one list every window shares: a server is added to the app, not switched to by a
//! window. Add server and Edit server are [`dialog`], over [`machine`]; Remove… asks in [`remove`].

mod adapter;
pub mod connect_screen;
pub mod dialog;
mod half;
pub mod health;
pub(crate) mod host;
pub mod indicator;
pub mod machine;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod p2p_identity;
pub mod pairing;
pub mod registry;
pub mod remove;
pub mod runtime;
#[cfg(not(target_arch = "wasm32"))]
pub mod sidecar;
mod snap;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod worker_handoff;

use std::cell::{Cell, RefCell};
use std::time::Duration;

use serde_json::Value;

pub use adapter::{add, remove_offering};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use adapter::init_sidecar;
use host::ServerRuntimeHost;

fn cli_arg(name: &str) -> Option<String> {
    let args = rune::extra_args();
    args.iter().position(|x| x == name).and_then(|i| args.get(i + 1).cloned())
}

#[cfg(not(target_arch = "wasm32"))]
fn cli_flag(name: &str) -> bool {
    rune::extra_args().iter().any(|x| x == name)
}

/// Whether launch targeted an explicit server (`--server` or `OPENCODE_SERVER_URL`).
pub fn has_explicit_server() -> bool {
    static EXPLICIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *EXPLICIT.get_or_init(|| {
        if cli_arg("--server").is_some() {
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
    (adapter::server_env().data_dir)().map(|d| d.join(NO_LOCAL_SERVER_MARKER))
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
            !(has_explicit_server() || cli_arg("--fixture").is_some() || (adapter::server_env().demo_requested)())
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
            cli_flag("--no-local-server")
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

/// A server added by address or paired over `blood-p2p`.
#[derive(Clone, PartialEq, Eq)]
pub struct Server {
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub name: Option<String>,
    pub label: Option<String>,
    pub auth_token: Option<bool>,
    pub worker_enabled: Option<bool>,
    pub relays: Option<Vec<String>>,
    pub p2p_device_id: Option<String>,
    pub worker_server_pub: Option<String>,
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
            .field("worker_enabled", &self.worker_enabled)
            .field("relays", &self.relays)
            .field("p2p_device_id", &self.p2p_device_id)
            .field("worker_server_pub", &self.worker_server_pub)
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
            worker_enabled: self.worker_enabled,
            relays: self.relays,
            p2p_device_id: self.p2p_device_id,
            worker_server_pub: self.worker_server_pub,
        }
    }

    /// `serverName`: its name, else its address without the scheme.
    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            if let Some(hex) = self.url.strip_prefix("p2p://") {
                let short = hex.get(..8).unwrap_or(hex);
                return format!("p2p · {short}");
            }
            self.url.trim_start_matches("http://").trim_start_matches("https://").trim_end_matches('/').to_owned()
        })
    }
}

/// What a check found (`ServerProbeResult`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Health {
    Healthy { hostname: Option<String> },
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
    #[cfg(not(target_arch = "wasm32"))]
    handoff_gen: std::collections::HashMap<String, u64>,
    #[cfg(not(target_arch = "wasm32"))]
    handoff_inflight: std::collections::HashSet<String>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
    static VERSION: Cell<u64> = const { Cell::new(0) };
}

fn bump_version() {
    VERSION.set(VERSION.get().wrapping_add(1));
}

fn with<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    REGISTRY.with_borrow_mut(|r| {
        if !r.loaded {
            r.loaded = true;
            r.list = load();
            bump_version();
        }
        f(r)
    })
}

/// Something in the registry changed: every window and plugin reading it draws again.
fn changed() {
    bump_version();
    (adapter::server_env().bump_plugins)();
}

/// Changes when the saved list loads or changes, or local-server availability changes.
pub fn version() -> u64 {
    VERSION.get()
}

/// The servers added by address, in the order added.
pub fn list() -> Vec<Server> {
    with(|r| r.list.clone())
}

/// Seeds in-memory servers and settled health for a `--scene` without touching storage or the network.
pub(crate) fn seed_for_story(
    own_url: &str,
    servers: Vec<Server>,
    probes: Vec<(opencode_kit::servers::ServerKey, opencode_servers::health::Slot)>,
) {
    runtime::seed_sidecar_for_story(own_url);
    REGISTRY.with_borrow_mut(|r| {
        r.loaded = true;
        r.list = servers;
    });
    bump_version();
    health::seed_for_story(probes);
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

/// Whether any saved server matches `f` without cloning stored credentials.
pub(super) fn any(f: impl FnMut(&Server) -> bool) -> bool {
    with(|r| r.list.iter().any(f))
}

/// The saved list: Desktop's global `server.list`, each `{type: "http", http: {url, username?, password?}, displayName}`.
fn load() -> Vec<Server> {
    let Some(raw) = (adapter::server_env().storage_text)("opencode.global.dat", "server") else { return Vec::new() };
    opencode_servers::registry::parse_server_list_str(&raw)
        .into_iter()
        .filter_map(|conn| {
            let opencode_servers::registry::ServerConn::Http {
                http,
                display_name,
                label,
                auth_token,
                worker_enabled,
                relays,
                p2p_device_id,
                worker_server_pub,
            } = conn
            else {
                return None;
            };
            Some(Server {
                url: http.url,
                username: http.username,
                password: http.password,
                name: display_name.filter(|s| !s.is_empty()),
                label,
                auth_token,
                worker_enabled,
                relays,
                p2p_device_id,
                worker_server_pub,
            })
        })
        .collect()
}

fn save(list: &[Server]) {
    let list: Vec<Value> = list
        .iter()
        .map(|s| {
            opencode_servers::registry::saved_http_json(
                &s.url,
                s.username.as_deref(),
                s.password.as_deref(),
                s.name.as_deref(),
                s.label.as_deref(),
                s.auth_token,
                s.worker_enabled,
                s.relays.as_deref(),
                s.p2p_device_id.as_deref(),
                s.worker_server_pub.as_deref(),
            )
        })
        .collect();
    (adapter::server_env().save_server_list)(list);
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn build_check_http(url: &str, username: Option<&str>, password: Option<String>) -> opencode_kit::servers::HttpBase {
    opencode_kit::servers::HttpBase {
        url: url.to_owned(),
        username: username.map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned),
        password,
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn expose_secret_password(password: Option<&machine::SecretString>) -> Option<String> {
    password.map(|s| s.expose_secret(str::to_owned))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_check(
    mut http: opencode_kit::servers::HttpBase,
    res: Result<opencode_kit::servers::probe::ServerInfo, opencode_kit::servers::probe::RequestError>,
) -> Health {
    if let Some(pw) = http.password.as_mut() {
        machine::wipe_string(pw);
    }
    match res {
        Ok(info) => Health::Healthy { hostname: info.hostname },
        Err(opencode_kit::servers::probe::RequestError::Status(401 | 403)) => Health::Unauthorized,
        Err(_) => Health::Unreachable,
    }
}

/// `checkServerHealth`: `/api/info` with Basic auth (`username` defaulting to `"opencode"`, and
/// `password`), if any. Healthy only on OpenCode's own answer: a sign-in page a captive portal
/// redirects to isn't a server. Blocks: off the app's thread only.
pub async fn check(url: &str, username: Option<&str>, password: Option<&str>, timeout: Duration) -> Health {
    let http = build_check_http(url, username, password.map(str::to_owned));
    let res = opencode_kit::servers::probe::info(&http, timeout).await;
    finish_check(http, res)
}

pub(super) async fn check_secret(url: &str, username: Option<&str>, password: Option<&machine::SecretString>, timeout: Duration) -> Health {
    match expose_secret_password(password) {
        None => check(url, username, None, timeout).await,
        Some(pw) => {
            let http = build_check_http(url, username, Some(pw));
            let res = opencode_kit::servers::probe::info(&http, timeout).await;
            finish_check(http, res)
        }
    }
}

/// Probes an HTTP or `p2p://` [`machine::Http`] endpoint with `GET /api/info`.
pub(super) async fn check_http(http: &machine::Http, timeout: Duration) -> Health {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(p2p_srv) = p2p_identity::client_server_for_url(&http.url, http.relays.as_deref()) {
        return match opencode_kit::servers::probe::probe_server_conn(
            &p2p_srv,
            timeout,
            opencode_kit::servers::probe::PROBE_RETRIES,
            opencode_kit::servers::probe::PROBE_RETRY_DELAY,
        )
        .await
        {
            opencode_kit::servers::ProbeResult::Healthy { hostname, .. } => Health::Healthy { hostname },
            opencode_kit::servers::ProbeResult::Unauthorized => Health::Unauthorized,
            opencode_kit::servers::ProbeResult::Unreachable => Health::Unreachable,
        };
    }
    #[cfg(target_arch = "wasm32")]
    if opencode_kit::client::parse_p2p_url(&http.url).is_some() {
        return Health::Unreachable;
    }
    check_secret(&http.url, http.username.as_deref(), http.password.as_ref(), timeout).await
}

#[cfg(not(target_arch = "wasm32"))]
fn server_pub_hex_of(server: &Server) -> Option<String> {
    opencode_kit::client::parse_p2p_url(&server.url)
        .map(|b| opencode_p2p::hex_encode(&b))
        .or_else(|| server.worker_server_pub.clone())
}

#[cfg(not(target_arch = "wasm32"))]
fn bump_handoff_gen(r: &mut Registry, url: &str) -> u64 {
    let slot = r.handoff_gen.entry(url.to_owned()).or_insert(0);
    *slot = slot.wrapping_add(1).max(1);
    *slot
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_worker_handoff_result(url: &str, seq: u64, res: Result<Option<String>, String>, s: &mut crate::App) {
    match res {
        Ok(pub_hex) => {
            let applied = with(|r| {
                if r.handoff_gen.get(url).copied() != Some(seq) {
                    return false;
                }
                r.handoff_inflight.remove(url);
                let Some(entry) = r.list.iter_mut().find(|x| x.url == url) else {
                    return false;
                };
                entry.worker_enabled = Some(pub_hex.is_some());
                if pub_hex.is_some() {
                    entry.worker_server_pub = pub_hex;
                }
                bump_version();
                save(&r.list);
                true
            });
            if applied {
                changed();
            }
        }
        Err(err) => {
            let stale = with(|r| {
                if r.handoff_gen.get(url).copied() != Some(seq) {
                    return true;
                }
                r.handoff_inflight.remove(url);
                if let Some(entry) = r.list.iter_mut().find(|x| x.url == url) {
                    entry.worker_enabled = Some(false);
                    bump_version();
                    save(&r.list);
                }
                false
            });
            if !stale {
                changed();
                crate::status_toast::fail(
                    s,
                    opencode_i18n::t!("rune.dialog.server.workerHandoffFailed"),
                    err,
                );
            }
        }
    }
}

pub(super) type HandoffDeliver = Box<dyn Fn(crate::jobs::Apply) + Send + 'static>;

#[cfg(not(target_arch = "wasm32"))]
fn start_enable_handoff(entry: &Server, seq: u64, was_enabled: bool, deliver: HandoffDeliver) {
    let prior_pub = entry
        .worker_server_pub
        .clone()
        .or_else(|| was_enabled.then(|| server_pub_hex_of(entry)).flatten());
    let Some(client_srv) = registry::server_for(&entry.clone().into_conn()) else {
        let url = entry.url.clone();
        if prior_pub.is_some() || was_enabled {
            worker_handoff::disable_worker_for_server(url.clone(), None, prior_pub);
        }
        deliver(Box::new(move |s: &mut crate::App, _: &mut rune::Tx| {
            apply_worker_handoff_result(&url, seq, Err("Server connection unavailable.".to_owned()), s);
        }) as crate::jobs::Apply);
        return;
    };
    let url = entry.url.clone();
    let key = url.clone();
    let relays = entry.relays.clone().unwrap_or_default();
    worker_handoff::enable_worker_for_server(key, client_srv, prior_pub, relays, move |res| {
        deliver(Box::new(move |s: &mut crate::App, _: &mut rune::Tx| {
            apply_worker_handoff_result(&url, seq, res, s);
        }) as crate::jobs::Apply);
    });
}

/// `servers.add`: by address, replacing the one saved there; `servers::health` picks up the
/// version bump and checks it afresh. When `worker_enabled` is requested on native, persists
/// `worker_enabled: Some(false)` until serialized handoff succeeds, then updates + persists
/// `worker_server_pub` or surfaces a failure toast.
pub(super) fn add_saved(server: machine::Saved, deliver: Option<HandoffDeliver>) {
    let Some(url) = opencode_kit::servers::key::normalize_server_url(&server.http.url) else { return };
    let want_worker = server.worker_enabled.unwrap_or(false);
    let mut entry = Server {
        url: url.clone(),
        username: server.http.username.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned),
        password: server.http.password.as_ref().map(|pw| pw.expose_secret(str::to_owned)),
        name: server.name,
        label: None,
        auth_token: None,
        worker_enabled: server.worker_enabled,
        relays: server.http.relays,
        p2p_device_id: server.http.p2p_device_id,
        worker_server_pub: None,
    };
    let (saved_entry, prev_worker, prev_inflight, handoff_gen) = with(|r| {
        let prev = match r.list.iter_mut().find(|x| x.url == url) {
            Some(x) => {
                let prev_w = x.worker_enabled;
                if let Some(pw) = x.password.as_mut() {
                    machine::wipe_string(pw);
                }
                entry.label = x.label.take();
                entry.auth_token = x.auth_token;
                if entry.relays.is_none() {
                    entry.relays = x.relays.take();
                }
                if entry.p2p_device_id.is_none() {
                    entry.p2p_device_id = x.p2p_device_id.take();
                }
                entry.worker_server_pub = x.worker_server_pub.take();
                // Keep `workerEnabled: false` until async handoff confirms success.
                #[cfg(not(target_arch = "wasm32"))]
                if want_worker && prev_w != Some(true) {
                    entry.worker_enabled = Some(false);
                }
                *x = entry.clone();
                prev_w
            }
            None => {
                #[cfg(not(target_arch = "wasm32"))]
                if want_worker {
                    entry.worker_enabled = Some(false);
                }
                r.list.push(entry.clone());
                None
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        let was_inflight = r.handoff_inflight.remove(&url);
        #[cfg(target_arch = "wasm32")]
        let was_inflight = false;
        #[cfg(not(target_arch = "wasm32"))]
        let seq = if want_worker || prev == Some(true) || was_inflight {
            if want_worker && deliver.is_some() {
                r.handoff_inflight.insert(url.clone());
            }
            bump_handoff_gen(r, &url)
        } else {
            0
        };
        #[cfg(target_arch = "wasm32")]
        let seq = 0u64;
        bump_version();
        save(&r.list);
        (entry, prev, was_inflight, seq)
    });
    changed();
    #[cfg(not(target_arch = "wasm32"))]
    if want_worker {
        if let Some(deliver) = deliver {
            start_enable_handoff(&saved_entry, handoff_gen, prev_worker == Some(true), deliver);
        }
    } else if prev_worker == Some(true) || prev_inflight {
        worker_handoff::disable_worker_for_server(
            saved_entry.url.clone(),
            registry::server_for(&saved_entry.clone().into_conn()),
            saved_entry.worker_server_pub.clone(),
        );
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (want_worker, saved_entry, prev_worker, prev_inflight, handoff_gen, deliver);
}

/// `servers.remove`.
pub fn remove(url: &str) -> Option<(Server, usize)> {
    let gone = with(|r| {
        let at = r.list.iter().position(|x| x.url == url)?;
        let server = r.list.remove(at);
        #[cfg(not(target_arch = "wasm32"))]
        let had_inflight = r.handoff_inflight.remove(url);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = bump_handoff_gen(r, url);
        #[cfg(target_arch = "wasm32")]
        let had_inflight = false;
        bump_version();
        save(&r.list);
        Some((server, at, had_inflight))
    });
    if gone.is_some() && crate::attended() { crate::send_failed::mark_outbox_sidecar_settled(url); }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((ref server, _, had_inflight)) = gone
        && (server.worker_enabled == Some(true) || server.worker_server_pub.is_some() || had_inflight)
    {
        worker_handoff::disable_worker_for_server(
            server.url.clone(),
            registry::server_for(&server.clone().into_conn()),
            server.worker_server_pub.clone(),
        );
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((ref server, _, _)) = gone { p2p_identity::disconnect_url(&server.url, server.relays.as_deref()); }
    changed();
    gone.map(|(server, at, _)| (server, at))
}

/// A removed server's Undo: listed again at `index`, password and name as they were.
pub fn put_back(s: &crate::App, mut server: Server, index: usize) {
    #[cfg(not(target_arch = "wasm32"))]
    let want_worker = server.worker_enabled == Some(true);
    #[cfg(not(target_arch = "wasm32"))]
    if want_worker {
        server.worker_enabled = Some(false);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let restored = server.clone();
    let seq = with(|r| {
        let url = server.url.clone();
        r.list.retain(|x| x.url != url);
        let at = index.min(r.list.len());
        r.list.insert(at, server);
        #[cfg(not(target_arch = "wasm32"))]
        let seq = if want_worker {
            r.handoff_inflight.insert(url.clone());
            bump_handoff_gen(r, &url)
        } else {
            0
        };
        #[cfg(target_arch = "wasm32")]
        let seq = 0u64;
        bump_version();
        save(&r.list);
        seq
    });
    changed();
    #[cfg(not(target_arch = "wasm32"))]
    if want_worker {
        start_enable_handoff(&restored, seq, true, Box::new(s.deliverer()));
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (s, seq);
}

/// Removes `url` and offers it back via [`ServerRuntimeHost::offer_removed_server_undo`].
pub(super) fn remove_offering_host(host: &mut dyn ServerRuntimeHost, url: &str) {
    if let Some((server, index)) = remove(url) {
        host.offer_removed_server_undo(server, index);
    }
}

/// Unpackaged dev fallback loopback server (`DEFAULT_SERVER` plus optional
/// `OPENCODE_SERVER_PASSWORD`) probed when managed sidecar startup fails without a bundled CLI.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn dev_fallback_server() -> opencode_kit::client::Server {
    let mut plain = opencode_kit::client::Server::anonymous(opencode_kit::client::DEFAULT_SERVER);
    if let Some(pw) = std::env::var_os("OPENCODE_SERVER_PASSWORD")
        .and_then(|v| v.into_string().ok())
        .filter(|p| !p.is_empty())
    {
        plain = plain.with_password(&pw);
    }
    plain
}
