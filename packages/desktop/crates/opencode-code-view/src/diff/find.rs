//! Find in a diff (⌘F in Review) over [`DiffDocState`]'s rendered rows, feeding [`rune_kit::diff::DiffView::marks`].

use std::ops::Range;

use rune::{Key, KeyEvent, TextEdit, Tx};
use rune_kit::diff::{DiffMode, DiffRowKind, LineRef, Mark, Side};

use super::state::{DiffDocState, state_ops};
use crate::KeyMatch;
use crate::file::state::{DocFind, DocFindEvent};

type LineId = (u32, Side, u32);
type ShownLine = (LineId, Option<u32>);
type FindSlab = (u64, Vec<ShownLine>, opencode_search::SlabFind);

/// Sortable `12 B` CSR line key `(file, side, line)` for `binary_search` in [`DiffFind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct DiffLineKey {
    file: u32,
    side: u8,
    line: u32,
}

impl DiffLineKey {
    #[inline]
    const fn new(file: u32, side: Side, line: u32) -> Self {
        let side = match side {
            Side::Old => 0,
            Side::New => 1,
        };
        Self { file, side, line }
    }

    #[inline]
    const fn from_line_id((file, side, line): LineId) -> Self {
        Self::new(file, side, line)
    }
}

/// Compact `12 B` per-line match slice entry storing its global `hit_idx` so stepping the active
/// match never mutates or rebuilds the CSR index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DiffHit {
    start: u32,
    end: u32,
    hit_idx: u32,
}

#[derive(Default)]
pub struct DiffFind {
    pub input: TextEdit,
    state: DocFind,
    slab: Option<FindSlab>,
    hits: Vec<(ShownLine, Range<usize>)>,
    /// Strictly ascending unique line keys with hits.
    line_keys: Vec<DiffLineKey>,
    /// CSR offsets into `line_hits` (`line_keys.len() + 1` entries when non-empty).
    line_starts: Vec<u32>,
    /// Flat per-line hits ordered by `hit_idx` within each line.
    line_hits: Vec<DiffHit>,
    rev: u64,
    #[cfg(target_arch = "wasm32")]
    pub(super) deferred_refind: bool,
}

