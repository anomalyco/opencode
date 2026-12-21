//! The status line holds what it shows. A run's activity can change and change back within a few
//! milliseconds: a step opens on a thought summary that arrives whole and closes at once, then a
//! call starts, so Thinking stood between two Workings for 3–30 ms. In two days of real runs the
//! line turned and turned back within half a second about 20 times an hour. So the active
//! session's line shows a new activity only once it has read steady for [`STATUS_SETTLE`], and
//! keeps what it shows for at least [`STATUS_DWELL`]; a change that turns back before then never
//! shows. Words the same as those shown (Working while a script runs) change nothing.
//!
//! What the user must act on, the host's own words and a retry show at once: a wait on the
//! user, `Preparing`, `Retrying`, and Thinking where it stands apart as its own row, which the
//! timeline draws without asking this line.

use crate::knobs::{STATUS_DWELL, STATUS_SETTLE, secs};
use crate::run_state::LiveActivity;

/// Explicit state machine for the active session's steady status line.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Steady {
    #[default]
    Idle,
    /// Showing `shown` since `since` on the app clock, with no replacement waiting.
    Showing {
        session: String,
        shown: LiveActivity,
        since: f64,
        /// The current thought title or background job summary, stamped with the label.
        heading: Option<String>,
    },
    /// Holding `shown` (since `since`) while `next` (steady since `first`) waits for settle and
    /// dwell to elapse.
    Settling {
        session: String,
        shown: LiveActivity,
        since: f64,
        heading: Option<String>,
        next: LiveActivity,
        first: f64,
    },
}

/// How long a new activity waits, and how long a shown one stays, in seconds.
#[derive(Clone, Copy)]
pub(crate) struct Timing {
    pub settle: f64,
    pub dwell: f64,
}

impl Timing {
    pub fn of(k: &rune_knobs::Knobs) -> Timing {
        Timing { settle: secs(k, &STATUS_SETTLE), dwell: secs(k, &STATUS_DWELL) }
    }
}

