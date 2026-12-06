//! Causal Adaptive Drip for streaming assistant replies.
//!
//! Smooths 32 ms or 100 ms server delta batches into steady per-frame byte flow, strictly causal
//! (`cursor <= arrived`), Markdown-safe (never flashes unclosed `*`, `` ` ``, `[label](url`, or
//! dangling block markers), strictly monotonic, and draining over 80 ms when a turn ends.

use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet, VecDeque}};

use rune::Tx;

use crate::TimelineHost;

/// Per-session part key: `(session_id, message_id, part_index)`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PartKey {
    session: String,
    message: String,
    part: usize,
}

type DripMap = HashMap<String, HashMap<String, HashMap<usize, Drip>>>;

/// How much of each live streaming text part shows while Adaptive Drip paces batches.
#[derive(Clone, Default, PartialEq)]
pub struct Hold {
    /// Interior-mutable so sub-word cursor ticks and non-text transcript updates never bump
    /// `Tracked<Hold>`; [`poll`] touches `line_hold_mut()` only when visible output changes.
    drip: RefCell<DripMap>,
    poll: RefCell<Poll>,
    pending: RefCell<Vec<(usize, usize)>>,
    // Bookkeeping only: advancing the clock must not invalidate the timeline's regions.
    last_poll: Cell<f64>,
    /// Last armed `tx.wake_after` deadline on the app clock (deduplicates sub-frame polls).
    wake_due: Cell<Option<f64>>,
    /// Keys that already completed or displayed so switching tabs or starting a follow-up turn
    /// never replays an already-settled reply from 0.
    seen: RefCell<HashSet<PartKey>>,
    seen_order: RefCell<VecDeque<PartKey>>,
}

/// A caught-up turn has no timer work. Revisit it only when its inputs change; keep the
/// poll clock moving so the next arrival gets exactly the same drip delta as before.
#[derive(Clone, Default, PartialEq)]
enum Poll {
    #[default]
    Unversioned,
    Current { session: String, version: Option<u64>, live: bool, instant: bool, len: usize },
}

/// Explicit lifecycle phase for one dripping text part.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum DripPhase {
    #[default]
    Streaming,
    /// Turn ended with buffered bytes still unreleased; drains linearly over [`DRAIN`].
    Draining { started_at: f64, from: usize },
    /// Fully caught up after the turn ended.
    Done,
}

/// Continuous leaky-bucket Adaptive Drip state for one streaming text part.
#[derive(Clone, Debug, Default, PartialEq)]
struct Drip {
    phase: DripPhase,
    message: usize,
    cursor: f64,
    rate: f64,
    last_len: usize,
    last_arrival: f64,
    ema_batch_dt: f64,
    last_tick: f64,
    shown: usize,
}

/// How long a reply's remaining buffer drains once its turn ends: 80 ms, linearly.
const DRAIN: f64 = 0.08;

/// Target drip cadence: 120 Hz on ProMotion displays, 60 Hz otherwise.
fn drip_step(hz: Option<f64>) -> f64 {
    let hz = hz.filter(|h| h.is_finite() && *h >= 30.0).unwrap_or(60.0).clamp(60.0, 120.0);
    1.0 / hz
}

impl Drip {
    fn new(len: usize, live: bool, already_seen: bool, reduced: bool, now: f64) -> Self {
        let start = if live && !already_seen && !reduced && len <= 256 { 0 } else { len };
        Self {
            phase: if live { DripPhase::Streaming } else { DripPhase::Done },
            message: 0,
            cursor: start as f64,
            rate: 120.0,
            last_len: len,
            last_arrival: now,
            ema_batch_dt: 0.045,
            last_tick: now,
            shown: start,
        }
    }

