//! Extension host effect runner and hidden seed-probe browser for `EngineManager`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cef::{BrowserSettings, CefString, ImplBrowser, ImplBrowserHost, ImplFrame, WindowInfo};
use serde_json::json;

use super::{BASE_COLOR, EngineManager, ManagedTab};
use crate::handlers::{
    TabDisplayHandler, TabExtPolicy, TabLoadHandler, TabRenderHandler,
    TabRequestHandler, ViewRectState,
};
use crate::output::Output;
use crate::prompts::{
    PromptShared, TabDialogHandler, TabFileDialogHandler, TabLifeSpanHandler,
    TabPermissionHandler, TabPrompts,
};
use crate::tab_client::SidecarTabClient;
use crate::wire::{ContextKind, CursorKind, EngineMsg, HostMsg, TabSnapshot};

const MAX_PENDING_EXT_OPENS: usize = 16;
const MAX_UNMANAGED_EXT_TABS: usize = 16;

impl EngineManager {
    /// A toast's click or close: a page's own (`page:<tab>`, `notification_gate.rs`) goes back to
    /// its page, and a click brings its tab forward; an extension's goes to the extension host.
    pub(super) fn notification_event(&mut self, ext_id: &str, notif_id: &str, clicked: bool, by_user: bool) {
        let Some(tab_id) = ext_id.strip_prefix("page:").and_then(|id| id.parse::<u64>().ok()) else {
            if let Some(ext) = &mut self.extensions {
                let effects = ext.on_notification_event(ext_id, notif_id, clicked, by_user);
                self.run_ext_effects(effects);
            }
            return;
        };
        let Some(t) = self.tabs.get(&tab_id) else { return };
        if !t.notification_gate.send_event(&t.browser, notif_id, clicked) { return; }
        if clicked {
            let _ = self.out_tx.send(EngineMsg::ExtensionFocusTab { tab_id });
        }
    }

    pub fn shutdown_extensions(&mut self) {
        if let Some(probe) = self.seed_probe.take() {
            probe.close_browser(1);
        }
        if let Some(ext) = &self.extensions {
            ext.close_pipe();
        }
    }

    pub fn on_extensions_verified(&mut self, startup: crate::extensions::integrity::StartupExtensions) {
        let effects = match &mut self.extensions {
            Some(ext) => ext.on_startup_verified(startup),
            None => return,
        };
        self.refresh_ext_mirrors();
        self.run_ext_effects(effects);
    }

    fn refresh_ext_mirrors(&self) {
        let next = self.extensions.as_ref().map(|e| e.clipboard_write_ext_ids()).unwrap_or_default();
        *self.ext_clipboard_write_ids.lock().unwrap() = next;
        let reg = self.extensions.as_ref().map(|e| e.registered_ext_ids()).unwrap_or_default();
        *self.registered_ext_ids.lock().unwrap() = reg;
    }

    fn push_ext_clipboard_write_for_tabs(&self, ext_id: &str, allowed: bool) {
        for t in self.tabs.values() {
            let cur_url = t.snap.lock().unwrap().url.clone();
            if crate::extensions::manifest::extension_id_from_url(&cur_url) == Some(ext_id) {
                for raw in t.clipboard_gate.sync_ext_contexts_for(ext_id, allowed) {
                    t.host.send_dev_tools_message(Some(raw.as_bytes()));
                }
            }
        }
    }

    pub fn poll_extensions(&mut self) -> bool {
        let (effects, hit_cap) = match &mut self.extensions {
            Some(ext) => ext.drain_inbound(),
            None => return false,
        };
        let had = !effects.is_empty() || hit_cap;
        self.run_ext_effects(effects);
        had
    }

    pub fn on_tab_meta(
        &mut self,
        tab_id: u64,
        url: Option<String>,
        title: Option<String>,
        loading: Option<bool>,
        audible: Option<bool>,
    ) {
        let is_eligible = self.tabs.get(&tab_id).is_some_and(|t| !t.isolated && !t.is_popup);
        if !is_eligible {
            return;
        }
        let Some(ext) = &mut self.extensions else { return };
        if let Some(u) = url {
            ext.on_tab_url_changed(tab_id, &u);
        }
        if let Some(t) = title {
            ext.on_tab_title_changed(tab_id, &t);
        }
        if let Some(l) = loading {
            ext.on_tab_loading_changed(tab_id, l);
        }
        if let Some(a) = audible {
            ext.on_tab_audible_changed(tab_id, a);
        }
    }

