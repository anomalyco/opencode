//! Sidecar connection and multi-tab state, including the Rune frame handle for each tab.

mod audio;
mod bytes;
mod ids;
mod input;
mod navigation;
mod poll;
mod residency;
mod snapshot;

pub(crate) use input::KeyForward;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rune::{KeyEvent, Tx, Waker};
use serde_json::Value;

use crate::frame::{self, TabSurface};
use crate::installer::EngineStatus;
#[cfg(not(feature = "engine"))]
use crate::machine::EngineEffect;
#[cfg(feature = "engine")]
use crate::machine::UpdateCheck;
use crate::machine::{EngineCaps, EngineEvent, EngineProbe, SharedEngine};
use crate::protocol::{
    ContextKind, CursorKind, DownloadFile, DownloadSaveRequest, EngineMsg, HostMsg,
    PageContextMenu, PickedElement, PreviewKindTag, PreviewSpec, RemoteProxyConfig,
};
use crate::site_zoom::SiteZoom;

#[cfg(all(feature = "engine", windows))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum WinStartupTier { #[default] Untracked = 0, AwaitingHandover = 1, HardwareGpu = 2, Software = 3 }

#[cfg(all(feature = "engine", windows))]
mod win_startup_luid {
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

    use super::WinStartupTier;

    static FAST_TIER: AtomicU8 = AtomicU8::new(0);
    static GATE: OnceLock<(Mutex<WinStartupTier>, Condvar)> = OnceLock::new();

    pub(crate) fn gate() -> &'static (Mutex<WinStartupTier>, Condvar) {
        GATE.get_or_init(|| (Mutex::new(WinStartupTier::Untracked), Condvar::new()))
    }

    /// Wakes waiters after generation or adapter LUID updates; call with `shared` unlocked.
    pub(crate) fn notify() {
        if let Some((lock, cvar)) = GATE.get() {
            drop(lock.lock().unwrap_or_else(PoisonError::into_inner));
            cvar.notify_all();
        }
    }

    #[inline]
    pub(super) fn note_render_tier(tier: Option<rune::RenderTier>) {
        let want = match tier {
            None => 1,
            Some(t) if t.is_software() => 3,
            Some(_) => 2,
        };
        let cur = FAST_TIER.load(Ordering::Relaxed);
        if cur == want || (tier.is_none() && cur != 0) {
            return;
        }
        let (lock, cvar) = gate();
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let next = match tier {
            None if *state == WinStartupTier::Untracked => WinStartupTier::AwaitingHandover,
            None => *state,
            Some(t) if t.is_software() => WinStartupTier::Software,
            Some(_) => WinStartupTier::HardwareGpu,
        };
        let changed = *state != next;
        *state = next;
        FAST_TIER.store(next as u8, Ordering::Release);
        drop(state);
        if changed {
            cvar.notify_all();
        }
    }
}

#[cfg(all(feature = "engine", windows))]
pub(crate) use win_startup_luid::{gate as win_startup_tier_gate, notify as notify_win_startup_tier_gate};
#[cfg(not(all(feature = "engine", windows)))]
#[inline]
pub(crate) fn notify_win_startup_tier_gate() {}

