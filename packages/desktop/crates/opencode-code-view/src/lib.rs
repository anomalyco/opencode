//! Shared virtualized code & diff rendering primitives for the Review panel, inline tool-step
//! diffs, and the Files / `⌘P` viewer.
//!
//! Uses incremental `rune_kit::syntax::{SyntaxSession, SyntaxSessionPool}` in 128-line chunks so
//! 50,000-line diffs and source files stay smooth at 120 Hz with whole-file multiline state,
//! `.truncate_fade()` on clipped paths (never `"…"`), and `Anim::INSTANT` on hovers.

#![forbid(unsafe_code)]

pub mod data;
pub mod diff;
pub mod file;
pub mod find_bar;
pub mod highlight;
pub mod notes;
pub mod prepared;
mod tabs;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::LazyLock;

use rune::{Color, KeyEvent, Keybind, Span, TextStyle, Tx};
use rune_kit::syntax::{Paint, Syntax, SyntaxTheme};
use opencode_ui::palette::{Pal, kit};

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
    SYNTAX_POOL_MAX_SESSIONS, any_pending_docs, register_syntax_waker, sweep_syntax_pool,
    syntax_pool_overhead_bytes,
};
pub use notes::{Handoff, LineNotes, LineRange, diff_range};
pub use prepared::{BAND_LINES, Prepared, Prior, band_keys, drop_off_ui, ensure_band_keys, fresh_line_ids};
pub use tabs::{expand_tabs, visual_columns};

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
/// How far in, in mono columns, a line's number starts (`padding-left: 2ch`).
const NUMBER_INSET: f32 = 2.0;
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

