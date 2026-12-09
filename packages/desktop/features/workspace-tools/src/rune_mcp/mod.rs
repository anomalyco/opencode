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
pub mod tools;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use opencode_kit::client::{DEFAULT_SERVER, Server};
use opencode_kit::client_mcp::{
    ClientMcp, ClientMcpOptions, McpCall, McpResult, RECONNECT_MAX, RECONNECT_MIN,
    UNSUPPORTED_RETRY,
};
use opencode_kit::model::SessionInfo;
use opencode_kit::path;
use opencode_kit::servers::ServerKey;
use rune::{Tx, Waker};

pub const MCP_NAME: &str = "rune";
pub const SESSION_NOT_OPEN_ERROR: &str = "This session isn't open in OpenCode (Rune)";
pub const REMOTE_BROWSER_MCP_ERROR: &str =
    "Local browser MCP tools are refused on remote servers to prevent access to the local machine network.";
pub const RPC_ATTACHED_BROWSER_MCP_ERROR: &str =
    "This session is attached to the built-in experimental.browser tools; local browser_* MCP tools are refused.";
/// Sent in `initialize.result.instructions` for forward compatibility when OpenCode surfaces
/// instructions from attached client MCP sockets alongside configured MCP servers.
pub const MCP_INSTRUCTIONS: &str = "OpenCode (Rune) UI tools for sessions open in OpenCode (Rune). Load the `rune-ui` skill before writing ```ui outlines.";

