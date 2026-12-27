//! Per-folder `rune` client MCP lifecycle, multi-window connection sharing, and session routing.
//!
//! OpenCode (Rune) attaches one WebSocket per folder that has the active routed session/draft or
//! an actively busy open tab on the connected server (`name=rune`). Unopened sidebar projects and
//! idle background tabs are intentionally excluded because holding a client MCP WebSocket for a
//! directory boots its server location (plugins, file watchers, and configured stdio MCP servers)
//! and its reconnect loop re-boots evicted idle locations. Departed folders remain warm for up to
//! `RECENT_LEAVE_GRACE` (10 s, capped at `MAX_IDLE_GRACE_CONNECTIONS` = 2) while their server
//! stays connected so quick tab switches reuse the live socket. Multiple windows open on the same
//! folder share one [`ClientMcp`] connection through [`RuneMcpHub`], and every incoming
//! `tools/call` is routed by `_meta["ai.opencode/sessionID"]` (and its parent chain) to the
//! window and session tab showing it.

mod parents;
mod router;
mod sync;
pub mod tools;

use std::cell::{Cell, RefCell};
#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeSet;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::client_mcp::{
    ClientMcp, ClientMcpOptions, McpCall, McpResult, RECONNECT_MAX, RECONNECT_MIN, UNSUPPORTED_RETRY,
};
use router::{RouterState, close_later};
use opencode_kit::model::SessionInfo;
use opencode_kit::path;
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rune::{Tx, Waker};
use rustc_hash::FxHashSet;

pub use self::sync::sync_window;
use self::sync::Registration;

pub const MCP_NAME: &str = "rune";
pub const SESSION_NOT_OPEN_ERROR: &str = "This session isn't open in OpenCode (Rune)";
pub const REMOTE_BROWSER_MCP_ERROR: &str =
    "Local browser MCP tools are refused on remote servers to prevent access to the local machine network.";
pub const REMOTE_HOST_CONTROL_MCP_ERROR: &str =
    "Local host settings and knobs MCP tools are refused on remote servers.";
pub const RPC_ATTACHED_BROWSER_MCP_ERROR: &str =
    "This session is attached to the built-in experimental.browser tools; local browser_* MCP tools are refused.";
/// Sent in `initialize.result.instructions` for the attached `rune` client MCP server.
pub const MCP_INSTRUCTIONS: &str = "OpenCode (Rune) UI tools for sessions open in OpenCode (Rune).";

/// Whether an MCP tool name belongs to the legacy local `browser_*` / `browser_cdp` tool family.
pub fn is_browser_tool(name: &str) -> bool {
    name.starts_with("browser_")
}

/// Whether an MCP tool name belongs to the host's local `knobs_*` or `settings_*` tool family.
pub fn is_host_control_tool(name: &str) -> bool {
    name.starts_with("knobs_") || name.starts_with("settings_")
}

/// Whether an MCP tool is strictly local-only and stripped from remote `tools/list`.
pub fn is_local_only_tool(name: &str) -> bool {
    is_browser_tool(name) || is_host_control_tool(name)
}

/// Updates the set of session IDs on `server` for which `window_id` currently suppresses legacy
/// local `browser_*` MCP calls (because those sessions are attached to `experimental.browser` v4
/// or in short transient reconnect).
///
/// Local servers keep `browser_*` listed in `tools/list` so unattached sessions (unopened tabs,
/// subagents, or sessions whose attach failed) can fall back to legacy tools, while attached
/// sessions are refused per session at call time. Remote servers still drop `browser_*` from
/// `tools/list` and refuse every call unconditionally.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_browser_rpc_attached_sessions(
    window_id: u64,
    server: &Server,
    sessions: BTreeSet<String>,
) {
    global_hub().set_browser_rpc_attached_sessions(window_id, server, sessions);
}

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);
static GLOBAL_HUB: OnceLock<Arc<RuneMcpHub>> = OnceLock::new();

type EndpointKey = (String, u64);
type FolderKey = (EndpointKey, String);
type ParkedBusy = HashMap<ServerKey, BTreeMap<String, String>>;

fn global_hub() -> Arc<RuneMcpHub> {
    GLOBAL_HUB.get_or_init(RuneMcpHub::new).clone()
}

fn clean_dir(raw: &str) -> String {
    path::trim(raw.trim()).to_owned()
}

