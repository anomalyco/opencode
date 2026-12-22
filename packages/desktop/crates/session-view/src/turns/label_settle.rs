//! Per-group motion & settle-grace tracking for activity labels (`turns/labels.rs`).
//!
//! Keeps `RollingText` (`odo-*`), `InlineSwap` (`noun-*`), and `SLIDE` layout motion mounted while
//! a freshly closed (`live: true -> false`) activity group finishes any in-flight roll or word
//! swap, then releases it cleanly into static `PaintKeep`-reusable `text()`.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};

use crate::TimelineHost;
use crate::activity::label as activity;

use super::labels::Label;

/// Settle hold (seconds) after a live activity label's words or counts last changed before
/// swapping `RollingText` / `InlineSwap` back to static `PaintKeep`-reusable `text()`.
/// Covers `ROLL`/`SLIDE` (`Spring::new(0.36, 0.0)`) settling below `1/(128*scale)` plus
/// `InlineSwap` fades so `animate: true -> false` never aborts a mid-roll digit.
const LABEL_SETTLE_SECS: f64 = 0.85;

#[derive(Clone, Copy)]
struct GroupMotion {
    label: LabelPhase,
    was_live: bool,
    slice_hash: u64,
    settle_until: f64,
}

// A memo verification rebuild is not a second label. Only a different
// payload can arm insertion wipes on an already mounted group.
#[derive(Clone, Copy)]
enum LabelPhase {
    Unseen,
    Initial(u64),
    Updated(u64),
}

impl LabelPhase {
    fn seen(self) -> bool { !matches!(self, Self::Unseen) }
    fn observe(&mut self, hash: u64) -> bool {
        match *self {
            Self::Unseen => *self = Self::Initial(hash),
            Self::Initial(h) | Self::Updated(h) if h != hash => {
                *self = Self::Updated(hash);
                return true;
            }
            _ => {}
        }
        false
    }
}

const SEEN_GROUPS_CAP: usize = 512;
type SeenGroupsCache = crate::timeline::lru::SessionLru<(u64, usize), GroupMotion, SEEN_GROUPS_CAP>;

thread_local! {
    /// Group keys already painted once, so initial mount lands at rest while subsequent train cars
    /// and clauses reveal smoothly on live updates. Also tracks per-group settle deadlines so a
    /// freshly closed group finishes any in-flight odometer roll or `InlineSwap` before switching
    /// to `PaintKeep`-reusable static text. Stored in a bounded 512-entry LRU (zero heap strings).
    static SEEN_GROUPS: RefCell<SeenGroupsCache> = RefCell::new(crate::timeline::lru::SessionLru::new());
    /// Earliest armed settle deadline across `!live` groups (`f64::INFINITY` when idle).
    static NEXT_SETTLE_DUE: Cell<f64> = const { Cell::new(f64::INFINITY) };
}

fn seen_group_key(key: &str) -> (u64, usize) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    (hasher.finish(), key.len())
}

pub(super) fn hash_activity(a: &activity::Activity) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    a.cars.len().hash(&mut h);
    for car in &a.cars {
        car.id.hash(&mut h);
        car.verb.hash(&mut h);
        car.chips.hash(&mut h);
        car.clauses.len().hash(&mut h);
        for c in &car.clauses {
            c.id.hash(&mut h);
            c.count.hash(&mut h);
            c.text.hash(&mut h);
        }
    }
    h.finish()
}

pub(super) fn hash_used_label(l: &Label) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    l.count.hash(&mut h);
    l.text.hash(&mut h);
    h.finish()
}

#[inline]
fn arm_settle_due(until: f64) {
    if until.is_finite() && until < NEXT_SETTLE_DUE.get() {
        NEXT_SETTLE_DUE.set(until);
    }
}

/// Records the closed summary hash of a live group row so a same-frame final update + close still
/// finishes its roll/swap before switching to static text.
pub(crate) fn note_live_slice(key: &str, slice_hash: u64) {
    let k = seen_group_key(key);
    SEEN_GROUPS.with_borrow_mut(|cache| {
        if let Some(m) = cache.get_mut(&k) {
            m.was_live = true;
            m.slice_hash = slice_hash;
        } else {
            cache.insert_or_evict(
                k,
                GroupMotion { label: LabelPhase::Unseen, was_live: true, slice_hash, settle_until: 0.0 },
            );
        }
    });
}

/// Whether a `!live` group row still has an in-flight label animation settling and must keep
/// `RollingText` / `InlineSwap` mounted until its settle deadline elapses. Historical and already
/// settled rows short-circuit on the thread-local LRU with zero `Tracked` reads.
#[inline]
pub(crate) fn group_settling<S: TimelineHost>(s: &S, key: &str, closed_slice_hash: Option<u64>) -> bool {
    group_settling_in(s.smooth_timeline() && !s.reduced_motion(), key, closed_slice_hash, &|| {
        s.working_state().poll_clock()
    })
}

