//! Host adapter and lazy WebAssembly code-splitting boundary (`#[rune::split("rune_mcp")]`) for
//! `opencode-feature-workspace-tools::rune_mcp`, `plugin_host::native::app_control`, and
//! `opencode_kit::client_mcp::ClientMcp`.
//!
//! On native desktop and unsplit web builds, `rune_mcp.rs` calls [`init_impl`] and its own
//! `*_impl` functions directly with zero vtable, slot allocation, or deferral. On split `wasm32`
//! (`all(target_arch = "wasm32", rune_wasm_split)`), `RuneMcpHost`, the host tool catalog
//! (`app_control::tools`), `WindowMcp`, `RuneMcpHub`, and `ClientMcp` sit behind
//! `#[rune::split("rune_mcp")]` in [`lazy`] and load only once a live, writable (or `--client-mcp`
//! non-default headless) server is active and at least one folder requires a `name=rune`
//! client-MCP WebSocket. The host-control handlers (`app_control::call`) sit behind a separate
//! `#[rune::split("rune_mcp_control")]` chunk in [`control`], fetched only when a host-control
//! tool call passes `host_control_mcp_refusal`.

// `deny` instead of `forbid`: `lazy` and `control` expand `#[rune::split]` with
// `#[allow(unsafe_code)]` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod control;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod wake;

use std::sync::{Arc, Mutex};

#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_workspace_tools::rune_mcp::RPC_ATTACHED_BROWSER_MCP_ERROR;
use opencode_feature_workspace_tools::rune_mcp::{
    McpRoute, McpTab, REMOTE_BROWSER_MCP_ERROR, REMOTE_HOST_CONTROL_MCP_ERROR, RuneMcpHost,
    WindowMcp, is_host_control_tool, tools,
};
use opencode_kit::client::Server;
use opencode_kit::client_mcp::{McpCall, McpResult, McpTool};
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tx;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Waker;

use crate::{App, Route, Source};

/// The host's own tools (knobs, settings) ahead of the plugins', so a window without a woken
/// plugin still serves them. Cached by plugin tool generation so `reconcile_locked` shares one
/// immutable `Arc<[McpTool]>` instead of deep-cloning tool schemas per folder.
fn catalog() -> Arc<[McpTool]> {
    static CACHE: Mutex<Option<(u64, Arc<[McpTool]>)>> = Mutex::new(None);
    let generation = crate::plugin_host::mcp_tools_generation();
    let cached = {
        let guard = CACHE.lock().ok();
        guard
            .as_ref()
            .and_then(|g| g.as_ref())
            .filter(|(cg, _)| *cg == generation)
            .map(|(_, tools)| Arc::clone(tools))
    };
    if let Some(tools) = cached {
        return tools;
    }
    let plugin = crate::plugin_host::mcp_tools();
    let mut tools = crate::plugin_host::native::app_control::tools();
    tools.reserve(plugin.len());
    tools.extend(plugin.iter().cloned());
    let built: Arc<[McpTool]> = Arc::from(tools);
    if crate::plugin_host::mcp_tools_generation() == generation {
        let old = {
            let Ok(mut guard) = CACHE.lock() else { return built };
            if guard.as_ref().is_some_and(|(cg, _)| *cg >= generation) {
                None
            } else {
                guard.replace((generation, Arc::clone(&built)))
            }
        };
        drop(old);
    }
    built
}

/// Registers desktop's MCP tool catalog and generation counter once per process.
pub(super) fn init_impl() {
    tools::configure(tools::ToolsProvider {
        catalog,
        generation: crate::plugin_host::mcp_tools_generation,
    });
}

fn is_same_machine(s: &App, server_key: &ServerKey) -> bool {
    server_key.is_sidecar()
        && match &*s.source {
            Source::Live { server, .. } => server.is_local(),
            Source::Fixture => true,
        }
}

impl RuneMcpHost for App {
    fn rune_mcp(&self) -> &WindowMcp {
        self.kernel.slots.untracked(super::window_mcp_slot())
    }