/// Normalized deduplication key for a folder path: on Windows drive/UNC paths, normalizes
/// separators and folds case so tabs referencing the same folder with different casing
/// share one `ClientMcp` WebSocket instead of booting duplicate server locations.
fn folder_key(dir: &str) -> String {
    if !path::windows(dir) {
        return dir.to_owned();
    }
    if dir.is_ascii() {
        let mut out = String::with_capacity(dir.len());
        for ch in dir.chars() {
            out.push(if ch == '\\' { '/' } else { ch.to_ascii_lowercase() });
        }
        return out;
    }
    // Preserve whole-string Unicode case folding (e.g. Greek final sigma: `C:\ΟΣ` -> `c:/ος`).
    let out = dir.to_lowercase();
    if out.contains('\\') {
        out.replace('\\', "/")
    } else {
        out
    }
}

/// Borrowed view of the active window route for MCP folder attachment and routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum McpRoute<'a> {
    Home,
    Draft(&'a str),
    Session { server: &'a ServerKey, id: &'a str },
}

/// Borrowed view of one open tab for zero-allocation MCP sync fingerprinting and folder discovery.
#[derive(Clone, Copy, Debug)]
pub struct McpTab<'a> {
    pub id: &'a str,
    pub directory: &'a str,
    pub server: &'a ServerKey,
    /// True while this tab's session family is actively running, queued, or awaiting permission.
    pub busy: bool,
}

/// Object-safe host boundary for per-window `rune` client MCP registration, polling, and tool dispatch.
pub trait RuneMcpHost: opencode_kernel::AppEnv {
    fn rune_mcp(&self) -> &WindowMcp;
    fn rune_mcp_mut(&mut self) -> &mut WindowMcp;

    fn is_launch_waiting(&self) -> bool { false }
    fn is_stage(&self) -> bool { false }
    /// Whether `--client-mcp` was passed (headless mode only attaches against non-default servers).
    fn client_mcp_flag(&self) -> bool { false }
    /// Active live server and whether write/send operations are allowed (`allow_send`).
    fn live_server(&self) -> Option<(&Server, bool)>;

    fn route(&self) -> McpRoute<'_>;
    fn draft_dir(&self) -> &str;
    fn tab_count(&self) -> usize;
    fn tab_at(&self, index: usize) -> Option<McpTab<'_>>;
    /// Collects all open tabs in one pass so hosts can precompute busy roots once (`O(R + I + P + T)`).
    fn collect_tabs(&self) -> Vec<McpTab<'_>> {
        (0..self.tab_count()).filter_map(|i| self.tab_at(i)).collect()
    }
    fn sessions(&self) -> &[SessionInfo];
    fn session(&self, id: &str) -> Option<&SessionInfo>;
    fn sessions_version(&self) -> (u64, u64);
    fn root_of<'a>(&'a self, id: &'a str) -> &'a str { id }
    fn active_server(&self) -> &ServerKey;

    /// Returns `Some(reason)` when local `browser_*` / `browser_cdp` MCP tools must be refused for
    /// `session_id` (remote server without tunnel confinement, or session/server attached via
    /// `experimental.browser` v4 RPC).
    fn browser_mcp_refusal(&self, _session_id: &str) -> Option<&'static str> { None }
    /// Returns `Some(reason)` when local host `knobs_*` / `settings_*` MCP tools must be refused
    /// (remote server without local same-machine confinement).
    fn host_control_mcp_refusal(&self) -> Option<&'static str> { None }
    /// Dispatches an incoming `tools/call` to the plugin owning it; returns `Some(call)` when no
    /// plugin handles the tool so `tools::execute` responds with `"Unknown tool: ..."`.
    fn dispatch_mcp_call(&mut self, _session_id: &str, call: McpCall, _tx: &mut Tx) -> Option<McpCall> { Some(call) }
    /// Expires timed-out in-flight plugin MCP calls; returns `true` when state changed.
    fn expire_plugin_calls(&mut self, _tx: &mut Tx) -> bool { false }
}

pub struct RoutedCall {
    pub target_session: String,
    pub call: McpCall,
    pub(super) folder: FolderKey,
}

