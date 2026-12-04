//! Causal Adaptive Drip for streaming assistant replies.
//!
//! Smooths 32 ms or 100 ms server delta batches into steady per-frame byte flow, strictly causal
//! (`cursor <= arrived`), Markdown-safe (never flashes unclosed `*`, `` ` ``, `[label](url`, or
//! dangling block markers), strictly monotonic, and draining over 80 ms when a turn ends.

use std::{cell::Cell, collections::{HashMap, HashSet}};

use rune::Tx;

use crate::TimelineHost;

/// Per-session part key: `(session_id, message_id, part_index)`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PartKey {
    session: String,
    message: String,
    part: usize,
}

/// How much of each live streaming text part shows while Adaptive Drip paces batches.
#[derive(Clone, Default, PartialEq)]
pub struct Hold {
    drip: HashMap<String, HashMap<String, HashMap<usize, Drip>>>,
    poll: Poll,
    pending: Vec<(usize, usize)>,
    // Bookkeeping only: advancing the clock must not invalidate the timeline's regions.
    last_poll: Cell<f64>,
    /// Keys that already completed a drip so switching tabs back to a live session never replays
    /// an already-settled short preamble from 0.
    seen: HashSet<PartKey>,
}

/// A caught-up turn has no timer work. Revisit it only when its inputs change; keep the
/// poll clock moving so the next arrival gets exactly the same drip delta as before.
#[derive(Clone, Default, PartialEq)]
enum Poll {
    #[default]
    Unversioned,
    Current { session: String, version: u64, live: bool, instant: bool, len: usize },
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
    /// Justified text: how many lines of the line being revealed show (`paragraph_hold`).
    reveal: Option<f32>,
    /// Justified text: the source line the cursor is in and the lines it sets.
    line: Option<(usize, usize, f64)>,
}

/// How long a reply's remaining buffer drains once its turn ends: 80 ms, linearly.
const DRAIN: f64 = 0.08;

/// Target drip cadence: 120 Hz on ProMotion displays, 60 Hz otherwise.
fn drip_step(hz: Option<f64>) -> f64 {
    let hz = hz.filter(|h| h.is_finite() && *h >= 30.0).unwrap_or(60.0).clamp(60.0, 120.0);
    1.0 / hz
}

