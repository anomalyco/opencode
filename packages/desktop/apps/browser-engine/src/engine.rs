//! Multi-tab CEF OSR manager inside the sidecar process.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use cef::{Browser, BrowserHost, ImplBrowserHost, Registration};
use serde_json::{Value, json};

pub use crate::cef_runtime::CefRuntime;
use crate::handlers::{CdpPending, FrameRing, PendingClear, ViewRectState};
use crate::preview::{PreviewGrant, PreviewRegistry};
use crate::wire::{EngineMsg, HostMsg, PreviewSpec, RemoteProxyConfig, TabSnapshot};

/// Opaque page canvas background (ARGB) for pages that specify no CSS background color.
/// Matches Chromium's standard opaque white canvas on all platforms so default dark page text
/// remains readable when a page does not declare `background-color` or `color-scheme: dark`
/// (before first paint, the Rune viewport paints `p.bg_base`).
const BASE_COLOR: u32 = 0xFFFF_FFFF;

pub(crate) struct ManagedTab {
    pub(crate) browser: Browser,
    pub(crate) host: BrowserHost,
    file_roots: Arc<Mutex<Vec<String>>>,
    allowed_ext_ids: Arc<Mutex<Vec<String>>>,
    allow_extension_pages: bool,
    pub(crate) isolated: bool,
    pub(crate) is_popup: bool,
    pub(crate) preview: Option<Arc<PreviewGrant>>,
    preview_spec: Option<PreviewSpec>,
    pub(super) view_state: Arc<Mutex<ViewRectState>>,
    pub(crate) snap: Arc<Mutex<TabSnapshot>>,
    pub(crate) cdp_id_map: Arc<Mutex<HashMap<i32, CdpPending>>>,
    pub(crate) cdp_ledger: Arc<Mutex<crate::cdp_ledger::EngineCdpLedger>>,
    pub(crate) passkeys: Arc<crate::passkeys::TabPasskeyGate>,
    pub(crate) media_gate: Arc<crate::media_gate::TabMediaGate>,
    pub(crate) notification_gate: Arc<crate::notification_gate::TabNotificationGate>,
    pub(crate) selection: Arc<Mutex<crate::selection::TabSelectionState>>,
    pub(crate) clipboard_gate: Arc<crate::clipboard_gate::TabClipboardGate>,
    pub(crate) host_clipboard_writes: Arc<Mutex<crate::host_clipboard::TabHostClipboardState>>,
    pub(crate) input_guard: Arc<Mutex<crate::input_guard::InputGuard>>,
    pub(crate) emulation_scale: Arc<AtomicU32>,
    internal_picked: Arc<Mutex<Vec<i64>>>,
    pending_clears: Arc<Mutex<Vec<PendingClear>>>,
    pub(crate) prompts: Arc<crate::prompts::TabPrompts>,
    menu: Arc<crate::menu::TabMenuState>,
    download_gen: u64,
    /// Download generations carried over from prior hibernation cycles so real `CloseTab` cleans them up.
    prior_download_gens: Vec<u64>,
    download_alive: Arc<AtomicBool>,
    context: crate::wire::ContextKind,
    /// Last seen `loading`, so a finished load marks its side of the cookie mirror dirty.
    last_loading: bool,
    generation: u64,
    context_ready: Arc<AtomicBool>,
    deferred_initial: Arc<AtomicBool>,
    _cdp_reg: Option<Registration>,
    cdp_armed: bool,
    held_buttons: u32,
    pub(crate) render_mode: lifecycle::TabRenderMode,
    pub(crate) awake: Arc<AtomicBool>,
    /// Whether it's currently visible in a desktop pane, to preserve visibility on transport reset.
    shown: bool,
    frames: FrameRing,
    pub(crate) cpu_shm: Arc<Mutex<crate::cpu_transport::TabCpuShm>>,
    #[cfg(target_os = "linux")]
    pub(crate) accel_watchdog: crate::dmabuf_frames::AccelWatchdog,
    #[cfg(not(target_os = "linux"))]
    pub(crate) accel_watchdog: software_mode::FirstFrameWatchdog,
    pub(crate) screen_info_sync: crate::frame_crop::ScreenInfoSync,
}