/// What one window serves on one server. A window holds one for each server it has tabs on: the
/// active server routes calls, while parked servers keep `open_roots` empty (never dispatching
/// cross-server into the active server's host) and keep `folders` only for actively busy tabs.
struct WindowEntry {
    /// The server as the window's runtime names it (its tabs' `server`).
    runtime: ServerKey,
    server: Option<Server>,
    /// Maps normalized [`folder_key`] to the cleaned directory path sent to the server.
    folders: BTreeMap<String, String>,
    routed_exact: Option<String>,
    routed_root: Option<String>,
    open_roots: HashSet<String>,
    known_parents: parents::KnownParents,
    tx: Sender<RoutedCall>,
    waker: Waker,
}

/// Leave grace window keeping a recently departed folder's `client-mcp` WebSocket warm so quick
/// tab switches across folders reuse the live socket instead of closing with HTTP `499`.
const RECENT_LEAVE_GRACE: Duration = Duration::from_secs(10);

/// Maximum number of departed folder connections kept warm in leave grace at once; when exceeded,
/// the oldest `left_at` entries are evicted immediately.
const MAX_IDLE_GRACE_CONNECTIONS: usize = 2;

/// One open per-folder `ClientMcp` connection and its leave-grace timestamp (`None` while wanted).
struct ConnectionEntry {
    conn: ClientMcp,
    was_suppressed: bool,
    left_at: Option<Instant>,
}
struct HubInner {
    /// Per window, per server it has tabs on.
    windows: HashMap<(u64, EndpointKey), WindowEntry>,
    /// Open connections (active or in leave grace) and their last pushed catalog suppression.
    connections: HashMap<FolderKey, ConnectionEntry>,
    /// Earliest `left_at + RECENT_LEAVE_GRACE` across connections currently in leave grace.
    next_grace_due: Option<Instant>,
    /// Registered window IDs currently resting (`App::on_rest`); idle grace connections are only
    /// dropped on rest once every registered window is resting.
    rested_windows: FxHashSet<u64>,
    /// Explicit lifecycle for the single shared `desktop-rune-mcp-router` service.
    router: RouterState,
    /// Per `(window_id, EndpointKey)` set of session IDs actively suppressing legacy `browser_*`
    /// calls because `experimental.browser` v4 is attached (or in short transient reconnect).
    #[cfg(not(target_arch = "wasm32"))]
    browser_rpc_attached: HashMap<(u64, EndpointKey), BTreeSet<String>>,
    /// `(provider_configured, tools::generation())` the open connections and `catalog` listed.
    tools_key: (bool, u64),
    /// Cached tool catalog (and lazy remote-filtered slice) for `tools_key`.
    catalog: tools::LazyCatalog,
    reconnect_min: Duration,
    reconnect_max: Duration,
    unsupported_retry: Duration,
}

/// Coordinates per-folder `rune` client MCP WebSockets across all open windows in the process.
pub struct RuneMcpHub {
    inner: Mutex<HubInner>,
    /// Lock-free mirror of `inner.next_grace_due.is_some()` so quiet ticks skip locking `inner`.
    has_grace: AtomicBool,
    /// Lock-free mirror of `!inner.rested_windows.is_empty()` so resume checks skip locking `inner`.
    has_rested: AtomicBool,
}

impl RuneMcpHub {
    pub fn new() -> Arc<Self> {
        Self::with_timings(RECONNECT_MIN, RECONNECT_MAX, UNSUPPORTED_RETRY)
    }