#[inline(never)]
fn group_settling_in(enabled: bool, key: &str, closed_slice_hash: Option<u64>, poll_clock: &dyn Fn() -> f64) -> bool {
    let k = seen_group_key(key);
    if !enabled {
        SEEN_GROUPS.with_borrow_mut(|cache| {
            if let Some(m) = cache.get_mut(&k) {
                m.was_live = false;
                m.settle_until = 0.0;
            }
        });
        return false;
    }
    let needs_clock = SEEN_GROUPS.with_borrow(|cache| {
        cache.get(&k).is_some_and(|m| m.settle_until > 0.0 || (m.was_live && m.label.seen()))
    });
    if !needs_clock {
        return false;
    }
    let now = poll_clock();
    SEEN_GROUPS.with_borrow_mut(|cache| {
        let Some(m) = cache.get_mut(&k) else { return false };
        let active = m.was_live || m.settle_until > now;
        m.was_live = false;
        if active && let Some(sh) = closed_slice_hash {
            if m.label.seen() && m.slice_hash != 0 && sh != m.slice_hash {
                m.slice_hash = sh;
                m.settle_until = m.settle_until.max(now + LABEL_SETTLE_SECS);
            } else if m.slice_hash == 0 {
                m.slice_hash = sh;
            }
        }
        if m.settle_until > now {
            arm_settle_due(m.settle_until);
            true
        } else {
            m.settle_until = 0.0;
            false
        }
    })
}

/// Read-only settle check for `turns::group`'s trigger and label builders.
#[inline]
pub(super) fn is_settling<S: TimelineHost>(s: &S, key: &str) -> bool {
    is_settling_in(s.smooth_timeline() && !s.reduced_motion(), key, &|| s.working_state().poll_clock())
}

#[inline(never)]
fn is_settling_in(enabled: bool, key: &str, poll_clock: &dyn Fn() -> f64) -> bool {
    if !enabled {
        return false;
    }
    let k = seen_group_key(key);
    let until = SEEN_GROUPS.with_borrow(|cache| cache.get(&k).map_or(0.0, |m| m.settle_until));
    if until > 0.0 && until > poll_clock() {
        arm_settle_due(until);
        true
    } else {
        false
    }
}

/// Earliest armed label settle deadline for `working::arm_with`.
pub(crate) fn next_settle_due() -> Option<f64> {
    let due = NEXT_SETTLE_DUE.get();
    due.is_finite().then_some(due)
}

/// O(1) idle-tick probe: whether any settling activity label's deadline has elapsed.
pub(crate) fn has_due_settle(clock: f64) -> bool {
    NEXT_SETTLE_DUE.get() <= clock
}

/// Clears elapsed activity-label settle holds and returns `true` when at least one settled so
/// `working::sync` can invalidate settling rows into `PaintKeep`-reusable static text.
pub(crate) fn settle_due(clock: f64) -> bool {
    if NEXT_SETTLE_DUE.get() > clock {
        return false;
    }
    let mut next_min = f64::INFINITY;
    let mut settled_any = false;
    SEEN_GROUPS.with_borrow_mut(|cache| {
        for m in cache.values_mut() {
            if m.settle_until > 0.0 {
                if m.settle_until <= clock {
                    m.settle_until = 0.0;
                    settled_any = true;
                } else {
                    next_min = next_min.min(m.settle_until);
                }
            }
        }
    });
    NEXT_SETTLE_DUE.set(next_min);
    settled_any
}

/// Motion state for an activity or summary label during one render.
#[derive(Clone, Copy)]
pub(super) struct LabelMotion {
    pub(super) animate: bool,
    pub(super) seen_before: bool,
}

/// Resolves whether a label should stay animated (`live` or settling) and whether its group has
/// already painted once. Tracks live label hashes and refreshes the settle deadline whenever a
/// count or noun changes mid-settle window so a new roll/swap is never cut short by static text.
#[inline]
pub(super) fn label_motion<S: TimelineHost>(
    s: &S,
    key: &str,
    live: bool,
    label_hash: impl FnOnce() -> u64,
) -> LabelMotion {
    let mut label_hash = Some(label_hash);
    label_motion_in(
        s.smooth_timeline() && !s.reduced_motion(),
        key,
        live,
        &|| s.working_state().poll_clock(),
        &mut || label_hash.take().map_or(0, |f| f()),
    )
}

#[inline(never)]
fn label_motion_in(
    enabled: bool,
    key: &str,
    live: bool,
    poll_clock: &dyn Fn() -> f64,
    label_hash: &mut dyn FnMut() -> u64,
) -> LabelMotion {
    if !enabled {
        return LabelMotion { animate: false, seen_before: false };
    }
    let k = seen_group_key(key);
    if live {
        let hash = label_hash();
        let now = poll_clock();
        let seen_before = SEEN_GROUPS.with_borrow_mut(|cache| {
            let (m, _) = cache.get_or_insert_with(k, || GroupMotion {
                label: LabelPhase::Unseen,
                was_live: true,
                slice_hash: 0,
                settle_until: 0.0,
            });
            m.was_live = true;
            if m.label.observe(hash) {
                m.settle_until = m.settle_until.max(now + LABEL_SETTLE_SECS);
            }
            matches!(m.label, LabelPhase::Updated(_))
        });
        return LabelMotion { animate: true, seen_before };
    }
    let has_deadline = SEEN_GROUPS.with_borrow(|cache| cache.get(&k).is_some_and(|m| m.settle_until > 0.0));
    if !has_deadline {
        return LabelMotion { animate: false, seen_before: false };
    }
    let now = poll_clock();
    let settling = SEEN_GROUPS.with_borrow_mut(|cache| {
        let Some(m) = cache.get_mut(&k) else { return false };
        if m.settle_until <= now {
            m.settle_until = 0.0;
            return false;
        }
        let hash = label_hash();
        if m.label.observe(hash) {
            m.settle_until = m.settle_until.max(now + LABEL_SETTLE_SECS);
        }
        arm_settle_due(m.settle_until);
        true
    });
    LabelMotion { animate: settling, seen_before: settling }
}
