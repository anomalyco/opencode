//! Object-safe host boundary and pure-data DTOs for the embedded browser surface and RPC driver.

#[cfg(not(target_arch = "wasm32"))]
mod rpc;
#[cfg(not(target_arch = "wasm32"))]
mod surface;

use browser_policy::AppSchemeSource;
use opencode_kernel::{AppEnv, AppFeedback};
use rune::Tx;

#[cfg(not(target_arch = "wasm32"))]
pub use super::BrowserPane;
#[cfg(not(target_arch = "wasm32"))]
pub use super::preview::PreviewTarget;
#[cfg(not(target_arch = "wasm32"))]
pub use rpc::{AgentTabTarget, BrowserRpcHost, DeferredSubagentReadiness};
#[cfg(not(target_arch = "wasm32"))]
pub use surface::{
    BrowserSurfaceHost, ClipboardTextDone, CopyTextDone, FileDialogDone, HostAction, MenuPick,
};

/// Reactive cell `(id, version)` pair read without subscribing.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub type CellStamp = (u64, u64);

/// Formats the browser panel tab key (`"browser:<tab_id>"`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub fn browser_panel_key(tab_id: u64) -> String {
    format!("{}:{tab_id}", super::PLUGIN)
}

/// Splits a `"{plugin}:{id}"` panel tab key into `(plugin, id)`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub fn split_panel_key(key: &str) -> Option<(&str, &str)> {
    key.split_once(':')
}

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

/// Cross-target object-safe host boundary for [`super::links`] (native and `wasm32`).
pub trait BrowserLinksHost: AppEnv + AppFeedback {
    fn browser_links_in_opencode(&self) -> bool;
    fn browser_unsupported(&self) -> bool;
    fn narrow(&self) -> bool;
    fn external_url_allowed_for_session(&self, sid: Option<&str>, url: &str) -> bool;
    fn open_external_url(&mut self, tx: &mut Tx, url: &str);
    fn is_same_server_artifact_link(&self, sid: Option<&str>, url: &str) -> bool;
    fn try_open_artifact_link_in_pane(&mut self, sid: &str, url: &str, tx: &mut Tx) -> bool;
    fn open_web_link_in_pane(&mut self, sid: Option<&str>, url: &str, agent: bool, tx: &mut Tx);
    fn queue_browser_app_link_review(
        &mut self,
        sid: &str,
        href: &str,
        source: AppSchemeSource,
    ) -> bool;
    fn clear_native_app_link_reviews(&mut self);
}

/// Host-owned reactive cell stamps for `poll_fast::core_stamp` (excluding `effective_browser_cell`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoreHostCells {
    pub side: CellStamp,
    pub route: CellStamp,
    pub tabs: CellStamp,
    pub sessions: CellStamp,
    pub launch: CellStamp,
    pub checkout: CellStamp,
}

/// Host-owned version snapshot for `poll_fast::vis_stamp` (excluding `core` and `panel_surfaces_gen`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisHostCells {
    pub settings_screen: CellStamp,
    pub plugins: CellStamp,
    pub terminal: CellStamp,
    pub files: CellStamp,
    pub source: CellStamp,
    pub plugin_epoch: u64,
    pub contrib_epoch: u64,
    pub store_gen: u64,
    pub console_ver: u64,
    pub updater_rev: u64,
    pub locale: usize,
    pub flags: u8,
}

/// Host-owned reactive cell stamps for `poll_fast::residency_wake_stamp`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResidencyHostCells {
    pub stops: CellStamp,
    pub running: CellStamp,
    pub inboxes: CellStamp,
    pub starts: CellStamp,
    pub source: CellStamp,
    pub unsent: CellStamp,
    pub pending: CellStamp,
    pub sessions: CellStamp,
    pub parked_rpc: u64,
}

/// One sibling `CachedInstanceNonBrowser` `(plugin_idx, surface_version)` guard so `vis_stamp`
/// stays cacheable without per-frame `panel_listed` / `RefCell` lookups.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SiblingListedGuard {
    pub plugin_idx: usize,
    pub surface_ver: (Option<u64>, u64, u64),
}

#[cfg(not(target_arch = "wasm32"))]
pub type SiblingListedGuards = [Option<SiblingListedGuard>; 3];

/// Inline small-buffer result from [`BrowserSurfaceHost::try_fast_visible_pane_tabs`] (zero heap
/// allocations for the common case of at most 3 visible browser tabs across `Side`, `Split`, and
/// `Bottom`).
#[cfg(not(target_arch = "wasm32"))]
pub struct FastVisibleTabs {
    buf: [(Option<BrowserPaneTarget>, u64); 3],
    len: usize,
    extra: Vec<(Option<BrowserPaneTarget>, u64)>,
    pub sibling_guards: SiblingListedGuards,
    sibling_len: usize,
    pub cacheable: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl FastVisibleTabs {
    pub fn new(cacheable: bool) -> Self {
        Self {
            buf: [(None, 0); 3],
            len: 0,
            extra: Vec::new(),
            sibling_guards: [None; 3],
            sibling_len: 0,
            cacheable,
        }
    }

    pub fn push_sibling_guard(&mut self, guard: SiblingListedGuard, cacheable: bool) {
        if !cacheable {
            self.cacheable = false;
            return;
        }
        if self.sibling_guards[..self.sibling_len].contains(&Some(guard)) {
            return;
        }
        if self.sibling_len < self.sibling_guards.len() {
            self.sibling_guards[self.sibling_len] = Some(guard);
            self.sibling_len += 1;
        } else {
            self.cacheable = false;
        }
    }

    fn contains_id(&self, id: u64) -> bool {
        self.buf[..self.len].iter().any(|&(_, x)| x == id)
            || self.extra.iter().any(|&(_, x)| x == id)
    }

    pub fn push_unique(&mut self, pane: Option<BrowserPaneTarget>, id: u64) {
        if self.contains_id(id) {
            return;
        }
        if self.len < self.buf.len() {
            self.buf[self.len] = (pane, id);
            self.len += 1;
        } else {
            self.extra.push((pane, id));
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (Option<BrowserPaneTarget>, u64)> + Clone + '_ {
        self.buf[..self.len].iter().copied().chain(self.extra.iter().copied())
    }

    pub fn into_vec(self) -> Vec<(Option<BrowserPaneTarget>, u64)> {
        let mut out = Vec::with_capacity(self.len + self.extra.len());
        out.extend_from_slice(&self.buf[..self.len]);
        out.extend(self.extra);
        out
    }
}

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
