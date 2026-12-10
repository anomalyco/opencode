//! Causal Adaptive Drip for streaming assistant replies.
//!
//! Smooths 32 ms or 100 ms server delta batches into steady per-frame byte flow, strictly causal
//! (`cursor <= arrived`), Markdown-safe (never flashes unclosed `*`, `` ` ``, `[label](url`, or
//! dangling block markers), strictly monotonic, and draining over 90 ms when a turn ends.

use std::{cell::{Cell, RefCell}, collections::VecDeque, sync::atomic::{AtomicU64, Ordering}};

use rune::{Tx, WakeKey};
use rustc_hash::{FxHashMap, FxHashSet};

mod drip;
mod snap;

use self::drip::{Drip, DripEvent, DripPhase, DripRole, MAX_ARMED_SPAN, drip_step};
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

/// Domain-prefixed even `WakeKey` allocator (LSB `0`, disjoint from `cold_pack`'s odd keys and
/// static ASCII keys) so multiple `Hold` instances in one runtime never collide.
static NEXT_LINE_REVEAL_WAKE_KEY: AtomicU64 = AtomicU64::new(0xD100_0000_0000_0002);

fn next_wake_key() -> WakeKey {
    WakeKey::new(NEXT_LINE_REVEAL_WAKE_KEY.fetch_add(2, Ordering::Relaxed))
}

/// Explicit timer-arm state on the app clock (deduplicates sub-frame polls and avoids allocating
/// `TxCold` on idle frames when already disarmed).
#[derive(Clone, Copy, Debug, Default)]
enum WakeState {
    #[default]
    Disarmed,
    Armed { key: WakeKey, due: f64 },
}

