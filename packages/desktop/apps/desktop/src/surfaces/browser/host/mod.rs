//! Object-safe host boundary and pure-data DTOs for the embedded browser surface and RPC driver.

#[cfg(not(target_arch = "wasm32"))]
mod rpc;
#[cfg(not(target_arch = "wasm32"))]
mod surface;

#[cfg(not(target_arch = "wasm32"))]
pub use super::BrowserPane;
#[cfg(not(target_arch = "wasm32"))]
pub use super::preview::PreviewTarget;
#[cfg(not(target_arch = "wasm32"))]
pub use rpc::{AgentTabTarget, BrowserRpcHost, DeferredSubagentReadiness};
#[cfg(not(target_arch = "wasm32"))]
pub use surface::BrowserSurfaceHost;

/// Reactive cell `(id, version)` pair read without subscribing.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub type CellStamp = (u64, u64);

/// Target pane slot for placing a browser tab (decoupled from `opencode-feature-panels`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BrowserPaneTarget {
    Side,
    Split,
    Bottom,
}

/// All browser pane targets in deterministic order.
#[allow(dead_code)]
pub const BROWSER_PANES: [BrowserPaneTarget; 3] = [
    BrowserPaneTarget::Side,
    BrowserPaneTarget::Split,
    BrowserPaneTarget::Bottom,
];

/// Host-owned reactive cell stamps read by `rpc::stamp` when checking whether any agent-tab hold
/// busy summary changed without reading coarse `transcripts`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BusyCellsStamp {
    pub checkout: CellStamp,
    pub source: CellStamp,
    pub stops: CellStamp,
    pub running: CellStamp,
    pub inboxes: CellStamp,
    pub starts: CellStamp,
    pub unsent: CellStamp,
}

/// Host-owned reactive cell stamps and version counters gating `rpc::reconcile_sessions`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RpcReconcileHostStamp {
    pub source: CellStamp,
    pub checkout: CellStamp,
    pub starts: CellStamp,
    pub tabs: CellStamp,
    pub route: CellStamp,
    pub sessions: CellStamp,
    pub running: CellStamp,
    pub inboxes: CellStamp,
    pub pending: CellStamp,
    pub requests: CellStamp,
    pub launch: CellStamp,
    pub rune_mcp_ver: u64,
    pub default_dir_ver: u64,
    pub server_runtime_ver: u64,
    pub parked_stamp: u64,
    pub pending_side_effects_ver: u64,
    pub active_synced: bool,
}

/// Host-owned structural stamps gating `rpc::stamp::tabs_sync_stamp` when live wire tabs exist.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabsSyncHostCells {
    pub checkout: CellStamp,
    pub tabs: CellStamp,
    pub sessions: CellStamp,
    pub launch: CellStamp,
}
