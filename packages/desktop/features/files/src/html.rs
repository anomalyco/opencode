//! A static, inert HTML preview — not a browser tab. Only decoded text runs and bounded
//! layout structures reach Rune. The document has no script execution, network, filesystem,
//! CSS cascade or app bridge: stylesheets, scripts, embedded media and form controls are
//! skipped so agent-generated HTML reports remain readable inline even when the browser pane
//! is unavailable. Find consumes the exact painted runs in reading order (including table
//! cells). All targets parse via `dom_lite` so builds omit `scraper`, `html5ever`,
//! `selectors`, `cssparser`, and `phf`.

mod dom_lite;
mod entities;
mod parse;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod split_bridge;
mod style;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_search::{SlabFind, SlabMatch};
use opencode_ui::palette::Pal;
use rune::{Color, El, GrowthSpec, ScrollSpec, Span, TextHighlight, TextStyle, Tx, col, el, row, text};
use rune_kit::ScrollBar;

use super::label_find::LabelDoc;
use crate::markdown::ReadWidth;

const MIN_VIRTUAL_ITEMS: usize = 24;
const ITEM_EST_H: f32 = 36.0;

static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);

struct PageBody {
    /// Monotonic document id avoiding allocator-address ABA across reparsed previews.
    id: u64,
    runs: Box<[Run]>,
    marks: Box<[SpanMark]>,
    items: Box<[Item]>,
    run_item: Box<[u32]>,
    slab: SlabFind,
}

/// Parsed static HTML preview. On `wasm32`, `PageBody` sits behind `Box<dyn Any + Send + Sync>`
/// so its layout and `drop_in_place` glue stay inside the lazy `workspace_html` chunk.
#[cfg(not(target_arch = "wasm32"))]
pub struct Page { body: PageBody }
#[cfg(target_arch = "wasm32")]
pub struct Page { runs_len: usize, items_len: usize, pose_certified: bool, inner: Box<dyn std::any::Any + Send + Sync> }

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(not(target_arch = "wasm32"))]
        let (runs, items) = (self.body.runs.len(), self.body.items.len());
        #[cfg(target_arch = "wasm32")]
        let (runs, items) = (self.runs_len, self.items_len);
        f.debug_struct("HtmlPage").field("runs", &runs).field("items", &items).finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunKind {
    Normal,
    Muted,
    Quote { depth: u8 },
    CodeBlock,
    TableCell,
}

const MARK_BOLD: u8 = 1 << 0;
const MARK_ITALIC: u8 = 1 << 1;
const MARK_MONO: u8 = 1 << 2;
const MARK_LINK: u8 = 1 << 3;
const MARK_UNDERLINE: u8 = 1 << 4;
const MARK_HIGHLIGHT: u8 = 1 << 5;

/// Compact `12 B` inline formatting span (`start..end` byte offsets in a [`Run`]'s `words`,
/// with all six visual style flags packed into one `u8`).
#[derive(Clone, Copy, Debug)]
struct SpanMark {
    start: u32,
    end: u32,
    flags: u8,
}

impl SpanMark {
    pub(super) fn from_inline(start: u32, end: u32, i: style::Inline) -> Self {
        let mut flags = 0u8;
        if i.bold() {
            flags |= MARK_BOLD;
        }
        if i.italic() {
            flags |= MARK_ITALIC;
        }
        if i.mono() {
            flags |= MARK_MONO;
        }
        if i.is_link() {
            flags |= MARK_LINK;
        }
        if i.underline() {
            flags |= MARK_UNDERLINE;
        }
        if i.mark() {
            flags |= MARK_HIGHLIGHT;
        }
        Self { start, end, flags }
    }

    #[inline]
    const fn has(self, bit: u8) -> bool {
        (self.flags & bit) != 0
    }
}

struct Run {
    words: Box<str>,
    mark_start: u32,
    mark_len: u32,
    top: f32,
    font: TextStyle,
    indent: f32,
    kind: RunKind,
}