#[derive(Clone, Debug)]
pub struct BrowserTab {
    pub device: Option<crate::device::Device>,
    pub id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub audible: bool,
    pub audio: crate::audio::TabAudio,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub zoom: f64,
    pub cursor: CursorKind,
    /// Wheel-scroll cursor deferral state machine (avoids full-window UI rebuilds on scroll).
    pub(crate) scroll_cursor: crate::scroll_cursor::ScrollCursor,
    /// Why the page shows no document (`TabSnapshot::load_error`).
    pub load_error: Option<String>,
    /// Site favicon as a bounded `data:image/png;base64,...` data URL (`UP-109` `#65094`).
    pub favicon: Option<String>,
    /// Set on isolated `oc-preview://` tabs so chrome renders them as previews.
    pub preview: Option<PreviewKindTag>,
    /// Live preview grant specification (reused across reconnects & remote/artifact proxy validation).
    pub preview_spec: Option<PreviewSpec>,
    /// Why the last navigation on this page was refused while keeping the document (`policy::Refusal`).
    pub refusal: Option<String>,
    /// Count of refused navigations on this page, so repeated refusals end the address field's hold.
    pub rejected: u64,
    pub inspecting: bool,
    /// What the page downloaded, oldest first (`DownloadFile`), for the agent's tools.
    pub files: Vec<DownloadFile>,
    /// Page dialogs, permissions, HTTP auth, and blocked pop-up state (`prompts`).
    pub prompts: crate::prompts::TabPromptState,
    /// Per-tab in-page search state (`find.rs`).
    pub find: crate::find::FindState,
    pub surface: TabSurface,
    /// Surface layout origin in zoomed window points (for anchoring page context menus).
    pub surface_origin: (f32, f32),
    pub view_zoom: f32,
    /// Storage/cookie/extension isolation context (`Default`, `Preview`, `Artifact`, `Private`, or `RemoteServer`).
    pub context: ContextKind,
    /// User-opened tab allowed to host loaded `chrome-extension://` pages (never agent/isolated).
    pub allow_extension_pages: bool,
    pub(crate) file_roots: Vec<String>,
    pub(crate) viewport_pt: (f32, f32),
    pub(crate) scale: f32,
    pub(crate) sent_resize: Option<(f32, f32, f32)>,
    /// Whether this tab has an open (or queued) backing tab in the engine (`false` for fail-closed
    /// unproxied/unsupported/refused-open tabs so subsequent `navigate` promotes cleanly).
    pub(crate) has_engine_tab: bool,
    /// True once the engine has emitted at least one `TabUpdate`/`TabList` snapshot for this tab.
    pub(crate) engine_confirmed: bool,
    /// Explicit residency phase (`Active`, `Hidden`, `Frozen`, `Hibernated`, `Waking`).
    pub(crate) residency: crate::residency::TabResidency,
}

impl BrowserTab {
    /// Whether this tab currently has a live (or queued) backing tab in the engine.
    pub fn has_engine_tab(&self) -> bool {
        self.has_engine_tab
    }

    /// Whether the engine has emitted at least one `TabUpdate`/`TabList` snapshot for this tab.
    pub fn engine_confirmed(&self) -> bool {
        self.engine_confirmed
    }

    /// Current explicit residency phase (mutated exclusively via `residency::step`).
    pub fn residency(&self) -> crate::residency::TabResidency {
        self.residency
    }

    /// Active `(emulation_scale, is_mobile)` for pointer resolution (`chromium.ts:2486-2499`).
    pub fn emulation_info(&self) -> (f64, bool) {
        self.device.as_ref().map_or((1.0, false), |d| {
            (
                f64::from(d.fit([self.viewport_pt.0, self.viewport_pt.1])).clamp(0.25, 4.0),
                d.profile != crate::device::Profile::Desktop,
            )
        })
    }

    pub(super) fn device_emulation(&self) -> Option<(crate::device::Device, f32)> {
        self.device
            .as_ref()
            .map(|d| (d.clone(), d.fit([self.viewport_pt.0, self.viewport_pt.1])))
    }

    pub(crate) fn fail_refusal(&mut self, reason: impl Into<String>) {
        self.loading = false;
        self.refusal = Some(reason.into());
        self.rejected = self.rejected.saturating_add(1);
    }

    pub(crate) fn abort_pending_open(&mut self, reason: impl Into<String>) {
        self.url = "about:blank".into();
        self.has_engine_tab = false;
        self.fail_refusal(reason);
    }

    /// Reclaims excess heap capacity on an already-hibernated tab while preserving its UI
    /// metadata, downloads, and prompt state. Never modifies live/hidden/frozen tabs.
    pub fn compact_hibernated(&mut self) {
        if !self.residency.is_hibernated() {
            return;
        }
        match &mut self.find {
            crate::find::FindState::Closed { query }
            | crate::find::FindState::Editing { query }
            | crate::find::FindState::Searching { query }
            | crate::find::FindState::Found { query, .. } => {
                if query.capacity() > query.len() {
                    query.shrink_to_fit();
                }
            }
        }
        self.prompts.visit_permissions.shrink_to_fit();
        self.prompts.auth_attempts.shrink_to_fit();
        self.prompts.auth_dismissed.shrink_to_fit();
        if self.url.capacity() > self.url.len() {
            self.url.shrink_to_fit();
        }
        if self.title.capacity() > self.title.len() {
            self.title.shrink_to_fit();
        }
        if let Some(fav) = &mut self.favicon
            && fav.capacity() > fav.len()
        {
            fav.shrink_to_fit();
        }
        if let Some(err) = &mut self.load_error
            && err.capacity() > err.len()
        {
            err.shrink_to_fit();
        }
        if let Some(refusal) = &mut self.refusal
            && refusal.capacity() > refusal.len()
        {
            refusal.shrink_to_fit();
        }
        if self.files.capacity() > self.files.len() {
            self.files.shrink_to_fit();
        }
        if self.file_roots.capacity() > self.file_roots.len() {
            self.file_roots.shrink_to_fit();
        }
    }
}

