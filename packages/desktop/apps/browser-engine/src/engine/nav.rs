//! Session handshake, navigation, proxy partition updates, site cache clear, and context menu execution.

use std::sync::atomic::Ordering;

use cef::{CefString, ImplBrowser, ImplBrowserHost, ImplFrame, PaintElementType, sys};
use serde_json::json;

use super::EngineManager;
use crate::wire::{ContextMenuCommand, EngineMsg, RemoteProxyConfig, TabSnapshot};

impl EngineManager {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_hello(
        &mut self,
        mach_service: Option<String>,
        prompts: bool,
        extensions: bool,
        download_save: bool,
        tab_lifecycle: bool,
        software_frames: bool,
        cpu_shm_version: u32,
    ) {
        self.prompt_shared.enabled.store(prompts, Ordering::Relaxed);
        self.app_handles_ext_tabs = extensions;
        self.downloads.set_download_save_enabled(download_save);
        self.software_mode.note_host_reset();
        #[cfg(target_os = "macos")]
        crate::handlers::reset_macos_accepted_frames();
        self.on_hello_lifecycle(tab_lifecycle);
        if software_frames {
            self.request_software_mode("host negotiated software frames");
        }
        // Gate CPU SHM negotiation strictly on settled software OSR mode so accelerated GPU tabs
        // never advertise or allocate software shared-memory rings.
        let negotiated_shm = if self.software_mode.is_software()
            && cpu_shm_version >= crate::wire::CPU_SHM_PROTOCOL_VERSION
        {
            crate::wire::CPU_SHM_PROTOCOL_VERSION
        } else {
            0
        };
        self.cpu_shm_enabled = negotiated_shm == crate::wire::CPU_SHM_PROTOCOL_VERSION;
        #[cfg(not(target_os = "macos"))]
        let _ = mach_service;
        #[cfg(target_os = "macos")]
        if let Some(name) = mach_service {
            let port = crate::handlers::lookup_mach_port(&name);
            self.mach_port.store(port, Ordering::Relaxed);
        }
        let _ = self.out_tx.send(EngineMsg::Ready {
            chromium_major: sys::CHROME_VERSION_MAJOR as u32,
            pid: std::process::id(),
            downloads: true,
            policy: true,
            prompts,
            popups: true,
            find: true,
            context_menu: prompts,
            partitions: true,
            remote_proxy: true,
            agent_tools: true,
            preview: true,
            permission_sync: true,
            preview_credit: true,
            frame_authority: true,
            extensions: true,
            cookies: true,
            agent_files: true,
            passkeys: true,
            trace_isolation: true,
            menu_extras: true,
            tab_lifecycle: true,
            tab_hibernation: true,
            retain_hidden_frame: true,
            host_clipboard: true,
            #[cfg(target_os = "linux")]
            x11_clipboard: crate::linux_gpu::is_x11(),
            #[cfg(not(target_os = "linux"))]
            x11_clipboard: false,
            #[cfg(target_os = "linux")]
            os_sandbox: crate::linux_sandbox::is_enabled(),
            #[cfg(not(target_os = "linux"))]
            os_sandbox: true,
            software_frames: self.software_mode.is_software(),
            cpu_shm_version: negotiated_shm,
        });
        for (&tab_id, t) in &self.tabs {
            t.menu.cancel_all();
            if prompts {
                t.prompts.replay_pending(tab_id, &self.out_tx);
            } else {
                t.prompts.dismiss_all();
            }
        }
        for ext_id in &self.rejected_exts {
            let _ = self.out_tx.send(EngineMsg::ExtensionIntegrityFailed { ext_id: ext_id.clone() });
        }
        if self.extensions.as_ref().is_none_or(|e| e.filters_ready()) {
            let _ = self.out_tx.send(EngineMsg::ExtensionFiltersReady);
        }
        if !self.tabs.is_empty() {
            let list: Vec<TabSnapshot> = self.tabs.values().map(|t| t.snap.lock().unwrap().clone()).collect();
            let _ = self.out_tx.send(EngineMsg::TabList { tabs: list });
            let cpu_shm_enabled = self.cpu_shm_enabled;
            for t in self.tabs.values_mut() {
                t.cpu_shm.lock().unwrap().reset_for_hello(cpu_shm_enabled);
                t.screen_info_sync.step(crate::frame_crop::ScreenInfoEvent::Cleared);
                #[cfg(windows)]
                if let Some(ring) = &t.frames {
                    ring.lock().unwrap().forget_reads();
                }
                #[cfg(target_os = "linux")]
                if let Some(ring) = &t.frames {
                    let mut ring = ring.lock().unwrap();
                    ring.reset_accepted_frame();
                    let _ = ring.step(crate::dmabuf_frames::Event::Released);
                }
                #[cfg(target_os = "macos")]
                crate::frame_crop::step_repaint(
                    &mut t.frames.lock().unwrap(),
                    crate::frame_crop::RepaintEvent::Cleared,
                );
                if !tab_lifecycle && t.render_mode.is_awake() {
                    t.host.invalidate(PaintElementType::default());
                }
            }
        }
    }