pub(crate) enum Event<'a> {
    Seen {
        active: Option<(&'a str, LiveActivity)>,
        now: f64,
        timing: Timing,
        separate: bool,
        /// Whether a just-finished thought folded into an activity group (`Explored 1 search`).
        /// When false, the thought settled onto its own visible `Thought` row above `TurnTail`,
        /// so `Steady` releases `Thinking` at once without dwelling on a duplicate heading.
        thought_folded: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Effects {
    /// True when what the status line visibly shows (`(session, shown, heading)`) changed.
    pub changed: bool,
}

fn urgent(a: LiveActivity, separate: bool) -> bool {
    matches!(a, LiveActivity::WaitingUser(_) | LiveActivity::Preparing(_) | LiveActivity::Retrying)
        || (separate && a == LiveActivity::Thinking)
}

fn immediate(old_shown: LiveActivity, raw: LiveActivity, separate: bool, thought_folded: bool) -> bool {
    urgent(raw, separate)
        || urgent(old_shown, separate)
        || (old_shown == LiveActivity::Thinking && !thought_folded)
}

fn same(a: LiveActivity, b: LiveActivity) -> bool {
    a == b
        || (!matches!(a, LiveActivity::Retrying | LiveActivity::Preparing(_))
            && !matches!(b, LiveActivity::Retrying | LiveActivity::Preparing(_))
            && a.words() == b.words())
}

#[inline]
pub(crate) fn step(state: &mut Steady, event: Event<'_>, heading_for: impl FnOnce(LiveActivity) -> Option<String>) -> Effects {
    let mut heading_for = Some(heading_for);
    step_in(state, event, &mut |activity| heading_for.take().and_then(|f| f(activity)))
}

#[inline(never)]
fn step_in(state: &mut Steady, event: Event<'_>, heading_for: &mut dyn FnMut(LiveActivity) -> Option<String>) -> Effects {
    let Event::Seen { active, now, timing, separate, thought_folded } = event;
    let Some((session, raw)) = active else {
        let changed = !matches!(state, Steady::Idle);
        *state = Steady::Idle;
        return Effects { changed };
    };

    let same_session = match state {
        Steady::Showing { session: s, .. } | Steady::Settling { session: s, .. } => s == session,
        Steady::Idle => false,
    };
    if !same_session {
        *state = Steady::Showing { session: session.to_owned(), shown: raw, since: now, heading: heading_for(raw) };
        return Effects { changed: true };
    }

    let prev = std::mem::take(state);
    let (session_owned, old_shown, since, old_heading, pending) = match prev {
        Steady::Showing { session, shown, since, heading } => (session, shown, since, heading, None),
        Steady::Settling { session, shown, since, heading, next, first } => {
            (session, shown, since, heading, Some((next, first)))
        }
        Steady::Idle => unreachable!(),
    };

    let (shown, since, waiting) = if old_shown == raw {
        (raw, since, None)
    } else if immediate(old_shown, raw, separate, thought_folded) {
        (raw, now, None)
    } else if same(old_shown, raw) {
        (raw, since, None)
    } else {
        let first = match pending {
            Some((n, at)) if same(n, raw) => at,
            _ => now,
        };
        if now + 1e-6 >= due(since, first, timing) {
            (raw, now, None)
        } else {
            (old_shown, since, Some(first))
        }
    };
    // The label and its detail settle together. A thought may lose its title
    // while held; a wait with no remaining jobs must clear its detail.
    let (heading, changed) = match heading_for(shown) {
        None if old_shown == shown && shown == LiveActivity::Thinking => (old_heading, false),
        next => {
            let changed = next != old_heading;
            (next, changed)
        }
    };
    *state = match waiting {
        Some(first) => Steady::Settling { session: session_owned, shown, since, heading, next: raw, first },
        None => Steady::Showing { session: session_owned, shown, since, heading },
    };
    Effects { changed: changed || shown != old_shown }
}

impl Steady {
    /// Whether `self` is currently holding `Thinking` for `session` while `raw` transitions to a
    /// non-`Thinking`, non-urgent activity under grouped thinking (`!separate`) — the only case
    /// where [`step`] and [`Steady::read`] consult `thought_folded`.
    pub fn holds_thinking(&self, session: &str, raw: LiveActivity, separate: bool) -> bool {
        !separate
            && raw != LiveActivity::Thinking
            && !urgent(raw, separate)
            && matches!(
                self,
                Steady::Showing { session: s, shown: LiveActivity::Thinking, .. }
                    | Steady::Settling { session: s, shown: LiveActivity::Thinking, .. }
                    if s == session
            )
    }

    /// What `session`'s line shows while its run reads as `raw`: holds `shown` until settle and
    /// dwell elapse unless the change is immediate or shares the same status words.
    pub fn read(&self, session: &str, raw: LiveActivity, separate: bool, thought_folded: bool) -> LiveActivity {
        match self {
            Steady::Showing { session: s, shown, .. } | Steady::Settling { session: s, shown, .. }
                if s == session && !same(*shown, raw) && !immediate(*shown, raw, separate, thought_folded) =>
            {
                *shown
            }
            _ => raw,
        }
    }

    /// Never pair a new label with the previous activity's heading.
    pub fn heading(&self, session: &str, activity: LiveActivity) -> Option<&str> {
        match self {
            Steady::Showing { session: s, shown, heading, .. }
            | Steady::Settling { session: s, shown, heading, .. }
                if s == session && *shown == activity =>
            {
                heading.as_deref()
            }
            _ => None,
        }
    }

    /// Narrow per-session stamp of visible status activity + heading (`0` when idle or other session).
    pub(crate) fn session_stamp(&self, session: &str) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        match self {
            Steady::Showing { session: s, shown, heading, .. }
            | Steady::Settling { session: s, shown, heading, .. }
                if s == session =>
            {
                let mut h = DefaultHasher::new();
                (*shown, heading.as_deref()).hash(&mut h);
                h.finish()
            }
            _ => 0,
        }
    }

    /// When the activity waiting to show may, on the app clock.
    pub fn due(&self, timing: Timing) -> Option<f64> {
        match self {
            Steady::Settling { since, first, .. } => Some(due(*since, *first, timing)),
            Steady::Idle | Steady::Showing { .. } => None,
        }
    }
}

fn due(since: f64, first: f64, timing: Timing) -> f64 {
    (first + timing.settle).max(since + timing.dwell)
}
