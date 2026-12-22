//! Chrome MV3 extension host over a private, in-process anonymous CDP pipe.
//!
//! Architecture & trust boundaries:
//! - Starts Chromium with `--disable-extensions` (0 extensions) or
//!   `--disable-extensions-except=<inert 100-byte stub manifests>` (>=1 extension), permanently
//!   blocking Windows Registry and macOS/Linux external JSON loaders while keeping
//!   `cef::initialize()` at ~170 ms.
//! - Full parallel hardware-accelerated SHA-256 tree verification runs concurrently with
//!   `cef::initialize()`; verified extensions parse `ExtensionManifest` from the exact hashed
//!   bytes (zero re-read TOCTOU) and upgrade via `Extensions.loadUnpacked` (DNR filters first).
//! - Private anonymous OS pipe (`pipe.rs`: `bInheritHandle = FALSE` on Windows, verified vacant
//!   `FD_CLOEXEC` FDs 3/4 on Unix) with bounded inbound/outbound queues and non-blocking writes.
//! - Every `Runtime.bindingCalled` requires verified default world (`isDefault == true`,
//!   `type == "default"`, `origin == chrome-extension://<ext_id>`, and main frame on pages),
//!   and `Page.frameNavigated` immediately detaches any page that navigates off-origin.
//! - Every shimmed RPC method and event subscription enforces an exact allow-list, MV3
//!   permission gates, agent-tab protection, and per-extension rate limits on the Rust side.

#![deny(unsafe_code)]

mod cdp;
pub mod context_menus;
pub mod integrity;
mod lifecycle;
pub mod manifest;
pub mod pipe;
mod rpc;
mod shared;
pub mod sw_wake;
mod tab_lifecycle;
mod tabs;
pub mod web_nav;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use self::integrity::VerifiedExtension;
use self::manifest::{ExtensionManifest, extension_label, extension_page_url};
use self::pipe::{CdpPipe, PipeInbound};
use tab_lifecycle::ExtTabLifecycle;

pub(super) const WINDOW_ID: i32 = 1;
pub(super) const WINDOW_ID_NONE: i32 = -1;
pub(super) const WINDOW_ID_CURRENT: i32 = -2;
include!(concat!(env!("OUT_DIR"), "/shim_parts.rs"));

/// Sliding-window per-extension rate limiter (blocks tab bombs and icon/resize floods).
#[derive(Clone, Debug, Default)]
pub(super) struct RateWindow {
    stamps: VecDeque<Instant>,
}

impl RateWindow {
    pub(super) fn allow(&mut self, now: Instant, window: Duration, max: usize) -> bool {
        while self
            .stamps
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= window)
        {
            self.stamps.pop_front();
        }
        if self.stamps.len() >= max {
            return false;
        }
        self.stamps.push_back(now);
        true
    }
}

/// Effects the extension host asks `EngineManager` to perform on CEF browsers or the wire.
#[derive(Debug)]
pub enum ExtEffect {
    OpenTab { ext_id: String, url: String, active: bool, reply_to: Option<(String, i64, String)> },
    NavigateTab { engine_tab_id: u64, url: String },
    FocusTab { engine_tab_id: u64 },
    CloseTab { engine_tab_id: u64 },
    ReloadTab { engine_tab_id: u64, ignore_cache: bool },
    OpenSeedProbe { url: String },
    CloseSeedProbe,
    ActionUpdated(ExtensionActionSnapshot),
    ExtensionsSynced(Vec<ExtensionActionSnapshot>),
    FiltersReady,
    IntegrityFailed { ext_id: String },
    PopupResized { ext_id: String, width: u32, height: u32 },
    OpenPopup { ext_id: String, url: String },
    ExtensionUninstalled { ext_id: String, ok: bool, error: Option<String> },
    ExtensionReloaded { ext_id: String, ok: bool, error: Option<String> },
    NotificationShow { ext_id: String, ext_name: String, notif_id: String, body: String },
    NotificationClear { ext_id: String, notif_id: String },
    /// Wakes a Chromium-suspended MV3 service worker via `ServiceWorker.startWorker` so queued
    /// user-initiated events (`action.onClicked`, `contextMenus.onClicked`, `notifications.*`)
    /// deliver reliably after >30 s idle (`worker-events.ts:48`).
    WakeExtensionWorker { ext_id: String },
}