impl Drip {
    fn new(len: usize, live: bool, already_seen: bool, reduced: bool, now: f64, released: usize) -> Self {
        let start = if live && !already_seen && !reduced && len <= 256 { 0 } else { released };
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
            reveal: None,
            line: None,
        }
    }

    /// [`Self::step`] for justified text: the cursor runs only through released lines, a
    /// paragraph's no faster than a set line per `LINE_MIN`, and the line it's in shows whole,
    /// clipped to the lines it has passed (`paragraph_hold`).
    fn step_held(&mut self, text: &str, live: bool, instant: bool, now: f64, step_dt: f64, width: f32) -> (bool, Option<f64>) {
        use crate::paragraph_hold as hold;
        let len = text.len();
        let release = hold::release(text, live);
        if len < self.last_len || instant {
            self.cursor = self.cursor.min(release as f64).max(if instant { release as f64 } else { 0.0 });
        }
        if len > self.last_len {
            let gap = (now - self.last_arrival).clamp(0.012, 0.25);
            self.ema_batch_dt = self.ema_batch_dt * 0.7 + gap * 0.3;
            self.last_arrival = now;
        }
        self.last_len = len;
        let dt = (now - self.last_tick).clamp(0.0, 0.1);
        self.last_tick = now;
        let mut at = (self.cursor.floor() as usize).min(release);
        while !text.is_char_boundary(at) { at -= 1; }
        let (start, end) = hold::line_at(text, at, release);
        let lines = match self.line {
            Some((s, e, n)) if (s, e) == (start, end) => n,
            _ => {
                let n = hold::lines_of(&text[start..end], width);
                self.line = Some((start, end, n));
                n
            }
        };
        let backlog = (release as f64 - self.cursor).max(0.0);
        if backlog > 0.0 {
            let tau = (self.ema_batch_dt * 1.15).clamp(0.055, 0.140);
            let mut v_target = (backlog / tau).max(60.0);
            // A paragraph's lines come in one at a time; a short line (a heading, a list item,
            // code) keeps the drip's pace.
            if lines >= 2.0 {
                v_target = v_target.min((end - start) as f64 / lines / hold::LINE_MIN);
            }
            let smooth_tau = if v_target > self.rate { 0.035 } else { 0.11 };
            let alpha = if dt > 0.0 { 1.0 - (-dt / smooth_tau).exp() } else { 0.25 };
            self.rate += (v_target - self.rate) * alpha;
            let step = if dt > 0.0 { self.rate * dt } else { self.rate * step_dt };
            self.cursor = (self.cursor + step).min(release as f64);
        }
        let mut at = (self.cursor.floor() as usize).min(release);
        while !text.is_char_boundary(at) { at -= 1; }
        let (start, end) = hold::line_at(text, at, release);
        let lines = self.line.filter(|l| (l.0, l.1) == (start, end)).map_or_else(|| hold::lines_of(&text[start..end], width), |l| l.2);
        let (shown, reveal) = hold::shown(at, start, end, lines);
        let shown = shown.max(self.shown.min(release));
        let changed = shown != self.shown || reveal.map(f32::to_bits) != self.reveal.map(f32::to_bits);
        self.shown = shown;
        self.reveal = reveal;
        self.phase = if live { DripPhase::Streaming } else if self.shown < len || self.reveal.is_some() { DripPhase::Draining { started_at: now, from: self.shown } } else { DripPhase::Done };
        let wake = (self.cursor < release as f64 || self.reveal.is_some()).then_some(step_dt);
        (changed, wake)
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

impl Hold {
    /// Bytes of part `part` of `message` in `session` revealed so far while Adaptive Drip runs.
    pub fn paced(&self, session: &str, message: &str, part: usize) -> Option<usize> {
        if self.drip.is_empty() {
            return None;
        }
        self.drip.get(session)?.get(message)?.get(&part).map(|d| d.shown)
    }

    /// Justified text: how many lines of the paragraph being revealed show
    /// (`Markdown::reveal_lines`), while one is coming in.
    pub fn reveal_lines(&self, session: &str, message: &str, part: usize) -> Option<f32> {
        if self.drip.is_empty() {
            return None;
        }
        self.drip.get(session)?.get(message)?.get(&part).and_then(|d| d.reveal)
    }

    /// True while Adaptive Drip is still releasing buffered bytes for `message` in `session`, so
    /// the turn's `Working` status waits until the final word lands before handing off to `Copy`.
    pub fn is_draining(&self, session: &str, message: &str) -> bool {
        if self.drip.is_empty() {
            return false;
        }
        self.drip.get(session).and_then(|s| s.get(message))
            .is_some_and(|parts| parts.values().any(|d| d.shown < d.last_len))
    }
}

/// Advances Adaptive Drip for the active session's live turn with zero string clones.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    // Justified text holds a paragraph until it ends, through the drip, drip knob or not.
    let justified = opencode_ui::readability::justified();
    let width = crate::genui::width(s);
    if !crate::experiments::drip(s.knobs()) && !justified {
        s.line_hold_mut().poll = Poll::Unversioned;
        s.line_hold_mut().pending.clear();
        if s.line_hold().drip.is_empty() {
            return false;
        }
        s.line_hold_mut().drip.clear();
        return true;
    }
    let Some(sid) = s.active_session_id().map(str::to_owned) else {
        return false;
    };
    let live = s.is_session_live(&sid);
    if !live && s.line_hold().drip.is_empty() {
        return false;
    }
    let reduced = s.reduced_motion();
    let stopped = s.is_session_stopped(&sid);
    let instant = reduced || (!live && stopped);
    let version = s.transcript_version(&sid);
    let prior = match &s.line_hold().poll {
        Poll::Current { session, version, live: l, instant: i, len } if session == &sid && *l == live && *i == instant => Some((*version, *len)),
        _ => None,
    };
    if prior.is_some_and(|(v, _)| Some(v) == version) && s.line_hold().pending.is_empty() {
        s.line_hold().last_poll.set(now);
        return false;
    }
    let from = prior.map_or(0, |(v, _)| {
        if Some(v) == version { usize::MAX } else { s.transcript_changed_from(&sid, v).unwrap_or(0) }
    });
    let step_dt = drip_step(s.display_hz());
    let mut hold = std::mem::take(s.line_hold_mut());
    let mut changed = false;
    let mut next = f64::INFINITY;
    let mut live_keys: HashSet<(usize, usize)> = HashSet::new();
    let mut checked = None;
    s.with_transcript(&sid, |t| {
        let from = if prior.is_none_or(|(_, len)| t.messages.len() < len)
            || t.messages.iter().skip(from).any(|m| matches!(m, opencode_kit::model::Message::User { .. }))
        { 0 } else { from };
        let mut targets = std::mem::take(&mut hold.pending);
        if from == 0 { targets.clear(); }
        // Only edited/new messages need discovery. A caught-up old part is revisited if its
        // message changes; a part still dripping stays in `pending` until it catches up.
        for (mi, m) in t.messages.iter().enumerate().skip(from).rev()
            .take_while(|(_, m)| !matches!(**m, opencode_kit::model::Message::User { .. }))
        {
            let opencode_kit::model::Message::Assistant(a) = m else { continue };
            targets.extend(a.parts.iter().enumerate().filter_map(|(pi, p)| matches!(p, opencode_kit::model::Part::Text { .. }).then_some((mi, pi))));
        }
        targets.sort_unstable();
        targets.dedup();
        for (mi, i) in targets {
            let Some(opencode_kit::model::Message::Assistant(a)) = t.messages.get(mi) else { continue };
            let Some(opencode_kit::model::Part::Text { text }) = a.parts.get(i) else { continue };
            if text.trim().is_empty() { continue; }
            let key = PartKey { session: sid.clone(), message: a.id.clone(), part: i };
            let existing = hold.drip.get(&sid).and_then(|s| s.get(&a.id)).is_some_and(|p| p.contains_key(&i));
            if !live && !existing { continue; }
            let already_seen = hold.seen.contains(&key);
            // Justified text releases a part's last paragraph once the part is done: anything
            // after it in the turn, or the turn's end.
            let held_live = live && i + 1 == a.parts.len() && mi + 1 == t.messages.len();
            let d = hold.drip.entry(sid.clone()).or_default().entry(a.id.clone()).or_default().entry(i)
                .or_insert_with(|| Drip::new(text.len(), live, already_seen, instant, now, if justified { crate::paragraph_hold::release(text, held_live) } else { text.len() }));
            // Skipped settled parts still experience the same per-frame dt on their next delta.
            if existing { d.last_tick = hold.last_poll.get(); }
            d.message = mi;
            let (c, wake) = if justified { d.step_held(text, held_live, instant, now, step_dt, width) } else { d.step(text, live, instant, now, step_dt) };
            changed |= c;
            if let Some(w) = wake {
                next = next.min(w);
                hold.pending.push((mi, i));
            }
            if d.shown >= d.last_len && d.last_len > 0 {
                if hold.seen.len() > 256 { hold.seen.clear(); }
                hold.seen.insert(key.clone());
            }
            live_keys.insert((mi, i));
        }
        hold.drip.retain(|session, messages| {
            messages.retain(|_, parts| {
                let before = parts.len();
                parts.retain(|&part, d| {
                    session == &sid && (d.message < from || live_keys.contains(&(d.message, part)))
                        && !matches!(d.phase, DripPhase::Done)
                });
                changed |= parts.len() != before;
                !parts.is_empty()
            });
            !messages.is_empty()
        });
        checked = Some(t.messages.len());
    });
    hold.poll = match (version, checked) {
        (Some(version), Some(len)) => Poll::Current { session: sid, version, live, instant, len },
        _ => Poll::Unversioned,
    };
    hold.last_poll.set(now);
    *s.line_hold_mut() = hold;
    if next.is_finite() {
        tx.wake_after(std::time::Duration::from_secs_f64(next.max(0.0)));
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
