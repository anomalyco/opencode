//! Causal Adaptive Drip for streaming assistant replies.
//!
//! Smooths 32 ms or 100 ms server delta batches into steady per-frame byte flow, strictly causal
//! (`cursor <= arrived`), Markdown-safe (never flashes unclosed `*`, `` ` ``, `[label](url`, or
//! dangling block markers), strictly monotonic, and draining over 90 ms when a turn ends.

use std::{cell::{Cell, RefCell}, collections::VecDeque};

use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};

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

/// Explicit timer-arm state on the app clock (deduplicates sub-frame polls).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum WakeState {
    #[default]
    Disarmed,
    Armed { due: f64 },
}

/// How much of each live streaming text part shows while Adaptive Drip paces batches.
#[derive(Clone, Default, PartialEq)]
pub struct Hold {
    /// Interior-mutable so sub-word cursor ticks and non-text transcript updates never bump
    /// `Tracked<Hold>`; [`poll`] touches `line_hold_mut()` only when visible output changes.
    drip: RefCell<DripMap>,
    poll: RefCell<Poll>,
    pending: RefCell<Vec<(usize, usize)>>,
    wake: Cell<WakeState>,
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

/// Explicit lifecycle phase for one dripping text part.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum DripPhase {
    #[default]
    Streaming,
    /// Caught up to an incomplete trailing Markdown table row until `\n` arrives or `release_at`.
    HoldingTable { release_at: f64 },
    /// Superseded mid-turn by later content: commits full length for one frame with `paced` active
    /// so `.reveal(fade)` fades the flushed tail, then retires to [`Self::Done`] on the next wake.
    SupersededFlush { at: f64 },
    /// Turn ended (or hitched past `STALL_SNAP_SECS`) with buffered bytes; drains over [`DRAIN`].
    Draining { started_at: f64, from: usize },
    /// Fully caught up after the turn ended or a superseded flush retired.
    Done,
}

struct DripEvent<'a> {
    text: &'a str,
    live: bool,
    superseded: bool,
    instant: bool,
    now: f64,
    step_dt: f64,
}

struct DripEffects {
    shown_changed: bool,
    next_wake: Option<f64>,
}

/// Continuous leaky-bucket Adaptive Drip state for one streaming text part.
#[derive(Clone, Debug, Default, PartialEq)]
struct Drip {
    phase: DripPhase,
    message: usize,
    cursor: f64,
    rate: f64,
    arr_rate: f64,
    last_len: usize,
    last_arrival: f64,
    ema_batch_dt: f64,
    last_tick: f64,
    shown: usize,
}

/// How long a reply's remaining buffer drains once its turn ends: 90 ms, linearly.
const DRAIN: f64 = 0.09;
/// Main-thread freeze threshold above which buffered bytes enter [`DripPhase::Draining`].
const STALL_SNAP_SECS: f64 = 0.25;
/// Quiet pause after which a held partial Markdown table row releases instead of stranding.
const TABLE_HOLD_MAX_SECS: f64 = 0.18;
/// Upper bound on boundary-aligned streaming wakes (strictly below the 100 ms `dt` clamp and `STALL_SNAP_SECS`).
const MAX_BOUNDARY_WAIT: f64 = 0.08;

/// Target drip cadence: 120 Hz on ProMotion displays, 60 Hz otherwise.
fn drip_step(hz: Option<f64>) -> f64 {
    let hz = hz.filter(|h| h.is_finite() && *h >= 30.0).unwrap_or(60.0).clamp(60.0, 120.0);
    1.0 / hz
}

/// Seeds the first displayable word of a freshly mounted live stream so `TurnText` never opens
/// as a `0`-byte empty top-padding box before glyphs appear.
fn initial_stream_seed(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() && matches!(bytes[i], b'#' | b'-' | b'*' | b'+' | b'>' | b'0'..=b'9' | b'.' | b')') {
        i += 1;
    }
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let cap = (i + 18).min(bytes.len());
    while i < cap && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    snap_stream_slice_with(text, i, false)
}

impl Drip {
    fn new(text: &str, live: bool, already_seen: bool, reduced: bool, now: f64) -> Self {
        let len = text.len();
        let start = if live && !already_seen && !reduced && len <= 256 {
            initial_stream_seed(text)
        } else {
            len
        };
        let init_rate = ((len as f64) / 0.08).clamp(90.0, 420.0);
        Self {
            phase: if live { DripPhase::Streaming } else { DripPhase::Done },
            message: 0,
            cursor: start as f64,
            rate: init_rate,
            arr_rate: init_rate,
            last_len: len,
            last_arrival: now,
            ema_batch_dt: 0.065,
            last_tick: now,
            shown: start,
        }
    }

