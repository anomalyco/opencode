//! The capsule's settled counts: what the pill shows, held briefly against the rapid
//! back-to-back shells and scripts of a live turn, so its width and the timeline's pill lane
//! never flicker with every shell that exits. A running turn that starts and ends shells every
//! few hundred ms used to shrink and grow the pill on every event, and a split second at zero
//! unmounted it, dropping the whole timeline by the pill lane and yanking it back.

use rune::{Tx, WakeKey};

use super::core_ops;
use crate::SubagentsHost;
use crate::shells::Shells;

/// How long a count the capsule shows survives its drop while its session still runs. Long
/// enough to bridge the gap between back-to-back shells and scripts in one turn.
pub const CAPSULE_HOLD_SECS: f64 = 1.0;
/// The shorter hold once the session itself has gone idle, so a finished turn's pill leaves
/// its work behind promptly.
pub const CAPSULE_IDLE_HOLD_SECS: f64 = 0.35;
/// Window after a manual Stop succeeds during which incoming SSE drops adopt live counts at
/// once instead of starting a hold.
const STOP_SETTLE_SECS: f64 = 1.0;

/// Outcome of [`super::poll`], distinguishing pure settled-capsule ticks (zero `SHELLS` writes
/// outside [`steady`] and no activity or activity-clock change) from full-rebuild changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollChange {
    None,
    CapsuleOnly,
    Full,
}

/// Replaceable host-clock wake slot for the active session's earliest held capsule drop.
const CAPSULE_HOLD_WAKE_KEY: WakeKey = WakeKey::new(0x6361_7073_686f_6c64);

pub(crate) type Counts = (usize, usize, usize);

const fn total(c: Counts) -> usize {
    c.0 + c.1 + c.2
}

/// One category's displayed count (`subagents`, `scripts`, or `shells`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Slot {
    /// Displaying the exact live count.
    Live(usize),
    /// Holding a non-zero previous count `shown` (`> live`) until `until` on `host.clock()`.
    Held { shown: usize, until: f64 },
}

impl Slot {
    const fn shown(self) -> usize {
        match self {
            Self::Live(n) | Self::Held { shown: n, .. } => n,
        }
    }

    const fn hold_until(self) -> Option<f64> {
        match self {
            Self::Live(_) => None,
            Self::Held { until, .. } => Some(until),
        }
    }
}

/// Phase of a visible capsule (`total(counts) > 0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ShownPhase {
    /// First commit showing the capsule for this session (`0 -> N` or session switch): internal
    /// group sub-wipes stay off while the outer pill mounts.
    Mounting,
    /// Capsule was already visible on an earlier commit for this session.
    Steady,
    /// A manual Stop succeeded; drops arriving before `until` adopt live counts at once.
    Stopping { until: f64 },
}

