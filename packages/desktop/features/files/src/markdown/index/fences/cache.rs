//! Per-document incremental `SyntaxSession` cache and phase machine for split fenced code blocks.

use std::cell::RefCell;
#[cfg(target_arch = "wasm32")]
use std::mem::replace;
use std::mem::size_of;
use std::rc::Rc;

use rune::{ColorSpan, Span};
use rune_kit::syntax::{Highlight, Paint, StepBudget, Syntax, SyntaxSession, SyntaxTheme};
use rustc_hash::FxHashMap;

use super::FENCE_BAND_LINES;
#[cfg(target_arch = "wasm32")]
use crate::markdown::split_bridge;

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
    ViewportPending {
        target_end: usize,
    },
    ViewportReady {
        session_pending: bool,
        drainable: bool,
    },
    ViewportStep {
        done: bool,
        session_pending: bool,
        drainable: bool,
    },
    DrainStep {
        session_pending: bool,
        made_progress: bool,
        healthy: bool,
    },
}

#[derive(Clone, Copy, Default)]
struct FenceEffects {
    freeze: bool,
    bump_settled: bool,
    wake: bool,
}

fn step_fence_phase(phase: &mut FencePhase, ev: FenceEvent) -> FenceEffects {
    let mut fx = FenceEffects::default();
    match ev {
        FenceEvent::ViewportPending { target_end } => {
            let next_end = match *phase {
                FencePhase::SettlingViewport { target_end: cur } => cur.max(target_end),
                FencePhase::DrainingToFreeze | FencePhase::Done => target_end,
            };
            *phase = FencePhase::SettlingViewport {
                target_end: next_end,
            };
            fx.wake = true;
        }
        FenceEvent::ViewportReady {
            session_pending,
            drainable,
        } if !matches!(*phase, FencePhase::SettlingViewport { .. }) => {
            let next = if !session_pending {
                fx.freeze = true;
                FencePhase::Done
            } else if drainable {
                FencePhase::DrainingToFreeze
            } else {
                FencePhase::Done
            };
            fx.wake = matches!(
                (*phase, next),
                (FencePhase::Done, FencePhase::DrainingToFreeze)
            );
            *phase = next;
        }
        FenceEvent::ViewportStep {
            done: true,
            session_pending,
            drainable,
        } => {
            fx.bump_settled = true;
            if !session_pending {
                fx.freeze = true;
                *phase = FencePhase::Done;
            } else {
                *phase = if drainable {
                    FencePhase::DrainingToFreeze
                } else {
                    FencePhase::Done
                };
            }
        }
        FenceEvent::DrainStep {
            session_pending,
            made_progress,
            healthy,
        } => {
            if !session_pending {
                fx.freeze = true;
                *phase = FencePhase::Done;
            } else if !healthy || !made_progress {
                *phase = FencePhase::Done;
            }
        }
        FenceEvent::ViewportReady { .. } | FenceEvent::ViewportStep { .. } => {}
    }
    fx
}

#[inline]
fn is_fence_drainable(session: &SyntaxSession) -> bool {
    !session.is_faulted() && !session.is_evicted() && session.byte_len() <= MAX_FENCE_CACHE_BYTES
}

struct FenceSessionEntry {
    session: SyntaxSession,
    phase: FencePhase,
    settled_gen: u64,
    last_used: u64,
}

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

pub(super) enum BandSpans {
    Empty,
    Color(Rc<[ColorSpan]>),
    Full(Vec<Span>),
}

/// Per-document incremental [`SyntaxSession`] cache for split fenced code blocks, stored on
/// [`super::super::super::cache::VirtualSlot`], cleared on `rest_trim_cache` / eviction, and
/// accounted in `tls_estimated_bytes()`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(in crate::markdown) struct FenceSyntaxCache(FenceSyntaxCacheInner);

