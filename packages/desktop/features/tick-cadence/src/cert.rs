//! Tick preamble caches (`view_scale`, `sync_history`, whole-second clock advance), atomic
//! waker sequence wrappers (`parked_wake_seq`, `host_inbox_mail_seq`), and the explicit
//! [`CadenceCertState`] (`Uncertified` / `Certified`) O(1) clean-frame certificate.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Tx, Waker};

use super::background::BgServerCadence;
use super::browser::BrowserDormancy;
use super::cadence::{
    CadencePreSnap, PollCadence, PollCadenceDecision, PollMode, QUIET_FULL_INTERVAL_SECS,
    WakeEffect,
};
use super::host::{TickCadenceHost, WakerTarget};
use super::skip_flags::SKIP_BG_SERVERS_QUIESCENT;
#[cfg(not(target_arch = "wasm32"))]
use super::skip_flags::SKIP_BROWSER_IDLE;
use super::timeline::TimelineQuiet;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct ScaleKey {
    pub window_ver: u64,
    pub live_scale_bits: u32,
    pub window_scale_bits: u32,
    pub settings_ver: u64,
    pub zoom_bits: u32,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryKey {
    pub route_ver: u64,
    pub settings_open: bool,
    pub settings_pages_ver: u64,
    pub opening_ver: u64,
    pub nav_ver: u64,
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
pub struct DockFaceSnap {
    state: DockFacePresence,
    buf: String,
}

impl DockFaceSnap {
    pub fn capture(&mut self, current: Option<&str>) {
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

    pub fn take_changed(&mut self, current: Option<&str>) -> bool {
        let asked = (self.state == DockFacePresence::Shown).then_some(self.buf.as_str());
        self.state = DockFacePresence::Empty;
        current != asked
    }
}

/// Untracked per-window preamble caches stored inside `TickFrame` (`Cell<PreambleCache>`).
#[derive(Clone, Copy, Default)]
pub struct PreambleCache {
    scale: Option<(ScaleKey, f32)>,
    history: Option<HistoryKey>,
    last_clock_sec: Option<i64>,
    inbox_wake_wrap: (usize, u64),
    #[cfg(not(target_arch = "wasm32"))]
    browser_wake_wrap: (usize, u64),
}

impl PreambleCache {
    /// Returns the cached logical device scale recorded by `sync_preamble`, if primed.
    #[inline]
    pub const fn cached_device_scale(self) -> Option<f32> {
        match self.scale {
            Some((_, scale)) => Some(scale),
            None => None,
        }
    }

    /// True when the cached wrapped wakers are already installed for `(launch_ver, browser_ver)`,
    /// letting steady polls skip cloning the atomic wake-sequence `Arc`s.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub const fn wakers_current(self, launch_ver: u64, browser_ver: u64) -> bool {
        self.inbox_wake_wrap.0 != 0
            && self.inbox_wake_wrap.1 == launch_ver
            && self.browser_wake_wrap.0 != 0
            && self.browser_wake_wrap.1 == browser_ver
    }

    /// True when the cached inbox waker wrapper is already installed for `launch_ver`.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub const fn wakers_current(self, launch_ver: u64, _browser_ver: u64) -> bool {
        self.inbox_wake_wrap.0 != 0 && self.inbox_wake_wrap.1 == launch_ver
    }

    /// Runs `host.sync_preamble` without re-checking or cloning wrapped wakers.
    /// Call only when [`Self::wakers_current`] returned `true`.
    #[inline]
    pub fn sync_without_wakers(
        &mut self,
        host: &mut dyn TickCadenceHost,
        now: f64,
        tx: &Tx,
    ) -> bool {
        host.sync_preamble(
            now,
            tx,
            &mut self.scale,
            &mut self.history,
            &mut self.last_clock_sec,
        )
    }
}

/// Wraps `orig` in a [`Waker`] that bumps `seq` (`Ordering::Release`) before invoking `orig`,
/// returning `(wrapped, pointer_tag)`.
pub fn wrap_waker(orig: Waker, seq: &Arc<AtomicU64>) -> (Waker, usize) {
    let seq = Arc::clone(seq);
    let wrapped: Waker = Arc::new(move || {
        seq.fetch_add(1, Ordering::Release);
        orig();
    });
    let ptr = Arc::as_ptr(&wrapped).cast::<()>() as usize;
    (wrapped, ptr)
}

/// Wraps the host's inbox waker once whenever a fresh waker is installed so every parked
/// `EventHub` / `InboxRx` / server wake bumps `parked_wake_seq` atomically.
pub fn ensure_wrapped_inbox_wake(
    cache: &mut PreambleCache,
    host: &mut dyn TickCadenceHost,
    parked_wake_seq: &Arc<AtomicU64>,
) {
    cache.inbox_wake_wrap =
        host.ensure_wrapped_waker(WakerTarget::Inbox, cache.inbox_wake_wrap, parked_wake_seq);
}

/// Runs the cached `tick::poll` preamble (waker wrapping, device scale, `sync_history`, raw clock
/// snapshots, whole-second clock floor check, demo poll, watch-stage focus clear).
/// Returns `true` when `NOW_SECOND` published a new second.
pub fn run_preamble(
    cache: &mut PreambleCache,
    host: &mut dyn TickCadenceHost,
    now: f64,
    tx: &Tx,
    parked_wake_seq: &Arc<AtomicU64>,
    host_inbox_mail_seq: &Arc<AtomicU64>,
) -> bool {
    ensure_wrapped_inbox_wake(cache, host, parked_wake_seq);
    #[cfg(not(target_arch = "wasm32"))]
    {
        cache.browser_wake_wrap = host.ensure_wrapped_waker(
            WakerTarget::Browser,
            cache.browser_wake_wrap,
            host_inbox_mail_seq,
        );
    }
    #[cfg(target_arch = "wasm32")]
    let _ = host_inbox_mail_seq;
    host.sync_preamble(
        now,
        tx,
        &mut cache.scale,
        &mut cache.history,
        &mut cache.last_clock_sec,
    )
}

/// Complete non-tracked + epoch key guarding [`CadenceCleanCert`] so any state, wake, focus,
/// plugin, browser, server, or MCP change invalidates the certificate in O(1) (`0 ms`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CadenceCertKey {
    pub tracked_mutation_epoch: (u64, u64),
    pub plugin_epoch: u64,
    pub contrib_epoch: u64,
    pub wake_seq: u64,
    pub media_wake_seq: u64,
    pub host_inbox_mail_seq: u64,
    pub focus_hash: u64,
    pub narrow_view_hash: u64,
    pub browser_dormancy_sig: u64,
    pub parked_wake_seq: u64,
    pub render_anchor: (u64, bool),
    pub active_anchor: u64,
    pub active_renderer: rune::RendererKind,
    pub render_tier: Option<rune::RenderTier>,
    pub servers: (u64, u64, u64, u64, u64),
    pub aux_epochs: [u64; 10],
    pub flags: u32,
}