    pub fn on_web_navigation(&mut self, sig: crate::extensions::web_nav::WebNavSignal) {
        use crate::extensions::web_nav::WebNavKind;
        if !sig.is_main && matches!(sig.kind, WebNavKind::FrameDestroyed | WebNavKind::Committed)
            && let Some(tab) = self.tabs.get(&sig.tab_id)
        {
            let outcome = tab.media_gate.frame_playback(sig.cef_frame_id.clone(), false);
            outcome.publish(sig.tab_id, &tab.snap, &self.out_tx, &self.events);
        }
        let is_eligible = self.tabs.get(&sig.tab_id).is_some_and(|t| !t.isolated && !t.is_popup);
        if !is_eligible {
            return;
        }
        if let Some(ext) = &mut self.extensions {
            ext.on_web_navigation(sig);
        }
    }

    pub(super) fn on_tab_focus_extensions(&mut self, tab_id: u64) {
        let (is_normal, is_popup) = self
            .tabs
            .get(&tab_id)
            .map(|t| (!t.isolated && !t.is_popup, t.is_popup))
            .unwrap_or((false, false));
        if let Some(ext) = &mut self.extensions {
            if is_normal {
                ext.on_tab_focused(tab_id);
            } else if !is_popup {
                ext.on_window_blurred();
            }
        }
    }

    pub(super) fn on_tab_resize_extensions(&mut self, tab_id: u64, width_pt: f32, height_pt: f32) {
        let is_normal = self.tabs.get(&tab_id).is_some_and(|t| !t.isolated && !t.is_popup);
        if is_normal && let Some(ext) = &mut self.extensions {
            ext.on_tab_resized(tab_id, width_pt.round() as i32, height_pt.round() as i32);
        }
    }

    pub(super) fn cmd_click_extension(&mut self, ext_id: &str) {
        let effects = self.extensions.as_mut().map(|e| e.click_extension(ext_id)).unwrap_or_default();
        self.run_ext_effects(effects);
    }

    pub(super) fn cmd_list_extensions(&self, request_id: u64) {
        let extensions = self.extensions.as_ref().map(|e| e.list_actions()).unwrap_or_default();
        let _ = self.out_tx.send(EngineMsg::ExtensionsState { request_id: Some(request_id), extensions });
    }

    pub(super) fn cmd_uninstall_extension(&mut self, ext_id: &str) {
        let effects = self.extensions.as_mut().map(|e| e.uninstall_extension(ext_id)).unwrap_or_default();
        self.run_ext_effects(effects);
    }

    pub(super) fn cmd_reload_extension(&mut self, ext_id: &str) {
        let effects = self.extensions.as_mut().map(|e| e.reload_extension(ext_id)).unwrap_or_default();
        self.refresh_ext_mirrors();
        self.run_ext_effects(effects);
    }

    pub(super) fn cmd_cancel_extension_open_tab(&mut self, request_id: u64) {
        if let Some((sid, rpc_id, _)) = self.pending_ext_opens.remove(&request_id)
            && let Some(ext) = &mut self.extensions
        {
            ext.fail_tab_create(&sid, rpc_id, "Tab open refused by browser policy.");
        }
    }

    pub(super) fn cmd_extension_metrics(&self, request_id: u64) {
        let metrics = self.extensions.as_ref().map(|e| e.metrics.clone()).unwrap_or_default();
        let _ = self.out_tx.send(EngineMsg::ExtensionMetrics { request_id, metrics });
    }

