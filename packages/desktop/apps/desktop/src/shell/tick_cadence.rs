//! Explicit per-window poll cadence state machines (`PollCadence`, `Gate`, `IdleGates`,
//! `BgServerCadence`, `PerfPollClock`) and per-system deferral bitmasks for [`crate::tick`].

#![forbid(unsafe_code)]

mod background;
mod browser;
mod cert;
mod inputs;
#[cfg(feature = "perf-monitor")]
mod perf;
mod rpc;
mod second_clock;
mod skip_flags;
mod timeline;

pub(crate) use skip_flags::{QUIET_DYNAMIC_CLEAR_MASK, SKIP_SLASH_IDLE, should_skip_system, system_skip_flags};
use skip_flags::*;

pub(crate) use background::*;
pub(crate) use cert::{DockFaceSnap, PreambleCache, ensure_wrapped_inbox_wake, run_preamble};
use browser::{BrowserDormancy, BrowserDormancyEvent, step_browser_dormancy};
use cert::{CadenceCertEvent, CadenceCertState, step_cadence_cert};
use timeline::{TimelineQuiet, capture_timeline_quiet_input, step_timeline_quiet};
use inputs::files_has_pending_work;
pub(crate) use inputs::{
    QuietStamp, SlashPollStamp, capture_idle_activity, capture_quiet_stamp, capture_slash_stamp,
};
#[cfg(feature = "perf-monitor")]
pub(crate) use perf::{PerfPollClock, PerfPollEffect, PerfPollEvent, step_perf_poll_clock};
pub(crate) use second_clock::{NOW_MINUTE, NOW_SECOND, advance_clocks};

use rune::{Tx, WakeKey};

/// Maximum interval (seconds) between full background polls during active resize drags.
pub(crate) const DRAG_BG_INTERVAL_SECS: f64 = 0.10;
/// Maximum interval (seconds) between full system polls on quiet animation frames.
pub(crate) const QUIET_FULL_INTERVAL_SECS: f64 = 0.08;
/// Maximum interval (seconds) between parked background server swaps (10 Hz even on `Full` ticks).
pub(crate) const QUIET_BG_SRV_INTERVAL_SECS: f64 = 0.10;
/// Trailing single-shot flush delay (seconds) armed when a same-clock follow-up defers work.
pub(crate) const SAME_FRAME_FLUSH_DELAY_SECS: f64 = 0.016;
/// Maximum interval (seconds) between live `perf::poll` shared-feed / OS-sample passes (`4 Hz`).
#[cfg(feature = "perf-monitor")]
pub(crate) const PERF_POLL_CADENCE_SECS: f64 = 0.25;

