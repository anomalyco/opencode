//! Applies one engine message and records which host or UI state changed.

use std::sync::PoisonError;

use super::super::{BrowserHost, CdpEvent, MAX_QUEUED_CDP_EVENTS, MAX_TAB_FILES};
use super::PollFlags;
use crate::machine::{EngineCaps, EngineEffect, EngineEvent};
use crate::protocol::{EngineMsg, HostMsg};

impl BrowserHost {
    pub(super) fn dispatch_engine_msg(&mut self, engine_gen: u64, msg: EngineMsg, flags: &mut PollFlags) {
        let mut changed = false;
        let mut mutated = true;
        match msg {
            EngineMsg::Ready {
                downloads,
                policy,
                prompts,
                popups,
                find,
                context_menu,
                partitions,
                remote_proxy,
                agent_tools,
                preview,
                extensions,
                permission_sync,
                frame_authority,
                cookies,
                agent_files,
                passkeys,
                trace_isolation,
                menu_extras,
                tab_lifecycle,
                tab_hibernation,
                host_clipboard,
                x11_clipboard,
                retain_hidden_frame,
                os_sandbox,
                software_frames,
                ..
            } => {
                if !matches!(
                    self.lock_shared().step(EngineEvent::Ready),
                    EngineEffect::ReadyApplied
                ) {
                    return;
                }
                // A respawn that got here worked: its next crash may spawn one too.
                #[cfg(feature = "engine")]
                self.fault_recovery.ready();
                #[cfg(feature = "engine")]
                if self.prefers_software_frames() && !software_frames && !self.software_restart_done {
                    self.restart_engine_for_software_frames(flags);
                    return;
                }
                self.caps = EngineCaps::Known {
                    downloads, policy, prompts, popups, find, context_menu,
                    partitions, remote_proxy, agent_tools, preview, extensions,
                    permission_sync, frame_authority, cookies, agent_files, passkeys, trace_isolation,
                    menu_extras, tab_lifecycle, tab_hibernation, host_clipboard, x11_clipboard,
                    retain_hidden_frame, os_sandbox, software_frames,
                };
                self.sync_site_permissions();
                if cookies && self.share_sign_ins {
                    self.send(HostMsg::SetShareSignIns { enabled: true });
                }
                self.on_extensions_ready(extensions);
                // A new engine starts with an empty downloads folder and numbers its files
                // from 1 again: the last one's files are gone. Held prompts replay if live.
                self.download_save_requests.clear();
                self.retained_hidden.clear();
                self.clear_all_ime_rects();
                let now = rune::time::Instant::now();
                for t in &mut self.tabs {
                    t.files.clear();
                    t.prompts.reset_for_engine();
                    t.scroll_cursor = Default::default();
                    t.find.step(crate::find::FindEvent::DocumentChanged);
                    let awake = self.visible_tabs.contains(&t.id) || self.unthrottled_tabs.contains(&t.id);
                    if !awake {
                        t.surface.clear();
                    }
                    crate::residency::step(
                        &mut t.residency,
                        crate::residency::ResidencyEvent::EngineReset {
                            has_engine_tab: t.has_engine_tab,
                            awake,
                            now,
                        },
                    );
                }
                if !self.tabs.is_empty() {
                    self.bump_tabs_seq();
                }
                rune::marks::mark("browser.engine.ready");
                // Before any page loads, so the first draws in the app's scheme.
                match self.color_scheme.load(std::sync::atomic::Ordering::Relaxed) {
                    0 => {}
                    s => self.send(HostMsg::SetColorScheme { dark: s == 2 }),
                }
                let fps = self.display_fps.load(std::sync::atomic::Ordering::Relaxed);
                if fps != 0 {
                    self.send_display_fps(fps);
                }

                // Tabs opened before it: their size and device emulation again
                // (a reconnect forgets them; `notes/for-dax.md` §0).
                let tabs_to_sync: Vec<_> = self
                    .tabs
                    .iter_mut()
                    .filter(|t| t.has_engine_tab && !self.pending_opens.iter().any(|(id, _)| *id == t.id))
                    .map(|t| {
                        t.sent_resize = None;
                        (t.id, t.zoom, t.device_emulation(), t.prompts.agent_driven)
                    })
                    .collect();
                for (tab_id, zoom, emulate, agent_driven) in tabs_to_sync {
                    self.send_tab_zoom_and_emulation(tab_id, zoom, emulate);
                    if agent_driven {
                        self.send(HostMsg::SetAgentDriven { tab_id, agent_driven: true });
                    }
                }
                if partitions && remote_proxy {
                    let proxies: Vec<_> = self
                        .remote_proxies
                        .iter()
                        .map(|(id, cfg)| (id.clone(), cfg.clone()))
                        .collect();
                    for (server_id, cfg) in proxies {
                        self.send(HostMsg::SetPartitionProxy {
                            server_id,
                            proxy: Some(cfg),
                        });
                    }
                }
                self.flush_pending_opens();
                if tab_lifecycle {
                    self.send(HostMsg::SetVisibleTabs { tab_ids: self.visible_tabs.clone() });
                    let active_holds: Vec<u64> = self
                        .unthrottled_tabs
                        .iter()
                        .copied()
                        .filter(|id| self.tabs.iter().any(|t| t.id == *id))
                        .collect();
                    for tab_id in active_holds {
                        self.send(HostMsg::SetTabUnthrottled { tab_id, active: true });
                    }
                }
                changed = true;
            }
            EngineMsg::Refused { tab_id, reason } => {
                if let Some(t) = self.tab_mut(tab_id) {
                    if !t.engine_confirmed
                        && matches!(
                            reason.as_str(),
                            "browser.proxy.required"
                                | "browser.proxy.invalid"
                                | "browser.context.invalid"
                                | "browser.context.unavailable"
                        )
                    {
                        t.has_engine_tab = false;
                        crate::residency::step(
                            &mut t.residency,
                            crate::residency::ResidencyEvent::WakeFailed {
                                now: rune::time::Instant::now(),
                            },
                        );
                    }
                    t.fail_refusal(reason);
                    changed = true;
                }
                if changed {
                    self.bump_tabs_seq();
                }
                self.sync_has_tabs();
            }
            EngineMsg::ControlledPermissionRefused { tab_id, url } => {
                if let Some(t) = self.tab_mut(tab_id) {
                    t.fail_refusal("browser.controlled.inherited_permission");
                    if t.prompts.agent_driven {
                        t.prompts.set_blocked_guard_notice(
                            crate::prompts::BlockedGuardReason::InheritedPermission { url },
                            rune::time::Instant::now(),
                        );
                    }
                    changed = true;
                }
                if changed {
                    self.bump_tabs_seq();
                }
            }
            EngineMsg::TabList { tabs } => {
                for snap in tabs {
                    self.upsert_tab(snap);
                }
                if self.focused_tab.is_none() {
                    self.focused_tab = self.tabs.last().map(|t| t.id);
                }
                changed = true;
            }
            EngineMsg::TabUpdate { tab } => {
                changed |= self.upsert_tab(tab);
            }
            EngineMsg::TabClosed { tab_id } => {
                if self.close_popup_if_tab(tab_id) {
                    flags.0 |= Self::POLL_UI_CHANGED;
                    flags.0 |= Self::POLL_HOST_MUTATED;
                    return;
                }
                if let Some(pending) = self.reopening_tabs.get_mut(&tab_id) {
                    if *pending <= 1 {
                        self.reopening_tabs.remove(&tab_id);
                    } else {
                        *pending -= 1;
                    }
                    flags.0 |= Self::POLL_HOST_MUTATED;
                    return;
                }
                self.pending_opens.retain(|(id, _)| *id != tab_id);
                self.download_save_requests.retain(|r| r.tab_id != tab_id);
                self.detach_tab_tracking(tab_id);
                self.clear_tab_ime(tab_id);
                let fatal_close = if let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) {
                    let removed = self.tabs.remove(pos);
                    self.bump_tabs_seq();
                    super::super::release_claimed_tab_id(tab_id);
                    removed.surface.clear();
                    self.surfaces.lock().unwrap_or_else(PoisonError::into_inner).remove(&tab_id);
                    self.extensions.filter_gate.cancel_tab(tab_id);
                    if self.focused_tab == Some(tab_id) {
                        self.focused_tab = self.tabs.last().map(|t| t.id);
                    }
                    changed = true;
                    matches!(
                        removed.refusal.as_deref(),
                        Some("browser.proxy.invalid" | "browser.context.unavailable")
                    )
                } else {
                    false
                };
                self.sync_has_tabs();
                self.closed_tabs.push((tab_id, fatal_close));
            }
            EngineMsg::InspectState { tab_id, active, picked } => {
                let mut tab_changed = false;
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id)
                    && t.inspecting != active
                {
                    t.inspecting = active;
                    tab_changed = true;
                }
                if tab_changed {
                    self.bump_tabs_seq();
                }
                if let Some(el) = picked {
                    self.picked.push(el);
                }
                changed = true;
            }
            EngineMsg::CdpResponse { request_id, ok, result, .. } => {
                mutated = false;
                if let Some(pos) = self.cancelled_cdp.iter().position(|&id| id == request_id) {
                    self.cancelled_cdp.remove(pos);
                    return;
                }
                while self.cdp_responses.len() >= 512 {
                    if self.cdp_response_order.is_empty() {
                        break;
                    }
                    let oldest = self.cdp_response_order.remove(0);
                    self.cdp_responses.remove(&oldest);
                }
                self.cdp_response_order.push(request_id);
                let res = if ok { Ok(result) } else { Err(result) };
                self.cdp_responses.insert(request_id, (self.cdp_barrier.enqueued, res));
                flags.0 |= Self::POLL_CDP_RESPONSES;
            }
            EngineMsg::Download { tab_id, mut file } => {
                file.name = crate::policy::sanitize_download_name(&file.name);
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    // Never expose human-tab downloads in `BrowserTab.files` (defense in depth
                    // for older engines before `DownloadSaveRequest`).
                    if !t.prompts.agent_driven {
                        return;
                    }
                    match t.files.iter().position(|f| f.id == file.id) {
                        Some(known) => t.files[known] = file,
                        // The engine keeps at most MAX_TAB_FILES a tab; the list holds those and
                        // one more place for the latest it refused, which the pane names.
                        None if t.files.len() <= MAX_TAB_FILES => t.files.push(file),
                        None => {
                            if let Some(last) = t.files.last_mut() {
                                *last = file;
                            }
                        }
                    }
                    changed = true;
                }
                if changed {
                    self.bump_tabs_seq();
                }
            }
            EngineMsg::DownloadSaveRequest { tab_id, id, name, mime, executable } => {
                let known = self.tabs.iter().any(|t| t.id == tab_id);
                if !known || self.download_save_requests.len() >= 16 {
                    self.send(HostMsg::AnswerDownloadSave { tab_id, id, path: None });
                } else {
                    let clean_mime = crate::policy::sanitize_download_mime(&mime);
                    let dangerous = executable || crate::policy::is_dangerous_download(&name, &clean_mime);
                    self.download_save_requests.push(crate::protocol::DownloadSaveRequest {
                        tab_id,
                        id,
                        name: crate::policy::sanitize_download_name(&name),
                        mime: clean_mime,
                        executable: dangerous,
                    });
                    changed = true;
                }
            }
            EngineMsg::Dialog { .. } | EngineMsg::DialogsReset { .. }
            | EngineMsg::PermissionRequest { .. } | EngineMsg::PermissionDismissed { .. }
            | EngineMsg::AuthRequest { .. } | EngineMsg::AuthReset { .. } | EngineMsg::AuthAgentRequired { .. }
            | EngineMsg::PopupOpen { .. } | EngineMsg::PopupBlocked { .. }
            | EngineMsg::AppLinkBlocked { .. } | EngineMsg::PasskeyRefused { .. }
            | EngineMsg::FileChooserBlocked { .. } | EngineMsg::CopiedImage { .. } | EngineMsg::CopyImageFailed { .. }
            | EngineMsg::CopiedText { .. } | EngineMsg::DownloadOnlyTab { .. } => {
                changed |= self.handle_prompt_msg(msg);
            }
            EngineMsg::FindResult { tab_id, count, active_match, final_update } => {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    changed |= t.find.step(crate::find::FindEvent::Result {
                        active: active_match,
                        total: count,
                        final_update,
                    });
                }
                if changed {
                    self.bump_tabs_seq();
                }
            }
            EngineMsg::ContextMenu { tab_id, menu } => { self.push_context_menu(tab_id, menu); changed = true; }
            EngineMsg::PageDiagnostic { tab_id, level, event, fields } => { self.push_diagnostic(tab_id, level, event, fields); changed = true; }
            EngineMsg::ProfileCookies { request_id, cookies, error } => {
                self.profile_events.push(crate::cookies::ProfileEvent::CookiesListed {
                    request_id,
                    cookies,
                    error,
                });
                changed = true;
            }
            EngineMsg::ProfileCookiesImported {
                request_id,
                imported,
                failed,
                skipped_existing,
                aborted_nonempty,
                error,
            } => {
                self.profile_events.push(crate::cookies::ProfileEvent::CookiesImported {
                    request_id,
                    imported,
                    failed,
                    skipped_existing,
                    aborted_nonempty,
                    error,
                });
                changed = true;
            }
            EngineMsg::ProfileProbeReady { request_id, written, cache_dir } => {
                self.profile_events.push(crate::cookies::ProfileEvent::ProbeReady {
                    request_id,
                    written,
                    cache_dir,
                });
                changed = true;
            }
            EngineMsg::ProfileActionDone { request_id, ok } => {
                self.profile_events.push(crate::cookies::ProfileEvent::ActionDone {
                    request_id,
                    ok,
                });
                changed = true;
            }
            EngineMsg::PreviewFetch { req_id, tab_id, kind, path, method, range } => {
                let live = {
                    let s = self.lock_shared();
                    s.is_connected() && s.is_current(engine_gen)
                };
                if live {
                    self.preview_fetches.push(crate::preview::PreviewFetchRequest {
                        engine_gen,
                        req_id,
                        tab_id,
                        kind,
                        path,
                        method,
                        range,
                    });
                    changed = true;
                }
            }
            EngineMsg::PreviewCredit { req_id, bytes, cancel } => {
                mutated = false;
                self.preview_chunk_budget.on_credit(engine_gen, req_id, bytes as usize, cancel);
            }
            EngineMsg::PreviewDenied { tab_id } => {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.refusal = Some("browser.preview.restricted".into());
                    t.rejected = t.rejected.saturating_add(1);
                    changed = true;
                }
                if changed {
                    self.bump_tabs_seq();
                }
            }
            EngineMsg::ExtensionWakeTab { tab_id, focus, url, reload } => {
                if self.pending_ext_wakes.len() < 32 {
                    self.pending_ext_wakes.push(crate::residency::ExtensionWakeRequest {
                        tab_id,
                        focus,
                        url,
                        reload,
                    });
                }
                changed = true;
            }
            EngineMsg::CdpEvent { tab_id, method, params, session_id } => {
                mutated = false;
                if self.cdp_events.len() >= MAX_QUEUED_CDP_EVENTS
                    && self.cdp_events.pop_front().is_some()
                {
                    self.cdp_barrier.on_evict();
                }
                self.cdp_barrier.on_enqueue();
                self.cdp_events.push_back(CdpEvent { tab_id, method, params, session_id });
                flags.0 |= Self::POLL_CDP_EVENTS;
            }
            EngineMsg::ImeCursor { tab_id, x, y, width, height } => {
                changed |= self.set_surface_ime_rect(tab_id, x, y, width, height);
            }
            // The socket reader delivers frames directly to the tab's retained Rune surface.
            EngineMsg::SharedFrame { .. }
            | EngineMsg::CpuFrame { .. }
            | EngineMsg::CpuShmRequest { .. }
            | EngineMsg::CpuShmFrame { .. }
            | EngineMsg::CpuShmRelease { .. }
            | EngineMsg::DmabufPool { .. }
            | EngineMsg::DmabufFrame { .. } => {
                mutated = false;
            }
            other => {
                changed |= self.handle_extension_msg(other);
            }
        }
        if changed { flags.0 |= Self::POLL_UI_CHANGED; }
        if mutated { flags.0 |= Self::POLL_HOST_MUTATED; }
    }
}
