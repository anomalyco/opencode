//! Per-folder `rune` client MCP lifecycle, multi-window connection sharing, and session routing.
//!
//! OpenCode (Rune) attaches one WebSocket per folder that has the active routed session/draft or
//! an actively busy open tab on the connected server (`name=rune`). Unopened sidebar projects and
//! idle background tabs are intentionally excluded because holding a client MCP WebSocket for a
//! directory boots its server location (plugins, file watchers, and configured stdio MCP servers)
//! and its reconnect loop re-boots evicted idle locations. Multiple windows open on the same
//! folder share one [`ClientMcp`] connection through [`RuneMcpHub`], and every incoming
//! `tools/call` is routed by `_meta["ai.opencode/sessionID"]` (and its parent chain) to the
//! window and session tab showing it.

mod parents;
mod router;
pub mod tools;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use opencode_kit::client::{DEFAULT_SERVER, Server};
use opencode_kit::client_mcp::{
    ClientMcp, ClientMcpOptions, McpCall, RECONNECT_MAX, RECONNECT_MIN, UNSUPPORTED_RETRY,
};
use router::{RouterState, close_later};
use opencode_kit::model::SessionInfo;
use opencode_kit::path;
use opencode_kit::servers::ServerKey;
use rune::{Tx, Waker};
use rustc_hash::{FxHashMap, FxHashSet};

pub const MCP_NAME: &str = "rune";
pub const SESSION_NOT_OPEN_ERROR: &str = "This session isn't open in OpenCode (Rune)";
pub const REMOTE_BROWSER_MCP_ERROR: &str =
    "Local browser MCP tools are refused on remote servers to prevent access to the local machine network.";
pub const REMOTE_HOST_CONTROL_MCP_ERROR: &str =
    "Local host settings and knobs MCP tools are refused on remote servers.";
pub const RPC_ATTACHED_BROWSER_MCP_ERROR: &str =
    "This session is attached to the built-in experimental.browser tools; local browser_* MCP tools are refused.";
/// Sent in `initialize.result.instructions` for forward compatibility when OpenCode surfaces
/// instructions from attached client MCP sockets alongside configured MCP servers.
pub const MCP_INSTRUCTIONS: &str = "OpenCode (Rune) UI tools for sessions open in OpenCode (Rune). Load the `rune-ui` skill before writing ```ui outlines.";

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
type ParkedBusy = FxHashMap<ServerKey, BTreeMap<String, String>>;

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
    open_roots: FxHashSet<String>,
    known_parents: parents::KnownParents,
    tx: Sender<RoutedCall>,
    waker: Waker,
}

struct HubInner {
    /// Per window, per server it has tabs on.
    windows: FxHashMap<(u64, EndpointKey), WindowEntry>,
    /// Open connections and whether `browser_*` tools were suppressed in the last pushed catalog.
    connections: FxHashMap<FolderKey, (ClientMcp, bool)>,
    /// Explicit lifecycle for the single shared `desktop-rune-mcp-router` service.
    router: RouterState,
    /// Per `(window_id, EndpointKey)` set of session IDs actively suppressing legacy `browser_*`
    /// calls because `experimental.browser` v4 is attached (or in short transient reconnect).
    browser_rpc_attached: FxHashMap<(u64, EndpointKey), BTreeSet<String>>,
    /// The plugin tools generation the open connections listed (`tools::generation`).
    tools_generation: u64,
    reconnect_min: Duration,
    reconnect_max: Duration,
    unsupported_retry: Duration,
}

/// Coordinates per-folder `rune` client MCP WebSockets across all open windows in the process.
pub struct RuneMcpHub {
    inner: Mutex<HubInner>,
}

impl RuneMcpHub {
    pub fn new() -> Arc<Self> {
        Self::with_timings(RECONNECT_MIN, RECONNECT_MAX, UNSUPPORTED_RETRY)
    }