impl ExtEffect {
    pub(super) fn uninstall_err(ext_id: impl Into<String>, error: impl Into<String>) -> Self {
        Self::ExtensionUninstalled { ext_id: ext_id.into(), ok: false, error: Some(error.into()) }
    }

    pub(super) fn reload_err(ext_id: impl Into<String>, error: impl Into<String>) -> Self {
        Self::ExtensionReloaded { ext_id: ext_id.into(), ok: false, error: Some(error.into()) }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtensionActionSnapshot {
    pub ext_id: String,
    pub name: String,
    pub version: String,
    pub title: String,
    pub popup: Option<String>,
    pub options: Option<String>,
    pub icon: Option<String>,
    pub badge_text: String,
    pub badge_color: Option<String>,
    pub badge_text_color: Option<String>,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ShimMetrics {
    pub sw_boots: u64,
    pub sw_attach_to_resume_us: Vec<u64>,
    pub sw_shim_eval_us: Vec<u64>,
    pub page_boots: u64,
    pub page_attach_to_resume_us: Vec<u64>,
    pub page_shim_eval_us: Vec<u64>,
    pub rpc_calls: u64,
    pub sw_restarts: u64,
    #[serde(default)]
    pub sw_uncaught_exceptions: u64,
    #[serde(default)]
    pub sw_exception_samples: Vec<String>,
    #[serde(default)]
    pub sw_wakes: u64,
}

#[derive(Clone, Debug)]
pub(super) struct ExtTab {
    pub engine_tab_id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub active: bool,
    pub agent_driven: bool,
    pub width: i32,
    pub height: i32,
    pub muted: bool,
    pub audible: bool,
    pub lifecycle: ExtTabLifecycle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionKind {
    ServiceWorker,
    ExtensionPage,
    PopupPage,
    SeedProbe,
    /// Extension dedicated/shared worker or extension iframe: receives ONLY `Fetch.enable`
    /// (`file://*` blocker) and NEVER `__ocExtCall` or `shim.js`.
    FileGuardOnly,
}

#[derive(Clone, Debug)]
pub(super) struct ExecutionContextMeta {
    pub origin: String,
    pub is_default: bool,
    pub ctx_type: String,
    pub frame_id: Option<String>,
}

use self::cdp::{AttachGate, AttachGateEffect, AttachGateEvent, ShimState};

#[derive(Debug)]
pub(super) struct AttachedSession {
    pub ext_id: String,
    pub target_id: String,
    pub kind: SessionKind,
    pub url: String,
    /// True when this `FileGuardOnly` session is an extension `iframe` (so crash-reload re-applies
    /// `Page.enable` + `IFRAME_LOCKDOWN_JS`, READER-7 #592 R2).
    pub is_iframe: bool,
    pub chromium_tab_id: Option<i32>,
    pub main_frame_id: Option<String>,
    pub last_popup_size: Option<(u32, u32)>,
    pub attach_started: Instant,
    pub gate: AttachGate,
    pub shim: ShimState,
}

impl AttachedSession {
    pub(super) fn new(
        ext_id: String,
        target_id: String,
        kind: SessionKind,
        url: String,
        was_paused: bool,
        is_iframe: bool,
    ) -> Self {
        Self {
            ext_id, target_id, kind, url, is_iframe,
            chromium_tab_id: None, main_frame_id: None, last_popup_size: None,
            attach_started: Instant::now(),
            gate: AttachGate::new(was_paused),
            shim: ShimState::Unshimmed,
        }
    }

    pub(super) fn reset_setup(&mut self, was_paused: bool) {
        self.gate.step(AttachGateEvent::Reset { was_paused });
        self.shim = ShimState::Unshimmed;
    }

    pub(super) fn is_shimmed(&self) -> bool {
        self.shim.is_ready()
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ActionValues {
    pub title: Option<String>,
    pub popup: Option<String>,
    pub badge_text: Option<String>,
    pub badge_color: Option<String>,
    pub badge_text_color: Option<String>,
    pub icon: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ActionState {
    pub all: ActionValues,
    pub tabs: HashMap<i32, ActionValues>,
}

fn overlay<T: Clone>(dst: &mut Option<T>, src: &Option<T>) {
    if src.is_some() {
        dst.clone_from(src);
    }
}

impl ActionState {
    pub(super) fn for_tab(&self, tab_id: Option<i32>) -> ActionValues {
        let mut out = self.all.clone();
        if let Some(tid) = tab_id
            && let Some(ov) = self.tabs.get(&tid)
        {
            overlay(&mut out.title, &ov.title);
            overlay(&mut out.popup, &ov.popup);
            overlay(&mut out.badge_text, &ov.badge_text);
            overlay(&mut out.badge_color, &ov.badge_color);
            overlay(&mut out.badge_text_color, &ov.badge_text_color);
            overlay(&mut out.icon, &ov.icon);
            overlay(&mut out.enabled, &ov.enabled);
        }
        out
    }

    pub(super) fn apply(&mut self, tab_id: Option<i32>, f: impl FnOnce(&mut ActionValues)) {
        match tab_id {
            None => f(&mut self.all),
            Some(tid) => {
                if self.tabs.contains_key(&tid) || self.tabs.len() < 256 {
                    f(self.tabs.entry(tid).or_default());
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct LoadedExt {
    pub dir: PathBuf,
    /// When the extension was staged into a per-stage `_rt/<ext_id>-<seq>` mirror (because its
    /// manifest declared permissions stripped from Chromium C++), holds that mirror path so
    /// uninstall, failed post-load verify, or reload replacement cleans it up promptly (F1).
    pub staged_dir: Option<PathBuf>,
    pub sha256: String,
    pub manifest: ExtensionManifest,
    pub is_unpacked: bool,
    pub loaded: bool,
    pub boot_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExpectedTarget {
    WebTab,
    Popup { ext_id: String },
    ExtensionPage { ext_id: String },
    SeedProbe { ext_id: String },
    IsolatedTab,
}

pub(super) struct PendingRpc {
    pub session_id: String,
    pub ext_id: String,
    pub req_id: i64,
    pub name: String,
    pub args: Vec<Value>,
}

pub(super) struct ProbeInFlight {
    pub probe_id: i64,
    pub sid: String,
    pub sent_at: Instant,
    pub candidates: Vec<i32>,
}

pub struct ExtensionHost {
    pub(super) pipe: CdpPipe,
    inbound_rx: Receiver<PipeInbound>,
    wake_pending: Arc<AtomicBool>,
    next_cdp_id: i64,
    pub(super) extensions: HashMap<String, LoadedExt>,
    pub(super) verified_startup: HashMap<String, VerifiedExtension>,
    pub(super) stub_dirs_by_id: HashMap<String, PathBuf>,
    pub(super) stub_root: Option<PathBuf>,
    pub(super) sessions: HashMap<String, AttachedSession>,
    /// Tracks `(session_id, executionContextId) -> ExecutionContextMeta` (origin, isDefault,
    /// type, frameId) so `Runtime.bindingCalled` only accepts verified default-world calls.
    pub(super) execution_contexts: HashMap<(String, i64), ExecutionContextMeta>,
    pub(super) subscribers: HashMap<String, HashMap<String, HashSet<String>>>,
    pub(super) tabs: Vec<ExtTab>,
    pub(super) actions: HashMap<String, ActionState>,
    pub(super) context_menus: Arc<std::sync::Mutex<context_menus::ExtensionContextMenuCatalog>>,
    pub(super) web_nav: web_nav::WebNavTracker,
    pub(super) expected_targets: VecDeque<ExpectedTarget>,
    pub(super) seed_session_id: Option<i32>,
    pub(super) seed_probe_started: bool,
    pub(super) seed_eval_id: Option<i64>,
    /// Per-extension `engine_tab_id -> chromium_tab_id` map so one low-privilege extension can
    /// never poison another extension's Chromium tab ID mappings (READER-12 #6).
    pub(super) ext_tab_ids: HashMap<String, HashMap<u64, i32>>,
    pub(super) ext_last_known_session_id: HashMap<String, i32>,
    /// Per extension, the Chromium id of the tab last announced through `tabs.onActivated`.
    pub(super) announced_active: HashMap<String, i32>,
    pub(super) next_probe_id: i64,
    pub(super) pending_rpcs: Vec<PendingRpc>,
    pub(super) probe_in_flight: HashMap<String, ProbeInFlight>,
    pub(super) failed_probe_sessions: HashSet<String>,
    pub(super) pending_startup_loads: HashMap<i64, String>,
    pub(super) pending_filter_ids: HashSet<String>,
    pub(super) filters_ready_emitted: bool,
    pub(super) queued_clicks: Vec<String>,
    pub(super) pending_uninstall_upgrade: HashMap<i64, String>,
    pub(super) pending_stub_cleanup: HashMap<i64, String>,
    pub(super) pending_uninstall_cmd: HashMap<i64, String>,
    pub(super) pending_reload_cmd: HashMap<i64, String>,
    /// Pre-resume setup CDP command IDs mapped to their session ID so any setup error transitions
    /// `sess.gate` to `AttachGate::FailedHold` (READER-7 R1).
    pub(super) pending_setup_cmds: HashMap<i64, String>,
    /// Tracks `Fetch.enable` command IDs waiting for Chromium's reply before advancing `AttachGate`.
    /// Value is `(session_id, send_resume_when_confirmed)`.
    pub(super) pending_fetch_resume: HashMap<i64, (String, bool)>,
    /// Duplicate SW `Target.attachedToTarget` sessions held quiet while the primary SW session is
    /// still waiting on `Fetch.enable` or post-load verification (`ext.loaded`), keyed by `targetId`.
    /// Released only after BOTH confirm (fail-closed if either fails; avoids waitForDebugger deadlock).
    pub(super) deferred_dup_sw_detaches: HashMap<String, Vec<(String, bool)>>,
    sw_wake: sw_wake::SwWakeState,
    pub(super) pipe_closed: bool,
    pub(super) open_tab_rates: HashMap<String, RateWindow>,
    pub(super) action_rates: HashMap<String, RateWindow>,
    pub(super) popup_resize_rates: HashMap<String, RateWindow>,
    pub(super) notification_rates: HashMap<String, RateWindow>,
    pub(super) notifications: HashMap<String, Vec<String>>,
    pub(super) notifications_enabled: bool,
    pub(super) window_created: bool,
    pub(super) window_focused: bool,
    pub(super) window_width: i32,
    pub(super) window_height: i32,
    pub metrics: ShimMetrics,
}

impl ExtensionHost {
    pub fn new(
        pipe: CdpPipe,
        inbound_rx: Receiver<PipeInbound>,
        wake_pending: Arc<AtomicBool>,
        stub_dirs_by_id: HashMap<String, PathBuf>,
        stub_root: Option<PathBuf>,
        menu_storage_dir: Option<PathBuf>,
    ) -> Self {
        let listener_storage_dir = menu_storage_dir
            .as_deref()
            .and_then(|d| d.parent().map(|p| p.join("opencode-ext-listeners")));
        let catalog = match menu_storage_dir {
            Some(dir) => context_menus::ExtensionContextMenuCatalog::with_storage_dir(dir),
            None => context_menus::ExtensionContextMenuCatalog::default(),
        };
        Self {
            pipe, inbound_rx, wake_pending, stub_dirs_by_id, stub_root,
            next_cdp_id: 2, // id=1 was pre-written Target.setAutoAttach
            extensions: HashMap::new(), verified_startup: HashMap::new(), sessions: HashMap::new(),
            execution_contexts: HashMap::new(), subscribers: HashMap::new(), tabs: Vec::new(),
            actions: HashMap::new(), context_menus: Arc::new(std::sync::Mutex::new(catalog)),
            web_nav: web_nav::WebNavTracker::default(), expected_targets: VecDeque::new(),
            seed_session_id: None, seed_probe_started: false, seed_eval_id: None,
            ext_tab_ids: HashMap::new(), ext_last_known_session_id: HashMap::new(),
            announced_active: HashMap::new(), next_probe_id: 1, pending_rpcs: Vec::new(),
            probe_in_flight: HashMap::new(), failed_probe_sessions: HashSet::new(),
            pending_startup_loads: HashMap::new(), pending_filter_ids: HashSet::new(),
            filters_ready_emitted: false, queued_clicks: Vec::new(),
            pending_uninstall_upgrade: HashMap::new(), pending_stub_cleanup: HashMap::new(),
            pending_uninstall_cmd: HashMap::new(), pending_reload_cmd: HashMap::new(),
            pending_setup_cmds: HashMap::new(), pending_fetch_resume: HashMap::new(),
            deferred_dup_sw_detaches: HashMap::new(),
            sw_wake: sw_wake::SwWakeState::with_storage_dir(listener_storage_dir),
            pipe_closed: false, open_tab_rates: HashMap::new(), action_rates: HashMap::new(),
            popup_resize_rates: HashMap::new(), notification_rates: HashMap::new(),
            notifications: HashMap::new(),
            // Off until the app says Settings > Notifications allows them, so `getPermissionLevel`
            // never answers "granted" in the moment before `SetNotificationsEnabled` arrives.
            notifications_enabled: false,
            window_created: false, window_focused: false, window_width: 1280, window_height: 800,
            metrics: ShimMetrics::default(),
        }
    }

    fn mark_pipe_closed(&mut self, effects: &mut Vec<ExtEffect>) {
        if !self.pipe_closed {
            self.pipe_closed = true;
            effects.extend(self.on_pipe_closed());
        }
    }

    /// Drains up to 64 inbound CDP pipe messages per pump tick plus checks probe timeouts.
    /// The second value is `true` when draining reached the 64-message cap so the caller wakes
    /// immediately for any remaining queued frames even if this batch yielded no effects.
    pub fn drain_inbound(&mut self) -> (Vec<ExtEffect>, bool) {
        self.wake_pending.store(false, Ordering::Release);
        let mut effects = Vec::new();
        let mut hit_cap = true;
        for _ in 0..64 {
            match self.inbound_rx.try_recv() {
                Ok(PipeInbound::Message(val)) => effects.extend(self.on_cdp_message(val)),
                Ok(PipeInbound::FrameDropped) => effects.extend(self.on_frame_dropped()),
                Ok(PipeInbound::Closed) => self.mark_pipe_closed(&mut effects),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    hit_cap = false;
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.mark_pipe_closed(&mut effects);
                    hit_cap = false;
                    break;
                }
            }
        }
        effects.extend(self.tick_timeouts());
        (effects, hit_cap)
    }

    /// Whether any extension CDP command, probe, or coalesced wake is still in flight while the
    /// pipe remains open.
    pub fn has_in_flight(&self) -> bool {
        !self.pipe_closed
            && (self.wake_pending.load(Ordering::Acquire)
                || self.seed_eval_id.is_some()
                || !self.probe_in_flight.is_empty()
                || !self.pending_rpcs.is_empty()
                || !self.pending_startup_loads.is_empty()
                || !self.pending_uninstall_upgrade.is_empty()
                || !self.pending_stub_cleanup.is_empty()
                || !self.pending_uninstall_cmd.is_empty()
                || !self.pending_reload_cmd.is_empty()
                || !self.pending_setup_cmds.is_empty()
                || !self.pending_fetch_resume.is_empty()
                || !self.queued_clicks.is_empty())
    }

    /// How many extensions are installed (Clear browsing data keeps their service workers).
    pub fn installed_count(&self) -> usize {
        self.extensions.len()
    }

    pub fn filters_ready(&self) -> bool {
        self.filters_ready_emitted
    }

    pub fn close_pipe(&self) {
        self.pipe.close();
    }

    pub fn list_actions(&self) -> Vec<ExtensionActionSnapshot> {
        self.extensions.keys().filter_map(|id| self.action_snapshot(id)).collect()
    }

    pub fn has_clipboard_write(&self, ext_id: &str) -> bool {
        self.extensions.get(ext_id).is_some_and(|e| e.manifest.has_permission("clipboardWrite"))
    }

    pub fn clipboard_write_ext_ids(&self) -> HashSet<String> {
        self.extensions
            .iter()
            .filter(|(_, e)| e.manifest.has_permission("clipboardWrite"))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn registered_ext_ids(&self) -> HashSet<String> {
        self.extensions.keys().cloned().collect()
    }

    pub fn action_snapshot(&self, ext_id: &str) -> Option<ExtensionActionSnapshot> {
        let ext = self.extensions.get(ext_id)?;
        let active_tid = self.active_chromium_tab_id_for(ext_id);
        let vals = self.actions.get(ext_id).map(|s| s.for_tab(active_tid)).unwrap_or_default();
        let def_title = ext
            .manifest
            .action
            .as_ref()
            .and_then(|a| a.default_title.clone())
            .unwrap_or_else(|| ext.manifest.name.clone());
        let def_popup = ext.manifest.action.as_ref().and_then(|a| a.default_popup.clone());
        let popup = vals.popup.or(def_popup).as_deref().and_then(|f| extension_page_url(ext_id, f));
        let options = ext.manifest.options_page.as_deref().and_then(|f| extension_page_url(ext_id, f));
        Some(ExtensionActionSnapshot {
            ext_id: ext_id.to_owned(),
            name: ext.manifest.name.clone(),
            version: ext.manifest.version.clone(),
            title: extension_label(vals.title.as_deref().unwrap_or(&def_title)),
            popup,
            options,
            icon: vals.icon.or_else(|| ext.manifest.icon_data_url.clone()),
            badge_text: extension_label(vals.badge_text.as_deref().unwrap_or("")),
            badge_color: vals.badge_color,
            badge_text_color: vals.badge_text_color,
            enabled: vals.enabled.unwrap_or(true),
        })
    }

    pub fn context_menu_catalog(&self) -> Arc<std::sync::Mutex<context_menus::ExtensionContextMenuCatalog>> {
        self.context_menus.clone()
    }

    pub fn set_notifications_enabled(&mut self, enabled: bool) {
        self.notifications_enabled = enabled;
    }

    /// Drops extension `ext_id`'s notifications, for the app to take its toasts down.
    pub(super) fn forget_notifications(&mut self, ext_id: &str) -> Vec<ExtEffect> {
        self.notifications
            .remove(ext_id)
            .unwrap_or_default()
            .into_iter()
            .map(|notif_id| ExtEffect::NotificationClear { ext_id: ext_id.to_owned(), notif_id })
            .collect()
    }

    fn has_live_subscriber(&self, event: &str, ext_id: &str) -> bool {
        self.subscribers
            .get(event)
            .and_then(|by_ext| by_ext.get(ext_id))
            .is_some_and(|sids| !sids.is_empty())
    }

    fn emit_event(&mut self, event: &str, args: Vec<Value>, only_ext: Option<&str>) {
        let Some(by_ext) = self.subscribers.get(event) else {
            return;
        };
        let targets: Vec<String> = by_ext
            .iter()
            .filter(|(eid, _)| only_ext.is_none_or(|wanted| wanted == eid.as_str()))
            .flat_map(|(_, sids)| sids.iter().cloned())
            .collect();
        let msg = json!({ "kind": "event", "name": event, "args": args });
        for sid in targets {
            self.push_to_session(&sid, &msg);
        }
    }

    /// Delivers a user-initiated event to `ext_id` immediately when a live subscriber exists, or
    /// queues it (bounded to 16 entries / 64 KiB / 10 s TTL) ONLY if `ext_id` is currently loaded
    /// AND its service worker is known to listen for `event`, returning `WakeExtensionWorker`.
    fn emit_or_wake_event(&mut self, event: &str, args: Vec<Value>, ext_id: &str) -> Option<ExtEffect> {
        if !self.is_loaded_extension(ext_id) {
            return None;
        }
        if self.has_live_subscriber(event, ext_id) {
            self.emit_event(event, args, Some(ext_id));
            return None;
        }
        if self.sw_wake.enqueue_if_listening(ext_id, event, args) {
            self.metrics.sw_wakes += 1;
            Some(ExtEffect::WakeExtensionWorker { ext_id: ext_id.to_owned() })
        } else {
            None
        }
    }

    pub(super) fn broadcast_active_tab_for(&mut self, ext_id: &str, cid: i32) {
        let sids: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                s.ext_id == ext_id
                    && s.is_shimmed()
                    && !matches!(s.kind, SessionKind::SeedProbe | SessionKind::FileGuardOnly)
            })
            .map(|(sid, _)| sid.clone())
            .collect();
        let msg = json!({ "kind": "active_tab", "tabId": cid });
        for sid in sids {
            self.push_to_session(&sid, &msg);
        }
    }

    pub(super) fn reply_ok(&mut self, sid: &str, req_id: i64, value: Value) {
        self.push_to_session(sid, &json!({ "kind": "reply", "reqId": req_id, "ok": true, "value": value }));
    }

    pub(super) fn reply_err(&mut self, sid: &str, req_id: i64, error: &str) {
        self.push_to_session(sid, &json!({ "kind": "reply", "reqId": req_id, "ok": false, "error": error }));
    }

    pub(super) fn push_to_session(&mut self, sid: &str, msg: &Value) {
        let expr = format!("globalThis.__ocExtRecv?.({msg})");
        let id = self.alloc_id();
        self.pipe.send_rpc(&json!({
            "id": id,
            "sessionId": sid,
            "method": "Runtime.evaluate",
            "params": { "expression": expr }
        }));
    }

    pub(super) fn allow_open_tab(&mut self, ext_id: &str) -> bool {
        check_rate(&mut self.open_tab_rates, ext_id, 10, 8)
    }

    pub(super) fn allow_action_update(&mut self, ext_id: &str) -> bool {
        check_rate(&mut self.action_rates, ext_id, 1, 30)
    }

    pub(super) fn allow_popup_resize(&mut self, ext_id: &str) -> bool {
        check_rate(&mut self.popup_resize_rates, ext_id, 1, 30)
    }

    pub(super) fn allow_notification(&mut self, ext_id: &str) -> bool {
        check_rate(&mut self.notification_rates, ext_id, 10, 10)
    }

    pub(super) fn alloc_id(&mut self) -> i64 {
        let id = self.next_cdp_id;
        self.next_cdp_id += 1;
        id
    }

    pub(super) fn send_cdp(&mut self, method: &str, params: Value, session_id: Option<&str>) -> i64 {
        let id = self.alloc_id();
        let mut payload = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            payload["sessionId"] = Value::String(sid.to_owned());
        }
        self.pipe.send(&payload);
        id
    }
}

fn check_rate(rates: &mut HashMap<String, RateWindow>, ext_id: &str, secs: u64, max: usize) -> bool {
    rates
        .entry(ext_id.to_owned())
        .or_default()
        .allow(Instant::now(), Duration::from_secs(secs), max)
}

pub(super) fn shim_source(is_popup: bool, declared_perms: &[String]) -> String {
    let popup = if is_popup { "true" } else { "false" };
    let perms_est: usize = 2 + declared_perms.iter().map(|p| p.len() + 3).sum::<usize>();
    let mut buf = Vec::with_capacity(
        SHIM_PART_0.len() + popup.len() + SHIM_PART_1.len() + perms_est + SHIM_PART_2.len(),
    );
    buf.extend_from_slice(SHIM_PART_0.as_bytes());
    buf.extend_from_slice(popup.as_bytes());
    buf.extend_from_slice(SHIM_PART_1.as_bytes());
    let perms_start = buf.len();
    if serde_json::to_writer(&mut buf, declared_perms).is_err() {
        buf.truncate(perms_start);
        buf.extend_from_slice(b"[]");
    }
    buf.extend_from_slice(SHIM_PART_2.as_bytes());
    String::from_utf8(buf).unwrap_or_default()
}