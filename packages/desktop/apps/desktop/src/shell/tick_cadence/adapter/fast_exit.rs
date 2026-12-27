//! Pre-`SpanBatch` atomic fast exit for certified quiet `tick::poll` frames.
//!
//! Reuses `CadenceCleanCert`'s lock-free `CadenceCertKey` and `cert_queues_clean` invariants,
//! adds exact idle/deadline guards for every unskipped scheduler system, `memory_reclaim::poll`,
//! `shell::perf::poll`, `run_preamble`, and `end_poll`, and skips `SpanBatch`, `run_preamble`
//! (`tx.unix_ms()`), `scheduler.clone()`, and `run_all_indexed` on intermediate frames within
//! `FAST_EXIT_INTERVAL_SECS` (`80 ms`) when zero wakes, mutations, input, or timers are due.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_feature_tick_cadence::browser::BrowserDormancy;
use opencode_feature_tick_cadence::cadence::{CadenceCells, FAST_EXIT_INTERVAL_SECS};
use opencode_feature_tick_cadence::cert::{CadenceCertKey, PreambleCache};
use opencode_feature_tick_cadence::skip_flags::FAST_EXIT_REQUIRED_SKIP_MASK;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_tick_cadence::skip_flags::SKIP_BROWSER_IDLE;
use rune::{Tracked, Tx};

use crate::App;
use crate::send_failed::OutboxReadiness;

