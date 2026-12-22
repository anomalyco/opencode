//! In-file search (`⌘F`): [`DocFind`]'s state machine, Find's folded text [`Slab`], and the
//! `CodeDocState` methods that open, query and step it.

use rune::{TextEdit, Tx};

use super::CodeDocState;
use crate::SourceLines;

/// Compact `12 B` in-file Find hit (`1`-based line, byte range inside that line).
///
/// Stored sorted by `(line, start)` in [`CodeDocState::matches`] so per-line lookups use
/// `O(log M)` `partition_point` slices with zero per-line `HashMap`/`Vec` heap allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FileMatch {
    pub(crate) line: u32,
    pub(crate) start: u32,
    pub(crate) end: u32,
}

impl FileMatch {
    #[inline]
    pub(crate) fn from_slab(m: opencode_search::SlabMatch) -> Option<Self> {
        let line = u32::try_from(m.row).ok()?.checked_add(1)?;
        let start = u32::try_from(m.bytes.start).ok()?;
        let end = u32::try_from(m.bytes.end).ok()?;
        Some(Self { line, start, end })
    }
}

pub(crate) fn collect_file_matches(
    slab: &opencode_search::SlabFind,
    query: &str,
    out: &mut Vec<FileMatch>,
) {
    out.clear();
    if query.is_empty() {
        return;
    }
    let mut prev = (0u32, 0u32);
    let mut sorted = true;
    slab.find(query, |m| {
        if let Some(hit) = FileMatch::from_slab(m) {
            let key = (hit.line, hit.start);
            if key < prev {
                sorted = false;
            }
            prev = key;
            out.push(hit);
        }
    });
    if !sorted {
        out.sort_by_key(|m| (m.line, m.start));
    }
    crate::shrink_vec_slack(out, 32);
}

impl CodeDocState {
    pub fn find_open(&self) -> bool { matches!(self.find, DocFind::Open { .. }) }

    /// The find bar opens (focused) or closes (its query gone with it): Pierre's `file-find`.
    pub fn set_find_open(&mut self, open: bool) {
        let event = if open { DocFindEvent::Open } else { DocFindEvent::Close };
        if self.find.step(event) {
            self.pose_epoch = self.pose_epoch.wrapping_add(1);
            self.slab = Slab::Absent;
            self.prepare_slab();
            self.find_input = TextEdit::new("");
            self.recompute_matches();
        }
        #[cfg(target_arch = "wasm32")]
        if !open {
            self.deferred_refind = false;
        }
        self.find_input.focused = open;
    }

    /// Whether [`Self::sync_find_query`] would update the open query and recompute matches.
    pub fn needs_find_sync(&self) -> bool {
        matches!(&self.find, DocFind::Open { query, .. } if query.as_str() != self.find_input.text.as_str())
    }

    pub fn sync_find_query(&mut self) -> bool {
        if !self.find.step(DocFindEvent::Query(&self.find_input.text)) {
            return false;
        }
        self.pose_epoch = self.pose_epoch.wrapping_add(1);
        self.recompute_matches();
        true
    }

    /// Open on a text: its slab starts folding on a worker, ready before a person's first key.
    pub fn prepare_slab(&mut self) {
        if self.find_open() && !self.source.is_empty() && matches!(self.slab, Slab::Absent) {
            self.slab = Slab::fold(&self.source);
        }
    }

    pub(super) fn recompute_matches(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            super::super::split_bridge::find_recompute(self);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.recompute_matches_impl();
    }

    pub(in super::super) fn recompute_matches_impl(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            self.deferred_refind = false;
        }
        let query = self.find.query();
        if !query.is_empty() && !self.source.is_empty() {
            let slab = self.slab.ready(&self.source);
            collect_file_matches(slab, query, &mut self.matches);
        } else {
            self.matches.clear();
            if !self.find_open() {
                self.matches.shrink_to_fit();
            }
        }
    }

    pub fn match_count(&self) -> usize { self.matches.len() }
    pub fn active_match_index(&self) -> usize { self.find.active() }

    pub fn step_match(&mut self, scroll_key: &str, forward: bool, tx: &mut Tx) {
        #[cfg(target_arch = "wasm32")]
        {
            super::super::split_bridge::find_step(self, scroll_key, forward, tx);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.step_match_impl(scroll_key, forward, tx);
    }

    pub(in super::super) fn step_match_impl(&mut self, scroll_key: &str, forward: bool, tx: &mut Tx) {
        #[cfg(target_arch = "wasm32")]
        if self.deferred_refind {
            self.recompute_matches_impl();
        }
        if !self.find.step(DocFindEvent::Step { forward, count: self.matches.len() }) {
            return;
        }
        self.pose_epoch = self.pose_epoch.wrapping_add(1);
        let line = self.matches[self.find.active()].line;
        self.scroll_to_line(scroll_key, line, false, tx);
    }

    /// Returns the sorted [`FileMatch`] slice for 1-based `line` and the relative index of the
    /// active match inside that slice when present.
    pub(crate) fn line_matches(&self, line: u32) -> (&[FileMatch], Option<usize>) {
        if self.matches.is_empty() {
            return (&[], None);
        }
        let start = self.matches.partition_point(|m| m.line < line);
        if start == self.matches.len() || self.matches[start].line != line {
            return (&[], None);
        }
        let end = start + self.matches[start..].partition_point(|m| m.line == line);
        let active = self.find.active();
        let rel_active = (start..end).contains(&active).then(|| active - start);
        (&self.matches[start..end], rel_active)
    }
}

