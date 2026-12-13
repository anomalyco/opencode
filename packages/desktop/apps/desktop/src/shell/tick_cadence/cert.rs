//! Tick preamble caches (`view_scale`, `sync_history`, whole-second `advance_clocks`), atomic
//! waker sequence wrappers (`parked_wake_seq`, `host_inbox_mail_seq`), and the explicit
//! [`CadenceCertState`] (`Uncertified` / `Certified`) O(1) clean-frame certificate.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Tracked, Tx, Waker};

use super::background::BgServerCadence;
use super::browser::{BrowserDormancy, dormancy_sig};
use super::inputs::str_hash;
use super::rpc::{LINE_REVEAL_EARLY_WAKE_GUARD, LINE_REVEAL_MAX_ARMED_SPAN};
#[cfg(not(target_arch = "wasm32"))]
use super::skip_flags::{SKIP_BROWSER_IDLE, SKIP_BROWSER_RPC_QUIET};
use super::skip_flags::{
    SKIP_BG_SERVERS_QUIESCENT, SKIP_FILES_QUIET, SKIP_HOME_IDLE, SKIP_LAYOUT_QUIET,
    SKIP_LINE_REVEAL_QUIET, SKIP_PLUGINS_QUIET, SKIP_SWITCHER_IDLE, SKIP_TERMINAL_QUIET,
    SKIP_TIMELINE_QUIET,
};
use super::timeline::TimelineQuiet;
use super::{
    CadencePreSnap, PollCadence, PollCadenceDecision, PollMode, QUIET_FULL_INTERVAL_SECS,
    WakeEffect, advance_clocks,
};
use crate::App;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ScaleKey {
    window_ver: u64,
    live_scale_bits: u32,
    window_scale_bits: u32,
    settings_ver: u64,
    zoom_bits: u32,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct HistoryKey {
    route_ver: u64,
    settings_open: bool,
    settings_pages_ver: u64,
    opening_ver: u64,
    nav_ver: u64,
}

/// Explicit pre-stream dock face state paired with a reusable buffer so active docks avoid
/// allocating `Option<String>` twice per streaming frame.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum DockFacePresence {
    #[default]
    Empty,
    Shown,
}

#[derive(Default)]
pub(crate) struct DockFaceSnap {
    state: DockFacePresence,
    buf: String,
}

impl DockFaceSnap {
    pub(crate) fn capture(&mut self, current: Option<&str>) {
        match current {
            Some(id) => {
                self.state = DockFacePresence::Shown;
                if self.buf != id {
                    self.buf.clear();
                    self.buf.push_str(id);
                }
            }
            None => {
                self.state = DockFacePresence::Empty;
                if self.buf.capacity() > 0 {
                    self.buf = String::new();
                }
            }
        }
    }

    pub(crate) fn take_changed(&mut self, current: Option<&str>) -> bool {
        let asked = (self.state == DockFacePresence::Shown).then_some(self.buf.as_str());
        self.state = DockFacePresence::Empty;
        current != asked
    }
}

/// Untracked per-window preamble caches stored inside `TickFrame` (`Cell<PreambleCache>`).
#[derive(Clone, Copy, Default)]
pub(crate) struct PreambleCache {
    scale: Option<(ScaleKey, f32)>,
    history: Option<HistoryKey>,
    last_clock_sec: Option<i64>,
    inbox_wake_wrap: (usize, u64),
    #[cfg(not(target_arch = "wasm32"))]
    browser_wake_wrap: (usize, u64),
}