impl ManagedTab {
    pub(super) fn set_focus(&self, focused: bool) {
        self.clipboard_gate.set_focused(focused);
        #[cfg(windows)]
        if crate::modal_pump::is_active() {
            let host = self.host.clone();
            if crate::cef_runtime::post_ui_task(move || {
                host.set_focus(i32::from(focused));
            }) {
                return;
            }
        }
        self.host.set_focus(i32::from(focused));
    }

    /// Detaches the tab's DevTools observer registration before closing the CEF browser.
    /// On Windows outside final engine shutdown, defers observer removal and `close_browser(1)`
    /// onto `ThreadId::UI` via `cef::post_task` so nested modal loops / callbacks never re-enter
    /// Chromium's non-reentrant `base::ObserverList`.
    pub(super) fn close_cef(&mut self, defer_on_windows: bool, events: &std::sync::mpsc::Sender<crate::Event>) {
        crate::host_clipboard::fail_all_pending(&self.browser, &self.host_clipboard_writes);
        let reg = self._cdp_reg.take();
        let host = self.host.clone();
        #[cfg(windows)]
        if defer_on_windows {
            let pending = Arc::new(Mutex::new(Some((reg, host))));
            let task_pending = Arc::clone(&pending);
            if crate::cef_runtime::post_ui_task(move || {
                if let Some((reg, host)) = task_pending.lock().unwrap().take() {
                    drop(reg);
                    host.close_browser(1);
                }
            }) {
                let _ = events.send(crate::Event::Pump(0));
                return;
            }
            if let Some((reg, host)) = pending.lock().unwrap().take() {
                drop(reg);
                host.close_browser(1);
            }
            return;
        }
        #[cfg(not(windows))]
        let _ = (defer_on_windows, events);
        drop(reg);
        host.close_browser(1);
    }
}

pub struct EngineManager {
    tabs: HashMap<u64, ManagedTab>,
    /// Preserved download generations for hibernated tabs until woken or permanently closed.
    hibernated_downloads: HashMap<u64, Vec<u64>>,
    visible_tabs: HashSet<u64>,
    unthrottled_tabs: HashSet<u64>,
    focused_tab: Option<u64>,
    lifecycle_mode: lifecycle::LifecycleMode,
    mach_port: Arc<AtomicU32>,
    out_tx: crate::output::Output,
    events: std::sync::mpsc::Sender<crate::Event>,
    extensions: Option<crate::extensions::ExtensionHost>,
    rejected_exts: Vec<String>,
    app_handles_ext_tabs: bool,
    next_ext_open_req: u64,
    pending_ext_opens: HashMap<u64, (String, i64, String)>,
    unmanaged_ext_tabs: usize,
    seed_probe: Option<BrowserHost>,
    next_ext_tab_id: u64,
    pub(super) next_cdp_id: Arc<AtomicI32>,
    next_eref: u64,
    /// Agent commands waiting, in arrival order, for their tab's `WebAuthn.enable` reply.
    passkey_held: Vec<HostMsg>,
    default_locked: bool, // `context::lock_chrome_services` held on `Default`
    pub(super) ext_clipboard_write_ids: Arc<Mutex<HashSet<String>>>,
    pub(super) registered_ext_ids: Arc<Mutex<HashSet<String>>>,
    /// The app's scheme, once it said (`HostMsg::SetColorScheme`).
    dark: Option<bool>,
    /// The user's home directory, for filtering overly broad workspace `file_roots`.
    home: Option<String>,
    /// The pages' downloads, in the profile's `opencode-page-downloads` folder.
    downloads: Arc<crate::downloads::Downloads>,
    /// Engine profile directory holding `opencode-page-downloads` and `opencode-page-uploads`.
    profile_dir: std::path::PathBuf,
    /// Shared prompt-handling toggle (`Hello.prompts`) and monotonic ID counter.
    prompt_shared: crate::prompts::PromptShared,
    /// Tracks persistent `"Always"` and per-tab `"Allow this time"` site permissions.
    permissions: Arc<crate::permissions::PermissionTracker>,
    /// Isolated `oc-preview://` grant & async remote/artifact proxy registry.
    previews: Arc<PreviewRegistry>,
    /// Shared pool of isolated `CefRequestContext`s for previews and remote servers.
    contexts: crate::context::ContextPool,
    /// `CefCookieManager` list/import/delete/probe/clear and the two-way remote cookie mirror.
    cookies: crate::cookies::CookieController,
    /// The `Default` profile's cache path, where the startup probe cookie is verified on disk.
    profile_cache: String,
    /// Windows: the D3D11 device frames are copied on; None renders on the CPU instead.
    #[cfg(windows)]
    gpu: Option<Arc<crate::d3d_frames::Gpu>>,
    /// Linux: dmabufs, read-back or CPU paints once they can't work, and where tabs report a
    /// failed frame (`crate::Event::FramesFailed`).
    #[cfg(target_os = "linux")]
    transport: crate::dmabuf_frames::Transport,
    /// Cross-platform software OSR mode & bounded first-displayable-frame watchdog state.
    software_mode: software_mode::SoftwareModeState,
    /// True once the connected host negotiated `cpu_shm_version >= 1` in `Hello`.
    cpu_shm_enabled: bool,
}