    pub(super) fn run_ext_effects(&mut self, effects: Vec<crate::extensions::ExtEffect>) {
        use crate::extensions::ExtEffect;
        for effect in effects {
            match effect {
                ExtEffect::OpenTab { ext_id, url, active, reply_to } => {
                    if self.app_handles_ext_tabs {
                        if self.pending_ext_opens.len() >= MAX_PENDING_EXT_OPENS {
                            if let Some((sid, rpc_id, _)) = reply_to
                                && let Some(ext) = &mut self.extensions
                            {
                                ext.fail_tab_create(&sid, rpc_id, "Too many pending tab requests.");
                            }
                            continue;
                        }
                        let request_id = self.next_ext_open_req;
                        self.next_ext_open_req += 1;
                        if let Some(reply) = reply_to {
                            self.pending_ext_opens.insert(request_id, reply);
                        }
                        let _ = self.out_tx.send(EngineMsg::ExtensionOpenTab {
                            request_id,
                            ext_id,
                            url,
                            active,
                        });
                    } else {
                        if self.unmanaged_ext_tabs >= MAX_UNMANAGED_EXT_TABS {
                            if let Some((sid, rpc_id, _)) = reply_to
                                && let Some(ext) = &mut self.extensions
                            {
                                ext.fail_tab_create(&sid, rpc_id, "Too many extension tabs open.");
                            }
                            continue;
                        }
                        self.unmanaged_ext_tabs += 1;
                        let tab_id = self.next_ext_tab_id;
                        self.next_ext_tab_id += 1;
                        self.open_tab(
                            tab_id,
                            &url,
                            800.0,
                            600.0,
                            1.0,
                            active,
                            Vec::new(),
                            ContextKind::Default,
                            None,
                            false,
                            false,
                            true,
                            false,
                            None,
                        );
                        if let Some((sid, req_id, ext_id)) = reply_to
                            && let Some(ext) = &mut self.extensions
                        {
                            ext.finish_tab_create(&sid, req_id, &ext_id, tab_id);
                        }
                    }
                }
                ExtEffect::NavigateTab { engine_tab_id, url } => {
                    if self.tabs.contains_key(&engine_tab_id) {
                        if self.tabs.get(&engine_tab_id).is_some_and(|t| t.prompts.agent_driven.load(Ordering::Relaxed)) {
                            continue;
                        }
                        self.ensure_tab_unfrozen(engine_tab_id);
                        if let Some(t) = self.tabs.get(&engine_tab_id)
                            && let Some(frame) = t.browser.main_frame()
                        {
                            t.prompts.set_pending_top_url(Some(url.clone()));
                            frame.load_url(Some(&CefString::from(url.as_str())));
                        }
                    } else if self.extensions.as_ref().is_some_and(|e| e.is_discarded_tab(engine_tab_id)) {
                        let _ = self.out_tx.send(EngineMsg::ExtensionWakeTab {
                            tab_id: engine_tab_id,
                            focus: false,
                            url: Some(url),
                            reload: false,
                        });
                    }
                }
                ExtEffect::FocusTab { engine_tab_id } => {
                    if self.tabs.contains_key(&engine_tab_id) {
                        self.handle_ext_focus_tab(engine_tab_id);
                        if let Some(ext) = &mut self.extensions {
                            ext.on_tab_focused(engine_tab_id);
                        }
                        let _ = self.out_tx.send(EngineMsg::ExtensionFocusTab { tab_id: engine_tab_id });
                    } else if self.extensions.as_ref().is_some_and(|e| e.is_discarded_tab(engine_tab_id)) {
                        let _ = self.out_tx.send(EngineMsg::ExtensionWakeTab {
                            tab_id: engine_tab_id,
                            focus: true,
                            url: None,
                            reload: false,
                        });
                    }
                }
                ExtEffect::CloseTab { engine_tab_id } => {
                    if self
                        .tabs
                        .get(&engine_tab_id)
                        .is_some_and(|t| t.prompts.agent_driven.load(Ordering::Relaxed))
                    {
                        continue;
                    }
                    if let Some(mut tab) = self.tabs.remove(&engine_tab_id) {
                        self.on_tab_closed_lifecycle(engine_tab_id);
                        self.permissions.on_tab_closed(engine_tab_id);
                        tab.menu.cancel_all();
                        tab.prompts.dismiss_all();
                        tab.download_alive.store(false, Ordering::Release);
                        tab.close_cef(true, &self.events);
                        self.downloads.close_tab(engine_tab_id, tab.download_gen);
                        for old_gen in tab.prior_download_gens {
                            self.downloads.close_tab(engine_tab_id, old_gen);
                        }
                        if let Some(gens) = self.hibernated_downloads.remove(&engine_tab_id) {
                            for old_gen in gens {
                                self.downloads.close_tab(engine_tab_id, old_gen);
                            }
                        }
                        crate::agent::remove_tab_uploads(&self.profile_dir, engine_tab_id);
                        self.release_tab_context(engine_tab_id);
                        if engine_tab_id >= 1_000_000 {
                            self.unmanaged_ext_tabs = self.unmanaged_ext_tabs.saturating_sub(1);
                        }
                        if !tab.isolated
                            && !tab.is_popup
                            && let Some(ext) = &mut self.extensions
                        {
                            ext.on_tab_closed(engine_tab_id);
                        }
                        let _ = self.out_tx.send(EngineMsg::TabClosed { tab_id: engine_tab_id });
                    } else {
                        self.close_hibernated_tab_from_ext(engine_tab_id);
                    }
                }
                ExtEffect::ReloadTab { engine_tab_id, ignore_cache } => {
                    if self.tabs.contains_key(&engine_tab_id) {
                        if self.tabs.get(&engine_tab_id).is_some_and(|t| t.prompts.agent_driven.load(Ordering::Relaxed)) {
                            continue;
                        }
                        self.ensure_tab_unfrozen(engine_tab_id);
                        if let Some(t) = self.tabs.get(&engine_tab_id) {
                            if ignore_cache {
                                t.browser.reload_ignore_cache();
                            } else {
                                t.browser.reload();
                            }
                        }
                    } else if self.extensions.as_ref().is_some_and(|e| e.is_discarded_tab(engine_tab_id)) {
                        let _ = self.out_tx.send(EngineMsg::ExtensionWakeTab {
                            tab_id: engine_tab_id,
                            focus: false,
                            url: None,
                            reload: true,
                        });
                    }
                }
                ExtEffect::OpenSeedProbe { url } => self.open_seed_probe(&url),
                ExtEffect::CloseSeedProbe => {
                    if let Some(probe) = self.seed_probe.take() {
                        probe.close_browser(1);
                    }
                }
                ExtEffect::ActionUpdated(action) => {
                    let _ = self.out_tx.send(EngineMsg::ExtensionAction { action });
                }
                ExtEffect::ExtensionsSynced(extensions) => {
                    self.refresh_ext_mirrors();
                    let _ = self.out_tx.send(EngineMsg::ExtensionsState {
                        request_id: None,
                        extensions,
                    });
                }
                ExtEffect::FiltersReady => {
                    let _ = self.out_tx.send(EngineMsg::ExtensionFiltersReady);
                }
                ExtEffect::IntegrityFailed { ext_id } => {
                    if !self.rejected_exts.contains(&ext_id) {
                        self.rejected_exts.push(ext_id.clone());
                    }
                    self.ext_clipboard_write_ids.lock().unwrap().remove(&ext_id);
                    self.registered_ext_ids.lock().unwrap().remove(&ext_id);
                    self.push_ext_clipboard_write_for_tabs(&ext_id, false);
                    let _ = self.out_tx.send(EngineMsg::ExtensionIntegrityFailed { ext_id });
                }
                ExtEffect::PopupResized { ext_id, width, height } => {
                    let _ = self.out_tx.send(EngineMsg::ExtensionPopupResized { ext_id, width, height });
                }
                ExtEffect::OpenPopup { ext_id, url } => {
                    let _ = self.out_tx.send(EngineMsg::ExtensionPopupRequested { ext_id, url });
                }
                ExtEffect::ExtensionUninstalled { ext_id, ok, error } => {
                    if ok {
                        self.ext_clipboard_write_ids.lock().unwrap().remove(&ext_id);
                        self.registered_ext_ids.lock().unwrap().remove(&ext_id);
                        let prefix = format!("chrome-extension://{ext_id}/");
                        let stale_popups: Vec<u64> = self
                            .tabs
                            .iter()
                            .filter(|(_, t)| t.is_popup && t.snap.lock().unwrap().url.starts_with(&prefix))
                            .map(|(&id, _)| id)
                            .collect();
                        for pid in stale_popups {
                            if let Some(mut tab) = self.tabs.remove(&pid) {
                                tab.menu.cancel_all();
                                tab.prompts.dismiss_all();
                                tab.download_alive.store(false, Ordering::Release);
                                tab.close_cef(true, &self.events);
                                self.downloads.close_tab(pid, tab.download_gen);
                                let _ = self.out_tx.send(EngineMsg::TabClosed { tab_id: pid });
                            }
                        }
                        for t in self.tabs.values() {
                            t.allowed_ext_ids.lock().unwrap().retain(|id| id != &ext_id);
                        }
                        self.push_ext_clipboard_write_for_tabs(&ext_id, false);
                    }
                    let _ = self.out_tx.send(EngineMsg::ExtensionUninstalled { ext_id, ok, error });
                }
                ExtEffect::ExtensionReloaded { ext_id, ok, error } => {
                    // Resync directly from `ExtensionHost` on both `ok` and `!ok` so early reload
                    // failures that leave the existing extension loaded keep its mirror entries
                    // while load/pipe failures that removed it clear them (`#709-B1`).
                    self.refresh_ext_mirrors();
                    let has_cw = self.extensions.as_ref().is_some_and(|e| e.has_clipboard_write(&ext_id));
                    self.push_ext_clipboard_write_for_tabs(&ext_id, has_cw);
                    let _ = self.out_tx.send(EngineMsg::ExtensionReloaded { ext_id, ok, error });
                }
                ExtEffect::NotificationShow { ext_id, ext_name, notif_id, body } => {
                    let _ = self.out_tx.send(EngineMsg::ExtensionNotificationShow { ext_id, ext_name, notif_id, body });
                }
                ExtEffect::NotificationClear { ext_id, notif_id } => {
                    let _ = self.out_tx.send(EngineMsg::ExtensionNotificationClear { ext_id, notif_id });
                }
                ExtEffect::WakeExtensionWorker { ext_id } => {
                    if !self.extensions.as_ref().is_some_and(|e| e.is_loaded_extension(&ext_id)) {
                        continue;
                    }
                    static SW_WAKE_SEQ: AtomicU64 = AtomicU64::new(0);
                    let host = self
                        .tabs
                        .values()
                        .find(|t| !t.isolated && !t.prompts.agent_driven.load(Ordering::Acquire))
                        .or_else(|| self.tabs.values().find(|t| !t.isolated))
                        .map(|t| t.host.clone())
                        .or_else(|| self.seed_probe.clone());
                    if let Some(host) = host {
                        let base = crate::extensions::sw_wake::SW_WAKE_ID_BASE
                            + ((SW_WAKE_SEQ.fetch_add(2, Ordering::Relaxed) % 9_000_000) as i32);
                        let scope = format!("chrome-extension://{ext_id}/");
                        for msg in [
                            json!({ "id": base, "method": "ServiceWorker.enable", "params": {} }),
                            json!({ "id": base + 1, "method": "ServiceWorker.startWorker", "params": { "scopeURL": scope } }),
                        ] {
                            let raw = msg.to_string();
                            let _ = host.send_dev_tools_message(Some(raw.as_bytes()));
                        }
                    }
                }
            }
        }
    }