/// A tab's downloads at most (the engine's `downloads::MAX_TAB_FILES`).
pub const MAX_TAB_FILES: usize = 64;

/// One DevTools Protocol event forwarded from the browser engine (`EngineMsg::CdpEvent`).
#[derive(Clone, Debug)]
pub struct CdpEvent {
    pub tab_id: u64,
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

/// Bounded queue capacity for unconsumed CDP events so diagnostics never grow unboundedly.
const MAX_QUEUED_CDP_EVENTS: usize = 2_048;

#[cfg(feature = "engine")]
pub(crate) use ids::bump_global_tab_id;
pub(crate) use ids::{claim_preferred_tab_id, note_claimed_tab_id, release_claimed_tab_id};
pub use residency::RestoredTab;

pub struct BrowserHost {
    pub(crate) tabs: Vec<BrowserTab>,
    pub(crate) tabs_seq: u64,
    pub(crate) focused_tab: Option<u64>,
    pub(crate) visible_tabs: Vec<u64>,
    pub(crate) unthrottled_tabs: HashSet<u64>,
    pub(crate) retained_hidden: VecDeque<u64>,
    pub(crate) surfaces: Arc<Mutex<HashMap<u64, TabSurface>>>,
    #[cfg(all(feature = "engine", target_os = "linux"))]
    pub(crate) dmabuf_pools: Arc<Mutex<Option<Arc<crate::dmabuf::SharedPools>>>>,
    #[cfg(feature = "engine")]
    pub(crate) cpu_slots: Arc<Mutex<Option<Arc<crate::transport::SharedCpuSlots>>>>,
    /// Shared sidecar connection state (`generation`, `status`, `outbox`, child PID, and early opens).
    pub(crate) shared: Arc<Mutex<SharedEngine>>,
    /// Lock-free atomic mirror of `SharedEngine`'s hot poll flags and `status_seq`.
    pub(crate) shared_probe: EngineProbe,
    /// Status last observed by `poll()`, for change detection in `quiet()` and `poll()`.
    pub(crate) last_polled_status: EngineStatus,
    /// `SharedEngine::status_seq` at which `last_polled_status` was verified equal and not `RetryFresh`.
    pub(crate) last_polled_seq: std::cell::Cell<u64>,
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) inbox_tx: Sender<(u64, EngineMsg)>,
    inbox_rx: Receiver<(u64, EngineMsg)>,
    /// Messages quiet read off the inbox, which poll handles first.
    held: std::cell::RefCell<VecDeque<(u64, EngineMsg)>>,
    pub(crate) waker: Option<Waker>,
    /// What the engine's messages wake, when the app gave one (set_message_waker).
    pub(crate) message_waker: Option<Waker>,
    shell_shortcut: Option<fn(&KeyEvent, &Tx) -> bool>,
    pub(crate) sequence_pending: std::sync::atomic::AtomicBool,
    pub(crate) socket_override: Option<PathBuf>,
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    pub(crate) profile_dir: Option<PathBuf>,
    /// Capabilities advertised by the running (or last run) engine's `Ready`.
    pub(crate) caps: EngineCaps,
    next_tab_id: u64,
    pub(crate) pending_opens: Vec<(u64, String)>,
    pub(crate) preview_fetches: Vec<crate::preview::PreviewFetchRequest>,
    /// Shared outbox back-pressure budget for streaming `HostMsg::PreviewResponseChunk` frames.
    pub(crate) preview_chunk_budget: Arc<crate::preview::PreviewChunkBudget>,
    /// Local preview tabs that waited for `Ready` on an older engine (`!Ready.preview`): the host
    /// closes the pending browser tab and opens the file in the Files source viewer ("show source").
    pub(crate) unsupported_local_previews: Vec<(u64, String)>,
    /// Expected `TabClosed` acks from `reopen_tab_as_{web,preview}` so reopening a tab in a
    /// different isolation context does not delete its `BrowserTab` entry or `TabSurface`.
    pub(crate) reopening_tabs: HashMap<u64, u32>,
    pub(crate) cdp_responses: HashMap<u64, (u64, Result<Value, Value>)>,
    pub(crate) cdp_response_order: VecDeque<u64>,
    pub(crate) cancelled_cdp: VecDeque<u64>,
    pub(crate) cdp_events: VecDeque<CdpEvent>,
    pub(crate) cdp_barrier: poll::CdpEventBarrier,
    picked: VecDeque<PickedElement>,
    pub(crate) popup_opens: VecDeque<crate::prompts::PopupRequest>,
    /// The person's Copy image results (`Ok(png_b64)` or `Err(reason)`), drained by the app.
    pub(crate) copied_images: VecDeque<Result<String, String>>,
    /// Host-bridged text copy/cut results, drained by the app for its clipboard (#1308).
    pub(crate) copied_texts: VecDeque<crate::prompts::CopiedText>,
    /// Tabs whose first navigation became the person's download, now placed: drained by the app.
    pub(crate) download_only_tabs: VecDeque<u64>,
    pub(crate) app_links: VecDeque<(u64, String)>,
    pub(crate) context_menus: VecDeque<(u64, PageContextMenu)>,
    pub(crate) download_save_requests: VecDeque<DownloadSaveRequest>,
    pub(crate) diagnostics: VecDeque<crate::find::PageDiagnostic>,
    pub(crate) profile_events: VecDeque<crate::cookies::ProfileEvent>,
    pub(crate) share_sign_ins: bool,
    /// Tab IDs closed by the engine (`EngineMsg::TabClosed`) paired with `fatal_close` (`true` only
    /// on unrecoverable proxy/context failure, never explicit `DropContext` of a suspended tab).
    pub(crate) closed_tabs: VecDeque<(u64, bool)>,
    /// Live loopback tunnel proxy configs registered per remote server identity (`ServerKey::as_str()`).
    pub(crate) remote_proxies: HashMap<String, RemoteProxyConfig>,
    pub(crate) site_permissions: crate::prompts::SitePermissions,
    pub(crate) site_zoom: SiteZoom,
    pub(crate) audio_prefs: crate::audio::AudioPrefs,
    pub(crate) keep_engine: bool,
    /// The scheme pages draw in: 0 not given yet, 1 light, 2 dark.
    color_scheme: std::sync::atomic::AtomicU8,
    /// Settled Rune render tier encoded via `RenderTier::encode_opt` (0 = unknown/pending,
    /// 1 = HardwareGpu, 2 = SoftwareCpu, 3 = SoftwareGpu).
    pub(crate) render_tier: std::sync::atomic::AtomicU8,
    /// Shared mode mirrored into every tab/popup `TabSurface` (`frame::MODE_*`): draws `Pixels`
    /// on `SoftwareCpu` or unsettled CPU frames, rejecting GPU frames only when settled on CPU.
    pub(crate) cpu_pixels_mode: Arc<std::sync::atomic::AtomicU8>,
    /// Set when `set_render_tier` settles on a software tier while an engine is already running or
    /// connecting so the next `poll_slice()` upgrades it to `--cpu-frames` cleanly.
    pub(crate) software_downgrade_pending: std::sync::atomic::AtomicBool,
    /// One-shot guard ensuring an accelerated sidecar is restarted to `--cpu-frames` at most once.
    #[cfg(feature = "engine")]
    pub(crate) software_restart_done: bool,
    /// Target OSR frame rate matching the window's display refresh rate in Hz (0 = not given yet).
    pub(crate) display_fps: std::sync::atomic::AtomicU32,
    /// The last laid-out page size, so a new tab opens at it instead of 800 × 600 and a resize.
    pub(crate) last_viewport: ((f32, f32), f32),
    #[cfg(feature = "engine")]
    pub(crate) mux_binding: Arc<Mutex<crate::transport::MuxBindingSlot>>,
    /// The engine download job, background or asked for: the process's one, which every
    /// window's host shares.
    #[cfg(feature = "engine")]
    pub(crate) prefetch: Arc<crate::prefetch::Prefetch>,
    /// Whether this run looked for a newer engine yet (`check_for_update_once`).
    #[cfg(feature = "engine")]
    pub(crate) update_check: UpdateCheck,
    /// One automatic respawn from a transient engine fault per generation (`recover_transient_fault`).
    #[cfg(feature = "engine")]
    pub(crate) fault_recovery: crate::sidecar::FaultRecovery,
    /// Tabs opened so far, and `prepare` calls: an engine started for a page that didn't come
    /// stops once its hold ends with neither changed.
    pub(crate) opened: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(feature = "engine")]
    pub(crate) prepared: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) extensions: crate::extensions::BrowserExtensionsState,
    /// Per-tab `(last_engine_favicon, url -> favicon)` cache (bounded to 32 URLs/tab) so same-origin
    /// bfcache Back/Forward restores each page's icon when CEF omits `on_favicon_urlchange`.
    pub(crate) tab_favicons: HashMap<u64, (Option<String>, HashMap<String, String>)>,
    /// Extension wake requests (`EngineMsg::ExtensionWakeTab`) drained by desktop's `poll_browser`.
    pub(crate) pending_ext_wakes: VecDeque<crate::residency::ExtensionWakeRequest>,
    pub(crate) suppressed_keys: HashSet<input::SuppressedKey>,
}