/// Explicit state machine for a window's settled activity capsule counts.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum State {
    /// Outside any session route (`Route::Home`, `Route::Draft`, etc.).
    #[default]
    Off,
    /// Tracking `session` with `(0, 0, 0)` displayed work.
    Empty { scope: String, session: String },
    /// Tracking `session` with non-zero displayed work (`total > 0`).
    Shown {
        scope: String,
        session: String,
        slots: [Slot; 3],
        phase: ShownPhase,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Event<'a> {
    /// Per-poll sync against the active route's session (or `None` off-session) and live counts.
    Sync {
        scope: &'a str,
        session: Option<&'a str>,
        live: Counts,
        busy: bool,
        open: bool,
        clock: f64,
    },
    /// Activity popover is closed (or stayed closed on a 0-live-work click): drop any held
    /// counts on the active session immediately.
    Release {
        scope: &'a str,
        session: Option<&'a str>,
        live: Counts,
    },
    /// A manual Stop request succeeded at `clock`: adopt drops immediately while SSE settles.
    StopSettled {
        scope: &'a str,
        session: Option<&'a str>,
        live: Counts,
        clock: f64,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Effect {
    /// True iff displayed counts changed on the **same** `(scope, session)`.
    pub same_session_changed: bool,
    /// True iff displayed counts, session, or `seen` phase changed (bumps `capsule_stamp`).
    pub view_changed: bool,
    /// Earliest remaining hold deadline on `host.clock()`, or `None` when nothing is held.
    pub next_hold: Option<f64>,
}

fn slots_counts(slots: [Slot; 3]) -> Counts {
    (slots[0].shown(), slots[1].shown(), slots[2].shown())
}

fn next_hold_of(slots: [Slot; 3]) -> Option<f64> {
    slots.into_iter().filter_map(Slot::hold_until).min_by(f64::total_cmp)
}

const fn live_slots(live: Counts) -> [Slot; 3] {
    [Slot::Live(live.0), Slot::Live(live.1), Slot::Live(live.2)]
}

fn step_slot(slot: Slot, live: usize, drop_immediately: bool, busy: bool, clock: f64) -> Slot {
    let hold_secs = if busy { CAPSULE_HOLD_SECS } else { CAPSULE_IDLE_HOLD_SECS };
    match slot {
        Slot::Live(shown) => {
            if live >= shown || drop_immediately {
                Slot::Live(live)
            } else {
                Slot::Held { shown, until: clock + hold_secs }
            }
        }
        Slot::Held { shown, until } => {
            if live >= shown || drop_immediately || clock >= until - 1e-6 {
                Slot::Live(live)
            } else {
                let until = if busy { until } else { until.min(clock + CAPSULE_IDLE_HOLD_SECS) };
                Slot::Held { shown, until }
            }
        }
    }
}

fn fresh_for(scope: &str, session: Option<&str>, live: Counts) -> State {
    match session {
        None => State::Off,
        Some(id) if total(live) == 0 => State::Empty {
            scope: scope.to_owned(),
            session: id.to_owned(),
        },
        Some(id) => State::Shown {
            scope: scope.to_owned(),
            session: id.to_owned(),
            slots: live_slots(live),
            phase: ShownPhase::Mounting,
        },
    }
}

impl State {
    fn shown(&self, scope: &str, session: &str) -> Option<Counts> {
        match self {
            Self::Off => None,
            Self::Empty { scope: sc, session: s } => (sc == scope && s == session).then_some((0, 0, 0)),
            Self::Shown { scope: sc, session: s, slots, .. } => {
                (sc == scope && s == session).then_some(slots_counts(*slots))
            }
        }
    }

    fn seen(&self, session: &str) -> bool {
        matches!(
            self,
            Self::Shown {
                session: s,
                phase: ShownPhase::Steady | ShownPhase::Stopping { .. },
                ..
            } if s == session
        )
    }

    const fn is_shown(&self) -> bool {
        matches!(self, Self::Shown { .. })
    }

    fn next_hold(&self) -> Option<f64> {
        match self {
            Self::Shown { slots, .. } => next_hold_of(*slots),
            Self::Off | Self::Empty { .. } => None,
        }
    }
}

/// Pure capsule transition: updates `state` for `event` and returns the resulting [`Effect`].
pub(crate) fn step(state: &mut State, event: Event<'_>) -> Effect {
    match event {
        Event::Sync { session: None, .. } => {
            let was_off = matches!(state, State::Off);
            *state = State::Off;
            Effect { same_session_changed: false, view_changed: !was_off, next_hold: None }
        }
        Event::Sync { scope, session: Some(id), live, busy, open, clock } => match state {
            State::Empty { scope: sc, session: s } if sc == scope && s == id => {
                if total(live) == 0 {
                    Effect::default()
                } else {
                    let (scope, session) = (std::mem::take(sc), std::mem::take(s));
                    *state = State::Shown {
                        scope,
                        session,
                        slots: live_slots(live),
                        phase: ShownPhase::Mounting,
                    };
                    Effect { same_session_changed: true, view_changed: true, next_hold: None }
                }
            }
            State::Shown { scope: sc, session: s, slots, phase } if sc == scope && s == id => {
                let before = slots_counts(*slots);
                let was_mounting = matches!(*phase, ShownPhase::Mounting);
                let (stopping, next_phase) = match *phase {
                    ShownPhase::Stopping { until } if clock < until => {
                        (true, ShownPhase::Stopping { until })
                    }
                    ShownPhase::Mounting | ShownPhase::Steady | ShownPhase::Stopping { .. } => {
                        (false, ShownPhase::Steady)
                    }
                };
                let drop_now = open || stopping;
                let next_slots = [
                    step_slot(slots[0], live.0, drop_now, busy, clock),
                    step_slot(slots[1], live.1, drop_now, busy, clock),
                    step_slot(slots[2], live.2, drop_now, busy, clock),
                ];
                let after = slots_counts(next_slots);
                let counts_changed = after != before;
                if total(after) == 0 {
                    let (scope, session) = (std::mem::take(sc), std::mem::take(s));
                    *state = State::Empty { scope, session };
                    Effect { same_session_changed: true, view_changed: true, next_hold: None }
                } else {
                    *slots = next_slots;
                    *phase = next_phase;
                    Effect {
                        same_session_changed: counts_changed,
                        view_changed: counts_changed || was_mounting,
                        next_hold: next_hold_of(next_slots),
                    }
                }
            }
            _ => {
                *state = fresh_for(scope, Some(id), live);
                Effect { same_session_changed: false, view_changed: true, next_hold: None }
            }
        },
        Event::Release { session: None, .. } => {
            if state.is_shown() {
                *state = State::Off;
                Effect { same_session_changed: false, view_changed: true, next_hold: None }
            } else {
                Effect::default()
            }
        }
        Event::Release { scope, session: Some(id), live } => match state {
            State::Shown { scope: sc, session: s, slots, phase } if sc == scope && s == id => {
                let before = slots_counts(*slots);
                let was_mounting = matches!(*phase, ShownPhase::Mounting);
                let counts_changed = before != live;
                if total(live) == 0 {
                    let (scope, session) = (std::mem::take(sc), std::mem::take(s));
                    *state = State::Empty { scope, session };
                    Effect { same_session_changed: true, view_changed: true, next_hold: None }
                } else {
                    *slots = live_slots(live);
                    if was_mounting {
                        *phase = ShownPhase::Steady;
                    }
                    Effect {
                        same_session_changed: counts_changed,
                        view_changed: counts_changed || was_mounting,
                        next_hold: None,
                    }
                }
            }
            st => Effect {
                same_session_changed: false,
                view_changed: false,
                next_hold: st.next_hold(),
            },
        },
        Event::StopSettled { scope, session: Some(id), live, clock } => match state {
            State::Shown { scope: sc, session: s, slots, phase } if sc == scope && s == id => {
                let before = slots_counts(*slots);
                let counts_changed = before != live;
                if total(live) == 0 {
                    let (scope, session) = (std::mem::take(sc), std::mem::take(s));
                    *state = State::Empty { scope, session };
                    Effect { same_session_changed: true, view_changed: true, next_hold: None }
                } else {
                    *slots = live_slots(live);
                    *phase = ShownPhase::Stopping { until: clock + STOP_SETTLE_SECS };
                    Effect {
                        same_session_changed: counts_changed,
                        view_changed: counts_changed,
                        next_hold: None,
                    }
                }
            }
            st => Effect {
                same_session_changed: false,
                view_changed: false,
                next_hold: st.next_hold(),
            },
        },
        Event::StopSettled { session: None, .. } => Effect {
            same_session_changed: false,
            view_changed: false,
            next_hold: state.next_hold(),
        },
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Wake {
    #[default]
    Idle,
    Armed(f64),
}

#[derive(Clone, Debug, Default, PartialEq)]
enum Synced {
    #[default]
    None,
    Session {
        scope: String,
        id: String,
        counts: Counts,
    },
}

/// Per-window capsule tracker driving [`State`], its view stamp, and its host-clock wake.
#[derive(Default)]
pub(crate) struct CapsuleTrack {
    state: State,
    version: u64,
    wake: Wake,
    synced: Synced,
}

impl CapsuleTrack {
    pub(crate) fn shown(&self, scope: &str, session: &str) -> Option<Counts> {
        self.state.shown(scope, session)
    }

    pub(crate) fn seen(&self, session: &str) -> bool {
        self.state.seen(session)
    }

    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let state_bytes = match &self.state {
            State::Off => 0,
            State::Empty { scope, session } | State::Shown { scope, session, .. } => {
                scope.capacity().saturating_add(session.capacity())
            }
        };
        let synced_bytes = match &self.synced {
            Synced::None => 0,
            Synced::Session { scope, id, .. } => scope.capacity().saturating_add(id.capacity()),
        };
        state_bytes.saturating_add(synced_bytes)
    }

    pub(crate) fn is_quiet(&self, now_clock: f64) -> bool {
        match (self.state.next_hold(), self.wake) {
            (None, Wake::Idle) => true,
            (Some(until), Wake::Armed(armed)) => {
                (until - armed).abs() <= 1e-9 && until > now_clock + 1e-6
            }
            _ => false,
        }
    }

    fn apply(&mut self, event: Event<'_>, tx: Option<&mut Tx>) -> bool {
        let effect = step(&mut self.state, event);
        if effect.view_changed {
            self.version = self.version.wrapping_add(1);
        }
        if let Some(tx) = tx {
            match (effect.next_hold, self.wake) {
                (None, Wake::Idle) => {}
                (None, Wake::Armed(_)) => {
                    self.wake = Wake::Idle;
                    tx.cancel_wake(CAPSULE_HOLD_WAKE_KEY);
                }
                (Some(until), Wake::Armed(armed)) if (until - armed).abs() <= 1e-9 => {}
                (Some(until), _) => {
                    self.wake = Wake::Armed(until);
                    tx.wake_at_key(CAPSULE_HOLD_WAKE_KEY, until);
                }
            }
        }
        effect.same_session_changed
    }

    pub(super) fn sync(&mut self, scope: &str, active: Option<(&str, Counts)>) -> bool {
        let Some((id, counts)) = active else {
            self.synced = Synced::None;
            return false;
        };
        match &mut self.synced {
            Synced::Session { scope: sc, id: prev_id, counts: prev_counts }
                if sc == scope && prev_id == id =>
            {
                let changed = *prev_counts != counts;
                *prev_counts = counts;
                changed
            }
            Synced::Session { scope: sc, id: prev_id, counts: prev_counts } => {
                if sc != scope {
                    sc.clear();
                    sc.push_str(scope);
                }
                prev_id.clear();
                prev_id.push_str(id);
                *prev_counts = counts;
                false
            }
            Synced::None => {
                self.synced = Synced::Session {
                    scope: scope.to_owned(),
                    id: id.to_owned(),
                    counts,
                };
                false
            }
        }
    }
}

impl Shells {
    /// The capsule's settled counts for `(scope, session)`, when tracked.
    pub(crate) fn capsule_counts(&self, scope: &str, session: &str) -> Option<Counts> {
        self.capsule_track.borrow().shown(scope, session)
    }

    /// A stamp that changes whenever the capsule's displayed counts or visibility do, so the
    /// page region holding the pill (and the timeline's pill lane) rebuilds when a hold settles.
    pub fn capsule_stamp(&self) -> u64 {
        self.capsule_track.borrow().version()
    }
}

/// Settles the capsule's counts each poll against the live counts the poll already saw:
/// adopts new work at once, holds a drop while its session still runs, clears holds immediately
/// when leaving a session, and schedules its wake directly on `host.clock()`. Returns `true`
/// iff displayed counts changed on the same session.
pub(crate) fn steady(host: &mut dyn SubagentsHost, live: Counts, open: bool, tx: &mut Tx) -> bool {
    let same_session_changed = {
        let scope = host.server_scope();
        let active = host.active_session_id();
        let (live, busy) = match active {
            Some(id) => (live, core_ops::subtree_running(host, id)),
            None => ((0, 0, 0), false),
        };
        let open = open || !host.background_activity_enabled();
        let clock = host.clock();
        host.shells().capsule_track.borrow_mut().apply(
            Event::Sync { scope, session: active, live, busy, open, clock },
            Some(tx),
        )
    };
    if same_session_changed {
        let _ = host.shells_mut();
    }
    same_session_changed
}

/// Shows live counts at once for the active session, dropping any held count (the list closed
/// under the capsule, or a click dismissed a held `0`-live-work capsule).
pub(crate) fn release(host: &mut dyn SubagentsHost) {
    if !host.shells().capsule_track.borrow().state.is_shown() {
        return;
    }
    let same_session_changed = {
        let scope = host.server_scope();
        let active = host.active_session_id();
        let live = match active {
            Some(id) if host.background_activity_enabled() => core_ops::live_counts(host, id),
            _ => (0, 0, 0),
        };
        host.shells().capsule_track.borrow_mut().apply(
            Event::Release { scope, session: active, live },
            None,
        )
    };
    if same_session_changed {
        let _ = host.shells_mut();
    }
}

/// A manual Stop settled: adopt current and incoming drops at once instead of holding them.
pub(crate) fn stop_settled(host: &mut dyn SubagentsHost) {
    if !host.shells().capsule_track.borrow().state.is_shown() {
        return;
    }
    let same_session_changed = {
        let scope = host.server_scope();
        let active = host.active_session_id();
        let live = match active {
            Some(id) if host.background_activity_enabled() => core_ops::live_counts(host, id),
            _ => (0, 0, 0),
        };
        let clock = host.clock();
        host.shells().capsule_track.borrow_mut().apply(
            Event::StopSettled { scope, session: active, live, clock },
            None,
        )
    };
    if same_session_changed {
        let _ = host.shells_mut();
    }
}