    pub(super) fn open_seed_probe(&mut self, url: &str) {
        if self.seed_probe.is_some() {
            if let Some(ext) = &mut self.extensions {
                ext.cancel_expected_target();
            }
            return;
        }
        let Some(ext_id) = crate::extensions::manifest::extension_id_from_url(url).map(str::to_owned) else {
            if let Some(ext) = &mut self.extensions {
                ext.cancel_expected_target();
            }
            return;
        };
        // Null output sink so this short-lived internal probe never emits wire messages
        // (`tab_id = u64::MAX`) to the desktop app.
        let null_out = Output::null();
        let prompt_shared = PromptShared::default();
        // Do NOT set `agent_driven = true` (which blocks `chrome-extension://` in `on_before_browse`);
        // instead pin `popup_ext_id = Some(ext_id)` so this probe can ONLY load that single origin.
        let prompts = Arc::new(TabPrompts::default());
        let favicon = Arc::new(crate::favicon::TabFavicon::default());
        let diagnostics = Arc::new(crate::diagnostics::TabDiagnostics::default());
        let menu_state = Arc::new(crate::menu::TabMenuState::default());
        let view_state = Arc::new(Mutex::new(ViewRectState { width_pt: 2.0, height_pt: 2.0, scale: 1.0 }));
        let snap = Arc::new(Mutex::new(TabSnapshot {
            tab_id: u64::MAX,
            url: url.to_owned(),
            title: String::new(),
            loading: true,
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            cursor: CursorKind::Default,
            load_error: None,
            favicon: None,
            context: ContextKind::Default,
            preview: None,
            agent_driven: false,
            document: 0,
            audible: false,
            playback: crate::wire::Playback::Idle,
            muted: false,
        }));
        let allowed_ext = vec![ext_id.clone()];
        let file_roots = Arc::new(Mutex::new(Vec::new()));
        let context_ready = Arc::new(AtomicBool::new(true));
        let render = TabRenderHandler::new(
            u64::MAX,
            view_state,
            self.mach_port.clone(),
            null_out.clone(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(true)),
            #[cfg(windows)]
            None,
            #[cfg(target_os = "linux")]
            None,
            #[cfg(target_os = "macos")]
            Arc::new(Mutex::new(crate::mac_popup::TabFrames::new(false))),
            Arc::new(Mutex::new(crate::popup_paint::CpuPopupState::default())),
            #[cfg(target_os = "linux")]
            self.events.clone(),
            #[cfg(not(target_os = "linux"))]
            (),
            None,
        );
        let media_gate = Arc::new(crate::media_gate::TabMediaGate::new());
        let display = TabDisplayHandler::new(
            u64::MAX, None, snap.clone(), prompts.clone(), media_gate.clone(),
            self.permissions.clone(), None, favicon, None, null_out.clone(), self.events.clone(),
        );
        let load = TabLoadHandler::new(
            u64::MAX, file_roots.clone(), None, snap.clone(), prompts.clone(), media_gate.clone(),
            diagnostics.clone(), Arc::new(AtomicBool::new(false)), None, null_out.clone(), self.events.clone(),
        );
        let request = TabRequestHandler::new(
            u64::MAX,
            file_roots.clone(),
            TabExtPolicy {
                allowed_ext_ids: Arc::new(Mutex::new(allowed_ext)),
                popup_ext_id: Some(ext_id),
                isolated: false,
            },
            None,
            context_ready.clone(),
            snap.clone(),
            prompt_shared.clone(),
            prompts.clone(),
            media_gate,
            Arc::new(Mutex::new(crate::input_guard::InputGuard::default())),
            Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits())),
            self.next_cdp_id.clone(),
            self.permissions.clone(),
            None,
            diagnostics,
            None,
            null_out.clone(),
            self.events.clone(),
        );
        let download_gen = self.downloads.alloc_tab_gen();
        let download_alive = Arc::new(AtomicBool::new(true));
        let download = crate::downloads::TabDownloadHandler::new(
            u64::MAX,
            download_gen,
            download_alive,
            true,
            false,
            context_ready.clone(),
            prompts.clone(),
            self.downloads.clone(),
            null_out.clone(),
        );
        let life_span = TabLifeSpanHandler::new(u64::MAX, false, context_ready.clone(), prompts.clone(), null_out.clone());
        let jsdialog = TabDialogHandler::new(
            u64::MAX,
            prompt_shared.clone(),
            prompts.clone(),
            None,
            null_out.clone(),
        );
        let permission = TabPermissionHandler::new(
            u64::MAX,
            false,
            context_ready,
            prompt_shared.clone(),
            prompts.clone(),
            null_out.clone(),
        );
        let dialog = TabFileDialogHandler::new(u64::MAX, false, prompts.clone(), null_out.clone());
        let find = crate::find::TabFindHandler::new(
            u64::MAX,
            null_out.clone(),
            std::sync::Arc::new(crate::find::FindState::default()),
        );
        let context_menu = crate::menu::TabContextMenuHandler::new(
            u64::MAX,
            prompt_shared,
            prompts.clone(),
            file_roots,
            None,
            None,
            menu_state,
            null_out,
        );
        let mut client = SidecarTabClient::new(
            render,
            display,
            load,
            request,
            download,
            life_span,
            jsdialog,
            permission,
            dialog,
            find,
            context_menu,
            crate::tab_client::TabFrameHandler::new(u64::MAX, prompts.clone(), None, self.events.clone()),
            prompts, None,
        );
        let mut win_info = WindowInfo::default().set_as_windowless(Default::default());
        win_info.shared_texture_enabled = 0;
        let browser_settings = BrowserSettings {
            windowless_frame_rate: 1,
            background_color: BASE_COLOR,
            ..Default::default()
        };
        if let Some(browser) = cef::browser_host_create_browser_sync(
            Some(&win_info),
            Some(&mut client),
            Some(&CefString::from(url)),
            Some(&browser_settings),
            None,
            None,
        ) {
            if let Some(host) = browser.host() {
                host.was_hidden(1);
                self.seed_probe = Some(host);
            } else if let Some(ext) = &mut self.extensions {
                ext.cancel_expected_target();
            }
        } else if let Some(ext) = &mut self.extensions {
            ext.cancel_expected_target();
        }
    }

    pub(super) fn expect_ext_tab_target(
        &mut self,
        isolated: bool,
        is_preview: bool,
        is_popup: bool,
        allowed_ext_url: Option<&str>,
    ) {
        let Some(ext) = &mut self.extensions else {
            return;
        };
        if isolated || is_preview {
            ext.expect_isolated_tab();
        } else if let Some(ext_id) = allowed_ext_url {
            if is_popup {
                ext.expect_popup(ext_id);
            } else {
                ext.expect_extension_page(ext_id);
            }
        } else {
            ext.expect_web_tab();
        }
    }

    pub(super) fn notify_ext_tab_opened(
        &mut self,
        tab_id: u64,
        initial_url: &str,
        width_pt: f32,
        height_pt: f32,
        focused: bool,
        ext_open_request_id: Option<u64>,
        agent_driven: bool,
    ) {
        let effects = self
            .extensions
            .as_mut()
            .map(|ext| {
                ext.on_tab_opened(
                    tab_id,
                    initial_url,
                    width_pt.round() as i32,
                    height_pt.round() as i32,
                    focused,
                    agent_driven,
                )
            })
            .unwrap_or_default();
        self.run_ext_effects(effects);
        if let Some(req_id) = ext_open_request_id
            && let Some((sid, rpc_id, ext_id)) = self.pending_ext_opens.remove(&req_id)
            && let Some(ext) = &mut self.extensions
        {
            ext.finish_tab_create(&sid, rpc_id, &ext_id, tab_id);
        }
    }
}