    pub fn with_timings(reconnect_min: Duration, reconnect_max: Duration, unsupported_retry: Duration) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(HubInner {
                windows: HashMap::new(),
                connections: HashMap::new(),
                next_grace_due: None,
                rested_windows: FxHashSet::default(),
                router: RouterState::Stopped,
                #[cfg(not(target_arch = "wasm32"))]
                browser_rpc_attached: HashMap::new(),
                tools_key: tools::catalog_key(),
                catalog: tools::LazyCatalog::default(),
                reconnect_min,
                reconnect_max,
                unsupported_retry,
            }),
            has_grace: AtomicBool::new(false),
            has_rested: AtomicBool::new(false),
        })
    }

    /// Updates `(window_id, server)`'s per-session `experimental.browser` v4 suppression set.
    /// An empty set clears the window's entry for `server`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_browser_rpc_attached_sessions(
        self: &Arc<Self>,
        window_id: u64,
        server: &Server,
        sessions: BTreeSet<String>,
    ) {
        let ep = server.endpoint_key();
        let mut inner = lock(&self.inner);
        if sessions.is_empty() {
            inner.browser_rpc_attached.remove(&(window_id, ep));
        } else {
            inner.browser_rpc_attached.insert((window_id, ep), sessions);
        }
    }

    /// Returns `true` only when `folder` has an open connection that is not in leave grace.
    pub(super) fn is_connection_active(&self, folder: &FolderKey) -> bool {
        let inner = lock(&self.inner);
        inner.connections.get(folder).is_some_and(|entry| entry.left_at.is_none())
    }

    /// Revalidates immediately before UI-thread dispatch that `folder` is still actively attached
    /// (not in leave grace) and still wanted by `window_id`.
    fn is_folder_active_for_window(&self, window_id: u64, folder: &FolderKey) -> bool {
        let inner = lock(&self.inner);
        inner.connections.get(folder).is_some_and(|entry| entry.left_at.is_none())
            && inner
                .windows
                .get(&(window_id, folder.0.clone()))
                .is_some_and(|win| win.folders.contains_key(&folder.1))
    }

    fn is_remote_endpoint(&self, server: &Server) -> bool {
        if !server.is_local() {
            return true;
        }
        let inner = lock(&self.inner);
        let ep = server.endpoint_key();
        inner.windows.iter().any(|((_, k), win)| *k == ep && !win.runtime.is_sidecar())
    }

    fn host_control_tools_refusal(&self, server: &Server) -> Option<&'static str> {
        self.is_remote_endpoint(server).then_some(REMOTE_HOST_CONTROL_MCP_ERROR)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn browser_tools_refusal(&self, server: &Server, session_id: Option<&str>) -> Option<&'static str> {
        if self.is_remote_endpoint(server) {
            return Some(REMOTE_BROWSER_MCP_ERROR);
        }
        let sid = session_id.filter(|s| !s.is_empty())?;
        let inner = lock(&self.inner);
        let ep = server.endpoint_key();
        let attached = inner
            .browser_rpc_attached
            .iter()
            .any(|((_, k), sessions)| *k == ep && sessions.contains(sid));
        attached.then_some(RPC_ATTACHED_BROWSER_MCP_ERROR)
    }
    #[cfg(target_arch = "wasm32")] fn browser_tools_refusal(&self, server: &Server) -> Option<&'static str> { self.is_remote_endpoint(server).then_some(REMOTE_BROWSER_MCP_ERROR) }

    /// The window shows `entry`'s server now. Entries for parked servers still in `keep` clear
    /// `routed_*` and `open_roots` (preventing cross-server dispatch into the active server's host)
    /// and retain `folders` only for actively busy tabs (clearing `folders` on idle parked servers
    /// so dead `opencode-mcp-rune` connections close); entries outside `keep` are removed along
    /// with their connections.
    fn update_window(
        self: &Arc<Self>,
        window_id: u64,
        entry: WindowEntry,
        keep: &HashSet<ServerKey>,
        parked_busy: &ParkedBusy,
        retired: Vec<parents::ParentsMap>,
    ) {
        let (to_drop, old_entry, dropped) = {
            let mut inner = lock(&self.inner);
            let Some(key) = entry.server.as_ref().map(Server::endpoint_key) else {
                drop(inner);
                return close_later(Vec::new(), [entry], retired);
            };
            if inner.rested_windows.remove(&window_id) {
                self.has_rested.store(!inner.rested_windows.is_empty(), Ordering::Release);
            }
            let dropped = take_windows(&mut inner.windows, |w, k, win| {
                w == window_id && (!keep.contains(&win.runtime) || (win.runtime == entry.runtime && *k != key))
            });
            let mut superseded: Vec<EndpointKey> = Vec::new();
            for old in &dropped {
                if let Some(old_ep) = old.server.as_ref().map(Server::endpoint_key) {
                    #[cfg(not(target_arch = "wasm32"))]
                    inner.browser_rpc_attached.remove(&(window_id, old_ep.clone()));
                    if old.runtime == entry.runtime && old_ep != key {
                        superseded.push(old_ep);
                    }
                }
            }
            let mut parked_changed = false;
            for win in inner.windows.iter_mut().filter_map(|((w, k), win)| (*w == window_id && *k != key).then_some(win)) {
                win.routed_exact = None;
                win.routed_root = None;
                win.open_roots.clear();
                match parked_busy.get(&win.runtime) {
                    Some(busy_folders) => {
                        if win.folders != *busy_folders {
                            win.folders = busy_folders.clone();
                            parked_changed = true;
                        }
                    }
                    None => {
                        if !win.folders.is_empty() {
                            win.folders.clear();
                            parked_changed = true;
                        }
                    }
                }
            }
            let now = Instant::now();
            let needs_reconcile = !dropped.is_empty()
                || parked_changed
                || inner.tools_key != tools::catalog_key()
                || inner.next_grace_due.is_some_and(|due| now >= due)
                || inner.windows.get(&(window_id, key.clone())).is_none_or(|prev| {
                    prev.runtime.is_sidecar() != entry.runtime.is_sidecar()
                        || prev.server.as_ref().map(Server::is_local) != entry.server.as_ref().map(Server::is_local)
                        || prev.folders != entry.folders
                });
            let old_entry = inner.windows.insert((window_id, key), entry);
            let to_drop = if needs_reconcile { Self::reconcile_locked(self, &mut inner, now, true, &superseded) } else { Vec::new() };
            (to_drop, old_entry, dropped)
        };
        close_later(to_drop, old_entry.into_iter().chain(dropped), retired);
    }

    fn update_parents(&self, window_id: u64, endpoint: &EndpointKey, next: parents::KnownParents, mut retired: Vec<parents::ParentsMap>) -> bool {
        let old = {
            let mut inner = lock(&self.inner);
            let Some(win) = inner.windows.get_mut(&(window_id, endpoint.clone())) else {
                drop(inner);
                close_later(Vec::new(), std::iter::empty(), retired);
                return false;
            };
            std::mem::replace(&mut win.known_parents, next)
        };
        parents::collect_retirable(old, &mut retired);
        close_later(Vec::new(), std::iter::empty(), retired);
        true
    }

    fn remove_window(self: &Arc<Self>, window_id: u64, retired: Vec<parents::ParentsMap>) {
        let (to_drop, dropped) = {
            let mut inner = lock(&self.inner);
            if inner.rested_windows.remove(&window_id) {
                self.has_rested.store(!inner.rested_windows.is_empty(), Ordering::Release);
            }
            #[cfg(not(target_arch = "wasm32"))]
            inner.browser_rpc_attached.retain(|(w, _), _| *w != window_id);
            let dropped = take_windows(&mut inner.windows, |w, _, _| w == window_id);
            if dropped.is_empty() && (!inner.windows.is_empty() || inner.next_grace_due.is_none()) {
                drop(inner);
                return close_later(Vec::new(), dropped, retired);
            }
            let allow_grace = inner.windows.keys().any(|(w, _)| !inner.rested_windows.contains(w));
            (Self::reconcile_locked(self, &mut inner, Instant::now(), allow_grace, &[]), dropped)
        };
        close_later(to_drop, dropped, retired);
    }

    fn sweep_grace(self: &Arc<Self>, now: Instant, drop_all: bool) -> Option<Instant> {
        if !self.has_grace.load(Ordering::Acquire) {
            return None;
        }
        let (to_drop, next_due) = {
            let mut inner = lock(&self.inner);
            if !drop_all && inner.next_grace_due.is_none_or(|due| now < due) {
                return inner.next_grace_due;
            }
            let to_drop = Self::reconcile_locked(self, &mut inner, now, !drop_all, &[]);
            (to_drop, inner.next_grace_due)
        };
        close_later(to_drop, std::iter::empty(), Vec::new());
        next_due
    }

    fn mark_window_active_id(&self, window_id: u64) {
        if !self.has_rested.load(Ordering::Acquire) {
            return;
        }
        let mut inner = lock(&self.inner);
        if inner.rested_windows.remove(&window_id) {
            self.has_rested.store(!inner.rested_windows.is_empty(), Ordering::Release);
        }
    }

    fn drop_idle_grace_for_window(self: &Arc<Self>, window_id: u64, now: Instant) -> bool {
        let to_drop = {
            let mut inner = lock(&self.inner);
            if !inner.windows.keys().any(|(w, _)| *w == window_id) {
                return false;
            }
            if inner.rested_windows.insert(window_id) {
                self.has_rested.store(true, Ordering::Release);
            }
            if inner.next_grace_due.is_none() {
                return true;
            }
            let all_rested = inner.windows.keys().all(|(w, _)| inner.rested_windows.contains(w));
            if !all_rested && inner.next_grace_due.is_none_or(|due| now < due) {
                return true;
            }
            Self::reconcile_locked(self, &mut inner, now, !all_rested, &[])
        };
        close_later(to_drop, std::iter::empty(), Vec::new());
        true
    }

    fn reconcile_locked(
        hub: &Arc<Self>,
        inner: &mut HubInner,
        now: Instant,
        allow_grace: bool,
        superseded: &[EndpointKey],
    ) -> Vec<ClientMcp> {
        let mut wanted: HashMap<FolderKey, (Server, String)> = HashMap::new();
        let mut active_endpoints: HashSet<EndpointKey> = HashSet::new();
        let mut remote_endpoints: HashSet<EndpointKey> = HashSet::new();
        let mut windows: Vec<_> = inner.windows.iter().collect();
        windows.sort_unstable_by(|(ka, _), (kb, _)| ka.cmp(kb));
        for (_, win) in windows {
            let Some(srv) = &win.server else { continue };
            let ep = srv.endpoint_key();
            if !superseded.contains(&ep) {
                active_endpoints.insert(ep.clone());
            }
            if !win.runtime.is_sidecar() || !srv.is_local() {
                remote_endpoints.insert(ep.clone());
            }
            for (norm_key, dir) in &win.folders {
                if !dir.is_empty() {
                    wanted
                        .entry((ep.clone(), norm_key.clone()))
                        .or_insert_with(|| (srv.clone(), dir.clone()));
                }
            }
        }

        let mut removed = Vec::new();
        let tools_key = tools::catalog_key();
        let retool = std::mem::replace(&mut inner.tools_key, tools_key) != tools_key;
        if retool {
            inner.catalog = tools::LazyCatalog::default();
        }
        // Drop local-only `browser_*`, `knobs_*`, and `settings_*` tools from `tools/list` on
        // remote servers (same-machine security boundary). Keep `browser_*` listed on local servers
        // so unattached sessions (unopened tabs, subagents, failed attaches) can fall back to them,
        // while attached sessions are refused per session at call time.
        let suppress_for = |ep: &EndpointKey| -> bool { remote_endpoints.contains(ep) };

        // OpenCode's attached MCP client refreshes on `notifications/tools/list_changed`
        // (`packages/core/src/mcp/index.ts` `attach`), so open connections announce the new list
        // in place and keep calls in flight; reconnect only when a client lacks `list_changed`.
        let mut stale: Vec<FolderKey> = Vec::new();
        let mut grace: Vec<(FolderKey, Instant)> = Vec::new();
        for (k, entry) in &mut inner.connections {
            let in_wanted = wanted.contains_key(k);
            if in_wanted {
                entry.left_at = None;
            } else {
                if !allow_grace || !active_endpoints.contains(&k.0) {
                    stale.push(k.clone());
                    continue;
                }
                let left = *entry.left_at.get_or_insert(now);
                if now.saturating_duration_since(left) >= RECENT_LEAVE_GRACE {
                    stale.push(k.clone());
                    continue;
                }
            }
            let want_suppressed = suppress_for(&k.0);
            if retool || entry.was_suppressed != want_suppressed {
                if entry.conn.set_tools(inner.catalog.get(want_suppressed)) {
                    entry.was_suppressed = want_suppressed;
                } else {
                    stale.push(k.clone());
                    continue;
                }
            }
            if !in_wanted
                && let Some(left) = entry.left_at
            {
                grace.push((k.clone(), left));
            }
        }
        if grace.len() > MAX_IDLE_GRACE_CONNECTIONS {
            grace.sort_by(|(ka, ta), (kb, tb)| ta.cmp(tb).then_with(|| ka.cmp(kb)));
            let overflow = grace.len() - MAX_IDLE_GRACE_CONNECTIONS;
            stale.extend(grace.drain(..overflow).map(|(k, _)| k));
        }
        for k in stale {
            if let Some(entry) = inner.connections.remove(&k) {
                removed.push(entry.conn);
            }
        }

        let next_due = inner
            .connections
            .values()
            .filter_map(|entry| entry.left_at.map(|left| left + RECENT_LEAVE_GRACE))
            .min();
        inner.next_grace_due = next_due;
        hub.has_grace.store(next_due.is_some(), Ordering::Release);

        if wanted.is_empty() && inner.connections.is_empty() {
            inner.router.stop();
        }

        for (key, (srv, dir)) in wanted {
            if inner.connections.contains_key(&key) {
                continue;
            }
            let call_tx = inner.router.ensure_running(hub);

            let suppress = suppress_for(&key.0);
            let mut opts =
                ClientMcpOptions::new(MCP_NAME, dir, inner.catalog.get(suppress)).with_instructions(MCP_INSTRUCTIONS);
            let fast_local = srv.is_local() && inner.reconnect_min == RECONNECT_MIN && inner.reconnect_max == RECONNECT_MAX;
            opts.reconnect_min = if fast_local { Duration::from_millis(150) } else { inner.reconnect_min };
            opts.reconnect_max = if fast_local { Duration::from_secs(2) } else { inner.reconnect_max };
            opts.unsupported_retry = inner.unsupported_retry;

            // `ClientMcpStatus` transitions are unobserved; incoming `tools/call` requests wake
            // the target window directly inside `route` via `win.waker`.
            let conn = srv.connect_client_mcp_routed(opts, call_tx, Arc::new(|| {}));
            inner.connections.insert(key, ConnectionEntry { conn, was_suppressed: suppress, left_at: None });
        }

        removed
    }
}

