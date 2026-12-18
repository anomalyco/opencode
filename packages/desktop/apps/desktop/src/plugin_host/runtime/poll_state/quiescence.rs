//! Check VM and host work before skipping a poll or settling back to sleep.

use std::sync::atomic::Ordering;

use rune::{Tracked, Tx};

use super::{
    DormantReadiness, PLUGIN_POLL_STATE, PluginPollSlot, PluginPollState, PollEffect, PollEvent,
    PollSnap, QuiescentProbe, step, sync_timer_wake,
};
use crate::App;
use crate::plugin_host::runtime::{app_half, dormant, hot, lifecycle};
use crate::plugin_host::{Overlay, PluginHost, epoch, project_request, services};

/// O(1) quiescence stamp for windows with zero running window VMs and zero running app halves,
/// stored inside [`PluginPollState::ZeroVmQuiescent`] and shared by both `lifecycle::poll` and
/// `tick_cadence`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ZeroVmStamp {
    plugins: (u64, u64),
    route: (u64, u64),
    tabs: (u64, u64),
    settings: (u64, u64),
    sessions: (u64, u64),
    default_dir: (u64, u64),
    source: (u64, u64),
    checkout: (u64, u64),
    side: (u64, u64),
    settings_screen: (u64, u64),
    settings_pages: (u64, u64),
    tooltip: (u64, u64),
    composer_ghost: (u64, u64),
    embeds: (u64, u64),
    timeline_nav: (u64, u64),
    epoch: u64,
    contrib_epoch: u64,
    store_gen: u64,
    wake_seq: u64,
    media_wake_seq: u64,
    goal_epoch: u64,
    server_sources_ver: u64,
    servers_ver: u64,
    servers_health_ver: u64,
    flags: u8,
}

#[inline]
fn cell_tv<T>(t: &Tracked<T>) -> (u64, u64) {
    (Tracked::id(t), Tracked::version(t))
}

#[inline]
fn slot_tv<T: 'static>(app: &App, slot: &'static opencode_kernel::Slot<T>) -> (u64, u64) {
    app.kernel.slots.try_tracked(slot).map_or((0, 0), cell_tv)
}

fn capture_zero_vm_stamp(app: &App, tx: &Tx, has_dormant_due: bool) -> ZeroVmStamp {
    let plugins = Tracked::untracked(&app.plugins);
    #[cfg(not(target_arch = "wasm32"))]
    let embeds = slot_tv(app, &crate::plugin_host::native::embeds::machine::EMBEDS);
    #[cfg(target_arch = "wasm32")]
    let embeds = (0, 0);
    let flags = u8::from(app.settings_open())
        | (u8::from(app.narrow()) << 1)
        | (u8::from(crate::storage::is_ready()) << 2)
        | (u8::from(crate::menubar::is_active()) << 3)
        | (u8::from(crate::updater::shared_enabled()) << 4)
        | (u8::from(crate::launch::trace::held().is_some()) << 5)
        | (u8::from(has_dormant_due && tx.input_waiting()) << 6);
    ZeroVmStamp {
        plugins: cell_tv(&app.plugins),
        route: cell_tv(&app.route),
        tabs: cell_tv(&app.tabs),
        settings: cell_tv(&app.settings),
        sessions: cell_tv(&app.sessions),
        default_dir: cell_tv(&app.default_dir),
        source: cell_tv(&app.source),
        checkout: (Tracked::id(app.checkout.tracked()), app.checkout.version()),
        side: crate::panels::structural_version(app),
        settings_screen: slot_tv(app, &crate::settings::SETTINGS_SCREEN),
        settings_pages: slot_tv(app, &crate::settings::SETTINGS_PAGES),
        tooltip: slot_tv(app, &crate::plugin_host::ui::tooltip::TOOLTIP),
        composer_ghost: slot_tv(app, &services::composer_state::COMPOSER_GHOST),
        embeds,
        timeline_nav: slot_tv(app, &services::timeline::TIMELINE_NAV),
        epoch: epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        store_gen: services::store::generation(),
        wake_seq: plugins.wake_seq.load(Ordering::Acquire),
        media_wake_seq: plugins.media_wake_seq.load(Ordering::Acquire),
        goal_epoch: dormant::goal_epoch(app),
        server_sources_ver: crate::plugin_host::server_sources::version(),
        servers_ver: crate::servers::version(),
        servers_health_ver: crate::servers::health::version(),
        flags,
    }
}