    pub fn with_timings(reconnect_min: Duration, reconnect_max: Duration, unsupported_retry: Duration) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(HubInner {
                windows: FxHashMap::default(),
                connections: FxHashMap::default(),
                router: RouterState::Stopped,
                browser_rpc_attached: FxHashMap::default(),
                tools_generation: tools::generation(),
                reconnect_min,
                reconnect_max,
                unsupported_retry,
            }),
        })
    }

    /// Updates `(window_id, server)`'s per-session `experimental.browser` v4 suppression set.
    /// An empty set clears the window's entry for `server`.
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

    /// The window shows `entry`'s server now. Entries for parked servers still in `keep` clear
    /// `routed_*` and `open_roots` (preventing cross-server dispatch into the active server's host)
    /// and retain `folders` only for actively busy tabs (clearing `folders` on idle parked servers
    /// so dead `opencode-mcp-rune` connections close); entries outside `keep` are removed along
    /// with their connections.
    fn update_window(
        self: &Arc<Self>,
        window_id: u64,
        entry: WindowEntry,
        keep: &FxHashSet<ServerKey>,
        parked_busy: &ParkedBusy,
        retired: Vec<parents::ParentsMap>,
    ) {
        let (to_drop, old_entry, dropped) = {
            let mut inner = lock(&self.inner);
            let Some(key) = entry.server.as_ref().map(Server::endpoint_key) else {
                drop(inner);
                return close_later(Vec::new(), [entry], retired);
            };
            let dropped = take_windows(&mut inner.windows, |w, win| w == window_id && !keep.contains(&win.runtime));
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
            let needs_reconcile = !dropped.is_empty()
                || parked_changed
                || inner.tools_generation != tools::generation()
                || inner.windows.get(&(window_id, key.clone())).is_none_or(|prev| {
                    prev.runtime.is_sidecar() != entry.runtime.is_sidecar()
                        || prev.server.as_ref().map(Server::is_local) != entry.server.as_ref().map(Server::is_local)
                        || prev.folders != entry.folders
                });
            let old_entry = inner.windows.insert((window_id, key), entry);
            let to_drop = if needs_reconcile { Self::reconcile_locked(self, &mut inner) } else { Vec::new() };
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
            inner.browser_rpc_attached.retain(|(w, _), _| *w != window_id);
            let dropped = take_windows(&mut inner.windows, |w, _| w == window_id);
            if dropped.is_empty() {
                drop(inner);
                return close_later(Vec::new(), dropped, retired);
            }
            (Self::reconcile_locked(self, &mut inner), dropped)
        };
        close_later(to_drop, dropped, retired);
    }

    fn reconcile_locked(hub: &Arc<Self>, inner: &mut HubInner) -> Vec<ClientMcp> {
        let mut wanted: FxHashMap<FolderKey, (Server, String)> = FxHashMap::default();
        let mut remote_endpoints: FxHashSet<EndpointKey> = FxHashSet::default();
        for win in inner.windows.values() {
            let Some(srv) = &win.server else { continue };
            let ep = srv.endpoint_key();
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
        let generation = tools::generation();
        let retool = std::mem::replace(&mut inner.tools_generation, generation) != generation;
        let mut catalog = tools::LazyCatalog::default();
        // Drop local-only `browser_*`, `knobs_*`, and `settings_*` tools from `tools/list` on
        // remote servers (same-machine security boundary). Keep `browser_*` listed on local servers
        // so unattached sessions (unopened tabs, subagents, failed attaches) can fall back to them,
        // while attached sessions are refused per session at call time.
        let suppress_for = |ep: &EndpointKey| -> bool { remote_endpoints.contains(ep) };

        // OpenCode's attached MCP client refreshes on `notifications/tools/list_changed`
        // (`packages/core/src/mcp/index.ts` `attach`), so open connections announce the new list
        // in place and keep calls in flight; reconnect only when a client lacks `list_changed`.
        let mut stale: Vec<FolderKey> = Vec::new();
        for (k, (conn, was_suppressed)) in &mut inner.connections {
            if !wanted.contains_key(k) {
                stale.push(k.clone());
                continue;
            }
            let want_suppressed = suppress_for(&k.0);
            if retool || *was_suppressed != want_suppressed {
                if conn.set_tools(catalog.get(want_suppressed)) {
                    *was_suppressed = want_suppressed;
                } else {
                    stale.push(k.clone());
                }
            }
        }
        for k in stale {
            if let Some((conn, _)) = inner.connections.remove(&k) {
                removed.push(conn);
            }
        }

        if wanted.is_empty() {
            inner.router.stop();
        }

        for (key, (srv, dir)) in wanted {
            if inner.connections.contains_key(&key) {
                continue;
            }
            let call_tx = inner.router.ensure_running(hub);

            let suppress = suppress_for(&key.0);
            let mut opts = ClientMcpOptions::new(MCP_NAME, dir, catalog.get(suppress)).with_instructions(MCP_INSTRUCTIONS);
            let fast_local = srv.is_local() && inner.reconnect_min == RECONNECT_MIN && inner.reconnect_max == RECONNECT_MAX;
            opts.reconnect_min = if fast_local { Duration::from_millis(150) } else { inner.reconnect_min };
            opts.reconnect_max = if fast_local { Duration::from_secs(2) } else { inner.reconnect_max };
            opts.unsupported_retry = inner.unsupported_retry;

            // `ClientMcpStatus` transitions are unobserved; incoming `tools/call` requests wake
            // the target window directly inside `route` via `win.waker`.
            let conn = srv.connect_client_mcp_routed(opts, call_tx, Arc::new(|| {}));
            inner.connections.insert(key, (conn, suppress));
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
    /// Internal sync state in interior-mutable cells so poll skips no-op `Tracked` slot bumps.
    registration: Cell<Registration>,
    parents: RefCell<parents::ParentsCache>,
    force_enabled: bool,
}

impl WindowMcp {
    pub fn window_id(&self) -> u64 { self.window_id }
    pub fn force_enabled(&self) -> bool { self.force_enabled }
    pub fn set_force_enabled(&mut self, enabled: bool) { self.force_enabled = enabled; }
    fn remove_from_hub(&self) {
        let mut retired = Vec::new();
        self.parents.borrow_mut().clear(&mut retired);
        self.hub.remove_window(self.window_id, retired);
    }
}

impl Default for WindowMcp {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            window_id: NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed),
            hub: global_hub(),
            waker: Arc::new(|| {}),
            tx,
            rx,
            registration: Cell::new(Registration::Absent),
            parents: RefCell::new(parents::ParentsCache::default()),
            force_enabled: false,
        }
    }
}