pub(crate) const CADENCE_WAKE_KEY: WakeKey = WakeKey::new(0x5449_434B_504F_4C4C);
pub(crate) const BG_SRV_WAKE_KEY: WakeKey = WakeKey::new(0x4247_5352_5650_4F4C);
#[cfg(feature = "perf-monitor")]
pub(crate) const PERF_POLL_WAKE_KEY: WakeKey = WakeKey::new(0x5045_5246_504F_4C4C);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum PollMode { #[default] Full, Quiet, Drag, SameFrame }

/// Explicit two-state gate for Settings, modal pickers, popups, and optional surfaces:
/// `Open -> Closed` flushes one cleanup pass (held intact while `SKIP_DRAG` suppresses the
/// system), and steady-state `Closed -> Closed` skips even on `PollMode::Full`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Gate { #[default] Closed, Open }

#[inline]
const fn step_gate(prev: Gate, active: bool, hold_close: bool) -> (Gate, bool) {
    match (prev, active) {
        (_, true) => (Gate::Open, false),
        (Gate::Open, false) if hold_close => (Gate::Open, false),
        (Gate::Open, false) => (Gate::Closed, false),
        (Gate::Closed, false) => (Gate::Closed, true),
    }
}

/// Bundled per-surface explicit gates carried in [`PollCadence`].
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IdleGates {
    pub(crate) settings: Gate,
    pub(crate) switcher: Gate,
    pub(crate) home: Gate,
    pub(crate) project_switcher: Gate,
    pub(crate) branch_picker: Gate,
    pub(crate) mentions: Gate,
    pub(crate) find: Gate,
    pub(crate) model_picker: Gate,
    pub(crate) dictation: Gate,
    pub(crate) egg: Gate,
    pub(crate) hover_prefetch: Gate,
    pub(crate) browser: Gate,
}

/// Untracked, zero-allocation live activity snapshot sampled once per tick to step [`IdleGates`].
#[derive(Clone, Copy, Default)]
pub(crate) struct IdleActivity {
    pub(crate) settings: bool,
    pub(crate) switcher: bool,
    pub(crate) home: bool,
    pub(crate) project_switcher: bool,
    pub(crate) branch_picker: bool,
    pub(crate) mentions: bool,
    pub(crate) find: bool,
    pub(crate) model_picker: bool,
    pub(crate) dictation: bool,
    pub(crate) egg: bool,
    pub(crate) hover_prefetch: bool,
}

impl IdleActivity {
    /// Bitmask of gated systems currently active (matching `SKIP_*_IDLE` / `SKIP_SETTINGS_CLOSED`).
    #[inline]
    pub(crate) const fn active_gate_mask(self) -> u64 {
        (if self.settings { SKIP_SETTINGS_CLOSED } else { 0 })
            | (if self.switcher { SKIP_SWITCHER_IDLE } else { 0 })
            | (if self.home { SKIP_HOME_IDLE } else { 0 })
            | (if self.project_switcher { SKIP_PROJECT_SWITCHER_IDLE } else { 0 })
            | (if self.branch_picker { SKIP_BRANCH_PICKER_IDLE } else { 0 })
            | (if self.mentions { SKIP_MENTIONS_IDLE } else { 0 })
            | (if self.find { SKIP_FIND_IDLE } else { 0 })
            | (if self.model_picker { SKIP_MODEL_PICKER_IDLE } else { 0 })
            | (if self.dictation { SKIP_DICTATION_IDLE } else { 0 })
            | (if self.egg { SKIP_EGG_IDLE } else { 0 })
            | (if self.hover_prefetch { SKIP_HOVER_PREFETCH_IDLE } else { 0 })
    }
}

#[inline]
fn advance_gate(gate: &mut Gate, active: bool, hold_close: bool, bit: u64, apply: bool, mask: &mut u64) {
    let (next, skip) = step_gate(*gate, active, hold_close);
    *gate = next;
    if apply && skip { *mask |= bit; }
}

impl IdleGates {
    fn step(&mut self, a: IdleActivity, browser_active: bool, throttle: bool, is_drag: bool) -> u64 {
        let mut mask = 0;
        advance_gate(&mut self.settings, a.settings, false, SKIP_SETTINGS_CLOSED, true, &mut mask);
        advance_gate(&mut self.switcher, a.switcher, is_drag, SKIP_SWITCHER_IDLE, throttle, &mut mask);
        advance_gate(&mut self.home, a.home, is_drag, SKIP_HOME_IDLE, throttle, &mut mask);
        advance_gate(&mut self.project_switcher, a.project_switcher, is_drag, SKIP_PROJECT_SWITCHER_IDLE, throttle, &mut mask);
        advance_gate(&mut self.branch_picker, a.branch_picker, is_drag, SKIP_BRANCH_PICKER_IDLE, throttle, &mut mask);
        advance_gate(&mut self.mentions, a.mentions, is_drag, SKIP_MENTIONS_IDLE, throttle, &mut mask);
        advance_gate(&mut self.find, a.find, is_drag, SKIP_FIND_IDLE, throttle, &mut mask);
        advance_gate(&mut self.model_picker, a.model_picker, is_drag, SKIP_MODEL_PICKER_IDLE, throttle, &mut mask);
        advance_gate(&mut self.dictation, a.dictation, is_drag, SKIP_DICTATION_IDLE, throttle, &mut mask);
        advance_gate(&mut self.egg, a.egg, is_drag, SKIP_EGG_IDLE, throttle, &mut mask);
        advance_gate(&mut self.hover_prefetch, a.hover_prefetch, false, SKIP_HOVER_PREFETCH_IDLE, throttle, &mut mask);
        advance_gate(&mut self.browser, browser_active, false, SKIP_BROWSER_IDLE, throttle, &mut mask);
        mask
    }
}

#[derive(Clone, Copy)]
pub(crate) enum WakeEffect { None, At(f64), Cancel }

/// Tracks whether a cadence machine holds an armed keyed wake at `due` so steady `Quiet` /
/// `Drag` / `SameFrame` frames emit `WakeEffect::None` instead of allocating `Box<TxCold>`.
#[derive(Clone, Copy, Default)]
pub(crate) enum CadenceWake { #[default] Idle, Armed(f64) }

#[inline]
pub(crate) fn want_wake(armed: &mut CadenceWake, want: WakeEffect) -> WakeEffect {
    match want {
        WakeEffect::None => WakeEffect::None,
        WakeEffect::At(due) if matches!(*armed, CadenceWake::Armed(p) if p.to_bits() == due.to_bits()) => WakeEffect::None,
        WakeEffect::At(due) => { *armed = CadenceWake::Armed(due); WakeEffect::At(due) }
        WakeEffect::Cancel => match *armed {
            CadenceWake::Idle => WakeEffect::None,
            CadenceWake::Armed(_) => { *armed = CadenceWake::Idle; WakeEffect::Cancel }
        },
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) enum PollCadence {
    #[default]
    Initial,
    Active { last_full_at: f64, last_poll_at: f64, last_full_stamp: QuietStamp, gates: IdleGates, wake: CadenceWake },
    Dragging { last_full_at: f64, gates: IdleGates, wake: CadenceWake },
}

#[derive(Clone, Copy)]
pub(crate) struct PollCadenceInput {
    pub(crate) now: f64,
    pub(crate) throttle: bool,
    pub(crate) dragging: bool,
    /// Active button press or in-app payload drag (`tx.pressing() || tx.is_app_dragging()`).
    pub(crate) immediate_input: bool,
    /// Queued user input waiting in Rune's action queue (`tx.input_waiting()`).
    pub(crate) input_waiting: bool,
    pub(crate) activity: IdleActivity,
    pub(crate) browser_active: bool,
    pub(crate) stamp: QuietStamp,
}

#[derive(Clone, Copy)]
pub(crate) enum PollCadenceEvent {
    Begin(PollCadenceInput),
    Finished {
        now: f64,
        mode: PollMode,
        skipped_mask: u64,
        pre_stamp: QuietStamp,
        post_stamp: QuietStamp,
        post_active_mask: u64,
        recheck_now: bool,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct PollCadenceDecision {
    pub(crate) mode: PollMode,
    pub(crate) skip_mask: u64,
    pub(crate) wake: WakeEffect,
    /// True on `Quiet` / `Drag` / `SameFrame` ticks, periodic `80 ms` `Full` flushes mid-scroll-inertia,
    /// or active timeline animations so `jobs.poll` holds its tight interactive slice budget.
    pub(crate) interactive_frame: bool,
    /// True strictly on `Quiet` / `Drag` / `SameFrame` ticks or periodic `80 ms` `Full` flushes
    /// mid-scroll-inertia (excludes `TimelineQuiet`'s unbounded running/pending/request flags).
    pub(crate) scroll_or_drag: bool,
}

/// Pre-tick snapshot reused by `finish_poll_cadence` on unchanged `Quiet` / `SameFrame` ticks.
#[derive(Clone, Copy)]
pub(crate) struct CadencePreSnap {
    pub(crate) stamp: QuietStamp,
    pub(crate) slash: SlashPollStamp,
    pub(crate) tracked_epoch: (u64, u64),
    pub(crate) plugin_epoch: u64,
    pub(crate) contrib_epoch: u64,
    pub(crate) wake_seq: u64,
    pub(crate) media_wake_seq: u64,
    pub(crate) host_inbox_mail_seq: u64,
    pub(crate) parked_wake_seq: u64,
    pub(crate) certified_hit: bool,
}

/// Bundled untracked cadence state cells stored in `tick::TickFrame`.
#[derive(Default)]
pub(crate) struct CadenceCells {
    pub(crate) cadence: std::cell::Cell<PollCadence>,
    pub(crate) timeline_quiet: std::cell::Cell<TimelineQuiet>,
    pub(crate) slash_stamp: std::cell::Cell<Option<SlashPollStamp>>,
    pub(crate) line_reveal_quiet: std::cell::Cell<rpc::LineRevealQuiet>,
    pub(crate) browser_dormancy: std::cell::Cell<BrowserDormancy>,
    cert: std::cell::Cell<CadenceCertState>,
}

impl CadenceCells {
    fn step(&self, event: PollCadenceEvent, tx: &mut Tx) -> PollCadenceDecision {
        let mut state = self.cadence.get();
        let decision = step_poll_cadence(&mut state, event);
        self.cadence.set(state);
        apply_wake(tx, CADENCE_WAKE_KEY, decision.wake);
        decision
    }

    pub(crate) fn record_slash(&self, s: &crate::App) {
        let (stamp, pending) = capture_slash_stamp(s);
        self.slash_stamp.set((!pending).then_some(stamp));
    }

    pub(crate) fn record_line_reveal(&self, s: &crate::App, tx: &Tx) {
        let (stamp, next_due) = rpc::capture_line_reveal_stamp(s, tx);
        let mut lr = self.line_reveal_quiet.get();
        rpc::step_line_reveal_quiet(&mut lr, rpc::LineRevealQuietEvent::Polled { stamp, next_due });
        self.line_reveal_quiet.set(lr);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin(
        &self,
        s: &crate::App,
        now: f64,
        throttle: bool,
        dragging: bool,
        bg_cadence: BgServerCadence,
        host_inbox_mail_seq: u64,
        parked_wake_seq: u64,
        tx: &mut Tx,
    ) -> (PollCadenceDecision, CadencePreSnap) {
        let immediate_input = tx.is_app_dragging() || tx.pressing();
        let input_waiting = tx.input_waiting();
        let mut cert_state = self.cert.get();
        let mut cad_state = self.cadence.get();
        if let Some((decision, pre)) = cert::try_certified_hit(
            &mut cert_state,
            &mut cad_state,
            s,
            now,
            throttle,
            dragging,
            immediate_input,
            input_waiting,
            host_inbox_mail_seq,
            parked_wake_seq,
            self.browser_dormancy.get(),
            tx,
        ) {
            self.cadence.set(cad_state);
            return (decision, CadencePreSnap { certified_hit: true, ..pre });
        }
        self.cert.set(cert_state);
        let needs_stamp = cad_state.needs_pre_stamp(now, throttle, dragging, immediate_input, input_waiting);
        let stamp = if needs_stamp { capture_quiet_stamp(s, tx) } else { QuietStamp::default() };
        let (slash, slash_pending) = capture_slash_stamp(s);
        let mut dormancy = self.browser_dormancy.get();
        let (browser_active, browser_dormant) = browser::probe(s, now, host_inbox_mail_seq, &mut dormancy);
        self.browser_dormancy.set(dormancy);
        let input = PollCadenceInput {
            now, throttle, dragging, immediate_input, input_waiting,
            activity: capture_idle_activity(s),
            browser_active,
            stamp,
        };
        let mut decision = self.step(PollCadenceEvent::Begin(input), tx);
        let (timeline_quiet, timeline_animating) = if matches!(decision.mode, PollMode::Full | PollMode::Quiet) {
            let mut tq = self.timeline_quiet.get();
            let out = step_timeline_quiet(&mut tq, capture_timeline_quiet_input(s, now));
            self.timeline_quiet.set(tq);
            out
        } else {
            (false, false)
        };
        decision.interactive_frame |= timeline_animating;
        if decision.mode == PollMode::Quiet {
            decision.skip_mask |= quiet_extra_skip_mask(s, now, timeline_quiet, tx);
        }
        if matches!(decision.mode, PollMode::SameFrame | PollMode::Quiet | PollMode::Drag)
            && !rune::Tracked::untracked(&s.launch).has_waiting()
            && !crate::servers::runtime::has_unconsumed_sidecar_publication()
        {
            decision.skip_mask |= SKIP_SERVERS_RUNTIME_QUIET;
        }
        if bg_cadence.can_skip_in_plan(s, now, throttle, dragging, parked_wake_seq) {
            decision.skip_mask |= SKIP_BG_SERVERS_QUIESCENT;
        }
        if throttle {
            if !slash_pending && self.slash_stamp.get() == Some(slash) {
                decision.skip_mask |= SKIP_SLASH_IDLE;
            }
            if crate::tabs::navigation::is_idle(s) {
                decision.skip_mask |= SKIP_NAV_IDLE;
            }
            let (lr_stamp, lr_due) = rpc::capture_line_reveal_stamp(s, tx);
            if self.line_reveal_quiet.get().can_skip(now, lr_stamp, lr_due) {
                decision.skip_mask |= SKIP_LINE_REVEAL_QUIET;
            } else {
                let mut lr = self.line_reveal_quiet.get();
                rpc::step_line_reveal_quiet(&mut lr, rpc::LineRevealQuietEvent::Invalidate);
                self.line_reveal_quiet.set(lr);
            }
            if matches!(decision.mode, PollMode::Full | PollMode::Quiet | PollMode::SameFrame)
                && rpc::is_browser_rpc_quiet_settled(s, browser_dormant)
            {
                decision.skip_mask |= SKIP_BROWSER_RPC_QUIET;
            }
            if rpc::is_rune_mcp_quiet_settled(s, now, decision.mode == PollMode::Full, input_waiting) {
                decision.skip_mask |= SKIP_RUNE_MCP_QUIET;
            }
        }
        let plugins = rune::Tracked::untracked(&s.plugins);
        let pre = CadencePreSnap {
            stamp,
            slash,
            tracked_epoch: rune::tracked::current_mutation_epoch(),
            plugin_epoch: crate::plugin_host::epoch(),
            contrib_epoch: crate::plugin_host::contrib::epoch(),
            wake_seq: plugins.wake_seq.load(std::sync::atomic::Ordering::Acquire),
            media_wake_seq: plugins.media_wake_seq.load(std::sync::atomic::Ordering::Acquire),
            host_inbox_mail_seq,
            parked_wake_seq,
            certified_hit: false,
        };
        (decision, pre)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn finish(
        &self,
        s: &crate::App,
        now: f64,
        throttle: bool,
        decision: PollCadenceDecision,
        pre: CadencePreSnap,
        app_changed: bool,
        bg_cadence: BgServerCadence,
        host_inbox_mail_seq: u64,
        parked_wake_seq: u64,
        tx: &mut Tx,
    ) {
        let mode = decision.mode;
        let skipped_mask = decision.skip_mask;
        let mutated = app_changed
            || rune::tracked::current_mutation_epoch() != pre.tracked_epoch
            || crate::plugin_host::epoch() != pre.plugin_epoch
            || crate::plugin_host::contrib::epoch() != pre.contrib_epoch;
        // Reuse `pre` on unchanged `Quiet` / `SameFrame` ticks when zero `Tracked` cells, slots,
        // or plugin epochs moved, avoiding redundant second `QuietStamp` / `SlashPollStamp` /
        // `IdleActivity` capture passes and certifying subsequent identical frames in O(1).
        if matches!(mode, PollMode::Quiet | PollMode::SameFrame) && !mutated {
            if !pre.certified_hit && throttle {
                let mut cert_state = self.cert.get();
                cert::try_certify(
                    &mut cert_state,
                    self.cadence.get(),
                    self.timeline_quiet.get(),
                    bg_cadence,
                    self.browser_dormancy.get(),
                    s,
                    now,
                    decision,
                    pre,
                    host_inbox_mail_seq,
                    parked_wake_seq,
                    tx,
                );
                self.cert.set(cert_state);
            }
            return;
        }
        let mut cert_state = self.cert.get();
        step_cadence_cert(&mut cert_state, CadenceCertEvent::Invalidate);
        self.cert.set(cert_state);
        let post_stamp = if mode == PollMode::Drag { pre.stamp } else { capture_quiet_stamp(s, tx) };
        let mut post_active_mask = if skipped_mask != 0 {
            let mut m = capture_idle_activity(s).active_gate_mask();
            if mutated && (skipped_mask & SKIP_BROWSER_IDLE) != 0 && browser::is_active(s, now) {
                let mut dormancy = self.browser_dormancy.get();
                step_browser_dormancy(&mut dormancy, BrowserDormancyEvent::MarkActive);
                self.browser_dormancy.set(dormancy);
                m |= SKIP_BROWSER_IDLE;
            }
            if mutated && (skipped_mask & SKIP_NAV_IDLE) != 0 && !crate::tabs::navigation::is_idle(s) {
                m |= SKIP_NAV_IDLE;
            }
            if mutated
                && !app_changed
                && (skipped_mask & SKIP_BROWSER_RPC_QUIET) != 0
                && !rpc::is_browser_rpc_quiet_settled(s, false)
            {
                m |= SKIP_BROWSER_RPC_QUIET;
            }
            if mutated
                && !app_changed
                && (skipped_mask & SKIP_RUNE_MCP_QUIET) != 0
                && !rpc::is_rune_mcp_quiet_settled(s, now, mode == PollMode::Full, tx.input_waiting())
            {
                m |= SKIP_RUNE_MCP_QUIET;
            }
            m
        } else {
            0
        };
        let mut recheck_now = false;
        if throttle {
            let (post_lr, post_lr_due) = rpc::capture_line_reveal_stamp(s, tx);
            if !self.line_reveal_quiet.get().matches_post(post_lr, post_lr_due) {
                // Either `line_reveal.poll` was skipped while inputs moved, or a later system
                // (e.g. `restore.persist`) mutated route/transcript after `line_reveal.poll` ran.
                let mut lr = self.line_reveal_quiet.get();
                rpc::step_line_reveal_quiet(&mut lr, rpc::LineRevealQuietEvent::Invalidate);
                self.line_reveal_quiet.set(lr);
                if (skipped_mask & SKIP_LINE_REVEAL_QUIET) != 0 && !app_changed {
                    post_active_mask |= SKIP_LINE_REVEAL_QUIET;
                } else {
                    recheck_now = true;
                }
            }
        }
        let (post_slash, post_slash_pending) = capture_slash_stamp(s);
        if (skipped_mask & SKIP_SLASH_IDLE) != 0 {
            if post_slash_pending || post_slash != pre.slash {
                post_active_mask |= SKIP_SLASH_IDLE;
            }
        } else if !post_slash_pending && self.slash_stamp.get() != Some(post_slash) {
            self.slash_stamp.set(None);
            recheck_now = throttle;
        }
        self.step(
            PollCadenceEvent::Finished {
                now, mode, skipped_mask, pre_stamp: pre.stamp, post_stamp, post_active_mask, recheck_now,
            },
            tx,
        );
    }
}

pub(crate) fn step_poll_cadence(state: &mut PollCadence, event: PollCadenceEvent) -> PollCadenceDecision {
    match event {
        PollCadenceEvent::Finished { now, mode, skipped_mask, pre_stamp, post_stamp, post_active_mask, recheck_now } => {
            let reopened = recheck_now || (skipped_mask & post_active_mask) != 0;
            let want = if reopened
                || (matches!(mode, PollMode::Quiet | PollMode::SameFrame) && post_stamp != pre_stamp)
            {
                WakeEffect::At(now)
            } else {
                WakeEffect::None
            };
            let wake = match state {
                PollCadence::Active { last_full_stamp, wake: armed, .. } => {
                    if mode == PollMode::Full { *last_full_stamp = post_stamp; }
                    want_wake(armed, want)
                }
                PollCadence::Dragging { wake: armed, .. } => want_wake(armed, want),
                PollCadence::Initial => want,
            };
            PollCadenceDecision { mode, skip_mask: 0, wake, interactive_frame: false, scroll_or_drag: false }
        }
        PollCadenceEvent::Begin(i) => step_poll_begin(state, i),
    }
}

#[inline]
fn within_interval(now: f64, since: f64, interval: f64) -> bool {
    now >= since && (now - since) + 1e-4 < interval
}

impl PollCadence {
    /// True only when `step_poll_begin` will compare `input.stamp` against `last_full_stamp`
    /// to choose `Quiet` / `SameFrame` vs `Full`, letting callers skip `capture_quiet_stamp`
    /// whenever `Full` or `Drag` is already forced.
    #[inline]
    pub(crate) fn needs_pre_stamp(
        self, now: f64, throttle: bool, dragging: bool, immediate_input: bool, input_waiting: bool,
    ) -> bool {
        if !throttle || dragging || immediate_input { return false; }
        let Self::Active { last_full_at, last_poll_at, .. } = self else { return false; };
        if now.to_bits() == last_poll_at.to_bits() { !input_waiting } else { within_interval(now, last_full_at, QUIET_FULL_INTERVAL_SECS) }
    }

    #[inline]
    const fn active_now(i: PollCadenceInput, gates: IdleGates, wake: CadenceWake) -> Self {
        Self::Active { last_full_at: i.now, last_poll_at: i.now, last_full_stamp: i.stamp, gates, wake }
    }

    #[inline]
    const fn with_gates(self, gates: IdleGates, wake: CadenceWake) -> Self {
        match self {
            Self::Initial => Self::Initial,
            Self::Active { last_full_at, last_poll_at, last_full_stamp, .. } => {
                Self::Active { last_full_at, last_poll_at, last_full_stamp, gates, wake }
            }
            Self::Dragging { last_full_at, .. } => Self::Dragging { last_full_at, gates, wake },
        }
    }
}

fn step_poll_begin(state: &mut PollCadence, i: PollCadenceInput) -> PollCadenceDecision {
    let (mut gates, mut armed) = match *state {
        PollCadence::Initial => (IdleGates::default(), CadenceWake::Idle),
        PollCadence::Active { gates, wake, .. } | PollCadence::Dragging { gates, wake, .. } => (gates, wake),
    };
    if !i.throttle {
        let idle_mask = gates.step(i.activity, i.browser_active, false, false);
        let wake = want_wake(&mut armed, WakeEffect::Cancel);
        *state = if i.dragging {
            PollCadence::Dragging { last_full_at: i.now, gates, wake: armed }
        } else {
            PollCadence::active_now(i, gates, armed)
        };
        return PollCadenceDecision {
            mode: PollMode::Full, skip_mask: skip_mask_for(PollMode::Full, idle_mask), wake,
            interactive_frame: false, scroll_or_drag: false,
        };
    }
    let from_active_quiet_run = matches!(
        *state,
        PollCadence::Active { last_full_at, last_poll_at, .. }
            if last_poll_at > last_full_at && i.now >= last_poll_at && (i.now - last_poll_at) <= 0.05
    );
    let (mode, want, next_state) = match (*state, i.dragging) {
        (PollCadence::Dragging { .. }, false) => (PollMode::Full, WakeEffect::Cancel, PollCadence::active_now(i, gates, armed)),
        (PollCadence::Dragging { last_full_at, .. } | PollCadence::Active { last_full_at, .. }, true)
            if within_interval(i.now, last_full_at, DRAG_BG_INTERVAL_SECS) =>
        (
            PollMode::Drag,
            WakeEffect::At(last_full_at + DRAG_BG_INTERVAL_SECS),
            PollCadence::Dragging { last_full_at, gates, wake: armed },
        ),
        (_, true) => (PollMode::Full, WakeEffect::Cancel, PollCadence::Dragging { last_full_at: i.now, gates, wake: armed }),
        (PollCadence::Initial, false) => (PollMode::Full, WakeEffect::None, PollCadence::active_now(i, gates, armed)),
        (PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, .. }, false) => {
            let same_frame = i.now.to_bits() == last_poll_at.to_bits();
            // A same-frame follow-up poll with `input_waiting` runs right after a non-observer,
            // non-`live_only` input handler executed (`rune::runtime::frame::drain`), so escalate
            // immediately to `Full` (`0 ms` latency for typing, clicks, and shortcuts). Pre-handler
            // polls on pure wheel/scroll/hover frames stay `Quiet` when `QuietStamp` is unchanged,
            // capping background polls to `12.5 Hz` (`80 ms`).
            let quiet_state = !i.immediate_input && !(same_frame && i.input_waiting) && i.stamp == last_full_stamp;
            if quiet_state && same_frame {
                let due = (last_full_at + QUIET_FULL_INTERVAL_SECS).max(i.now + SAME_FRAME_FLUSH_DELAY_SECS);
                (PollMode::SameFrame, WakeEffect::At(due), PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, gates, wake: armed })
            } else if quiet_state && within_interval(i.now, last_full_at, QUIET_FULL_INTERVAL_SECS) {
                (
                    PollMode::Quiet,
                    WakeEffect::At(last_full_at + QUIET_FULL_INTERVAL_SECS),
                    PollCadence::Active { last_full_at, last_poll_at: i.now, last_full_stamp, gates, wake: armed },
                )
            } else {
                (PollMode::Full, WakeEffect::Cancel, PollCadence::active_now(i, gates, armed))
            }
        }
    };
    let wake = want_wake(&mut armed, want);
    let idle_mask = gates.step(i.activity, i.browser_active, true, mode == PollMode::Drag);
    *state = next_state.with_gates(gates, armed);
    let scroll_or_drag = mode != PollMode::Full || from_active_quiet_run;
    PollCadenceDecision {
        mode, skip_mask: skip_mask_for(mode, idle_mask), wake, interactive_frame: scroll_or_drag, scroll_or_drag,
    }
}

#[inline]
pub(crate) fn apply_wake(tx: &mut Tx, key: WakeKey, wake: WakeEffect) {
    match wake {
        WakeEffect::None => {}
        WakeEffect::At(due) => tx.wake_at_key(key, due),
        WakeEffect::Cancel => tx.cancel_wake(key),
    }
}


/// Evaluates narrow untracked quiet-mode predicates (called strictly on `PollMode::Quiet` ticks,
/// never on `Full` ticks) so idle background subsystems step down to `12.5 Hz` during pure
/// scrolling while any active animation, turn, lightbox, popup, terminal output, or overlay runs
/// at full frame rate.
pub(crate) fn quiet_extra_skip_mask(s: &crate::App, now: f64, timeline_quiet: bool, tx: &Tx) -> u64 {
    use rune::Tracked;
    let sl = &s.kernel.slots;
    let mut mask = 0u64;
    if !files_has_pending_work(s) { mask |= SKIP_FILES_QUIET; }
    if timeline_quiet { mask |= SKIP_TIMELINE_QUIET; }
    let side_quiet = sl.try_untracked(&crate::panels::SIDE).is_none_or(|side| {
        !side.edge_flight.due(now)
            && side.closing.session().is_none()
            && matches!(side.empty_span, crate::panels::EmptySpan::Outside)
    });
    if side_quiet { mask |= SKIP_PANELS_QUIET; }
    let terminal_quiet = sl.try_untracked(&crate::terminal::TERMINAL).is_none_or(|t| {
        if t.focus_claim.is_pending()
            || t.dirty_flag.load(std::sync::atomic::Ordering::Acquire)
            || t.asked.is_some()
            || !matches!(t.bell, crate::terminal::Bell::Quiet)
            || t.renaming.needs_poll()
        {
            return false;
        }
        t.workspaces.is_empty()
            || !sl.try_untracked(&crate::panels::SIDE).is_some_and(|side| side.focus.is_focused())
            || Tracked::untracked(&s.composer).focused
    });
    if terminal_quiet { mask |= SKIP_TERMINAL_QUIET; }
    if !matches!(
        Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop,
        crate::dropzone::Dropzone::Landed | crate::dropzone::Dropzone::Leaving { .. }
    ) {
        mask |= SKIP_DROPZONE_QUIET;
    }
    let history_quiet = sl.try_untracked(&crate::message_nav::MESSAGE_NAV)
        .is_none_or(|m| matches!(m.cursor, crate::message_nav::Cursor::None))
        && sl.try_untracked(&crate::message_nav::JUMP).is_none_or(|j| !j.open())
        && sl.try_untracked(&crate::fork::FORK).is_none_or(|f| !f.is_open() && f.forking_session().is_none());
    if history_quiet { mask |= SKIP_HISTORY_QUIET; }
    if !crate::launch::onboarding::is_pending() { mask |= SKIP_LAUNCH_QUIET; }
    let layout_quiet = matches!(
        Tracked::untracked(&s.layout).motion,
        crate::layout_state::LayoutMotionState::AtRest(_)
    ) && sl.try_untracked(&crate::layout_state::SIDEBAR_A11Y_DEFER).is_none_or(|d| d.due().is_none())
        && sl.try_untracked(&crate::layout_state::SIDEBAR_WIDTH_HOLD).is_none_or(|h| h.due().is_none())
        && (*Tracked::untracked(&s.sidebar_open)
            || (sl.try_untracked(&crate::layout_state::PEEK).is_none_or(|p| p.due().is_none())
                && sl.try_untracked(&crate::layout_state::PEEK_INPUT).is_none_or(|pi| pi.queued.borrow().is_empty())));
    if layout_quiet { mask |= SKIP_LAYOUT_QUIET; }
    if !s.kernel.overlays.contains(crate::diag_viewer::OVERLAY_ID) { mask |= SKIP_DIAG_VIEWER_QUIET; }
    if !Tracked::untracked(&s.popup).is_open() { mask |= SKIP_POPUP_QUIET; }
    if crate::plugin_host::runtime::poll_state::is_plugins_quiescent(s, now, tx) { mask |= SKIP_PLUGINS_QUIET; }
    mask
}

