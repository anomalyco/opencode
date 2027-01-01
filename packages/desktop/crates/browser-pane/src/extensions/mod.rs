//! Extension lifecycle, DNR filter-startup gate, anchored OSR popup state machine, and
//! invisible engine restart-and-restore for [`crate::BrowserHost`].
//!
//! Mirrors upstream `packages/gui-plugins/src/browser/profile/{filter-startup.ts,extension-api/popup.ts}`:
//! - Opening the browser pane or an `about:blank` / preview / isolated tab never waits for
//!   extensions (`0 ms` hold).
//! - When a DNR filter extension (`declarativeNetRequest` / `declarativeNetRequestWithHostAccess`)
//!   is active on startup, local `http(s)` navigations hold (with the pane already painted and
//!   cancellable via Stop or replacement navigation) until `EngineMsg::ExtensionFiltersReady`
//!   arrives or the 5 s advisory ceiling elapses.
//! - Anchored popups follow Chrome's `[25..800]×[25..600]` bounds, RTL mirroring, and toolbar
//!   floor clamping so a popup never covers the app's own chrome.

mod popup;

pub use popup::{
    OpenExtensionPopup, POPUP_MAX_H, POPUP_MAX_W, POPUP_MIN_H, POPUP_MIN_W, PopupAnchor,
    PopupPlacement, PopupRect, PopupState, popup_bounds,
};
use popup::PopupFocus;

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use rune::time::Instant;

use crate::client::BrowserHost;
use crate::protocol::{ContextKind, EngineMsg, ExtensionActionSnapshot, HostMsg};

/// Verified `(id, sha256, directory)` tuple passed on `--extension` when spawning the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupExtensionSpec {
    pub id: String,
    pub digest: String,
    pub directory: String,
}

impl StartupExtensionSpec {
    pub fn cli_arg(&self) -> String {
        format!("{}:{}:{}", self.id, self.digest, self.directory)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl From<browser_extensions::VerifiedStartupSpec> for StartupExtensionSpec {
    fn from(spec: browser_extensions::VerifiedStartupSpec) -> Self {
        Self { id: spec.id, digest: spec.sha256, directory: spec.dir }
    }
}

/// Shared advisory budget for DNR filter startup readiness (`filter-startup.ts:8`).
pub const FILTER_READY_DEADLINE: Duration = Duration::from_secs(5);

/// Explicit state machine holding local `http(s)` navigations until startup DNR filters are ready
/// (`filter-startup.ts`).
#[derive(Clone, Debug, Default)]
pub enum FilterGateState {
    #[default]
    Ready,
    /// Engine with DNR filter extensions is starting; hold `http(s)` navigations without ticking
    /// the 5 s filter deadline until `EngineMsg::Ready` arrives.
    PendingReady {
        held: Vec<(u64, String)>,
    },
    /// Engine is `Ready`; hold `http(s)` navigations until `EngineMsg::ExtensionFiltersReady` or
    /// `deadline` (5 s advisory ceiling).
    Waiting {
        deadline: Instant,
        held: Vec<(u64, String)>,
    },
}

impl FilterGateState {
    fn held(&self) -> Option<&[(u64, String)]> {
        match self {
            Self::Ready => None,
            Self::PendingReady { held } | Self::Waiting { held, .. } => Some(held),
        }
    }

    fn held_mut(&mut self) -> Option<&mut Vec<(u64, String)>> {
        match self {
            Self::Ready => None,
            Self::PendingReady { held } | Self::Waiting { held, .. } => Some(held),
        }
    }

    pub fn arm_pending(&mut self) {
        let held = self.release();
        *self = Self::PendingReady { held };
    }

    pub fn start_deadline(&mut self, now: Instant) {
        if matches!(self, Self::PendingReady { .. })
            && let Self::PendingReady { held } = std::mem::take(self)
        {
            *self = Self::Waiting { deadline: now + FILTER_READY_DEADLINE, held };
        }
    }

    pub fn is_waiting(&self) -> bool {
        !matches!(self, Self::Ready)
    }

    pub fn is_holding(&self, tab_id: u64) -> bool {
        self.held().is_some_and(|h| h.iter().any(|(id, _)| *id == tab_id))
    }

    pub fn held_url(&self, tab_id: u64) -> Option<&str> {
        self.held()?.iter().find(|(id, _)| *id == tab_id).map(|(_, u)| u.as_str())
    }

    pub fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Waiting { deadline, .. } => Some(*deadline),
            Self::Ready | Self::PendingReady { .. } => None,
        }
    }