impl PartialEq for WakeState {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Disarmed, Self::Disarmed) => true,
            (Self::Armed { due: a, .. }, Self::Armed { due: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// Interior-mutable wrapper around `WakeState` whose `Clone` starts disarmed so cloned `Hold`
/// values never alias a live runtime `WakeKey`.
#[derive(Default)]
struct WakeCell(Cell<WakeState>);

impl WakeCell {
    #[inline]
    fn get(&self) -> WakeState {
        self.0.get()
    }

    #[inline]
    fn set(&self, state: WakeState) {
        self.0.set(state);
    }
}

impl Clone for WakeCell {
    fn clone(&self) -> Self {
        Self(Cell::new(WakeState::Disarmed))
    }
}

impl PartialEq for WakeCell {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WakeEvent {
    Arm { now: f64, wait: f64 },
    Disarm,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WakeEffect {
    None,
    WakeAt(WakeKey, f64),
    Cancel(WakeKey),
}

impl WakeState {
    fn step(&mut self, event: WakeEvent) -> WakeEffect {
        match (*self, event) {
            (Self::Disarmed, WakeEvent::Disarm) => WakeEffect::None,
            (Self::Armed { key, .. }, WakeEvent::Disarm) => {
                *self = Self::Disarmed;
                WakeEffect::Cancel(key)
            }
            (Self::Armed { due: armed, .. }, WakeEvent::Arm { now, wait })
                if armed > now + 1e-6 && armed <= now + wait + 1e-6 =>
            {
                WakeEffect::None
            }
            (Self::Armed { key, .. }, WakeEvent::Arm { now, wait }) => {
                let due = now + wait;
                *self = Self::Armed { key, due };
                WakeEffect::WakeAt(key, due)
            }
            (Self::Disarmed, WakeEvent::Arm { now, wait }) => {
                let key = next_wake_key();
                let due = now + wait;
                *self = Self::Armed { key, due };
                WakeEffect::WakeAt(key, due)
            }
        }
    }
}

fn apply_wake(cell: &WakeCell, event: WakeEvent, tx: &mut Tx) {
    let mut state = cell.get();
    let effect = state.step(event);
    cell.set(state);
    match effect {
        WakeEffect::None => {}
        WakeEffect::WakeAt(key, due) => tx.wake_at_key(key, due),
        WakeEffect::Cancel(key) => tx.cancel_wake(key),
    }
}

/// Fast-path skip decision when the watched session's transcript version is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollSkip {
    None,
    Armed,
    Steady,
}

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
        drip.get(session)?.get(message)?.get(&part).map(|d| d.shown)
    }

    /// True while Adaptive Drip is still releasing buffered bytes for `message` in `session`, so
    /// the turn's `Working` status waits until the final word lands before handing off to `Copy`.
    pub fn is_draining(&self, session: &str, message: &str) -> bool {
        let drip = self.drip.borrow();
        if drip.is_empty() {
            return false;
        }
        drip.get(session).and_then(|s| s.get(message))
            .is_some_and(|parts| parts.values().any(|d| d.shown < d.last_len))
    }

    /// True when no streaming text parts are currently tracked by Adaptive Drip.
    pub(crate) fn is_empty(&self) -> bool {
        self.drip.borrow().is_empty()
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

/// Advances Adaptive Drip for the watched session's live turn with zero allocations on seen parts.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    poll_outcome(s, now, tx).changed()
}

fn set_watching(slot: &mut Poll, sid: &str, version: Option<u64>, live: bool, instant: bool, len: usize) {
    match slot {
        Poll::Watching { session, version: v, live: l, instant: i, len: plen } if session == sid => {
            *v = version;
            *l = live;
            *i = instant;
            *plen = len;
        }
        _ => *slot = Poll::Watching { session: sid.to_owned(), version, live, instant, len },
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
        watched_sid.map(|sid| poll_watched(s, sid, now, tx))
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

fn poll_watched<S: TimelineHost>(s: &S, sid: &str, now: f64, tx: &mut Tx) -> PollOutcome {
    let stopped = s.is_session_stopped(sid);
    let live = !stopped && s.is_session_live(sid);
    let instant = s.reduced_motion() || stopped;
    let version = s.transcript_version(sid);
    let hold = s.line_hold();
    let (prior_len, prior, skip) = {
        let poll_ref = hold.poll.borrow();
        let prior_len = match &*poll_ref {
            Poll::Watching { session, len, .. } if session == sid => Some(*len),
            _ => None,
        };
        let prior = match &*poll_ref {
            Poll::Watching { session, version: Some(v), live: l, instant: i, len }
                if session == sid && *l == live && *i == instant =>
            {
                Some((*v, *len))
            }
            _ => None,
        };
        let same_version = prior.is_some_and(|(v, _)| Some(v) == version);
        let skip = if same_version {
            // An armed wake guarantees the next visible word boundary or hold release is at `due`,
            // while matching `(session, version, live, instant)` ensures no transcript or control
            // state changed since `due` was computed.
            if matches!(hold.wake.get(), WakeState::Armed { due, .. } if now + 1e-4 < due && due - now <= MAX_ARMED_SPAN) {
                PollSkip::Armed
            } else if hold.pending.borrow().is_empty() {
                PollSkip::Steady
            } else {
                PollSkip::None
            }
        } else {
            PollSkip::None
        };
        (prior_len, prior, skip)
    };
    match skip {
        PollSkip::Armed => return PollOutcome::default(),
        PollSkip::Steady => {
            apply_wake(&hold.wake, WakeEvent::Disarm, tx);
            return PollOutcome::default();
        }
        PollSkip::None => {}
    }
    let retired = if prior_len.is_none() {
        hold.retire_drips()
    } else {
        false
    };
    let turn_boundary = |m: &opencode_kit::model::Message| {
        matches!(m, opencode_kit::model::Message::User { .. })
            || matches!(m, opencode_kit::model::Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle)
    };
    if !live && hold.is_empty() {
        apply_wake(&hold.wake, WakeEvent::Disarm, tx);
        let same_poll = |len: usize, p: &Poll| {
            matches!(p, Poll::Watching { session, version: v, live: l, instant: i, len: n }
                if session == sid && *v == version && *l == live && *i == instant && *n == len)
        };
        if let Some(len) = s.with_transcript(sid, |t| t.messages.len()) {
            if !same_poll(len, &hold.poll.borrow()) || !hold.pending.borrow().is_empty() {
                let mut seen = hold.seen.borrow_mut();
                let mut seen_order = hold.seen_order.borrow_mut();
                s.with_transcript(sid, |t| {
                    for m in t.messages.iter().rev().take_while(|m| !turn_boundary(m)) {
                        let opencode_kit::model::Message::Assistant(a) = m else { continue };
                        for (pi, p) in a.parts.iter().enumerate() {
                            if let opencode_kit::model::Part::Text { text } = p
                                && !text.is_blank()
                            {
                                Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, pi);
                            }
                        }
                    }
                });
                set_watching(&mut hold.poll.borrow_mut(), sid, version, live, instant, len);
                hold.pending.borrow_mut().clear();
            }
        } else {
            *hold.poll.borrow_mut() = Poll::Unwatched;
            hold.pending.borrow_mut().clear();
        }
        return PollOutcome { retired, tail_stepped: false };
    }
    let from = prior.map_or(0, |(v, _)| {
        if Some(v) == version { usize::MAX } else { s.transcript_changed_from(sid, v).unwrap_or(0) }
    });
    let step_dt = drip_step(s.display_hz());
    let mut next = f64::INFINITY;
    let mut checked = None;
    let mut tail_stepped = false;
    s.with_transcript(sid, |t| {
        // Sub-delta fast path: when transcript version, message count, live, and instant are all
        // unchanged, turn structure and cached `DripRole` are invariant. Step only the 1–2
        // `(mi, pi)` entries already in `hold.pending` in place with zero allocations.
        if let Some((v, prev_len)) = prior
            && Some(v) == version
            && t.messages.len() == prev_len
        {
            let mut pending = hold.pending.borrow_mut();
            let mut drip = hold.drip.borrow_mut();
            let mut seen = hold.seen.borrow_mut();
            let mut seen_order = hold.seen_order.borrow_mut();
            let mut keep_len = 0usize;
            let mut any_done = false;
            let remove_sess = if let Some(sess_map) = drip.get_mut(sid) {
                for idx in 0..pending.len() {
                    let (mi, pi) = pending[idx];
                    let Some(opencode_kit::model::Message::Assistant(a)) = t.messages.get(mi) else { continue };
                    let Some(opencode_kit::model::Part::Text { text }) = a.parts.get(pi) else { continue };
                    let remove_msg = if let Some(msg_map) = sess_map.get_mut(&a.id) {
                        let Some(d) = msg_map.get_mut(&pi) else { continue };
                        let was_draining = d.shown < d.last_len;
                        let text_cow = text.as_cow();
                        let effects = d.step(DripEvent {
                            text: &text_cow,
                            live: d.role.is_live(),
                            superseded: d.role.is_superseded(),
                            instant,
                            now,
                            step_dt,
                        });
                        tail_stepped |= effects.shown_changed || (d.shown < d.last_len) != was_draining;
                        if let Some(w) = effects.next_wake {
                            next = next.min(w);
                            pending[keep_len] = (mi, pi);
                            keep_len += 1;
                        }
                        if d.shown >= d.last_len && d.last_len > 0 {
                            Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, pi);
                        }
                        if matches!(d.phase, DripPhase::Done) {
                            msg_map.remove(&pi);
                            tail_stepped = true;
                            msg_map.is_empty()
                        } else {
                            false
                        }
                    } else {
                        continue;
                    };
                    if remove_msg {
                        sess_map.remove(&a.id);
                        any_done = true;
                    }
                }
                any_done && sess_map.is_empty()
            } else {
                false
            };
            if remove_sess {
                drip.remove(sid);
            }
            pending.truncate(keep_len);
            checked = Some(t.messages.len());
            return;
        }
        let from = if prior.is_none_or(|(_, len)| t.messages.len() < len)
            || t.messages.iter().skip(from).any(|m| matches!(m, opencode_kit::model::Message::User { .. }))
        { 0 } else { from };
        let mut pending = hold.pending.borrow_mut();
        if from == 0 { pending.clear(); }
        let mut drip = hold.drip.borrow_mut();
        // Keep already-active drips in the current turn alive across an appended `Idle` notice or
        // `live` flip so buffered text drains smoothly over 90 ms instead of snapping at turn end.
        let part_has_content = |p: &opencode_kit::model::Part| match p {
            opencode_kit::model::Part::Tool(_) => true,
            opencode_kit::model::Part::Text { text } => !text.is_blank(),
            opencode_kit::model::Part::Reasoning { text, .. } => !text.is_blank(),
        };
        let mut last_idle = None;
        let mut last_content_mi = None;
        let sess_has_drip = drip.get(sid).is_some_and(|m| !m.is_empty());
        for (mi, m) in t.messages.iter().enumerate().rev() {
            match m {
                opencode_kit::model::Message::User { .. } => break,
                opencode_kit::model::Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle => {
                    if last_idle.is_none() {
                        last_idle = Some(mi);
                        if !sess_has_drip {
                            break;
                        }
                    }
                }
                opencode_kit::model::Message::Assistant(a) => {
                    if last_content_mi.is_none() && a.parts.iter().any(part_has_content) {
                        last_content_mi = Some(mi);
                    }
                    if sess_has_drip && let Some(parts) = drip.get(sid).and_then(|sm| sm.get(&a.id)) {
                        pending.extend(parts.keys().copied().map(|pi| (mi, pi)));
                    }
                }
                _ => {}
            }
        }
        // Only edited/new messages need discovery. Stop at any user prompt or `Idle` notice so a
        // previous run's reply is never re-dripped while a follow-up prompt sits in `inboxes`.
        for (mi, m) in t.messages.iter().enumerate().skip(from).rev().take_while(|(_, m)| !turn_boundary(m)) {
            let opencode_kit::model::Message::Assistant(a) = m else { continue };
            pending.extend(a.parts.iter().enumerate().filter_map(|(pi, p)| matches!(p, opencode_kit::model::Part::Text { .. }).then_some((mi, pi))));
        }
        pending.sort_unstable();
        pending.dedup();
        let mut seen = hold.seen.borrow_mut();
        let mut seen_order = hold.seen_order.borrow_mut();
        let mut keep_len = 0usize;
        let mut live_keys = hold.live_keys_scratch.borrow_mut();
        live_keys.clear();
        for idx in 0..pending.len() {
            let (mi, i) = pending[idx];
            let Some(opencode_kit::model::Message::Assistant(a)) = t.messages.get(mi) else { continue };
            let Some(opencode_kit::model::Part::Text { text }) = a.parts.get(i) else { continue };
            if text.is_blank() {
                if let Some(d) = drip_mut(&mut drip, sid, &a.id, i) && d.last_len > 0 {
                    Hold::unmark_seen(&mut seen, sid, &a.id, i);
                    let _ = d.step(DripEvent { text: "", live: false, superseded: false, instant: true, now, step_dt });
                    tail_stepped = true;
                }
                continue;
            }
            let superseded = a.parts[i + 1..].iter().any(part_has_content) || last_content_mi.is_some_and(|last_mi| mi < last_mi);
            let existing = drip.get(sid).and_then(|sm| sm.get(&a.id)).is_some_and(|p| p.contains_key(&i));
            let part_live = live && !superseded && a.completed.is_none() && last_idle.is_none_or(|idle_mi| mi > idle_mi);
            if !part_live && !existing {
                Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, i);
                continue;
            }
            let text_cow = text.as_cow();
            let (d, created_behind) = if let Some(d) = drip_mut(&mut drip, sid, &a.id, i) {
                (d, false)
            } else {
                // Entering a session, completed assistant steps, and non-trailing parts start
                // at full length so only bytes arriving while viewing this session animate.
                let already_seen = prior_len.is_none() || a.completed.is_some() || superseded || Hold::has_seen(&seen, sid, &a.id, i);
                let sess_map = match drip.get_mut(sid) { Some(m) => m, None => drip.entry(sid.to_owned()).or_default() };
                let msg_map = match sess_map.get_mut(&a.id) { Some(m) => m, None => sess_map.entry(a.id.clone()).or_default() };
                let d = msg_map.entry(i).or_insert_with(|| Drip::new(&text_cow, part_live, already_seen, instant, now));
                let behind = d.shown < text.len();
                (d, behind)
            };
            let was_draining = d.shown < d.last_len;
            d.message = mi;
            d.role = DripRole::from_flags(part_live, superseded);
            let effects = d.step(DripEvent { text: &text_cow, live: part_live, superseded, instant, now, step_dt });
            tail_stepped |= created_behind || effects.shown_changed || (d.shown < d.last_len) != was_draining;
            if let Some(w) = effects.next_wake {
                next = next.min(w);
                pending[keep_len] = (mi, i);
                keep_len += 1;
            }
            if d.shown >= d.last_len && d.last_len > 0 {
                Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, i);
            }
            live_keys.push((mi, i));
        }
        pending.truncate(keep_len);
        drip.retain(|session, messages| {
            messages.retain(|msg_id, parts| {
                let before = parts.len();
                parts.retain(|&part, d| {
                    session == sid
                        && !matches!(d.phase, DripPhase::Done)
                        && t.messages.get(d.message).is_some_and(|m| m.id() == msg_id.as_str())
                        && (d.message < from || live_keys.binary_search(&(d.message, part)).is_ok())
                });
                let removed = parts.len() != before;
                if session == sid && prior_len.is_some() {
                    tail_stepped |= removed;
                }
                !parts.is_empty()
            });
            !messages.is_empty()
        });
        live_keys.clear();
        if live_keys.capacity() > 64 { live_keys.shrink_to(64); }
        checked = Some(t.messages.len());
    });
    let mut poll = hold.poll.borrow_mut();
    match checked {
        Some(len) => set_watching(&mut poll, sid, version, live, instant, len),
        None => {
            *poll = Poll::Unwatched;
            hold.pending.borrow_mut().clear();
        }
    }
    let wake_event = if next.is_finite() {
        WakeEvent::Arm { now, wait: next.max(0.0) }
    } else {
        WakeEvent::Disarm
    };
    apply_wake(&hold.wake, wake_event, tx);
    PollOutcome { retired, tail_stepped }
}
