//! Virtualized band splitting, incremental syntax highlighting, and fence-aware scanning for
//! tall fenced `Block::Code` / `Block::Diff` blocks inside Files Markdown (`#3653`).

use std::collections::HashMap;
use std::mem::size_of;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{CODE, UI_SMALL, text_mark};
use rune::{Color, ColorSpan, Direction, El, Span, TextHighlight, Tx, col, el, icon, rich, row, text};
use rune_kit::markdown::Block;
use rune_kit::syntax::{Highlight, Paint, StepBudget, Syntax, SyntaxSession, SyntaxTheme, known};
use rune_theme_opencode::icons as ic;

use super::super::blocks::{fence_open, is_fence_close};
use super::{RowEntry, VirtualDoc};
use crate::FilesHost;

/// Minimum line count for splitting a top-level fenced `Block::Code` / `Block::Diff` across
/// virtual rows (`48`-line bands).
pub(in crate::markdown) const MIN_SPLIT_FENCE_LINES: usize = 64;
/// Lines per virtualized fence band piece.
pub(in crate::markdown) const FENCE_BAND_LINES: usize = 48;
/// Lower-bound monospace line height in points matching `opencode_ui::style::CODE` (`lh(20.0)`).
pub(in crate::markdown) const FENCE_LINE_MIN_H: f32 = 20.0;
/// Top/bottom code-frame padding in points matching `MarkdownStyle::code_block_pad`.
pub(in crate::markdown) const FENCE_PAD_Y: f32 = 12.0;

const SHELLS: [&str; 7] = ["bash", "sh", "shell", "zsh", "fish", "console", "terminal"];
const PLAIN_TEXT: [&str; 4] = ["text", "txt", "plain", "plaintext"];

/// Discriminates split `Block::Code` vs `Block::Diff` fences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::markdown) enum SplitFenceKind {
    Code,
    Diff,
}

/// Compact per-fence metadata stored on [`VirtualDoc::split_fences`].
#[derive(Clone, Debug)]
pub(in crate::markdown) struct SplitFenceMeta {
    /// Start UTF-8 byte offset of the whole fenced block in `split.body`.
    pub src_start: u32,
    /// End UTF-8 byte offset of the whole fenced block in `split.body`.
    pub src_end: u32,
    /// Start UTF-8 byte offset of the first code content line in `split.body`.
    pub body_start: u32,
    /// End UTF-8 byte offset of the code content (before closing fence, or `src_end`).
    pub body_end: u32,
    /// Number of virtual band pieces (`>= 2`).
    pub band_count: u32,
    /// Fence language tag (first whitespace token after opening fence), empty when omitted.
    pub lang: Box<str>,
    /// Code vs diff fence rendering mode.
    pub kind: SplitFenceKind,
}

impl SplitFenceMeta {
    #[inline]
    pub(in crate::markdown) fn body_range(&self) -> Range<usize> {
        self.body_start as usize..self.body_end as usize
    }

    #[inline]
    pub(in crate::markdown) fn estimated_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(self.lang.len())
    }
}

/// Split plan returned by [`split_fence_band_ranges`].
pub(super) struct SplitFencePlan {
    pub body_start: usize,
    pub body_end: usize,
    pub lang: Box<str>,
    /// Monotonic `(row_src_range, line_count)` entries partitioning `fence_range`.
    pub bands: Vec<(Range<usize>, usize)>,
}

/// Whether `block` is a top-level code or diff block tall enough to split into virtual bands.
pub(super) fn is_splittable_fence_block(block: &Block) -> bool {
    match block {
        Block::Code(code) | Block::Diff(code) => {
            code.lines().take(MIN_SPLIT_FENCE_LINES).count() >= MIN_SPLIT_FENCE_LINES
        }
        _ => false,
    }
}

