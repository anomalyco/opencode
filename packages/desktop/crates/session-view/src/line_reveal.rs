//! Causal Adaptive Drip for streaming assistant replies.
//!
//! Smooths 32 ms or 100 ms server delta batches into steady per-frame byte flow, strictly causal
//! (`cursor <= arrived`), Markdown-safe (never flashes unclosed `*`, `` ` ``, `[label](url`, or
//! dangling block markers), strictly monotonic, and draining over 80 ms when a turn ends.

use std::collections::{HashMap, HashSet};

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
    drip: HashMap<PartKey, Drip>,
    /// Keys that already completed a drip so switching tabs back to a live session never replays
    /// an already-settled short preamble from 0.
    seen: HashSet<PartKey>,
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

impl Hold {
    /// Bytes of part `part` of `message` in `session` revealed so far while Adaptive Drip runs.
    pub fn paced(&self, session: &str, message: &str, part: usize) -> Option<usize> {
        if self.drip.is_empty() {
            return None;
        }
        self.drip
            .iter()
            .find(|(k, _)| k.part == part && k.message == message && k.session == session)
            .map(|(_, d)| d.shown)
    }

    /// True while Adaptive Drip is still releasing buffered bytes for `message` in `session`, so
    /// the turn's `Working` status waits until the final word lands before handing off to `Copy`.
    pub fn is_draining(&self, session: &str, message: &str) -> bool {
        if self.drip.is_empty() {
            return false;
        }
        self.drip
            .iter()
            .any(|(k, d)| k.session == session && k.message == message && d.shown < d.last_len)
    }
}

/// Advances Adaptive Drip for the active session's live turn with zero string clones.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    if !crate::experiments::drip(s.knobs()) {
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
    let step_dt = drip_step(s.display_hz());
    // Fast read-only check: while the agent is thinking, running tools, or pausing between batches,
    // every live text part is already caught up; bail before touching `line_hold_mut()` so
    // `Tracked::DerefMut` doesn't invalidate the timeline region on every poll.
    let mut needs_work = false;
    let mut live_count = 0usize;
    {
        let hold = s.line_hold();
        s.with_transcript(&sid, |t| {
            for m in t.messages.iter().rev().take_while(|m| !matches!(**m, opencode_kit::model::Message::User { .. })) {
                let opencode_kit::model::Message::Assistant(a) = m else { continue };
                for (i, part) in a.parts.iter().enumerate() {
                    let opencode_kit::model::Part::Text { text } = part else { continue };
                    if text.trim().is_empty() {
                        continue;
                    }
                    let existing = hold.drip.iter().find(|(k, _)| k.part == i && k.message == a.id && k.session == sid);
                    match existing {
                        None if live => {
                            needs_work = true;
                            return;
                        }
                        None => continue,
                        Some((_, d)) => {
                            live_count += 1;
                            let len = text.len();
                            if !live
                                || instant
                                || len != d.last_len
                                || d.shown < len
                                || d.cursor < len as f64
                                || matches!(d.phase, DripPhase::Done)
                            {
                                needs_work = true;
                                return;
                            }
                        }
                    }
                }
            }
        });
        if !needs_work && hold.drip.len() != live_count {
            needs_work = true;
        }
    }
    if !needs_work {
        return false;
    }
    let mut hold = std::mem::take(s.line_hold_mut());
    let mut changed = false;
    let mut next = f64::INFINITY;
    let mut live_keys: HashSet<PartKey> = HashSet::new();
    s.with_transcript(&sid, |t| {
        for m in t.messages.iter().rev().take_while(|m| !matches!(**m, opencode_kit::model::Message::User { .. })) {
            let opencode_kit::model::Message::Assistant(a) = m else { continue };
            for (i, part) in a.parts.iter().enumerate() {
                let opencode_kit::model::Part::Text { text } = part else { continue };
                if text.trim().is_empty() {
                    continue;
                }
                let key = PartKey { session: sid.clone(), message: a.id.clone(), part: i };
                if !live && !hold.drip.contains_key(&key) {
                    continue;
                }
                let already_seen = hold.seen.contains(&key);
                let d = hold.drip.entry(key.clone()).or_insert_with(|| Drip::new(text.len(), live, already_seen, instant, now));
                let (c, wake) = d.step(text, live, instant, now, step_dt);
                changed |= c;
                if let Some(w) = wake {
                    next = next.min(w);
                }
                live_keys.insert(key);
            }
        }
    });
    let before = hold.drip.len();
    for (key, d) in &hold.drip {
        if d.shown >= d.last_len && d.last_len > 0 {
            if hold.seen.len() > 256 {
                hold.seen.clear();
            }
            hold.seen.insert(key.clone());
        }
    }
    hold.drip.retain(|key, d| live_keys.contains(key) && !matches!(d.phase, DripPhase::Done));
    changed |= hold.drip.len() != before;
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