impl Default for BrowserHost {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserHost {
    pub fn new() -> Self {
        let (inbox_tx, inbox_rx) = mpsc::channel();
        let initial_status = Self::initial_status();
        let shared_engine = SharedEngine::new(initial_status.clone());
        let shared_probe = shared_engine.probe();
        Self {
            tabs: Vec::new(),
            tabs_seq: 0,
            focused_tab: None,
            visible_tabs: Vec::new(),
            unthrottled_tabs: HashSet::new(),
            retained_hidden: VecDeque::new(),
            surfaces: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(all(feature = "engine", target_os = "linux"))]
            dmabuf_pools: Arc::new(Mutex::new(None)),
            #[cfg(feature = "engine")]
            cpu_slots: Arc::new(Mutex::new(None)),
            last_polled_status: initial_status,
            last_polled_seq: std::cell::Cell::new(0),
            shared: Arc::new(Mutex::new(shared_engine)),
            shared_probe,
            inbox_tx,
            inbox_rx,
            held: Default::default(),
            waker: None,
            message_waker: None,
            shell_shortcut: None,
            sequence_pending: std::sync::atomic::AtomicBool::new(false),
            socket_override: None,
            profile_dir: None,
            caps: EngineCaps::Unknown,
            next_tab_id: 1,
            pending_opens: Vec::new(),
            preview_fetches: Vec::new(),
            preview_chunk_budget: Arc::default(),
            unsupported_local_previews: Vec::new(),
            reopening_tabs: HashMap::new(),
            cdp_responses: HashMap::new(),
            cdp_response_order: VecDeque::new(),
            cancelled_cdp: VecDeque::new(),
            cdp_events: VecDeque::new(),
            cdp_barrier: Default::default(),
            picked: VecDeque::new(),
            popup_opens: VecDeque::new(),
            copied_images: VecDeque::new(),
            copied_texts: VecDeque::new(),
            download_only_tabs: VecDeque::new(),
            app_links: VecDeque::new(),
            context_menus: VecDeque::new(),
            download_save_requests: VecDeque::new(),
            diagnostics: VecDeque::new(),
            profile_events: VecDeque::new(),
            share_sign_ins: false,
            closed_tabs: VecDeque::new(),
            remote_proxies: HashMap::new(),
            site_permissions: crate::prompts::SitePermissions::default(),
            site_zoom: SiteZoom::default(),
            audio_prefs: Default::default(),
            keep_engine: false,
            color_scheme: std::sync::atomic::AtomicU8::new(0),
            render_tier: std::sync::atomic::AtomicU8::new(0),
            cpu_pixels_mode: Arc::new(std::sync::atomic::AtomicU8::new(crate::frame::MODE_NATIVE)),
            software_downgrade_pending: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "engine")]
            software_restart_done: false,
            display_fps: std::sync::atomic::AtomicU32::new(0),
            last_viewport: ((800.0, 600.0), 2.0),
            #[cfg(feature = "engine")]
            mux_binding: Arc::new(Mutex::new(crate::transport::MuxBindingSlot::Empty)),
            #[cfg(feature = "engine")]
            prefetch: crate::prefetch::Prefetch::global(),
            #[cfg(feature = "engine")]
            update_check: UpdateCheck::Pending,
            #[cfg(feature = "engine")]
            fault_recovery: crate::sidecar::FaultRecovery::default(),
            opened: Arc::default(),
            #[cfg(feature = "engine")]
            prepared: Arc::default(),
            extensions: Default::default(),
            tab_favicons: HashMap::new(),
            pending_ext_wakes: VecDeque::new(),
            suppressed_keys: HashSet::new(),
        }
    }

    /// Remembers each site's page zoom in `store` (the app's, as JSON text) and opens its pages at it again.
    pub fn remember_site_zoom(&mut self, store: crate::ZoomStore) {
        self.site_zoom = SiteZoom::remember(store);
    }

    /// Pages draw in the app's scheme (light or dark); the engine hears of it once it's up and at
    /// each change. Cheap to call every frame.
    pub fn set_color_scheme(&self, dark: bool) {
        let want = if dark { 2 } else { 1 };
        if self.color_scheme.swap(want, std::sync::atomic::Ordering::Relaxed) != want {
            self.send(HostMsg::SetColorScheme { dark });
        }
    }

    /// The scheme last given to [`Self::set_color_scheme`], if the app has drawn yet.
    pub fn is_dark(&self) -> Option<bool> {
        match self.color_scheme.load(std::sync::atomic::Ordering::Relaxed) {
            0 => None,
            scheme => Some(scheme == 2),
        }
    }

    /// Records the window's settled Rune render tier for `--cpu-frames` negotiation, and selects
    /// retained `Pixels` (over `El::native_surface`) on `SoftwareCpu` or unsettled CPU frames.
    /// Cheap to call every frame (relaxed atomic loads when unchanged).
    pub fn set_render_tier(&self, tier: Option<rune::RenderTier>, cpu_frame: bool) {
        use std::sync::atomic::Ordering;
        #[cfg(all(feature = "engine", windows))]
        win_startup_luid::note_render_tier(tier);
        let want_mode = crate::frame::surface_mode(tier, cpu_frame);
        if self.cpu_pixels_mode.load(Ordering::Relaxed) != want_mode
            && self.cpu_pixels_mode.swap(want_mode, Ordering::AcqRel) != want_mode
            && want_mode != crate::frame::MODE_UNSETTLED_CPU
        {
            let surfaces = self.surfaces.lock().unwrap_or_else(PoisonError::into_inner);
            for surface in surfaces.values() {
                surface.clear_inactive_backing(want_mode == crate::frame::MODE_SETTLED_CPU);
            }
        }
        let encoded = rune::RenderTier::encode_opt(tier);
        if self.render_tier.load(Ordering::Relaxed) == encoded {
            return;
        }
        self.render_tier.store(encoded, Ordering::Release);
        if tier.is_some_and(rune::RenderTier::is_software)
            && (self.is_connected() || matches!(self.status(), EngineStatus::Connecting))
        {
            self.software_downgrade_pending.store(true, Ordering::Release);
            self.rearm_message_waker();
        }
    }

    /// Last settled Rune render tier reported for this host's window (`None` while pending).
    pub fn render_tier(&self) -> Option<rune::RenderTier> {
        match self.render_tier.load(std::sync::atomic::Ordering::Acquire) {
            1 => Some(rune::RenderTier::HardwareGpu),
            2 => Some(rune::RenderTier::SoftwareCpu),
            3 => Some(rune::RenderTier::SoftwareGpu),
            _ => None,
        }
    }

    /// Whether this host should negotiate software OSR (`--cpu-frames`) when spawning the engine.
    pub fn prefers_software_frames(&self) -> bool {
        self.render_tier().is_some_and(rune::RenderTier::is_software)
    }

    /// Matches off-screen browser rendering to the window's display refresh rate (60..=240 Hz).
    pub fn set_display_hz(&self, hz: f64) {
        if !hz.is_finite() || hz < 30.0 {
            return;
        }
        let fps = (hz.round() as u32).clamp(60, 240);
        if self.display_fps.swap(fps, std::sync::atomic::Ordering::Relaxed) != fps {
            self.send_display_fps(fps);
        }
    }

    pub(crate) fn send_display_fps(&self, fps: u32) {
        for tab in &self.tabs {
            if tab.has_engine_tab {
                self.send(HostMsg::SetFrameRate { tab_id: Some(tab.id), fps });
            }
        }
        if let crate::extensions::PopupState::Open { tab_id, .. } = &self.extensions.popup {
            self.send(HostMsg::SetFrameRate { tab_id: Some(*tab_id), fps });
        }
    }

    /// Notes active wheel scrolling on `tab_id` so cursor-only `TabUpdate`s defer until settle.
    pub(crate) fn note_wheel_scroll(&mut self, tab_id: u64) {
        let now = rune::time::Instant::now();
        if let Some(t) = self.tab_mut(tab_id) {
            t.scroll_cursor.step(crate::scroll_cursor::ScrollCursorEvent::Wheel { now });
        }
    }

    /// Earliest deadline at which a deferred scroll-time cursor must settle (used by `browser_waker`
    /// to arm `tx.wake_after` when `poll()` returns `false`).
    pub fn scroll_cursor_wake_at(&self) -> Option<rune::time::Instant> {
        self.tabs.iter().filter_map(|t| t.scroll_cursor.wake_at()).min()
    }

    /// Leaves the engine running when the last tab closes, so the next page skips its start and
    /// reuses its warm connections; the engine still quits on its own after a minute with no tabs.
    pub fn set_keep_engine(&mut self, keep: bool) {
        self.keep_engine = keep;
    }

    /// The engine that runs (or last ran) keeps a page's downloads, for the agent's tools.
    pub fn engine_downloads(&self) -> bool {
        self.caps.downloads()
    }

    pub fn engine_policy(&self) -> bool {
        self.caps.policy()
    }

    /// Whether the connected engine has completed `EngineMsg::Ready` capability handshake.
    /// Returns `false` while disconnected OR still in `Connecting` before `Ready` arrives.
    pub fn engine_caps_known(&self) -> bool {
        !matches!(self.caps, EngineCaps::Unknown)
    }

    /// Whether the connected engine serves isolated `oc-preview://` tabs.
    pub fn engine_preview(&self) -> bool {
        self.caps.preview()
    }

    /// Whether this build has any way to run an engine: a download source, a trust rule for an
    /// installed version, or an explicit engine/socket override in the environment.
    pub fn engine_configured() -> bool {
        #[cfg(feature = "engine")]
        {
            let set = |k| crate::installer::dev_override(k).is_some();
            crate::source::configured()
                || crate::source::has_trust()
                || set("OPENCODE_BROWSER_ENGINE_BIN")
                || set("OPENCODE_BROWSER_ENGINE_APP")
                || set("OPENCODE_BROWSER_SOCKET")
        }
        #[cfg(not(feature = "engine"))]
        {
            false
        }
    }

    /// Without the engine there is nothing to fetch (`EngineStatus::Unsupported` already).
    #[cfg(not(feature = "engine"))]
    pub fn fetch_in_background(&self) {}

    #[cfg(not(feature = "engine"))]
    pub fn network_changed(&self) {}

    pub fn has_socket_override(&self) -> bool {
        self.socket_override.is_some()
    }

    pub fn has_live_sidecar(&self) -> bool {
        self.is_connected()
    }

    pub fn set_waker(&mut self, waker: Waker) {
        for tab in &self.tabs {
            frame::wake_window(&tab.surface, &waker);
        }
        if let crate::extensions::PopupState::Open { surface, .. } = &self.extensions.popup {
            frame::wake_window(surface, &waker);
        }
        self.waker = Some(waker);
    }

    /// What an engine started from now on wakes when a message arrives, instead of the window's
    /// waker: the app reads it and steps what waits on it at once, with no frame unless the pane
    /// changed. Pages' frames still wake the window (set_waker).
    pub fn set_message_waker(&mut self, waker: Waker) {
        self.message_waker = Some(waker);
    }

    /// The engine messages' waker (set_message_waker), else the window's.
    pub fn message_waker(&self) -> Option<Waker> {
        self.message_waker.clone().or_else(|| self.waker.clone())
    }

    pub fn status(&self) -> EngineStatus {
        self.lock_shared().status()
    }

    pub fn tabs(&self) -> &[BrowserTab] {
        &self.tabs
    }

    pub fn focused_tab(&self) -> Option<&BrowserTab> {
        self.tab(self.focused_tab?)
    }

    pub fn focused_tab_id(&self) -> Option<u64> {
        self.focused_tab
    }

    pub fn tab(&self, id: u64) -> Option<&BrowserTab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub(crate) fn tab_mut(&mut self, id: u64) -> Option<&mut BrowserTab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub(crate) fn has_tab(&self, id: u64) -> bool {
        self.tabs.iter().any(|t| t.id == id)
    }

    pub fn shutdown_sidecar(&mut self) {
        self.close_extension_popup_inner(false, false);
        let effect = self.lock_shared().step(EngineEvent::Shutdown);
        notify_win_startup_tier_gate();
        self.preview_chunk_budget.reset_all();
        #[cfg(feature = "engine")]
        {
            let binding = self.mux_binding.lock().unwrap_or_else(PoisonError::into_inner).take_bound();
            let fallback_sock = self.engine_socket().ok();
            let profile = crate::profile::for_spawn(self.profile_dir.as_deref());
            crate::transport::shutdown_host(binding, effect, fallback_sock, profile.as_deref());
        }
        #[cfg(not(feature = "engine"))]
        if let EngineEffect::Shutdown { outbox: Some(tx), .. } = effect {
            tx.send(HostMsg::Shutdown).ok();
        }
    }

    /// Closes this host's tabs and detaches from the running sidecar without shutting it down,
    /// unlinking its socket, or signaling its process so an update relaunch can reuse the warm
    /// engine during `RECONNECT_GRACE`.
    pub fn preserve_sidecar_for_relaunch(&mut self) {
        #[cfg(feature = "engine")]
        let binding = {
            let binding = self.mux_binding.lock().unwrap_or_else(PoisonError::into_inner).preserve_and_take();
            if let Some(binding) = &binding {
                binding.mark_preserved();
            } else if let Ok(sock) = self.engine_socket() {
                let profile = crate::profile::for_spawn(self.profile_dir.as_deref());
                crate::transport::mark_sock_preserved(&sock, profile.as_deref());
            }
            binding
        };
        let effect = self.lock_shared().step(EngineEvent::PreserveForRelaunch);
        notify_win_startup_tier_gate();
        self.close_extension_popup_inner(false, false);
        self.preview_chunk_budget.reset_all();
        #[cfg(feature = "engine")]
        crate::transport::preserve_host_for_relaunch(binding, effect);
        #[cfg(not(feature = "engine"))]
        if let EngineEffect::PreserveForRelaunch { outbox } = effect {
            drop(outbox);
        }
    }

    pub(crate) fn alloc_tab_id(&mut self) -> u64 {
        ids::alloc_next_tab_id(&mut self.next_tab_id)
    }

    pub(crate) fn alloc_tab_surface_with_id(&mut self, id: u64, mut surface: TabSurface) -> TabSurface {
        surface.bind_cpu_pixels_mode(self.cpu_pixels_mode.clone());
        if let Some(w) = &self.waker {
            frame::wake_window(&surface, w);
        }
        self.surfaces.lock().unwrap_or_else(PoisonError::into_inner).insert(id, surface.clone());
        surface
    }

    pub(crate) fn alloc_tab_surface(&mut self, surface: TabSurface) -> (u64, TabSurface) {
        let id = self.alloc_tab_id();
        let surface = self.alloc_tab_surface_with_id(id, surface);
        (id, surface)
    }

    pub(crate) fn alloc_request_id(&mut self) -> u64 {
        ids::alloc_next_request_id()
    }

    #[inline]
    pub(crate) fn lock_shared(&self) -> MutexGuard<'_, SharedEngine> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[inline]
    pub(crate) fn is_connected(&self) -> bool {
        self.shared_probe.load().connected
    }

    // Sender caching is intentionally omitted: `run_client_forwarder` only exits on `Shutdown` or
    // when every `client_tx` drops, so a cached clone would pin it after background disconnects.
    pub(crate) fn send(&self, msg: HostMsg) {
        if !self.is_connected() && matches!(msg, HostMsg::MouseMove { leave: false, .. } | HostMsg::Wheel { .. }) { return; }
        if let Some(tx) = self.lock_shared().outbox() { tx.send(msg).ok(); }
    }
}

