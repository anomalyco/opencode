//! Sidecar inbox polling and `EngineMsg` dispatch for [`BrowserHost`].

use std::sync::PoisonError;

use crate::installer::EngineStatus;
#[cfg(feature = "engine")]
use crate::machine::LiveStage;
use crate::machine::{EngineCaps, EngineEffect, EngineEvent, EnginePhase, SharedEngine};

fn shared_is_ready(s: &SharedEngine) -> bool {
    #[cfg(feature = "engine")]
    if matches!(s.phase, EnginePhase::Connected { stage: LiveStage::Ready, .. }) {
        return true;
    }
    matches!(
        s.phase,
        EnginePhase::Disconnected(EngineStatus::Ready)
            | EnginePhase::Captured { status: EngineStatus::Ready, .. }
    )
}

fn shared_status_eq(s: &SharedEngine, other: &EngineStatus) -> bool {
    match (&s.phase, other) {
        (EnginePhase::Disconnected(st) | EnginePhase::Captured { status: st, .. }, o) => st == o,
        #[cfg(feature = "engine")]
        (EnginePhase::Connected { stage: LiveStage::Ready, .. }, EngineStatus::Ready)
        | (
            EnginePhase::RetryFresh
            | EnginePhase::Connected { stage: LiveStage::Connecting, .. },
            EngineStatus::Connecting,
        ) => true,
        #[cfg(feature = "engine")]
        _ => s.status() == *other,
    }
}
use crate::protocol::{EngineMsg, HostMsg};

use super::{BrowserHost, BrowserTab, CdpEvent, MAX_QUEUED_CDP_EVENTS, MAX_TAB_FILES};

/// Bounded host-authoritative hidden-tab snapshot LRU (evictions emit `HostMsg::DropHiddenFrame`).
const MAX_RETAINED_HIDDEN_SURFACES: usize = 6;
/// Per-poll sidecar message slice caps when a waker is installed so bursts yield cleanly to render.
const MAX_MSGS_PER_POLL: usize = 64;
const POLL_SLICE_BUDGET: std::time::Duration = std::time::Duration::from_millis(4);

impl BrowserTab {
    /// Last viewport `(width_pt, height_pt, scale)` sent to the engine when not device-emulated.
    pub fn laid_viewport(&self) -> Option<(f32, f32, f32)> {
        self.sent_resize.filter(|_| self.device.is_none())
    }
}