    /// Advances the drip state against `text` at `now`, returning `(changed, next_wake)`.
    fn step(&mut self, text: &str, live: bool, instant: bool, now: f64, step_dt: f64) -> (bool, Option<f64>) {
        let len = text.len();
        if instant || len < self.last_len {
            let changed = self.shown != len || self.last_len != len || self.phase != DripPhase::Done;
            self.cursor = len as f64;
            self.shown = len;
            self.last_len = len;
            self.last_arrival = now;
            self.last_tick = now;
            self.phase = if live { DripPhase::Streaming } else { DripPhase::Done };
            return (changed, None);
        }
        if len > self.last_len {
            let gap = (now - self.last_arrival).clamp(0.012, 0.25);
            self.ema_batch_dt = self.ema_batch_dt * 0.7 + gap * 0.3;
            self.last_arrival = now;
            self.last_len = len;
        }
        self.phase = match (self.phase, live) {
            (_, true) => DripPhase::Streaming,
            (DripPhase::Streaming, false) if self.shown < len => DripPhase::Draining { started_at: now, from: self.shown },
            (DripPhase::Draining { started_at, from }, false) if self.shown < len => DripPhase::Draining { started_at, from },
            _ => DripPhase::Done,
        };
        let dt = (now - self.last_tick).clamp(0.0, 0.1);
        self.last_tick = now;
        let target = match self.phase {
            DripPhase::Streaming => {
                let backlog = (len as f64 - self.cursor).max(0.0);
                if backlog > 0.0 {
                    let tau = (self.ema_batch_dt * 1.15).clamp(0.055, 0.140);
                    let v_target = (backlog / tau).max(60.0);
                    let smooth_tau = if v_target > self.rate { 0.035 } else { 0.11 };
                    let alpha = if dt > 0.0 { 1.0 - (-dt / smooth_tau).exp() } else { 0.25 };
                    self.rate += (v_target - self.rate) * alpha;
                    let step = if dt > 0.0 { self.rate * dt } else { self.rate * step_dt };
                    self.cursor = (self.cursor + step).min(len as f64);
                }
                self.cursor.floor() as usize
            }
            DripPhase::Draining { started_at, from } => {
                let done = ((now - started_at) / DRAIN).clamp(0.0, 1.0);
                let c = from as f64 + (len.saturating_sub(from) as f64) * done;
                self.cursor = c.max(self.cursor).min(len as f64);
                if done >= 1.0 { len } else { self.cursor.floor() as usize }
            }
            DripPhase::Done => {
                self.cursor = len as f64;
                len
            }
        };
        let snapped = if target >= len && !matches!(self.phase, DripPhase::Streaming) {
            self.phase = DripPhase::Done;
            len
        } else {
            snap_stream_slice(text, target).max(self.shown.min(len))
        };
        let changed = snapped != self.shown;
        self.shown = snapped;
        if self.shown >= len && !live {
            self.phase = DripPhase::Done;
        }
        let wake = match self.phase {
            DripPhase::Streaming if self.cursor < len as f64 || self.shown < len => Some(step_dt),
            DripPhase::Draining { started_at, .. } if self.shown < len => {
                Some(step_dt.min((started_at + DRAIN - now).max(0.0)))
            }
            _ => None,
        };
        (changed, wake)
    }
}

const SEEN_CAP: usize = 1024;