/// Find in a file: Pierre's `createFileFind` (`session-ui/src/pierre/file-find.ts`), closed or
/// open on the query its matches are for and the lit match.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum DocFind {
    #[default]
    Closed,
    Open { query: String, active: usize },
}

pub enum DocFindEvent<'a> {
    Open,
    Close,
    /// The field holds `0`: a new query lights its first match.
    Query(&'a str),
    /// Enter (or Shift+Enter) among `count` matches, wrapping.
    Step { forward: bool, count: usize },
}

impl DocFind {
    /// True when the matches must be found again (or, for a step, lit again).
    pub fn step(&mut self, event: DocFindEvent<'_>) -> bool {
        match (&mut *self, event) {
            (DocFind::Closed, DocFindEvent::Open) => {
                *self = DocFind::Open { query: String::new(), active: 0 };
                true
            }
            (DocFind::Open { .. }, DocFindEvent::Close) => {
                *self = DocFind::Closed;
                true
            }
            (DocFind::Open { query, active }, DocFindEvent::Query(text)) if query != text => {
                *query = text.to_owned();
                *active = 0;
                true
            }
            (DocFind::Open { active, .. }, DocFindEvent::Step { forward, count }) if count > 0 => {
                *active = if forward { (*active + 1) % count } else { (*active + count - 1) % count };
                true
            }
            _ => false,
        }
    }

    /// The text changed under an open Find: its query stays, the first match lights.
    pub(super) fn restart(&mut self) {
        if let DocFind::Open { active, .. } = self {
            *active = 0;
        }
    }

    pub fn query(&self) -> &str {
        match self {
            DocFind::Open { query, .. } => query,
            DocFind::Closed => "",
        }
    }

    pub fn active(&self) -> usize {
        match self {
            DocFind::Open { active, .. } => *active,
            DocFind::Closed => 0,
        }
    }
}

/// Find's folded copy of the text: none yet, folding on a worker (native) or ready.
pub(crate) enum Slab {
    Absent,
    #[cfg(not(target_arch = "wasm32"))]
    Folding(std::sync::mpsc::Receiver<opencode_search::SlabFind>),
    Ready(opencode_search::SlabFind),
}

impl Slab {
    pub(crate) fn build(source: &SourceLines) -> opencode_search::SlabFind {
        let mut slab = opencode_search::SlabFind::default();
        (1..=source.len()).for_each(|n| slab.push(source.line(n).unwrap_or("")));
        slab
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fold(source: &SourceLines) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let source = source.clone();
        std::thread::Builder::new()
            .name("file-find-fold".into())
            .spawn(move || drop(tx.send(Slab::build(&source))))
            .map_or(Slab::Absent, |_| Slab::Folding(rx))
    }

    /// The browser has no worker for it: the first query folds.
    #[cfg(target_arch = "wasm32")]
    fn fold(_: &SourceLines) -> Self {
        Slab::Absent
    }

    /// The slab for `source`, waiting for the worker if a query came first (or folding here when
    /// none was started).
    fn ready(&mut self, source: &SourceLines) -> &opencode_search::SlabFind {
        let slab = match std::mem::replace(self, Slab::Absent) {
            Slab::Ready(slab) => slab,
            #[cfg(not(target_arch = "wasm32"))]
            Slab::Folding(rx) => rx.recv().unwrap_or_else(|_| Slab::build(source)),
            Slab::Absent => Slab::build(source),
        };
        *self = Slab::Ready(slab);
        let Slab::Ready(slab) = self else { unreachable!("set just above") };
        slab
    }
}
