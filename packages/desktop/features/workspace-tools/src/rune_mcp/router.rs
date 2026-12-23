//! Shared `desktop-rune-mcp-router` service, session-chain routing, off-router ancestor probes,
//! and off-UI connection/parent-map disposal.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::client::Server;
use opencode_kit::client_mcp::{ClientMcp, McpCall, McpResult};
use rune::Waker;
use rune::task::Queue;

use super::{
    EndpointKey, FolderKey, RoutedCall, RuneMcpHub, SESSION_NOT_OPEN_ERROR, WindowEntry, clean_dir,
    folder_key, is_browser_tool, is_host_control_tool, lock, parents,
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
        call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
        return ControlFlow::Break(());
    };
    let fk: FolderKey = (server.endpoint_key(), folder_key(&clean_dir(&call.directory)));
    if !hub.is_connection_active(&fk) {
        call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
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

    if let Some((tx, waker, target_session)) = match_window(&hub, server, &fk, &sid, parent_cache) {
        if tx.send(RoutedCall { target_session, call, folder: fk }).is_ok() {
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
                call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
                return;
            };
            if let Some((tx, waker, target_session)) = match_window(&hub, &lookup_srv, &fk, &sid, &cache) {
                if tx.send(RoutedCall { target_session, call, folder: fk }).is_ok() {
                    waker();
                }
                return;
            }
            call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
        }));
        return ControlFlow::Continue(());
    }

    call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
    ControlFlow::Continue(())
}

fn match_window(
    hub: &RuneMcpHub,
    server: &Server,
    folder: &FolderKey,
    sid: &str,
    extra_parents: &Mutex<ParentCache>,
) -> Option<(Sender<RoutedCall>, Waker, String)> {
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
    if !inner.connections.get(folder).is_some_and(|entry| entry.left_at.is_none()) {
        return None;
    }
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

    let root = parents::resolve_root(sid, &merged_parents);
    let mut best: Option<(u8, u64, Sender<RoutedCall>, Waker, String)> = None;

    for ((wid, win_ep), win) in &inner.windows {
        let wid = *wid;
        if win_ep != &ep || !win.folders.contains_key(&folder.1) {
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
    if !inner.connections.get(folder).is_some_and(|entry| entry.left_at.is_none()) {
        return false;
    }
    let mut has_open = false;
    for ((_, win_ep), win) in &inner.windows {
        if win_ep != &ep || !win.folders.contains_key(&folder.1) {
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
