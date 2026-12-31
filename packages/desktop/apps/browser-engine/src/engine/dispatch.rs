//! Host-to-engine message dispatch for `EngineManager`.

use std::sync::atomic::Ordering;

use cef::{CefString, ImplBrowser, ImplBrowserHost, MouseButtonType, MouseEvent, sys};

use super::{EngineManager, emulation};
use crate::handlers::{cef_mods, event_flag};
use crate::keys::send_key;
use crate::wire::{EngineMsg, HostMsg, PointerBtn};
use crate::with_synthetic_current_event;

fn mouse_event(x: f32, y: f32, mods: u8, held_buttons: u32) -> MouseEvent {
    MouseEvent {
        x: x.round() as i32,
        y: y.round() as i32,
        modifiers: cef_mods(mods) | held_buttons,
    }
}

impl EngineManager {
    pub(super) fn handle_msg(&mut self, msg: HostMsg) -> bool {
        match msg {
            HostMsg::Hello { mach_service, prompts, extensions, download_save, tab_lifecycle, software_frames, cpu_shm_version, .. } => {
                self.handle_hello(mach_service, prompts, extensions, download_save, tab_lifecycle, software_frames, cpu_shm_version);
            }
            HostMsg::OpenTab {
                tab_id, url, width_pt, height_pt, scale, focused, file_roots: _,
                context, preview, agent_driven, isolated, allow_extension_pages, is_popup, ext_open_request_id,
            } => {
                // Raw `file://` is banned unconditionally engine-wide; local workspace previews use
                // isolated `oc-preview://` grants instead of `file_roots`.
                self.open_tab(
                    tab_id, &url, width_pt, height_pt, scale, focused, Vec::new(),
                    context, preview, agent_driven, isolated, allow_extension_pages, is_popup, ext_open_request_id,
                );
            }
            HostMsg::ClickExtension { ext_id } => self.cmd_click_extension(&ext_id),
            HostMsg::ListExtensions { request_id } => self.cmd_list_extensions(request_id),
            HostMsg::UninstallExtension { ext_id } => self.cmd_uninstall_extension(&ext_id),
            HostMsg::ReloadExtension { ext_id } => self.cmd_reload_extension(&ext_id),
            HostMsg::CancelExtensionOpenTab { request_id } => self.cmd_cancel_extension_open_tab(request_id),
            HostMsg::ExtensionMetrics { request_id } => self.cmd_extension_metrics(request_id),
            HostMsg::SetTabPolicy { tab_id, file_roots: _ } => {
                if let Some(t) = self.tabs.get(&tab_id) { t.file_roots.lock().unwrap().clear(); }
            }
            HostMsg::CloseTab { tab_id } => self.close_managed_tab(tab_id),
            HostMsg::FocusTab { tab_id } => self.handle_focus_tab(tab_id),
            HostMsg::SetVisibleTabs { tab_ids } => self.handle_set_visible_tabs(tab_ids),
            HostMsg::SetTabUnthrottled { tab_id, active } => self.handle_set_tab_unthrottled(tab_id, active),
            HostMsg::FreezeTab { tab_id, frozen } => self.handle_freeze_tab(tab_id, frozen),
            HostMsg::HibernateTab { tab_id } => self.handle_hibernate_tab(tab_id),
            HostMsg::DropHiddenFrame { tab_id } => self.handle_drop_hidden_frame(tab_id),
            HostMsg::Navigate { tab_id, url } => self.handle_navigate(tab_id, url),
            HostMsg::NavigatePreview { tab_id, request_id, spec } => {
                self.ensure_tab_unfrozen(tab_id);
                self.set_user_reclaimed(tab_id, false);
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.agent_command(false);
                    let not_ready = self.tab_not_ready(tab_id);
                    crate::cdp_ledger::handle_navigate_preview(
                        tab_id, request_id, not_ready, t, &self.next_cdp_id, &self.out_tx, &spec,
                    );
                }
            }
            HostMsg::Back { tab_id } => self.handle_history_nav(tab_id, -1),
            HostMsg::Forward { tab_id } => self.handle_history_nav(tab_id, 1),
            HostMsg::Reload { tab_id, ignore_cache } => self.handle_reload(tab_id, ignore_cache),
            HostMsg::Stop { tab_id } => {
                self.cancel_tab_sign_in_gate(tab_id, true);
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.browser.stop_load();
                    t.prompts.clear_auth_on_nav(tab_id, &self.out_tx);
                }
            }
            HostMsg::SetZoom { tab_id, factor } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    let level = factor.max(0.25).ln() / 1.2f64.ln();
                    t.host.set_zoom_level(level);
                    let mut s = t.snap.lock().unwrap();
                    s.zoom = factor;
                    let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                }
            }
            HostMsg::SetAudioMuted { tab_id, muted } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.host.set_audio_muted(i32::from(muted));
                    let mut s = t.snap.lock().unwrap();
                    s.muted = t.host.is_audio_muted() != 0;
                    let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                }
            }
            // The pages' `prefers-color-scheme` follows the app's scheme, not the system's: the
            // context's Chrome colour scheme doesn't reach windowless pages, DevTools emulation does.
            HostMsg::SetColorScheme { dark } => {
                self.dark = Some(dark);
                for t in self.tabs.values() { self.send_color_scheme(&t.host, dark); }
            }
            HostMsg::SetFrameRate { tab_id, fps } => self.set_frame_rate(tab_id, fps),
            HostMsg::Emulate { tab_id, device, scale } => {
                if let Some(t) = self.tabs.get(&tab_id)
                    && self.contexts.is_tab_ready(tab_id)
                {
                    let applied = if device.is_some() && scale.is_finite() { scale.clamp(0.25, 4.0) } else { 1.0 };
                    t.emulation_scale.store(applied.to_bits(), Ordering::Release);
                    emulation::apply(device.as_ref(), scale, |method, params| self.send_internal_cdp(&t.host, method, params));
                }
            }
            HostMsg::Resize { tab_id, width_pt, height_pt, scale } => {
                self.handle_resize_tab(tab_id, width_pt, height_pt, scale);
            }
            HostMsg::MouseMove { tab_id, x, y, mods, leave } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    let ev = mouse_event(x, y, mods, t.held_buttons);
                    with_synthetic_current_event(|| {
                        t.host.send_mouse_move_event(Some(&ev), i32::from(leave));
                    });
                }
            }
            HostMsg::MouseButton { tab_id, x, y, button, up, clicks, mods } => {
                // The person's press takes the tab back before the click reaches the page, so a
                // file picker this click opens is theirs (official `policy.ts:121-125`).
                if !up {
                    if let Some(prev) = self.focused_tab.replace(tab_id)
                        && prev != tab_id
                        && let Some(old) = self.tabs.get(&prev)
                    {
                        old.clipboard_gate.set_focused(false);
                    }
                    self.set_user_reclaimed(tab_id, true);
                }
                if let Some(t) = self.tabs.get_mut(&tab_id) {
                    let (btn, flag): (MouseButtonType, u32) = match button {
                        PointerBtn::Secondary => (
                            sys::cef_mouse_button_type_t::MBT_RIGHT.into(),
                            event_flag(sys::cef_event_flags_t::EVENTFLAG_RIGHT_MOUSE_BUTTON),
                        ),
                        PointerBtn::Middle => (
                            sys::cef_mouse_button_type_t::MBT_MIDDLE.into(),
                            event_flag(sys::cef_event_flags_t::EVENTFLAG_MIDDLE_MOUSE_BUTTON),
                        ),
                        PointerBtn::Primary => (
                            sys::cef_mouse_button_type_t::MBT_LEFT.into(),
                            event_flag(sys::cef_event_flags_t::EVENTFLAG_LEFT_MOUSE_BUTTON),
                        ),
                    };
                    if up {
                        t.held_buttons &= !flag;
                    } else {
                        t.held_buttons |= flag;
                        t.set_focus(true);
                        t.prompts.popup_credit.store(true, Ordering::Release);
                        t.prompts.menu_suppressed.store(false, Ordering::Release);
                    }
                    let ev = mouse_event(x, y, mods, t.held_buttons);
                    with_synthetic_current_event(|| {
                        t.host.send_mouse_click_event(Some(&ev), btn, i32::from(up), clicks as i32);
                    });
                }
            }
            HostMsg::Wheel { tab_id, x, y, dx, dy, mods } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    let ev = mouse_event(x, y, mods, t.held_buttons);
                    let (dx, dy) = crate::handlers::wheel_delta(dx, dy);
                    with_synthetic_current_event(|| {
                        t.host.send_mouse_wheel_event(Some(&ev), dx.round() as i32, dy.round() as i32);
                    });
                }
            }
            HostMsg::Key { tab_id, down, text, named, mods } => {
                if down { self.set_user_reclaimed(tab_id, true); }
                if let Some(t) = self.tabs.get(&tab_id) {
                    if down {
                        t.prompts.popup_credit.store(true, Ordering::Release);
                        t.prompts.menu_suppressed.store(false, Ordering::Release);
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(params) = crate::keys::mac_edit_key(down, text.as_deref(), named.as_deref(), mods) {
                        self.send_internal_cdp(&t.host, "Input.dispatchKeyEvent", params);
                        return true;
                    }
                    send_key(&t.host, down, text.as_deref(), named.as_deref(), cef_mods(mods));
                }
            }
            HostMsg::EditCmd { tab_id, cmd } => if let Some(t) = self.tabs.get(&tab_id) { crate::menu_extras::run_edit_cmd(t, &cmd); }
            HostMsg::CopySelection { tab_id, cut } => if let Some(t) = self.tabs.get(&tab_id) { crate::selection::start_copy_selection(tab_id, t, cut, &self.out_tx); }
            HostMsg::ConfirmCut { tab_id, token } => if let Some(t) = self.tabs.get(&tab_id) { crate::selection::confirm_cut(tab_id, t, token, &self.out_tx); }
            HostMsg::ConfirmClipboardWrite { tab_id, token, ok } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    crate::host_clipboard::confirm_write(&t.browser, &t.host_clipboard_writes, token, ok);
                }
            }
            HostMsg::PasteText { tab_id, text } => if let Some(t) = self.tabs.get(&tab_id) { crate::menu_extras::paste_host_text(t, &text); }
            HostMsg::Ime { tab_id, commit, preedit } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    if let Some(c) = commit {
                        t.host.ime_commit_text(Some(&CefString::from(c.as_str())), Some(&crate::menu_extras::INVALID_CEF_RANGE), 0);
                    } else if let Some(p) = preedit {
                        if p.is_empty() {
                            t.host.ime_cancel_composition();
                        } else {
                            let end = u32::try_from(p.encode_utf16().count()).unwrap_or(u32::MAX);
                            let sel = cef::Range { from: end, to: end };
                            t.host.ime_set_composition(
                                Some(&CefString::from(p.as_str())),
                                None,
                                Some(&crate::menu_extras::INVALID_CEF_RANGE),
                                Some(&sel),
                            );
                        }
                    }
                }
            }
            HostMsg::SetInspect { tab_id, enabled } => {
                if enabled || self.is_tab_cdp_armed(tab_id) {
                    self.handle_set_inspect(tab_id, enabled);
                } else {
                    let _ = self.out_tx.send(EngineMsg::InspectState { tab_id, active: false, picked: None });
                }
            }
            HostMsg::HighlightNode { tab_id, backend_node_id } => {
                if backend_node_id.is_some() || self.is_tab_cdp_armed(tab_id) {
                    self.handle_highlight_node(tab_id, backend_node_id);
                }
            }
            HostMsg::CdpCall { tab_id, request_id, method, params, session_id } => {
                self.ensure_tab_unfrozen(tab_id);
                self.set_user_reclaimed(tab_id, false);
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.agent_command(method.starts_with("Input."));
                }
                self.handle_cdp_call(tab_id, request_id, method, params, session_id);
            }
            HostMsg::SiteCookies { tab_id, request_id } => {
                self.ensure_tab_unfrozen(tab_id);
                if let Some(t) = self.tabs.get(&tab_id) {
                    let not_ready = self.tab_not_ready(tab_id);
                    crate::cdp_ledger::handle_site_cookies(tab_id, request_id, not_ready, t, &self.next_cdp_id, &self.out_tx);
                }
            }
            HostMsg::ClearSite { tab_id, request_id } => {
                self.ensure_tab_unfrozen(tab_id);
                self.handle_clear_site(tab_id, request_id);
            }
            #[cfg(target_os = "linux")]
            HostMsg::FrameRead { tab_id, pool, frame_id, accepted } => {
                if let Some(ring) = self.tabs.get(&tab_id).and_then(|t| t.frames.as_ref()) {
                    let effects = ring.lock().unwrap().step(crate::dmabuf_frames::Event::Read {
                        pool,
                        frame_id,
                        accepted,
                    });
                    self.run_frames(tab_id, effects);
                }
            }
            #[cfg(target_os = "macos")]
            HostMsg::FrameRead { tab_id, pool, frame_id, accepted } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    if accepted {
                        crate::handlers::note_macos_tab_accepted_frame(tab_id);
                    }
                    if pool != 0 {
                        let awake_scale = t.render_mode.is_awake().then(|| {
                            t.view_state.lock().unwrap_or_else(|e| e.into_inner()).scale
                        });
                        crate::mac_popup::on_frame_read(
                            tab_id,
                            &t.browser,
                            &t.frames,
                            &self.mach_port,
                            pool,
                            frame_id,
                            awake_scale,
                        );
                    }
                }
            }
            #[cfg(target_os = "linux")]
            HostMsg::DmabufFailed { reason } => self.frames_failed(crate::dmabuf_frames::Failure::Share(format!("the app: {reason}"))),
            #[cfg(target_os = "macos")]
            HostMsg::DmabufFailed { .. } => {}
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            HostMsg::FrameRead { .. } | HostMsg::DmabufFailed { .. } => {}
            HostMsg::CpuShmGrant { .. } => {}
            HostMsg::CpuShmDeny { tab_id, request_id, .. } => {
                self.handle_cpu_shm_deny(tab_id, request_id);
            }
            HostMsg::CpuShmAck { tab_id, generation, slot, seq, accepted, need_keyframe } => {
                self.handle_cpu_shm_ack(tab_id, generation, slot, seq, accepted, need_keyframe);
            }
            HostMsg::CpuShmReset { tab_id, generation } => {
                self.handle_cpu_shm_reset(tab_id, generation);
            }
            HostMsg::AnswerDialog { tab_id, id, accept, text } => {
                if let Some(t) = self.tabs.get(&tab_id) { t.prompts.answer_dialog(id, accept, &text); }
            }
            HostMsg::AnswerPermission { tab_id, id, allow, dismiss, persist } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    let ctx_scope = crate::permissions::context_scope_id(&t.context, tab_id);
                    let ctx = t.host.request_context().or_else(|| {
                        t.context.is_default().then(cef::request_context_get_global_context).flatten()
                    });
                    t.prompts.answer_permission(
                        tab_id, id, allow, dismiss, persist, ctx_scope.as_deref(), ctx.as_ref(), &self.permissions,
                    );
                    for raw in t.prompts.take_gate_answers() {
                        t.host.send_dev_tools_message(Some(raw.as_bytes()));
                    }
                    if allow && ctx_scope.is_none() {
                        self.flush_bfcache_for_default_tabs();
                    }
                }
            }
            HostMsg::ResetPermission { origin, kind } => {
                self.permissions.reset_profile_permission(&origin, kind);
                // No unused media-gate Allow outlives a change to the site's permissions.
                self.tabs.values().for_each(|t| t.prompts.clear_media_gate_allows());
            }
            HostMsg::SyncSitePermissions { entries } => {
                self.permissions.sync_profile_permissions(&entries);
                self.tabs.values().for_each(|t| t.prompts.clear_media_gate_allows());
                if entries.iter().any(|e| e.allow) {
                    self.flush_bfcache_for_default_tabs();
                }
            }
            HostMsg::AnswerAuth { tab_id, id, username, password } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.answer_auth(id, username.as_deref(), password.as_deref());
                }
            }
            HostMsg::AnswerDownloadSave { tab_id, id, path } => {
                let ready = self.tabs.contains_key(&tab_id) && self.contexts.is_tab_ready(tab_id);
                // A tab whose first navigation became this download has nothing to show once the
                // download has its place or was cancelled (official `chromium.ts:1076-1083`); the app
                // closes it if a page opened it (`closesUnshown`, `window-open.ts`).
                if self.downloads.answer_save(tab_id, id, path.as_deref(), ready)
                    && let Some(t) = self.tabs.get(&tab_id)
                    && !t.is_popup
                    && t.snap.lock().unwrap().document == 0
                    && t.browser.can_go_back() == 0
                    && !t.prompts.agent_owns_dialogs()
                {
                    let _ = self.out_tx.send(EngineMsg::DownloadOnlyTab { tab_id });
                }
            }
            HostMsg::SetAgentDriven { tab_id, agent_driven } => {
                if agent_driven || self.is_tab_cdp_armed(tab_id) {
                    self.handle_set_agent_driven(tab_id, agent_driven);
                } else if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.agent_driven.store(false, Ordering::Release);
                    t.prompts.user_reclaimed.store(false, Ordering::Release);
                    t.snap.lock().unwrap().agent_driven = false;
                    if let Some(ext) = &mut self.extensions {
                        ext.set_tab_agent_driven(tab_id, false);
                    }
                }
            }
            HostMsg::TypedCdpCall { tab_id, request_id, method, params, session_id, frame_id } => {
                self.ensure_tab_unfrozen(tab_id);
                self.set_user_reclaimed(tab_id, false);
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.agent_command(method.starts_with("Input."));
                    let not_ready = self.tab_not_ready(tab_id);
                    crate::cdp_ledger::handle_typed_cdp_call(
                        tab_id, request_id, not_ready, t, &self.prompt_shared, &self.permissions, &self.next_cdp_id,
                        &self.out_tx, self.extensions.is_some(), method, params, session_id, frame_id,
                    );
                }
            }
            HostMsg::UploadFiles { tab_id, request_id, backend_node_id, files, session_id, frame_id } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.agent_command(false);
                    let not_ready = self.tab_not_ready(tab_id);
                    crate::agent::handle_upload_files(
                        t, &self.permissions, &self.profile_dir, tab_id, request_id, not_ready,
                        backend_node_id, &files, session_id, frame_id, &self.next_cdp_id, &self.out_tx,
                    );
                }
            }
            HostMsg::DropFiles { tab_id, request_id, x, y, files } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.agent_input();
                    let not_ready = self.tab_not_ready(tab_id).or_else(|| self.whole_tab_granted(t));
                    crate::agent::handle_drop_files(
                        t, &self.permissions, &self.profile_dir, tab_id, request_id, not_ready,
                        x, y, &files, &self.next_cdp_id, &self.out_tx,
                    );
                }
            }
            HostMsg::ClearSiteCache { tab_id, request_id } => self.handle_clear_site_cache(tab_id, request_id),
            HostMsg::Find { tab_id, query, forward, match_case, find_next, user_initiated } => {
                self.handle_find(tab_id, &query, forward, match_case, find_next, user_initiated);
            }
            HostMsg::StopFind { tab_id, clear_selection } => {
                if let Some(t) = self.tabs.get(&tab_id) { t.host.stop_finding(i32::from(clear_selection)); }
            }
            HostMsg::ContextMenuAction { tab_id, id, action } => self.handle_context_menu_action(tab_id, id, action),
            HostMsg::SetPartitionProxy { server_id, proxy } => self.handle_set_partition_proxy(&server_id, proxy),
            HostMsg::DropContext { context } => {
                let live_tabs = self.contexts.tabs_for_context(&context);
                for tid in live_tabs { self.close_managed_tab(tid); }
                if let crate::wire::ContextKind::RemoteServer { server_id, .. } = &context {
                    self.cookies.on_partition_dropped(server_id);
                }
                self.contexts.drop_context(&context);
            }
            msg @ (HostMsg::ProfileCookiesList { .. }
            | HostMsg::ProfileCookiesSet { .. }
            | HostMsg::ProfileCookieDelete { .. }
            | HostMsg::ProfileProbeCookies { .. }
            | HostMsg::ClearProfileData { .. }
            | HostMsg::SetShareSignIns { .. }
            | HostMsg::SyncRemoteCookies { .. }) => self.handle_profile_cookies(msg),
            HostMsg::PreviewResponseHead { req_id, ok, status, mime, content_length, content_range } => {
                self.previews.deliver_head(req_id, ok, status, &mime, content_length, content_range);
            }
            HostMsg::PreviewResponseChunk { req_id, data_b64 } => self.previews.deliver_chunk(req_id, &data_b64),
            HostMsg::PreviewResponseEnd { req_id, ok } => self.previews.deliver_end(req_id, ok),
            HostMsg::ExtensionNotificationEvent { ext_id, notif_id, clicked, by_user } => {
                self.notification_event(&ext_id, &notif_id, clicked, by_user);
            }
            HostMsg::SetNotificationsEnabled { enabled } => {
                if let Some(ext) = &mut self.extensions { ext.set_notifications_enabled(enabled); }
            }
            HostMsg::Shutdown => {
                self.permissions.shutdown();
                crate::input_fps::clear_all();
                let drained: Vec<_> = self.tabs.drain().collect();
                for (tab_id, mut t) in drained {
                    self.teardown_tab_handles(tab_id, &mut t, false);
                }
                self.downloads.close_all();
                self.previews.cancel_all_proxies();
                self.contexts.release_all();
                return false;
            }
        }
        true
    }
}