/// Per-window client MCP state stored on the window host.
pub struct WindowMcp {
    window_id: u64,
    hub: Arc<RuneMcpHub>,
    waker: Waker,
    tx: Sender<RoutedCall>,
    rx: Receiver<RoutedCall>,
    /// Lock-free mail flag set by the wrapped router waker after every `tx.send(...)` so quiet
    /// ticks skip `mpsc::Receiver::try_recv()` when zero routed MCP calls are queued.
    has_mail: Arc<AtomicBool>,
    /// Internal sync state in interior-mutable cells so poll skips no-op `Tracked` slot bumps.
    registration: Cell<Registration>,
    parents: RefCell<parents::ParentsCache>,
    force_enabled: bool,
}

impl WindowMcp {
    pub fn window_id(&self) -> u64 { self.window_id }
    pub fn force_enabled(&self) -> bool { self.force_enabled }
    pub fn set_force_enabled(&mut self, enabled: bool) { self.force_enabled = enabled; }
    /// Whether `(endpoint, directory)` is actively attached (not in leave grace) and wanted by
    /// this window, matching `dispatch_routed`'s pre-dispatch check.
    pub fn is_folder_active(&self, endpoint: &(String, u64), directory: &str) -> bool {
        let folder: FolderKey = (endpoint.clone(), folder_key(&clean_dir(directory)));
        self.hub.is_folder_active_for_window(self.window_id, &folder)
    }
    fn remove_from_hub(&self) {
        let mut retired = Vec::new();
        self.parents.borrow_mut().clear(&mut retired);
        self.hub.remove_window(self.window_id, retired);
    }
}

