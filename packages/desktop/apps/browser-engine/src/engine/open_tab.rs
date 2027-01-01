//! Managed tab creation, handler wiring, and CDP gate arming for `EngineManager`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cef::{CefString, ImplBrowser, ImplBrowserHost, RequestContext, WindowInfo};

use super::{BASE_COLOR, EngineManager, ManagedTab, lifecycle};
use crate::handlers::{
    TabCdpObserver, TabDisplayHandler, TabExtPolicy, TabLoadHandler, TabRenderHandler,
    TabRequestHandler, ViewRectState,
};
use crate::preview::PreviewGrant;
use crate::tab_client::{SidecarTabClient, TabNativeBridge};
use crate::wire::{CursorKind, EngineMsg, PreviewSpec, TabSnapshot};

impl EngineManager {
    fn refuse_fatal_open(&mut self, tab_id: u64, fatal: crate::context::ProxyFatal) {
        crate::input_fps::remove_pane(tab_id);
        for tid in fatal.close_tabs {
            self.close_and_refuse_tab(tid, fatal.reason);
        }
        self.send_refused(tab_id, fatal.reason);
    }

    fn abort_open_tab(&mut self, tab_id: u64, preview_grant: Option<&Arc<PreviewGrant>>, cancel_ext_target: bool) {
        crate::input_fps::remove_pane(tab_id);
        self.release_preview(tab_id, preview_grant);
        self.release_tab_context(tab_id);
        if cancel_ext_target && let Some(ext) = &mut self.extensions {
            ext.cancel_expected_target();
        }
        self.send_refused(tab_id, "browser.context.unavailable");
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_tab(
        &mut self,
        tab_id: u64,
        url: &str,
        width_pt: f32,
        height_pt: f32,
        scale: f32,
        focused: bool,
        file_roots: Vec<String>,
        context: crate::wire::ContextKind,
        preview_spec: Option<PreviewSpec>,
        agent_driven: bool,
        isolated_flag: bool,
        allow_extension_pages: bool,
        is_popup: bool,
        ext_open_request_id: Option<u64>,
    ) {
        // Cleanly release any prior browser/grant/context on duplicate `tab_id` before opening.
        if let Some(mut prev) = self.tabs.remove(&tab_id) {
            self.permissions.on_tab_closed(tab_id);
            self.teardown_tab_handles(tab_id, &mut prev, true);
            self.downloads.close_tab(tab_id, prev.download_gen);
            for old_gen in prev.prior_download_gens {
                self.downloads.close_tab(tab_id, old_gen);
            }
            self.release_tab_context(tab_id);
            if !prev.isolated && !prev.is_popup && let Some(ext) = &mut self.extensions {
                ext.on_tab_closed(tab_id);
            }
        }
        // Normalize legacy `isolated: true` into a dedicated per-tab `ContextKind::Private`.
        let mut effective_context = if isolated_flag && context.is_default() && preview_spec.is_none() {
            crate::wire::ContextKind::Private
        } else {
            context
        };
        let mut preview_grant: Option<Arc<PreviewGrant>> = None;
        let mut refused_reason: Option<String> = None;
        let (mut refused_inherited_url, mut first_load_url): (Option<String>, Option<String>) = (None, None);
        let mut req_ctx: Option<RequestContext>;
        let context_ready;
        let deferred_initial;
        let tab_generation;
        let mut proxy_cfg = None;
        let mut is_allowed_ext_url: Option<String> = None;
        let mut allowed_ext_list: Vec<String> = Vec::new();
        let (initial_url, display_url, isolated, allow_extension_pages, is_popup) = if let Some(spec) = preview_spec.clone() {
            let (grant, internal, display) = match self.previews.create_grant(tab_id, spec, self.home.as_deref()) {
                Ok(v) => v,
                Err(code) => {
                    // Fail closed immediately — never fall through to `Default` context!
                    crate::input_fps::remove_pane(tab_id);
                    self.send_refused(tab_id, code);
                    return;
                }
            };
            let ctx_kind = grant.context_kind();
            let hooks = crate::preview::context::preview_context_hooks(grant.clone(), self.previews.clone(), self.out_tx.clone());
            let resolved_ctx = match self.contexts.resolve_with_hooks(&ctx_kind, tab_id, &internal, hooks) {
                Ok(r) => r,
                Err(fatal) => {
                    self.release_preview(tab_id, Some(&grant));
                    self.refuse_fatal_open(tab_id, fatal);
                    return;
                }
            };
            effective_context = ctx_kind;
            preview_grant = Some(grant);
            req_ctx = resolved_ctx.request_context;
            context_ready = resolved_ctx.ready;
            deferred_initial = resolved_ctx.deferred_initial;
            tab_generation = resolved_ctx.generation;
            let init = if resolved_ctx.defer_initial_load { "about:blank".to_owned() } else { internal };
            (init, display, true, false, false)
        } else {
            let isolated = effective_context.is_isolated();
            let allow_ext = allow_extension_pages && !isolated && !agent_driven;
            let is_popup_valid = is_popup && allow_ext;
            let loaded_ext_list: Vec<String> = if allow_ext {
                self.extensions.as_ref().map(|e| e.list_actions().into_iter().map(|a| a.ext_id).collect()).unwrap_or_default()
            } else {
                Vec::new()
            };
            let matched_ext = crate::extensions::manifest::extension_id_from_url(url)
                .filter(|id| loaded_ext_list.iter().any(|allowed| allowed == id))
                .map(str::to_owned);
            if is_popup && (!is_popup_valid || matched_ext.is_none()) {
                crate::input_fps::remove_pane(tab_id);
                self.send_refused(tab_id, browser_policy::Refusal::Blocked.code());
                return;
            }
            // Only tabs opened directly on an extension URL may navigate main frames inside that
            // extension's origin; regular web tabs keep `allowed_ext_list` empty.
            allowed_ext_list = matched_ext.clone().into_iter().collect();
            is_allowed_ext_url = matched_ext;
            let target_url = if is_allowed_ext_url.is_some() {
                url
            } else if let Some(why) = browser_policy::frame_guard(url, true, &file_roots) {
                refused_reason = Some(why.code().to_owned());
                "about:blank"
            } else if agent_driven && !isolated && self.permissions.has_inherited_default_grant(url) {
                refused_inherited_url = Some(url.to_owned());
                "about:blank"
            } else {
                url
            };
            let resolved_ctx = match self.contexts.resolve(&effective_context, tab_id, target_url) {
                Ok(r) => r,
                Err(fatal) => {
                    self.refuse_fatal_open(tab_id, fatal);
                    return;
                }
            };
            if let Some((sid, applied, activate_ready)) = resolved_ctx.proxy_updated {
                self.apply_partition_proxy(&sid, &applied, activate_ready);
            }
            proxy_cfg = resolved_ctx.proxy;
            req_ctx = resolved_ctx.request_context;
            context_ready = resolved_ctx.ready;
            deferred_initial = resolved_ctx.deferred_initial;
            tab_generation = resolved_ctx.generation;
            self.seed_remote_partition(&effective_context);
            let sign_in_defers = !resolved_ctx.defer_initial_load
                && self.gate_remote_open(&effective_context, tab_id, tab_generation, target_url);
            if sign_in_defers {
                deferred_initial.store(true, Ordering::Release);
            }
            let (init, display) = crate::clipboard_gate::first_load_urls(
                agent_driven,
                resolved_ctx.defer_initial_load || sign_in_defers,
                is_allowed_ext_url.is_some(),
                target_url,
                &mut first_load_url,
            );
            if first_load_url.is_some() {
                deferred_initial.store(true, Ordering::Release);
            }
            (init, display, isolated, allow_ext, is_popup_valid)
        };
        let is_preview = preview_grant.is_some();
        let file_roots = Arc::new(Mutex::new(if is_preview { Vec::new() } else { file_roots }));
        let allowed_ext_ids = Arc::new(Mutex::new(allowed_ext_list));
        let view_state = Arc::new(Mutex::new(ViewRectState {
            width_pt: width_pt.max(1.0),
            height_pt: height_pt.max(1.0),
            scale: scale.max(1.0),
        }));
        let snap = Arc::new(Mutex::new(TabSnapshot {
            tab_id,
            url: display_url,
            title: "New tab".into(),
            loading: refused_reason.is_none(),
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            cursor: CursorKind::Default,
            load_error: None,
            favicon: None,
            context: effective_context.redacted(),
            preview: preview_grant.as_ref().map(|g| g.kind.tag()),
            agent_driven,
            document: 0,
            audible: false,
            playback: crate::wire::Playback::Idle,
            muted: false,
        }));
        #[cfg(target_os = "macos")]
        crate::handlers::clear_macos_tab_accepted_frame(tab_id);
        let (frames, shared_texture, cpu_popup, cpu_shm) = self.new_tab_frame_state(tab_id);
        let awake = Arc::new(AtomicBool::new(true));
        let selection = Arc::new(Mutex::new(crate::selection::TabSelectionState::default()));
        let render = TabRenderHandler::new(
            tab_id,
            view_state.clone(),
            self.mach_port.clone(),
            self.out_tx.clone(),
            Arc::new(AtomicU64::new(0)),
            awake.clone(),
            frames.clone(),
            Arc::new(Mutex::new(cpu_popup)),
            #[cfg(target_os = "linux")]
            self.events.clone(),
            #[cfg(not(target_os = "linux"))]
            (),
            Some(selection.clone()),
        );
        let prompts = Arc::new(crate::prompts::TabPrompts::default());
        prompts.open_as(agent_driven, preview_grant.is_some());
        *prompts.proxy.lock().unwrap() = proxy_cfg;
        let favicon = Arc::new(crate::favicon::TabFavicon::default());
        let diagnostics = Arc::new(crate::diagnostics::TabDiagnostics::default());
        let menu_state = Arc::new(crate::menu::TabMenuState::default());
        let scope_id = crate::permissions::context_scope_id(&effective_context, tab_id);
        if scope_id.is_some()
            && let Some(ctx) = req_ctx.as_ref()
        {
            crate::permissions::block_device_permission_guards_for_origin(ctx, &initial_url);
        }
        let media_gate = Arc::new(crate::media_gate::TabMediaGate::new());
        let notification_gate = Arc::new(crate::notification_gate::TabNotificationGate::new());
        let display = TabDisplayHandler::new(
            tab_id, preview_grant.clone(), snap.clone(), prompts.clone(), media_gate.clone(),
            self.permissions.clone(), scope_id.clone(), favicon, Some(notification_gate.clone()),
            self.out_tx.clone(), self.events.clone(),
        );
        let load = TabLoadHandler::new(
            tab_id, file_roots.clone(), preview_grant.clone(), snap.clone(), prompts.clone(),
            media_gate.clone(), diagnostics.clone(), deferred_initial.clone(),
            Some(notification_gate.clone()), self.out_tx.clone(), self.events.clone(),
        );
        let input_guard = Arc::new(Mutex::new(crate::input_guard::InputGuard::default()));
        let emulation_scale = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let request = TabRequestHandler::new(
            tab_id,
            file_roots.clone(),
            TabExtPolicy {
                allowed_ext_ids: allowed_ext_ids.clone(),
                popup_ext_id: is_popup.then(|| is_allowed_ext_url.clone()).flatten(),
                isolated,
            },
            preview_grant.clone(),
            context_ready.clone(),
            snap.clone(),
            self.prompt_shared.clone(),
            prompts.clone(),
            media_gate.clone(),
            input_guard.clone(),
            emulation_scale.clone(),
            self.next_cdp_id.clone(),
            self.permissions.clone(),
            scope_id.clone(),
            diagnostics,
            Some(notification_gate.clone()),
            self.out_tx.clone(),
            self.events.clone(),
        );
        let download_gen = self.downloads.alloc_tab_gen();
        let download_alive = Arc::new(AtomicBool::new(true));
        let block_downloads = is_popup
            || is_preview
            || matches!(
                effective_context,
                crate::wire::ContextKind::Preview { .. } | crate::wire::ContextKind::Artifact { .. }
            );
        let download = crate::downloads::TabDownloadHandler::new(
            tab_id, download_gen, download_alive.clone(), block_downloads,
            effective_context.is_isolated(), context_ready.clone(), prompts.clone(),
            self.downloads.clone(), self.out_tx.clone(),
        );
        let life_span = crate::prompts::TabLifeSpanHandler::new(
            tab_id, is_preview, context_ready.clone(), prompts.clone(), self.out_tx.clone(),
        );
        let jsdialog = crate::prompts::TabDialogHandler::new(
            tab_id, self.prompt_shared.clone(), prompts.clone(), preview_grant.clone(), self.out_tx.clone(),
        );
        let permission = crate::prompts::TabPermissionHandler::new(
            tab_id, is_preview, context_ready.clone(), self.prompt_shared.clone(), prompts.clone(), self.out_tx.clone(),
        );
        let dialog = crate::prompts::TabFileDialogHandler::new(tab_id, is_preview, prompts.clone(), self.out_tx.clone());
        let find = crate::find::TabFindHandler::new(
            tab_id, self.out_tx.clone(), Arc::new(crate::find::FindState::default()),
        );
        let ext_menus = (!isolated && !is_popup && preview_grant.is_none())
            .then(|| self.extensions.as_ref().map(|e| e.context_menu_catalog()))
            .flatten();
        let context_menu = crate::menu::TabContextMenuHandler::new(
            tab_id, self.prompt_shared.clone(), prompts.clone(), file_roots.clone(),
            preview_grant.clone(), ext_menus, menu_state.clone(), self.out_tx.clone(),
        );
        let passkeys = Arc::new(crate::passkeys::TabPasskeyGate::new(tab_id, agent_driven));
        let ext_cw = is_allowed_ext_url.as_deref().is_some_and(|id| self.ext_clipboard_write_ids.lock().unwrap().contains(id));
        #[cfg(target_os = "linux")]
        let host_clipboard = crate::linux_gpu::uses_host_clipboard();
        #[cfg(not(target_os = "linux"))]
        let host_clipboard = false;
        let native_host_clipboard = host_clipboard && !is_preview && !agent_driven;
        let clipboard_gate = Arc::new(crate::clipboard_gate::TabClipboardGate::new(
            is_popup, is_preview, agent_driven, ext_cw, host_clipboard, self.ext_clipboard_write_ids.clone(), first_load_url,
        ));
        let host_clipboard_writes =
            Arc::new(Mutex::new(crate::host_clipboard::TabHostClipboardState::default()));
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
            crate::tab_client::TabFrameHandler::new(
                tab_id,
                prompts.clone(),
                Some(notification_gate.clone()),
                self.events.clone(),
            ),
            prompts.clone(),
            Some(TabNativeBridge {
                tab_id,
                media_gate: media_gate.clone(),
                events: self.events.clone(),
                is_preview,
                host_clipboard: native_host_clipboard,
                context_ready: context_ready.clone(),
                snap: snap.clone(),
                passkeys: passkeys.clone(),
                notification_gate: notification_gate.clone(),
                clipboard_gate: clipboard_gate.clone(),
                host_clipboard_writes: host_clipboard_writes.clone(),
                selection: selection.clone(),
                permissions: self.permissions.clone(),
                scope_id,
                out_tx: self.out_tx.clone(),
            }),
        );

        let mut win_info = WindowInfo::default().set_as_windowless(Default::default());
        win_info.shared_texture_enabled = i32::from(shared_texture);
        win_info.external_begin_frame_enabled = 0;

        let browser_settings = crate::clipboard_gate::browser_settings(tab_id, BASE_COLOR, is_preview || agent_driven);

        // Hard fail-closed invariant: an isolated or preview tab must NEVER open without a
        // dedicated `CefRequestContext` (falling back to `None` would open it inside `Default`).
        if ((effective_context.is_isolated() || is_preview) && req_ctx.is_none()) || (req_ctx.is_none() && !self.default_locked) {
            self.abort_open_tab(tab_id, preview_grant.as_ref(), false);
            return;
        }

        // Tell ExtensionHost what kind of OSR target CEF is about to create synchronously.
        self.expect_ext_tab_target(isolated, is_preview, is_popup, is_allowed_ext_url.as_deref());

        let Some(browser) = cef::browser_host_create_browser_sync(
            Some(&win_info),
            Some(&mut client),
            Some(&CefString::from(initial_url.as_str())),
            Some(&browser_settings),
            crate::tab_client::browser_extra_info(agent_driven || is_preview, native_host_clipboard).as_mut(),
            req_ctx.as_mut(),
        ) else {
            if let Some(req_id) = ext_open_request_id
                && let Some((sid, rpc_id, _)) = self.pending_ext_opens.remove(&req_id)
                && let Some(ext) = &mut self.extensions
            {
                ext.fail_tab_create(&sid, rpc_id, "Could not create browser tab.");
            }
            self.abort_open_tab(tab_id, preview_grant.as_ref(), true);
            return;
        };
        let Some(host) = browser.host() else {
            self.abort_open_tab(tab_id, preview_grant.as_ref(), true);
            return;
        };
        // Initial visibility, FPS throttling, and GPU frame ring release are applied
        // uniformly via `self.on_tab_opened` right after insertion into `self.tabs`.

        let cdp_id_map = Arc::new(Mutex::new(HashMap::new()));
        let cdp_ledger = Arc::new(Mutex::new(crate::cdp_ledger::EngineCdpLedger::with_registered_exts(self.registered_ext_ids.clone())));
        let internal_picked = Arc::new(Mutex::new(Vec::new()));
        let pending_clears = Arc::new(Mutex::new(Vec::new()));
        let ext_deferred = is_popup || is_allowed_ext_url.is_some();
        let arm_now = agent_driven || is_preview || ext_deferred;
        // Only consume preserved hibernated download generations after browser creation succeeds.
        let prior_download_gens = self.hibernated_downloads.remove(&tab_id).unwrap_or_default();
        let had_awake = self.has_awake_tabs();
        self.tabs.insert(
            tab_id,
            ManagedTab {
                browser, host, file_roots, allowed_ext_ids, allow_extension_pages, isolated, is_popup,
                preview: preview_grant,
                preview_spec,
                view_state, snap, cdp_id_map, cdp_ledger, passkeys, media_gate, notification_gate,
                selection, clipboard_gate, host_clipboard_writes, input_guard, emulation_scale, internal_picked, pending_clears,
                prompts, menu: menu_state, download_gen, prior_download_gens, download_alive,
                context: effective_context, last_loading: false, generation: tab_generation,
                context_ready, deferred_initial, _cdp_reg: None, cdp_armed: false, held_buttons: 0,
                render_mode: lifecycle::TabRenderMode::AwakeBackground, awake,
                shown: focused,
                frames,
                cpu_shm,
                accel_watchdog: Default::default(),
                screen_info_sync: crate::frame_crop::ScreenInfoSync::Idle,
            },
        );
        // Normal human web tabs stay unarmed (zero `Runtime.enable`, `Target.setAutoAttach`, or
        // main-world JS shims) until DevTools/agent/inspector tools actually attach (#2430);
        // agent-driven, preview, and extension tabs arm immediately before first document load.
        if arm_now {
            self.ensure_tab_cdp_armed(tab_id, ext_deferred);
        }
        if let Some(dark) = self.dark
            && let Some(t) = self.tabs.get(&tab_id)
        {
            self.send_color_scheme(&t.host, dark);
        }
        self.on_tab_opened(tab_id, focused, is_popup);
        if !had_awake && self.has_awake_tabs() {
            self.cookies.flush_on_wake(&self.contexts);
        }
        if !isolated && !is_preview && !is_popup {
            self.notify_ext_tab_opened(tab_id, &initial_url, width_pt, height_pt, focused, ext_open_request_id, agent_driven);
        }
        if let Some(reason) = refused_reason {
            self.send_refused(tab_id, reason);
        }
        if let Some(refused_url) = refused_inherited_url {
            let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused { tab_id, url: Some(refused_url) });
        }
    }

    pub(super) fn is_tab_cdp_armed(&self, tab_id: u64) -> bool {
        self.tabs.get(&tab_id).is_some_and(|t| t.cdp_armed)
    }

    /// Attaches `TabCdpObserver` without enabling `Runtime`, `Target.setAutoAttach`, or injecting
    /// main-world JS shims (used for lightweight operations such as `SiteCookies`, `ClearSite`,
    /// and isolated-world Copy Image / Copy Selection).
    pub(super) fn ensure_tab_cdp_observer(&mut self, tab_id: u64) {
        let Some(t) = self.tabs.get_mut(&tab_id) else { return };
        if t._cdp_reg.is_some() {
            return;
        }
        let mut observer = TabCdpObserver::new(
            tab_id,
            t.is_popup,
            t.isolated,
            t.preview.is_some(),
            t.preview.clone(),
            t.snap.clone(),
            t.cdp_id_map.clone(),
            t.internal_picked.clone(),
            t.pending_clears.clone(),
            t.cdp_ledger.clone(),
            t.passkeys.clone(),
            t.media_gate.clone(),
            t.clipboard_gate.clone(),
            t.host_clipboard_writes.clone(),
            t.allowed_ext_ids.clone(),
            t.context_ready.clone(),
            t.deferred_initial.clone(),
            self.prompt_shared.clone(),
            t.input_guard.clone(),
            t.emulation_scale.clone(),
            self.next_cdp_id.clone(),
            t.prompts.clone(),
            self.permissions.clone(),
            self.extensions.is_some(),
            self.events.clone(),
            self.out_tx.clone(),
        );
        t._cdp_reg = t.host.add_dev_tools_message_observer(Some(&mut observer));
    }

    /// Arms a tab's full CDP ledger and per-tab security gates on demand (idempotent).
    pub(super) fn ensure_tab_cdp_armed(&mut self, tab_id: u64, ext_deferred: bool) {
        if self.tabs.get(&tab_id).is_none_or(|t| t.cdp_armed) {
            return;
        }
        self.ensure_tab_cdp_observer(tab_id);
        let Some(t) = self.tabs.get_mut(&tab_id) else { return };
        // Extension tabs/popups use `arm_extension_tab` (`ExtensionDeferred`, #695-B1) so gates
        // keep `Page`/`Runtime` while `Target.setAutoAttach` waits for any web commit.
        let mut arm = if ext_deferred {
            t.cdp_ledger.lock().unwrap().arm_extension_tab()
        } else {
            t.cdp_ledger.lock().unwrap().arm()
        };
        arm.extend(t.passkeys.attach_messages(None));
        arm.extend(t.media_gate.attach_messages(None));
        let clipboard_msgs = t.clipboard_gate.attach_messages(None);
        let agent_driven = t.prompts.agent_driven.load(Ordering::Acquire);
        if agent_driven || t.preview.is_some() {
            arm.push(t.passkeys.file_chooser_intercept_msg(true, None));
        }
        if !t.passkeys.native() || agent_driven {
            arm.extend(t.passkeys.enforce_messages());
        }
        let observer_ok = t._cdp_reg.is_some();
        for raw in arm {
            let _ = t.host.send_dev_tools_message(Some(raw.as_bytes()));
        }
        let mut clipboard_send_ok = !clipboard_msgs.is_empty();
        for raw in clipboard_msgs {
            if t.host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
                clipboard_send_ok = false;
            }
        }
        t.cdp_armed = true;
        if !observer_ok || !clipboard_send_ok {
            t.clipboard_gate.mark_script_reg_settled();
            crate::cdp_ledger::dispatch_ready_first_load(
                tab_id,
                Some(&t.browser),
                &t.clipboard_gate,
                &t.prompts,
                &t.deferred_initial,
                &t.snap,
                &self.out_tx,
                &self.events,
            );
        }
    }

    /// Attaches the observer or arms full CDP strictly on demand before dispatching `msg`,
    /// keeping normal human browsing free of always-on `Runtime.enable`, `Target.setAutoAttach`,
    /// and main-world JS shims (#2430).
    pub(super) fn prepare_cdp_for_msg(&mut self, msg: &crate::wire::HostMsg) {
        use crate::wire::{ContextMenuCommand, HostMsg as M};
        match msg {
            M::TypedCdpCall { tab_id, .. }
            | M::NavigatePreview { tab_id, .. }
            | M::CdpCall { tab_id, .. }
            | M::UploadFiles { tab_id, .. }
            | M::DropFiles { tab_id, .. }
            | M::SetInspect { tab_id, enabled: true }
            | M::HighlightNode { tab_id, backend_node_id: Some(_) } => {
                self.ensure_tab_cdp_armed(*tab_id, false);
            }
            M::SetAgentDriven { tab_id, agent_driven: true } => {
                if let Some(t) = self.tabs.get(tab_id)
                    && !t.cdp_armed
                {
                    let _ = t.clipboard_gate.set_blocked_messages(true);
                }
                self.ensure_tab_cdp_armed(*tab_id, false);
            }
            M::SiteCookies { tab_id, .. }
            | M::ClearSite { tab_id, .. }
            | M::ContextMenuAction {
                tab_id,
                action: Some(ContextMenuCommand::CopyImage),
                ..
            } => {
                self.ensure_tab_cdp_observer(*tab_id);
            }
            _ => {}
        }
    }
}
