//! Causal Adaptive Drip for streaming assistant replies.
//!
//! Smooths 32 ms or 100 ms server delta batches into steady per-frame byte flow, strictly causal
//! (`cursor <= arrived`), Markdown-safe (never flashes unclosed `*`, `` ` ``, `[label](url`, or
//! dangling block markers), strictly monotonic, and draining over 90 ms when a turn ends.

use std::{cell::RefCell, collections::VecDeque};

use rune::Tx;
use rustc_hash::FxHashMap;
use std::num::NonZeroU64;

mod bytes;
mod drip;
mod snap;
pub(crate) mod wake;
mod watch;

pub use self::{drip::MAX_ARMED_SPAN, wake::EARLY_WAKE_GUARD};
use self::drip::{Drip, DripPhase};
use self::wake::{WakeCell, WakeEvent, WakeState, apply_wake};
use crate::TimelineHost;

type DripMap = FxHashMap<String, FxHashMap<String, FxHashMap<usize, Drip>>>;

/// How much of each live streaming text part shows while Adaptive Drip paces batches.
#[derive(Clone, Default, PartialEq)]
pub struct Hold {
    /// Interior-mutable so sub-word cursor ticks and non-text transcript updates never bump
    /// `Tracked<Hold>`; [`poll`] touches `line_hold_mut()` only when visible output changes.
    drip: RefCell<DripMap>,
    poll: RefCell<Poll>,
    pending: RefCell<Vec<(usize, usize)>>,
    /// Reusable scratch buffer for full sync passes so sub-delta and sync frames avoid reallocs.
    live_keys_scratch: RefCell<Vec<(usize, usize)>>,
    wake: WakeCell,
    /// Last observed byte length by verified append epoch.
    seen: RefCell<FxHashMap<NonZeroU64, usize>>,
    seen_order: RefCell<VecDeque<NonZeroU64>>,
}

/// Explicit watch state of the window's single visible timeline slot.
#[derive(Clone, Default, PartialEq)]
enum Poll {
    #[default]
    Unwatched,
    Watching {
        session: String,
        version: Option<u64>,
        live: bool,
        instant: bool,
        coalesce: bool,
        expanded: (u64, u64),
        thinking: (bool, bool),
        len: usize,
    },
}

const SEEN_CAP: usize = 1024;

impl Hold {
    /// Epochs belong to exactly one append-only part. A retry or snapshot
    /// cannot inherit an old cursor, even when message and part IDs match.
    fn observe(&self, epoch: NonZeroU64, len: usize) -> usize {
        let mut seen = self.seen.borrow_mut();
        if let Some(previous) = seen.get_mut(&epoch) {
            return std::mem::replace(previous, len).min(len);
        }
        let mut order = self.seen_order.borrow_mut();
        if order.len() >= SEEN_CAP && let Some(oldest) = order.pop_front() {
            seen.remove(&oldest);
        }
        order.push_back(epoch);
        seen.insert(epoch, len);
        0
    }

    fn retire_drips(&self) -> bool {
        let mut drip = self.drip.borrow_mut();
        let mut retired = false;
        for messages in drip.drain().map(|(_, m)| m) {
            for parts in messages.into_values() {
                retired |= parts.values().any(|d| d.draining() || matches!(d.phase, DripPhase::SupersededFlush { .. }));
            }
        }
        retired
    }

    /// Bytes of part `part` of `message` in `session` revealed so far while Adaptive Drip runs.
    pub fn paced(&self, session: &str, message: &str, part: usize) -> Option<usize> {
        self.presentation(session, message, part, 0.0).0
    }

    /// Both row builders must seed Rune's word frontier at full opacity for the
    /// initial projection (packages/session-ui/src/components/markdown.tsx).
    pub(crate) fn presentation(&self, session: &str, message: &str, part: usize, fade: f32) -> (Option<usize>, f32) {
        let drip = self.drip.borrow();
        let part = drip.get(session).and_then(|m| m.get(message)).and_then(|p| p.get(&part));
        match part {
            Some(d) if d.phase != DripPhase::AwaitingEnd => (Some(d.shown), if d.has_live_ink() { fade } else { 0.0 }),
            _ => (None, 0.0),
        }
    }

    pub(crate) fn document_fade(&self, session: &str, message: &str, part: usize, split: bool, fade: f32) -> f32 {
        let mut drip = self.drip.borrow_mut();
        let Some(d) = drip_mut(&mut drip, session, message, part) else { return fade };
        d.document.step(split, d.shown, fade)
    }

    /// True while Adaptive Drip is releasing bytes or waiting for the last interrupted ink, so
    /// the turn's `Working` status waits until the final word lands before handing off to `Copy`.
    pub fn is_draining(&self, session: &str, message: &str) -> bool {
        let drip = self.drip.borrow();
        if drip.is_empty() {
            return false;
        }
        drip.get(session).and_then(|s| s.get(message))
            .is_some_and(|parts| parts.values().any(|d| !d.reasoning && d.draining()))
    }

    pub(crate) fn has_draining(&self, session: &str) -> bool {
        self.drip.borrow().get(session).is_some_and(|messages| {
            messages.values().any(|parts| parts.values().any(|d| !d.reasoning && d.draining()))
        })
    }

    /// True when no streaming text parts are currently tracked by Adaptive Drip.
    pub fn is_empty(&self) -> bool {
        self.drip.borrow().is_empty()
    }

    /// App-clock deadline of an armed Adaptive Drip wake, or `None` when disarmed.
    #[inline]
    pub fn next_wake_due(&self) -> Option<f64> {
        match self.wake.get() {
            WakeState::Armed { due, .. } => Some(due),
            WakeState::Disarmed => None,
        }
    }

