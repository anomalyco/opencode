//! Causal Adaptive Drip for streaming assistant replies.
//!
//! Smooths 32 ms or 100 ms server delta batches into steady per-frame byte flow, strictly causal
//! (`cursor <= arrived`), Markdown-safe (never flashes unclosed `*`, `` ` ``, `[label](url`, or
//! dangling block markers), strictly monotonic, and draining over 90 ms when a turn ends.

use std::{cell::RefCell, collections::VecDeque};

use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};

mod bytes;
mod drip;
mod snap;
pub(crate) mod wake;
mod watch;

use self::drip::{Drip, DripPhase};
use self::wake::{WakeCell, WakeEvent, WakeState, apply_wake};
use crate::TimelineHost;

/// Eviction FIFO entry for `(session_id, message_id, part_index)`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PartKey {
    session: String,
    message: String,
    part: usize,
}

type DripMap = FxHashMap<String, FxHashMap<String, FxHashMap<usize, Drip>>>;
type SeenMap = FxHashMap<String, FxHashMap<String, FxHashSet<usize>>>;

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
    /// Nested `session -> message -> part` set for zero-allocation `O(1)` `&str` lookups so
    /// switching tabs, closing Settings, or starting a follow-up turn never replays settled text.
    seen: RefCell<SeenMap>,
    seen_order: RefCell<VecDeque<PartKey>>,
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
        len: usize,
    },
}

const SEEN_CAP: usize = 1024;

impl Hold {
    #[inline]
    fn has_seen(seen: &SeenMap, session: &str, message: &str, part: usize) -> bool {
        seen.get(session).and_then(|m| m.get(message)).is_some_and(|p| p.contains(&part))
    }

    fn mark_seen(seen: &mut SeenMap, order: &mut VecDeque<PartKey>, session: &str, message: &str, part: usize) {
        if Self::has_seen(seen, session, message, part) {
            return;
        }
        if order.len() >= SEEN_CAP
            && let Some(oldest) = order.pop_front()
        {
            Self::unmark_seen(seen, &oldest.session, &oldest.message, oldest.part);
        }
        seen.entry(session.to_owned())
            .or_default()
            .entry(message.to_owned())
            .or_default()
            .insert(part);
        order.push_back(PartKey { session: session.to_owned(), message: message.to_owned(), part });
    }

    fn unmark_seen(seen: &mut SeenMap, session: &str, message: &str, part: usize) {
        let Some(msgs) = seen.get_mut(session) else { return };
        if let Some(parts) = msgs.get_mut(message) {
            parts.remove(&part);
            if parts.is_empty() { msgs.remove(message); }
        }
        if msgs.is_empty() { seen.remove(session); }
    }

    /// Retires all active drips, marking them seen so unwatched text snaps cleanly on return
    /// instead of burst-draining stale backlog.
    fn retire_drips(&self) -> bool {
        let mut drip = self.drip.borrow_mut();
        if drip.is_empty() {
            return false;
        }
        let mut seen = self.seen.borrow_mut();
        let mut seen_order = self.seen_order.borrow_mut();
        let mut had_unreleased = false;
        for (session, messages) in drip.drain() {
            for (message, parts) in messages {
                for (part, d) in parts {
                    had_unreleased |= d.shown < d.last_len || matches!(d.phase, DripPhase::SupersededFlush { .. });
                    if d.last_len > 0 {
                        Self::mark_seen(&mut seen, &mut seen_order, &session, &message, part);
                    }
                }
            }
        }
        had_unreleased
    }

    /// Bytes of part `part` of `message` in `session` revealed so far while Adaptive Drip runs.
    pub fn paced(&self, session: &str, message: &str, part: usize) -> Option<usize> {
        let drip = self.drip.borrow();
        if drip.is_empty() {
            return None;
        }
        drip.get(session)?.get(message)?.get(&part).filter(|d| d.phase != DripPhase::AwaitingEnd).map(|d| d.shown)
    }

    /// True while Adaptive Drip is releasing bytes or waiting for the last interrupted ink, so
    /// the turn's `Working` status waits until the final word lands before handing off to `Copy`.
    pub fn is_draining(&self, session: &str, message: &str) -> bool {
        let drip = self.drip.borrow();
        if drip.is_empty() {
            return false;
        }
        drip.get(session).and_then(|s| s.get(message))
            .is_some_and(|parts| parts.values().any(Drip::draining))
    }

    pub(crate) fn has_draining(&self, session: &str) -> bool {
        self.drip.borrow().get(session).is_some_and(|messages| {
            messages.values().any(|parts| parts.values().any(Drip::draining))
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
                (msg.as_str(), part, d.shown, d.draining()).hash(&mut h);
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

/// Retires active drips, marks existing streaming parts seen, and resets the watch slot to
/// `Poll::Unwatched` so a resynced open transcript lands at full byte length with zero drip replay.
pub fn settle<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
    let _ = reset_unwatched(s, tx, false);
}

/// Advances Adaptive Drip for the watched session's live turn with zero allocations on seen parts.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    poll_outcome(s, now, tx).changed()
}

fn set_watching(slot: &mut Poll, sid: &str, version: Option<u64>, live: bool, instant: bool, coalesce: bool, len: usize) {
    match slot {
        Poll::Watching { session, version: v, live: l, instant: i, coalesce: c, len: plen } if session == sid => {
            *v = version;
            *l = live;
            *i = instant;
            *c = coalesce;
            *plen = len;
        }
        _ => *slot = Poll::Watching { session: sid.to_owned(), version, live, instant, coalesce, len },
    }
}

fn reset_unwatched<S: TimelineHost>(s: &mut S, tx: &mut Tx, clear_only: bool) -> PollOutcome {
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
        if clear_only {
            let mut drip = hold.drip.borrow_mut();
            let had = !drip.is_empty();
            if had { drip.clear(); }
            had
        } else {
            hold.retire_drips()
        }
    };
    if retired { let _ = s.line_hold_mut(); }
    PollOutcome { retired, tail_stepped: false }
}

fn drip_mut<'a>(drip: &'a mut DripMap, sid: &str, msg: &str, part: usize) -> Option<&'a mut Drip> {
    drip.get_mut(sid)?.get_mut(msg)?.get_mut(&part)
}

/// Advances Adaptive Drip and reports whether unwatched drips retired or the watched tail stepped.
pub fn poll_outcome<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> PollOutcome {
    if !crate::experiments::drip(s.knobs()) {
        return reset_unwatched(s, tx, true);
    }
    let outcome = {
        let watched_sid = (tx.window_visible() && s.is_timeline_visible())
            .then(|| s.active_session_id())
            .flatten()
            .filter(|sid| !s.ends().is_far_untracked(sid));
        watched_sid.map(|sid| watch::poll_watched(s, sid, now, tx))
    };
    match outcome {
        Some(outcome) => {
            if outcome.changed() {
                let _ = s.line_hold_mut();
            }
            outcome
        }
        None => reset_unwatched(s, tx, false),
    }
}