    /// Holds `url` for `tab_id` if this gate is waiting and `url` is an `http(s)` navigation.
    /// Returns `true` when held (caller must NOT send `HostMsg::Navigate` yet).
    pub fn maybe_hold(&mut self, tab_id: u64, url: &str) -> bool {
        let Some(held) = self.held_mut() else { return false };
        if !is_http_url(url) {
            return false;
        }
        if let Some(existing) = held.iter_mut().find(|(id, _)| *id == tab_id) {
            url.clone_into(&mut existing.1);
        } else {
            held.push((tab_id, url.to_owned()));
        }
        true
    }

    /// Drops any held navigation for `tab_id` (user pressed Stop, closed the tab, or navigated
    /// to a non-HTTP URL).
    pub fn cancel_tab(&mut self, tab_id: u64) {
        if let Some(held) = self.held_mut() {
            held.retain(|(id, _)| *id != tab_id);
        }
    }

    /// Releases all held navigations immediately (engine reported `ExtensionFiltersReady` or
    /// the 5 s advisory ceiling elapsed).
    pub fn release(&mut self) -> Vec<(u64, String)> {
        match std::mem::replace(self, Self::Ready) {
            Self::Ready => Vec::new(),
            Self::PendingReady { held } | Self::Waiting { held, .. } => held,
        }
    }

    /// Advances the advisory deadline; returns released `(tab_id, url)` pairs if it expired.
    pub fn tick(&mut self, now: Instant) -> Vec<(u64, String)> {
        if matches!(self, Self::Waiting { deadline, .. } if now >= *deadline) {
            return self.release();
        }
        Vec::new()
    }
}

/// Extension-initiated `chrome.tabs.create` / `runtime.openOptionsPage` request waiting for the
/// desktop app to open a managed pane tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionOpenRequest {
    pub request_id: u64,
    pub ext_id: String,
    pub url: String,
    pub active: bool,
}

/// Runtime result of an `UninstallExtension` or `ReloadExtension` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtensionLifecycleEvent {
    Uninstalled { ext_id: String, ok: bool, error: Option<String> },
    Reloaded { ext_id: String, ok: bool, error: Option<String> },
}

/// Extension `chrome.notifications` OS delivery request queued for the desktop app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtensionNotificationOp {
    Show { ext_id: String, ext_name: String, notif_id: String, body: String },
    Clear { ext_id: String, notif_id: String },
}

/// Extension state owned by [`BrowserHost`].
#[derive(Default)]
pub(crate) struct BrowserExtensionsState {
    pub startup_specs: Vec<StartupExtensionSpec>,
    pub startup_has_filters: bool,
    /// IDs passed on `--extension` when the currently running engine spawned (eligible for
    /// zero-restart `ReloadExtension` after a runtime disable).
    pub launched_ext_ids: HashSet<String>,
    pub actions: Vec<ExtensionActionSnapshot>,
    pub popup: PopupState,
    pub popup_focus: PopupFocus,
    pub pane_size: Cell<Option<(f32, f32)>>,
    pub window_size: Cell<Option<(f32, f32)>>,
    pub filter_gate: FilterGateState,
    pub open_requests: VecDeque<ExtensionOpenRequest>,
    pub focus_requests: VecDeque<u64>,
    pub integrity_failures: VecDeque<String>,
    pub lifecycle_events: VecDeque<ExtensionLifecycleEvent>,
    pub notification_ops: VecDeque<ExtensionNotificationOp>,
    pub notifications_enabled: Option<bool>,
}