struct TableCell {
    run: Option<usize>,
    span: usize,
    header: bool,
}

struct TableRow {
    header: bool,
    cells: Box<[TableCell]>,
}

enum Item {
    Run(usize),
    Rule {
        top: f32,
        indent: f32,
    },
    Table {
        id: usize,
        top: f32,
        indent: f32,
        col_weights: Box<[f32]>,
        rows: Box<[TableRow]>,
    },
}

impl super::SessionFiles {
    /// Whether `path` has a parsed HTML preview waiting in this session (even while source mode
    /// is showing), for host-provided inline browser previews.
    pub fn has_html_document(&self, path: &str) -> bool {
        self.html.contains_key(path)
    }

    /// Whether any HTML preview is parsed in this session.
    pub fn has_any_html_document(&self) -> bool {
        !self.html.is_empty()
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use split_bridge::{is_loaded, on_open_preview, parse_if_loaded, retry_if_failed};

pub(crate) fn is_html_path(path: &str) -> bool {
    std::path::Path::new(path).extension().and_then(std::ffi::OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
}

#[inline]
pub(crate) fn is_deferrable(path: &str, source: &str) -> bool {
    is_html_path(path) && source.len() <= super::markdown::RENDER_LIMIT
}

/// Inserts a parsed HTML preview when resident, or records `EvictedPreview::Html` on `wasm32`
/// without fetching `workspace_html` while an unopened fixture HTML file is indexed.
pub(crate) fn cache_or_defer_preview(
    html: &mut std::collections::HashMap<String, Arc<Page>>,
    evicted: &mut std::collections::HashMap<String, crate::cache_budget::EvictedPreview>,
    path: &str,
    text: &str,
) {
    if !is_deferrable(path, text) { return; }
    #[cfg(not(target_arch = "wasm32"))]
    { let _evicted = evicted; if let Some(p) = Page::parse_impl(text) { html.insert(path.to_owned(), p); } }
    #[cfg(target_arch = "wasm32")]
    if let Some(p) = split_bridge::parse_loaded(text) { html.insert(path.to_owned(), p); }
    else if !split_bridge::is_loaded() { evicted.insert(path.to_owned(), crate::cache_budget::EvictedPreview::Html); }
}

impl PageBody {
    #[inline]
    fn run_marks(&self, run: &Run) -> &[SpanMark] {
        let start = run.mark_start as usize;
        self.marks.get(start..start.saturating_add(run.mark_len as usize)).unwrap_or(&[])
    }

    fn is_pose_scroll_certified(&self) -> bool {
        !self.runs.is_empty() && !self.items.is_empty() && !self.items.iter().any(|it| matches!(it, Item::Table { .. }))
    }
}

impl Page {
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn from_body(body: PageBody) -> Arc<Self> { Arc::new(Self { body }) }
    #[cfg(target_arch = "wasm32")]
    fn from_body(body: PageBody) -> Arc<Self> {
        let (runs_len, items_len, pose_certified) = (body.runs.len(), body.items.len(), body.is_pose_scroll_certified());
        Arc::new(Self { runs_len, items_len, pose_certified, inner: Box::new(body) })
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn body(&self) -> Option<&PageBody> { Some(&self.body) }
    #[cfg(target_arch = "wasm32")]
    #[inline]
    fn body(&self) -> Option<&PageBody> { self.inner.downcast_ref::<PageBody>() }

    pub(crate) fn parse(path: &str, source: &str) -> Option<Arc<Self>> {
        #[cfg(not(target_arch = "wasm32"))]
        { is_deferrable(path, source).then(|| Self::parse_impl(source)).flatten() }
        #[cfg(target_arch = "wasm32")]
        { split_bridge::parse(path, source) }
    }

    pub(super) fn parse_impl(source: &str) -> Option<Arc<Self>> {
        let (runs, marks, items) = parse::parse_document(source)?;
        if runs.is_empty() {
            return None;
        }
        let mut run_item = vec![0u32; runs.len()];
        for (item_idx, item) in items.iter().enumerate() {
            let item_idx_u32 = u32::try_from(item_idx).ok()?;
            match item {
                Item::Run(n) => {
                    if let Some(slot) = run_item.get_mut(*n) { *slot = item_idx_u32; }
                }
                Item::Table { rows, .. } => {
                    for r in rows.iter() {
                        for cell in r.cells.iter() {
                            if let Some(n) = cell.run && let Some(slot) = run_item.get_mut(n) {
                                *slot = item_idx_u32;
                            }
                        }
                    }
                }
                Item::Rule { .. } => {}
            }
        }
        let mut slab = SlabFind::default();
        for run in runs.iter() {
            slab.push(&run.words);
        }
        Some(Self::from_body(PageBody {
            id: NEXT_PAGE_ID.fetch_add(1, Ordering::Relaxed),
            runs, marks, items, run_item: run_item.into_boxed_slice(), slab,
        }))
    }

    /// Returns `true` when this parsed static HTML preview belongs to the certified Phase 1
    /// `PoseOnly` vertical scroll subset: non-empty plain runs/rules with zero `<table>` items
    /// (excluding both rounded-clip tables and `> 4`-column nested horizontal `scroll_x` tables;
    /// `<script>`, `<img>`, `<svg>`, `<video>`, `<iframe>`, and `<form>` controls are already
    /// stripped at parse time by `style::is_skipped_tag`).
    pub fn is_pose_scroll_certified(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        { self.body.is_pose_scroll_certified() }
        #[cfg(target_arch = "wasm32")]
        { self.pose_certified }
    }

    /// Approximate heap bytes owned by this parsed HTML preview and its Find slab.
    pub(crate) fn estimated_bytes(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        { self.estimated_bytes_impl() }
        #[cfg(target_arch = "wasm32")]
        { split_bridge::estimated_bytes(self) }
    }

    pub(super) fn estimated_bytes_impl(&self) -> usize {
        let Some(body) = self.body() else { return 0 };
        let runs_bytes = body.runs.iter().fold(0usize, |acc, r| acc.saturating_add(r.words.len()));
        let items_bytes = body.items.iter().fold(0usize, |acc, it| {
            let entry = match it {
                Item::Table { col_weights, rows, .. } => {
                    let cell_bytes = rows.iter().fold(0usize, |c_acc, r| {
                        c_acc.saturating_add(r.cells.len().saturating_mul(std::mem::size_of::<TableCell>()))
                    });
                    col_weights.len().saturating_mul(std::mem::size_of::<f32>())
                        .saturating_add(rows.len().saturating_mul(std::mem::size_of::<TableRow>()))
                        .saturating_add(cell_bytes)
                }
                Item::Run(_) | Item::Rule { .. } => 0,
            };
            acc.saturating_add(entry)
        });
        body.runs.len().saturating_mul(std::mem::size_of::<Run>())
            .saturating_add(body.marks.len().saturating_mul(std::mem::size_of::<SpanMark>()))
            .saturating_add(body.items.len().saturating_mul(std::mem::size_of::<Item>()))
            .saturating_add(body.run_item.len().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(runs_bytes)
            .saturating_add(items_bytes)
            .saturating_add(body.slab.estimated_bytes())
    }

    pub(super) fn scan_impl(&self, query: &str) -> Vec<SlabMatch> {
        let Some(body) = self.body() else { return Vec::new() };
        let mut hits = Vec::new();
        body.slab.find(query, |hit| hits.push(hit));
        hits
    }

    pub(super) fn reveal_hit_impl(&self, sid: &str, path: &str, hit: &SlabMatch, tx: &mut Tx) {
        let Some(body) = self.body() else { return };
        let sc = scope(sid, path);
        if body.items.len() >= MIN_VIRTUAL_ITEMS && let Some(&item_idx) = body.run_item.get(hit.row) {
            let target = [item_key(item_idx as usize).as_str(), "/", key(hit.row).as_str()].concat();
            tx.scroll_center_in_instant(sc, target);
            return;
        }
        tx.scroll_center_in_instant(sc, key(hit.row));
    }
}

fn scope(sid: &str, path: &str) -> String {
    format!("file-html-{sid}-{path}-scroll")
}

fn key(n: usize) -> String {
    format!("html-run-{n}")
}

fn item_key(n: usize) -> String {
    format!("html-item-{n}")
}

impl LabelDoc for Page {
    type Key = usize;
    fn scan(&self, query: &str) -> Vec<SlabMatch> {
        #[cfg(not(target_arch = "wasm32"))]
        { self.scan_impl(query) }
        #[cfg(target_arch = "wasm32")]
        { split_bridge::scan(self, query) }
    }
    fn index(&self, n: usize) -> Option<usize> {
        #[cfg(not(target_arch = "wasm32"))]
        let len = self.body.runs.len();
        #[cfg(target_arch = "wasm32")]
        let len = self.runs_len;
        (n < len).then_some(n)
    }
    fn reveal_hit(&self, sid: &str, path: &str, hit: &SlabMatch, tx: &mut Tx) {
        #[cfg(not(target_arch = "wasm32"))]
        { self.reveal_hit_impl(sid, path, hit, tx); }
        #[cfg(target_arch = "wasm32")]
        { split_bridge::reveal_hit(self, sid, path, hit, tx); }
    }
}

fn resolve_spans(marks: &[SpanMark], p: &Pal, code_block: bool) -> Vec<Span> {
    marks
        .iter()
        .map(|m| {
            let mut span = Span::new(m.start as usize, m.end as usize);
            if m.has(MARK_BOLD) {
                span = span.bold();
            }
            if m.has(MARK_ITALIC) {
                span = span.italic();
            }
            if m.has(MARK_MONO) && !code_block {
                span = span.mono().bg(p.inline_code_bg, 3.0);
            }
            if m.has(MARK_LINK) {
                span = span.color(p.accent).underline(p.accent);
            } else if m.has(MARK_UNDERLINE) {
                span = span.underline(p.text);
            }
            if m.has(MARK_HIGHLIGHT) {
                span = span.bg(p.search_bg, 2.0);
            }
            span
        })
        .collect()
}

type HtmlMarks<'a> = &'a dyn Fn(&Arc<Page>, usize) -> Vec<TextHighlight>;

fn paint_run(p: &Pal, doc: &Arc<Page>, body: &PageBody, n: usize, marks: HtmlMarks<'_>) -> El {
    let run = &body.runs[n];
    let code_block = run.kind == RunKind::CodeBlock;
    let ink = match run.kind {
        RunKind::Muted | RunKind::Quote { .. } => p.muted,
        RunKind::Normal | RunKind::CodeBlock | RunKind::TableCell => p.text,
    };
    let words: &str = &run.words;
    let mut key_buf = [0u8; 32];
    let run_key = opencode_ui::virtual_key::format_index_key(b"html-run-", n, &mut key_buf);
    text(words)
        .key(run_key)
        .w_full()
        .font(run.font)
        .color(ink)
        .spans(resolve_spans(body.run_marks(run), p, code_block))
        .wrap()
        .wrap_anywhere()
        .selectable(true)
        .text_highlights(marks(doc, n))
}

fn paint_item(p: &Pal, doc: &Arc<Page>, body: &PageBody, item: &Item, marks: HtmlMarks<'_>) -> El {
    match item {
        Item::Run(n) => {
            let run = &body.runs[*n];
            let content = paint_run(p, doc, body, *n, marks);
            match run.kind {
                RunKind::CodeBlock => el().w_full().mt(run.top).pl(run.indent).child(
                    el().w_full()
                        .radius(6.0)
                        .fill(p.layer1)
                        .border(0.5, p.border_muted)
                        .px(12.0)
                        .py(10.0)
                        .child(content),
                ),
                RunKind::Quote { depth } => {
                    let quote_pad = f32::from(depth.saturating_sub(1)) * 12.0;
                    row()
                        .w_full()
                        .mt(run.top)
                        .pl(run.indent + quote_pad)
                        .gap(10.0)
                        .child(el().w(3.0).radius(1.5).fill(p.border))
                        .child(el().grow(1.0).min_w(0.0).child(content))
                }
                RunKind::Normal | RunKind::Muted | RunKind::TableCell => {
                    if run.indent > 0.0 {
                        el().w_full().mt(run.top).pl(run.indent).child(content)
                    } else {
                        content.mt(run.top)
                    }
                }
            }
        }
        Item::Rule { top, indent } => el()
            .w_full()
            .mt(*top)
            .pl(*indent)
            .child(el().w_full().h(1.0).fill(p.border_muted)),
        Item::Table { id, top, indent, col_weights, rows } => {
            let total_w: f32 = col_weights.iter().sum::<f32>().max(1.0);
            let col_count = col_weights.len();
            let mut grid = col()
                .role("table")
                .w_full()
                .radius(6.0)
                .border(0.5, p.border_muted)
                .clip_rounded(6.0);
            if col_count > 4 {
                grid = grid.min_w((col_count as f32 * 100.0).min(1400.0));
            }
            for (r_idx, r) in rows.iter().enumerate() {
                if r_idx > 0 {
                    grid = grid.child(el().w_full().h(0.5).fill(p.border_muted));
                }
                let mut line = row()
                    .role("row")
                    .w_full()
                    .fill(if r.header { p.layer1 } else { Color::TRANSPARENT });
                let mut c_idx = 0usize;
                for cell in r.cells.iter() {
                    let end = (c_idx + cell.span).min(col_count);
                    let weight: f32 = col_weights[c_idx..end].iter().sum::<f32>().max(1.0);
                    let mut box_el = col()
                        .role(if cell.header { "columnheader" } else { "cell" })
                        .w_frac(weight / total_w)
                        .shrink()
                        .min_w(0.0)
                        .px(10.0)
                        .py(7.0);
                    if let Some(run_idx) = cell.run {
                        box_el = box_el.child(paint_run(p, doc, body, run_idx, marks));
                    }
                    line = line.child(box_el);
                    c_idx = end;
                }
                if c_idx < col_count {
                    let rem: f32 = col_weights[c_idx..].iter().sum::<f32>().max(1.0);
                    line = line.child(el().w_frac(rem / total_w).shrink().min_w(0.0));
                }
                grid = grid.child(line);
            }
            let wrapped = if col_count > 4 {
                let mut key_buf = [0u8; 32];
                let table_key = opencode_ui::virtual_key::format_index_key(
                    b"html-table-",
                    *id,
                    &mut key_buf,
                );
                el().key(table_key).w_full().scroll_x().child(grid)
            } else {
                grid
            };
            el().w_full().mt(*top).pl(*indent).child(wrapped)
        }
    }
}

#[inline]
fn color_bits(c: Color) -> [u32; 4] {
    [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
}

fn hash_highlights(highlights: &[TextHighlight], h: &mut impl Hasher) {
    highlights.len().hash(h);
    for hl in highlights {
        (
            hl.start,
            hl.end,
            hl.key.as_deref(),
            color_bits(hl.bg),
            hl.fg.map(color_bits),
            hl.ring.map(|(c, w)| (color_bits(c), w.to_bits())),
            hl.pad.to_bits(),
        )
            .hash(h);
    }
}

fn item_find_hash(
    doc: &Arc<Page>,
    item: &Item,
    marks: HtmlMarks<'_>,
) -> u64 {
    match item {
        Item::Rule { .. } => 0,
        Item::Run(run_idx) => {
            let highlights = marks(doc, *run_idx);
            if highlights.is_empty() {
                return 0;
            }
            let mut h = DefaultHasher::new();
            hash_highlights(&highlights, &mut h);
            h.finish()
        }
        Item::Table { rows, .. } => {
            let mut h: Option<DefaultHasher> = None;
            for r in rows.iter() {
                for cell in r.cells.iter() {
                    let Some(run_idx) = cell.run else { continue };
                    let highlights = marks(doc, run_idx);
                    if !highlights.is_empty() {
                        let hasher = h.get_or_insert_with(DefaultHasher::new);
                        run_idx.hash(hasher);
                        hash_highlights(&highlights, hasher);
                    }
                }
            }
            h.map_or(0, |hasher| hasher.finish())
        }
    }
}

fn format_item_memo_key(scope: u64, n: usize, buf: &mut [u8; 64]) -> &str {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut pos = buf.len();
    let mut row = n;
    loop {
        pos -= 1;
        buf[pos] = b'0' + (row % 10) as u8;
        row /= 10;
        if row == 0 {
            break;
        }
    }
    pos -= 1;
    buf[pos] = b'-';
    let mut s = scope;
    loop {
        pos -= 1;
        buf[pos] = HEX[(s & 0xf) as usize];
        s >>= 4;
        if s == 0 {
            break;
        }
    }
    pos -= 7;
    buf[pos..pos + 7].copy_from_slice(b"html-v-");
    std::str::from_utf8(&buf[pos..]).unwrap_or("html-v-0-0")
}

#[inline(never)]
fn prepare_html_doc(path: &str, width: ReadWidth) -> El {
    let mut doc_el = width.cap(
        col()
            .key("html-document")
            .role("document")
            .label(path.to_owned())
            .w_full(),
    );
    if opencode_ui::style::a11y_active() {
        doc_el = doc_el.selection_group(true).caret_browsing(true).tab_index(-1).no_focus_ring();
    }
    doc_el
}

#[inline(never)]
fn html_virtual_stamps(sid: &str, path: &str, p: &Pal) -> (u64, u64) {
    let memo_scope = {
        let mut h = DefaultHasher::new();
        (sid, path).hash(&mut h);
        h.finish()
    };
    let pal_stamp = {
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable),
            opencode_ui::readability::stamp(),
            rune::text::font_epoch(),
            opencode_i18n::locale().id(),
            opencode_i18n::direction() == opencode_i18n::Direction::Rtl,
        )
            .hash(&mut h);
        h.finish()
    };
    (memo_scope, pal_stamp)
}

#[inline(never)]
fn render_virtual_html_item(
    doc_v: &Arc<Page>,
    doc_id: u64,
    pal: &Pal,
    memo_scope: u64,
    pal_stamp: u64,
    n: usize,
    marks: HtmlMarks<'_>,
) -> El {
    let Some(body) = doc_v.body() else { return el() };
    let Some(item) = body.items.get(n) else { return el() };
    let item_find = item_find_hash(doc_v, item, marks);
    let mut key_buf = [0u8; 64];
    let memo_key = format_item_memo_key(memo_scope, n, &mut key_buf);
    rune::memo(memo_key, (doc_id, pal_stamp, item_find, n), || {
        col().w_full().child(paint_item(pal, doc_v, body, item, marks))
    })
}

#[inline(never)]
fn render_eager_html_body(doc_el: El, p: &Pal, doc: &Arc<Page>, page_body: &PageBody, marks: HtmlMarks<'_>) -> El {
    page_body.items.iter().fold(doc_el, |acc, item| acc.child(paint_item(p, doc, page_body, item, marks)))
}

#[inline(never)]
fn wrap_html_view(
    sid: &str,
    path: &str,
    p: &Pal,
    body: El,
    certified: bool,
    has_pose: bool,
) -> El {
    let content = col()
        .w_full()
        .items_center()
        .px(24.0)
        .pt(16.0)
        .pb(40.0)
        .child(body);
    let scroll_key = scope(sid, path);
    if !certified {
        return col()
            .key(scroll_key)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .fill(p.bg_base)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(content)
            .scroll_bar_styled(opencode_ui::scroller::native_bar(p));
    }

    // Certified `PoseOnly` vertical scroll (`R1-W2a` / `C7-3` Phase 1):
    // - Always keep `{scroll_key}-view` and `{scroll_key}-stage` mounted so veto flips (such as
    //   opening or closing Find) never change `{scroll_key}`'s ancestor path or reset its
    //   `ScrollState`, matching `CodeViewer`'s `PoseRoute::Pilot`.
    // - Keep the stationary `bg_base` background on the fixed outer container so scrolling never
    //   translates the viewport background; apply the 10 pt bottom paint corners (matching
    //   `side-panel` / `bottom-panel`) and hard rectangular clip while `has_pose` is active so
    //   `trim_round_mask` clears inherited top rounded clipping on `{scroll_key}-stage`.
    let scroller = col()
        .key(scroll_key.clone())
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(content)
        .scroll_bar_styled(opencode_ui::scroller::native_bar(p));
    let view = col()
        .key(format!("{scroll_key}-view"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.bg_base);
    let view = if has_pose {
        view.corners([0.0, 0.0, 10.0, 10.0]).clip_soft(0.0)
    } else {
        view
    };
    view.child(
        col()
            .key(format!("{scroll_key}-stage"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(scroller),
    )
}

#[cfg_attr(target_arch = "wasm32", allow(clippy::extra_unused_type_parameters))]
pub(crate) fn view<H: 'static>(
    sid: &str, path: &str, p: &Pal, doc: &Arc<Page>, width: ReadWidth, has_pose: bool,
    marks: impl Fn(&Arc<Page>, usize) -> Vec<TextHighlight> + 'static,
) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    { view_impl::<H>(sid, path, p, doc, width, has_pose, marks) }
    #[cfg(target_arch = "wasm32")]
    { split_bridge::view(split_bridge::ViewCall { sid, path, p, doc, width, has_pose, marks: Box::new(marks) }) }
}

pub(super) fn view_impl<H: 'static>(
    sid: &str, path: &str, p: &Pal, doc: &Arc<Page>, width: ReadWidth, has_pose: bool,
    marks: impl Fn(&Arc<Page>, usize) -> Vec<TextHighlight> + 'static,
) -> El {
    let Some(page_body) = doc.body() else { return el() };
    let certified = page_body.is_pose_scroll_certified();
    let has_pose = has_pose && certified;
    let doc_el = prepare_html_doc(path, width);
    let body = if !has_pose && page_body.items.len() >= MIN_VIRTUAL_ITEMS {
        let (doc_v, doc_id, pal) = (Arc::clone(doc), page_body.id, *p);
        let (memo_scope, pal_stamp) = html_virtual_stamps(sid, path, p);
        doc_el
            .selection_group(true)
            .growth(GrowthSpec::default())
            .virtual_rows_key_with(
                page_body.items.len(),
                ITEM_EST_H,
                |_: &H, n, emit| opencode_ui::virtual_key::emit_index_key("html-item-", n, emit),
                move |_: &H, n| render_virtual_html_item(&doc_v, doc_id, &pal, memo_scope, pal_stamp, n, &marks),
            )
            .virtual_overscan(0.5, 0.25)
            .virtual_rows_version(doc_id)
    } else {
        render_eager_html_body(doc_el, p, doc, page_body, &marks)
    };
    wrap_html_view(sid, path, p, body, certified, has_pose)
}
