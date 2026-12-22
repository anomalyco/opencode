//! Shared virtualized code & diff rendering primitives for the Review panel, inline tool-step
//! diffs, and the Files / `⌘P` viewer.
//!
//! Uses incremental `rune_kit::syntax::{SyntaxSession, SyntaxSessionPool}` in 128-line chunks so
//! 50,000-line diffs and source files stay smooth at 120 Hz with whole-file multiline state,
//! `.truncate_fade()` on clipped paths (never `"…"`), and `Anim::INSTANT` on hovers.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod core_ops;
pub mod data;
pub mod diff;
pub mod file;
pub mod find_bar;
pub mod highlight;
pub mod notes;
pub mod prepared;
mod look;
mod scroll;
mod spans;
mod tabs;

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::LazyLock;

use rune::{KeyEvent, KeyPlatform, Keybind, Tx};

pub use diff::{DiffDocState, DiffFind, DiffViewer, ExpandMode, PreparedDiffDoc, SharedFileDiffs, default_file_header};
pub use file::{
    CodeDocState, CodeViewer, Content, ContentEffect, ContentEvent, DocFind, DocFindEvent,
    FileLineSelection,
};
pub use find_bar::{FindBar, find_bar, over};
#[cfg(target_arch = "wasm32")]
pub use highlight::step_wasm_slice;
pub use highlight::{
    HighlightChunk, SYNTAX_POOL_ACTIVE_SWEEP_BYTES, SYNTAX_POOL_MAX_BYTES,
    SYNTAX_POOL_MAX_SESSIONS, any_pending_docs, compact_syntax_pool, register_syntax_waker,
    sweep_syntax_pool, syntax_pool_overhead_bytes,
};
pub use notes::{Handoff, LineNotes, LineRange, diff_range};
pub use prepared::{BAND_LINES, LineIds, Prepared, Prior, drop_off_ui, fresh_line_ids};
pub use look::{CodeLook, DiffTints};
pub(crate) use scroll::ScrollMetrics;
pub use scroll::{scroll_bar, scroll_gutter};
pub use spans::layer_spans;
pub(crate) use tabs::expand_tabs_color_cow;
pub use tabs::{expand_tabs, expand_tabs_color, visual_columns};

/// Desktop's code row: Pierre's line at session-ui's `--diffs-line-height: 24px`
/// (`session-ui/src/pierre/index.ts:325`), in its 13 px mono (`--font-size-small`, `:324`).
pub const LINE_H: f32 = 24.0;
pub const HEADER_H: f32 = 33.0;
/// Desktop's fold separator row (session-ui `[data-separator] { height: 24px }`).
pub const GAP_H: f32 = 24.0;
pub const NOTE_H: f32 = 36.0;
/// A changed line's bar, over the left edge of its number cell (session-ui's
/// `[data-indicators='bars'] [data-column-number]::before { width: 2px }`, `index.ts:119-122`).
pub const BAR_W: f32 = 2.0;
/// Pierre's tab stops (`--diffs-tab-size: 2`, `index.ts:326`).
pub const TAB: u32 = 2;
/// Width of the fade where long lines run under the no-wrap viewers' edges.
pub const EDGE_FADE: f32 = 24.0;
pub const CHUNK_LINES: u32 = 128;
/// Maximum cached 128-line highlight chunks per `CodeDocState` / `DiffDocState` (16,384 lines,
/// ~5 MiB worst case; -75% vs prior 512 chunks = 65,536 lines / ~20 MiB per open viewer, while
/// avoiding re-lex thrash on ~10k-line wrapped narrow Changes files and multi-file split diffs).
pub(crate) const MAX_HIGHLIGHT_CHUNKS: usize = 128;
/// Radius (in chunks) retained around the requested chunk when trimming an over-budget chunk map.
pub(crate) const KEEP_CHUNK_RADIUS: u32 = 8;