    fn rune_mcp_mut(&mut self) -> &mut WindowMcp {
        self.kernel.slots.get_mut(super::window_mcp_slot())
    }

    fn is_launch_waiting(&self) -> bool {
        crate::launch::waiting(self)
    }

    fn is_stage(&self) -> bool {
        self.fixture_run.stage.is_some()
    }

    fn client_mcp_flag(&self) -> bool {
        crate::flag("--client-mcp")
    }

    fn live_server(&self) -> Option<(&Server, bool)> {
        match &*self.source {
            Source::Live { server, allow_send, .. } => Some((server, *allow_send)),
            Source::Fixture => None,
        }
    }

    fn route(&self) -> McpRoute<'_> {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if SEEDING_PARKED.get() {
                return McpRoute::Home;
            }
        }
        match &*self.route {
            Route::Home | Route::Automations => McpRoute::Home,
            Route::Draft(id) => McpRoute::Draft(id.as_str()),
            Route::Session { server, id } => McpRoute::Session { server, id: id.as_str() },
        }
    }

    fn draft_dir(&self) -> &str {
        App::draft_dir(self)
    }

    fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    fn tab_at(&self, index: usize) -> Option<McpTab<'_>> {
        let active = crate::servers::runtime::active(self);
        let busy_live = super::background_busy_ready(self);
        self.tabs.get(index).map(|t| {
            let busy = if t.is_draft() {
                false
            } else if t.server == *active {
                busy_live && self.family_busy(&t.id)
            } else {
                self.checkout.snap_busy(&t.server, &t.id)
            };
            McpTab {
                id: t.id.as_str(),
                directory: t.directory.as_str(),
                server: &t.server,
                busy,
            }
        })
    }

    fn collect_tabs(&self) -> Vec<McpTab<'_>> {
        let tabs = rune::Tracked::untracked(&self.tabs);
        if tabs.is_empty() {
            return Vec::new();
        }
        let active = crate::servers::runtime::active(self);
        let busy_live = super::background_busy_ready(self);
        let busy_roots = busy_live.then(|| self.busy_roots_untracked());
        let mut out = Vec::with_capacity(tabs.len());
        for t in tabs {
            let busy = if t.is_draft() {
                false
            } else if t.server == *active {
                busy_roots
                    .as_ref()
                    .is_some_and(|roots| roots.contains(t.id.as_str()))
            } else {
                self.checkout.snap_busy(&t.server, &t.id)
            };
            out.push(McpTab {
                id: t.id.as_str(),
                directory: t.directory.as_str(),
                server: &t.server,
                busy,
            });
        }
        out
    }

    fn sessions(&self) -> &[SessionInfo] {
        &self.sessions
    }

    fn session(&self, id: &str) -> Option<&SessionInfo> {
        App::session(self, id)
    }

    fn sessions_version(&self) -> (u64, u64) {
        crate::session_cost::sessions_lineage_version(self)
    }

    fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        App::root_of(self, id)
    }

    fn active_server(&self) -> &ServerKey {
        crate::servers::runtime::active(self)
    }

    fn browser_mcp_refusal(&self, session_id: &str) -> Option<&'static str> {
        let server_key = crate::servers::runtime::active(self);
        if !is_same_machine(self, server_key) {
            return Some(REMOTE_BROWSER_MCP_ERROR);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if crate::surfaces::browser::rpc::is_mcp_browser_suppressed(
            self,
            server_key,
            Some(session_id),
        ) {
            return Some(RPC_ATTACHED_BROWSER_MCP_ERROR);
        }
        #[cfg(target_arch = "wasm32")]
        let _session_id = session_id;
        None
    }

    fn host_control_mcp_refusal(&self) -> Option<&'static str> {
        let server_key = crate::servers::runtime::active(self);
        (!is_same_machine(self, server_key)).then_some(REMOTE_HOST_CONTROL_MCP_ERROR)
    }

    fn dispatch_mcp_call(&mut self, session_id: &str, call: McpCall, tx: &mut Tx) -> Option<McpCall> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            if is_host_control_tool(&call.name)
                && let Some(reason) = self.host_control_mcp_refusal()
            {
                call.respond(McpResult::error(reason));
                return None;
            }
            // The host's own tools answer before any plugin's, woken or not.
            let call = crate::plugin_host::native::app_control::call(self, call, tx)?;
            crate::plugin_host::mcp_call(self, session_id, call, tx)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if !is_host_control_tool(&call.name) {
                return crate::plugin_host::mcp_call(self, session_id, call, tx);
            }
            if let Some(reason) = self.host_control_mcp_refusal() {
                call.respond(McpResult::error(reason));
                return None;
            }
            // Keep `app_control::call` behind `#[rune::split("rune_mcp_control")]` so `rune_mcp`
            // does not retain host-control handlers on sessions where they are refused.
            let call = control::dispatch(
                self,
                session_id,
                call,
                tx,
                control::DispatchHooks {
                    refusal: host_control_refusal,
                    endpoint: active_endpoint,
                    folder_active: is_folder_active,
                    unhandled: dispatch_unhandled_control,
                },
            )?;
            crate::plugin_host::mcp_call(self, session_id, call, tx)
        }
    }

    fn expire_plugin_calls(&mut self, tx: &mut Tx) -> bool {
        crate::plugin_host::commands::expire_calls(self, tx)
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn host_control_refusal(s: &App) -> Option<&'static str> {
    (!is_same_machine(s, crate::servers::runtime::active(s)))
        .then_some(REMOTE_HOST_CONTROL_MCP_ERROR)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn active_endpoint(s: &App) -> Option<(String, u64)> {
    match rune::Tracked::untracked(&s.source) {
        Source::Live { server, .. } => Some(server.endpoint_key()),
        Source::Fixture => None,
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_folder_active(s: &App, endpoint: &(String, u64), directory: &str) -> bool {
    if s.kernel.slots.try_untracked(super::window_mcp_slot()).is_none() {
        return false;
    }
    opencode_feature_workspace_tools::rune_mcp::sync_window(s);
    s.kernel
        .slots
        .try_untracked(super::window_mcp_slot())
        .is_some_and(|mcp| mcp.is_folder_active(endpoint, directory))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn dispatch_unhandled_control(s: &mut App, session_id: &str, call: McpCall, tx: &mut Tx) {
    if let Some(call) = crate::plugin_host::mcp_call(s, session_id, call, tx) {
        let name = call.name.clone();
        call.respond(McpResult::error(format!("Unknown tool: {name}")));
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
thread_local! {
    static SEEDING_PARKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct ResetSeedingParked;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl Drop for ResetSeedingParked {
    fn drop(&mut self) {
        SEEDING_PARKED.set(false);
    }
}

/// Syncs a temporarily checked-out parked server into `WindowMcp` without attributing the active
/// server's current draft/session route to it. Called only inside `#[rune::split("rune_mcp")]`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn sync_parked_impl(s: &mut App) {
    SEEDING_PARKED.set(true);
    let _guard = ResetSeedingParked;
    opencode_feature_workspace_tools::rune_mcp::sync_window(s);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn setup(s: &mut App, waker: Waker) {
    lazy::setup(s, waker);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn close(s: &mut App) {
    lazy::close(s);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    lazy::poll(s, tx)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn is_quiet_settled(s: &App, now: f64, full_mode: bool, input_waiting: bool) -> bool {
    lazy::is_quiet_settled(s, now, full_mode, input_waiting)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn has_pending_mail(s: &App) -> bool {
    lazy::has_pending_mail(s)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn has_idle_grace(s: &App) -> bool {
    lazy::has_idle_grace(s)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn next_defer_due(s: &App) -> Option<f64> {
    lazy::next_defer_due(s)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn on_rest(s: &App, tx: &mut Tx) {
    lazy::on_rest(s, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn on_active(s: &App) {
    lazy::on_active(s);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split, feature = "perf-monitor"))]
#[inline]
pub(super) fn tools_catalog() -> Arc<[McpTool]> {
    lazy::tools_catalog()
}