/// Shrinks `s` once immutable if its slack exceeds 25% of `len` (and at least `min_slack` bytes).
pub(crate) fn shrink_string_slack(s: &mut String, min_slack: usize) {
    let slack = s.capacity().saturating_sub(s.len());
    if slack >= min_slack && slack > s.len() / 4 {
        s.shrink_to_fit();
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
        static COPY: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("mod+c"));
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

/// Desktop's code views (and the narrow Changes list) scroll in a plain `overflow-y: auto` box
/// (`[data-scrollable]`), so `scrollbar.css` styles their bar: while the rows overflow it takes an 8 px gutter from their
/// width (`::-webkit-scrollbar { width: 8px }`), and its 4 px pill shows only while the pointer
/// is over the box (`:hover::-webkit-scrollbar-thumb`). The end padding the rows leave for it,
/// from the viewport's and the rows' last laid-out heights.
pub fn scroll_gutter(bar: &rune_kit::ScrollBarStyle, viewport: &str, rows: &str) -> f32 {
    let Some(view) = rune::memo::layout_with(viewport, |r| r[3]) else { return 0.0 };
    if rune::memo::layout_with(rows, move |r| r[3] > view + 0.5) == Some(true) {
        bar.strip()
    } else {
        0.0
    }
}

/// Viewport and rows geometry tracked via `El::on_layout_tx` for [`DiffViewer`] and [`CodeViewer`].
///
/// Replaces raw `memo::layout_with` height/width reads so continuous `El::live_width` /
/// `El::live_height` pane drags stay `Tx::live_only()` on every pixel except the exact crossing
/// pixel where vertical scrollbar overflow (`pad_r`) or unwrapped horizontal overflow (`sticky_x`)
/// flips.
#[derive(Clone)]
pub(crate) struct ScrollMetrics {
    view_w: std::cell::Cell<f32>,
    view_h: std::cell::Cell<f32>,
    rows_w: std::cell::Cell<f32>,
    rows_h: std::cell::Cell<f32>,
    content_w: std::cell::Cell<f32>,
    pad_r: std::cell::Cell<f32>,
    built_v_over: std::cell::Cell<bool>,
    built_h_over: std::cell::Cell<bool>,
}

impl Default for ScrollMetrics {
    fn default() -> Self {
        Self {
            view_w: std::cell::Cell::new(0.0),
            view_h: std::cell::Cell::new(0.0),
            rows_w: std::cell::Cell::new(0.0),
            rows_h: std::cell::Cell::new(0.0),
            content_w: std::cell::Cell::new(0.0),
            pad_r: std::cell::Cell::new(0.0),
            built_v_over: std::cell::Cell::new(false),
            built_h_over: std::cell::Cell::new(true),
        }
    }
}

impl ScrollMetrics {
    #[inline]
    pub(crate) fn needs_seed(&self) -> bool {
        self.view_h.get() <= 0.0
    }

    /// One-shot layout read while `view_h <= 0.0` (before `on_layout_tx` has measured the mounted
    /// scroll container, or after a fresh state attaches to an already-mounted key). Registers
    /// zero `memo::layout_with` reads once `view_h > 0.0`.
    #[inline]
    pub(crate) fn seed_from_layout(&self, viewport: &str, rows: &str) {
        if self.view_h.get() > 0.0 {
            return;
        }
        if let Some([_, _, vw, vh]) = rune::memo::layout_with(viewport, |r| r)
            && vh.is_finite()
            && vh > 0.0
        {
            let vw = if vw.is_finite() && vw > 0.0 { vw } else { 0.0 };
            self.view_w.set(vw);
            self.view_h.set(vh);
        }
        if let Some([_, _, rw, rh]) = rune::memo::layout_with(rows, |r| r) {
            if rw.is_finite() && rw > 0.0 {
                self.rows_w.set(rw);
            }
            if rh.is_finite() && rh > 0.0 {
                self.rows_h.set(rh);
            }
        }
    }

    #[inline]
    pub(crate) fn v_overflows(&self) -> bool {
        let vh = self.view_h.get();
        vh > 0.0 && self.rows_h.get() > vh + 0.5
    }

    #[inline]
    pub(crate) fn h_overflows(&self, content_w: f32, pad_r: f32) -> bool {
        let vw = self.view_w.get();
        vw <= 0.0 || content_w > (vw - pad_r).max(0.0) - 0.5 || self.rows_w.get() > vw + 0.5
    }

    #[inline]
    pub(crate) fn begin_build(&self, content_w: f32, pad_r: f32, v_over: bool, h_over: bool) {
        self.content_w.set(content_w);
        self.pad_r.set(pad_r);
        self.built_v_over.set(v_over);
        self.built_h_over.set(h_over);
    }

    /// Updates viewport rect from `scroll`'s `on_layout_tx`; returns `true` only when vertical
    /// overflow or (when `track_h`) horizontal overflow differs from the last built view.
    #[inline]
    pub(crate) fn on_view_layout(&self, w: f32, h: f32, track_h: bool) -> bool {
        let w = if w.is_finite() && w > 0.0 { w } else { 0.0 };
        let h = if h.is_finite() && h > 0.0 { h } else { 0.0 };
        let prev_vw = self.view_w.get();
        self.view_w.set(w);
        self.view_h.set(h);
        // Parent `scroll` reports `on_layout_tx` before child `rows` in pre-order traversal. When
        // shrinking a fitted `w_full()` list, clamp stale `rows_w` to `w.max(content_w)` until
        // `rows`'s own `on_layout_tx` fires in the same frame so shrinking never false-flips.
        let cw = self.content_w.get();
        if w > 0.0 && w < prev_vw && self.rows_w.get() <= prev_vw + 0.5 {
            self.rows_w.set(w.max(cw));
        }
        let v_flip = self.v_overflows() != self.built_v_over.get();
        let h_flip = track_h && self.h_overflows(cw, self.pad_r.get()) != self.built_h_over.get();
        v_flip || h_flip
    }

    /// Updates rows rect from `rows`'s `on_layout_tx`; returns `true` only when vertical overflow
    /// or (when `track_h`) horizontal overflow differs from the last built view.
    #[inline]
    pub(crate) fn on_rows_layout(&self, w: f32, h: f32, track_h: bool) -> bool {
        let w = if w.is_finite() && w > 0.0 { w } else { 0.0 };
        let h = if h.is_finite() && h > 0.0 { h } else { 0.0 };
        self.rows_w.set(w);
        self.rows_h.set(h);
        let v_flip = self.v_overflows() != self.built_v_over.get();
        let h_flip = track_h && self.h_overflows(self.content_w.get(), self.pad_r.get()) != self.built_h_over.get();
        v_flip || h_flip
    }
}

/// The bar [`scroll_gutter`] leaves room for, drawn over the viewport's end edge.
pub fn scroll_bar(p: &Pal) -> rune_kit::ScrollBarStyle {
    rune_kit::ScrollBarStyle::native(p.border_muted, p.q.border_strong).inside()
}

/// A changed line's colours (`session-ui/src/pierre/index.ts:39-65,119-157`).
#[derive(Clone, Copy)]
pub struct DiffTints {
    /// The row and its number cell, laid over the diff's background.
    pub line: Color,
    /// A changed word's fill and text.
    pub word: Color,
    pub word_text: Color,
    pub number: Color,
    pub bar: Color,
}

#[derive(Clone)]
pub struct CodeLook {
    pub dark: bool,
    pub mono: TextStyle,
    pub mono_small: TextStyle,
    pub label: TextStyle,
    pub label_med: TextStyle,
    pub adv: f32,
    pub bg: Color,
    pub header_bg: Color,
    pub text: Color,
    /// Code no token colours (Pierre's `editor.foreground`, the v1 `text-base`): a Markdown or
    /// plain text file's words, and a fold separator's button under the pointer.
    pub plain: Color,
    pub muted: Color,
    pub faint: Color,
    pub border: Color,
    pub border_muted: Color,
    /// An unchanged row under the pointer (Pierre's `lineHoverHighlight: "both"`).
    pub hover: Color,
    pub add: DiffTints,
    pub del: DiffTints,
    pub empty_bg: Color,
    /// A selected row and its number cell, and the number's colour.
    pub selected: Color,
    pub selected_number: Color,
    /// Selected text.
    pub selection: Color,
    pub match_bg: Color,
    pub active_match_bg: Color,
    pub accent: Color,
    pub syntax: SyntaxTheme,
    pub version: u64,
}

fn tint(base: Color, hue: Color, t: f32) -> Color {
    let [a, b] = [base.to_oklab(), hue.to_oklab()];
    Color::from_oklab([0, 1, 2, 3].map(|i| if i == 3 { a[3] } else { a[i] + (b[i] - a[i]) * t }))
}

impl CodeLook {
    pub fn new(p: &Pal) -> Self {
        let k = &kit(p);
        // Desktop draws code on `background-stronger` (session-ui's `--diffs-bg`, `index.ts:33`).
        let bg = p.code_bg;
        let dark = p.dark;
        let d = &p.diff;
        // Pierre's number cell is the computed weight 440 of the page; IBM Plex Mono's Text cut
        // draws every weight below 600 (`app/src/index.css`).
        let mono = TextStyle::new(13.0, 440.0).mono().lh(LINE_H);
        let mono_small = TextStyle::new(11.5, 400.0).mono().lh(16.0);
        let label = TextStyle::new(12.5, 450.0).lh(18.0).tracking(-0.04);
        let label_med = TextStyle::new(12.5, 530.0).lh(18.0).tracking(-0.04);
        let mut h = DefaultHasher::new();
        dark.hash(&mut h);
        for c in [bg, p.text, p.diff_add, p.diff_del, p.info, p.layer1] {
            [c.r, c.g, c.b, c.a].map(f32::to_bits).hash(&mut h);
        }
        (p.theme, p.generation, opencode_i18n::locale().id()).hash(&mut h);
        mono.size.to_bits().hash(&mut h);

        Self {
            dark,
            mono,
            mono_small,
            label,
            label_med,
            adv: 0.6 * mono.size,
            bg,
            header_bg: p.layer1,
            text: p.text,
            plain: p.syntax.parameter,
            muted: p.muted,
            faint: p.faint,
            border: p.border,
            border_muted: p.border_muted,
            hover: d.hover,
            add: DiffTints { line: d.add_row, word: d.add_word, word_text: d.add_word_text, number: d.add_bar, bar: d.add_bar },
            del: DiffTints { line: d.del_row, word: d.del_word, word_text: d.del_word_text, number: d.del_bar, bar: d.del_bar },
            empty_bg: d.empty,
            selected: d.selected,
            selected_number: p.accent,
            // `[data-diff]::selection`: `--timeline-quote-background` (session-ui `pierre/index.ts:76-79`).
            selection: p.timeline_selection,
            match_bg: tint(bg, p.warning, if dark { 0.28 } else { 0.22 }),
            active_match_bg: tint(bg, p.warning, if dark { 0.48 } else { 0.38 }),
            accent: p.info,
            // Desktop colours code with its own theme's `syntax-*` tokens in every theme
            // (`OpenCodeTheme`), the default's included.
            syntax: p.syntax.syntax(SyntaxTheme::from_kit(k), p.diff_add, p.diff_del),
            version: h.finish(),
        }
    }

    /// A line-number cell: Pierre's `[data-column-number]`, 2ch in (`padding-left: 2ch`, room for
    /// the bar), the number right-aligned in at least 3ch (session-ui's
    /// `--diffs-min-number-column-width: 3ch`, `index.ts:331`), then 1ch (`padding-inline: 1ch`).
    pub fn number_w(&self, digits: u32) -> f32 {
        (NUMBER_INSET + digits.max(3) as f32 + 1.0) * self.adv
    }

    /// `highlights` coloured, with `bgs` (word changes, find matches) under them: a Markdown
    /// heading in Desktop's bold mono (its highlight theme's `title`, weight 700). A changed
    /// word (`word`, its fill and text colour) takes that colour over its syntax colour, as
    /// session-ui's `[data-diff-span] { color: … !important }` does (`index.ts:148-157`).
    pub fn spans(
        &self,
        len: usize,
        highlights: &[(Range<usize>, Paint)],
        bgs: &[(Range<usize>, Color)],
        word: Option<(Color, Color)>,
    ) -> Vec<Span> {
        if highlights.is_empty() && bgs.is_empty() {
            return Vec::new();
        }
        if is_ordered_disjoint_in_bounds(len, highlights) && is_ordered_disjoint_in_bounds(len, bgs)
        {
            return sweep_ordered_disjoint(highlights, bgs, |a, b, paint, bg| {
                let color = match word {
                    Some((fill, ink)) if bg == Some(fill) => Some(ink),
                    _ => paint.map(|p| self.syntax.paint(p)),
                };
                let weight = (paint == Some(Paint::Kind(Syntax::Heading))).then_some(700.0);
                Span {
                    color,
                    bg,
                    weight,
                    ..Span::new(a, b)
                }
            });
        }
        let syntax: Vec<(Range<usize>, Color)> = highlights
            .iter()
            .map(|(r, p)| (r.clone(), self.syntax.paint(*p)))
            .collect();
        let mut spans = layer_spans_general(len, &syntax, bgs);
        for (r, _) in highlights
            .iter()
            .filter(|(_, p)| *p == Paint::Kind(Syntax::Heading))
        {
            for sp in spans
                .iter_mut()
                .filter(|sp| r.start <= sp.start as usize && sp.end as usize <= r.end)
            {
                sp.weight = Some(700.0);
            }
        }
        if let Some((fill, ink)) = word {
            for sp in spans.iter_mut().filter(|sp| sp.bg == Some(fill)) {
                sp.color = Some(ink);
            }
        }
        spans
    }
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
    text: std::sync::Arc<String>,
    /// Byte start offset of each 1-based line inside `text`; line ends are derived from the next
    /// start (or `text.len()`) with trailing `\n` / `\r\n` stripped on lookup (`4 B/line`).
    starts: std::sync::Arc<[u32]>,
    columns: u32,
}

impl SourceLines {
    pub fn new(src: &str) -> Self {
        Self::from_string(src.to_owned())
    }

    /// `new` for text read on a worker, kept rather than copied.
    pub fn from_string(mut src: String) -> Self {
        debug_assert!(src.len() <= u32::MAX as usize, "SourceLines text exceeds u32 byte index");
        shrink_string_slack(&mut src, 1024);
        let mut starts = Vec::new();
        let mut max_cols = 0u32;
        let mut start = 0usize;
        for (i, _) in src.match_indices('\n') {
            let Ok(start_u32) = u32::try_from(start) else { break };
            let end = if src[..i].ends_with('\r') { i - 1 } else { i };
            max_cols = max_cols.max(visual_columns(&src[start..end]));
            starts.push(start_u32);
            start = i + 1;
        }
        if start < src.len()
            && let Ok(start_u32) = u32::try_from(start)
        {
            let end = if src.ends_with('\r') { src.len() - 1 } else { src.len() };
            max_cols = max_cols.max(visual_columns(&src[start..end]));
            starts.push(start_u32);
        }
        Self {
            text: std::sync::Arc::new(src),
            starts: starts.into(),
            columns: max_cols,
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

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Approximate heap bytes owned by the source text and packed `u32` line-start index.
    pub fn estimated_bytes(&self) -> usize {
        self.text
            .len()
            .saturating_add(self.starts.len().saturating_mul(std::mem::size_of::<u32>()))
    }

    pub(crate) fn text_arc(&self) -> std::sync::Arc<String> {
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

/// Reports a row's height to `record` (`RowHeights::record`), running no view unless a height
/// changed (so scrolling, which moves every row and mounts new ones, costs no commit).
pub fn report_height<S: 'static>(row: rune::El, record: impl Fn(&mut S, f32) -> bool + 'static) -> rune::El {
    row.on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
        if !record(s, r[3]) {
            tx.live_only();
        }
    })
}

/// Combines syntax foreground colors with background highlights (word diffs or search matches).
pub fn layer_spans(
    len: usize,
    syntax: &[(Range<usize>, Color)],
    bgs: &[(Range<usize>, Color)],
) -> Vec<Span> {
    if syntax.is_empty() && bgs.is_empty() {
        return Vec::new();
    }
    if is_ordered_disjoint_in_bounds(len, syntax) && is_ordered_disjoint_in_bounds(len, bgs) {
        return sweep_ordered_disjoint(syntax, bgs, |a, b, color, bg| Span {
            color,
            bg,
            ..Span::new(a, b)
        });
    }
    layer_spans_general(len, syntax, bgs)
}

#[inline]
fn is_ordered_disjoint_in_bounds<T>(len: usize, items: &[(Range<usize>, T)]) -> bool {
    if u32::try_from(len).is_err() {
        return false;
    }
    let mut prev_end = 0usize;
    for (r, _) in items {
        if r.start < prev_end || r.start >= r.end || r.end > len {
            return false;
        }
        prev_end = r.end;
    }
    true
}

/// Linear merge sweep over two individually nonempty, sorted, non-overlapping, in-bounds streams,
/// retaining every distinct cut boundary without auxiliary endpoint sorting or per-interval scans.
fn sweep_ordered_disjoint<A: Copy>(
    fg_runs: &[(Range<usize>, A)],
    bgs: &[(Range<usize>, Color)],
    mut make_span: impl FnMut(usize, usize, Option<A>, Option<Color>) -> Span,
) -> Vec<Span> {
    if bgs.is_empty() {
        return fg_runs
            .iter()
            .map(|(r, fg)| make_span(r.start, r.end, Some(*fg), None))
            .collect();
    }
    if fg_runs.is_empty() {
        return bgs
            .iter()
            .map(|(r, bg)| make_span(r.start, r.end, None, Some(*bg)))
            .collect();
    }
    let (Some((first_fg, _)), Some((first_bg, _))) = (fg_runs.first(), bgs.first()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(fg_runs.len().saturating_add(bgs.len()));
    let (mut si, mut bi) = (0usize, 0usize);
    let mut pos = first_fg.start.min(first_bg.start);
    while si < fg_runs.len() || bi < bgs.len() {
        let (active_fg, next_fg) = match fg_runs.get(si) {
            Some((r, fg)) if r.start <= pos => (Some(*fg), Some(r.end)),
            Some((r, _)) => (None, Some(r.start)),
            None => (None, None),
        };
        let (active_bg, next_bg) = match bgs.get(bi) {
            Some((r, bg)) if r.start <= pos => (Some(*bg), Some(r.end)),
            Some((r, _)) => (None, Some(r.start)),
            None => (None, None),
        };
        let next_pos = match (next_fg, next_bg) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        if active_fg.is_some() || active_bg.is_some() {
            out.push(make_span(pos, next_pos, active_fg, active_bg));
        }
        pos = next_pos;
        if fg_runs.get(si).is_some_and(|(r, _)| r.end <= pos) {
            si += 1;
        }
        if bgs.get(bi).is_some_and(|(r, _)| r.end <= pos) {
            bi += 1;
        }
    }
    out
}

fn layer_spans_general(
    len: usize,
    syntax: &[(Range<usize>, Color)],
    bgs: &[(Range<usize>, Color)],
) -> Vec<Span> {
    if syntax.is_empty() && bgs.is_empty() {
        return Vec::new();
    }
    let mut cuts: Vec<usize> = syntax
        .iter()
        .flat_map(|(r, _)| [r.start.min(len), r.end.min(len)])
        .chain(
            bgs.iter()
                .flat_map(|(r, _)| [r.start.min(len), r.end.min(len)]),
        )
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::new();
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        let fg = syntax
            .iter()
            .find(|(r, _)| r.start <= a && b <= r.end)
            .map(|(_, c)| *c);
        let bg = bgs
            .iter()
            .rfind(|(r, _)| r.start <= a && b <= r.end)
            .map(|(_, c)| *c);
        if fg.is_some() || bg.is_some() {
            out.push(Span {
                color: fg,
                bg,
                ..Span::new(a, b)
            });
        }
    }
    out
}
