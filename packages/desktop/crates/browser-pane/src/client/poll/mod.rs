//! Sidecar inbox polling and `EngineMsg` dispatch for [`BrowserHost`].

mod cdp;
mod visibility;

pub(crate) use cdp::CdpEventBarrier;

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

/// Per-poll sidecar message slice caps when a waker is installed so bursts yield cleanly to render.
const MAX_MSGS_PER_POLL: usize = 64;
const POLL_SLICE_BUDGET: std::time::Duration = std::time::Duration::from_millis(4);
/// Shrink hysteresis thresholds for bounded transient queues.
const HELD_SHRINK_THRESHOLD: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PollFlags(u8);

/// Explicit batching and wake re-arm state machine for one bounded `BrowserHost::poll_slice` pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollBatchState {
    Active { processed: usize },
    Drained,
    Yielded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollBatchEvent {
    Handled,
    Empty,
    BudgetReached { more_pending: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollBatchEffect {
    Continue,
    Stop,
    RearmWakeOnce,
}

fn step_poll_batch(state: &mut PollBatchState, event: PollBatchEvent) -> PollBatchEffect {
    match (*state, event) {
        (PollBatchState::Active { processed }, PollBatchEvent::Handled) => {
            *state = PollBatchState::Active { processed: processed.saturating_add(1) };
            PollBatchEffect::Continue
        }
        (PollBatchState::Active { .. }, PollBatchEvent::Empty) => {
            *state = PollBatchState::Drained;
            PollBatchEffect::Stop
        }
        (PollBatchState::Active { .. }, PollBatchEvent::BudgetReached { more_pending: true }) => {
            *state = PollBatchState::Yielded;
            PollBatchEffect::RearmWakeOnce
        }
        (PollBatchState::Active { .. }, PollBatchEvent::BudgetReached { more_pending: false }) => {
            *state = PollBatchState::Drained;
            PollBatchEffect::Stop
        }
        (PollBatchState::Drained | PollBatchState::Yielded, _) => PollBatchEffect::Stop,
    }
}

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

    /// Re-arms the installed message waker once when bounded downstream work remains pending.
    pub fn rearm_message_waker(&self) {
        if let Some(wake) = self.message_waker() {
            wake();
        }
    }

    /// Dequeues strictly one message (buffered peek first, then sidecar inbox) so bursts never
    /// drain unboundedly into `held` ahead of count/wall-time budgets.
    fn dequeue_one(&self) -> Option<EngineMsg> {
        let mut held = self.held.borrow_mut();
        let msg = held.pop_front();
        if held.is_empty() && held.capacity() > HELD_SHRINK_THRESHOLD {
            held.shrink_to(0);
        }
        drop(held);
        msg.or_else(|| self.inbox_rx.try_recv().ok())
    }

    /// Peeks at most one message from `inbox_rx` into `held` to confirm whether work truly
    /// remains before re-arming the waker (zero idle wakeups).
    fn has_more_mail(&self) -> bool {
        if !self.held.borrow().is_empty() {
            return true;
        }
        if let Ok(msg) = self.inbox_rx.try_recv() {
            self.held.borrow_mut().push_back(msg);
            return true;
        }
        false
    }

    /// Visible UI metadata, tab list, prompt, or extension state changed (requires view commit).
    pub const POLL_UI_CHANGED: u8 = 1 << 0;
    /// At least one `EngineMsg::CdpResponse` arrived (UI commits only when UI CDP waiters exist).
    pub const POLL_CDP_RESPONSES: u8 = 1 << 1;
    /// At least one `EngineMsg::CdpEvent` was queued for `browser_rpc` dispatch.
    pub const POLL_CDP_EVENTS: u8 = 1 << 2;
    /// Non-CDP host state (tabs, residency, status, prompts, extensions, opens) was mutated.
    pub const POLL_HOST_MUTATED: u8 = 1 << 3;
    /// Slice yielded at count or wall-time budget with more mail pending (waker re-armed once).
    pub const POLL_YIELDED: u8 = 1 << 4;

    /// Processes a bounded slice of sidecar messages; returns `true` when visible UI metadata or
    /// CDP responses landed. Prefer `poll_slice` when distinguishing CDP-only bursts.
    pub fn poll(&mut self) -> bool {
        let flags = self.poll_slice();
        (flags & (Self::POLL_UI_CHANGED | Self::POLL_CDP_RESPONSES)) != 0
    }

    /// Processes incoming sidecar messages under BOTH count (`MAX_MSGS_PER_POLL`) and wall-time
    /// (`POLL_SLICE_BUDGET`) budgets covering dequeue and handler work, re-arming the existing
    /// `message_waker` once when additional mail remains. Returns `POLL_*` bitflags.
    pub fn poll_slice(&mut self) -> u8 {
        let started = rune::time::Instant::now();
        let had_pending_opens = !self.pending_opens.is_empty();
        let (flushed, _) = self.tick_extensions(started);
        let mut flags = PollFlags(0);
        if flushed {
            flags.0 |= Self::POLL_UI_CHANGED | Self::POLL_HOST_MUTATED;
        }
        if had_pending_opens {
            flags.0 |= Self::POLL_HOST_MUTATED;
            self.flush_pending_opens();
        }
        let has_waker = self.message_waker.is_some() || self.waker.is_some();
        let mut batch = PollBatchState::Active { processed: 0 };
        loop {
            if let PollBatchState::Active { processed } = batch
                && has_waker
                && processed > 0
                && (processed >= MAX_MSGS_PER_POLL || started.elapsed() >= POLL_SLICE_BUDGET)
            {
                let more_pending = self.has_more_mail();
                if step_poll_batch(&mut batch, PollBatchEvent::BudgetReached { more_pending })
                    == PollBatchEffect::RearmWakeOnce
                {
                    flags.0 |= Self::POLL_YIELDED;
                    self.rearm_message_waker();
                }
                break;
            }
            let Some(msg) = self.dequeue_one() else {
                let _ = step_poll_batch(&mut batch, PollBatchEvent::Empty);
                break;
            };
            self.dispatch_engine_msg(msg, &mut flags);
            let _ = step_poll_batch(&mut batch, PollBatchEvent::Handled);
        }
        self.poll_engine_lifecycle(&mut flags);
        flags.0
    }

    fn dispatch_engine_msg(&mut self, msg: EngineMsg, flags: &mut PollFlags) {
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
                    ..
                } => {
                    if !matches!(
                        self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::Ready),
                        EngineEffect::ReadyApplied
                    ) {
                        return;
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
                    mutated = false;
                    if let Some(pos) = self.cancelled_cdp.iter().position(|&id| id == request_id) {
                        self.cancelled_cdp.remove(pos);
                        return;
                    }
                    while self.cdp_responses.len() >= 512 {
                        let Some(oldest) = self.cdp_response_order.pop_front() else { break };
                        self.cdp_responses.remove(&oldest);
                    }
                    self.cdp_response_order.push_back(request_id);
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
                    mutated = false;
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
                EngineMsg::SharedFrame { .. } | EngineMsg::CpuFrame { .. } | EngineMsg::DmabufPool { .. } | EngineMsg::DmabufFrame { .. } => {
                    mutated = false;
                }
                other => {
                    changed |= self.handle_extension_msg(other);
                }
        }
        if changed { flags.0 |= Self::POLL_UI_CHANGED; }
        if mutated { flags.0 |= Self::POLL_HOST_MUTATED; }
    }

    fn poll_engine_lifecycle(&mut self, flags: &mut PollFlags) {
        #[cfg(feature = "engine")]
        self.check_for_update_once();
        #[cfg(feature = "engine")]
        if self.shared.lock().unwrap_or_else(PoisonError::into_inner).needs_fresh_spawn() {
            flags.0 |= Self::POLL_HOST_MUTATED;
            if self.has_engine_tabs() {
                self.requeue_tabs();
                self.connect_fresh();
            } else {
                self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::Shutdown);
            }
        }
        // An idle engine exited right as a new tab opened (before it could confirm it), or a
        // download finished while a tab waited for it: requeue unconfirmed tabs and reconnect.
        let (connected, status) = {
            let s = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            (s.is_connected(), s.status())
        };
        if !connected && status == EngineStatus::Installed && self.has_engine_tabs() {
            flags.0 |= Self::POLL_HOST_MUTATED;
            self.requeue_tabs();
            self.ensure_connected();
        } else if !self.pending_opens.is_empty()
            && !connected
            && matches!(
                status,
                EngineStatus::Installed
                    | EngineStatus::Ready
                    | EngineStatus::Downloading { .. }
                    | EngineStatus::Verifying
                    | EngineStatus::Paused(_)
            )
        {
            flags.0 |= Self::POLL_HOST_MUTATED;
            self.ensure_connected();
        }
        let status = self.status();
        if matches!(status, EngineStatus::Failed(_) | EngineStatus::Unsupported)
            && (!self.pending_opens.is_empty() || self.tabs.iter().any(|t| t.loading || t.residency.is_waking()))
        {
            self.clear_pending_on_engine_failure();
            flags.0 |= Self::POLL_UI_CHANGED;
            flags.0 |= Self::POLL_HOST_MUTATED;
        }
        if status != self.last_polled_status {
            if !self.is_connected() {
                self.clear_prompts_on_disconnect();
            }
            self.last_polled_status = status;
            flags.0 |= Self::POLL_UI_CHANGED;
            flags.0 |= Self::POLL_HOST_MUTATED;
        }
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

}