impl DiffFind {
    #[inline]
    pub(super) fn clear_slab(&mut self) {
        self.slab = None;
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(super) fn query_str(&self) -> &str {
        self.state.query()
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::find_estimated_bytes(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.estimated_bytes_impl()
    }

    pub(super) fn estimated_bytes_impl(&self) -> usize {
        let slab_bytes = self.slab.as_ref().map_or(0, |(_, lines, slab)| {
            lines
                .capacity()
                .saturating_mul(std::mem::size_of::<ShownLine>())
                .saturating_add(slab.estimated_bytes())
        });
        let hits_bytes = self
            .hits
            .capacity()
            .saturating_mul(std::mem::size_of::<(ShownLine, Range<usize>)>());
        let csr_bytes = self
            .line_keys
            .capacity()
            .saturating_mul(std::mem::size_of::<DiffLineKey>())
            .saturating_add(
                self.line_starts
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.line_hits
                    .capacity()
                    .saturating_mul(std::mem::size_of::<DiffHit>()),
            );
        self.input
            .text
            .capacity()
            .saturating_add(slab_bytes)
            .saturating_add(hits_bytes)
            .saturating_add(csr_bytes)
    }
}

impl DiffDocState {
    pub fn find_open(&self) -> bool { matches!(self.find.state, DocFind::Open { .. }) }
    pub fn find_query(&self) -> Option<String> { self.find_open().then(|| self.find.input.text.clone()) }
    pub fn find_count(&self) -> usize { self.find.hits.len() }
    pub fn find_index(&self) -> usize { self.find.state.active() }
    pub(crate) fn find_rev(&self) -> u64 { self.find.rev }
    pub(crate) fn find_hit_lines(&self) -> impl Iterator<Item = (usize, Side, u32, bool)> + '_ {
        let active = self.find.state.active();
        self.find.hits.iter().enumerate().map(move |(i, (((f, side, line), _), _))| (*f as usize, *side, *line, i == active))
    }

    pub(super) fn seed_find(&mut self, query: String) {
        self.find.state.step(DocFindEvent::Open);
        self.find.state.step(DocFindEvent::Query(&query));
        self.find.input = TextEdit::new(&query);
    }

    pub fn carry_find_from(&mut self, prev: &Self) {
        if !prev.find_open() {
            if self.find_open() {
                self.set_find_open(false);
            } else {
                self.find.slab = None;
                #[cfg(target_arch = "wasm32")]
                {
                    self.find.deferred_refind = false;
                }
            }
            return;
        }
        if !self.find_open() { self.find.state.step(DocFindEvent::Open); }
        self.find.input.clone_from(&prev.find.input);
        self.sync_find_query();
    }

    pub fn set_find_open(&mut self, open: bool) {
        if self.find.state.step(if open { DocFindEvent::Open } else { DocFindEvent::Close }) {
            self.find.input = TextEdit::new("");
            self.find.slab = None;
            self.refind();
        } else if !open {
            self.find.slab = None;
        }
        #[cfg(target_arch = "wasm32")]
        if !open {
            self.find.deferred_refind = false;
        }
        self.find.input.focused = open;
    }

    pub fn sync_find_query(&mut self) -> bool {
        if !self.find.state.step(DocFindEvent::Query(&self.find.input.text)) { return false; }
        self.refind();
        true
    }

    pub fn step_find(&mut self, forward: bool, tx: &mut Tx) {
        #[cfg(target_arch = "wasm32")]
        {
            super::split_bridge::find_step(self, forward, tx);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.step_find_impl(forward, tx);
    }

    pub(super) fn step_find_impl(&mut self, forward: bool, tx: &mut Tx) {
        #[cfg(target_arch = "wasm32")]
        if self.find.deferred_refind {
            self.refind_impl();
        }
        let prev = self.find.state.active();
        if !self.find.state.step(DocFindEvent::Step { forward, count: self.find.hits.len() }) { return; }
        let next = self.find.state.active();
        if prev != next {
            self.find.rev = self.find.rev.wrapping_add(1);
            state_ops::invalidate_highlights(&mut self.state);
        }
        let ((f, side, line), _) = self.find.hits[next].0;
        tx.instant();
        state_ops::scroll_to_line(&mut self.state, f as usize, LineRef::new(side, line), tx);
    }

    pub(crate) fn find_marks(&self, f: usize, at: LineRef) -> Vec<(Range<usize>, Mark)> {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::find_marks(self, f, at);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.find_marks_impl(f, at)
    }

    pub(super) fn find_marks_impl(&self, f: usize, at: LineRef) -> Vec<(Range<usize>, Mark)> {
        if self.find.line_keys.is_empty() {
            return Vec::new();
        }
        let Ok(file) = u32::try_from(f) else {
            return Vec::new();
        };
        let key = DiffLineKey::new(file, at.side, at.line);
        let Ok(idx) = self.find.line_keys.binary_search(&key) else {
            return Vec::new();
        };
        let start = self.find.line_starts[idx] as usize;
        let end = self.find.line_starts[idx + 1] as usize;
        let active = self.find.state.active();
        self.find.line_hits[start..end]
            .iter()
            .map(|h| {
                let mark = if h.hit_idx as usize == active {
                    Mark::Active
                } else {
                    Mark::Match
                };
                (h.start as usize..h.end as usize, mark)
            })
            .collect()
    }

    pub(super) fn find_key(&mut self, ev: &KeyEvent, tx: &mut Tx, keys: &dyn KeyMatch) -> bool {
        if keys.is_find(ev, tx) { tx.instant(); self.set_find_open(true); return true; }
        if !self.find_open() || !self.find.input.focused || self.find.input.is_composing() { return false; }
        match ev.key {
            Key::Escape => { tx.instant(); self.set_find_open(false); true }
            Key::Enter => { self.sync_find_query(); self.step_find(!ev.mods.shift, tx); true }
            _ => false,
        }
    }

    pub(super) fn refind(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            super::split_bridge::find_refind(self);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.refind_impl();
    }

    pub(super) fn refind_impl(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            self.find.deferred_refind = false;
        }
        self.find.hits.clear();
        let query = self.find.state.query().to_owned();
        if !self.find_open() || query.is_empty() {
            self.find.line_keys.clear();
            self.find.line_starts.clear();
            self.find.line_hits.clear();
            if !self.find_open() {
                self.find.slab = None;
                self.find.hits.shrink_to_fit();
                self.find.line_keys.shrink_to_fit();
                self.find.line_starts.shrink_to_fit();
                self.find.line_hits.shrink_to_fit();
            }
            self.find.rev = self.find.rev.wrapping_add(1);
            state_ops::invalidate_highlights(&mut self.state);
            return;
        }
        let keys_rev = state_ops::keys_rev(&self.state);
        if self.find.slab.as_ref().is_none_or(|(rev, ..)| *rev != keys_rev) {
            let lines = self.shown_lines();
            let mut slab = opencode_search::SlabFind::default();
            for &((f, side, n), _) in &lines { slab.push(state_ops::line_text(&self.state, f as usize, LineRef::new(side, n)).unwrap_or("")); }
            self.find.slab = Some((keys_rev, lines, slab));
        }
        if let Some((_, lines, slab)) = &self.find.slab {
            slab.find(&query, |m| self.find.hits.push((lines[m.row], m.bytes)));
            crate::shrink_vec_slack(&mut self.find.hits, 32);
        }
        if self.find.state.active() >= self.find.hits.len() {
            self.find.state.step(DocFindEvent::Query(""));
            self.find.state.step(DocFindEvent::Query(&query));
        }
        self.light();
    }

    fn light(&mut self) {
        self.find.line_keys.clear();
        self.find.line_starts.clear();
        self.find.line_hits.clear();
        let mut entries: Vec<(DiffLineKey, DiffHit)> = Vec::with_capacity(self.find.hits.len());
        for (i, ((line, split_old), range)) in self.find.hits.iter().enumerate() {
            let (Ok(start), Ok(end), Ok(hit_idx)) = (
                u32::try_from(range.start),
                u32::try_from(range.end),
                u32::try_from(i),
            ) else {
                continue;
            };
            let hit = DiffHit {
                start,
                end,
                hit_idx,
            };
            entries.push((DiffLineKey::from_line_id(*line), hit));
            if let Some(old) = split_old {
                entries.push((DiffLineKey::new(line.0, Side::Old, *old), hit));
            }
        }
        entries.sort_unstable_by_key(|&(key, hit)| (key, hit.hit_idx));
        for (key, hit) in entries {
            if self.find.line_keys.last() != Some(&key) {
                let Ok(offset) = u32::try_from(self.find.line_hits.len()) else {
                    break;
                };
                self.find.line_keys.push(key);
                self.find.line_starts.push(offset);
            }
            self.find.line_hits.push(hit);
        }
        if !self.find.line_keys.is_empty() {
            let end = u32::try_from(self.find.line_hits.len()).unwrap_or(u32::MAX);
            self.find.line_starts.push(end);
        }
        crate::shrink_vec_slack(&mut self.find.line_keys, 16);
        crate::shrink_vec_slack(&mut self.find.line_starts, 16);
        crate::shrink_vec_slack(&mut self.find.line_hits, 32);
        self.find.rev = self.find.rev.wrapping_add(1);
        state_ops::invalidate_highlights(&mut self.state);
    }

    fn shown_lines(&self) -> Vec<ShownLine> {
        let split = state_ops::mode(&self.state) == DiffMode::Split;
        let mut out = Vec::new();
        for i in 0..state_ops::row_count(&self.state) {
            let Some(m) = state_ops::row_meta(&self.state, i).filter(|m| m.kind == DiffRowKind::Line) else { continue };
            let f = m.file as u32;
            match (m.old_line, m.new_line) {
                (Some(o), Some(n)) if state_ops::line_text(&self.state, m.file, LineRef::new(Side::Old, o)) == state_ops::line_text(&self.state, m.file, LineRef::new(Side::New, n)) => {
                    out.push(((f, Side::New, n), split.then_some(o)));
                }
                (old, new) => {
                    if let Some(o) = old { out.push(((f, Side::Old, o), None)); }
                    if let Some(n) = new { out.push(((f, Side::New, n), None)); }
                }
            }
        }
        crate::shrink_vec_slack(&mut out, 32);
        out
    }
}