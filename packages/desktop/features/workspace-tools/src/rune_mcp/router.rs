//! Shared `desktop-rune-mcp-router` service, session-chain routing, off-router ancestor probes,
//! and off-UI connection/parent-map disposal.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::client::Server;
use opencode_kit::client_mcp::{ClientMcp, McpCall, McpResult};
use opencode_kit::servers::ServerKey;
use rune::task::Queue;
use rune::{Tx, Waker};

use super::{
    EndpointKey, FolderKey, RoutedCall, RuneMcpHost, RuneMcpHub, SESSION_NOT_OPEN_ERROR,
    WindowEntry, clean_dir, folder_key, is_browser_tool, is_host_control_tool, lock, parents,
    tools,
};

/// Cached `(endpoint_key, session_id) -> parent_id` entries discovered via `/api/session/<id>`,
/// keyed by [`Server::endpoint_key`] so distinct credentials on the same URL never share state.
pub(super) type ParentCache = HashMap<(EndpointKey, String), Option<String>>;

/// Explicit lifecycle state machine for the process-wide shared `desktop-rune-mcp-router` queue.
/// Borrows a shared task-pool worker only while routing a `tools/call` (zero idle OS threads at
/// rest), and drops its queue handle on `stop` so cached parent state frees once all open
/// `ClientMcp` connections close.
#[derive(Default)]
pub(super) enum RouterState {
    #[default]
    Stopped,
    Running(Queue<(Server, McpCall)>),
}

impl RouterState {
    pub(super) fn stop(&mut self) {
        *self = Self::Stopped;
    }

    pub(super) fn ensure_running(&mut self, hub: &Arc<RuneMcpHub>) -> Queue<(Server, McpCall)> {
        if let Self::Running(tx) = self {
            return tx.clone();
        }
        let weak = Arc::downgrade(hub);
        let parent_cache: Arc<Mutex<ParentCache>> = Arc::new(Mutex::new(HashMap::new()));
        let tx = rune::task::queue("desktop-rune-mcp-router", move |(router_srv, call)| {
            route(&weak, &router_srv, &parent_cache, call)
        });
        *self = Self::Running(tx.clone());
        tx
    }
}

/// Hands one `tools/call` to the window whose session (or an ancestor of it) asked; breaks once
/// the hub is gone. Unresolved subagent ancestor probes run on `desktop-rune-mcp-lookup` tasks so
/// slow remote HTTP fetches never head-of-line block local sidecar calls on the shared router.
fn route(
    weak_hub: &Weak<RuneMcpHub>,
    server: &Server,
    parent_cache: &Arc<Mutex<ParentCache>>,
    call: McpCall,
) -> ControlFlow<()> {
    let Some(hub) = weak_hub.upgrade() else {
        call.respond(McpResult::session_not_open(SESSION_NOT_OPEN_ERROR));
        return ControlFlow::Break(());
    };
    let fk: FolderKey = (server.endpoint_key(), folder_key(&clean_dir(&call.directory)));
    if !hub.has_connection(&fk) {
        call.respond(McpResult::session_not_open(SESSION_NOT_OPEN_ERROR));
        return ControlFlow::Continue(());
    }
    // Hard enforcement at execution time (not merely hiding from `tools/list`): refuse `browser_*`
    // and raw `browser_cdp` unconditionally on remote servers, and per session on local servers
    // when that session is attached via `experimental.browser` v4.
    if is_browser_tool(&call.name) {
        #[cfg(not(target_arch = "wasm32"))]
        let refusal = hub.browser_tools_refusal(server, call.session_id.as_deref());
        #[cfg(target_arch = "wasm32")]
        let refusal = hub.browser_tools_refusal(server);
        if let Some(reason) = refusal {
            call.respond(McpResult::error(reason));
            return ControlFlow::Continue(());
        }
    }
    if is_host_control_tool(&call.name)
        && let Some(reason) = hub.host_control_tools_refusal(server)
    {
        call.respond(McpResult::error(reason));
        return ControlFlow::Continue(());
    }
    let Some(sid) = call.session_id.clone().filter(|s| !s.is_empty()) else {
        call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
        return ControlFlow::Continue(());
    };

    if let Some((tx, waker, server_key, target_session)) = match_window(&hub, server, &fk, &sid, parent_cache) {
        if tx.send(RoutedCall { server: server_key, target_session, call, folder: fk }).is_ok() {
            waker();
        }
        return ControlFlow::Continue(());
    }

    // Subagent sessions may call a `rune` tool milliseconds before their `SessionInfo` arrives on
    // SSE. Walk `/api/session/<id>` on a task pool worker / fiber if any window has open tabs.
    if should_probe_ancestors(&hub, server, &fk, &sid, parent_cache) {
        let weak_hub = Weak::clone(weak_hub);
        let lookup_srv = server.clone();
        let cache = Arc::clone(parent_cache);
        drop(opencode_kit::async_task::spawn_async("desktop-rune-mcp-lookup", async move {
            parents::fetch_chain(&lookup_srv, &sid, &cache).await;
            let Some(hub) = weak_hub.upgrade() else {
                call.respond(McpResult::session_not_open(SESSION_NOT_OPEN_ERROR));
                return;
            };
            if let Some((tx, waker, server_key, target_session)) = match_window(&hub, &lookup_srv, &fk, &sid, &cache) {
                if tx.send(RoutedCall { server: server_key, target_session, call, folder: fk }).is_ok() {
                    waker();
                }
                return;
            }
            call.respond(McpResult::session_not_open(SESSION_NOT_OPEN_ERROR));
        }));
        return ControlFlow::Continue(());
    }

    call.respond(McpResult::session_not_open(SESSION_NOT_OPEN_ERROR));
    ControlFlow::Continue(())
}