    /// Advances the drip state machine against `ev.text` at `ev.now`.
    fn step(&mut self, ev: DripEvent<'_>) -> DripEffects {
        let DripEvent { text, live, superseded, instant, now, step_dt } = ev;
        let len = text.len();
        let was_behind = (matches!(self.phase, DripPhase::Streaming) && self.cursor < self.last_len as f64)
            || (matches!(self.phase, DripPhase::Draining { .. }) && self.shown < self.last_len);
        let stalled = was_behind && (now - self.last_tick) > STALL_SNAP_SECS;
        if instant || len < self.last_len {
            let shown_changed = self.shown != len;
            self.snap_to_end(len, now);
            self.phase = if live { DripPhase::Streaming } else { DripPhase::Done };
            return DripEffects { shown_changed, next_wake: None };
        }
        if superseded {
            let shown_changed = self.shown < len;
            let hold_flush = matches!(self.phase, DripPhase::SupersededFlush { at } if now <= at);
            self.snap_to_end(len, now);
            if shown_changed {
                self.phase = DripPhase::SupersededFlush { at: now };
                return DripEffects { shown_changed, next_wake: Some(step_dt) };
            }
            if hold_flush {
                return DripEffects { shown_changed, next_wake: Some(step_dt) };
            }
            self.phase = DripPhase::Done;
            return DripEffects { shown_changed, next_wake: None };
        }
        if len > self.last_len {
            let added = (len - self.last_len) as f64;
            let gap = (now - self.last_arrival).clamp(0.016, 0.35);
            let inst_rate = (added / gap).clamp(24.0, 2400.0);
            let w = 1.0 - (-gap / 0.28).exp();
            self.arr_rate += (inst_rate - self.arr_rate) * w;
            self.ema_batch_dt = self.ema_batch_dt * 0.65 + gap * 0.35;
            self.last_arrival = now;
            self.last_len = len;
        }
        self.phase = if stalled && self.shown < len {
            DripPhase::Draining { started_at: now, from: self.shown }
        } else {
            match (self.phase, live) {
                (DripPhase::Draining { started_at, from }, _) if self.shown < len => {
                    DripPhase::Draining { started_at, from }
                }
                (_, true) => DripPhase::Streaming,
                (DripPhase::Streaming | DripPhase::HoldingTable { .. }, false) if self.shown < len => {
                    DripPhase::Draining { started_at: now, from: self.shown }
                }
                _ => DripPhase::Done,
            }
        };
        let dt = if was_behind { (now - self.last_tick).clamp(0.0, 0.1) } else { step_dt };
        self.last_tick = now;
        let mut streaming_v_target = 0.0f64;
        let target = match self.phase {
            DripPhase::Streaming | DripPhase::HoldingTable { .. } => {
                if self.cursor < len as f64 {
                    if now - self.last_arrival > self.ema_batch_dt * 1.25 && dt > 0.0 {
                        self.arr_rate = (self.arr_rate * (-dt / 0.45).exp()).max(24.0);
                    }
                    let backlog = len as f64 - self.cursor;
                    let tau = (self.ema_batch_dt * 1.45).clamp(0.075, 0.260);
                    let c_des = self.arr_rate * (self.ema_batch_dt * 0.65).clamp(0.025, 0.140);
                    let v_target = if backlog >= c_des {
                        self.arr_rate + (backlog - c_des) / tau
                    } else {
                        (self.arr_rate * (backlog / c_des.max(8.0))).max(backlog / tau).max(18.0)
                    };
                    streaming_v_target = v_target;
                    let smooth_tau = if v_target > self.rate { 0.065 } else { 0.140 };
                    let alpha = if dt > 0.0 { 1.0 - (-dt / smooth_tau).exp() } else { 0.0 };
                    self.rate += (v_target - self.rate) * alpha;
                    if dt > 0.0 {
                        self.cursor = (self.cursor + self.rate * dt).min(len as f64);
                    }
                }
                self.cursor.floor() as usize
            }
            DripPhase::Draining { started_at, from } => {
                if now >= started_at + DRAIN {
                    self.cursor = len as f64;
                    len
                } else {
                    let done = ((now - started_at) / DRAIN).clamp(0.0, 1.0);
                    let c = from as f64 + (len.saturating_sub(from) as f64) * done;
                    self.cursor = c.max(self.cursor).min(len as f64);
                    self.cursor.floor() as usize
                }
            }
            DripPhase::SupersededFlush { .. } | DripPhase::Done => {
                self.cursor = len as f64;
                len
            }
        };
        let quiet_release = target >= len && now - self.last_arrival >= TABLE_HOLD_MAX_SECS;
        let draining = matches!(self.phase, DripPhase::Draining { .. });
        let snapped = if target >= len && (draining || matches!(self.phase, DripPhase::Done)) {
            self.phase = if live { DripPhase::Streaming } else { DripPhase::Done };
            len
        } else {
            snap_stream_slice_with(text, target, quiet_release || draining).max(self.shown.min(len))
        };
        if matches!(self.phase, DripPhase::Streaming)
            && target >= len
            && !quiet_release
            && snapped < snap_stream_slice_with(text, len, true)
        {
            self.phase = DripPhase::HoldingTable { release_at: self.last_arrival + TABLE_HOLD_MAX_SECS };
        }
        let shown_changed = snapped != self.shown;
        self.shown = snapped;
        if self.shown >= len {
            self.phase = if live { DripPhase::Streaming } else { DripPhase::Done };
        }
        let next_wake = match self.phase {
            DripPhase::Streaming if self.cursor < len as f64 => {
                let next_k = next_reveal_offset(text, target, self.shown, quiet_release);
                let eff_rate = self.rate.max(streaming_v_target).max(18.0);
                let dt_to_next = ((next_k as f64 - self.cursor).max(0.0) + 0.05) / eff_rate;
                Some(dt_to_next.clamp(step_dt, MAX_BOUNDARY_WAIT.max(step_dt)))
            }
            DripPhase::HoldingTable { release_at } => Some((release_at - now).max(0.001)),
            DripPhase::Draining { started_at, from } if self.shown < len => {
                let rem = (started_at + DRAIN - now).max(0.0);
                let next_k = next_reveal_offset(text, target, self.shown, true);
                let dt_to_next = if next_k >= len || len <= from {
                    rem
                } else {
                    let frac = (next_k.saturating_sub(from) as f64) / ((len - from) as f64);
                    (started_at + frac * DRAIN - now).max(0.0)
                };
                Some(dt_to_next.max(step_dt).min(rem))
            }
            _ => None,
        };
        DripEffects { shown_changed, next_wake }
    }