/// Emits `48`-line band [`RowEntry`] items for a tall top-level fenced `Block::Code` / `Block::Diff`.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_split_fence(
    src: &str,
    src_range: Range<usize>,
    kind: SplitFenceKind,
    top_margin: f32,
    flags: u8,
    fence_flag: u8,
    counters: (u32, u32, u32),
    split_fences: &mut Vec<SplitFenceMeta>,
    rows: &mut Vec<RowEntry>,
) -> bool {
    if split_fences.len() >= u16::MAX as usize {
        return false;
    }
    let Some(plan) = split_fence_band_ranges(src, src_range.clone()) else {
        return false;
    };
    let fence_idx = split_fences.len() as u16;
    let band_count = plan.bands.len() as u32;
    let fence_flags = flags | fence_flag;
    split_fences.push(SplitFenceMeta {
        src_start: src_range.start as u32,
        src_end: src_range.end as u32,
        body_start: plan.body_start as u32,
        body_end: plan.body_end as u32,
        band_count,
        lang: plan.lang,
        kind,
    });
    for (ordinal, (piece, line_count)) in plan.bands.into_iter().enumerate() {
        let is_top = ordinal == 0;
        let is_bottom = ordinal + 1 == band_count as usize;
        let piece_top = if is_top { top_margin } else { 0.0 };
        let pad = if is_top { FENCE_PAD_Y } else { 0.0 } + if is_bottom { FENCE_PAD_Y } else { 0.0 };
        let piece_min = (piece_top + pad + (line_count as f32) * FENCE_LINE_MIN_H).max(1.0);
        rows.push(RowEntry {
            src_start: piece.start as u32,
            src_end: piece.end as u32,
            top_margin: piece_top,
            min_height: piece_min,
            source_idx: counters.0,
            diff_idx: counters.1,
            task_idx: counters.2,
            heading_idx: u32::MAX,
            piece_ordinal: ordinal as u32,
            piece_idx: fence_idx,
            flags: fence_flags,
        });
    }
    true
}

/// Splits a top-level column-0 fenced `Block::Code` / `Block::Diff` span into monotonic `48`-line
/// virtual band ranges covering `fence_range.start..fence_range.end`. Returns `None` for indented
/// code blocks, fences with opening indent `> 0`, bare `\r` endings, or blocks below
/// [`MIN_SPLIT_FENCE_LINES`].
pub(super) fn split_fence_band_ranges(src: &str, fence_range: Range<usize>) -> Option<SplitFencePlan> {
    let slice = src.get(fence_range.clone())?;
    let mut raw_lines: Vec<Range<usize>> = Vec::new();
    let mut at = fence_range.start;
    for raw in slice.split_inclusive('\n') {
        let start = at;
        let end = at + raw.len();
        at = end;
        raw_lines.push(start..end);
    }
    if raw_lines.len() < MIN_SPLIT_FENCE_LINES + 1 {
        return None;
    }
    let open_range = raw_lines.first()?.clone();
    let open_line = src[open_range.clone()].trim_end_matches(['\n', '\r']);
    if open_line.starts_with([' ', '\t']) {
        return None;
    }
    let (ch, run) = fence_open(open_line)?;
    let lang = open_line[run..]
        .trim()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_owned()
        .into_boxed_str();

    let body_start = open_range.end;
    let mut body_line_end_idx = raw_lines.len();
    for idx in (1..raw_lines.len()).rev() {
        let line_str = src[raw_lines[idx].clone()].trim_end_matches(['\n', '\r']);
        if line_str.trim().is_empty() {
            continue;
        }
        let indent = line_str.bytes().take_while(|&b| b == b' ').count();
        let rest = &line_str[indent..];
        if indent < 4 && is_fence_close(rest, ch, run) {
            body_line_end_idx = idx;
        }
        break;
    }
    let content_lines = &raw_lines[1..body_line_end_idx];
    if content_lines.len() < MIN_SPLIT_FENCE_LINES {
        return None;
    }
    let body_end = content_lines.last()?.end;
    let body_slice = src.get(body_start..body_end)?;
    if has_bare_cr(body_slice) {
        return None;
    }

    let chunks: Vec<&[Range<usize>]> = content_lines.chunks(FENCE_BAND_LINES).collect();
    if chunks.len() < 2 {
        return None;
    }
    let last_idx = chunks.len() - 1;
    let mut bands = Vec::with_capacity(chunks.len());
    for (i, chunk) in chunks.into_iter().enumerate() {
        let start = if i == 0 { fence_range.start } else { chunk.first()?.start };
        let end = if i == last_idx { fence_range.end } else { chunk.last()?.end };
        bands.push((start..end, chunk.len()));
    }
    Some(SplitFencePlan { body_start, body_end, lang, bands })
}