impl BrowserHost {
    /// Processes incoming messages from the sidecar; returns `true` only when visible UI metadata changed.
    /// Whether poll would find nothing to do: no message, no download to connect for, the
    /// status as last polled. Reads only, so a caller that polls every frame writes nothing.
    pub fn quiet(&self) -> bool {
        if !self.held.borrow().is_empty() || !self.pending_opens.is_empty() {
            return false;
        }
        if let Ok(msg) = self.inbox_rx.try_recv() {
            self.held.borrow_mut().push_back(msg);
            return false;
        }
        let shared_quiet = {
            let s = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(feature = "engine")]
            let needs_fresh = s.needs_fresh_spawn();
            #[cfg(not(feature = "engine"))]
            let needs_fresh = false;
            !needs_fresh && shared_status_eq(&s, &self.last_polled_status)
        };
        shared_quiet
            && self
                .extensions
                .filter_gate
                .deadline()
                .is_none_or(|d| rune::time::Instant::now() < d)
    }

    /// Single-lock poll probe returning `(is_quiet, is_connected, is_ready)` using the caller's `now`.
    pub fn quiet_snapshot(&self, now: rune::time::Instant) -> (bool, bool, bool) {
        let mut has_mail = !self.held.borrow().is_empty() || !self.pending_opens.is_empty();
        if !has_mail && let Ok(msg) = self.inbox_rx.try_recv() {
            self.held.borrow_mut().push_back(msg);
            has_mail = true;
        }
        let (needs_fresh, status_same, connected, ready) = {
            let s = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(feature = "engine")]
            let needs_fresh = s.needs_fresh_spawn();
            #[cfg(not(feature = "engine"))]
            let needs_fresh = false;
            (needs_fresh, shared_status_eq(&s, &self.last_polled_status), s.is_connected(), shared_is_ready(&s))
        };
        let quiet = !has_mail
            && !needs_fresh
            && status_same
            && self.extensions.filter_gate.deadline().is_none_or(|d| now < d);
        (quiet, connected, ready)
    }

    /// Returns `(is_connected, is_ready)` under a single shared-engine lock.
    pub fn engine_state_flags(&self) -> (bool, bool) {
        let s = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        (s.is_connected(), shared_is_ready(&s))
    }

    /// Monotonic counter bumped on every shared-engine state machine step.
    pub fn status_seq(&self) -> u64 {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner).status_seq()
    }

    pub fn poll(&mut self) -> bool {
        let started = rune::time::Instant::now();
        let (flushed, _) = self.tick_extensions(started);
        let mut changed = flushed;
        self.flush_pending_opens();
        let mut mail = std::mem::take(&mut *self.held.borrow_mut());
        mail.extend(std::iter::from_fn(|| self.inbox_rx.try_recv().ok()));
        let has_waker = self.message_waker.is_some() || self.waker.is_some();
        let mut processed = 0usize;
        while let Some(msg) = mail.pop_front() {
            if has_waker && processed > 0 && (processed >= MAX_MSGS_PER_POLL || started.elapsed() >= POLL_SLICE_BUDGET) {
                mail.push_front(msg);
                break;
            }
            processed += 1;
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
                    ..
                } => {
                    if !matches!(
                        self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::Ready),
                        EngineEffect::ReadyApplied
                    ) {
                        continue;
                    }
                    self.caps = EngineCaps::Known {
                        downloads, policy, prompts, popups, find, context_menu,
                        partitions, remote_proxy, agent_tools, preview, extensions,
                        permission_sync, frame_authority, cookies, agent_files, passkeys, trace_isolation,
                        menu_extras, tab_lifecycle, tab_hibernation, host_clipboard, x11_clipboard, retain_hidden_frame,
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
                    rune::marks::mark("browser.engine.ready");
                    // Before any page loads, so the first draws in the app's scheme.
                    match self.color_scheme.load(std::sync::atomic::Ordering::Relaxed) {
                        0 => {}
                        s => self.send(HostMsg::SetColorScheme { dark: s == 2 }),
                    }
                    let fps = self.display_fps.load(std::sync::atomic::Ordering::Relaxed);
                    if fps != 0 {
                        self.send(HostMsg::SetFrameRate { fps });
                    }

                    // Tabs opened before it: their size and device emulation again
                    // (a reconnect forgets them; `notes/for-dax.md` §0).
                    let tabs_to_sync: Vec<_> = self
                        .tabs
                        .iter_mut()
                        .filter(|t| t.has_engine_tab && !self.pending_opens.iter().any(|(id, _)| *id == t.id))
                        .map(|t| {
                            t.sent_resize = None;
                            let emu = t.device.as_ref().map(|d| (d.clone(), d.fit([t.viewport_pt.0, t.viewport_pt.1])));
                            (t.id, t.zoom, emu)
                        })
                        .collect();
                    for (tab_id, zoom, emulate) in tabs_to_sync {
                        if (zoom - 1.0).abs() > 0.001 {
                            self.send(HostMsg::SetZoom { tab_id, factor: zoom });
                        }
                        if let Some((device, scale)) = emulate {
                            self.send(HostMsg::Emulate { tab_id, device: Some(device), scale });
                        }
                        if self.tabs.iter().any(|t| t.id == tab_id && t.prompts.agent_driven) {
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
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.loading = false;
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
                        t.refusal = Some(reason);
                        t.rejected += 1;
                        changed = true;
                    }
                    self.sync_has_tabs();
                }
                EngineMsg::ControlledPermissionRefused { tab_id, url } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.loading = false;
                        t.refusal = Some("browser.controlled.inherited_permission".to_owned());
                        t.rejected += 1;
                        if t.prompts.agent_driven {
                            t.prompts.set_blocked_guard_notice(
                                crate::prompts::BlockedGuardReason::InheritedPermission { url },
                                rune::time::Instant::now(),
                            );
                        }
                        changed = true;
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
                        changed = true;
                        continue;
                    }
                    if let Some(pending) = self.reopening_tabs.get_mut(&tab_id) {
                        if *pending <= 1 {
                            self.reopening_tabs.remove(&tab_id);
                        } else {
                            *pending -= 1;
                        }
                        continue;
                    }
                    self.pending_opens.retain(|(id, _)| *id != tab_id);
                    self.download_save_requests.retain(|r| r.tab_id != tab_id);
                    self.tab_favicons.remove(&tab_id);
                    self.visible_tabs.retain(|&x| x != tab_id);
                    self.unthrottled_tabs.remove(&tab_id);
                    self.retained_hidden.retain(|&x| x != tab_id);
                    self.clear_tab_ime(tab_id);
                    let fatal_close = if let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) {
                        let removed = self.tabs.remove(pos);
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
                    self.closed_tabs.push_back((tab_id, fatal_close));
                }
                EngineMsg::InspectState { tab_id, active, picked } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.inspecting = active;
                    }
                    if let Some(el) = picked {
                        self.picked.push_back(el);
                    }
                    changed = true;
                }
                EngineMsg::CdpResponse { request_id, ok, result, .. } => {
                    if let Some(pos) = self.cancelled_cdp.iter().position(|&id| id == request_id) {
                        self.cancelled_cdp.remove(pos);
                        continue;
                    }
                    while self.cdp_responses.len() >= 512 {
                        let Some(oldest) = self.cdp_response_order.pop_front() else { break };
                        self.cdp_responses.remove(&oldest);
                    }
                    self.cdp_response_order.push_back(request_id);
                    self.cdp_responses
                        .insert(request_id, if ok { Ok(result) } else { Err(result) });
                    changed = true;
                }
                EngineMsg::Download { tab_id, mut file } => {
                    file.name = crate::policy::sanitize_download_name(&file.name);
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        // Never expose human-tab downloads in `BrowserTab.files` (defense in depth
                        // for older engines before `DownloadSaveRequest`).
                        if !t.prompts.agent_driven {
                            continue;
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
                }
                EngineMsg::DownloadSaveRequest { tab_id, id, name, mime, executable } => {
                    let known = self.tabs.iter().any(|t| t.id == tab_id);
                    if !known || self.download_save_requests.len() >= 16 {
                        self.send(HostMsg::AnswerDownloadSave { tab_id, id, path: None });
                    } else {
                        let clean_mime = crate::policy::sanitize_download_mime(&mime);
                        let dangerous = executable || crate::policy::is_dangerous_download(&name, &clean_mime);
                        self.download_save_requests.push_back(crate::protocol::DownloadSaveRequest {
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
                }
                EngineMsg::ContextMenu { tab_id, menu } => { self.push_context_menu(tab_id, menu); changed = true; }
                EngineMsg::PageDiagnostic { tab_id, level, event, fields } => { self.push_diagnostic(tab_id, level, event, fields); changed = true; }
                EngineMsg::ProfileCookies { request_id, cookies } => {
                    self.profile_events.push_back(crate::cookies::ProfileEvent::CookiesListed {
                        request_id,
                        cookies,
                    });
                    changed = true;
                }
                EngineMsg::ProfileCookiesImported { request_id, imported, failed } => {
                    self.profile_events.push_back(crate::cookies::ProfileEvent::CookiesImported {
                        request_id,
                        imported,
                        failed,
                    });
                    changed = true;
                }
                EngineMsg::ProfileProbeReady { request_id, written, cache_dir } => {
                    self.profile_events.push_back(crate::cookies::ProfileEvent::ProbeReady {
                        request_id,
                        written,
                        cache_dir,
                    });
                    changed = true;
                }
                EngineMsg::ProfileActionDone { request_id, ok } => {
                    self.profile_events.push_back(crate::cookies::ProfileEvent::ActionDone {
                        request_id,
                        ok,
                    });
                    changed = true;
                }
                EngineMsg::PreviewFetch { req_id, tab_id, kind, path, method, range } => {
                    self.preview_fetches.push(crate::preview::PreviewFetchRequest { req_id, tab_id, kind, path, method, range });
                    changed = true;
                }
                EngineMsg::PreviewCredit { req_id, bytes, cancel } => {
                    self.preview_chunk_budget.on_credit(req_id, bytes as usize, cancel);
                }
                EngineMsg::PreviewDenied { tab_id } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.refusal = Some("browser.preview.restricted".into());
                        t.rejected = t.rejected.saturating_add(1);
                        changed = true;
                    }
                }
                EngineMsg::ExtensionWakeTab { tab_id, focus, url, reload } => {
                    if self.pending_ext_wakes.len() < 32 {
                        self.pending_ext_wakes.push_back(crate::residency::ExtensionWakeRequest {
                            tab_id,
                            focus,
                            url,
                            reload,
                        });
                    }
                    changed = true;
                }
                EngineMsg::CdpEvent { tab_id, method, params, session_id } => {
                    if self.cdp_events.len() >= MAX_QUEUED_CDP_EVENTS {
                        self.cdp_events.pop_front();
                    }
                    self.cdp_events.push_back(CdpEvent { tab_id, method, params, session_id });
                    changed = true;
                }
                EngineMsg::ImeCursor { tab_id, x, y, width, height } => {
                    changed |= self.set_surface_ime_rect(tab_id, x, y, width, height);
                }
                // The socket reader delivers frames directly to the tab's retained Rune surface.
                EngineMsg::SharedFrame { .. } | EngineMsg::CpuFrame { .. } | EngineMsg::DmabufPool { .. } | EngineMsg::DmabufFrame { .. } => {}
                other => {
                    changed |= self.handle_extension_msg(other);
                }
            }
        }
        if !mail.is_empty() {
            let mut held = self.held.borrow_mut();
            while let Some(rest) = mail.pop_back() {
                held.push_front(rest);
            }
            drop(held);
            if let Some(wake) = self.message_waker() {
                wake();
            }
        }
        #[cfg(feature = "engine")]
        self.check_for_update_once();
        #[cfg(feature = "engine")]
        if self.shared.lock().unwrap_or_else(PoisonError::into_inner).needs_fresh_spawn() {
            if self.has_engine_tabs() {
                self.requeue_tabs();
                self.connect_fresh();
            } else {
                self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::Shutdown);
            }
        }
        // An idle engine exited right as a new tab opened (before it could confirm it), or a
        // download finished while a tab waited for it: requeue unconfirmed tabs and reconnect.
        if !self.is_connected() && self.status() == EngineStatus::Installed && self.has_engine_tabs() {
            self.requeue_tabs();
            self.ensure_connected();
        } else if !self.pending_opens.is_empty()
            && !self.is_connected()
            && matches!(
                self.status(),
                EngineStatus::Installed
                    | EngineStatus::Ready
                    | EngineStatus::Downloading { .. }
                    | EngineStatus::Verifying
                    | EngineStatus::Paused(_)
            )
        {
            self.ensure_connected();
        }
        {
            let status = self.status();
            if matches!(status, EngineStatus::Failed(_) | EngineStatus::Unsupported)
                && (!self.pending_opens.is_empty() || self.tabs.iter().any(|t| t.loading || t.residency.is_waking()))
            {
                self.clear_pending_on_engine_failure();
                changed = true;
            }
            if status != self.last_polled_status {
                if !self.is_connected() { self.clear_prompts_on_disconnect(); }
                self.last_polled_status = status;
                changed = true;
            }
        }
        changed
    }

    /// Stops pending/loading spinners and waking residency once the engine is unavailable or
    /// failed so tabs never stay stuck in `loading = true` and `quiet()` settles cleanly.
    fn clear_pending_on_engine_failure(&mut self) {
        let now = rune::time::Instant::now();
        for (tab_id, url) in std::mem::take(&mut self.pending_opens) {
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id)
                && !url.is_empty()
                && (t.url.is_empty() || t.url == "about:blank")
            {
                t.url = url;
            }
        }
        for t in &mut self.tabs {
            t.loading = false;
            if t.residency.is_waking() {
                crate::residency::step(
                    &mut t.residency,
                    crate::residency::ResidencyEvent::WakeFailed { now },
                );
            }
        }
    }

    /// Whether the connected engine supports `SetVisibleTabs` and `SetTabUnthrottled`.
    pub fn engine_tab_lifecycle(&self) -> bool {
        self.caps.tab_lifecycle()
    }

    /// Currently tracked visible browser tab ids (read-only fast path for callers behind `Tracked`).
    pub fn visible_tabs(&self) -> &[u64] {
        &self.visible_tabs
    }

    /// Drops Linux dmabuf buffers held by the rx thread while a tab hides (preserving tombstone).
    pub(crate) fn forget_dmabuf_pool(&self, tab_id: u64) {
        #[cfg(all(feature = "engine", target_os = "linux"))]
        {
            if let Some(pools) = self.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner).clone() {
                pools.lock().unwrap_or_else(PoisonError::into_inner).forget(tab_id);
            }
        }
        #[cfg(not(all(feature = "engine", target_os = "linux")))]
        let _ = tab_id;
    }

    /// Drops Linux dmabuf buffers and tombstone when a tab closes permanently.
    pub(crate) fn close_dmabuf_pool(&self, tab_id: u64) {
        #[cfg(all(feature = "engine", target_os = "linux"))]
        {
            if let Some(pools) = self.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner).clone() {
                pools.lock().unwrap_or_else(PoisonError::into_inner).close(tab_id);
            }
        }
        #[cfg(not(all(feature = "engine", target_os = "linux")))]
        let _ = tab_id;
    }

    /// Replays `SetTabUnthrottled` and `SetVisibleTabs` after a `CloseTab`+`OpenTab` context switch
    /// (`reopen_tab_as_web` / `reopen_tab_as_preview`) so visibility and RPC holds survive reopen.
    pub(crate) fn replay_tab_lifecycle(&self, tab_id: u64) {
        if !self.is_connected() || !self.caps.tab_lifecycle() {
            return;
        }
        if self.unthrottled_tabs.contains(&tab_id) {
            self.send(HostMsg::SetTabUnthrottled { tab_id, active: true });
        }
        if self.visible_tabs.contains(&tab_id) {
            self.send(HostMsg::SetVisibleTabs { tab_ids: self.visible_tabs.clone() });
        }
    }

    /// Host-authoritative hidden-tab snapshot retention & LRU eviction. Only live, confirmed
    /// engine tabs enter the bounded LRU; eviction clears the desktop surface, forgets the Linux
    /// dmabuf pool, transitions residency to `HiddenSnapshot::Dropped`, and records the evicted
    /// tab id in `drops` so the caller emits `HostMsg::DropHiddenFrame` strictly after
    /// `SetVisibleTabs` / `SetTabUnthrottled` puts the tab into `TabRenderMode::Hidden`.
    fn release_or_retain_hidden(&mut self, tab_id: u64, drops: &mut Vec<u64>) {
        let can_retain = self.is_connected()
            && self.caps.retain_hidden_frame()
            && self
                .tabs
                .iter()
                .any(|t| t.id == tab_id && t.has_engine_tab && t.engine_confirmed);
        if can_retain {
            self.retained_hidden.retain(|&x| x != tab_id);
            self.retained_hidden.push_back(tab_id);
            while self.retained_hidden.len() > MAX_RETAINED_HIDDEN_SURFACES {
                let Some(evicted) = self.retained_hidden.pop_front() else { break };
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == evicted) {
                    t.surface.clear();
                    crate::residency::step(&mut t.residency, crate::residency::ResidencyEvent::DropHiddenSnapshot);
                }
                self.forget_dmabuf_pool(evicted);
                drops.push(evicted);
            }
        } else {
            self.retained_hidden.retain(|&x| x != tab_id);
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                t.surface.clear();
                crate::residency::step(&mut t.residency, crate::residency::ResidencyEvent::DropHiddenSnapshot);
            }
            self.forget_dmabuf_pool(tab_id);
            drops.push(tab_id);
        }
    }

    /// Sends `HostMsg::Resize` ahead of `HostMsg::SetVisibleTabs` for a tab about to become
    /// visible at `(width_pt, height_pt, scale)` so CEF wakes already sized to the target pane
    /// instead of painting a stale-width frame first. Skips device-emulated tabs.
    pub fn pre_resize_tab(&mut self, tab_id: u64, width_pt: f32, height_pt: f32, scale: f32) {
        if !self.is_connected() || width_pt < 1.0 || height_pt < 1.0 || scale <= 0.0 {
            return;
        }
        let scale = scale.max(1.0);
        let mut should_send = false;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            if t.device.is_some() || !t.has_engine_tab {
                return;
            }
            let changed = t.sent_resize.is_none_or(|(pw, ph, ps)| {
                (pw - width_pt).abs() > 0.5
                    || (ph - height_pt).abs() > 0.5
                    || (ps - scale).abs() > 0.01
            });
            if changed {
                t.viewport_pt = (width_pt, height_pt);
                t.scale = scale;
                t.sent_resize = Some((width_pt, height_pt, scale));
                should_send = true;
            }
        }
        if should_send {
            self.send(HostMsg::Resize { tab_id, width_pt, height_pt, scale });
        }
    }

    /// Updates the exact set of visible browser pane tabs (deduplicated; no-op if unchanged).
    /// When `Ready.retain_hidden_frame` is advertised, recently-hidden tabs retain their last
    /// painted frame up to `MAX_RETAINED_HIDDEN_SURFACES` so switching tabs or closing a tab
    /// never flashes blank on Frame 0.
    pub fn set_visible_tabs(&mut self, ids: &[u64]) {
        let mut next = Vec::with_capacity(ids.len());
        for &id in ids {
            if !next.contains(&id) {
                next.push(id);
            }
        }
        if self.visible_tabs == next {
            return;
        }
        for &id in &next {
            self.retained_hidden.retain(|&x| x != id);
        }
        let can_release = self.caps.tab_lifecycle();
        let hiding: Vec<u64> = self
            .visible_tabs
            .iter()
            .copied()
            .filter(|old_id| !next.contains(old_id) && can_release && !self.unthrottled_tabs.contains(old_id))
            .collect();
        let mut drops = Vec::new();
        for old_id in hiding {
            self.release_or_retain_hidden(old_id, &mut drops);
        }
        self.visible_tabs = next;
        self.sync_all_residency(rune::time::Instant::now());
        if !self.is_connected() {
            return;
        }
        if self.caps.tab_lifecycle() {
            self.send(HostMsg::SetVisibleTabs { tab_ids: self.visible_tabs.clone() });
            if self.caps.retain_hidden_frame() {
                for tab_id in drops {
                    self.send(HostMsg::DropHiddenFrame { tab_id });
                }
            }
        } else if let Some(&first) = self.visible_tabs.first()
            && self.focused_tab != Some(first)
        {
            self.focus_tab(first);
        }
    }

    /// Sets or clears the explicit agent RPC unthrottle hold on `tab_id` (deduplicated per tab,
    /// gated on `Ready.tab_lifecycle`).
    pub fn set_tab_unthrottled(&mut self, tab_id: u64, active: bool) {
        let changed = if active {
            self.unthrottled_tabs.insert(tab_id)
        } else {
            self.unthrottled_tabs.remove(&tab_id)
        };
        if !changed {
            return;
        }
        let mut drops = Vec::new();
        if active {
            self.retained_hidden.retain(|&x| x != tab_id);
        } else if self.caps.tab_lifecycle() && !self.visible_tabs.contains(&tab_id) {
            self.release_or_retain_hidden(tab_id, &mut drops);
        }
        self.sync_tab_residency(tab_id, rune::time::Instant::now());
        if self.is_connected() && self.caps.tab_lifecycle() {
            self.send(HostMsg::SetTabUnthrottled { tab_id, active });
            if self.caps.retain_hidden_frame() {
                for dropped_id in drops {
                    self.send(HostMsg::DropHiddenFrame { tab_id: dropped_id });
                }
            }
        }
    }
}