    fn snap_to_end(&mut self, len: usize, now: f64) {
        self.cursor = len as f64;
        self.shown = len;
        self.last_len = len;
        self.last_arrival = now;
        self.last_tick = now;
    }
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

fn reset_unwatched<S: TimelineHost>(s: &mut S, clear_only: bool) -> PollOutcome {
    let retired = {
        let hold = s.line_hold();
        hold.wake.set(WakeState::Disarmed);
        *hold.poll.borrow_mut() = Poll::Unwatched;
        hold.pending.borrow_mut().clear();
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
        return reset_unwatched(s, true);
    }
    let watched_sid = (tx.window_visible() && s.is_timeline_visible())
        .then(|| s.active_session_id())
        .flatten()
        .filter(|sid| !s.ends().is_far_untracked(sid))
        .map(str::to_owned);
    let Some(sid_owned) = watched_sid else {
        return reset_unwatched(s, false);
    };
    let sid = sid_owned.as_str();
    let stopped = s.is_session_stopped(sid);
    let live = !stopped && s.is_session_live(sid);
    let instant = s.reduced_motion() || stopped;
    let version = s.transcript_version(sid);
    let (prior_len, prior, steady_skip) = {
        let hold = s.line_hold();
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
        let steady = prior.is_some_and(|(v, _)| Some(v) == version) && hold.pending.borrow().is_empty();
        (prior_len, prior, steady)
    };
    if steady_skip {
        s.line_hold().wake.set(WakeState::Disarmed);
        return PollOutcome::default();
    }
    let retired = if prior_len.is_none() {
        s.line_hold().retire_drips()
    } else {
        false
    };
    let turn_boundary = |m: &opencode_kit::model::Message| {
        matches!(m, opencode_kit::model::Message::User { .. })
            || matches!(m, opencode_kit::model::Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle)
    };
    if !live && s.line_hold().is_empty() {
        {
            let hold = s.line_hold();
            hold.wake.set(WakeState::Disarmed);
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
                                    && !text.trim().is_empty()
                                {
                                    Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, pi);
                                }
                            }
                        }
                    });
                    *hold.poll.borrow_mut() = Poll::Watching { session: sid.to_owned(), version, live, instant, len };
                    hold.pending.borrow_mut().clear();
                }
            } else {
                *hold.poll.borrow_mut() = Poll::Unwatched;
                hold.pending.borrow_mut().clear();
            }
        }
        if retired {
            let _ = s.line_hold_mut();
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
    {
        let sr: &S = s;
        let hold = sr.line_hold();
        sr.with_transcript(sid, |t| {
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
                opencode_kit::model::Part::Text { text } | opencode_kit::model::Part::Reasoning { text, .. } => {
                    !text.trim().is_empty()
                }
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
            let mut live_keys = Vec::with_capacity(pending.len());
            for idx in 0..pending.len() {
                let (mi, i) = pending[idx];
                let Some(opencode_kit::model::Message::Assistant(a)) = t.messages.get(mi) else { continue };
                let Some(opencode_kit::model::Part::Text { text }) = a.parts.get(i) else { continue };
                if text.trim().is_empty() {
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
                let (d, created_behind) = if let Some(d) = drip_mut(&mut drip, sid, &a.id, i) {
                    (d, false)
                } else {
                    // Entering a session, completed assistant steps, and non-trailing parts start
                    // at full length so only bytes arriving while viewing this session animate.
                    let already_seen = prior_len.is_none() || a.completed.is_some() || superseded || Hold::has_seen(&seen, sid, &a.id, i);
                    let sess_map = match drip.get_mut(sid) { Some(m) => m, None => drip.entry(sid.to_owned()).or_default() };
                    let msg_map = match sess_map.get_mut(&a.id) { Some(m) => m, None => sess_map.entry(a.id.clone()).or_default() };
                    let d = msg_map.entry(i).or_insert_with(|| Drip::new(text, part_live, already_seen, instant, now));
                    let behind = d.shown < text.len();
                    (d, behind)
                };
                let was_draining = d.shown < d.last_len;
                d.message = mi;
                let effects = d.step(DripEvent { text, live: part_live, superseded, instant, now, step_dt });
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
                messages.retain(|_, parts| {
                    let before = parts.len();
                    parts.retain(|&part, d| {
                        session == sid
                            && (d.message < from || live_keys.binary_search(&(d.message, part)).is_ok())
                            && !matches!(d.phase, DripPhase::Done)
                    });
                    let removed = parts.len() != before;
                    if session == sid && prior_len.is_some() {
                        tail_stepped |= removed;
                    }
                    !parts.is_empty()
                });
                !messages.is_empty()
            });
            checked = Some(t.messages.len());
        });
        let mut poll = hold.poll.borrow_mut();
        match checked {
            Some(len) => match &mut *poll {
                Poll::Watching { session, version: v, live: l, instant: i, len: plen } if session == sid => {
                    *v = version;
                    *l = live;
                    *i = instant;
                    *plen = len;
                }
                slot => *slot = Poll::Watching { session: sid.to_owned(), version, live, instant, len },
            },
            None => {
                *poll = Poll::Unwatched;
                hold.pending.borrow_mut().clear();
            }
        }
        if next.is_finite() {
            let wait = next.max(0.0);
            let due = now + wait;
            let already = matches!(hold.wake.get(), WakeState::Armed { due: armed }
                if armed > now + 1e-6 && armed <= due + 1e-6 && armed - now <= wait + 0.5);
            if !already {
                hold.wake.set(WakeState::Armed { due });
                tx.wake_after(std::time::Duration::from_secs_f64(wait));
            }
        } else {
            hold.wake.set(WakeState::Disarmed);
        }
    }
    let outcome = PollOutcome { retired, tail_stepped };
    if outcome.changed() {
        let _ = s.line_hold_mut();
    }
    outcome
}