fn has_bare_cr(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.iter().enumerate().any(|(i, &b)| b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))
}

/// Per-document hard bounds for [`FenceSyntaxCache`] (`<= 16` entries and `<= 1 MiB` total
/// including `SyntaxSession` memory; any single fence exceeding `MAX_FENCE_CACHE_BYTES`
/// transitions to [`FenceSlot::Oversized`] and renders as plain text with zero lexer RAM).
const MAX_FENCE_SESSIONS: usize = 16;
const MAX_FENCE_CACHE_BYTES: usize = 1024 * 1024;
/// Shared aggregate budget across all draining split-fence sessions in one `step_pending` poll.
const FENCE_DRAIN_POLL_LINES: usize = 1_024;
const FENCE_DRAIN_POLL_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FencePhase {
    SettlingViewport { target_end: usize },
    DrainingToFreeze,
    Done,
}

#[derive(Clone, Copy)]
enum FenceEvent {
    ViewportPending { target_end: usize },
    ViewportReady { session_pending: bool, drainable: bool },
    ViewportStep { done: bool, session_pending: bool, drainable: bool },
    DrainStep { session_pending: bool, made_progress: bool, healthy: bool },
}

#[derive(Clone, Copy, Default)]
struct FenceEffects { freeze: bool, bump_settled: bool, wake: bool }

fn step_fence_phase(phase: &mut FencePhase, ev: FenceEvent) -> FenceEffects {
    let mut fx = FenceEffects::default();
    match ev {
        FenceEvent::ViewportPending { target_end } => {
            let next_end = match *phase {
                FencePhase::SettlingViewport { target_end: cur } => cur.max(target_end),
                FencePhase::DrainingToFreeze | FencePhase::Done => target_end,
            };
            *phase = FencePhase::SettlingViewport { target_end: next_end };
            fx.wake = true;
        }
        FenceEvent::ViewportReady { session_pending, drainable }
            if !matches!(*phase, FencePhase::SettlingViewport { .. }) =>
        {
            let next = if !session_pending { fx.freeze = true; FencePhase::Done } else if drainable { FencePhase::DrainingToFreeze } else { FencePhase::Done };
            fx.wake = matches!((*phase, next), (FencePhase::Done, FencePhase::DrainingToFreeze));
            *phase = next;
        }
        FenceEvent::ViewportStep { done: true, session_pending, drainable } => {
            fx.bump_settled = true;
            if !session_pending { fx.freeze = true; *phase = FencePhase::Done; } else { *phase = if drainable { FencePhase::DrainingToFreeze } else { FencePhase::Done }; }
        }
        FenceEvent::DrainStep { session_pending, made_progress, healthy } => {
            if !session_pending { fx.freeze = true; *phase = FencePhase::Done; } else if !healthy || !made_progress { *phase = FencePhase::Done; }
        }
        FenceEvent::ViewportReady { .. } | FenceEvent::ViewportStep { .. } => {}
    }
    fx
}

#[inline]
fn is_fence_drainable(session: &SyntaxSession) -> bool {
    !session.is_faulted() && !session.is_evicted() && session.byte_len() <= MAX_FENCE_CACHE_BYTES
}

struct FenceSessionEntry { session: SyntaxSession, phase: FencePhase, settled_gen: u64, last_used: u64 }

/// Explicit per-fence syntax cache slot: either an active incremental [`SyntaxSession`] or a
/// zero-lexer-RAM `Oversized` marker for single fences whose lexer state exceeded `1 MiB`.
enum FenceSlot {
    Active(FenceSessionEntry),
    Oversized { last_used: u64 },
}

impl FenceSlot {
    #[inline]
    fn last_used(&self) -> u64 {
        match self {
            Self::Active(e) => e.last_used,
            Self::Oversized { last_used } => *last_used,
        }
    }

    #[inline]
    fn session_bytes(&self) -> usize {
        match self {
            Self::Active(e) => e.session.memory_bytes(),
            Self::Oversized { .. } => 0,
        }
    }
}

enum BandSpans {
    Empty,
    Color(Rc<[ColorSpan]>),
    Full(Vec<Span>),
}

