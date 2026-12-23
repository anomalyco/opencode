//! Explicit state machine, O(1) marker-rail bucketing, and bounded snippet extraction for
//! session Find match previews.

use std::ops::Range;

use rune::machine::Effects;
use rune::{Tx, WakeKey, WheelEvent};

use crate::scan::{Copying, Indexing};
use crate::transcript_index::{Kind, Results};
use crate::{Event, FindHost, apply_event};

/// Timer wake key for closing a hover-opened preview after the pointer leaves both zones.
pub(crate) const PREVIEW_CLOSE_WAKE: WakeKey = WakeKey::new(0x6669_6e64_7072_6576);
/// Maximum number of rendered marker ticks in the compact rail.
pub(crate) const MAX_MARKERS: usize = 20;
const HOVER_GRACE_SECS: f64 = 0.16;
const WHEEL_STEP_PT: f32 = 24.0;
const MAX_SNIPPET_MARKS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Trigger,
    Surface,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverZone {
    Trigger,
    Surface,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewMode {
    Hover(HoverZone),
    Closing { due: f64 },
    Pinned,
}

/// Explicit state machine for the Find match preview popover.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Preview {
    #[default]
    Closed,
    Open {
        index: usize,
        wheel: f32,
        mode: PreviewMode,
    },
}

impl Preview {
    pub fn index(&self) -> Option<usize> {
        match *self {
            Self::Closed => None,
            Self::Open { index, .. } => Some(index),
        }
    }

    pub fn is_open(&self) -> bool {
        self.index().is_some()
    }

    pub fn is_pinned(&self) -> bool {
        matches!(self, Self::Open { mode: PreviewMode::Pinned, .. })
    }