#[derive(Clone, Copy)]
pub struct CadenceCleanCert {
    mode: PollMode,
    last_full_at_bits: u64,
    next_due_clock: f64,
    key: CadenceCertKey,
    cached_decision: PollCadenceDecision,
    cached_pre: CadencePreSnap,
}

/// Explicit per-window O(1) cadence clean-frame certificate state machine.
#[derive(Clone, Copy, Default)]
pub enum CadenceCertState {
    #[default]
    Uncertified,
    Certified(CadenceCleanCert),
}

impl CadenceCertState {
    /// Returns `(next_due_clock, key, skip_mask)` when a `PollMode::Quiet` clean-frame
    /// certificate is active.
    #[inline]
    pub fn certified_quiet_due_and_key(&self) -> Option<(f64, CadenceCertKey, u64)> {
        match *self {
            Self::Certified(cert) if cert.mode == PollMode::Quiet => {
                Some((cert.next_due_clock, cert.key, cert.cached_decision.skip_mask))
            }
            Self::Uncertified | Self::Certified(_) => None,
        }
    }
}

#[derive(Clone, Copy)]
pub enum CadenceCertEvent {
    Certify(CadenceCleanCert),
    Invalidate,
}

#[inline]
pub fn step_cadence_cert(state: &mut CadenceCertState, event: CadenceCertEvent) {
    *state = match event {
        CadenceCertEvent::Certify(cert) => CadenceCertState::Certified(cert),
        CadenceCertEvent::Invalidate => CadenceCertState::Uncertified,
    };
}