/// Per-document incremental [`SyntaxSession`] cache for split fenced code blocks, stored on
/// [`super::super::cache::VirtualSlot`], cleared on `rest_trim_cache` / eviction, and accounted in
/// `tls_estimated_bytes()`.
#[derive(Default)]
pub(in crate::markdown) struct FenceSyntaxCache {
    entries: HashMap<u16, FenceSlot>,
    tick: u64,
}

impl FenceSyntaxCache {
    #[inline]
    pub(in crate::markdown) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(in crate::markdown) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    #[inline]
    fn single_entry_overhead() -> usize {
        size_of::<Self>().saturating_add(size_of::<(u16, FenceSlot)>() + 1)
    }

    /// Disjoint wrapper/table bytes reported under `app.files.markdown` (excludes
    /// `SyntaxSession::memory_bytes()` because Rune already attributes active `SyntaxSession`
    /// allocations under `rune.kit.syntax`).
    pub(in crate::markdown) fn export_bytes(&self) -> usize {
        let map_b = self
            .entries
            .capacity()
            .saturating_mul(size_of::<(u16, FenceSlot)>() + 1);
        size_of::<Self>().saturating_add(map_b)
    }

    /// Full bytes (wrapper table + `SyntaxSession` memory) used for internal LRU eviction against
    /// [`MAX_FENCE_CACHE_BYTES`] and `MD_VIRTUAL_CACHE`'s internal `2 MiB` eviction budget.
    pub(in crate::markdown) fn budget_bytes(&self) -> usize {
        let sess_b = self
            .entries
            .values()
            .fold(0usize, |acc, slot| acc.saturating_add(slot.session_bytes()));
        self.export_bytes().saturating_add(sess_b)
    }

    /// Memo key fingerprint `(phase, settled_gen)` for split-fence band `(fence_idx, ordinal)`:
    /// stays `(0, 0)` for bands that settle synchronously on Frame 1, flips to `(1, gen)` while a
    /// deep-jumped band is pending, transitions to `(2, gen + 1)` once background stepping settles
    /// it, and uses `(3, 0)` for `Oversized` fences that fell back to plain text.
    pub(in crate::markdown) fn band_state(&self, fence_idx: u16, ordinal: u32) -> (u8, u64) {
        let Some(slot) = self.entries.get(&fence_idx) else {
            return (0, 0);
        };
        let FenceSlot::Active(entry) = slot else {
            return (3, 0);
        };
        let first = (ordinal as usize).saturating_mul(FENCE_BAND_LINES);
        let end = first.saturating_add(FENCE_BAND_LINES).min(entry.session.line_count());
        let ready = first >= end
            || entry.session.is_viewport_ready(first..end)
            || entry.session.is_faulted();
        if !ready {
            (1, entry.settled_gen)
        } else if entry.settled_gen > 0 {
            (2, entry.settled_gen)
        } else {
            (0, 0)
        }
    }

    pub(in crate::markdown) fn has_pending(&self) -> bool {
        self.entries.values().any(|slot| matches!(slot, FenceSlot::Active(e) if !matches!(e.phase, FencePhase::Done)))
    }

