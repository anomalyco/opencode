//! Shared `desktop-rune-mcp-router` service, session-chain routing, off-router ancestor probes,
//! and off-UI connection/parent-map disposal.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::client::Server;
use opencode_kit::client_mcp::{ClientMcp, McpCall, McpResult};
use rune::Waker;

use super::{
    EndpointKey, RoutedCall, RuneMcpHub, SESSION_NOT_OPEN_ERROR, WindowEntry, is_browser_tool,
    is_host_control_tool, lock, parents,
};

/// Cached `(endpoint_key, session_id) -> parent_id` entries discovered via `/api/session/<id>`,
/// keyed by [`Server::endpoint_key`] so distinct credentials on the same URL never share state.
pub(super) type ParentCache = HashMap<(EndpointKey, String), Option<String>>;

/// Explicit lifecycle state machine for the process-wide shared `desktop-rune-mcp-router` service.
/// Transitions to `Running` only after `rune::task::serve` succeeds, and drops its sender on
/// `stop` so the router exits once all open `ClientMcp` connections close.
#[derive(Default)]
pub(super) enum RouterState {
    #[default]
    Stopped,
    Running(Sender<(Server, McpCall)>),
}

impl RouterState {
    pub(super) fn stop(&mut self) {
        *self = Self::Stopped;
    }

    pub(super) fn ensure_running(&mut self, hub: &Arc<RuneMcpHub>) -> Option<Sender<(Server, McpCall)>> {
        if let Self::Running(tx) = self {
            return Some(tx.clone());
        }
        let (tx, rx) = channel::<(Server, McpCall)>();
        let weak = Arc::downgrade(hub);
        let parent_cache: Arc<Mutex<ParentCache>> = Arc::new(Mutex::new(HashMap::new()));
        // One shared thread natively; drained between page events in a browser (`rune::task::serve`).
        match rune::task::serve("desktop-rune-mcp-router", rx, move |(router_srv, call)| {
            route(&weak, &router_srv, &parent_cache, call)
        }) {
            Ok(()) => {
                *self = Self::Running(tx.clone());
                Some(tx)
            }
            Err(_) => None,
        }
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
    // Hard enforcement at execution time (not merely hiding from `tools/list`): refuse `browser_*`
    // and raw `browser_cdp` unconditionally on remote servers, and per session on local servers
    // when that session is attached via `experimental.browser` v4.
    if is_browser_tool(&call.name)
        && let Some(reason) = hub.browser_tools_refusal(server, call.session_id.as_deref())
    {
        call.respond(McpResult::error(reason));
        return ControlFlow::Continue(());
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

    if let Some((tx, waker, target_session)) = match_window(&hub, server, &sid, parent_cache) {
        if tx.send(RoutedCall { target_session, call }).is_ok() {
            waker();
        }
        return ControlFlow::Continue(());
    }

    // Subagent sessions may call a `rune` tool milliseconds before their `SessionInfo` arrives on
    // SSE. Walk `/api/session/<id>` on a task pool worker / fiber if any window has open tabs.
    if should_probe_ancestors(&hub, server, &sid, parent_cache) {
        let weak_hub = Weak::clone(weak_hub);
        let lookup_srv = server.clone();
        let cache = Arc::clone(parent_cache);
        drop(rune::task::spawn("desktop-rune-mcp-lookup", move || {
            parents::fetch_chain(&lookup_srv, &sid, &cache);
            let Some(hub) = weak_hub.upgrade() else {
                call.respond(McpResult::error(SESSION_NOT_OPEN_ERROR));
                return;
            };
            if let Some((tx, waker, target_session)) = match_window(&hub, &lookup_srv, &sid, &cache) {
                if tx.send(RoutedCall { target_session, call }).is_ok() {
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
    let mut merged_parents: HashMap<&str, Option<&str>> = HashMap::new();
    for (k, v) in &cached_for_ep {
        merged_parents.insert(k.as_str(), v.as_deref());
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

fn should_probe_ancestors(hub: &RuneMcpHub, server: &Server, sid: &str, cache: &Mutex<ParentCache>) -> bool {
    if lock(cache).contains_key(&(server.endpoint_key(), sid.to_owned())) {
        return false;
    }
    let inner = lock(&hub.inner);
    let mut has_open = false;
    for win in inner.windows.values() {
        if !win.server.as_ref().is_some_and(|s| s.same_target(server)) {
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

/// Closes connections and frees retired large parent maps off the UI thread via Rune's shared
/// task pool so WebSocket joins (330-820 ms on cross-server tab switch) and bulk string frees do
/// not stall interactive frames or spawn dedicated OS threads on the UI thread.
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
    drop(rune::task::spawn("desktop-rune-mcp-close", move || drop((conns, retired))));
    #[cfg(target_arch = "wasm32")]
    drop((conns, retired));
}