impl Drop for WindowMcp {
    fn drop(&mut self) { self.remove_from_hub(); }
}

/// Explicit window-registration sync state machine (`Absent <-> Published`).
#[derive(Clone, Copy, Default)]
enum Registration { #[default] Absent, Published { routing: u64, sessions: (u64, u64) } }

enum Publish { Keep, CheckParents, Remove, Update }

impl Registration {
    fn step(&mut self, next: Option<(u64, (u64, u64))>) -> Publish {
        match (*self, next) {
            (Self::Absent, None) => Publish::Keep,
            (Self::Published { routing: wr, sessions: ws }, Some((nr, ns))) if wr == nr && ws == ns => Publish::Keep,
            (Self::Published { routing: wr, .. }, Some((nr, ns))) if wr == nr => {
                *self = Self::Published { routing: nr, sessions: ns };
                Publish::CheckParents
            }
            (_, None) => { *self = Self::Absent; Publish::Remove }
            (_, Some((routing, sessions))) => { *self = Self::Published { routing, sessions }; Publish::Update }
        }
    }
}

pub fn setup_rune_mcp(host: &mut dyn RuneMcpHost, waker: Waker) {
    host.rune_mcp_mut().waker = waker;
    close_rune_mcp(host);
    sync_window(host);
}

pub fn close_rune_mcp(host: &mut dyn RuneMcpHost) {
    let mcp = host.rune_mcp();
    mcp.remove_from_hub();
    mcp.registration.set(Registration::Absent);
}

pub fn poll(host: &mut dyn RuneMcpHost, tx: &mut Tx) -> bool {
    sync_window(host);
    poll_calls_only(host, tx)
}

/// Drains incoming routed MCP calls and expires timed-out plugin calls without re-running `sync_window`.
pub fn poll_calls_only(host: &mut dyn RuneMcpHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Ok(routed) = host.rune_mcp().rx.try_recv() {
        tools::execute(host, &routed.target_session, routed.call, tx);
        changed = true;
    }
    changed | host.expire_plugin_calls(tx)
}

fn mcp_active(host: &dyn RuneMcpHost) -> Option<&Server> {
    if host.is_launch_waiting() || host.is_stage() {
        return None;
    }
    let (server, allow_send) = host.live_server()?;
    if host.rune_mcp().force_enabled {
        return Some(server);
    }
    // Headless `--client-mcp` is strictly for local mock servers, never the default `:4096` server.
    if host.is_headless() {
        return (host.client_mcp_flag() && server.base != DEFAULT_SERVER).then_some(server);
    }
    allow_send.then_some(server)
}

/// Stack-allocated order-independent deduplicated `u64` digest builder (spills to `FxHashSet` > 16).
struct DigestSet { inline: [u64; 16], len: usize, spill: Option<FxHashSet<u64>> }

impl DigestSet {
    const fn new() -> Self { Self { inline: [0; 16], len: 0, spill: None } }
    fn insert(&mut self, v: u64) {
        if let Some(set) = &mut self.spill { set.insert(v); return; }
        if self.inline[..self.len].contains(&v) { return; }
        if self.len < self.inline.len() { self.inline[self.len] = v; self.len += 1; return; }
        let mut set = FxHashSet::default();
        set.reserve(32);
        set.extend(self.inline.iter().copied());
        set.insert(v);
        self.spill = Some(set);
    }
    fn digest(&self) -> (u64, u64, usize) {
        match &self.spill {
            Some(set) => { let (x, s) = fold_digest(set.iter().copied()); (x, s, set.len()) }
            None => { let (x, s) = fold_digest(self.inline[..self.len].iter().copied()); (x, s, self.len) }
        }
    }
}

#[inline]
fn fold_digest(it: impl Iterator<Item = u64>) -> (u64, u64) {
    it.fold((0u64, 0u64), |(x, s), v| (x ^ v, s.wrapping_add(v)))
}

#[inline]
fn hash_val<T: Hash>(v: T) -> u64 { let mut h = DefaultHasher::new(); v.hash(&mut h); h.finish() }

fn hash_clean_folder_key(raw: &str) -> Option<u64> {
    let d = path::trim(raw.trim());
    if d.is_empty() { return None; }
    if !path::windows(d) { return Some(hash_val(d.as_bytes())); }
    if d.is_ascii() && d.len() <= 256 {
        let mut buf = [0u8; 256];
        for (dst, &b) in buf.iter_mut().zip(d.as_bytes()) {
            *dst = if b == b'\\' { b'/' } else { b.to_ascii_lowercase() };
        }
        return Some(hash_val(&buf[..d.len()]));
    }
    Some(hash_val(folder_key(d).as_bytes()))
}

/// Hashes effective routed state (`active_folders`, `parked_busy`, `open_roots`, `keep_servers`,
/// and `routed_exact`/`routed_root`) instead of raw per-tab `t.busy`, so a background tab in an
/// already-attached folder starting/finishing never triggers `Publish::Update`. Folders are hashed
/// by normalized `folder_key` (so Windows casing/separator variants keep the existing display path
/// on the shared `ClientMcp` connection, matching `reconcile_locked`'s normalized key dedup).
fn routing_stamp(host: &dyn RuneMcpHost, server: &Server, tabs: &[McpTab<'_>]) -> u64 {
    let active = host.active_server();
    let (mut active_folders, mut parked_busy, mut open_roots, mut keep_servers) =
        (DigestSet::new(), DigestSet::new(), DigestSet::new(), DigestSet::new());
    keep_servers.insert(hash_val(active));
    let routed = match host.route() {
        McpRoute::Session { server: route_srv, id: sid } if route_srv == active => {
            if let Some(fk) = host.session(sid).and_then(|i| hash_clean_folder_key(&i.directory)) {
                active_folders.insert(fk);
            }
            let root = host.root_of(sid);
            open_roots.insert(hash_val(sid));
            open_roots.insert(hash_val(root));
            Some((sid, root))
        }
        McpRoute::Draft(_) => {
            if let Some(fk) = hash_clean_folder_key(host.draft_dir()) { active_folders.insert(fk); }
            None
        }
        McpRoute::Session { .. } | McpRoute::Home => None,
    };
    for t in tabs {
        keep_servers.insert(hash_val(t.server));
        if t.server == active {
            open_roots.insert(hash_val(t.id));
            if t.busy {
                let dir = host.session(t.id).map_or(t.directory, |i| i.directory.as_str());
                if let Some(fk) = hash_clean_folder_key(dir) { active_folders.insert(fk); }
            }
        } else if t.busy && let Some(fk) = hash_clean_folder_key(t.directory) {
            parked_busy.insert(hash_val((t.server, fk)));
        }
    }
    hash_val((
        server.endpoint_key(), server.is_local(), active, tools::generation(), routed,
        active_folders.digest(), parked_busy.digest(), open_roots.digest(), keep_servers.digest(),
    ))
}

pub fn sync_window(host: &dyn RuneMcpHost) {
    let active_srv = mcp_active(host);
    let (tabs, next) = match active_srv {
        Some(server) => {
            let tabs = host.collect_tabs();
            let next = Some((routing_stamp(host, server, &tabs), host.sessions_version()));
            (tabs, next)
        }
        None => (Vec::new(), None),
    };
    let mcp = host.rune_mcp();
    let mut reg = mcp.registration.get();
    let action = reg.step(next);
    mcp.registration.set(reg);
    match action {
        Publish::Keep => return,
        Publish::Remove => { mcp.remove_from_hub(); return; }
        Publish::CheckParents => {
            let Some(server) = active_srv else { return };
            let ep = server.endpoint_key();
            let mut retired = Vec::new();
            let (known_parents, changed) = parents::resolve(host, host.active_server(), ep.clone(), None, &mut retired);
            if !changed {
                close_later(Vec::new(), std::iter::empty(), retired);
                return;
            }
            if mcp.hub.update_parents(mcp.window_id, &ep, known_parents, retired) {
                return;
            }
        }
        Publish::Update => (),
    }
    let Some(server) = active_srv.cloned() else { return };

    let active = host.active_server().clone();
    let mut folders: BTreeMap<String, String> = BTreeMap::new();
    let mut add = |raw: &str| {
        let d = clean_dir(raw);
        if !d.is_empty() {
            folders.entry(folder_key(&d)).or_insert(d);
        }
    };
    match host.route() {
        McpRoute::Session { server: route_srv, id: sid } if route_srv == &active => {
            if let Some(info) = host.session(sid) {
                add(&info.directory);
            }
        }
        McpRoute::Draft(_) => add(host.draft_dir()),
        McpRoute::Session { .. } | McpRoute::Home => {}
    }
    // Attach only to actively busy background tabs (in addition to the routed session/draft
    // above): idle background tabs do not invoke MCP tools, and holding a persistent WebSocket
    // per idle tab boots every restored tab's server location (and its stdio MCP servers) at
    // launch and re-boots evicted locations on reconnect.
    let mut parked_busy: ParkedBusy = FxHashMap::default();
    let mut open_roots: FxHashSet<String> = FxHashSet::default();
    // The servers the window has tabs on keep their entries (and connections) while it shows another.
    let mut keep: FxHashSet<ServerKey> = FxHashSet::default();
    keep.insert(active.clone());
    for &t in &tabs {
        if t.busy {
            if t.server == &active {
                add(host.session(t.id).map_or(t.directory, |info| info.directory.as_str()));
            } else {
                let d = clean_dir(t.directory);
                if !d.is_empty() {
                    parked_busy.entry(t.server.clone()).or_default().entry(folder_key(&d)).or_insert(d);
                }
            }
        }
        if t.server == &active {
            open_roots.insert(t.id.to_owned());
        }
        keep.insert(t.server.clone());
    }

    let (routed_exact, routed_root) = match host.route() {
        McpRoute::Session { server: route_srv, id: sid } if route_srv == &active => {
            let root = host.root_of(sid).to_owned();
            open_roots.insert(sid.to_owned());
            open_roots.insert(root.clone());
            (Some(sid.to_owned()), Some(root))
        }
        _ => (None, None),
    };

    let mut retired = Vec::new();
    let (known_parents, _) = parents::resolve(host, &active, server.endpoint_key(), Some(&keep), &mut retired);
    let entry = WindowEntry {
        runtime: active,
        server: Some(server),
        folders,
        routed_exact,
        routed_root,
        open_roots,
        known_parents,
        tx: mcp.tx.clone(),
        waker: mcp.waker.clone(),
    };
    mcp.hub.update_window(mcp.window_id, entry, &keep, &parked_busy, retired);
}

fn take_windows(windows: &mut FxHashMap<(u64, EndpointKey), WindowEntry>, mut pred: impl FnMut(u64, &WindowEntry) -> bool) -> Vec<WindowEntry> {
    let keys: Vec<_> = windows.iter().filter(|((w, _), win)| pred(*w, win)).map(|(k, _)| k.clone()).collect();
    keys.into_iter().filter_map(|k| windows.remove(&k)).collect()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