#[cfg(not(target_arch = "wasm32"))]
impl FenceSyntaxCache {
    #[inline] pub(in crate::markdown) fn is_empty(&self) -> bool { self.0.is_empty() }
    pub(in crate::markdown) fn clear(&mut self) { self.0.clear(); }
    pub(in crate::markdown) fn export_bytes(&self) -> usize { self.0.export_bytes() }
    pub(in crate::markdown) fn budget_bytes(&self) -> usize { self.0.budget_bytes() }
    pub(in crate::markdown) fn band_state(&self, fence_idx: u16, ordinal: u32) -> (u8, u64) { self.0.band_state(fence_idx, ordinal) }
    pub(in crate::markdown) fn has_pending(&self) -> bool { self.0.has_pending() }
    pub(in crate::markdown) fn step_pending(&mut self) -> (bool, bool) { self.0.step_pending() }
}

/// Per-document opaque handle (`0` when empty) to a [`FenceSyntaxCacheInner`] owned by
/// `workspace_markdown_tall` on `wasm32` so `SyntaxSession` maps and drop glue stay out of
/// `workspace_markdown`.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(in crate::markdown) struct FenceSyntaxCache(u64);

#[cfg(target_arch = "wasm32")]
impl FenceSyntaxCache {
    #[inline] pub(in crate::markdown) fn is_empty(&self) -> bool { self.0 == 0 || split_bridge::fence_cache_is_empty(self.0) }
    #[inline] pub(in crate::markdown) fn clear(&mut self) { let id = replace(&mut self.0, 0); if id != 0 { split_bridge::drop_fence_cache(id); } }
    #[inline] pub(in crate::markdown) fn export_bytes(&self) -> usize { if self.0 == 0 { size_of::<Self>() } else { split_bridge::fence_cache_bytes(self.0, false) } }
    #[inline] pub(in crate::markdown) fn budget_bytes(&self) -> usize { if self.0 == 0 { size_of::<Self>() } else { split_bridge::fence_cache_bytes(self.0, true) } }
    #[inline] pub(in crate::markdown) fn band_state(&self, fence_idx: u16, ordinal: u32) -> (u8, u64) { if self.0 == 0 { (0, 0) } else { split_bridge::fence_cache_band_state(self.0, fence_idx, ordinal) } }
    #[inline] pub(in crate::markdown) fn has_pending(&self) -> bool { self.0 != 0 && split_bridge::fence_cache_has_pending(self.0) }
    #[inline] pub(in crate::markdown) fn step_pending(&mut self) -> (bool, bool) { if self.0 == 0 { (false, false) } else { split_bridge::fence_cache_step_pending(self.0) } }
}

#[cfg(target_arch = "wasm32")]
impl Drop for FenceSyntaxCache {
    fn drop(&mut self) { self.clear(); }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn band_spans_in(
    cache: &RefCell<FenceSyntaxCache>,
    fence_idx: u16, lang: &str, full_code: &str, band_code: &str, first_line: usize, theme: &SyntaxTheme,
) -> (BandSpans, bool, bool) {
    #[cfg(target_arch = "wasm32")]
    { tall_store::band_spans(cache, fence_idx, lang, full_code, band_code, first_line, theme) }
    #[cfg(not(target_arch = "wasm32"))]
    { cache.borrow_mut().0.band_spans(fence_idx, lang, full_code, band_code, first_line, theme) }
}

#[cfg(target_arch = "wasm32")]
pub(in crate::markdown) mod tall_store {
    use std::cell::{Cell, RefCell};
    use std::mem::size_of;

    use rune_kit::syntax::SyntaxTheme;

    use super::{BandSpans, FenceSyntaxCache, FenceSyntaxCacheInner};

    thread_local! {
        static NEXT_ID: Cell<u64> = const { Cell::new(0) };
        static CACHES: RefCell<Vec<(u64, FenceSyntaxCacheInner)>> = const { RefCell::new(Vec::new()) };
    }

    fn read<R>(id: u64, fallback: R, f: impl FnOnce(&FenceSyntaxCacheInner) -> R) -> R {
        CACHES
            .try_with(|c| c.try_borrow().ok().and_then(|l| l.iter().find(|(k, _)| *k == id).map(|(_, v)| f(v))))
            .ok().flatten().unwrap_or(fallback)
    }