#[inline]
fn is_word_sep(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\t' | b'.' | b',' | b'!' | b'?' | b';' | b':' | b')' | b']')
}

/// Smallest byte offset in `(target + 1)..=text.len()` where `snap_stream_slice_with` advances
/// past `shown`, allowing sub-word frames to sleep straight to the next revealable boundary.
fn next_reveal_offset(text: &str, target: usize, shown: usize, allow_partial_table: bool) -> usize {
    let len = text.len();
    if target >= len { return len; }
    let bytes = text.as_bytes();
    let mut k = target + 1;
    for _ in 0..4 {
        while k < len && !text.is_char_boundary(k) { k += 1; }
        if k >= len { return len; }
        let mut sep = None;
        let mut w = k;
        for _ in 0..16 {
            if w == 0 { break; }
            if is_word_sep(bytes[w - 1]) { sep = Some(w); break; }
            w -= 1;
        }
        let mut m = if let Some(j) = sep.filter(|&j| j < k) {
            let cap = (j + 16).min(len);
            let mut pos = k;
            while pos < cap && !bytes[pos].is_ascii_whitespace() && !is_word_sep(bytes[pos - 1]) { pos += 1; }
            while pos < len && !text.is_char_boundary(pos) { pos += 1; }
            pos
        } else { k };
        if m >= len || snap_stream_slice_with(text, m, allow_partial_table) > shown { return m.min(len); }
        if !allow_partial_table {
            let ls = text[..m].rfind('\n').map_or(0, |i| i + 1);
            if text[ls..m].trim_start().starts_with('|') {
                m = text[m..].find('\n').map_or(len, |off| m + off);
            }
        }
        k = m.saturating_add(1);
    }
    k.min(len)
}