    /// Advances pending split-fence `SyntaxSession`s in two priority passes: viewport settlement
    /// first, then background `DrainingToFreeze` under one shared aggregate per-poll budget.
    pub(in crate::markdown) fn step_pending(&mut self) -> (bool, bool) {
        let (mut settled_any, mut ran_viewport, mut ran_any) = (false, false, false);
        for slot in self.entries.values_mut() {
            let FenceSlot::Active(entry) = slot else { continue };
            let FencePhase::SettlingViewport { target_end } = entry.phase else { continue };
            ran_viewport = true;
            ran_any = true;
            let end = target_end.min(entry.session.line_count());
            let res = entry.session.step(0..end, StepBudget::new(2_048, 512 * 1024));
            let prog = res.lines_processed > 0 || res.bytes_processed > 0;
            let done = end == 0 || entry.session.is_viewport_ready(0..end) || entry.session.is_faulted() || !prog;
            let fx = step_fence_phase(&mut entry.phase, FenceEvent::ViewportStep {
                done,
                session_pending: entry.session.is_pending(),
                drainable: prog && is_fence_drainable(&entry.session),
            });
            if fx.freeze { let _ = entry.session.freeze_if_ready(); }
            if fx.bump_settled {
                entry.settled_gen = entry.settled_gen.wrapping_add(1).max(1);
                settled_any = true;
            }
        }
        if !ran_viewport {
            let (mut rem_lines, mut rem_bytes) = (FENCE_DRAIN_POLL_LINES, FENCE_DRAIN_POLL_BYTES);
            for slot in self.entries.values_mut() {
                if rem_lines == 0 || rem_bytes == 0 { break; }
                let FenceSlot::Active(entry) = slot else { continue };
                if entry.phase != FencePhase::DrainingToFreeze { continue; }
                ran_any = true;
                let res = entry.session.step(0..entry.session.line_count(), StepBudget::new(rem_lines, rem_bytes));
                rem_lines = rem_lines.saturating_sub(res.lines_processed);
                rem_bytes = rem_bytes.saturating_sub(res.bytes_processed);
                let fx = step_fence_phase(&mut entry.phase, FenceEvent::DrainStep {
                    session_pending: res.pending,
                    made_progress: res.lines_processed > 0 || res.bytes_processed > 0,
                    healthy: !entry.session.is_faulted() && !entry.session.is_evicted(),
                });
                if fx.freeze { let _ = entry.session.freeze_if_ready(); }
            }
        }
        if ran_any { settled_any |= self.enforce_cap(None); }
        (settled_any, self.has_pending())
    }

    /// Enforces [`MAX_FENCE_SESSIONS`] and [`MAX_FENCE_CACHE_BYTES`], demoting any single `> 1 MiB`
    /// session to [`FenceSlot::Oversized`]. Returns `true` if any active session was demoted.
    fn enforce_cap(&mut self, pin: Option<u16>) -> bool {
        let mut demoted = false;
        let overhead = Self::single_entry_overhead();
        for slot in self.entries.values_mut() {
            let demote = match slot {
                FenceSlot::Active(e) if overhead.saturating_add(e.session.memory_bytes()) > MAX_FENCE_CACHE_BYTES => Some(e.last_used),
                _ => None,
            };
            if let Some(last_used) = demote { *slot = FenceSlot::Oversized { last_used }; demoted = true; }
        }
        while self.budget_bytes() > MAX_FENCE_CACHE_BYTES {
            let Some(k) = self.entries.iter()
                .filter(|&(&k, slot)| Some(k) != pin && matches!(slot, FenceSlot::Active(_)))
                .min_by_key(|(_, slot)| slot.last_used())
                .map(|(&k, _)| k) else { break };
            self.entries.remove(&k);
        }
        while self.entries.len() > MAX_FENCE_SESSIONS {
            let Some(k) = self.entries.iter()
                .filter(|&(&k, _)| Some(k) != pin)
                .min_by_key(|(_, slot)| slot.last_used())
                .map(|(&k, _)| k) else { break };
            self.entries.remove(&k);
        }
        if self.budget_bytes() > MAX_FENCE_CACHE_BYTES {
            self.entries.shrink_to_fit();
            if self.budget_bytes() > MAX_FENCE_CACHE_BYTES
                && let Some(p) = pin
                && let Some(slot) = self.entries.get_mut(&p)
            {
                let demote = match slot { FenceSlot::Active(e) => Some(e.last_used), FenceSlot::Oversized { .. } => None };
                if let Some(last_used) = demote { *slot = FenceSlot::Oversized { last_used }; demoted = true; }
            }
        }
        let target = self.entries.len().max(4);
        if self.entries.is_empty() {
            self.entries.shrink_to_fit();
        } else if self.entries.capacity() > target.saturating_mul(2) {
            self.entries.shrink_to(target);
        }
        demoted
    }