impl Default for WindowMcp {
    fn default() -> Self {
        let (tx, rx) = channel();
        let has_mail = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&has_mail);
        Self {
            window_id: NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed),
            hub: global_hub(),
            waker: Arc::new(move || {
                flag.store(true, Ordering::SeqCst);
            }),
            tx,
            rx,
            has_mail,
            registration: Cell::new(Registration::Absent),
            parents: RefCell::new(parents::ParentsCache::default()),
            force_enabled: false,
        }
    }
}

impl Drop for WindowMcp {
    fn drop(&mut self) { self.remove_from_hub(); }
}

pub fn setup_rune_mcp(host: &mut dyn RuneMcpHost, waker: Waker) {
    let flag = Arc::clone(&host.rune_mcp().has_mail);
    host.rune_mcp_mut().waker = Arc::new(move || {
        flag.store(true, Ordering::SeqCst);
        waker();
    });
    close_rune_mcp(host);
    sync_window(host);
}

pub fn close_rune_mcp(host: &mut dyn RuneMcpHost) {
    let mcp = host.rune_mcp();
    mcp.remove_from_hub();
    mcp.registration.set(Registration::Absent);
}

/// Lock-free O(1) check for whether any departed `client-mcp` connection is currently in leave grace.
#[inline]
pub fn has_idle_grace(host: &dyn RuneMcpHost) -> bool {
    host.rune_mcp().hub.has_grace.load(Ordering::Acquire)
}