    /// Narrow per-session drip progress stamp (`0` in O(1) for every idle or inactive tab).
    pub fn session_stamp(&self, session: &str) -> u64 {
        let drip = self.drip.borrow();
        let Some(msgs) = drip.get(session).filter(|m| !m.is_empty()) else {
            return 0;
        };
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut sum = 0u64;
        for (msg, parts) in msgs {
            for (&part, d) in parts {
                let mut h = DefaultHasher::new();
                (msg.as_str(), part, d.shown, d.has_live_ink(), d.draining()).hash(&mut h);
                sum = sum.wrapping_add(h.finish());
            }
        }
        sum.max(1)
    }
}

/// Per-frame outcome of [`poll_outcome`], separating background drip retirement from watched tail motion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollOutcome {
    /// Unwatched or disabled drips were retired, dirtying `Tracked<Hold>`.
    pub retired: bool,
    /// The currently watched session's own drips advanced or drained.
    pub tail_stepped: bool,
}

impl PollOutcome {
    /// Whether `Tracked<Hold>` changed this frame (`retired || tail_stepped`).
    #[inline]
    pub fn changed(self) -> bool {
        self.retired || self.tail_stepped
    }
}

mod ops {
    use rune::Tx;

    use super::{Hold, PollOutcome, watch};
    use crate::TimelineHost;
    use crate::jump::Ends;

    pub(super) trait LineRevealOps: 'static {
        fn line_hold(&self) -> &Hold;
        fn line_hold_mut(&mut self) -> &mut Hold;
        fn is_timeline_visible(&self) -> bool;
        fn active_session_id(&self) -> Option<&str>;
        fn ends(&self) -> &Ends;
        fn poll_watched(&self, sid: &str, now: f64, tx: &mut Tx) -> PollOutcome;
    }

    const _: Option<&dyn LineRevealOps> = None;

    impl<S: TimelineHost> LineRevealOps for S {
        fn line_hold(&self) -> &Hold {
            <S as TimelineHost>::line_hold(self)
        }

        fn line_hold_mut(&mut self) -> &mut Hold {
            <S as TimelineHost>::line_hold_mut(self)
        }

        fn is_timeline_visible(&self) -> bool {
            <S as TimelineHost>::is_timeline_visible(self)
        }

        fn active_session_id(&self) -> Option<&str> {
            <S as TimelineHost>::active_session_id(self)
        }

        fn ends(&self) -> &Ends {
            <S as TimelineHost>::ends(self)
        }

        fn poll_watched(&self, sid: &str, now: f64, tx: &mut Tx) -> PollOutcome {
            watch::poll_watched(self, sid, now, tx)
        }
    }
}

/// Retire the old cursor. The first poll after resync paints the entire snapshot settled.
#[inline]
pub fn settle<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
    let _ = reset_unwatched(s, tx);
}

/// Advances Adaptive Drip for the watched session's live turn with zero allocations on seen parts.
#[inline]
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    poll_outcome_inner(s, now, tx).changed()
}

#[allow(clippy::too_many_arguments)]
fn set_watching(slot: &mut Poll, sid: &str, version: Option<u64>, live: bool, instant: bool, coalesce: bool, expanded: (u64, u64), thinking: (bool, bool), len: usize) {
    match slot {
        Poll::Watching { session, version: v, live: l, instant: i, coalesce: c, expanded: e, thinking: th, len: plen } if session == sid => {
            *v = version;
            *l = live;
            *i = instant;
            *c = coalesce;
            *e = expanded;
            *th = thinking;
            *plen = len;
        }
        _ => *slot = Poll::Watching { session: sid.to_owned(), version, live, instant, coalesce, expanded, thinking, len },
    }
}

#[inline(never)]
fn reset_unwatched(s: &mut dyn ops::LineRevealOps, tx: &mut Tx) -> PollOutcome {
    let retired = {
        let hold = s.line_hold();
        if hold.wake.get() == WakeState::Disarmed
            && matches!(&*hold.poll.borrow(), Poll::Unwatched)
            && hold.drip.borrow().is_empty()
        {
            return PollOutcome::default();
        }
        apply_wake(&hold.wake, WakeEvent::Disarm, tx);
        *hold.poll.borrow_mut() = Poll::Unwatched;
        hold.pending.borrow_mut().clear();
        let mut scratch = hold.live_keys_scratch.borrow_mut();
        scratch.clear();
        if scratch.capacity() > 64 { scratch.shrink_to(0); }
        hold.retire_drips()
    };
    if retired { let _ = s.line_hold_mut(); }
    PollOutcome { retired, tail_stepped: false }
}

fn drip_mut<'a>(drip: &'a mut DripMap, sid: &str, msg: &str, part: usize) -> Option<&'a mut Drip> {
    drip.get_mut(sid)?.get_mut(msg)?.get_mut(&part)
}

/// Advances Adaptive Drip and reports whether unwatched drips retired or the watched tail stepped.
#[inline]
pub fn poll_outcome<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> PollOutcome {
    poll_outcome_inner(s, now, tx)
}

#[inline(never)]
fn poll_outcome_inner(s: &mut dyn ops::LineRevealOps, now: f64, tx: &mut Tx) -> PollOutcome {
    let outcome = {
        let watched_sid = (tx.window_visible() && s.is_timeline_visible())
            .then(|| s.active_session_id())
            .flatten()
            .filter(|sid| !s.ends().is_far_untracked(sid));
        watched_sid.map(|sid| s.poll_watched(sid, now, tx))
    };
    match outcome {
        Some(outcome) => {
            if outcome.changed() {
                let _ = s.line_hold_mut();
            }
            outcome
        }
        None => reset_unwatched(s, tx),
    }
}