pub(crate) fn is_http_url(url: &str) -> bool {
    let t = url.trim();
    (t.len() >= 7 && t.as_bytes()[..7].eq_ignore_ascii_case(b"http://"))
        || (t.len() >= 8 && t.as_bytes()[..8].eq_ignore_ascii_case(b"https://"))
}

impl BrowserHost {
    /// Whether the running engine was started with extensions (`--extension`): the engine then
    /// restricts forwarded `Page.*` DevTools events to its non-extension allowlist and refuses
    /// agent profiling (the engine's `cdp_ledger`).
    pub fn extensions_active(&self) -> bool {
        !self.extensions.launched_ext_ids.is_empty()
    }

    /// Whether the connected engine advertises MV3 extension support (`Ready.extensions`).
    pub fn engine_extensions(&self) -> bool {
        self.caps.extensions()
    }

    /// Sets the verified `--extension <id>:<sha256>:<dir>` list passed on future engine spawns.
    /// `has_filters` is true when at least one verified extension declares `declarativeNetRequest`.
    /// Returns `true` only when the startup spec list or filter flag actually changed (idempotent).
    pub fn set_startup_extensions(&mut self, specs: Vec<StartupExtensionSpec>, has_filters: bool) -> bool {
        if self.extensions.startup_specs == specs && self.extensions.startup_has_filters == has_filters {
            return false;
        }
        self.extensions.startup_specs = specs;
        self.extensions.startup_has_filters = has_filters;
        true
    }

    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) fn startup_extension_args(&self) -> Vec<String> {
        self.extensions.startup_specs.iter().map(StartupExtensionSpec::cli_arg).collect()
    }

    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) fn record_launched_extensions(&mut self) {
        self.extensions.launched_ext_ids =
            self.extensions.startup_specs.iter().map(|s| s.id.clone()).collect();
        if self.extensions.startup_has_filters {
            self.extensions.filter_gate.arm_pending();
        } else {
            let _ = self.extensions.filter_gate.release();
        }
    }

    /// Whether `url` is a `chrome-extension://<id>/...` page belonging to a currently configured
    /// or loaded extension.
    pub(crate) fn is_loaded_extension_url(&self, url: &str) -> bool {
        let t = url.trim();
        if t.len() <= 19 || !t.as_bytes()[..19].eq_ignore_ascii_case(b"chrome-extension://") {
            return false;
        }
        let Some((host, _)) = t[19..].split_once('/') else { return false };
        browser_extensions::crx::is_valid_ext_id(host)
            && (self.extensions.actions.iter().any(|a| a.ext_id == host)
                || self.extensions.startup_specs.iter().any(|s| s.id == host))
    }

    /// Opens an options or extension page tab for a user click (never isolated, never agent-driven).
    pub fn open_extension_page_tab(&mut self, raw_url: &str) -> u64 {
        self.open_tab_full(raw_url, Vec::new(), ContextKind::Default, false, false, true, None)
    }

    /// Live toolbar action snapshots for loaded extensions.
    pub fn extension_actions(&self) -> &[ExtensionActionSnapshot] {
        &self.extensions.actions
    }

    fn flush_released_filters(&mut self, released: Vec<(u64, String)>) -> bool {
        let changed = !released.is_empty();
        for (tab_id, url) in released {
            self.send(HostMsg::Navigate { tab_id, url });
        }
        changed
    }

    /// Ticks the 5 s DNR filter-readiness advisory ceiling and flushes held `http(s)` navigations
    /// when it expires; returns `(changed, next_wake)`.
    pub fn tick_extensions(&mut self, now: Instant) -> (bool, Option<Instant>) {
        let released = self.extensions.filter_gate.tick(now);
        let changed = self.flush_released_filters(released);
        (changed, self.extensions.filter_gate.deadline())
    }

    /// Disables/uninstalls a running extension with zero engine restart.
    pub fn disable_extension_live(&mut self, ext_id: &str) {
        if matches!(
            &self.extensions.popup,
            PopupState::Open { ext_id: id, .. } | PopupState::AwaitingUrl { ext_id: id, .. } if id == ext_id
        ) {
            self.close_extension_popup();
        }
        if self.engine_extensions() {
            self.send(HostMsg::UninstallExtension { ext_id: ext_id.to_owned() });
        }
    }

    /// Attempts zero-restart runtime re-enable of an extension that was already exempted at engine
    /// startup. Returns `false` if a brand-new install or unexempted extension requires
    /// [`Self::restart_engine_for_extensions`].
    pub fn reenable_extension_live(&mut self, ext_id: &str) -> bool {
        if !self.is_connected()
            || !self.engine_extensions()
            || !self.extensions.launched_ext_ids.contains(ext_id)
        {
            return false;
        }
        self.send(HostMsg::ReloadExtension { ext_id: ext_id.to_owned() });
        true
    }

    /// Cleanly restarts the sidecar engine with the updated `startup_extensions`, transparently
    /// restoring every open tab (`url`, `file_roots`, `device`, `isolated`, `allow_extension_pages`,
    /// `focused_tab`) without dropping any tab from the user's strip.
    pub fn restart_engine_for_extensions(&mut self) {
        self.close_extension_popup_inner(false, false);
        self.extensions.actions.clear();
        let _ = self.extensions.filter_gate.release();
        if !self.is_connected() && self.tabs.is_empty() {
            return;
        }
        self.shutdown_sidecar();
        if !self.tabs.is_empty() {
            self.requeue_tabs();
            self.ensure_connected();
        }
    }

    /// Opens a managed pane tab answering an `EngineMsg::ExtensionOpenTab` request.
    pub fn answer_extension_open_tab(&mut self, request_id: u64, raw_url: &str, file_roots: Vec<String>) -> u64 {
        self.open_tab_full(
            raw_url,
            file_roots,
            ContextKind::Default,
            false,
            false,
            true,
            Some(request_id),
        )
    }

    /// Refuses an `EngineMsg::ExtensionOpenTab` request cleanly.
    pub fn cancel_extension_open_tab(&mut self, request_id: u64) {
        self.send(HostMsg::CancelExtensionOpenTab { request_id });
    }

    pub fn has_extension_events(&self) -> bool {
        !self.extensions.open_requests.is_empty()
            || !self.extensions.focus_requests.is_empty()
            || !self.extensions.integrity_failures.is_empty()
            || !self.extensions.lifecycle_events.is_empty()
    }

    pub fn drain_extension_open_requests(&mut self) -> impl Iterator<Item = ExtensionOpenRequest> + '_ {
        self.extensions.open_requests.drain(..)
    }

    pub fn drain_extension_focus_tabs(&mut self) -> impl Iterator<Item = u64> + '_ {
        self.extensions.focus_requests.drain(..)
    }

    pub fn drain_extension_integrity_failures(&mut self) -> impl Iterator<Item = String> + '_ {
        self.extensions.integrity_failures.drain(..)
    }

    pub fn drain_extension_lifecycle_events(&mut self) -> impl Iterator<Item = ExtensionLifecycleEvent> + '_ {
        self.extensions.lifecycle_events.drain(..)
    }

    pub fn has_extension_notification_ops(&self) -> bool {
        !self.extensions.notification_ops.is_empty()
    }

    pub fn extension_notifications_enabled(&self) -> Option<bool> {
        self.extensions.notifications_enabled
    }

    pub fn drain_extension_notification_ops(&mut self) -> impl Iterator<Item = ExtensionNotificationOp> + '_ {
        self.extensions.notification_ops.drain(..)
    }

    pub fn send_extension_notification_event(&self, ext_id: String, notif_id: String, clicked: bool, by_user: bool) {
        if self.caps.extensions() {
            self.send(HostMsg::ExtensionNotificationEvent { ext_id, notif_id, clicked, by_user });
        }
    }

    pub fn set_extension_notifications_enabled(&mut self, enabled: bool) {
        if self.extensions.notifications_enabled == Some(enabled) {
            return;
        }
        self.extensions.notifications_enabled = Some(enabled);
        if self.caps.extensions() {
            self.send(HostMsg::SetNotificationsEnabled { enabled });
        }
    }

    fn push_notification_op(&mut self, op: ExtensionNotificationOp) {
        if self.extensions.notification_ops.len() >= 64 {
            self.extensions.notification_ops.pop_front();
        }
        self.extensions.notification_ops.push_back(op);
    }

    pub(crate) fn handle_extension_msg(&mut self, msg: EngineMsg) -> bool {
        match msg {
            EngineMsg::ExtensionsState { extensions, .. } => {
                self.extensions.actions = extensions;
                true
            }
            EngineMsg::ExtensionAction { action } => {
                if let Some(existing) = self.extensions.actions.iter_mut().find(|a| a.ext_id == action.ext_id) {
                    *existing = action;
                } else {
                    self.extensions.actions.push(action);
                }
                true
            }
            EngineMsg::ExtensionPopupRequested { ext_id, url } => self.open_requested_popup(ext_id, url),
            EngineMsg::ExtensionPopupResized { ext_id, width, height } => self.resize_popup(&ext_id, width, height),
            EngineMsg::ExtensionOpenTab { request_id, ext_id, url, active } => {
                // Bound pending extension tab-open requests (`review-rd274.md` binding condition).
                if self.extensions.open_requests.len() >= 16 {
                    self.send(HostMsg::CancelExtensionOpenTab { request_id });
                    return false;
                }
                self.extensions.open_requests.push_back(ExtensionOpenRequest { request_id, ext_id, url, active });
                true
            }
            EngineMsg::ExtensionFocusTab { tab_id } => {
                self.extensions.focus_requests.push_back(tab_id);
                true
            }
            EngineMsg::ExtensionFiltersReady => {
                let released = self.extensions.filter_gate.release();
                self.flush_released_filters(released);
                true
            }
            EngineMsg::ExtensionUninstalled { ext_id, ok, error } => {
                if ok {
                    self.extensions.actions.retain(|a| a.ext_id != ext_id);
                }
                self.extensions.lifecycle_events.push_back(ExtensionLifecycleEvent::Uninstalled { ext_id, ok, error });
                true
            }
            EngineMsg::ExtensionReloaded { ext_id, ok, error } => {
                self.extensions.lifecycle_events.push_back(ExtensionLifecycleEvent::Reloaded { ext_id, ok, error });
                true
            }
            EngineMsg::ExtensionIntegrityFailed { ext_id } => {
                self.extensions.integrity_failures.push_back(ext_id);
                true
            }
            EngineMsg::ExtensionNotificationShow { ext_id, ext_name, notif_id, body } => {
                self.push_notification_op(ExtensionNotificationOp::Show { ext_id, ext_name, notif_id, body });
                true
            }
            EngineMsg::ExtensionNotificationClear { ext_id, notif_id } => {
                self.push_notification_op(ExtensionNotificationOp::Clear { ext_id, notif_id });
                true
            }
            _ => false,
        }
    }

    pub(crate) fn on_extensions_ready(&mut self, extensions: bool) {
        if extensions && let Some(enabled) = self.extensions.notifications_enabled {
            self.send(HostMsg::SetNotificationsEnabled { enabled });
        }
        if !extensions || !self.extensions.startup_has_filters {
            let released = self.extensions.filter_gate.release();
            self.flush_released_filters(released);
            return;
        }
        self.extensions.filter_gate.start_deadline(Instant::now());
        self.send(HostMsg::ListExtensions { request_id: 0 });
    }

    pub(crate) fn on_tab_closed_extensions(&mut self, id: u64) {
        self.extensions.filter_gate.cancel_tab(id);
        if matches!(
            self.extensions.popup,
            PopupState::Open { about_tab: Some(tid), .. } | PopupState::AwaitingUrl { about_tab: Some(tid), .. }
                if tid == id
        ) {
            self.close_extension_popup_inner(false, false);
        }
    }
}