    #[inline(never)] pub(in crate::markdown) fn is_empty(id: u64) -> bool { read(id, true, FenceSyntaxCacheInner::is_empty) }
    #[inline(never)] pub(in crate::markdown) fn bytes(id: u64, sessions: bool) -> usize {
        read(id, size_of::<FenceSyntaxCache>(), |v| if sessions { v.budget_bytes() } else { v.export_bytes() })
    }
    #[inline(never)] pub(in crate::markdown) fn band_state(id: u64, fi: u16, ord: u32) -> (u8, u64) { read(id, (0, 0), |v| v.band_state(fi, ord)) }
    #[inline(never)] pub(in crate::markdown) fn has_pending(id: u64) -> bool { read(id, false, FenceSyntaxCacheInner::has_pending) }

    #[inline(never)]
    pub(in crate::markdown) fn step_pending(id: u64) -> (bool, bool) {
        CACHES
            .try_with(|c| c.try_borrow_mut().ok().and_then(|mut l| l.iter_mut().find(|(k, _)| *k == id).map(|(_, v)| v.step_pending())))
            .ok().flatten().unwrap_or((false, false))
    }

    #[inline(never)]
    pub(in crate::markdown) fn drop_cache(id: u64) {
        let _ok = CACHES.try_with(|c| {
            if let Ok(mut list) = c.try_borrow_mut()
                && let Some(pos) = list.iter().position(|(k, _)| *k == id)
            {
                let _removed = list.swap_remove(pos);
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn band_spans(
        cache: &RefCell<FenceSyntaxCache>,
        fence_idx: u16, lang: &str, full_code: &str, band_code: &str, first_line: usize, theme: &SyntaxTheme,
    ) -> (BandSpans, bool, bool) {
        let existing = cache.borrow().0;
        let (assigned, out) = CACHES.with(|c| {
            let mut list = c.borrow_mut();
            if existing != 0 && let Some(entry) = list.iter_mut().find(|(k, _)| *k == existing) {
                return (None, entry.1.band_spans(fence_idx, lang, full_code, band_code, first_line, theme));
            }
            let mut inner = FenceSyntaxCacheInner::default();
            let out = inner.band_spans(fence_idx, lang, full_code, band_code, first_line, theme);
            let mut id = NEXT_ID.get().wrapping_add(1);
            while id == 0 || list.iter().any(|(k, _)| *k == id) { id = id.wrapping_add(1); }
            NEXT_ID.set(id);
            list.push((id, inner));
            (Some(id), out)
        });
        if let Some(id) = assigned { cache.borrow_mut().0 = id; }
        out
    }
}

#[derive(Default)]
struct FenceSyntaxCacheInner {
    entries: FxHashMap<u16, FenceSlot>,
    tick: u64,
}

impl FenceSyntaxCacheInner {
    #[inline]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn clear(&mut self) {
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
    fn export_bytes(&self) -> usize {
        let map_b = self
            .entries
            .capacity()
            .saturating_mul(size_of::<(u16, FenceSlot)>() + 1);
        size_of::<Self>().saturating_add(map_b)
    }

    /// Full bytes (wrapper table + `SyntaxSession` memory) used for internal LRU eviction against
    /// [`MAX_FENCE_CACHE_BYTES`] and `MD_VIRTUAL_CACHE`'s internal `2 MiB` eviction budget.
    fn budget_bytes(&self) -> usize {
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
    fn band_state(&self, fence_idx: u16, ordinal: u32) -> (u8, u64) {
        let Some(slot) = self.entries.get(&fence_idx) else {
            return (0, 0);
        };
        let FenceSlot::Active(entry) = slot else {
            return (3, 0);
        };
        let first = (ordinal as usize).saturating_mul(FENCE_BAND_LINES);
        let end = first
            .saturating_add(FENCE_BAND_LINES)
            .min(entry.session.line_count());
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

    fn has_pending(&self) -> bool {
        self.entries.values().any(
            |slot| matches!(slot, FenceSlot::Active(e) if !matches!(e.phase, FencePhase::Done)),
        )
    }

    /// Advances pending split-fence `SyntaxSession`s in two priority passes: viewport settlement
    /// first, then background `DrainingToFreeze` under one shared aggregate per-poll budget.
    fn step_pending(&mut self) -> (bool, bool) {
        let (mut settled_any, mut ran_viewport, mut ran_any) = (false, false, false);
        for slot in self.entries.values_mut() {
            let FenceSlot::Active(entry) = slot else {
                continue;
            };
            let FencePhase::SettlingViewport { target_end } = entry.phase else {
                continue;
            };
            ran_viewport = true;
            ran_any = true;
            let end = target_end.min(entry.session.line_count());
            let res = entry
                .session
                .step(0..end, StepBudget::new(2_048, 512 * 1024));
            let prog = res.lines_processed > 0 || res.bytes_processed > 0;
            let done = end == 0
                || entry.session.is_viewport_ready(0..end)
                || entry.session.is_faulted()
                || !prog;
            let fx = step_fence_phase(
                &mut entry.phase,
                FenceEvent::ViewportStep {
                    done,
                    session_pending: entry.session.is_pending(),
                    drainable: prog && is_fence_drainable(&entry.session),
                },
            );
            if fx.freeze {
                let _ = entry.session.freeze_if_ready();
            }
            if fx.bump_settled {
                entry.settled_gen = entry.settled_gen.wrapping_add(1).max(1);
                settled_any = true;
            }
        }
        if !ran_viewport {
            let (mut rem_lines, mut rem_bytes) = (FENCE_DRAIN_POLL_LINES, FENCE_DRAIN_POLL_BYTES);
            for slot in self.entries.values_mut() {
                if rem_lines == 0 || rem_bytes == 0 {
                    break;
                }
                let FenceSlot::Active(entry) = slot else {
                    continue;
                };
                if entry.phase != FencePhase::DrainingToFreeze {
                    continue;
                }
                ran_any = true;
                let res = entry.session.step(
                    0..entry.session.line_count(),
                    StepBudget::new(rem_lines, rem_bytes),
                );
                rem_lines = rem_lines.saturating_sub(res.lines_processed);
                rem_bytes = rem_bytes.saturating_sub(res.bytes_processed);
                let fx = step_fence_phase(
                    &mut entry.phase,
                    FenceEvent::DrainStep {
                        session_pending: res.pending,
                        made_progress: res.lines_processed > 0 || res.bytes_processed > 0,
                        healthy: !entry.session.is_faulted() && !entry.session.is_evicted(),
                    },
                );
                if fx.freeze {
                    let _ = entry.session.freeze_if_ready();
                }
            }
        }
        if ran_any {
            settled_any |= self.enforce_cap(None);
        }
        (settled_any, self.has_pending())
    }

    /// Enforces [`MAX_FENCE_SESSIONS`] and [`MAX_FENCE_CACHE_BYTES`], demoting any single `> 1 MiB`
    /// session to [`FenceSlot::Oversized`]. Returns `true` if any active session was demoted.
    fn enforce_cap(&mut self, pin: Option<u16>) -> bool {
        let mut demoted = false;
        let overhead = Self::single_entry_overhead();
        for slot in self.entries.values_mut() {
            let demote = match slot {
                FenceSlot::Active(e)
                    if overhead.saturating_add(e.session.memory_bytes())
                        > MAX_FENCE_CACHE_BYTES =>
                {
                    Some(e.last_used)
                }
                _ => None,
            };
            if let Some(last_used) = demote {
                *slot = FenceSlot::Oversized { last_used };
                demoted = true;
            }
        }
        while self.budget_bytes() > MAX_FENCE_CACHE_BYTES {
            let Some(k) = self
                .entries
                .iter()
                .filter(|&(&k, slot)| Some(k) != pin && matches!(slot, FenceSlot::Active(_)))
                .min_by_key(|(_, slot)| slot.last_used())
                .map(|(&k, _)| k)
            else {
                break;
            };
            self.entries.remove(&k);
        }
        while self.entries.len() > MAX_FENCE_SESSIONS {
            let Some(k) = self
                .entries
                .iter()
                .filter(|&(&k, _)| Some(k) != pin)
                .min_by_key(|(_, slot)| slot.last_used())
                .map(|(&k, _)| k)
            else {
                break;
            };
            self.entries.remove(&k);
        }
        if self.budget_bytes() > MAX_FENCE_CACHE_BYTES {
            self.entries.shrink_to_fit();
            if self.budget_bytes() > MAX_FENCE_CACHE_BYTES
                && let Some(p) = pin
                && let Some(slot) = self.entries.get_mut(&p)
            {
                let demote = match slot {
                    FenceSlot::Active(e) => Some(e.last_used),
                    FenceSlot::Oversized { .. } => None,
                };
                if let Some(last_used) = demote {
                    *slot = FenceSlot::Oversized { last_used };
                    demoted = true;
                }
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
            let FenceSlot::Active(entry) = slot else {
                return (BandSpans::Empty, false, false);
            };
            entry.last_used = tick;
            let end_line =
                (first_line + band_code.split('\n').count()).min(entry.session.line_count());
            let mut vp_pending = false;
            if first_line < end_line
                && !entry.session.is_viewport_ready(first_line..end_line)
                && !entry.session.is_faulted()
            {
                let res = entry
                    .session
                    .step(first_line..end_line, StepBudget::new(2_048, 512 * 1024));
                grew |= res.lines_processed > 0 || res.bytes_processed > 0;
                vp_pending = !entry.session.is_viewport_ready(first_line..end_line)
                    && !entry.session.is_faulted();
            }
            let fx = if vp_pending {
                step_fence_phase(
                    &mut entry.phase,
                    FenceEvent::ViewportPending {
                        target_end: end_line,
                    },
                )
            } else {
                step_fence_phase(
                    &mut entry.phase,
                    FenceEvent::ViewportReady {
                        session_pending: entry.session.is_pending(),
                        drainable: is_fence_drainable(&entry.session),
                    },
                )
            };
            if fx.freeze {
                let _ = entry.session.freeze_if_ready();
            }
            let needs_wake = fx.wake;
            if overhead.saturating_add(entry.session.memory_bytes()) > MAX_FENCE_CACHE_BYTES {
                (BandSpans::Empty, false, grew, true)
            } else {
                let (mut color_out, mut full_out, mut hl_buf, mut rel_off) = (
                    Vec::<ColorSpan>::new(),
                    None::<Vec<Span>>,
                    Vec::<Highlight>::new(),
                    0usize,
                );
                for (i, raw_line) in band_code.split('\n').enumerate() {
                    let clean_len = raw_line.strip_suffix('\r').map_or(raw_line.len(), str::len);
                    if clean_len > 0
                        && entry
                            .session
                            .line_highlights_into(first_line + i, &mut hl_buf)
                            .is_some()
                    {
                        for (r, paint) in &hl_buf {
                            let (a, b) = (r.start.min(clean_len), r.end.min(clean_len));
                            if a < b
                                && let (Ok(s), Ok(e)) =
                                    (u32::try_from(rel_off + a), u32::try_from(rel_off + b))
                            {
                                let (color, is_heading) =
                                    (theme.paint(*paint), *paint == Paint::Kind(Syntax::Heading));
                                if is_heading && full_out.is_none() {
                                    let mut promoted = Vec::with_capacity(color_out.len() + 8);
                                    promoted.extend(color_out.drain(..).map(ColorSpan::to_span));
                                    full_out = Some(promoted);
                                }
                                if let Some(full) = full_out.as_mut() {
                                    full.push(Span {
                                        color: Some(color),
                                        weight: is_heading.then_some(700.0),
                                        ..Span::new(s as usize, e as usize)
                                    });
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
            self.entries
                .insert(fence_idx, FenceSlot::Oversized { last_used: tick });
            let _ = self.enforce_cap(Some(fence_idx));
            return (BandSpans::Empty, false, false);
        }
        if grew || self.budget_bytes() > MAX_FENCE_CACHE_BYTES {
            let _ = self.enforce_cap(Some(fence_idx));
            if matches!(
                self.entries.get(&fence_idx),
                Some(FenceSlot::Oversized { .. })
            ) {
                return (BandSpans::Empty, false, false);
            }
        }
        (spans, needs_wake, grew)
    }
}