#[inline]
fn cert_queues_clean(
    host: &dyn TickCadenceHost,
    tx: &Tx,
    skip_mask: u64,
    dormancy: BrowserDormancy,
) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    if (skip_mask & SKIP_BROWSER_IDLE) != 0 && !matches!(dormancy, BrowserDormancy::Dormant { .. })
    {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = dormancy;
    host.cert_queues_clean(tx, skip_mask)
}

/// Attempts an O(1) certified hit on `PollMode::Quiet` / `SameFrame` frames when every key,
/// atomic wake sequence, interior-mutable queue, and `next_due_clock` deadline remains valid.
/// Matches `step_poll_begin` by rejecting `input_waiting` only on same-frame follow-up polls.
#[allow(clippy::too_many_arguments)]
pub fn try_certified_hit(
    cert_state: &mut CadenceCertState,
    cadence: &mut PollCadence,
    host: &dyn TickCadenceHost,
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
    if !throttle || dragging || immediate_input || !now.is_finite() || now >= cert.next_due_clock {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    }
    let PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, gates, wake } = *cadence
    else {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    };
    if last_full_at.to_bits() != cert.last_full_at_bits {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    }
    let same_frame = now.to_bits() == last_poll_at.to_bits();
    let want_mode = if same_frame { PollMode::SameFrame } else { PollMode::Quiet };
    if (same_frame && input_waiting)
        || want_mode != cert.mode
        || (want_mode == PollMode::Quiet && now < last_poll_at)
    {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    }
    if host.capture_cert_key(tx, host_inbox_mail_seq, parked_wake_seq, dormancy) != cert.key
        || !cert_queues_clean(host, tx, cert.cached_decision.skip_mask, dormancy)
    {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return None;
    }
    if want_mode == PollMode::Quiet {
        *cadence =
            PollCadence::Active { last_full_at, last_poll_at: now, last_full_stamp, gates, wake };
    }
    Some((cert.cached_decision, cert.cached_pre))
}

/// Certifies a clean `Quiet` / `SameFrame` tick after completion, computing the exact earliest
/// `next_due_clock` across all active timers so no deadline or wake can ever be skipped.
#[allow(clippy::too_many_arguments)]
pub fn try_certify(
    cert_state: &mut CadenceCertState,
    cadence: PollCadence,
    timeline_quiet: TimelineQuiet,
    bg_cadence: BgServerCadence,
    dormancy: BrowserDormancy,
    host: &dyn TickCadenceHost,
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
    let skip_mask = decision.skip_mask;
    if !matches!(timeline_quiet, TimelineQuiet::Quiet { .. }) {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    let window_end = last_full_at + QUIET_FULL_INTERVAL_SECS;
    let initial_due = window_end - 1e-4;
    if !initial_due.is_finite() || initial_due <= now + 1e-4 {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    if !cert_queues_clean(host, tx, skip_mask, dormancy) {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    let Some(mut next_due) = host
        .cert_host_next_due(skip_mask, now, window_end, initial_due, tx.input_waiting())
        .filter(|&due| due.is_finite() && due > now)
    else {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    };
    if (skip_mask & SKIP_BG_SERVERS_QUIESCENT) != 0 {
        next_due = next_due.min(bg_cadence.next_due_clock());
    }
    if !next_due.is_finite() || next_due <= now + 1e-4 {
        step_cadence_cert(cert_state, CadenceCertEvent::Invalidate);
        return;
    }
    let key = host.capture_cert_key(tx, host_inbox_mail_seq, parked_wake_seq, dormancy);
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