impl EngineManager {
    /// Windows: `gpu` is the D3D11 device frames are copied on (None renders on the CPU).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        out_tx: crate::output::Output,
        downloads: crate::downloads::DownloadRoots,
        events: std::sync::mpsc::Sender<crate::Event>,
        previews: Arc<PreviewRegistry>,
        launch_mode: crate::startup::LaunchMode,
        #[cfg(windows)] gpu: Option<Arc<crate::d3d_frames::Gpu>>,
        #[cfg(target_os = "linux")] transport: crate::dmabuf_frames::Transport,
        extensions: Option<crate::extensions::ExtensionHost>,
        rejected_exts: Vec<String>,
    ) -> Self {
        if let Some(global) = cef::request_context_get_global_context() {
            crate::permissions::block_device_permission_guards(&global);
            crate::permissions::scrub_legacy_content_settings(&global);
            crate::context::disable_non_proxied_udp(&global);
        }
        // Chrome services official lacks, off on `Default` too; else `Default` tabs are refused (N9).
        let default_locked = cef::request_context_get_global_context().is_some_and(|g| crate::context::lock_chrome_services(&g));
        let ext_clipboard_write_ids = Arc::new(Mutex::new(extensions.as_ref().map(|e| e.clipboard_write_ext_ids()).unwrap_or_default()));
        let registered_ext_ids = Arc::new(Mutex::new(extensions.as_ref().map(|e| e.registered_ext_ids()).unwrap_or_default()));
        Self {
            tabs: HashMap::new(),
            hibernated_downloads: HashMap::new(),
            visible_tabs: HashSet::new(),
            unthrottled_tabs: HashSet::new(),
            focused_tab: None,
            lifecycle_mode: lifecycle::LifecycleMode::Legacy,
            mach_port: Arc::new(AtomicU32::new(0)),
            out_tx,
            events: events.clone(),
            extensions,
            rejected_exts,
            app_handles_ext_tabs: false,
            next_ext_open_req: 1,
            pending_ext_opens: HashMap::new(),
            unmanaged_ext_tabs: 0,
            seed_probe: None,
            next_ext_tab_id: 1_000_000,
            next_cdp_id: Arc::new(AtomicI32::new(100)),
            next_eref: 1,
            passkey_held: Vec::new(),
            default_locked,
            ext_clipboard_write_ids,
            registered_ext_ids,
            dark: None,
            home: crate::profile::home_dir(),
            downloads: crate::downloads::Downloads::open(&downloads),
            profile_dir: downloads.profile.clone(),
            prompt_shared: crate::prompts::PromptShared::default(),
            permissions: Arc::new(crate::permissions::PermissionTracker::default()),
            previews,
            contexts: crate::context::ContextPool::new(events.clone()),
            cookies: crate::cookies::CookieController::new(events),
            profile_cache: downloads.profile.join("Default").to_string_lossy().into_owned(),
            software_mode: software_mode::SoftwareModeState::new({
                #[cfg(windows)]
                { launch_mode.is_software() || gpu.is_none() }
                #[cfg(target_os = "linux")]
                { launch_mode.is_software() || matches!(transport, crate::dmabuf_frames::Transport::Bgra) }
                #[cfg(target_os = "macos")]
                { launch_mode.is_software() }
            }),
            cpu_shm_enabled: false,
            #[cfg(windows)]
            gpu,
            #[cfg(target_os = "linux")]
            transport,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty() && self.hibernated_downloads.is_empty()
    }

    pub fn on_host_disconnected(&mut self) {
        self.cpu_shm_enabled = false;
        for t in self.tabs.values() {
            t.cpu_shm.lock().unwrap().reset_for_disconnect();
            crate::host_clipboard::fail_all_pending(&t.browser, &t.host_clipboard_writes);
        }
        self.previews.cancel_all_proxies();
        self.downloads.cancel_all_pending_saves();
        self.on_disconnect_lifecycle();
    }

    pub fn handle(&mut self, msg: HostMsg) -> bool {
        if self.refuse_if_controlled_tab_blocked(&msg) {
            return true;
        }
        self.prepare_cdp_for_msg(&msg);
        let Some(msg) = self.wait_for_passkey_refusal(msg) else {
            return true;
        };
        self.handle_msg(msg)
    }

    fn release_preview(&self, tab_id: u64, grant: Option<&Arc<PreviewGrant>>) {
        if let Some(g) = grant {
            g.revoke();
        }
        self.previews.cancel_tab_proxies(tab_id);
    }

    fn teardown_tab_handles(&self, tab_id: u64, t: &mut ManagedTab, defer_on_windows: bool) {
        t.cpu_shm.lock().unwrap().release(&self.out_tx);
        self.release_preview(tab_id, t.preview.as_ref());
        t.menu.cancel_all();
        t.prompts.dismiss_all();
        t.download_alive.store(false, Ordering::Release);
        t.close_cef(defer_on_windows, &self.events);
    }

    fn send_refused(&self, tab_id: u64, reason: impl Into<String>) {
        let _ = self.out_tx.send(EngineMsg::Refused { tab_id, reason: reason.into() });
    }

    fn close_and_refuse_tab(&mut self, tab_id: u64, reason: &str) {
        self.send_refused(tab_id, reason);
        self.close_managed_tab(tab_id);
    }

    fn tab_not_ready(&self, tab_id: u64) -> Option<&'static str> {
        (!self.contexts.is_tab_ready(tab_id)).then(|| self.contexts.not_ready_reason(tab_id))
    }

    fn apply_partition_proxy(
        &mut self,
        server_id: &str,
        config: &RemoteProxyConfig,
        activate_ready: Option<Arc<AtomicBool>>,
    ) {
        for t in self.tabs.values_mut() {
            if let crate::wire::ContextKind::RemoteServer { server_id: id, proxy: cur } = &mut t.context
                && id.trim() == server_id
            {
                *cur = Some(config.clone());
                *t.prompts.proxy.lock().unwrap() = Some(config.clone());
            }
        }
        if let Some(ready) = activate_ready {
            ready.store(true, Ordering::Release);
        }
    }

    fn send_color_scheme(&self, host: &BrowserHost, dark: bool) {
        let value = if dark { "dark" } else { "light" };
        self.send_internal_cdp(host, "Emulation.setEmulatedMedia", json!({ "features": [{ "name": "prefers-color-scheme", "value": value }] }));
    }

    pub(super) fn send_internal_cdp_with(next_cdp_id: &AtomicI32, host: &BrowserHost, method: &str, params: Value) {
        let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
        let raw = json!({ "id": id, "method": method, "params": params }).to_string();
        let _ = host.send_dev_tools_message(Some(raw.as_bytes()));
    }

    pub(super) fn send_internal_cdp(&self, host: &BrowserHost, method: &str, params: Value) {
        Self::send_internal_cdp_with(&self.next_cdp_id, host, method, params);
    }
}

impl Drop for EngineManager {
    fn drop(&mut self) {
        self.permissions.shutdown();
        self.downloads.close_all();
    }
}

pub(crate) use extensions::{Surface, classify_surface};
mod dispatch;
mod emulation;
mod extensions;
mod frames;
mod guards;
mod lifecycle;
mod nav;
mod open_tab;
mod picks;
mod profile_cookies;
pub(crate) mod sign_in_gate;
mod software_mode;