impl Drop for BrowserHost {
    fn drop(&mut self) {
        if !self.tabs.is_empty() {
            ids::release_claimed_tab_ids(self.tabs.iter().map(|t| t.id));
        }
        if let crate::extensions::PopupState::Open { tab_id, .. } = &self.extensions.popup {
            ids::release_claimed_tab_id(*tab_id);
        }
        #[cfg(feature = "engine")]
        {
            // Always advance the connection generation before closing the mux slot so any concurrent
            // connect worker either fails `EngineEvent::Attach` or rejects binding publication.
            self.lock_shared().step(EngineEvent::Shutdown);
            notify_win_startup_tier_gate();
            self.preview_chunk_budget.reset_all();
            let binding = self.mux_binding.lock().unwrap_or_else(PoisonError::into_inner).close_and_take();
            if let Some(binding) = binding {
                binding.detach_shutdown();
            }
        }
    }
}

#[cfg(not(feature = "engine"))]
impl BrowserHost {
    pub(crate) fn initial_status() -> EngineStatus { EngineStatus::Unsupported }

    /// No engine runs on this platform yet: tabs stay mock-only and the status stays as it is.
    pub fn start_install(&mut self) {}

    /// No engine to respawn without the `engine` feature.
    pub fn recover_transient_fault(&mut self) -> bool { false }
    pub(crate) fn ensure_connected(&mut self) {}
    pub fn prepare(&mut self, _hold: std::time::Duration) {}
    pub fn prepare_for_maintenance(&mut self, _hold: std::time::Duration) {}
}