    pub(crate) fn closing_due(&self) -> Option<f64> {
        match *self {
            Self::Open { mode: PreviewMode::Closing { due }, .. } => Some(due),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewEvent {
    ZoneHover {
        zone: Zone,
        inside: bool,
        active: usize,
        total: usize,
        now: f64,
    },
    TogglePin {
        active: usize,
        total: usize,
    },
    Select {
        index: usize,
        total: usize,
    },
    Wheel {
        dy: f32,
        precise: bool,
        active: usize,
        total: usize,
        now: f64,
    },
    CloseDue {
        now: f64,
    },
    Sync {
        index: usize,
        total: usize,
    },
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewEffect {
    WakeAt(f64),
    CancelWake,
}

fn wrap_index(index: usize, delta: i32, total: usize) -> usize {
    (index as i64 + i64::from(delta)).rem_euclid(total as i64) as usize
}

fn close_state(state: &mut Preview) -> Effects<PreviewEffect> {
    let cancel = state.closing_due().is_some();
    *state = Preview::Closed;
    if cancel {
        Effects::one(PreviewEffect::CancelWake)
    } else {
        Effects::none()
    }
}

fn wheel_delta(prev: f32, dy: f32, precise: bool) -> (i32, f32) {
    if !precise {
        return (if dy > 0.0 { -1 } else { 1 }, 0.0);
    }
    let dir = -dy;
    let base = if prev != 0.0 && prev.signum() != dir.signum() { 0.0 } else { prev };
    let accum = base + dir;
    let raw = (accum / WHEEL_STEP_PT).trunc() as i32;
    let next = if raw != 0 { accum - raw as f32 * WHEEL_STEP_PT } else { accum };
    (raw.clamp(-4, 4), next)
}

/// Pure transition over [`Preview`].
pub fn step(state: &mut Preview, event: PreviewEvent) -> Effects<PreviewEffect> {
    let hz = |z| match z {
        Zone::Trigger => HoverZone::Trigger,
        Zone::Surface => HoverZone::Surface,
    };
    match event {
        PreviewEvent::Close => close_state(state),
        PreviewEvent::ZoneHover { zone, inside: true, active, total, .. } => {
            if total == 0 {
                return close_state(state);
            }
            match state {
                Preview::Closed if zone == Zone::Trigger => {
                    *state = Preview::Open {
                        index: active.min(total - 1),
                        wheel: 0.0,
                        mode: PreviewMode::Hover(HoverZone::Trigger),
                    };
                }
                Preview::Open { index, mode: PreviewMode::Hover(cur), .. } => {
                    *index = (*index).min(total - 1);
                    if *cur != hz(zone) {
                        *cur = HoverZone::Both;
                    }
                }
                Preview::Open { index, mode: mode @ PreviewMode::Closing { .. }, .. } => {
                    *index = (*index).min(total - 1);
                    *mode = PreviewMode::Hover(hz(zone));
                    return Effects::one(PreviewEffect::CancelWake);
                }
                _ => {}
            }
            Effects::none()
        }
        PreviewEvent::ZoneHover { zone, inside: false, now, .. } => {
            let Preview::Open { mode: mode @ PreviewMode::Hover(_), .. } = state else {
                return Effects::none();
            };
            match (*mode, zone) {
                (PreviewMode::Hover(HoverZone::Both), Zone::Trigger) => {
                    *mode = PreviewMode::Hover(HoverZone::Surface);
                }
                (PreviewMode::Hover(HoverZone::Both), Zone::Surface) => {
                    *mode = PreviewMode::Hover(HoverZone::Trigger);
                }
                (PreviewMode::Hover(HoverZone::Trigger), Zone::Trigger)
                | (PreviewMode::Hover(HoverZone::Surface), Zone::Surface) => {
                    let due = now + HOVER_GRACE_SECS;
                    *mode = PreviewMode::Closing { due };
                    return Effects::one(PreviewEffect::WakeAt(due));
                }
                _ => {}
            }
            Effects::none()
        }
        PreviewEvent::TogglePin { active, total } => {
            if total == 0 || state.is_pinned() {
                return close_state(state);
            }
            let cancel = state.closing_due().is_some();
            let (index, wheel) = match *state {
                Preview::Open { index, wheel, .. } => (index.min(total - 1), wheel),
                Preview::Closed => (active.min(total - 1), 0.0),
            };
            *state = Preview::Open { index, wheel, mode: PreviewMode::Pinned };
            if cancel {
                Effects::one(PreviewEffect::CancelWake)
            } else {
                Effects::none()
            }
        }
        PreviewEvent::Select { index, total } => {
            if total == 0 {
                return close_state(state);
            }
            let Preview::Open { index: cur, wheel, mode } = state else {
                return Effects::none();
            };
            *cur = index.min(total - 1);
            *wheel = 0.0;
            if matches!(mode, PreviewMode::Closing { .. }) {
                *mode = PreviewMode::Hover(HoverZone::Surface);
                return Effects::one(PreviewEffect::CancelWake);
            }
            Effects::none()
        }
        PreviewEvent::Wheel { dy, precise, active, total, now } => {
            if total == 0 || !dy.is_finite() || dy == 0.0 {
                return Effects::none();
            }
            let prev = match *state {
                Preview::Open { wheel, .. } => wheel,
                Preview::Closed => 0.0,
            };
            let (delta, next_w) = wheel_delta(prev, dy, precise);
            match state {
                Preview::Closed if delta != 0 => {
                    *state = Preview::Open {
                        index: wrap_index(active.min(total - 1), delta, total),
                        wheel: next_w,
                        mode: PreviewMode::Hover(HoverZone::Trigger),
                    };
                }
                Preview::Open { index, wheel, mode } => {
                    *wheel = next_w;
                    if delta != 0 {
                        *index = wrap_index((*index).min(total - 1), delta, total);
                    }
                    if let PreviewMode::Closing { due } = mode {
                        *due = now + HOVER_GRACE_SECS;
                        return Effects::one(PreviewEffect::WakeAt(*due));
                    }
                }
                Preview::Closed => {}
            }
            Effects::none()
        }
        PreviewEvent::CloseDue { now } => match state.closing_due() {
            Some(due) if now + 1e-6 >= due => {
                *state = Preview::Closed;
                Effects::one(PreviewEffect::CancelWake)
            }
            Some(due) => Effects::one(PreviewEffect::WakeAt(due)),
            None => Effects::none(),
        },
        PreviewEvent::Sync { index, total } => {
            if total == 0 {
                return close_state(state);
            }
            if let Preview::Open { index: cur, wheel, .. } = state {
                *cur = index.min(total - 1);
                *wheel = 0.0;
            }
            Effects::none()
        }
    }
}

pub(crate) fn dispatch(s: &mut dyn FindHost, event: PreviewEvent, tx: Option<&mut Tx>) -> bool {
    let Some(mut next) = s.find().open().map(|o| o.preview) else {
        return false;
    };
    let event = if s.find_previews_enabled() { event } else { PreviewEvent::Close };
    let before = next;
    let effects = step(&mut next, event);
    let changed = next != before;
    if changed
        && let Some(open) = s.find_mut().open_mut()
    {
        open.preview = next;
    }
    if let Some(tx) = tx {
        for effect in effects {
            run_effect(effect, tx);
        }
    }
    changed
}

pub(crate) fn run_effect(effect: PreviewEffect, tx: &mut Tx) {
    match effect {
        PreviewEffect::WakeAt(at) => tx.wake_at_key(PREVIEW_CLOSE_WAKE, at),
        PreviewEffect::CancelWake => tx.cancel_wake(PREVIEW_CLOSE_WAKE),
    }
}

pub(crate) fn on_hover(s: &mut dyn FindHost, zone: Zone, inside: bool, tx: &mut Tx) {
    let event = PreviewEvent::ZoneHover {
        zone,
        inside,
        active: s.find().active_index(),
        total: s.find().preview_count(),
        now: tx.clock(),
    };
    if dispatch(s, event, Some(tx)) {
        tx.instant();
    } else {
        tx.live_only();
    }
}

pub(crate) fn on_toggle_pin(s: &mut dyn FindHost, tx: &mut Tx) {
    if s.find().is_open() {
        s.find_mut().input.focused = true;
        tx.focus("find-input", false);
    }
    let event = PreviewEvent::TogglePin {
        active: s.find().active_index(),
        total: s.find().preview_count(),
    };
    if dispatch(s, event, Some(tx)) {
        tx.instant();
    }
}

pub(crate) fn on_select(s: &mut dyn FindHost, index: usize, tx: &mut Tx) {
    let event = PreviewEvent::Select {
        index,
        total: s.find().preview_count(),
    };
    if dispatch(s, event, Some(tx)) {
        tx.instant();
    } else {
        tx.live_only();
    }
}

pub(crate) fn on_wheel(s: &mut dyn FindHost, ev: WheelEvent, tx: &mut Tx) -> bool {
    if !s.find_previews_enabled() {
        return false;
    }
    let total = s.find().preview_count();
    if total == 0 || !ev.dy.is_finite() || ev.dy == 0.0 {
        return false;
    }
    if ev.momentum || ev.dy.abs() < ev.dx.abs() {
        tx.live_only();
        return true;
    }
    let event = PreviewEvent::Wheel {
        dy: ev.dy,
        precise: ev.precise,
        active: s.find().active_index(),
        total,
        now: tx.clock(),
    };
    if dispatch(s, event, Some(tx)) {
        tx.instant();
    } else {
        tx.live_only();
    }
    true
}

pub(crate) fn on_jump(s: &mut dyn FindHost, index: usize, tx: &mut Tx) {
    if !s.find_previews_enabled() || !s.timeline_visible() {
        return;
    }
    crate::sync_and_wake(s, tx);
    if s.find().is_open() {
        s.find_mut().input.focused = true;
        tx.focus("find-input", false);
    }
    let count = s.find().preview_count();
    if count == 0 {
        return;
    }
    let target = index.min(count - 1);
    let defer = s
        .find()
        .open()
        .is_some_and(|o| !matches!(o.copying, Copying::Idle) || !matches!(o.indexing, Indexing::Idle))
        || !crate::anchor::occurrence_still_valid(s, target);
    apply_event(s, Event::JumpTo { index: target, count, defer }, tx);
    tx.instant();
}

pub(crate) fn on_jump_slot(s: &mut dyn FindHost, slot: usize, tx: &mut Tx) {
    let total = s.find().preview_count();
    if total == 0 {
        return;
    }
    let target = s
        .find()
        .preview_index()
        .filter(|&cur| bucket_of(cur, total) == slot)
        .unwrap_or_else(|| bucket_match(slot, total));
    on_jump(s, target, tx);
}

pub(crate) fn bucket_of(index: usize, total: usize) -> usize {
    if total <= MAX_MARKERS {
        return index.min(total.saturating_sub(1));
    }
    let idx = index.min(total - 1) as u64;
    (((idx + 1) * MAX_MARKERS as u64 - 1) / total as u64).min((MAX_MARKERS - 1) as u64) as usize
}

pub(crate) fn bucket_match(slot: usize, total: usize) -> usize {
    if total <= MAX_MARKERS {
        return slot.min(total.saturating_sub(1));
    }
    let s = slot.min(MAX_MARKERS - 1) as u64;
    ((s * total as u64) / MAX_MARKERS as u64).min((total - 1) as u64) as usize
}

pub(crate) fn index_for_rail_y(y: f32, h: f32, total: usize) -> usize {
    if total <= 1 || !y.is_finite() || !h.is_finite() || h <= 0.0 {
        return 0;
    }
    let slots = total.min(MAX_MARKERS);
    let pos = (y / h).clamp(0.0, 1.0) * slots as f32;
    let slot = (pos.floor() as usize).min(slots - 1);
    let lo = bucket_match(slot, total);
    let hi = if slot + 1 < slots { bucket_match(slot + 1, total) } else { total };
    let span = hi.saturating_sub(lo).max(1);
    let sub = ((pos - slot as f32).clamp(0.0, 1.0) * span as f32).floor() as usize;
    lo + sub.min(span - 1)
}

pub(crate) struct PreviewCard {
    pub prompt: Option<String>,
    pub is_user: bool,
    pub snippet: String,
    pub marks: Vec<Range<usize>>,
    pub ordinal: String,
}

/// Extracts one bounded exchange preview card directly from `results` + its snapshot `Source`.
pub(crate) fn build_card(results: &Results, index: usize) -> Option<PreviewCard> {
    let (hit, local) = results.locate(index)?;
    let row = hit.row as usize;
    let source = &results.source;
    if row >= source.len() {
        return None;
    }
    let body = source.body(row);
    let (snippet, marks, cut_before) = extract_snippet(body, hit.ranges.get(local)?);
    let is_user = matches!(source.kind(row), Kind::Bubble | Kind::UserMarkdown);
    let prompt_src = if is_user {
        cut_before.then_some(body)
    } else {
        source.prompt_row(row).map(|pr| source.body(pr))
    };
    let prompt = prompt_src
        .map(|b| {
            let end = b.ceil_char_boundary(b.len().min(160));
            let mut s = rune::text::collapse_whitespace(&b[..end]).into_owned();
            if end < b.len() && !s.is_empty() {
                s.push('\u{2026}');
            }
            s
        })
        .filter(|s| !s.is_empty());
    Some(PreviewCard {
        prompt,
        is_user,
        snippet,
        marks,
        ordinal: format!("{}/{}", index + 1, results.total),
    })
}

fn extract_snippet(body: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>, bool) {
    let Some(first) = ranges.first() else {
        return (String::new(), Vec::new(), false);
    };
    let ms = body.floor_char_boundary(first.start.min(body.len()));
    let raw_end = ranges.last().map_or(ms, |r| r.end).min(body.len()).max(ms);
    let me = body.ceil_char_boundary(raw_end.min(ms.saturating_add(180)).min(body.len()));

    let mut ws = body.floor_char_boundary(ms.saturating_sub(64));
    if ws > 0
        && let Some((off, ch)) = body[ws..body.ceil_char_boundary(ws.saturating_add(16).min(ms))]
            .char_indices()
            .find(|(_, c)| c.is_whitespace())
        && ws + off + ch.len_utf8() <= ms
    {
        ws += off + ch.len_utf8();
    }
    let mut we = body.ceil_char_boundary(me.saturating_add(160).min(body.len()));
    let ps = body.floor_char_boundary(we.saturating_sub(16).max(me));
    if we < body.len()
        && let Some((off, _)) = body[ps..we].char_indices().rev().find(|(_, c)| c.is_whitespace())
        && ps + off >= me
    {
        we = ps + off;
    }

    let start_i = ranges.partition_point(|r| r.end <= ws);
    let vis: Vec<&Range<usize>> = ranges[start_i..]
        .iter()
        .take_while(|r| r.start < we)
        .take(MAX_SNIPPET_MARKS)
        .collect();

    let cut_before = ws > 0;
    let cut_after = we < body.len();
    let mut out = String::with_capacity((we - ws) + 6);
    if cut_before {
        out.push('\u{2026}');
    }
    let mut raw = vec![(usize::MAX, 0usize); vis.len()];
    let mut prev_ws = true;
    for (rel, ch) in body[ws..we].char_indices() {
        let abs = ws + rel;
        let abs_end = abs + ch.len_utf8();
        let s = out.len();
        if ch.is_whitespace() {
            if prev_ws {
                continue;
            }
            prev_ws = true;
            out.push(' ');
        } else {
            prev_ws = false;
            out.push(ch);
        }
        let ee = out.len();
        for (mi, r) in vis.iter().enumerate() {
            if abs < r.end && abs_end > r.start {
                raw[mi] = (raw[mi].0.min(s), raw[mi].1.max(ee));
            }
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    let text_end = out.len();
    if cut_after {
        out.push('\u{2026}');
    }
    let mut marks: Vec<Range<usize>> = Vec::with_capacity(raw.len());
    for (s, e) in raw {
        let e = e.min(text_end);
        if s >= e {
            continue;
        }
        if let Some(last) = marks.last_mut()
            && s <= last.end
        {
            last.end = last.end.max(e);
        } else {
            marks.push(s..e);
        }
    }
    (out, marks, cut_before)
}