#[inline]
fn zero_vm_queues_clean(app: &App, tx: &Tx) -> bool {
    let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
    allow_quiesce()
        && lifecycle::running_vm_count(app) == 0
        && !app_half::has_running()
        && !super::super::sidecar::has_pending_work(app)
        && app.plugin_cert_queues_clean(focused_pill)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CertTranscriptScope {
    None,
    Raw((u64, u64)),
    SessionSignal((u64, u64)),
    Both { raw: (u64, u64), signal: (u64, u64) },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CertScope {
    ZeroVm(ZeroVmStamp),
    RunningVm { watched_stamp: u64, transcript: CertTranscriptScope, cells: [(u64, u64); 10] },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct QuiescentCleanKey {
    wake_seq: u64,
    media_wake_seq: u64,
    servers: (u64, u64, u64, u64, u64),
    epochs: [u64; 10],
    theme_active: usize,
    locale: usize,
    flags: u16,
}

/// Window-owned O(1) clean certificate stored directly on [`PluginPollSlot`] (scoped to watched
/// fast-key + raw/signal transcript versions so streaming token deltas never bust `clean_cert`).
#[derive(Clone, Copy)]
pub(super) struct QuiescentCleanEntry {
    armed_at_bits: u64,
    pub(super) next_due_clock: f64,
    active_render_anchor: u64,
    has_dormant_due: bool,
    key: QuiescentCleanKey,
    scope: CertScope,
}

#[inline]
fn capture_running_vm_cells(app: &App) -> [(u64, u64); 10] {
    #[cfg(not(target_arch = "wasm32"))]
    let embeds = slot_tv(app, &crate::plugin_host::native::embeds::machine::EMBEDS);
    #[cfg(target_arch = "wasm32")]
    let embeds = (0, 0);
    [
        cell_tv(&app.plugins), cell_tv(&app.route), cell_tv(&app.tabs),
        crate::panels::structural_version(app), slot_tv(app, &crate::settings::SETTINGS_SCREEN),
        slot_tv(app, &crate::settings::SETTINGS_PAGES),
        (Tracked::id(app.checkout.tracked()), app.checkout.version()),
        slot_tv(app, &crate::plugin_host::aux_windows::AUX_MANAGER), embeds,
        slot_tv(app, &services::timeline::TIMELINE_NAV),
    ]
}

#[inline]
fn capture_quiescent_clean_key(app: &App, plugins: &PluginHost, tx: &Tx, has_dormant_due: bool) -> QuiescentCleanKey {
    let flags = u16::from(plugins.dark.get()) | (u16::from(plugins.window_blurred.get()) << 1)
        | (u16::from(crate::storage::is_ready()) << 2) | (u16::from(crate::menubar::is_active()) << 3)
        | (u16::from(crate::updater::shared_enabled()) << 4)
        | (u16::from(crate::launch::trace::held().is_some()) << 5)
        | (u16::from(has_dormant_due && tx.input_waiting()) << 6)
        | (u16::from(app.settings_open()) << 7) | (u16::from(app.narrow()) << 8);
    QuiescentCleanKey {
        wake_seq: plugins.wake_seq.load(Ordering::Acquire),
        media_wake_seq: plugins.media_wake_seq.load(Ordering::Acquire),
        servers: services::servers_version_parts(app),
        epochs: [
            epoch(), crate::plugin_host::contrib::epoch(), crate::plugin_host::signal_epoch(),
            services::store::generation(), dormant::goal_epoch(app), crate::updater::revision_untracked(app),
            opencode_kit::model::project_sandboxes_version(), crate::themes::generation(),
            services::app_meta::host_window_closed_seq(), services::app_meta::workspace_removed_seq(),
        ],
        theme_active: crate::themes::active(),
        locale: opencode_i18n::I18N.locale_untracked(),
        flags,
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn publish_quiescent_clean(
    app: &App, slot: &PluginPollSlot, plugins: &PluginHost, pre_key: QuiescentCleanKey,
    armed_at: f64, next_due_clock: f64, active_render_anchor: u64, has_dormant_due: bool, scope: CertScope,
) {
    if plugins.wake_seq.load(Ordering::Acquire) == pre_key.wake_seq
        && plugins.media_wake_seq.load(Ordering::Acquire) == pre_key.media_wake_seq
        && epoch() == pre_key.epochs[0]
        && services::store::generation() == pre_key.epochs[3]
        && dormant::goal_epoch(app) == pre_key.epochs[4]
    {
        slot.clean_cert.set(Some(QuiescentCleanEntry {
            armed_at_bits: armed_at.to_bits(), next_due_clock, active_render_anchor,
            has_dormant_due, key: pre_key, scope,
        }));
    }
}

fn try_quiescent_clean_hit(app: &App, slot: &PluginPollSlot, now: f64, tx: &Tx, armed_at: f64) -> bool {
    let Some(entry) = slot.clean_cert.get() else { return false };
    if entry.armed_at_bits != armed_at.to_bits() || now < armed_at || now + 1e-6 >= entry.next_due_clock || app_half::has_running() {
        return false;
    }
    let plugins = Tracked::untracked(&app.plugins);
    let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
    if super::super::sidecar::has_pending_work(app) || !app.plugin_cert_queues_clean(focused_pill) || capture_quiescent_clean_key(app, plugins, tx, entry.has_dormant_due) != entry.key {
        return false;
    }
    match entry.scope {
        CertScope::ZeroVm(stamp) => lifecycle::running_vm_count(app) == 0 && capture_zero_vm_stamp(app, tx, entry.has_dormant_due) == stamp,
        CertScope::RunningVm { watched_stamp, transcript, cells } => {
            if capture_running_vm_cells(app) != cells || !crate::panels::plugin_watched_stamp_matches(app, watched_stamp)
                || services::timeline::render_anchor_state(app) != (entry.active_render_anchor, true)
            {
                return false;
            }
            match transcript {
                CertTranscriptScope::None => true,
                CertTranscriptScope::Raw(raw) => cell_tv(&app.transcripts) == raw,
                CertTranscriptScope::SessionSignal(sig) => {
                    let cur = cell_tv(&app.transcripts);
                    app.transcript_edits.session_signal_version(cur.0, cur.1) == sig
                }
                CertTranscriptScope::Both { raw, signal } => {
                    let cur = cell_tv(&app.transcripts);
                    cur == raw && app.transcript_edits.session_signal_version(cur.0, cur.1) == signal
                }
            }
        }
    }
}

impl App {
    /// Earliest clock deadline (`f64`, or `f64::INFINITY` if none) for this window's quiescent plugin certificate.
    #[inline]
    pub(crate) fn plugin_quiescent_clean_due(&self) -> Option<f64> {
        if app_half::has_running() { return None; }
        self.kernel.slots.try_untracked(&PLUGIN_POLL_STATE)?.clean_cert.get().map(|e| e.next_due_clock)
    }

    #[inline]
    pub(crate) fn plugin_has_running_app_half(&self) -> bool { app_half::has_running() }

    #[inline]
    pub(crate) fn plugin_cert_queues_clean(&self, focused_pill: Option<&str>) -> bool {
        let p = Tracked::untracked(&self.plugins);
        !p.asked.get() && p.titlebar_focus.as_deref() == focused_pill
            && p.dormant.asked.borrow().is_empty() && p.events.borrow().is_empty()
            && p.pending_requests.borrow().is_empty() && p.watcher.as_ref().is_none_or(|w| !w.has_ready()) && !crate::plugin_host::runtime::engine::needs_poll(self)
    }
}

fn arm_zero_vm_quiescent(app: &App, now: f64, tx: &Tx, next_dormant_at: Option<f64>) {
    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else {
        return;
    };
    let can_arm = allow_quiesce() && !lifecycle::metrics_flag_enabled();
    let stamp = capture_zero_vm_stamp(app, tx, next_dormant_at.is_some());
    let mut state = slot.state.get();
    let _ = step(&mut state, PollEvent::SettledZeroVm { now, next_dormant_at, stamp, can_arm });
    slot.state.set(state);
    slot.clean_cert.set(None);
}

/// Steps [`PluginPollState::ZeroVmQuiescent`] at the top of `lifecycle::poll`, skipping
/// `servers::poll_actions`, `dormant::readiness`, `host_queues_clean`, `app_half::probe_idle`,
/// and `tooltip::poll` when zero VMs are running and every watermark/queue is still clean.
pub(crate) fn check_zero_vm_quiescent(app: &App, now: f64, tx: &Tx) -> bool {
    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else {
        return false;
    };
    let mut state = slot.state.get();
    let PluginPollState::ZeroVmQuiescent { due, .. } = state else {
        return false;
    };
    let queues_clean = zero_vm_queues_clean(app, tx);
    let stamp = if queues_clean {
        capture_zero_vm_stamp(app, tx, due.is_finite())
    } else {
        // State transitions to `Dirty` immediately when `queues_clean == false`; avoid stamp work.
        let _ = step(&mut state, PollEvent::MarkDirty);
        slot.state.set(state);
        slot.clean_cert.set(None);
        return false;
    };
    let effect = step(&mut state, PollEvent::CheckZeroVm { now, stamp, queues_clean });
    slot.state.set(state);
    if effect != PollEffect::SkipQuiescent {
        slot.clean_cert.set(None);
    }
    effect == PollEffect::SkipQuiescent
}

/// Read-only probe for `tick_cadence::quiet_extra_skip_mask` (`SKIP_PLUGINS_QUIET`): returns
/// `true` when either [`PluginPollState::ZeroVmQuiescent`] or [`PluginPollState::Quiescent`]
/// remains clean (no due timers/sleep checks, unchanged watermarks, clean host/VM/app-half queues).
pub(crate) fn is_plugins_quiescent(app: &App, now: f64, tx: &Tx) -> bool {
    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else {
        return false;
    };
    if !allow_quiesce() || !now.is_finite() {
        return false;
    }
    match slot.state.get() {
        PluginPollState::Dirty => false,
        PluginPollState::ZeroVmQuiescent { armed_at, due, stamp } => {
            if try_quiescent_clean_hit(app, slot, now, tx, armed_at) {
                return true;
            }
            let plugins = Tracked::untracked(&app.plugins);
            let has_dormant_due = due.is_finite();
            let pre_key = capture_quiescent_clean_key(app, plugins, tx, has_dormant_due);
            let ok = now >= armed_at
                && now + 1e-6 < due
                && zero_vm_queues_clean(app, tx)
                && capture_zero_vm_stamp(app, tx, has_dormant_due) == stamp;
            if ok {
                publish_quiescent_clean(app, slot, plugins, pre_key, armed_at, due, 0, has_dormant_due, CertScope::ZeroVm(stamp));
            }
            ok
        }
        PluginPollState::Quiescent {
            armed_at, next_vm_timer_at, next_dormant_at, next_sleep_check_at, watched_stamp,
            transcript_stamp, session_signal_seq, active_render_anchor, epoch: cached_epoch,
            store_gen, wake_seq, vm_fingerprint,
        } => {
            if try_quiescent_clean_hit(app, slot, now, tx, armed_at) {
                return true;
            }
            let plugins = Tracked::untracked(&app.plugins);
            let pre_key = capture_quiescent_clean_key(app, plugins, tx, next_dormant_at.is_some());
            if now < armed_at
                || now + 1e-6 >= next_sleep_check_at
                || next_vm_timer_at.is_some_and(|t| now + 1e-6 >= t)
                || next_dormant_at.is_some_and(|t| now + 1e-6 >= t)
                || epoch() != cached_epoch
                || services::store::generation() != store_gen
                || !crate::panels::plugin_watched_stamp_matches(app, watched_stamp)
            {
                return false;
            }
            let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
            if plugins.wake_seq.load(Ordering::Acquire) != wake_seq
                || plugins.asked.get()
                || plugins.titlebar_focus.as_deref() != focused_pill
            {
                return false;
            }
            let scan = scan_running_vms(app, plugins);
            if !scan.queues_clean || scan.fingerprint != vm_fingerprint {
                return false;
            }
            let cur_transcript = (Tracked::id(&app.transcripts), Tracked::version(&app.transcripts));
            if scan.any_watches_raw_transcript && cur_transcript != transcript_stamp {
                return false;
            }
            if scan.any_watches_session_transcript
                && app.transcript_edits.session_signal_version(cur_transcript.0, cur_transcript.1)
                    != session_signal_seq
            {
                return false;
            }
            let (cur_anchor, anchor_synced) = services::timeline::render_anchor_state(app);
            if cur_anchor != active_render_anchor || !anchor_synced {
                return false;
            }
            let dormant_state = dormant::readiness(app, tx.input_waiting());
            if matches!(dormant_state, DormantReadiness::ReadyNow) {
                return false;
            }
            let dormant_live_due = match dormant_state {
                DormantReadiness::DueAfter(rem) => {
                    let due = now + rem.max(0.0);
                    if next_dormant_at.is_none_or(|c| due + 1e-2 < c) || now + 1e-6 >= due {
                        return false;
                    }
                    Some(due)
                }
                _ => None,
            };
            if !host_queues_clean(app, plugins, cached_epoch, store_gen, false, anchor_synced) {
                return false;
            }
            let app_now = app_half::clock_now(now);
            let (app_clean, app_next) = app_half::probe_idle(app, app_now, cached_epoch, store_gen);
            if !app_clean {
                return false;
            }
            let translated_app = app_next.map(|due| translate_app_deadline(slot, now, app_now, due));
            let live_next_timer_at = merge_deadline(scan.earliest_deadline, translated_app);
            let timer_armed_earlier = match (next_vm_timer_at, live_next_timer_at) {
                (None, Some(_)) => true,
                (Some(c), Some(l)) => l < c,
                _ => false,
            };
            let ok = !timer_armed_earlier && live_next_timer_at.is_none_or(|t| now + 1e-6 < t);
            if ok && !app_half::has_running() {
                let mut next_due = next_sleep_check_at;
                for due in [next_vm_timer_at, next_dormant_at, live_next_timer_at, dormant_live_due]
                    .into_iter()
                    .flatten()
                {
                    next_due = next_due.min(due);
                }
                let has_dormant_due = next_dormant_at.is_some() || dormant_live_due.is_some();
                if has_dormant_due == next_dormant_at.is_some() {
                    let transcript = match (scan.any_watches_raw_transcript, scan.any_watches_session_transcript) {
                        (false, false) => CertTranscriptScope::None,
                        (true, false) => CertTranscriptScope::Raw(transcript_stamp),
                        (false, true) => CertTranscriptScope::SessionSignal(session_signal_seq),
                        (true, true) => CertTranscriptScope::Both { raw: transcript_stamp, signal: session_signal_seq },
                    };
                    let scope = CertScope::RunningVm { watched_stamp, transcript, cells: capture_running_vm_cells(app) };
                    publish_quiescent_clean(app, slot, plugins, pre_key, armed_at, next_due, cur_anchor, has_dormant_due, scope);
                }
            }
            ok
        }
    }
}

/// Maximum tolerated per-frame sample jitter (seconds) before re-anchoring a window's cached
/// `window_now - app_now` clock offset.
const APP_CLOCK_OFFSET_DRIFT_SECS: f64 = 0.01;

/// Translates an `AppHalf` deadline (`app_due` on `app_half::clock_now`) into this window's
/// clock domain (`window_now`) using a cached per-window offset so identical `app_due` values
/// map to bit-identical window deadlines across frames without `TxCold` wake churn.
fn translate_app_deadline(
    slot: &PluginPollSlot,
    window_now: f64,
    app_now: f64,
    app_due: f64,
) -> f64 {
    if !window_now.is_finite() || !app_now.is_finite() {
        return app_due;
    }
    if app_due <= app_now {
        return window_now;
    }
    let sample = window_now - app_now;
    let offset = match slot.app_clock_offset.get() {
        Some(cached) if (sample - cached).abs() <= APP_CLOCK_OFFSET_DRIFT_SECS => cached,
        _ => {
            slot.app_clock_offset.set(Some(sample));
            sample
        }
    };
    let due = app_due + offset;
    // If a slow-frame cached offset makes a still-future app deadline appear already due,
    // re-anchor once to the tighter current offset so the window sleeps until the true deadline.
    if due <= window_now + 1e-6 {
        slot.app_clock_offset.set(Some(sample));
        app_due + sample
    } else {
        due
    }
}

#[inline]
fn merge_deadline(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[cfg(feature = "alloc-sites")]
#[inline]
fn allow_quiesce() -> bool {
    false
}

#[cfg(not(feature = "alloc-sites"))]
#[inline]
fn allow_quiesce() -> bool {
    // Keep non-realtime virtual-clock headless scripts running every poll pass unconditionally.
    !crate::headless() || crate::realtime()
}

/// Single-pass, zero-borrow summary of all window-half VMs in `plugins.list`.
struct VmScan {
    has_running_vm: bool,
    any_watches_raw_transcript: bool,
    any_watches_session_transcript: bool,
    queues_clean: bool,
    earliest_deadline: Option<f64>,
    fingerprint: u64,
}

#[inline]
fn mix(acc: u64, v: u64) -> u64 {
    acc.rotate_left(13) ^ v.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn scan_running_vms(app: &App, plugins: &PluginHost) -> VmScan {
    if lifecycle::running_vm_count(app) == 0 {
        return VmScan {
            has_running_vm: false,
            any_watches_raw_transcript: false,
            any_watches_session_transcript: false,
            queues_clean: true,
            earliest_deadline: None,
            fingerprint: 0,
        };
    }
    scan_vms(plugins, services::app_meta::host_window_closed_seq(), services::app_meta::workspace_removed_seq())
}

fn scan_vms(plugins: &PluginHost, cur_closed_seq: u64, cur_removed_seq: u64) -> VmScan {
    let mut has_running_vm = false;
    let mut any_watches_raw_transcript = false;
    let mut any_watches_session_transcript = false;
    let mut queues_clean = true;
    let mut earliest_deadline = None;
    let mut fingerprint = plugins.list.len() as u64;
    for p in &plugins.list {
        let half = &p.half;
        if let Some(script) = p.script()
            && (half.adopted_vm.get().is_some() || script.vm_id().is_some())
        {
            has_running_vm = true;
            any_watches_raw_transcript |= half.watches_raw_transcript();
            any_watches_session_transcript |= half.watches_session_transcript();
            #[cfg(not(target_arch = "wasm32"))]
            let procs_clean = !half.procs.has_pending();
            #[cfg(target_arch = "wasm32")]
            let procs_clean = true;
            queues_clean &= procs_clean
                && !half.watchers.has_pending()
                && !half.sockets.has_pending()
                && half.host_window_closed_seq.get() == cur_closed_seq
                && half.workspace_removed_seq.get() == cur_removed_seq;
            earliest_deadline = merge_deadline(earliest_deadline, script.next_deadline());
            fingerprint = mix(fingerprint, half.adopted_vm.get().unwrap_or(0));
            fingerprint = mix(fingerprint, script.version());
            fingerprint = mix(fingerprint, half.epoch.get());
            fingerprint = mix(fingerprint, u64::from(half.signal_mask.get()));
        } else {
            fingerprint = mix(fingerprint, u64::from(p.life.listed()));
        }
    }
    VmScan {
        has_running_vm,
        any_watches_raw_transcript,
        any_watches_session_transcript,
        queues_clean,
        earliest_deadline,
        fingerprint,
    }
}

/// True when every non-VM host queue/subsystem polled by `lifecycle::poll` is completely idle.
fn host_queues_clean(
    app: &App,
    plugins: &PluginHost,
    entry_epoch: u64,
    entry_store_gen: u64,
    dormant_ready: bool,
    timeline_anchor_synced: bool,
) -> bool {
    if entry_epoch != epoch()
        || plugins.last_store_gen.get() != entry_store_gen
        || dormant_ready
        || !timeline_anchor_synced
        || !plugins.restarts.due.is_empty()
        || plugins.dormant.records.is_dirty()
        || !plugins.dormant.catch_up.is_empty()
        || matches!(plugins.project, project_request::State::Waiting { .. })
        || matches!(&plugins.overlay, Overlay::Popover { flyout, .. } if flyout.due().is_some())
        || plugins.watcher.as_ref().is_some_and(hot::Watcher::has_ready)
        || super::super::sidecar::has_pending_work(app)
        || !plugins.events.borrow().is_empty()
        || !plugins.pending_requests.borrow().is_empty()
        || plugins.shared.images.borrow().has_pending()
        || plugins.shared.videos.borrow().has_pending()
        || plugins.shared.audio.borrow().has_pending()
        || crate::plugin_host::aux_windows::has_open(app)
        || (plugins.boot.is_started() && plugins.synced.get() != crate::plugin_host::contrib::epoch())
    {
        return false;
    }
    let slots = &app.kernel.slots;
    #[cfg(not(target_arch = "wasm32"))]
    let embeds_clean = slots
        .try_untracked(&crate::plugin_host::native::embeds::machine::EMBEDS)
        .is_none_or(|e| e.entries.is_empty() && e.pending_cdp.is_empty() && e.inbound_messages.is_empty());
    #[cfg(target_arch = "wasm32")]
    let embeds_clean = true;
    embeds_clean
        && slots
            .try_untracked(&services::timeline::TIMELINE_NAV)
            .is_none_or(|t| matches!(t.state, services::timeline::TimelineNavState::Idle))
}

/// Earliest armed JS timer or live deferred-task deadline across all running window halves.
fn earliest_window_timer_at(plugins: &PluginHost) -> Option<f64> {
    let mut earliest = None;
    for p in &plugins.list {
        if let Some(script) = p.script()
            && (p.half.adopted_vm.get().is_some() || script.vm_id().is_some())
        {
            earliest = merge_deadline(earliest, script.next_deadline());
        }
    }
    earliest
}

/// Checks whether `lifecycle::poll` can take the quiescent fast exit on this tick.
///
/// Handles both zero-VM windows (immediate skip only when neither window VMs nor app halves are
/// running) and awake-VM / awake-app-half windows governed by [`PluginPollState`](super::PluginPollState).
pub(crate) fn check_quiescent(app: &App, snap: PollSnap, tx: &mut Tx) -> bool {
    if !allow_quiesce() {
        return false;
    }
    let has_app_half = app_half::has_running();
    let plugins = rune::Tracked::untracked(&app.plugins);
    let scan = scan_running_vms(app, plugins);
    let dormant_state = dormant::readiness(app, tx.input_waiting());
    let dormant_ready = matches!(dormant_state, dormant::DormantReadiness::ReadyNow);
    let (active_render_anchor, timeline_anchor_synced) = services::timeline::render_anchor_state(app);
    let host_idle_clean = scan.queues_clean
        && host_queues_clean(app, plugins, snap.entry_epoch, snap.entry_store_gen, dormant_ready, timeline_anchor_synced);
    let (app_half_clean, app_now, app_next_timer) = if host_idle_clean {
        let app_now = app_half::clock_now(snap.now);
        let (clean, next) = app_half::probe_idle(app, app_now, snap.entry_epoch, snap.entry_store_gen);
        (clean, app_now, next)
    } else {
        (false, snap.now, None)
    };

    // Truly zero VMs (neither window halves nor process-wide app halves): skip immediately and
    // arm O(1) zero-VM quiescence with the synced dormant wake deadline.
    // When any app half is running, keep the 1 s `PluginPollState` cadence for periodic sweeps.
    if !scan.has_running_vm && !has_app_half {
        if let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) {
            sync_timer_wake(slot, snap.now, None, tx);
        }
        if host_idle_clean && app_half_clean {
            let next_dormant_at = dormant::sync_idle_wake(app, dormant_state, tx);
            arm_zero_vm_quiescent(app, snap.now, tx, next_dormant_at);
            return true;
        }
        return false;
    }

    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else {
        return false;
    };
    let live_dormant_at = if host_idle_clean {
        dormant::sync_idle_wake(app, dormant_state, tx)
    } else {
        None
    };
    let translated_app_timer = app_next_timer
        .map(|due| translate_app_deadline(slot, snap.now, app_now, due));
    let live_next_timer_at = merge_deadline(scan.earliest_deadline, translated_app_timer);
    let session_signal_seq =
        app.transcript_edits.session_signal_version(snap.transcript_stamp.0, snap.transcript_stamp.1);
    let mut state = slot.state.get();
    let effect = step(&mut state, PollEvent::Check(QuiescentProbe {
        now: snap.now, live_next_timer_at, live_dormant_at, watched_stamp: snap.watched_stamp,
        transcript_stamp: snap.transcript_stamp, session_signal_seq, active_render_anchor,
        any_running_watches_raw_transcript: scan.any_watches_raw_transcript,
        any_running_watches_session_transcript: scan.any_watches_session_transcript,
        epoch: snap.entry_epoch, store_gen: snap.entry_store_gen, wake_seq: snap.entry_wake_seq,
        vm_fingerprint: scan.fingerprint, host_idle_clean, app_half_clean,
    }));
    slot.state.set(state);
    slot.clean_cert.set(None);
    if effect == PollEffect::SkipQuiescent {
        sync_timer_wake(slot, snap.now, live_next_timer_at, tx);
        true
    } else {
        false
    }
}

/// Records the post-poll state into [`PLUGIN_POLL_STATE`], transitioning to
/// [`PluginPollState::Quiescent`](super::PluginPollState::Quiescent) only when the full poll settled cleanly with zero concurrent
/// waker, epoch, or store races, and syncs [`PLUGIN_TIMER_WAKE_KEY`](super::PLUGIN_TIMER_WAKE_KEY) to the exact earliest
/// `Script::next_deadline()` (with process-wide `AppHalf` deadlines translated onto this window's
/// clock domain).
pub(crate) fn settle(app: &App, snap: PollSnap, changed: bool, asked: bool, dormant_serviced: bool, tx: &mut Tx) {
    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_POLL_STATE) else { return; };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let dormant_state = dormant::readiness(app, tx.input_waiting());
    // If `dormant::poll` was skipped this turn and work became ready mid-poll, arm an immediate
    // next-frame wake instead of cancelling the key so the ready dormant plugin wakes next tick.
    let wake_readiness = match dormant_state {
        DormantReadiness::ReadyNow if !dormant_serviced => DormantReadiness::DueAfter(0.0),
        other => other,
    };
    let next_dormant_at = dormant::sync_idle_wake(app, wake_readiness, tx);
    if !allow_quiesce() || changed || asked {
        let window_timer = earliest_window_timer_at(plugins);
        let app_timer = app_half::next_timer_at().map(|due| {
            translate_app_deadline(slot, snap.now, app_half::clock_now(snap.now), due)
        });
        sync_timer_wake(slot, snap.now, merge_deadline(window_timer, app_timer), tx);
        let mut st = slot.state.get();
        let _ = step(&mut st, PollEvent::MarkDirty);
        slot.state.set(st);
        slot.clean_cert.set(None);
        return;
    }
    let exit_epoch = epoch();
    let exit_store_gen = services::store::generation();
    let exit_wake_seq = plugins.wake_seq.load(Ordering::Acquire);
    let exit_transcript = (rune::Tracked::id(&app.transcripts), rune::Tracked::version(&app.transcripts));
    let session_signal_seq =
        app.transcript_edits.session_signal_version(exit_transcript.0, exit_transcript.1);
    let no_concurrent_wake = exit_epoch == snap.entry_epoch
        && exit_store_gen == snap.entry_store_gen
        && exit_wake_seq == snap.entry_wake_seq
        && exit_transcript == snap.transcript_stamp;
    let has_app_half = app_half::has_running();
    let scan = scan_running_vms(app, plugins);
    let any_live_vm = scan.has_running_vm || has_app_half;
    let dormant_ready = matches!(dormant_state, dormant::DormantReadiness::ReadyNow);
    let (active_render_anchor, timeline_anchor_synced) = services::timeline::render_anchor_state(app);
    let queues_ok = no_concurrent_wake
        && scan.queues_clean
        && host_queues_clean(app, plugins, exit_epoch, exit_store_gen, dormant_ready, timeline_anchor_synced);
    let host_idle_clean = queues_ok && any_live_vm;
    let app_now = app_half::clock_now(snap.now);
    let (app_half_clean, app_next_timer) = if queues_ok {
        app_half::probe_idle(app, app_now, exit_epoch, exit_store_gen)
    } else {
        (false, app_half::next_timer_at())
    };
    if !any_live_vm {
        sync_timer_wake(slot, snap.now, None, tx);
        if queues_ok && app_half_clean {
            arm_zero_vm_quiescent(app, snap.now, tx, next_dormant_at);
        } else {
            let mut st = slot.state.get();
            let _ = step(&mut st, PollEvent::MarkDirty);
            slot.state.set(st);
            slot.clean_cert.set(None);
        }
        return;
    }
    let translated_app_timer = app_next_timer
        .map(|due| translate_app_deadline(slot, snap.now, app_now, due));
    let next_vm_timer_at = merge_deadline(scan.earliest_deadline, translated_app_timer);
    sync_timer_wake(slot, snap.now, next_vm_timer_at, tx);
    let mut state = slot.state.get();
    let _ = step(&mut state, PollEvent::Settled {
        now: snap.now, next_vm_timer_at, next_dormant_at, watched_stamp: snap.watched_stamp,
        transcript_stamp: snap.transcript_stamp, session_signal_seq, active_render_anchor,
        epoch: exit_epoch, store_gen: exit_store_gen, wake_seq: exit_wake_seq,
        vm_fingerprint: scan.fingerprint, host_idle_clean, app_half_clean,
    });
    slot.state.set(state);
    slot.clean_cert.set(None);
}