    fn band_spans(
        &mut self,
        fence_idx: u16,
        lang: &str,
        full_code: &str,
        band_code: &str,
        first_line: usize,
        theme: &SyntaxTheme,
    ) -> (BandSpans, bool, bool) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if let Some(FenceSlot::Oversized { last_used }) = self.entries.get_mut(&fence_idx) {
            *last_used = tick;
            return (BandSpans::Empty, false, false);
        }
        let overhead = Self::single_entry_overhead();
        if !self.entries.contains_key(&fence_idx)
            && overhead.saturating_add(full_code.len()) > MAX_FENCE_CACHE_BYTES
        {
            self.entries
                .insert(fence_idx, FenceSlot::Oversized { last_used: tick });
            let _ = self.enforce_cap(Some(fence_idx));
            return (BandSpans::Empty, false, false);
        }
        let (spans, needs_wake, grew, demote_oversized) = {
            let mut grew = false;
            let slot = self.entries.entry(fence_idx).or_insert_with(|| {
                grew = true;
                FenceSlot::Active(FenceSessionEntry {
                    session: SyntaxSession::new(Some(lang), full_code),
                    phase: FencePhase::Done,
                    settled_gen: 0,
                    last_used: tick,
                })
            });
            let FenceSlot::Active(entry) = slot else { return (BandSpans::Empty, false, false) };
            entry.last_used = tick;
            let end_line = (first_line + band_code.split('\n').count()).min(entry.session.line_count());
            let mut vp_pending = false;
            if first_line < end_line && !entry.session.is_viewport_ready(first_line..end_line) && !entry.session.is_faulted() {
                let res = entry.session.step(first_line..end_line, StepBudget::new(2_048, 512 * 1024));
                grew |= res.lines_processed > 0 || res.bytes_processed > 0;
                vp_pending = !entry.session.is_viewport_ready(first_line..end_line) && !entry.session.is_faulted();
            }
            let fx = if vp_pending {
                step_fence_phase(&mut entry.phase, FenceEvent::ViewportPending { target_end: end_line })
            } else {
                step_fence_phase(&mut entry.phase, FenceEvent::ViewportReady {
                    session_pending: entry.session.is_pending(),
                    drainable: is_fence_drainable(&entry.session),
                })
            };
            if fx.freeze { let _ = entry.session.freeze_if_ready(); }
            let needs_wake = fx.wake;
            if overhead.saturating_add(entry.session.memory_bytes()) > MAX_FENCE_CACHE_BYTES {
                (BandSpans::Empty, false, grew, true)
            } else {
                let (mut color_out, mut full_out, mut hl_buf, mut rel_off) = (Vec::<ColorSpan>::new(), None::<Vec<Span>>, Vec::<Highlight>::new(), 0usize);
                for (i, raw_line) in band_code.split('\n').enumerate() {
                    let clean_len = raw_line.strip_suffix('\r').map_or(raw_line.len(), str::len);
                    if clean_len > 0 && entry.session.line_highlights_into(first_line + i, &mut hl_buf).is_some() {
                        for (r, paint) in &hl_buf {
                            let (a, b) = (r.start.min(clean_len), r.end.min(clean_len));
                            if a < b && let (Ok(s), Ok(e)) = (u32::try_from(rel_off + a), u32::try_from(rel_off + b)) {
                                let (color, is_heading) = (theme.paint(*paint), *paint == Paint::Kind(Syntax::Heading));
                                if is_heading && full_out.is_none() {
                                    let mut promoted = Vec::with_capacity(color_out.len() + 8);
                                    promoted.extend(color_out.drain(..).map(ColorSpan::to_span));
                                    full_out = Some(promoted);
                                }
                                if let Some(full) = full_out.as_mut() {
                                    full.push(Span { color: Some(color), weight: is_heading.then_some(700.0), ..Span::new(s as usize, e as usize) });
                                } else {
                                    color_out.push(ColorSpan::new(s, e, color));
                                }
                            }
                        }
                    }
                    rel_off = rel_off.saturating_add(raw_line.len()).saturating_add(1);
                }
                let spans = match full_out {
                    Some(full) => BandSpans::Full(full),
                    None if color_out.is_empty() => BandSpans::Empty,
                    None => BandSpans::Color(color_out.into()),
                };
                (spans, needs_wake, grew, false)
            }
        };
        if demote_oversized {
            self.entries.insert(fence_idx, FenceSlot::Oversized { last_used: tick });
            let _ = self.enforce_cap(Some(fence_idx));
            return (BandSpans::Empty, false, false);
        }
        if grew || self.budget_bytes() > MAX_FENCE_CACHE_BYTES {
            let _ = self.enforce_cap(Some(fence_idx));
            if matches!(self.entries.get(&fence_idx), Some(FenceSlot::Oversized { .. })) {
                return (BandSpans::Empty, false, false);
            }
        }
        (spans, needs_wake, grew)
    }
}