fn match_window(
    hub: &RuneMcpHub,
    server: &Server,
    folder: &FolderKey,
    sid: &str,
    extra_parents: &Mutex<ParentCache>,
) -> Option<(Sender<RoutedCall>, Waker, ServerKey, String)> {
    let ep = server.endpoint_key();
    // Snapshot only entries for `ep` before acquiring `hub.inner` so the two locks never nest.
    let cached_for_ep: Vec<(String, Option<String>)> = {
        let guard = lock(extra_parents);
        if guard.is_empty() {
            Vec::new()
        } else {
            guard
                .iter()
                .filter(|((cached_ep, _), _)| *cached_ep == ep)
                .map(|((_, k), v)| (k.clone(), v.clone()))
                .collect()
        }
    };

    let inner = lock(&hub.inner);
    // Route on both active and leave-grace connections so a session whose tab is still open
    // isn't rejected during the 10 s leave-grace window.
    let conn = inner.connections.get(folder)?;
    let in_grace = conn.left_at.is_some();
    let mut merged_parents: HashMap<&str, Option<&str>> = HashMap::new();
    for (k, v) in &cached_for_ep {
        merged_parents.insert(k.as_str(), v.as_deref());
    }
    let mut matching_wins: Vec<_> = inner
        .windows
        .iter()
        .filter(|(_, win)| win.server.as_ref().is_some_and(|s| s.same_target(server)))
        .collect();
    matching_wins.sort_unstable_by(|(ka, _), (kb, _)| ka.cmp(kb));
    for (_, win) in matching_wins {
        win.known_parents.for_each(|k, v| {
            merged_parents.insert(k, v);
        });
    }

    struct BestMatch {
        score: u8,
        active_folder: bool,
        wid: u64,
        tx: Sender<RoutedCall>,
        waker: Waker,
        server: ServerKey,
        target: String,
    }

    let root = parents::resolve_root(sid, &merged_parents);
    let mut best: Option<BestMatch> = None;

    for ((wid, win_ep), win) in &inner.windows {
        let wid = *wid;
        if win_ep != &ep || (!in_grace && !win.folders.contains_key(&folder.1)) {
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
        let active_folder = win.folders.contains_key(&folder.1);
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
            Some(prev) => {
                score > prev.score
                    || (score == prev.score
                        && ((active_folder && !prev.active_folder)
                            || (active_folder == prev.active_folder && wid < prev.wid)))
            }
        };
        if replace {
            best = Some(BestMatch {
                score,
                active_folder,
                wid,
                tx: win.tx.clone(),
                waker: win.waker.clone(),
                server: win.runtime.clone(),
                target,
            });
        }
    }

    best.map(|m| (m.tx, m.waker, m.server, m.target))
}

fn should_probe_ancestors(
    hub: &RuneMcpHub,
    server: &Server,
    folder: &FolderKey,
    sid: &str,
    cache: &Mutex<ParentCache>,
) -> bool {
    let ep = server.endpoint_key();
    if lock(cache).contains_key(&(ep.clone(), sid.to_owned())) {
        return false;
    }
    let inner = lock(&hub.inner);
    let Some(conn) = inner.connections.get(folder) else {
        return false;
    };
    let in_grace = conn.left_at.is_some();
    let mut has_open = false;
    for ((_, win_ep), win) in &inner.windows {
        if win_ep != &ep || (!in_grace && !win.folders.contains_key(&folder.1)) {
            continue;
        }
        if win.known_parents.contains_key(sid) {
            return false;
        }
        if !win.open_roots.is_empty() {
            has_open = true;
        }
    }
    has_open
}

/// Closes connections and frees retired large parent maps off the UI thread via the shared
/// `opencode_ui::drop_off_ui` background drop queue so cross-folder swaps do not block
/// interactive frames or spawn a fresh task per switch.
pub(super) fn close_later(
    conns: Vec<ClientMcp>,
    entries: impl IntoIterator<Item = WindowEntry>,
    mut retired: Vec<parents::ParentsMap>,
) {
    for e in entries {
        parents::collect_retirable(e.known_parents, &mut retired);
    }
    if conns.is_empty() && retired.is_empty() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    opencode_ui::drop_off_ui((conns, retired));
    #[cfg(target_arch = "wasm32")]
    drop((conns, retired));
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

fn dispatch_routed(host: &mut dyn RuneMcpHost, routed: RoutedCall, tx: &mut Tx) -> bool {
    let mcp = host.rune_mcp();
    if !mcp.hub.is_session_open_for_window(mcp.window_id, &routed.folder, &routed.target_session) {
        routed.call.respond(McpResult::session_not_open(SESSION_NOT_OPEN_ERROR));
        return false;
    }
    let RoutedCall { server, target_session, call, folder } = routed;
    let mut pending = Some(call);
    let ok = host.with_routed_server(&server, &mut |host| {
        if !super::sync::is_mcp_active_for_endpoint(host, &folder.0) {
            return;
        }
        if let Some(call) = pending.take() {
            tools::execute(host, &target_session, call, tx);
        }
    });
    if !ok || pending.is_some() {
        if let Some(call) = pending.take() {
            call.respond(McpResult::session_not_open(SESSION_NOT_OPEN_ERROR));
        }
        return false;
    }
    true
}

/// Executes an already-popped routed MCP call (`first`), drains any remaining queued calls, and
/// expires timed-out plugin calls without re-running `sync_window`.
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