/// Snaps `n` back to a clean word boundary and strips any dangling bare block marker (`1. `,
/// `- `, `### `, ``` ``` ```, `| ---`) or incomplete table row so a new block never mounts
/// half-empty. Inline delimiter closing (`**`, `` ` ``, `[label](url`) is handled by
/// `rune-kit::markdown::stream`.
fn snap_stream_slice_with(text: &str, n: usize, allow_partial_table: bool) -> usize {
    let mut n = n.min(text.len());
    while n > 0 && !text.is_char_boundary(n) { n -= 1; }
    let bytes = text.as_bytes();
    if n < text.len() && !bytes.get(n).is_some_and(u8::is_ascii_whitespace) {
        let mut w = n;
        for _ in 0..16 {
            if w == 0 || is_word_sep(bytes[w - 1]) { break; }
            w -= 1;
        }
        if w > 0 && text.is_char_boundary(w) && (n - w) < 16 { n = w; }
    }
    // Hold back an incomplete trailing Markdown table row (`| ...` without its closing `\n`)
    // until either the row completes or `TABLE_HOLD_MAX_SECS` elapses.
    if !allow_partial_table {
        let cur_ls = text[..n].rfind('\n').map_or(0, |i| i + 1);
        if text[cur_ls..n].trim_start().starts_with('|') && (n - cur_ls) < 280 { n = cur_ls.saturating_sub(1); }
    }
    loop {
        let trimmed = text[..n].trim_end_matches([' ', '\t']);
        if trimmed.is_empty() { return 0; }
        let ls = trimmed.rfind('\n').map_or(0, |i| i + 1);
        let last = trimmed[ls..].trim();
        let drop_line = is_bare_block_prefix(last) || (!allow_partial_table && last.starts_with('|') && last.len() < 280 && (ls == 0 || {
            let before = trimmed[..ls - 1].trim_end_matches([' ', '\t']);
            let prev_ls = before.rfind('\n').map_or(0, |i| i + 1);
            !before[prev_ls..].trim().starts_with('|')
        }));
        if drop_line {
            if ls == 0 { return 0; }
            n = ls.saturating_sub(1);
            continue;
        }
        break;
    }
    n
}

fn is_bare_block_prefix(line: &str) -> bool {
    let stem = line.strip_suffix(['.', ')']).unwrap_or(line);
    line.is_empty()
        || line.bytes().all(|b| b == b'#')
        || line.bytes().all(|b| b == b'`')
        || line.bytes().all(|b| b == b'~')
        || matches!(line, "-" | "*" | "+" | ">" | "|" | "---" | "***" | "___")
        || (!stem.is_empty() && stem.len() <= 4 && stem.bytes().all(|b| b.is_ascii_digit()))
        || (line.starts_with('|') && line.bytes().all(|b| matches!(b, b'|' | b'-' | b':' | b' ')))
        || ((line.starts_with("```") || line.starts_with("~~~")) && !line.contains(' '))
}