/// Fail-closed extension guard checked at dispatch AND reply time for `HostMsg::CdpCall`,
/// `HostMsg::Find`, `SetInspect`, and `HighlightNode` (`review-rd274.md` Round-4 & Round-5).
pub(crate) fn tab_is_extension_surface(t: &ManagedTab) -> bool {
    classify_surface(Some(&t.browser), t.is_popup, &t.snap, &t.prompts, &t.cdp_ledger) != Surface::Clean
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Surface {
    Clean,
    /// A web page with an extension frame in it: typed calls go on under the ledger's rules.
    Subframes,
    /// An extension page, a pop-up, or a tab that can't be inspected: everything is refused.
    WholeTab,
}

pub(crate) fn classify_surface(
    browser: Option<&cef::Browser>,
    is_popup: bool,
    snap: &Mutex<TabSnapshot>,
    prompts: &TabPrompts,
    ledger: &Mutex<crate::cdp_ledger::EngineCdpLedger>,
) -> Surface {
    let ext = crate::extensions::manifest::is_extension_scheme;
    if is_popup || ext(&snap.lock().unwrap().url) || prompts.pending_top_url().is_some_and(|p| ext(&p)) {
        return Surface::WholeTab;
    }
    let Some(browser) = browser else {
        return Surface::WholeTab;
    };
    if browser.main_frame().is_some_and(|f| ext(&CefString::from(&f.url()).to_string())) {
        return Surface::WholeTab;
    }
    if ledger.lock().unwrap().has_excluded() {
        return Surface::Subframes;
    }
    let mut ids = cef::CefStringList::new();
    browser.frame_identifiers(Some(&mut ids));
    let mut live_frames: HashMap<String, String> = HashMap::new();
    for id in ids {
        let Some(frame) = browser.frame_by_identifier(Some(&CefString::from(id.as_str()))) else {
            continue;
        };
        let furl = CefString::from(&frame.url()).to_string();
        if ext(&furl) {
            return Surface::Subframes;
        }
        live_frames.insert(id, furl);
    }
    if prompts.has_pending_ext_subframes(&live_frames) { Surface::Subframes } else { Surface::Clean }
}