/// Drops any leave-grace `client-mcp` connections whose `RECENT_LEAVE_GRACE` window has elapsed at
/// `now`, returning the earliest remaining expiry deadline (if any).
pub fn sweep_expired_grace(host: &dyn RuneMcpHost, now: Instant) -> Option<Instant> {
    host.rune_mcp().hub.sweep_grace(now, false)
}

/// Marks the calling window as resting and drops all leave-grace `client-mcp` connections once
/// every registered window is resting. Returns `true` if the window was registered (a no-op
/// returning `false` for unregistered windows so they never evict another window's leave grace).
pub fn drop_idle_grace(host: &dyn RuneMcpHost) -> bool {
    let mcp = host.rune_mcp();
    mcp.hub.drop_idle_grace_for_window(mcp.window_id, Instant::now())
}

/// Clears the calling window's resting flag on real activity/resume (lock-free when no window is
/// resting) so another window resting later will not prematurely evict unexpired grace.
pub fn mark_window_active(host: &dyn RuneMcpHost) {
    let mcp = host.rune_mcp();
    mcp.hub.mark_window_active_id(mcp.window_id);
}

/// Lock-free O(1) check for whether any routed MCP call may be waiting on `WindowMcp::rx`.
#[inline]
pub fn has_pending_mail(host: &dyn RuneMcpHost) -> bool {
    host.rune_mcp().has_mail.load(Ordering::Acquire)
}