/// Shrinks `v` once finished building if its slack exceeds 25% of `len` (above `min_slack`).
pub(crate) fn shrink_vec_slack<T>(v: &mut Vec<T>, min_slack: usize) {
    let slack = v.capacity().saturating_sub(v.len());
    if slack >= min_slack && slack > v.len() / 4 {
        v.shrink_to_fit();
    }
}

/// Releases excess hash-table bucket capacity once a map shrinks well below its allocation.
pub(crate) fn shrink_map_slack<K: Eq + Hash, V>(m: &mut HashMap<K, V>, floor: usize) {
    if m.capacity() > m.len().saturating_mul(2).saturating_add(floor) {
        m.shrink_to(m.len().max(floor));
    }
}

/// Clears `m` and releases its bucket table when it grew past `floor`.
pub(crate) fn clear_shrink_map<K: Eq + Hash, V>(m: &mut HashMap<K, V>, floor: usize) {
    m.clear();
    if m.capacity() > floor {
        m.shrink_to(floor);
    }
}

/// Inserts a highlight chunk while keeping `cache` within [`MAX_HIGHLIGHT_CHUNKS`], retaining
/// chunks that satisfy `keep` (the viewport neighborhood) instead of wiping the whole cache.
pub(crate) fn insert_chunk<K: Eq + Hash>(
    cache: &mut ChunkMap<K>,
    key: K,
    built: std::sync::Arc<HighlightChunk>,
    keep: impl Fn(&K) -> bool,
) {
    if cache.len() >= MAX_HIGHLIGHT_CHUNKS {
        cache.retain(|k, _| keep(k));
        shrink_map_slack(cache, 16);
    }
    cache.insert(key, built);
}

/// Keybind matcher for the two host shortcuts code and diff views listen for:
/// Find (`⌘F` / `Ctrl+F`) and Copy selection (`⌘C` / `Ctrl+C`).
pub trait KeyMatch {
    fn is_find(&self, ev: &KeyEvent, tx: &Tx) -> bool;
    fn is_copy_selection(&self, ev: &KeyEvent, tx: &Tx) -> bool;
}

/// Default platform keybindings: `mod+f` for Find and `mod+c` for Copy selection.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultKeys;

impl KeyMatch for DefaultKeys {
    fn is_find(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        static FIND: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+f"));
        FIND.matches_tx(ev, tx)
    }

    fn is_copy_selection(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        static COPY: LazyLock<Keybind> = LazyLock::new(|| {
            Keybind::new("mod+c")
                .on(KeyPlatform::Windows, "mod+c, ctrl+insert")
                .on(KeyPlatform::Linux, "mod+c, ctrl+insert")
        });
        COPY.matches_tx(ev, tx)
    }
}

/// Optional instrumentation hooks called when a [`CodeViewer`] builds its view and rows.
#[derive(Clone, Copy)]
pub struct TraceHooks {
    pub on: fn() -> bool,
    pub view: fn(),
    pub row: fn(&str, u32),
}

/// The language Desktop's diffs and file views colour `path` as (Pierre's file-name map), when
/// Highlights has a lexer for it.
pub fn lang_for_path(path: &str) -> Option<&'static str> {
    rune_kit::syntax::lang_for_path(path)
}

/// Split source lines (`1`-based) with lazy 128-line `rune_kit::syntax` highlight chunks.
#[derive(Clone, Debug, Default)]
pub struct SourceLines {
    // Shared, not copied, with the worker that folds them for Find (`file::state::Slab`).
    text: std::sync::Arc<str>,
    /// Byte start offset of each 1-based line inside `text`; line ends are derived from the next
    /// start (or `text.len()`) with trailing `\n` / `\r\n` stripped on lookup (`4 B/line`).
    starts: std::sync::Arc<[u32]>,
    columns: u32,
    wide_columns: u32,
}