/// Renders one `48`-line virtual band piece of split fence `fence_idx`, preserving language tag,
/// whole-fence copy-code button on band `0`, and incremental multiline syntax highlighting.
#[allow(clippy::too_many_arguments)]
pub(in crate::markdown) fn render_piece<H: FilesHost + 'static>(
    p: &Pal,
    sid: &str,
    path: &str,
    vdoc: &Rc<VirtualDoc>,
    body: &str,
    row_meta: RowEntry,
    find_view: Option<&super::super::MdView>,
    match_range: Range<usize>,
    active_in_row: Option<usize>,
    cache: &std::cell::RefCell<FenceSyntaxCache>,
    waker: Option<&rune::Waker>,
    fence_idx: u16,
    ordinal: u32,
) -> El {
    let Some(meta) = vdoc.split_fences.get(fence_idx as usize) else {
        return el();
    };
    let is_top = ordinal == 0;
    let is_bottom = ordinal.saturating_add(1) >= meta.band_count;
    let code_start = if is_top { meta.body_start as usize } else { row_meta.src_start as usize };
    let code_end = if is_bottom { meta.body_end as usize } else { row_meta.src_end as usize };
    let Some(raw_band) = body.get(code_start..code_end) else {
        return el();
    };
    let band_code = raw_band
        .strip_suffix('\n')
        .map_or(raw_band, |s| s.strip_suffix('\r').unwrap_or(s));

    let marks: Vec<TextHighlight> = match find_view {
        Some(v) if !match_range.is_empty() => (match_range.start..match_range.end)
            .flat_map(|mi| {
                let is_active = Some(mi) == active_in_row;
                v.matches
                    .get(mi)
                    .into_iter()
                    .flat_map(move |ranges| ranges.iter().filter_map(move |r| {
                        let a = r.start.saturating_sub(code_start);
                        let b = r.end.saturating_sub(code_start).min(band_code.len());
                        (a < b).then(|| text_mark(p, a..b, mi, is_active))
                    }))
            })
            .collect(),
        _ => Vec::new(),
    };

    let lang = meta.lang.as_ref();
    let is_shell = meta.kind == SplitFenceKind::Code && SHELLS.iter().any(|sh| lang.eq_ignore_ascii_case(sh));
    let is_plain = meta.kind == SplitFenceKind::Code
        && (lang.is_empty() || PLAIN_TEXT.iter().any(|pl| lang.eq_ignore_ascii_case(pl)) || !known(lang));
    let border = if is_shell { p.border_muted } else { p.border };
    let corners = [
        if is_top { 6.0 } else { 0.0 },
        if is_top { 6.0 } else { 0.0 },
        if is_bottom { 6.0 } else { 0.0 },
        if is_bottom { 6.0 } else { 0.0 },
    ];
    let sides = [if is_top { 0.5 } else { 0.0 }, 0.5, if is_bottom { 0.5 } else { 0.0 }, 0.5];

    let inner = match meta.kind {
        SplitFenceKind::Diff => render_diff_band(p, band_code, &marks, is_top, is_bottom),
        SplitFenceKind::Code => {
            let ink = if is_shell {
                p.text
            } else if is_plain {
                p.muted
            } else {
                p.syntax.parameter
            };
            let code_el = if !is_shell && !is_plain && let Some(full_code) = body.get(meta.body_range()) {
                let theme = p.syntax.syntax(SyntaxTheme::from_kit(&kit(p)), p.diff_add, p.diff_del);
                let first_line = (ordinal as usize).saturating_mul(FENCE_BAND_LINES);
                let (spans, pending, grew) = cache.borrow_mut().band_spans(
                    fence_idx,
                    lang,
                    full_code,
                    band_code,
                    first_line,
                    &theme,
                );
                if grew {
                    super::super::cache::enforce_budget_after_growth();
                }
                if pending && let Some(w) = waker {
                    w();
                }
                match spans {
                    BandSpans::Empty => text(band_code.to_owned()),
                    BandSpans::Color(cspans) => text(band_code.to_owned()).color_spans_shared(cspans),
                    BandSpans::Full(full) => rich(band_code.to_owned(), full),
                }
            } else {
                text(band_code.to_owned())
            };
            col().w_full().px(12.0).child(
                selectable_fence_text(code_el, p.selection)
                    .w_full()
                    .font(CODE)
                    .color(ink)
                    .by_line()
                    .wrap_anywhere()
                    .text_highlights(marks)
                    .copy_breaks(if is_top { 2 } else { 1 }, if is_bottom { 2 } else { 1 }),
            )
        }
    };

    let mut frame = col()
        .role("code")
        .dir(Direction::Ltr)
        .w_full()
        .corners(corners)
        .clip_corners(corners)
        .fill(p.code_bg)
        .border_sides(sides, border)
        .border_layout()
        .pt(if is_top { FENCE_PAD_Y } else { 0.0 })
        .pb(if is_bottom { FENCE_PAD_Y } else { 0.0 })
        .child(inner);

    if is_top {
        let (sid_c, path_c, vdoc_c, body_range) =
            (sid.to_owned(), path.to_owned(), Rc::clone(vdoc), meta.body_range());
        let copy_label = opencode_i18n::t!("ui.tool.execute.copyCode");
        let copy_btn = el()
            .key("fence-copy")
            .role("button")
            .label_static(copy_label)
            .help(copy_label)
            .size(24.0, 24.0)
            .radius(4.0)
            .center()
            .fill(p.code_bg)
            .hover(p.hover)
            .on_press(move |s: &mut H, tx: &mut Tx| {
                let text = s
                    .files()
                    .sessions
                    .get(&sid_c)
                    .and_then(|ws| ws.docs.get(&path_c))
                    .and_then(|d| vdoc_c.body_str(d.text()))
                    .and_then(|b| b.get(body_range.clone()));
                if let Some(code) = text {
                    tx.copy(code.to_owned());
                }
            })
            .child(icon(&ic::OUTLINE_COPY, 14.0).color(p.icon_muted));
        let mut actions = row()
            .key("fence-actions")
            .gap(6.0)
            .center_y()
            .pin(None, Some(6.0), Some(8.0), None)
            .group_opacity(0.0, 1.0);
        if !lang.is_empty() {
            actions = actions.child(
                el().px(5.0)
                    .py(1.0)
                    .radius(4.0)
                    .fill(p.code_bg)
                    .child(text(lang.to_owned()).font(UI_SMALL).color(p.muted)),
            );
        }
        frame = frame.hover_group().child(actions.child(copy_btn));
    }
    frame
}