/// Cached clock/scale snapshot applied when `tick::poll` takes the pre-`SpanBatch` fast exit.
#[derive(Clone, Copy)]
pub(crate) struct FastExitHit {
    pub(crate) device_scale: f32,
    pub(crate) now_ms: i64,
    pub(crate) redraw: bool,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
enum BrowserFastGate {
    /// Disconnected, zero-tab browser certified by `BrowserDormancy::Dormant`.
    Dormant,
    /// Connected zero-tab or background-tab browser with zero visible tabs, verified quiet by
    /// `is_browser_poll_quiet` at certification time with `poll_wake` folded into `next_due`.
    IdleBackground { console_ver: u64, parked_rpc: u64 },
}

#[derive(Clone, Copy)]
enum CertCheck {
    Valid,
    MissKeepCadence,
    MissInvalidateCadence,
}

#[derive(Clone, Copy)]
pub(crate) struct FastExitCert {
    base_clock: f64,
    last_seen_clock: f64,
    next_due: f64,
    base_now_ms: i64,
    max_now_ms: i64,
    device_scale: f32,
    tx_scale_bits: u32,
    zoom_bits: u32,
    #[cfg(not(target_arch = "wasm32"))]
    window_ver: u64,
    #[cfg(not(target_arch = "wasm32"))]
    browser: BrowserFastGate,
    window_visible: bool,
    checkout_ver: u64,
    picker_reads_rev: u64,
    skip_mask: u64,
    key: CadenceCertKey,
}

/// Explicit per-window state machine guarding `tick::poll`'s pre-`SpanBatch` fast exit.
#[derive(Clone, Copy, Default)]
pub(crate) enum FastExitState {
    #[default]
    Uncertified,
    Certified(FastExitCert),
}

#[inline]
fn fast_channels_clean(s: &App) -> bool {
    let side_flight_idle = s
        .kernel
        .slots
        .try_untracked(&crate::panels::SIDE)
        .is_none_or(|side| {
            matches!(
                side.pane_flight.get(),
                crate::panels::state::flight::PaneFlight::Idle
            ) && !side.any_slot_arming()
        });
    if !side_flight_idle
        || crate::view::sidebar::dock_arming(s)
        || Tracked::untracked(&s.timeline_fx.ends).has_gliding()
    {
        return false;
    }
    if !matches!(
        s.kernel.slots.try_untracked(&crate::events::TAIL_CHANGE),
        None | Some(crate::events::TailChange::None)
    ) {
        return false;
    }
    if crate::incoming::has_backlog_or_catch_up(s)
        || Tracked::untracked(&s.inbox)
            .as_ref()
            .is_some_and(crate::servers::runtime::InboxRx::has_pending)
        || crate::windows::peer::has_pending_events(Tracked::untracked(&s.store).as_ref())
        || s.has_pending_page_results()
        || crate::surfaces::mcp_apps::has_pending_work(s)
    {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if crate::updater::has_pending_wake() {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    if !crate::updater::web_updater_is_idle(s) {
        return false;
    }
    true
}

#[inline]
fn cert_still_valid(
    s: &App,
    now: f64,
    tx: &Tx,
    cert: &FastExitCert,
    pseq: u64,
    bseq: u64,
    dormancy: BrowserDormancy,
) -> CertCheck {
    if pseq != cert.key.parked_wake_seq
        || bseq != cert.key.host_inbox_mail_seq
        || rune::tracked::current_mutation_epoch() != cert.key.tracked_mutation_epoch
    {
        return CertCheck::MissInvalidateCadence;
    }
    if s.checkout.version() != cert.checkout_ver
        || s.jobs.has_mail_fast()
        || s.jobs.server.picker_reads.rev() != cert.picker_reads_rev
    {
        return CertCheck::MissKeepCadence;
    }
    let zoom_bits = s.effective_zoom_untracked().to_bits();
    if zoom_bits != cert.zoom_bits {
        return CertCheck::MissKeepCadence;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let browser_ok = match cert.browser {
            BrowserFastGate::Dormant => matches!(dormancy, BrowserDormancy::Dormant { .. }),
            BrowserFastGate::IdleBackground { console_ver, parked_rpc } => {
                !matches!(dormancy, BrowserDormancy::Dormant { .. })
                    && super::browser::is_idle_background_still_valid(s, console_ver, parked_rpc)
            }
        };
        if !browser_ok
            || !super::cert::is_cached_window_scale_synced(
                &s.kernel.slots,
                cert.window_ver,
                cert.tx_scale_bits,
                zoom_bits,
                cert.window_visible,
            )
        {
            return CertCheck::MissKeepCadence;
        }
    }
    if !fast_channels_clean(s)
        || matches!(
            Tracked::untracked(&s.unsent).parked_readiness(None, now),
            OutboxReadiness::ReadyNow
        )
        || !crate::shell::perf::can_fast_exit(s, now)
    {
        return CertCheck::MissKeepCadence;
    }
    if super::cert::capture_cert_key(s, tx, bseq, pseq, dormancy) != cert.key
        || !super::cert::cert_queues_clean(s, tx, cert.skip_mask)
    {
        return CertCheck::MissInvalidateCadence;
    }
    CertCheck::Valid
}

/// Attempts a pre-`SpanBatch` fast exit when `state` holds a valid quiet certificate covering
/// `now`, no immediate input, same-frame follow-up input, or wake arrived, and no timer or unskipped channel is due.
///
/// Requires `now > cert.last_seen_clock` so same-frame follow-up polls (`handler_ran` or
/// `tx.request_poll()`) always execute normally. Invalidates `state` on any miss, and also clears
/// `cadence`'s `CadenceCleanCert` when the miss proves `try_certified_hit` would fail, avoiding a
/// duplicate `capture_cert_key` / `cert_queues_clean` pass inside `poll.cadence`.
#[inline]
pub(crate) fn try_fast_exit(
    s: &App,
    now: f64,
    tx: &Tx,
    state: &Cell<FastExitState>,
    parked_wake_seq: &AtomicU64,
    host_inbox_mail_seq: &AtomicU64,
    cadence: &CadenceCells,
) -> Option<FastExitHit> {
    let FastExitState::Certified(cert) = state.get() else {
        return None;
    };
    let same_frame = now.to_bits() == cert.last_seen_clock.to_bits();
    let cadence_invalid = !now.is_finite()
        || (same_frame && tx.input_waiting())
        || tx.pressing()
        || tx.is_app_dragging()
        || !crate::tick::can_throttle(s)
        || crate::tick::is_resize_dragging(s)
        || tx.window_visible() != cert.window_visible;
    let quick_ok = !cadence_invalid
        && now > cert.last_seen_clock
        && now < cert.next_due
        && tx.scale().to_bits() == cert.tx_scale_bits;
    if !quick_ok {
        state.set(FastExitState::Uncertified);
        if cadence_invalid {
            cadence.invalidate_cert();
        }
        return None;
    }
    let pseq = parked_wake_seq.load(Ordering::Acquire);
    let bseq = host_inbox_mail_seq.load(Ordering::Acquire);
    let dormancy = cadence.browser_dormancy.get();
    match cert_still_valid(s, now, tx, &cert, pseq, bseq, dormancy) {
        CertCheck::Valid => {}
        CertCheck::MissKeepCadence => {
            state.set(FastExitState::Uncertified);
            return None;
        }
        CertCheck::MissInvalidateCadence => {
            state.set(FastExitState::Uncertified);
            cadence.invalidate_cert();
            return None;
        }
    }
    // Native wakes via `pose::on_frame_drawn`; `wasm32` has no `on_frame_drawn` sticky hook, so
    // consume the sticky-fade flip after all guards pass and report it directly as `redraw`.
    #[cfg(target_arch = "wasm32")]
    let redraw = crate::view::pose::poll_sticky_fade(s);
    #[cfg(not(target_arch = "wasm32"))]
    let redraw = false;
    if redraw {
        state.set(FastExitState::Uncertified);
    } else {
        state.set(FastExitState::Certified(FastExitCert {
            last_seen_clock: now,
            ..cert
        }));
    }
    cadence.advance_last_poll_at(now);
    let elapsed_ms = ((now - cert.base_clock) * 1000.0).max(0.0) as i64;
    let now_ms = cert
        .base_now_ms
        .saturating_add(elapsed_ms)
        .min(cert.max_now_ms);
    Some(FastExitHit {
        device_scale: cert.device_scale,
        now_ms,
        redraw,
    })
}

/// Certifies a pre-`SpanBatch` fast exit after a clean, zero-change `tick::poll` when
/// `CadenceCleanCert` is active in `PollMode::Quiet` with every quiet skip bit set and every
/// unskipped subsystem is idle with a strictly future earliest deadline.
pub(crate) fn try_certify_fast_exit(
    s: &App,
    now: f64,
    tx: &Tx,
    preamble: PreambleCache,
    cadence: &CadenceCells,
    pseq: u64,
    bseq: u64,
) -> FastExitState {
    if !now.is_finite() || !crate::tick::can_throttle(s) || crate::tick::is_resize_dragging(s) {
        return FastExitState::Uncertified;
    }
    let Some((cad_due, key, skip_mask)) = cadence.certified_quiet_due_and_key() else {
        return FastExitState::Uncertified;
    };
    let dormancy = cadence.browser_dormancy.get();
    #[cfg(not(target_arch = "wasm32"))]
    let browser_dormant = matches!(dormancy, BrowserDormancy::Dormant { .. });
    #[cfg(not(target_arch = "wasm32"))]
    let required_skip = if browser_dormant {
        FAST_EXIT_REQUIRED_SKIP_MASK
    } else {
        FAST_EXIT_REQUIRED_SKIP_MASK & !SKIP_BROWSER_IDLE
    };
    #[cfg(target_arch = "wasm32")]
    let required_skip = FAST_EXIT_REQUIRED_SKIP_MASK;
    if (skip_mask & required_skip) != required_skip {
        return FastExitState::Uncertified;
    }
    if pseq != key.parked_wake_seq
        || bseq != key.host_inbox_mail_seq
        || rune::tracked::current_mutation_epoch() != key.tracked_mutation_epoch
    {
        return FastExitState::Uncertified;
    }
    let Some(device_scale) = preamble.cached_device_scale() else {
        return FastExitState::Uncertified;
    };
    let window_visible = tx.window_visible();
    let tx_scale_bits = tx.scale().to_bits();
    let zoom_bits = s.effective_zoom_untracked().to_bits();
    #[cfg(not(target_arch = "wasm32"))]
    let window_ver = Tracked::version(&s.window);
    #[cfg(not(target_arch = "wasm32"))]
    if !super::cert::is_cached_window_scale_synced(
        &s.kernel.slots,
        window_ver,
        tx_scale_bits,
        zoom_bits,
        window_visible,
    ) {
        return FastExitState::Uncertified;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let (browser, browser_due) = if browser_dormant {
        (BrowserFastGate::Dormant, f64::INFINITY)
    } else {
        let Some((console_ver, parked_rpc, due)) =
            super::browser::idle_background_fast_exit(s, now)
        else {
            return FastExitState::Uncertified;
        };
        (BrowserFastGate::IdleBackground { console_ver, parked_rpc }, due)
    };
    let base_now_ms = *s.now_ms;
    let rem_ms = 1_000 - base_now_ms.rem_euclid(1_000);
    let max_now_ms = base_now_ms.saturating_add(rem_ms - 1);
    let sec_due = now + (rem_ms as f64) * 1e-3 - 0.002;
    let Some(mem_due) = crate::shell::memory_reclaim::fast_exit_next_due(s, now) else {
        return FastExitState::Uncertified;
    };
    let Some(pages_due) = s.pages_fast_exit_due(now) else {
        return FastExitState::Uncertified;
    };
    let mut next_due = (now + FAST_EXIT_INTERVAL_SECS)
        .min(cad_due)
        .min(sec_due)
        .min(mem_due)
        .min(pages_due);
    #[cfg(not(target_arch = "wasm32"))]
    {
        next_due = next_due.min(browser_due);
    }
    if let Some(wait) = Tracked::untracked(&s.stops).next_timeout(base_now_ms) {
        next_due = next_due.min(now + wait - 0.002);
    }
    match Tracked::untracked(&s.unsent).parked_readiness(None, now) {
        OutboxReadiness::Idle => {}
        OutboxReadiness::DueClock(due) => {
            next_due = next_due.min(due - 1e-4);
        }
        OutboxReadiness::ReadyNow => return FastExitState::Uncertified,
    }
    if !next_due.is_finite() || next_due <= now + 1e-4 {
        return FastExitState::Uncertified;
    }
    let checkout_ver = s.checkout.version();
    let starts = Tracked::untracked(&s.queue.starts);
    let active_srv = crate::servers::runtime::active(s);
    let queue_idle = !starts.header_armed()
        && !starts.has_any_rollback()
        && matches!(
            Tracked::untracked(&s.queue.submit).state,
            crate::submit::State::Idle
        )
        && s.kernel
            .slots
            .try_untracked(&crate::queue::QUEUE_OPS)
            .is_none_or(|q| q.for_server(active_srv).is_empty() && !q.card.is_flying());
    let unskipped_idle = queue_idle
        && s.jobs
            .is_idle_for_fast_exit(key.tracked_mutation_epoch, checkout_ver)
        && Tracked::untracked(&s.fixture_run.playback).is_empty()
        && matches!(
            s.recent_reload,
            crate::recent_page::Reload::Idle | crate::recent_page::Reload::BeforeFirstPage
        )
        && !s.has_sent_picks()
        && !crate::start_location::has_pending_new_session(s)
        && *Tracked::untracked(&s.route) != crate::Route::Home
        && !*Tracked::untracked(&s.gestures.home_open)
        && !crate::key_sequence::is_pending(s)
        && crate::connect::split::is_idle(s)
        && crate::find::split::is_idle(s)
        && crate::glitch::split_is_idle(s)
        && crate::model_picker::split::is_idle(s)
        && !crate::plugin_host::runtime::engine::needs_poll(s)
        && fast_channels_clean(s)
        && crate::shell::perf::can_fast_exit(s, now)
        && super::cert::capture_cert_key(s, tx, bseq, pseq, dormancy) == key
        && super::cert::cert_queues_clean(s, tx, skip_mask);
    if !unskipped_idle {
        return FastExitState::Uncertified;
    }
    FastExitState::Certified(FastExitCert {
        base_clock: now,
        last_seen_clock: now,
        next_due,
        base_now_ms,
        max_now_ms,
        device_scale,
        tx_scale_bits,
        zoom_bits,
        #[cfg(not(target_arch = "wasm32"))]
        window_ver,
        #[cfg(not(target_arch = "wasm32"))]
        browser,
        window_visible,
        checkout_ver,
        picker_reads_rev: s.jobs.server.picker_reads.rev(),
        skip_mask,
        key,
    })
}