/// Non-blocking pop of one queued incoming routed MCP call, if any.
pub fn try_recv_call(host: &dyn RuneMcpHost) -> Option<RoutedCall> {
    let mcp = host.rune_mcp();
    if !mcp.has_mail.load(Ordering::Acquire) {
        return None;
    }
    match mcp.rx.try_recv() {
        Ok(call) => Some(call),
        Err(_) => {
            mcp.has_mail.swap(false, Ordering::SeqCst);
            match mcp.rx.try_recv() {
                Ok(call) => {
                    mcp.has_mail.store(true, Ordering::SeqCst);
                    Some(call)
                }
                Err(_) => None,
            }
        }
    }
}

/// Executes an already-popped routed MCP call (`first`), drains any remaining queued calls, and
/// expires timed-out plugin calls without re-running `sync_window`.
fn dispatch_routed(host: &mut dyn RuneMcpHost, routed: RoutedCall, tx: &mut Tx) -> bool {
    let mcp = host.rune_mcp();
    if !mcp.hub.is_folder_active_for_window(mcp.window_id, &routed.folder) {
        routed.call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
        return false;
    }
    tools::execute(host, &routed.target_session, routed.call, tx);
    true
}

pub fn finish_poll_calls(host: &mut dyn RuneMcpHost, first: Option<RoutedCall>, tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(routed) = first {
        changed |= dispatch_routed(host, routed, tx);
        loop {
            while let Ok(routed) = host.rune_mcp().rx.try_recv() {
                changed |= dispatch_routed(host, routed, tx);
            }
            host.rune_mcp().has_mail.swap(false, Ordering::SeqCst);
            match host.rune_mcp().rx.try_recv() {
                Ok(routed) => {
                    host.rune_mcp().has_mail.store(true, Ordering::SeqCst);
                    changed |= dispatch_routed(host, routed, tx);
                }
                Err(_) => break,
            }
        }
    }
    changed | host.expire_plugin_calls(tx)
}

/// Drains incoming routed MCP calls and expires timed-out plugin calls without re-running `sync_window`.
pub fn poll_calls_only(host: &mut dyn RuneMcpHost, tx: &mut Tx) -> bool {
    let first = try_recv_call(host);
    finish_poll_calls(host, first, tx)
}

fn take_windows(
    windows: &mut HashMap<(u64, EndpointKey), WindowEntry>,
    mut pred: impl FnMut(u64, &EndpointKey, &WindowEntry) -> bool,
) -> Vec<WindowEntry> {
    let keys: Vec<_> = windows.iter().filter(|((w, k), win)| pred(*w, k, win)).map(|(k, _)| k.clone()).collect();
    keys.into_iter().filter_map(|k| windows.remove(&k)).collect()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