impl Hold {
    fn mark_seen(seen: &mut HashSet<PartKey>, order: &mut VecDeque<PartKey>, key: PartKey) {
        if seen.insert(key.clone()) {
            if order.len() >= SEEN_CAP
                && let Some(oldest) = order.pop_front()
            {
                seen.remove(&oldest);
            }
            order.push_back(key);
        }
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

/// Advances Adaptive Drip for the active session's live turn with zero string clones on steady polls.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    if !crate::experiments::drip(s.knobs()) {
        let hold = s.line_hold();
        hold.wake_due.set(None);
        let had_drip = !hold.drip.borrow().is_empty();
        *hold.poll.borrow_mut() = Poll::Unversioned;
        hold.pending.borrow_mut().clear();
        if had_drip {
            hold.drip.borrow_mut().clear();
            let _ = s.line_hold_mut();
        }
        return had_drip;
    }
    let Some(sid) = s.active_session_id() else {
        s.line_hold().wake_due.set(None);
        return false;
    };
    let live = s.is_session_live(sid);
    let reduced = s.reduced_motion();
    let stopped = s.is_session_stopped(sid);
    let instant = reduced || (!live && stopped);
    let version = s.transcript_version(sid);
    let hold = s.line_hold();
    let prior_len = match &*hold.poll.borrow() {
        Poll::Current { session, len, .. } if session == sid => Some(*len),
        _ => None,
    };
    let prior = match &*hold.poll.borrow() {
        Poll::Current { session, version: Some(v), live: l, instant: i, len }
            if session == sid && *l == live && *i == instant =>
        {
            Some((*v, *len))
        }
        _ => None,
    };
    if prior.is_some_and(|(v, _)| Some(v) == version) && hold.pending.borrow().is_empty() {
        hold.last_poll.set(now);
        hold.wake_due.set(None);
        return false;
    }
    let turn_boundary = |m: &opencode_kit::model::Message| {
        matches!(m, opencode_kit::model::Message::User { .. })
            || matches!(m, opencode_kit::model::Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle)
    };
    if !live && hold.is_empty() {
        s.line_hold().wake_due.set(None);
        let same_poll = |len: usize, p: &Poll| {
            matches!(p, Poll::Current { session, version: v, live: l, instant: i, len: n }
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
                                Hold::mark_seen(&mut seen, &mut seen_order, PartKey { session: sid.to_owned(), message: a.id.clone(), part: pi });
                            }
                        }
                    }
                });
                *hold.poll.borrow_mut() = Poll::Current { session: sid.to_owned(), version, live, instant, len };
                hold.pending.borrow_mut().clear();
                hold.last_poll.set(now);
            } else {
                s.line_hold().last_poll.set(now);
            }
        }
        return false;
    }
    let from = prior.map_or(0, |(v, _)| {
        if Some(v) == version { usize::MAX } else { s.transcript_changed_from(sid, v).unwrap_or(0) }
    });
    let step_dt = drip_step(s.display_hz());
    let last_poll = hold.last_poll.get();
    let mut changed = false;
    let mut visible_changed = false;
    let mut next = f64::INFINITY;
    let mut checked = None;
    s.with_transcript(sid, |t| {
        let from = if prior.is_none_or(|(_, len)| t.messages.len() < len)
            || t.messages.iter().skip(from).any(|m| matches!(m, opencode_kit::model::Message::User { .. }))
        { 0 } else { from };
        let mut pending = hold.pending.borrow_mut();
        if from == 0 { pending.clear(); }
        let mut drip = hold.drip.borrow_mut();
        // Keep already-active drips in the current turn alive across an appended `Idle` notice or
        // `live` flip so buffered text drains smoothly over 80 ms instead of snapping at turn end.
        let mut last_idle = None;
        for (mi, m) in t.messages.iter().enumerate().rev() {
            match m {
                opencode_kit::model::Message::User { .. } => break,
                opencode_kit::model::Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle => {
                    if last_idle.is_none() {
                        last_idle = Some(mi);
                    }
                }
                opencode_kit::model::Message::Assistant(a) => {
                    if let Some(parts) = drip.get(sid).and_then(|s| s.get(&a.id)) {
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
            if text.trim().is_empty() { continue; }
            let existing = drip.get(sid).and_then(|s| s.get(&a.id)).is_some_and(|p| p.contains_key(&i));
            let part_live = live && a.completed.is_none() && last_idle.is_none_or(|idle_mi| mi > idle_mi);
            if !part_live && !existing {
                Hold::mark_seen(&mut seen, &mut seen_order, PartKey { session: sid.to_owned(), message: a.id.clone(), part: i });
                continue;
            }
            let d = if let Some(d) = drip.get_mut(sid).and_then(|s| s.get_mut(&a.id)).and_then(|p| p.get_mut(&i)) {
                // Skipped settled parts still experience the same per-frame dt on their next delta.
                d.last_tick = last_poll;
                d
            } else {
                visible_changed = true;
                let key = PartKey { session: sid.to_owned(), message: a.id.clone(), part: i };
                // Entering a session, completed assistant steps, and non-trailing parts start
                // at full length so only bytes arriving while viewing this session animate.
                let already_seen = seen.contains(&key)
                    || prior_len.is_none()
                    || a.completed.is_some()
                    || i + 1 < a.parts.len();
                let sess_map = match drip.get_mut(sid) {
                    Some(m) => m,
                    None => drip.entry(sid.to_owned()).or_default(),
                };
                let msg_map = match sess_map.get_mut(&a.id) {
                    Some(m) => m,
                    None => sess_map.entry(a.id.clone()).or_default(),
                };
                msg_map.entry(i).or_insert_with(|| Drip::new(text.len(), part_live, already_seen, instant, now))
            };
            let was_draining = d.shown < d.last_len;
            d.message = mi;
            let (c, wake) = d.step(text, part_live, instant, now, step_dt);
            changed |= c;
            visible_changed |= c || (d.shown < d.last_len) != was_draining;
            if let Some(w) = wake {
                next = next.min(w);
                pending[keep_len] = (mi, i);
                keep_len += 1;
            }
            if d.shown >= d.last_len && d.last_len > 0
                && !seen.iter().any(|k| k.part == i && k.message == a.id && k.session == sid)
            {
                Hold::mark_seen(&mut seen, &mut seen_order, PartKey { session: sid.to_owned(), message: a.id.clone(), part: i });
            }
            live_keys.push((mi, i));
        }
        pending.truncate(keep_len);
        drip.retain(|session, messages| {
            messages.retain(|_, parts| {
                let before = parts.len();
                parts.retain(|&part, d| {
                    session == sid && (d.message < from || live_keys.binary_search(&(d.message, part)).is_ok())
                        && !matches!(d.phase, DripPhase::Done)
                });
                let removed = parts.len() != before;
                if session == sid && prior_len.is_some() {
                    changed |= removed;
                    visible_changed |= removed;
                }
                !parts.is_empty()
            });
            !messages.is_empty()
        });
        checked = Some(t.messages.len());
    });
    {
        let mut poll = hold.poll.borrow_mut();
        match checked {
            Some(len) => match &mut *poll {
                Poll::Current { session, version: v, live: l, instant: i, len: plen } if session == sid => {
                    *v = version;
                    *l = live;
                    *i = instant;
                    *plen = len;
                }
                slot => *slot = Poll::Current { session: sid.to_owned(), version, live, instant, len },
            },
            _ => *poll = Poll::Unversioned,
        }
    }
    hold.last_poll.set(now);
    if next.is_finite() {
        let wait = next.max(0.0);
        let due = now + wait;
        let already = hold.wake_due.get().is_some_and(|armed| {
            armed > now + 1e-6 && armed <= due + 1e-6 && armed - now <= wait + 0.5
        });
        if !already {
            hold.wake_due.set(Some(due));
            tx.wake_after(std::time::Duration::from_secs_f64(wait));
        }
    } else {
        hold.wake_due.set(None);
    }
    if visible_changed {
        let _ = s.line_hold_mut();
    }
    changed
}

/// Snaps `n` back to a clean word boundary and strips any dangling bare block marker (`1. `,
/// `- `, `### `, ``` ``` ```, `| ---`) or incomplete table row so a new block never mounts
/// half-empty. Inline delimiter closing (`**`, `` ` ``, `[label](url`) is handled by
/// `rune-kit::markdown::stream`.
fn snap_stream_slice(text: &str, mut n: usize) -> usize {
    if n >= text.len() {
        return text.len();
    }
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    let bytes = text.as_bytes();
    let mut w = n;
    for _ in 0..16 {
        if w == 0 {
            break;
        }
        let c = bytes[w - 1];
        if c == b' ' || b"\n\t.,!?;:)]".contains(&c) {
            break;
        }
        w -= 1;
    }
    if w > 0 && text.is_char_boundary(w) && (n - w) < 16 {
        n = w;
    }
    // Hold back an incomplete trailing Markdown table row (`| ...` without its closing `\n`)
    // so columns never snap mid-row before the cells finish.
    let cur_ls = text[..n].rfind('\n').map_or(0, |i| i + 1);
    let cur_line = text[cur_ls..n].trim_start();
    if cur_line.starts_with('|') && (n - cur_ls) < 280 {
        n = cur_ls.saturating_sub(1);
    }
    loop {
        let trimmed = text[..n].trim_end_matches([' ', '\t']);
        let ls = trimmed.rfind('\n').map_or(0, |i| i + 1);
        let last = trimmed[ls..].trim();
        if is_bare_block_prefix(last) && ls > 0 {
            n = ls.saturating_sub(1);
            continue;
        }
        if last.starts_with('|') && last.len() < 280 && ls > 0 {
            let before = trimmed[..ls.saturating_sub(1)].trim_end_matches([' ', '\t']);
            let prev_ls = before.rfind('\n').map_or(0, |i| i + 1);
            let prev = before[prev_ls..].trim();
            if !prev.starts_with('|') {
                n = ls.saturating_sub(1);
                continue;
            }
        }
        break;
    }
    n
}

fn is_bare_block_prefix(line: &str) -> bool {
    if line.is_empty() {
        return true;
    }
    if line.bytes().all(|b| b == b'#') {
        return true;
    }
    if matches!(line, "-" | "*" | "+" | ">" | "|" | "---" | "***" | "___") {
        return true;
    }
    let stem = line.strip_suffix('.').or_else(|| line.strip_suffix(')')).unwrap_or(line);
    if !stem.is_empty() && stem.len() <= 4 && stem.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if line.starts_with('|') && line.bytes().all(|b| matches!(b, b'|' | b'-' | b':' | b' ')) {
        return true;
    }
    if (line.starts_with("```") || line.starts_with("~~~")) && !line.contains(' ') {
        return true;
    }
    false
}