fn selectable_fence_text(el: El, selection: Color) -> El {
    el.selectable(true).selection_color(selection)
}

fn render_diff_band(p: &Pal, band_code: &str, all_hl: &[TextHighlight], is_top: bool, is_bottom: bool) -> El {
    let mut c = col().w_full();
    let total = band_code.split('\n').count();
    let last = total.saturating_sub(1);
    let mut line_start = 0usize;
    for (n, raw) in band_code.split('\n').enumerate() {
        let line_end = line_start + raw.len();
        let line_hl: Vec<TextHighlight> = all_hl
            .iter()
            .filter_map(|h| {
                let r = h.range();
                let a = r.start.max(line_start);
                let b = r.end.min(line_end);
                (a < b).then(|| h.clone().with_range((a - line_start)..(b - line_start)))
            })
            .collect();
        line_start = line_end + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let header = ["@@", "diff ", "index ", "--- ", "+++ "].iter().any(|pre| line.starts_with(pre));
        let (row_fill, ink): (Option<Color>, Color) = match line.as_bytes().first() {
            _ if header => (None, p.muted),
            Some(b'+') => (Some(p.diff.add_row), p.text),
            Some(b'-') => (Some(p.diff.del_row), p.text),
            _ => (None, p.text),
        };
        let shown = if line.is_empty() { " " } else { line };
        let line_el = selectable_fence_text(text(shown.to_owned()), p.selection)
            .w_full()
            .font(CODE)
            .color(ink)
            .wrap_anywhere()
            .text_highlights(line_hl)
            .copy_breaks(if is_top && n == 0 { 2 } else { 1 }, if is_bottom && n == last { 2 } else { 1 });
        let mut r = row().w_full().px(12.0).child(line_el);
        if let Some(fill) = row_fill {
            r = r.fill(fill);
        }
        c = c.child(r);
    }
    c
}