/// Wraps `s.launch.inbox_wake` once whenever a fresh waker is installed so every parked
/// `EventHub` / `InboxRx` / server wake bumps `parked_wake_seq` atomically.
pub(crate) fn ensure_wrapped_inbox_wake(
    cache: &mut PreambleCache,
    s: &mut App,
    parked_wake_seq: &Arc<AtomicU64>,
) {
    let (prev_ptr, prev_ver) = cache.inbox_wake_wrap;
    let launch_ver = Tracked::version(&s.launch);
    if prev_ptr != 0 && prev_ver == launch_ver {
        return;
    }
    let next = Tracked::untracked(&s.launch)
        .inbox_wake
        .as_ref()
        .map(|w| (Arc::as_ptr(w).cast::<()>() as usize, w.clone()));
    match next {
        Some((ptr, orig)) if ptr != prev_ptr => {
            let seq = Arc::clone(parked_wake_seq);
            let wrapped: Waker = Arc::new(move || {
                seq.fetch_add(1, Ordering::Release);
                orig();
            });
            let wrapped_ptr = Arc::as_ptr(&wrapped).cast::<()>() as usize;
            s.launch.inbox_wake = Some(wrapped);
            cache.inbox_wake_wrap = (wrapped_ptr, Tracked::version(&s.launch));
        }
        Some((ptr, _)) => cache.inbox_wake_wrap = (ptr, launch_ver),
        None => cache.inbox_wake_wrap = (0, launch_ver),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn ensure_wrapped_browser_waker(
    cache: &mut PreambleCache,
    s: &mut App,
    host_inbox_mail_seq: &Arc<AtomicU64>,
) {
    let (prev_ptr, prev_ver) = cache.browser_wake_wrap;
    let browser_ver = Tracked::version(&s.workspace_panes.browser);
    if prev_ptr != 0 && prev_ver == browser_ver {
        return;
    }
    let next = Tracked::untracked(&s.workspace_panes.browser).host.message_waker();
    match next {
        Some(orig) => {
            let ptr = Arc::as_ptr(&orig).cast::<()>() as usize;
            if ptr != prev_ptr {
                let seq = Arc::clone(host_inbox_mail_seq);
                let wrapped: Waker = Arc::new(move || {
                    seq.fetch_add(1, Ordering::Release);
                    orig();
                });
                let wrapped_ptr = Arc::as_ptr(&wrapped).cast::<()>() as usize;
                s.workspace_panes.browser.host.set_message_waker(wrapped);
                cache.browser_wake_wrap = (wrapped_ptr, Tracked::version(&s.workspace_panes.browser));
            } else {
                cache.browser_wake_wrap = (ptr, browser_ver);
            }
        }
        None => cache.browser_wake_wrap = (0, browser_ver),
    }
}

/// Runs the cached `tick::poll` preamble (waker wrapping, device scale, `sync_history`, raw clock
/// snapshots, whole-second `advance_clocks` floor check, `demo::poll`, watch-stage focus clear).
/// Returns `true` when `NOW_SECOND` published a new second.
pub(crate) fn run_preamble(
    cache: &mut PreambleCache,
    s: &mut App,
    now: f64,
    parked_wake_seq: &Arc<AtomicU64>,
    host_inbox_mail_seq: &Arc<AtomicU64>,
) -> bool {
    ensure_wrapped_inbox_wake(cache, s, parked_wake_seq);
    #[cfg(not(target_arch = "wasm32"))]
    ensure_wrapped_browser_waker(cache, s, host_inbox_mail_seq);
    #[cfg(target_arch = "wasm32")]
    let _ = host_inbox_mail_seq;

    let win = Tracked::untracked(&s.window);
    let live_scale_bits = crate::windows::handle(&win.id)
        .and_then(|h| h.scale().map(|sc| (sc as f32).to_bits()))
        .unwrap_or(0);
    let skey = ScaleKey {
        window_ver: Tracked::version(&s.window),
        live_scale_bits,
        window_scale_bits: win.scale.to_bits(),
        settings_ver: Tracked::version(&s.settings),
        zoom_bits: s.effective_zoom_untracked().to_bits(),
    };
    let scale = match cache.scale {
        Some((prev, cached)) if prev == skey => cached,
        _ => {
            let fresh = crate::windows::view_scale(s);
            cache.scale = Some((skey, fresh));
            fresh
        }
    };
    session_view::scroller::set_device_scale(scale);
    // Raw snapshots: a timer/worker wake alone must not invalidate every clock reader.
    *s.clock = now;
    let hkey = HistoryKey {
        route_ver: Tracked::version(&s.route),
        settings_open: s.settings_open(),
        settings_pages_ver: s
            .kernel
            .slots
            .try_tracked(&crate::settings::SETTINGS_PAGES)
            .map_or(0, Tracked::version),
        opening_ver: Tracked::version(&s.opening),
        nav_ver: Tracked::version(&s.nav),
    };
    if cache.history != Some(hkey) {
        s.sync_history();
        cache.history = Some(HistoryKey { nav_ver: Tracked::version(&s.nav), ..hkey });
    }
    let now_ms = if s.live() {
        crate::wall_ms()
    } else {
        *s.fixture_run.base_ms + (now * 1000.0) as i64
    };
    *s.now_ms = now_ms;
    let sec = now_ms.div_euclid(1_000);
    let second_ticked = if cache.last_clock_sec == Some(sec) {
        false
    } else {
        cache.last_clock_sec = Some(sec);
        advance_clocks(s, now_ms)
    };
    crate::demo::poll(s);
    // The morph loop is for watching: the composer it lands on doesn't take the keys.
    if s.fixture_run.stage.is_some_and(|st| st.watch()) {
        s.composer.focused = false;
    }
    second_ticked
}

/// Complete non-tracked + epoch key guarding [`CadenceCleanCert`] so any state, wake, focus,
/// plugin, browser, server, or MCP change invalidates the certificate in O(1) (`0 ms`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct CadenceCertKey {
    tracked_mutation_epoch: (u64, u64),
    plugin_epoch: u64,
    contrib_epoch: u64,
    wake_seq: u64,
    media_wake_seq: u64,
    host_inbox_mail_seq: u64,
    focus_hash: u64,
    narrow_view_hash: u64,
    browser_dormancy_sig: u64,
    parked_wake_seq: u64,
    render_anchor: (u64, bool),
    active_anchor: u64,
    active_renderer: rune::RendererKind,
    render_tier: Option<rune::RenderTier>,
    servers: (u64, u64, u64, u64, u64),
    aux_epochs: [u64; 10],
    flags: u32,
}

#[derive(Clone, Copy)]
pub(super) struct CadenceCleanCert {
    mode: PollMode,
    last_full_at_bits: u64,
    next_due_clock: f64,
    key: CadenceCertKey,
    cached_decision: PollCadenceDecision,
    cached_pre: CadencePreSnap,
}

/// Explicit per-window O(1) cadence clean-frame certificate state machine.
#[derive(Clone, Copy, Default)]
pub(super) enum CadenceCertState {
    #[default]
    Uncertified,
    Certified(CadenceCleanCert),
}

#[derive(Clone, Copy)]
pub(super) enum CadenceCertEvent {
    Certify(CadenceCleanCert),
    Invalidate,
}

#[inline]
pub(super) fn step_cadence_cert(state: &mut CadenceCertState, event: CadenceCertEvent) {
    *state = match event {
        CadenceCertEvent::Certify(cert) => CadenceCertState::Certified(cert),
        CadenceCertEvent::Invalidate => CadenceCertState::Uncertified,
    };
}

#[inline]
fn capture_cert_key(
    s: &App,
    tx: &Tx,
    host_inbox_mail_seq: u64,
    parked_wake_seq: u64,
    dormancy: BrowserDormancy,
) -> CadenceCertKey {
    let plugins = Tracked::untracked(&s.plugins);
    #[cfg(not(target_arch = "wasm32"))]
    let (conn_ver, outbound_ver) = s.browser_rpc_cert_epochs();
    #[cfg(target_arch = "wasm32")]
    let (conn_ver, outbound_ver) = (0_u64, 0_u64);
    #[cfg(not(target_arch = "wasm32"))]
    let sidecar_pub = crate::servers::sidecar::published_version();
    #[cfg(target_arch = "wasm32")]
    let sidecar_pub = 0_u64;
    #[cfg(not(target_arch = "wasm32"))]
    let egg_cap = crate::egg::sound::capturing();
    #[cfg(target_arch = "wasm32")]
    let egg_cap = false;
    let flags = u32::from(tx.window_visible())
        | (u32::from(plugins.window_blurred.get()) << 1)
        | (u32::from(plugins.dark.get()) << 2)
        | (u32::from(plugins.asked.get()) << 3)
        | (u32::from(crate::rune_mcp::has_pending_mail(s)) << 4)
        | (u32::from(crate::storage::is_ready()) << 5)
        | (u32::from(crate::menubar::is_active()) << 6)
        | (u32::from(crate::updater::shared_enabled()) << 7)
        | (u32::from(crate::launch::trace::held().is_some()) << 8)
        | (u32::from(crate::launch::onboarding::is_pending()) << 9)
        | (u32::from(egg_cap) << 10)
        | (u32::from(session_view::timeline::projection_climbing()) << 11)
        | (u32::from(opencode_code_view::any_pending_docs()) << 12)
        | (u32::from(s.plugin_has_running_app_half()) << 13)
        | (u32::from(crate::dictation::needs_poll(s)) << 14)
        | (u32::from(s.persists()) << 15)
        | (u32::from(s.narrow()) << 16)
        | (u32::from(session_view::TimelineHost::software_decorative_reduced(s)) << 17);
    CadenceCertKey {
        tracked_mutation_epoch: rune::tracked::current_mutation_epoch(),
        plugin_epoch: crate::plugin_host::epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        wake_seq: plugins.wake_seq.load(Ordering::Acquire),
        media_wake_seq: plugins.media_wake_seq.load(Ordering::Acquire),
        host_inbox_mail_seq,
        focus_hash: str_hash(tx.focused()),
        narrow_view_hash: str_hash(Some(s.narrow_view())),
        browser_dormancy_sig: dormancy_sig(s, host_inbox_mail_seq, dormancy),
        parked_wake_seq,
        render_anchor: crate::plugin_host::services::timeline::render_anchor_state(s),
        active_anchor: crate::plugin_host::services::timeline::active_anchor_stamp(s),
        active_renderer: s.active_renderer(),
        render_tier: s.render_tier(),
        servers: crate::plugin_host::services::servers_version_parts(s),
        aux_epochs: [
            crate::plugin_host::signal_epoch(),
            crate::plugin_host::services::store::generation(),
            crate::plugin_host::runtime::dormant::goal_epoch(s),
            crate::view::tab_preview::wake_epoch(s),
            crate::rune_mcp::tools::generation(),
            conn_ver,
            outbound_ver,
            crate::updater::revision_untracked(s)
                ^ opencode_kit::model::project_sandboxes_version().rotate_left(29),
            crate::themes::generation()
                ^ (crate::themes::active() as u64).rotate_left(17)
                ^ (opencode_i18n::I18N.locale_untracked() as u64).rotate_left(33),
            crate::plugin_host::services::app_meta::host_window_closed_seq()
                ^ crate::plugin_host::services::app_meta::workspace_removed_seq().rotate_left(19)
                ^ sidecar_pub.rotate_left(41),
        ],
        flags,
    }
}

#[inline]
fn cert_queues_clean(s: &App, tx: &Tx, skip_mask: u64, dormancy: BrowserDormancy) -> bool {
    let sl = &s.kernel.slots;
    if (skip_mask & SKIP_PLUGINS_QUIET) != 0 {
        let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
        if !s.plugin_cert_queues_clean(focused_pill) {
            return false;
        }
    }
    if (skip_mask & SKIP_FILES_QUIET) != 0
        && sl
            .try_tracked(&crate::files::FILES)
            .is_some_and(|t| !Tracked::untracked(t).is_certifiable_quiet(Tracked::version(t)))
    {
        return false;
    }
    if (skip_mask & SKIP_TERMINAL_QUIET) != 0
        && sl
            .try_untracked(&crate::terminal::TERMINAL)
            .is_some_and(|t| t.dirty_flag.load(Ordering::Acquire))
    {
        return false;
    }
    if (skip_mask & SKIP_LAYOUT_QUIET) != 0
        && !*Tracked::untracked(&s.sidebar_open)
        && sl
            .try_untracked(&crate::layout_state::PEEK_INPUT)
            .is_some_and(|pi| !pi.queued.borrow().is_empty())
    {
        return false;
    }
    if (skip_mask & SKIP_HOME_IDLE) != 0
        && sl
            .try_untracked(&crate::view::home::list::HOME_HOVER)
            .is_some_and(crate::view::home::list::HomeHover::is_scrolling)
    {
        return false;
    }
    if (skip_mask & SKIP_SWITCHER_IDLE) != 0 && s.session_search.has_pending_work() {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if (skip_mask & SKIP_BROWSER_IDLE) != 0 && !matches!(dormancy, BrowserDormancy::Dormant { .. }) {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = dormancy;
    true
}

/// Attempts an O(1) certified hit on `PollMode::Quiet` / `SameFrame` frames when every key,
/// atomic wake sequence, interior-mutable queue, and `next_due_clock` deadline remains valid.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_certified_hit(
    cert_state: &mut CadenceCertState,
    cadence: &mut PollCadence,
    s: &App,
    now: f64,
    throttle: bool,
    dragging: bool,
    immediate_input: bool,
    input_waiting: bool,
    host_inbox_mail_seq: u64,
    parked_wake_seq: u64,
    dormancy: BrowserDormancy,
    tx: &Tx,
) -> Option<(PollCadenceDecision, CadencePreSnap)> {
    let CadenceCertState::Certified(cert) = *cert_state else {
        return None;
    };
    if !throttle || dragging || immediate_input || input_waiting || !now.is_finite() || now >= cert.next_due_clock {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    }
    let PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, gates, wake } = *cadence else {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    };
    if last_full_at.to_bits() != cert.last_full_at_bits {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    }
    let same_frame = now.to_bits() == last_poll_at.to_bits();
    let want_mode = if same_frame { PollMode::SameFrame } else { PollMode::Quiet };
    if want_mode != cert.mode || (want_mode == PollMode::Quiet && now < last_poll_at) {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    }
    if capture_cert_key(s, tx, host_inbox_mail_seq, parked_wake_seq, dormancy) != cert.key
        || !cert_queues_clean(s, tx, cert.cached_decision.skip_mask, dormancy)
    {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    }
    if want_mode == PollMode::Quiet {
        *cadence = PollCadence::Active { last_full_at, last_poll_at: now, last_full_stamp, gates, wake };
    }
    Some((cert.cached_decision, cert.cached_pre))
}

/// Certifies a clean `Quiet` / `SameFrame` tick after completion, computing the exact earliest
/// `next_due_clock` across all active timers so no deadline or wake can ever be skipped.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_certify(
    cert_state: &mut CadenceCertState,
    cadence: PollCadence,
    timeline_quiet: TimelineQuiet,
    bg_cadence: BgServerCadence,
    dormancy: BrowserDormancy,
    s: &App,
    now: f64,
    decision: PollCadenceDecision,
    pre: CadencePreSnap,
    host_inbox_mail_seq: u64,
    parked_wake_seq: u64,
    tx: &Tx,
) {
    let PollCadence::Active { last_full_at, .. } = cadence else {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    };
    if !matches!(decision.mode, PollMode::Quiet | PollMode::SameFrame) || !now.is_finite() {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    if decision.mode == PollMode::Quiet && !matches!(timeline_quiet, TimelineQuiet::Quiet { .. }) {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    let window_end = last_full_at + QUIET_FULL_INTERVAL_SECS;
    let mut next_due = window_end - 1e-4;
    if next_due <= now + 1e-4 {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    let skip_mask = decision.skip_mask;
    if !cert_queues_clean(s, tx, skip_mask, dormancy) {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    let sl = &s.kernel.slots;
    if (skip_mask & (SKIP_TIMELINE_QUIET | SKIP_LINE_REVEAL_QUIET)) != 0
        && let Some(lr_due) = Tracked::untracked(&s.timeline_fx.line_hold).next_wake_due()
    {
        if lr_due - now > LINE_REVEAL_MAX_ARMED_SPAN {
            step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
            return;
        }
        next_due = next_due.min(lr_due - LINE_REVEAL_EARLY_WAKE_GUARD);
    }
    if (skip_mask & SKIP_TIMELINE_QUIET) != 0 {
        let store = Tracked::untracked(&s.composer_ext.attach.store);
        let delta_ms = ((window_end - now).max(0.0) * 1000.0).ceil() as i64;
        let window_end_ms = (*s.now_ms).saturating_add(delta_ms);
        let any_window_timer = crate::working::has_due_timer(s, window_end)
            || crate::background::has_due_timer(s, window_end_ms)
            || Tracked::untracked(&s.timeline_fx.expanded).has_due_timer(window_end)
            || sl.try_untracked(&crate::agent_rows::AGENT_ROWS).is_some_and(|ar| ar.has_due_timer(window_end))
            || sl.try_untracked(&crate::todos::TODO_TICKS).is_some_and(|t| t.has_active_fills(now) || t.has_active_fills(window_end))
            || sl.try_untracked(&crate::subagents::SHELLS).is_some_and(|sh| !sh.timers_quiet(window_end_ms, window_end))
            || store.viewing.is_some()
            || store.zoom.gliding()
            || store.has_active_playback();
        if any_window_timer {
            step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
            return;
        }
    }
    if let Some(side) = sl.try_untracked(&crate::panels::SIDE)
        && let crate::panels::EdgeFlight::Flying { until } = side.edge_flight
    {
        next_due = next_due.min(until);
    }
    if let Some(due) = sl.try_untracked(&crate::layout_state::SIDEBAR_A11Y_DEFER).and_then(|d| d.due()) {
        next_due = next_due.min(due);
    }
    if let Some(due) = sl.try_untracked(&crate::layout_state::SIDEBAR_WIDTH_HOLD).and_then(|h| h.due()) {
        next_due = next_due.min(due);
    }
    if !*Tracked::untracked(&s.sidebar_open)
        && let Some(due) = sl.try_untracked(&crate::layout_state::PEEK).and_then(|p| p.due())
    {
        next_due = next_due.min(due);
    }
    if let Some(due) = crate::rune_mcp::next_defer_due(s) {
        next_due = next_due.min(due - 1e-4);
    }
    if (skip_mask & SKIP_BG_SERVERS_QUIESCENT) != 0 {
        next_due = next_due.min(bg_cadence.next_due_clock());
    }
    if (skip_mask & SKIP_PLUGINS_QUIET) != 0 {
        let Some(p_due) = s.plugin_quiescent_clean_due() else {
            step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
            return;
        };
        next_due = next_due.min(p_due - 1e-6);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if (skip_mask & SKIP_BROWSER_RPC_QUIET) != 0 {
        let Some(b_due) = s.browser_rpc_next_due_clock(now) else {
            step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
            return;
        };
        next_due = next_due.min(b_due - 1e-3);
    }
    if next_due <= now + 1e-4 {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    let key = capture_cert_key(s, tx, host_inbox_mail_seq, parked_wake_seq, dormancy);
    // Do not certify if any async waker or tracked cell raced between `begin` and `finish`.
    if key.tracked_mutation_epoch != pre.tracked_epoch
        || key.plugin_epoch != pre.plugin_epoch
        || key.contrib_epoch != pre.contrib_epoch
        || key.wake_seq != pre.wake_seq
        || key.media_wake_seq != pre.media_wake_seq
        || key.host_inbox_mail_seq != pre.host_inbox_mail_seq
        || key.parked_wake_seq != pre.parked_wake_seq
    {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    let cached_decision = PollCadenceDecision { wake: WakeEffect::None, ..decision };
    step_cadence_cert(
        cert_state,
        CadenceCertEvent::Certify(CadenceCleanCert {
            mode: decision.mode,
            last_full_at_bits: last_full_at.to_bits(),
            next_due_clock: next_due,
            key,
            cached_decision,
            cached_pre: pre,
        }),
    );
}