impl SourceLines {
    pub fn new(src: &str) -> Self {
        Self::from_arc(std::sync::Arc::from(src))
    }

    /// `new` for text read on a worker, packed into a single-allocation `Arc<str>`.
    pub fn from_string(src: String) -> Self {
        Self::from_arc(std::sync::Arc::from(src))
    }

    fn from_arc(text: std::sync::Arc<str>) -> Self {
        debug_assert!(text.len() <= u32::MAX as usize, "SourceLines text exceeds u32 byte index");
        let mut starts = Vec::new();
        let (mut max_cols, mut max_wide) = (0u32, 0u32);
        let mut start = 0usize;
        for (i, _) in text.match_indices('\n') {
            let Ok(start_u32) = u32::try_from(start) else { break };
            let end = if text[..i].ends_with('\r') { i - 1 } else { i };
            let (cols, wide) = tabs::visual_and_wide_columns(&text[start..end]);
            max_cols = max_cols.max(cols);
            max_wide = max_wide.max(wide);
            starts.push(start_u32);
            start = i + 1;
        }
        if start < text.len()
            && let Ok(start_u32) = u32::try_from(start)
        {
            let end = if text.ends_with('\r') { text.len() - 1 } else { text.len() };
            let (cols, wide) = tabs::visual_and_wide_columns(&text[start..end]);
            max_cols = max_cols.max(cols);
            max_wide = max_wide.max(wide);
            starts.push(start_u32);
        }
        Self {
            text,
            starts: starts.into(),
            columns: max_cols,
            wide_columns: max_wide,
        }
    }

    pub fn len(&self) -> u32 {
        self.starts.len() as u32
    }

    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    pub fn columns(&self) -> u32 {
        self.columns
    }

    /// Conservative max visual column count across all lines, counting each non-ASCII scalar
    /// value as 2 monospace cells while matching [`Self::columns`] tab expansion.
    pub fn wide_columns(&self) -> u32 {
        self.wide_columns
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Approximate heap bytes owned by the source text and packed `u32` line-start index.
    pub fn estimated_bytes(&self) -> usize {
        self.text
            .len()
            .saturating_add(self.starts.len().saturating_mul(std::mem::size_of::<u32>()))
    }

    pub(crate) fn text_arc(&self) -> std::sync::Arc<str> {
        std::sync::Arc::clone(&self.text)
    }

    /// 1-based line slice without its trailing newline.
    pub fn line(&self, n: u32) -> Option<&str> {
        let idx = (n as usize).checked_sub(1)?;
        let a = *self.starts.get(idx)? as usize;
        let b = self.starts.get(idx + 1).map_or(self.text.len(), |&next| next as usize);
        let raw = &self.text[a..b];
        let raw = raw.strip_suffix('\n').unwrap_or(raw);
        Some(raw.strip_suffix('\r').unwrap_or(raw))
    }
}

pub type ChunkMap<K> = HashMap<K, std::sync::Arc<HighlightChunk>>;

/// The rows' laid-out heights by row key, as their layouts report them: what a drag down the
/// line numbers walks, since a wrapped line or one with comments under it is taller than its
/// estimate.
#[derive(Debug, Default)]
pub struct RowHeights(std::cell::RefCell<HashMap<String, f32>>);

impl RowHeights {
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }

    /// Approximate heap bytes retained by sparse laid-out row height overrides.
    pub fn estimated_bytes(&self) -> usize {
        let Ok(map) = self.0.try_borrow() else {
            return 0;
        };
        let table = map
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, f32)>() + 1);
        map.keys()
            .fold(table, |acc, k| acc.saturating_add(k.capacity()))
    }

    pub fn get(&self, key: &str) -> Option<f32> {
        self.0.borrow().get(key).copied()
    }

    /// Records row `key`'s height sparsely: rows matching the default [`LINE_H`] are omitted (or
    /// removed when reverting to default), preserving all wrapped and annotated row heights without
    /// allocating entries for plain single-line rows.
    pub fn record(&self, key: &str, h: f32) -> bool {
        let mut map = self.0.borrow_mut();
        if (h - LINE_H).abs() < 0.25 {
            let changed = map.remove(key).is_some_and(|old| (old - h).abs() >= 0.25);
            if changed {
                shrink_map_slack(&mut map, 64);
            }
            return changed;
        }
        match map.get_mut(key) {
            Some(old) => {
                let changed = (*old - h).abs() >= 0.25;
                *old = h;
                changed
            }
            None => {
                map.insert(key.to_owned(), h);
                false
            }
        }
    }

    pub fn clear(&self) {
        clear_shrink_map(&mut self.0.borrow_mut(), 64);
    }

    /// Keeps laid-out heights for `cl1..=cl{prefix}` across an edit below `prefix`.
    pub fn retain_prefix(&self, prefix: u32) {
        let mut map = self.0.borrow_mut();
        map.retain(|k, _| {
            k.strip_prefix("cl")
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|n| n <= prefix)
        });
        shrink_map_slack(&mut map, 64);
    }
}

/// Sparse laid-out row heights for [`CodeDocState`], keyed directly by 1-based line number so
/// recording, line-number drag lookups, and prefix retention across edits allocate zero `"cl{n}"`
/// `String`s.
#[derive(Debug, Default)]
pub struct LineHeights(std::cell::RefCell<HashMap<u32, f32>>);

impl LineHeights {
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }

    /// Approximate heap bytes retained by sparse laid-out line height overrides.
    pub fn estimated_bytes(&self) -> usize {
        let Ok(map) = self.0.try_borrow() else {
            return 0;
        };
        map.capacity()
            .saturating_mul(std::mem::size_of::<(u32, f32)>() + 1)
    }

    pub fn get(&self, line: u32) -> Option<f32> {
        self.0.borrow().get(&line).copied()
    }

    /// Records `line`'s height sparsely: rows matching the default [`LINE_H`] are omitted (or
    /// removed when reverting to default), preserving all wrapped and annotated row heights
    /// without allocating entries for plain single-line rows.
    pub fn record(&self, line: u32, h: f32) -> bool {
        let mut map = self.0.borrow_mut();
        if (h - LINE_H).abs() < 0.25 {
            let changed = map.remove(&line).is_some_and(|old| (old - h).abs() >= 0.25);
            if changed {
                shrink_map_slack(&mut map, 64);
            }
            return changed;
        }
        match map.get_mut(&line) {
            Some(old) => {
                let changed = (*old - h).abs() >= 0.25;
                *old = h;
                changed
            }
            None => {
                map.insert(line, h);
                false
            }
        }
    }

    /// Removes any stale height override for `line` when its row is guaranteed to be [`LINE_H`].
    #[inline]
    pub fn remove(&self, line: u32) {
        if self.0.borrow().is_empty() {
            return;
        }
        let mut map = self.0.borrow_mut();
        if map.remove(&line).is_some() {
            shrink_map_slack(&mut map, 64);
        }
    }

    pub fn clear(&self) {
        clear_shrink_map(&mut self.0.borrow_mut(), 64);
    }

    /// Keeps laid-out heights for lines `1..=prefix` across an edit below `prefix`.
    pub fn retain_prefix(&self, prefix: u32) {
        let mut map = self.0.borrow_mut();
        map.retain(|&n, _| n <= prefix);
        shrink_map_slack(&mut map, 64);
    }
}

/// Reports a row's height to `record` (`RowHeights::record` / `LineHeights::record`), running no view unless a height
/// changed (so scrolling, which moves every row and mounts new ones, costs no commit).
pub fn report_height<S: 'static>(row: rune::El, record: impl Fn(&mut S, f32) -> bool + 'static) -> rune::El {
    row.on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
        if !record(s, r[3]) {
            tx.live_only();
        }
    })
}
