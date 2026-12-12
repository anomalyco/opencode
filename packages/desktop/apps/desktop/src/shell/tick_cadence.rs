//! Explicit per-window poll cadence state machines (`PollCadence`, `Gate`, `IdleGates`,
//! `BgServerCadence`, `PerfPollClock`) and per-system deferral bitmasks for [`crate::tick`].

#![forbid(unsafe_code)]

mod background;
mod browser;
mod inputs;
mod perf;
mod second_clock;

pub(crate) use background::*;
use inputs::files_has_pending_work;
pub(crate) use inputs::{
    QuietStamp, SlashPollStamp, capture_idle_activity, capture_quiet_stamp, capture_slash_stamp,
};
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
pub(crate) const PERF_POLL_CADENCE_SECS: f64 = 0.25;

pub(crate) const CADENCE_WAKE_KEY: WakeKey = WakeKey::new(0x5449_434B_504F_4C4C);
pub(crate) const BG_SRV_WAKE_KEY: WakeKey = WakeKey::new(0x4247_5352_5650_4F4C);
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
    pub(crate) const fn active_gate_mask(self) -> u32 {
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
fn advance_gate(gate: &mut Gate, active: bool, hold_close: bool, bit: u32, apply: bool, mask: &mut u32) {
    let (next, skip) = step_gate(*gate, active, hold_close);
    *gate = next;
    if apply && skip { *mask |= bit; }
}

impl IdleGates {
    fn step(&mut self, a: IdleActivity, browser_active: bool, throttle: bool, is_drag: bool) -> u32 {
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
fn want_wake(armed: &mut CadenceWake, want: WakeEffect) -> WakeEffect {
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
        skipped_mask: u32,
        pre_stamp: QuietStamp,
        post_stamp: QuietStamp,
        post_active_mask: u32,
        recheck_now: bool,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct PollCadenceDecision {
    pub(crate) mode: PollMode,
    pub(crate) skip_mask: u32,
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
}

/// Bundled untracked cadence state cells stored in `tick::TickFrame`.
#[derive(Default)]
pub(crate) struct CadenceCells {
    pub(crate) cadence: std::cell::Cell<PollCadence>,
    pub(crate) timeline_quiet: std::cell::Cell<TimelineQuiet>,
    pub(crate) slash_stamp: std::cell::Cell<Option<SlashPollStamp>>,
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

    pub(crate) fn begin(
        &self, s: &crate::App, now: f64, throttle: bool, dragging: bool, tx: &mut Tx,
    ) -> (PollCadenceDecision, CadencePreSnap) {
        let immediate_input = tx.is_app_dragging() || tx.pressing();
        let input_waiting = tx.input_waiting();
        let needs_stamp = self.cadence.get().needs_pre_stamp(now, throttle, dragging, immediate_input, input_waiting);
        let stamp = if needs_stamp { capture_quiet_stamp(s, tx) } else { QuietStamp::default() };
        let (slash, slash_pending) = capture_slash_stamp(s);
        let input = PollCadenceInput {
            now, throttle, dragging, immediate_input, input_waiting,
            activity: capture_idle_activity(s),
            browser_active: browser::is_active(s, now),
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
        if throttle && !slash_pending && self.slash_stamp.get() == Some(slash) {
            decision.skip_mask |= SKIP_SLASH_IDLE;
        }
        let pre = CadencePreSnap {
            stamp,
            slash,
            tracked_epoch: rune::tracked::current_mutation_epoch(),
            plugin_epoch: crate::plugin_host::epoch(),
            contrib_epoch: crate::plugin_host::contrib::epoch(),
        };
        (decision, pre)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn finish(
        &self, s: &crate::App, now: f64, throttle: bool, mode: PollMode,
        skipped_mask: u32, pre: CadencePreSnap, app_changed: bool, tx: &mut Tx,
    ) {
        // Reuse `pre` on unchanged `Quiet` / `SameFrame` ticks when zero `Tracked` cells, slots,
        // or plugin epochs moved, avoiding redundant second `QuietStamp` / `SlashPollStamp` /
        // `IdleActivity` capture passes.
        if matches!(mode, PollMode::Quiet | PollMode::SameFrame)
            && !app_changed
            && rune::tracked::current_mutation_epoch() == pre.tracked_epoch
            && crate::plugin_host::epoch() == pre.plugin_epoch
            && crate::plugin_host::contrib::epoch() == pre.contrib_epoch
        {
            return;
        }
        let mutated = app_changed
            || rune::tracked::current_mutation_epoch() != pre.tracked_epoch
            || crate::plugin_host::epoch() != pre.plugin_epoch
            || crate::plugin_host::contrib::epoch() != pre.contrib_epoch;
        let post_stamp = if mode == PollMode::Drag { pre.stamp } else { capture_quiet_stamp(s, tx) };
        let mut post_active_mask = if skipped_mask != 0 {
            let mut m = capture_idle_activity(s).active_gate_mask();
            if mutated && (skipped_mask & SKIP_BROWSER_IDLE) != 0 && browser::is_active(s, now) {
                m |= SKIP_BROWSER_IDLE;
            }
            m
        } else {
            0
        };
        let (post_slash, post_slash_pending) = capture_slash_stamp(s);
        let mut recheck_now = false;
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

/// Grace window (seconds) after live turn, transcript, disclosure, or media activity during
/// which timeline-derive animations (Adaptive Drip, `Working` handoff/fades, fold springs, todo
/// fills, partial projection climbs) keep running at full frame rate.
const TIMELINE_QUIET_GRACE_SECS: f64 = 1.5;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TimelineStamp {
    transcripts: u64, working: u64, line_hold: u64, expanded: u64, media_store: u64, route: u64,
}

/// Explicit state machine tracking whether timeline animations / streaming / post-turn settles
/// are active or settled into quiet scrolling.
#[derive(Clone, Copy, Default)]
pub(crate) enum TimelineQuiet {
    #[default]
    Initial,
    Active {
        stamp: TimelineStamp,
        until: f64,
        /// True when driven by live busy work or a post-boot stamp transition (false during
        /// silent cold-boot grace so idle startup jobs retain their full slice budget).
        animating: bool,
    },
    Quiet { stamp: TimelineStamp },
}

#[derive(Clone, Copy)]
pub(crate) struct TimelineQuietInput {
    pub(crate) now: f64,
    pub(crate) busy: bool,
    pub(crate) stamp: TimelineStamp,
}

#[inline]
pub(crate) fn step_timeline_quiet(state: &mut TimelineQuiet, i: TimelineQuietInput) -> (bool, bool) {
    let next = match *state {
        TimelineQuiet::Initial => TimelineQuiet::Active {
            stamp: i.stamp, until: i.now + TIMELINE_QUIET_GRACE_SECS, animating: i.busy,
        },
        TimelineQuiet::Active { stamp, until, animating } => {
            let clock_rewound = i.now + 1e-6 < until - TIMELINE_QUIET_GRACE_SECS;
            if i.busy || i.stamp != stamp || clock_rewound {
                TimelineQuiet::Active {
                    stamp: i.stamp,
                    until: i.now + TIMELINE_QUIET_GRACE_SECS,
                    animating: i.busy || i.stamp != stamp || animating,
                }
            } else if i.now >= until {
                TimelineQuiet::Quiet { stamp: i.stamp }
            } else {
                TimelineQuiet::Active { stamp, until, animating }
            }
        }
        TimelineQuiet::Quiet { stamp } => {
            if i.busy || i.stamp != stamp {
                TimelineQuiet::Active { stamp: i.stamp, until: i.now + TIMELINE_QUIET_GRACE_SECS, animating: true }
            } else {
                TimelineQuiet::Quiet { stamp }
            }
        }
    };
    *state = next;
    match next {
        TimelineQuiet::Quiet { .. } => (true, false),
        TimelineQuiet::Active { animating, .. } => (false, animating),
        TimelineQuiet::Initial => (false, false),
    }
}

/// Samples untracked live turn, animation, media, splash, projection, and disclosure versions.
pub(crate) fn capture_timeline_quiet_input(s: &crate::App, now: f64) -> TimelineQuietInput {
    use rune::Tracked;
    let working = Tracked::untracked(&s.timeline_fx.working);
    let store = Tracked::untracked(&s.composer_ext.attach.store);
    let now_ms = *s.now_ms;
    let shells_busy = s.kernel.slots.try_untracked(&crate::subagents::SHELLS).is_some_and(|sh| !sh.timers_quiet(now_ms, now));
    let splash_active = s.kernel.slots.try_untracked(&crate::view::splash::SPLASH).is_some_and(|sp| !sp.is_revealed());
    let busy = !Tracked::untracked(&s.running).is_empty()
        || !Tracked::untracked(&s.pending).is_empty()
        || !Tracked::untracked(&s.requests).is_empty()
        || Tracked::untracked(&s.inboxes).values().any(|i| !i.items.is_empty())
        || working.fades.due(now)
        || store.viewing.is_some()
        || store.zoom.gliding()
        || store.has_active_playback()
        || session_view::timeline::projection_climbing()
        || splash_active
        || shells_busy;
    let stamp = TimelineStamp {
        transcripts: Tracked::version(&s.transcripts),
        working: Tracked::version(&s.timeline_fx.working),
        line_hold: Tracked::version(&s.timeline_fx.line_hold),
        expanded: Tracked::version(&s.timeline_fx.expanded),
        media_store: Tracked::version(&s.composer_ext.attach.store),
        route: Tracked::version(&s.route),
    };
    TimelineQuietInput { now, busy, stamp }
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

const SKIP_SAME_FRAME: u32 = 1 << 0;
const SKIP_SETTINGS_CLOSED: u32 = 1 << 1;
const SKIP_QUIET: u32 = 1 << 2;
const SKIP_DRAG: u32 = 1 << 3;
const SKIP_SWITCHER_IDLE: u32 = 1 << 4;
const SKIP_HOME_IDLE: u32 = 1 << 5;
const SKIP_PROJECT_SWITCHER_IDLE: u32 = 1 << 6;
const SKIP_BRANCH_PICKER_IDLE: u32 = 1 << 7;
const SKIP_MENTIONS_IDLE: u32 = 1 << 8;
const SKIP_FIND_IDLE: u32 = 1 << 9;
const SKIP_MODEL_PICKER_IDLE: u32 = 1 << 10;
const SKIP_DICTATION_IDLE: u32 = 1 << 11;
const SKIP_EGG_IDLE: u32 = 1 << 12;
const SKIP_HOVER_PREFETCH_IDLE: u32 = 1 << 13;
const SKIP_FILES_QUIET: u32 = 1 << 14;
pub(crate) const SKIP_SLASH_IDLE: u32 = 1 << 15;
const SKIP_TIMELINE_QUIET: u32 = 1 << 16;
const SKIP_PANELS_QUIET: u32 = 1 << 17;
const SKIP_TERMINAL_QUIET: u32 = 1 << 18;
const SKIP_DROPZONE_QUIET: u32 = 1 << 19;
const SKIP_HISTORY_QUIET: u32 = 1 << 20;
const SKIP_LAUNCH_QUIET: u32 = 1 << 21;
const SKIP_LAYOUT_QUIET: u32 = 1 << 22;
const SKIP_DIAG_VIEWER_QUIET: u32 = 1 << 23;
const SKIP_POPUP_QUIET: u32 = 1 << 24;
const SKIP_PLUGINS_QUIET: u32 = 1 << 25;
const SKIP_BROWSER_IDLE: u32 = 1 << 26;

/// Quiet-only skip bits cleared mid-tick whenever an earlier `Ingest` / `Derive` system reports
/// `changed == true` (e.g. a live SSE event arriving in `tick.stream` mid-scroll), ensuring
/// downstream `Derive` / `React` systems (`timeline.dock_morph`, `working.sync`, `panels.poll`,
/// `restore.show_draft`) react in the exact same tick (`0 ms`).
pub(crate) const QUIET_DYNAMIC_CLEAR_MASK: u32 = SKIP_QUIET
    | SKIP_FILES_QUIET | SKIP_TIMELINE_QUIET | SKIP_PANELS_QUIET | SKIP_TERMINAL_QUIET
    | SKIP_DROPZONE_QUIET | SKIP_HISTORY_QUIET | SKIP_LAUNCH_QUIET | SKIP_LAYOUT_QUIET
    | SKIP_DIAG_VIEWER_QUIET | SKIP_POPUP_QUIET | SKIP_PLUGINS_QUIET;

/// Evaluates narrow untracked quiet-mode predicates (called strictly on `PollMode::Quiet` ticks,
/// never on `Full` ticks) so idle background subsystems step down to `12.5 Hz` during pure
/// scrolling while any active animation, turn, lightbox, popup, terminal output, or overlay runs
/// at full frame rate.
pub(crate) fn quiet_extra_skip_mask(s: &crate::App, now: f64, timeline_quiet: bool, tx: &Tx) -> u32 {
    use rune::Tracked;
    let sl = &s.kernel.slots;
    let mut mask = 0u32;
    if !files_has_pending_work(s) { mask |= SKIP_FILES_QUIET; }
    if timeline_quiet { mask |= SKIP_TIMELINE_QUIET; }
    let side_quiet = sl.try_untracked(&crate::panels::SIDE).is_none_or(|side| {
        !side.edge_flight.is_flying()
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
    ) && (*Tracked::untracked(&s.sidebar_open)
        || (sl.try_untracked(&crate::layout_state::PEEK).is_none_or(|p| p.due().is_none())
            && sl.try_untracked(&crate::layout_state::PEEK_INPUT).is_none_or(|pi| pi.queued.borrow().is_empty())));
    if layout_quiet { mask |= SKIP_LAYOUT_QUIET; }
    if !s.kernel.overlays.contains(crate::diag_viewer::OVERLAY_ID) { mask |= SKIP_DIAG_VIEWER_QUIET; }
    if !Tracked::untracked(&s.popup).is_open() { mask |= SKIP_POPUP_QUIET; }
    if crate::plugin_host::runtime::poll_state::is_zero_vm_quiescent(s, now, tx) { mask |= SKIP_PLUGINS_QUIET; }
    mask
}

#[inline]
const fn skip_mask_for(mode: PollMode, idle_mask: u32) -> u32 {
    match mode {
        PollMode::Full => idle_mask,
        PollMode::SameFrame => SKIP_SAME_FRAME | idle_mask,
        PollMode::Quiet => SKIP_SAME_FRAME | SKIP_QUIET | idle_mask,
        PollMode::Drag => SKIP_SAME_FRAME | SKIP_QUIET | SKIP_DRAG | idle_mask,
    }
}

/// Per-system deferral bitmasks evaluated once per resolved schedule into `SkipPlan`.
/// Interactive pickers, overlays, active timeline/panel animations, and agent RPC/MCP executors
/// stay live (`0 ms`) whenever active or armed, while quiescent systems step down to `12.5 Hz`
/// (`80 ms`) on `PollMode::Quiet` scroll/inertia frames.
pub(crate) fn system_skip_flags(name: &'static str) -> u32 {
    match name {
        "windows.persist" | "tab_hibernate.poll" | "keep_awake.poll" | "annotations.poll_saved"
        | "updater.poll_owed" | "windows.peer.behind" | "reconnect.audit"
        | "free_limit.poll" | "servers.health" | "projects.home" | "launch.trace"
        | "appearance.poll" | "text_rendering.poll" | "language.poll" | "diag_capture.poll"
        | "export_logs.poll" | "install_cli.poll"
        | "updater.poll" | "office.poll" | "glitch.poll" | "open_in.poll" | "tips.poll"
        | "automations.poll" | "auto_tab_groups.poll" | "snooze-tabs.poll" => SKIP_SAME_FRAME,
        "settings.search" | "settings.servers_unavailable" | "settings.worktrees"
        | "settings.project" | "settings.about" | "settings.theme_picker"
        | "settings.secrets" | "settings.projects" => SKIP_SETTINGS_CLOSED,
        "restore.persist" | "session_menu.unread" | "session_menu.preferences"
        | "restore.places" | "restore.undo" | "appearance.icons" | "speech.poll"
        | "notifications.poll" | "deep_links.drain" | "flags.poll" | "quote.poll"
        | "line_comments.poll" | "files.reply_links" | "turn_errors.poll" | "go_limit.poll" | "copied.poll"
        | "diagram.poll" | "background.poll" | "location_missing.poll"
        | "session_menu.poll_rename" | "session_menu.poll_delete" | "turn_diffs.poll"
        | "review.poll" | "plugin_host.inspector.poll" | "tab_hints.poll" | "tab_preview.poll"
        | "sidebar-sections.poll" | "new_navigation.poll" | "inbox_model.poll"
        | "session_status.poll" | "tab-groups.poll" | "sidebar-selection.poll"
        | "knobs.sync" | "panels.sync_composer" | "app.output_errors" | "inbox.outbox"
        | "session_viewed.poll" | "history.rewind" | "timeline.math"
        | "composer_input.suggestions" | "composer_input.uploads" | "composer_input.attach"
        | "reconnect.poll" | "session_state.poll" | "status_toast.poll"
        | "plugin_host.pill_attention" | "narrow.poll" | "strip-motion.poll"
        | "restore.show_draft" | "settings.themes_catalog" => SKIP_QUIET,
        "working.sync" | "timeline.dock_morph" | "disclosure.poll" | "timeline.projection"
        | "line_reveal.poll" | "timeline.images" | "subagents.shells"
        | "timeline_extras.todos" | "timeline_extras.agent_rows" | "splash.poll" => SKIP_TIMELINE_QUIET,
        "panels.poll" => SKIP_PANELS_QUIET,
        "terminal.poll" => SKIP_TERMINAL_QUIET,
        "composer_input.dropzone" => SKIP_DROPZONE_QUIET,
        "history.message_nav" => SKIP_HISTORY_QUIET | SKIP_DRAG,
        "history.jump" | "history.fork" => SKIP_HISTORY_QUIET,
        "launch.poll" => SKIP_LAUNCH_QUIET,
        "layout_state.poll" => SKIP_LAYOUT_QUIET,
        "diag_viewer.poll" => SKIP_DIAG_VIEWER_QUIET,
        "popup.poll" => SKIP_POPUP_QUIET,
        "plugin_host.poll" => SKIP_PLUGINS_QUIET,
        "switcher.poll" => SKIP_SWITCHER_IDLE | SKIP_DRAG,
        "workspace_tools.home_search" | "home_hover.poll" => SKIP_HOME_IDLE | SKIP_DRAG,
        "project_switcher.poll" => SKIP_PROJECT_SWITCHER_IDLE | SKIP_DRAG,
        "workspace_tools.branch_picker" => SKIP_BRANCH_PICKER_IDLE | SKIP_DRAG,
        "mentions.poll" => SKIP_MENTIONS_IDLE | SKIP_DRAG,
        "find.poll" => SKIP_FIND_IDLE | SKIP_DRAG,
        "model_picker.hover" => SKIP_MODEL_PICKER_IDLE | SKIP_DRAG,
        "dictation.poll" => SKIP_DICTATION_IDLE | SKIP_DRAG,
        "egg.poll" => SKIP_EGG_IDLE | SKIP_DRAG,
        "hover_prefetch.poll" => SKIP_HOVER_PREFETCH_IDLE,
        "files.poll" => SKIP_FILES_QUIET | SKIP_DRAG,
        "composer_input.commands" => SKIP_SLASH_IDLE,
        "browser.poll" => SKIP_BROWSER_IDLE,
        "browser_rpc.poll" => SKIP_DRAG,
        _ => 0,
    }
}