/// Whether an MCP tool name belongs to the legacy local `browser_*` / `browser_cdp` tool family.
pub fn is_browser_tool(name: &str) -> bool {
    name.starts_with("browser_")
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
    if path::windows(dir) {
        dir.replace('\\', "/").to_lowercase()
    } else {
        dir.to_owned()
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
    fn sessions(&self) -> &[SessionInfo];
    fn session(&self, id: &str) -> Option<&SessionInfo>;
    fn sessions_version(&self) -> (u64, u64);
    fn root_of<'a>(&'a self, id: &'a str) -> &'a str { id }
    fn active_server(&self) -> &ServerKey;

    /// Returns `Some(reason)` when local `browser_*` / `browser_cdp` MCP tools must be refused for
    /// `session_id` (remote server without tunnel confinement, or session/server attached via
    /// `experimental.browser` v4 RPC).
    fn browser_mcp_refusal(&self, _session_id: &str) -> Option<&'static str> { None }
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
/// one it shows routes calls, the others keep their folders' connections open (`update_window`).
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

struct HubInner {
    /// Per window, per server it has tabs on.
    windows: HashMap<(u64, EndpointKey), WindowEntry>,
    /// Open connections and whether `browser_*` tools were suppressed in the last pushed catalog.
    connections: HashMap<FolderKey, (ClientMcp, bool)>,
    routers: HashMap<EndpointKey, Sender<McpCall>>,
    /// Per `(window_id, EndpointKey)` set of session IDs actively suppressing legacy `browser_*`
    /// calls because `experimental.browser` v4 is attached (or in short transient reconnect).
    browser_rpc_attached: HashMap<(u64, EndpointKey), BTreeSet<String>>,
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
                windows: HashMap::new(),
                connections: HashMap::new(),
                routers: HashMap::new(),
                browser_rpc_attached: HashMap::new(),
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

    fn browser_tools_refusal(&self, server: &Server, session_id: Option<&str>) -> Option<&'static str> {
        if !server.is_local() {
            return Some(REMOTE_BROWSER_MCP_ERROR);
        }
        let inner = lock(&self.inner);
        let ep = server.endpoint_key();
        let any_remote = inner
            .windows
            .iter()
            .any(|((_, k), win)| *k == ep && !win.runtime.is_sidecar());
        if any_remote {
            return Some(REMOTE_BROWSER_MCP_ERROR);
        }
        let sid = session_id.filter(|s| !s.is_empty())?;
        let attached = inner
            .browser_rpc_attached
            .iter()
            .any(|((_, k), sessions)| *k == ep && sessions.contains(sid));
        attached.then_some(RPC_ATTACHED_BROWSER_MCP_ERROR)
    }

    /// The window shows `entry`'s server now. Its entries for the other servers it still has tabs on
    /// (`keep`) stay, routing nothing, so a tab switch between servers keeps every server's
    /// connections open (Desktop's TUI holds its one connection until what it serves changes); an
    /// entry for a server the window no longer has tabs on goes, and its connections with it.
    fn update_window(self: &Arc<Self>, window_id: u64, entry: WindowEntry, keep: &HashSet<ServerKey>, retired: Vec<parents::ParentsMap>) {
        let (to_drop, old_entry, dropped) = {
            let mut inner = lock(&self.inner);
            let Some(key) = entry.server.as_ref().map(Server::endpoint_key) else {
                drop(inner);
                return close_later(Vec::new(), [entry], retired);
            };
            let dropped = take_windows(&mut inner.windows, |w, win| w == window_id && !keep.contains(&win.runtime));
            for win in inner.windows.iter_mut().filter_map(|((w, k), win)| (*w == window_id && *k != key).then_some(win)) {
                win.routed_exact = None;
                win.routed_root = None;
                win.open_roots.clear();
            }
            let needs_reconcile = !dropped.is_empty()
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
        let mut wanted: HashMap<FolderKey, (Server, String)> = HashMap::new();
        let mut remote_endpoints: HashSet<EndpointKey> = HashSet::new();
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
        // Drop legacy `browser_*` from `tools/list` on remote servers (security boundary: no local
        // network access without tunnel confinement). Keep them listed on local servers so
        // unattached sessions (unopened tabs, subagents, failed attaches) can fall back to them,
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

        inner
            .routers
            .retain(|srv_key, _| wanted.keys().any(|(ep, _)| ep == srv_key));

        for (key, (srv, dir)) in wanted {
            if inner.connections.contains_key(&key) {
                continue;
            }
            let srv_key = key.0.clone();
            let call_tx = match inner.routers.get(&srv_key) {
                Some(tx) => tx.clone(),
                None => {
                    let (tx, rx) = channel();
                    let weak = Arc::downgrade(hub);
                    let router_srv = srv.clone();
                    // A thread natively; drained between a page's events in a browser (`rune::task::serve`).
                    let mut parent_cache = HashMap::new();
                    drop(rune::task::serve("desktop-rune-mcp-router", rx, move |call| route(&weak, &router_srv, &mut parent_cache, call)));
                    inner.routers.insert(srv_key, tx.clone());
                    tx
                }
            };

            let suppress = suppress_for(&key.0);
            let mut opts = ClientMcpOptions::new(MCP_NAME, dir, catalog.get(suppress)).with_instructions(MCP_INSTRUCTIONS);
            let fast_local = srv.is_local() && inner.reconnect_min == RECONNECT_MIN && inner.reconnect_max == RECONNECT_MAX;
            opts.reconnect_min = if fast_local { Duration::from_millis(150) } else { inner.reconnect_min };
            opts.reconnect_max = if fast_local { Duration::from_secs(2) } else { inner.reconnect_max };
            opts.unsupported_retry = inner.unsupported_retry;

            let weak_for_wake = Arc::downgrade(hub);
            let wake_srv = srv.clone();
            let waker: Waker = Arc::new(move || {
                if let Some(h) = weak_for_wake.upgrade() {
                    let wakers: Vec<Waker> = lock(&h.inner)
                        .windows
                        .values()
                        .filter(|w| w.server.as_ref().is_some_and(|s| s.same_target(&wake_srv)))
                        .map(|w| w.waker.clone())
                        .collect();
                    for w in wakers {
                        w();
                    }
                }
            });

            let conn = srv.connect_client_mcp_with(opts, call_tx, waker);
            inner.connections.insert(key, (conn, suppress));
        }

        removed
    }
}

/// Hands one `tools/call` to the window whose session (or an ancestor of it) asked; breaks once
/// the hub is gone.
fn route(weak_hub: &Weak<RuneMcpHub>, server: &Server, parent_cache: &mut HashMap<(String, String), Option<String>>, call: McpCall) -> ControlFlow<()> {
    let Some(hub) = weak_hub.upgrade() else {
        call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
        return ControlFlow::Break(());
    };
    // Hard enforcement at execution time (not merely hiding from `tools/list`): refuse `browser_*`
    // and raw `browser_cdp` unconditionally on remote servers, and per session on local servers
    // when that session is attached via `experimental.browser` v4.
    if is_browser_tool(&call.name)
        && let Some(reason) = hub.browser_tools_refusal(server, call.session_id.as_deref())
    {
        call.respond(McpResult::error(reason));
        return ControlFlow::Continue(());
    }
    let Some(sid) = call.session_id.clone().filter(|s| !s.is_empty()) else {
        call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
        return ControlFlow::Continue(());
    };

    if let Some((tx, waker, target_session)) = match_window(&hub, server, &sid, parent_cache) {
        if tx.send(RoutedCall { target_session, call }).is_ok() {
            waker();
        }
        return ControlFlow::Continue(());
    }

    // Subagent sessions may call a `rune` tool milliseconds before their `SessionInfo` arrives on
    // SSE. Walk `/api/session/<id>` off-thread to discover ancestors if any window has open tabs.
    if should_probe_ancestors(&hub, server, &sid, parent_cache) {
        parents::fetch_chain(server, &sid, parent_cache);
        if let Some((tx, waker, target_session)) = match_window(&hub, server, &sid, parent_cache) {
            if tx.send(RoutedCall { target_session, call }).is_ok() {
                waker();
            }
            return ControlFlow::Continue(());
        }
    }

    call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
    ControlFlow::Continue(())
}

fn match_window(
    hub: &RuneMcpHub,
    server: &Server,
    sid: &str,
    extra_parents: &HashMap<(String, String), Option<String>>,
) -> Option<(Sender<RoutedCall>, Waker, String)> {
    let inner = lock(&hub.inner);
    let mut merged_parents: HashMap<&str, Option<&str>> = HashMap::new();
    for ((base, k), v) in extra_parents {
        if base == &server.base {
            merged_parents.insert(k.as_str(), v.as_deref());
        }
    }
    for win in inner.windows.values() {
        if win.server.as_ref().is_some_and(|s| s.same_target(server)) {
            win.known_parents.for_each(|k, v| {
                merged_parents.insert(k, v);
            });
        }
    }

    let root = parents::resolve_root(sid, &merged_parents);
    let mut best: Option<(u8, u64, Sender<RoutedCall>, Waker, String)> = None;

    for (&(wid, _), win) in &inner.windows {
        if !win.server.as_ref().is_some_and(|s| s.same_target(server)) {
            continue;
        }
        let score = if win.routed_exact.as_deref() == Some(sid) {
            4
        } else if win.routed_root.as_deref() == Some(root) || win.routed_exact.as_deref() == Some(root) {
            3
        } else if win.open_roots.contains(sid) {
            2
        } else if win.open_roots.contains(root) {
            1
        } else {
            0
        };
        if score == 0 {
            continue;
        }
        let target = if win.routed_exact.as_deref() == Some(sid) || win.open_roots.contains(sid) {
            sid.to_owned()
        } else if let Some(routed) = &win.routed_exact
            && parents::resolve_root(routed, &merged_parents) == root
        {
            routed.clone()
        } else {
            root.to_owned()
        };
        let replace = match &best {
            None => true,
            Some((best_score, best_wid, ..)) => score > *best_score || (score == *best_score && wid < *best_wid),
        };
        if replace {
            best = Some((score, wid, win.tx.clone(), win.waker.clone(), target));
        }
    }

    best.map(|(_, _, tx, waker, target)| (tx, waker, target))
}

fn should_probe_ancestors(hub: &RuneMcpHub, server: &Server, sid: &str, cache: &HashMap<(String, String), Option<String>>) -> bool {
    if cache.contains_key(&(server.base.clone(), sid.to_owned())) {
        return false;
    }
    let inner = lock(&hub.inner);
    let mut has_open = false;
    for win in inner.windows.values() {
        if !win.server.as_ref().is_some_and(|s| s.same_target(server)) { continue; }
        if win.known_parents.contains_key(sid) { return false; }
        if !win.open_roots.is_empty() { has_open = true; }
    }
    has_open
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

fn routing_stamp(host: &dyn RuneMcpHost, server: &Server) -> u64 {
    let mut h = DefaultHasher::new();
    let active = host.active_server();
    (server.endpoint_key(), server.is_local(), active, tools::generation()).hash(&mut h);
    let route = host.route();
    route.hash(&mut h);
    match route {
        McpRoute::Draft(_) => host.draft_dir().hash(&mut h),
        McpRoute::Session { server: route_srv, id: sid } if route_srv == active => {
            (host.session(sid).map(|i| i.directory.as_str()), host.root_of(sid)).hash(&mut h);
        }
        McpRoute::Session { .. } | McpRoute::Home => {}
    }
    let tab_count = host.tab_count();
    tab_count.hash(&mut h);
    for i in 0..tab_count {
        if let Some(t) = host.tab_at(i) {
            (t.id, t.directory, t.server, t.busy).hash(&mut h);
            if t.server == active && t.busy {
                host.session(t.id).map(|i| i.directory.as_str()).hash(&mut h);
            }
        }
    }
    h.finish()
}

pub fn sync_window(host: &dyn RuneMcpHost) {
    let active_srv = mcp_active(host);
    let next = active_srv.map(|server| (routing_stamp(host, server), host.sessions_version()));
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
    let tab_count = host.tab_count();
    // Attach only to actively busy background tabs (in addition to the routed session/draft
    // above): idle background tabs do not invoke MCP tools, and holding a persistent WebSocket
    // per idle tab boots every restored tab's server location (and its stdio MCP servers) at
    // launch and re-boots evicted locations on reconnect.
    for i in 0..tab_count {
        if let Some(t) = host.tab_at(i)
            && t.server == &active
            && t.busy
        {
            add(host.session(t.id).map_or(t.directory, |info| info.directory.as_str()));
        }
    }

    let mut open_roots: HashSet<String> = (0..tab_count)
        .filter_map(|i| host.tab_at(i).filter(|t| t.server == &active).map(|t| t.id.to_owned()))
        .collect();
    let (routed_exact, routed_root) = match host.route() {
        McpRoute::Session { server: route_srv, id: sid } if route_srv == &active => {
            let root = host.root_of(sid).to_owned();
            open_roots.insert(sid.to_owned());
            open_roots.insert(root.clone());
            (Some(sid.to_owned()), Some(root))
        }
        _ => (None, None),
    };

    // The servers the window has tabs on keep their entries (and connections) while it shows another.
    let mut keep: HashSet<ServerKey> = (0..tab_count).filter_map(|i| host.tab_at(i).map(|t| t.server.clone())).collect();
    keep.insert(active.clone());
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
    mcp.hub.update_window(mcp.window_id, entry, &keep, retired);
}

/// Closes connections and frees retired large parent maps off the UI thread so WebSocket joins
/// (330-820 ms on cross-server tab switch) and bulk string frees do not stall interactive frames.
fn close_later(conns: Vec<ClientMcp>, entries: impl IntoIterator<Item = WindowEntry>, mut retired: Vec<parents::ParentsMap>) {
    for e in entries {
        parents::collect_retirable(e.known_parents, &mut retired);
    }
    if conns.is_empty() && retired.is_empty() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    drop(std::thread::Builder::new().name("desktop-rune-mcp-close".into()).spawn(move || drop((conns, retired))));
    #[cfg(target_arch = "wasm32")]
    drop((conns, retired));
}

fn take_windows(windows: &mut HashMap<(u64, EndpointKey), WindowEntry>, mut pred: impl FnMut(u64, &WindowEntry) -> bool) -> Vec<WindowEntry> {
    let keys: Vec<_> = windows.iter().filter(|((w, _), win)| pred(*w, win)).map(|(k, _)| k.clone()).collect();
    keys.into_iter().filter_map(|k| windows.remove(&k)).collect()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