    pub(super) fn handle_navigate(&mut self, tab_id: u64, url: String) {
        let Some((is_preview, is_popup, snap_url, is_agent, isolated, ext_allowed, roots)) =
            self.tabs.get(&tab_id).map(|t| {
                let snap_url = t.snap.lock().unwrap().url.clone();
                let is_agent = t.prompts.agent_driven.load(Ordering::Relaxed);
                let ext_allowed = crate::extensions::manifest::extension_id_from_url(&url)
                    .is_some_and(|id| t.allowed_ext_ids.lock().unwrap().iter().any(|a| a == id));
                (
                    t.preview.is_some(), t.is_popup, snap_url, is_agent,
                    t.isolated, ext_allowed, t.file_roots.lock().unwrap().clone(),
                )
            })
        else {
            return;
        };
        if is_preview {
            // A preview tab stays inside its isolated context; web navigations open in a normal context.
            self.send_refused(tab_id, browser_policy::Refusal::Workspace.code());
            return;
        }
        // Popups stay strictly on their own `chrome-extension://<id>/` origin.
        if is_popup {
            let own = crate::extensions::manifest::extension_id_from_url(&snap_url);
            let target = crate::extensions::manifest::extension_id_from_url(&url);
            if own != target || target.is_none() {
                self.send_refused(tab_id, browser_policy::Refusal::Blocked.code());
                return;
            }
        }
        let ext_ok = !is_agent && !isolated && ext_allowed;
        if !ext_ok && let Some(why) = browser_policy::frame_guard(&url, true, &roots) {
            self.send_refused(tab_id, why.code());
        } else if is_agent
            && !isolated
            && self.tabs.get(&tab_id).is_some_and(|t| t.preview.is_none())
            && self.permissions.has_inherited_default_grant(&url)
        {
            let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused { tab_id, url: Some(url) });
        } else {
            match self.contexts.gate_navigation(tab_id, &url) {
                Ok(true) => {
                    self.ensure_tab_unfrozen(tab_id);
                    if self.gate_remote_sign_in_nav(tab_id, &url) {
                        self.mark_tab_waiting_sign_in(tab_id);
                    } else if let Some(t) = self.tabs.get(&tab_id) {
                        let replaced = t.clipboard_gate.replace_held_first_load(&url);
                        t.deferred_initial.store(
                            replaced && !url.trim().eq_ignore_ascii_case("about:blank"),
                            Ordering::Release,
                        );
                        if !replaced
                            && let Some(frame) = t.browser.main_frame()
                        {
                            t.prompts.set_pending_top_url(Some(url.clone()));
                            frame.load_url(Some(&CefString::from(url.as_str())));
                        }
                    }
                }
                Ok(false) => {
                    self.cookies.cancel_tab_gate(tab_id);
                    if let Some(t) = self.tabs.get(&tab_id) {
                        t.deferred_initial.store(!url.trim().eq_ignore_ascii_case("about:blank"), Ordering::Release);
                    }
                }
                Err("browser.proxy.required") => {
                    // Transient proxy suspension: hold navigation & report refusal
                    // without destroying the user's open page.
                    self.send_refused(tab_id, "browser.proxy.required");
                }
                Err(reason) => self.close_and_refuse_tab(tab_id, reason),
            }
        }
    }

    pub(super) fn handle_history_nav(&mut self, tab_id: u64, delta: i32) {
        self.ensure_tab_unfrozen(tab_id);
        self.cancel_tab_sign_in_gate(tab_id, false);
        if let Some(t) = self.tabs.get(&tab_id) {
            if self.contexts.is_tab_ready(tab_id) {
                if !self.refuse_history_nav_if_inherited(tab_id, t, delta) {
                    if delta < 0 { t.browser.go_back(); } else { t.browser.go_forward(); }
                }
            } else if self.contexts.is_tab_suspended(tab_id) {
                self.send_refused(tab_id, "browser.proxy.required");
            }
        }
    }

    pub(super) fn handle_reload(&mut self, tab_id: u64, ignore_cache: bool) {
        self.ensure_tab_unfrozen(tab_id);
        // A reload while waiting on the initial sign-in copy lets the held URL satisfy it (`navigation-turn.ts:51`).
        if self.cookies.is_tab_gated(tab_id) {
            return;
        }
        if let Some(t) = self.tabs.get(&tab_id) {
            if self.contexts.is_tab_ready(tab_id) {
                if ignore_cache { t.browser.reload_ignore_cache(); } else { t.browser.reload(); }
            } else if self.contexts.is_tab_suspended(tab_id) {
                self.send_refused(tab_id, "browser.proxy.required");
            }
        }
    }

    pub(super) fn handle_clear_site_cache(&mut self, tab_id: u64, request_id: u64) {
        self.ensure_tab_unfrozen(tab_id);
        if let Some(t) = self.tabs.get(&tab_id) {
            if let Some(reason) = self.tab_not_ready(tab_id) {
                let _ = self.out_tx.send(EngineMsg::CdpResponse {
                    tab_id,
                    request_id,
                    ok: false,
                    result: json!({ "message": reason }),
                });
                return;
            }
            let url = t.snap.lock().unwrap().url.clone();
            if let Some(origin) = browser_policy::destination_origin(&url) {
                self.send_internal_cdp(
                    &t.host,
                    "Storage.clearDataForOrigin",
                    json!({
                        "origin": origin,
                        "storageTypes": "cache_storage,service_workers,shader_cache",
                    }),
                );
                self.send_internal_cdp(&t.host, "Network.clearBrowserCache", json!({}));
                t.browser.reload_ignore_cache();
            }
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: true,
                result: json!({ "cleared": true }),
            });
        }
    }

    pub(super) fn handle_context_menu_action(&mut self, tab_id: u64, id: u64, action: Option<ContextMenuCommand>) {
        if let Some(t) = self.tabs.get(&tab_id) {
            if !self.contexts.is_tab_ready(tab_id) {
                t.menu.cancel_all();
                return;
            }
            let roots = t.file_roots.lock().unwrap().clone();
            let block_downloads = t.preview.is_some()
                || matches!(
                    t.context,
                    crate::wire::ContextKind::Preview { .. } | crate::wire::ContextKind::Artifact { .. }
                );
            let follow_up = t.menu.execute(
                tab_id, t.download_gen, id, action, &t.browser, &t.host, &roots, block_downloads, &self.downloads,
            );
            match follow_up {
                Some(crate::menu::MenuFollowUp::Extension { ext_id, item_id, target }) => {
                    if !t.isolated
                        && !t.is_popup
                        && t.preview.is_none()
                        && let Some(ext) = self.extensions.as_mut()
                    {
                        let effects = ext.on_context_menu_clicked(tab_id, &ext_id, &item_id, &target);
                        self.run_ext_effects(effects);
                    }
                }
                Some(crate::menu::MenuFollowUp::CopyImage { url, frame_id }) => {
                    crate::menu_extras::start_copy_image(tab_id, t, &self.next_cdp_id, &url, frame_id, &self.out_tx);
                }
                Some(crate::menu::MenuFollowUp::CopyText { text }) => {
                    let _ = self.out_tx.send(EngineMsg::CopiedText { tab_id, text, cut_token: None, write_token: None });
                }
                Some(crate::menu::MenuFollowUp::CopySelection { cut }) => {
                    crate::selection::start_copy_selection(tab_id, t, cut, &self.out_tx);
                }
                None => {}
            }
        }
    }

    pub(super) fn handle_set_partition_proxy(&mut self, server_id: &str, proxy: Option<RemoteProxyConfig>) {
        let sid = server_id.trim();
        match self.contexts.set_partition_proxy(sid, proxy) {
            Ok(crate::context::ProxyUpdate::Applied { config, activate_ready }) => {
                self.apply_partition_proxy(sid, &config, activate_ready);
            }
            Ok(crate::context::ProxyUpdate::Suspended(tabs)) => {
                // Transient proxy loss: keep live tabs & unsaved state intact while blocking
                // every request/CDP/menu/navigation fail-closed until a new proxy arrives.
                for tid in tabs {
                    self.cookies.cancel_tab_gate(tid);
                    self.downloads.cancel_pending_saves_for_tab(tid);
                    if let Some(t) = self.tabs.get_mut(&tid) {
                        if let crate::wire::ContextKind::RemoteServer { proxy: cur, .. } = &mut t.context {
                            *cur = None;
                        }
                        *t.prompts.proxy.lock().unwrap() = None;
                        t.deferred_initial.store(false, Ordering::Release);
                        let mut s = t.snap.lock().unwrap();
                        if s.loading {
                            s.loading = false;
                            let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                        }
                    }
                    self.send_refused(tid, "browser.proxy.required");
                }
            }
            Err(fatal) => {
                for tid in fatal.close_tabs {
                    self.close_and_refuse_tab(tid, fatal.reason);
                }
            }
        }
    }
}
