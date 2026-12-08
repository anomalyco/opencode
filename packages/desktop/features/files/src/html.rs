//! A static, inert HTML preview — not a browser tab. Only decoded text runs and bounded
//! layout structures reach Rune. The document has no script execution, network, filesystem,
//! CSS cascade or app bridge: stylesheets, scripts, embedded media and form controls are
//! skipped so agent-generated HTML reports remain readable inline even when the browser pane
//! is unavailable. Find consumes the exact painted runs in reading order (including table
//! cells). The web build compiles this crate too, so its parser (`scraper`) is a dependency
//! of `features/files`.

mod parse;
mod style;

use std::sync::Arc;

use opencode_search::{SlabFind, SlabMatch};
use opencode_ui::palette::Pal;
use rune::{Color, El, ScrollSpec, Span, TextHighlight, TextStyle, Tx, col, el, row, text};
use rune_kit::ScrollBar;

use super::label_find::LabelDoc;

const READ_MAX_W: f32 = 820.0;

pub struct Page {
    runs: Vec<Run>,
    items: Vec<Item>,
    slab: SlabFind,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HtmlPage")
            .field("runs", &self.runs.len())
            .field("items", &self.items.len())
            .finish()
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

#[derive(Clone, Copy, Debug)]
struct SpanMark {
    start: usize,
    end: usize,
    bold: bool,
    italic: bool,
    mono: bool,
    link: bool,
    underline: bool,
    mark: bool,
}

struct Run {
    words: String,
    marks: Vec<SpanMark>,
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
    cells: Vec<TableCell>,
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
        col_weights: Vec<f32>,
        rows: Vec<TableRow>,
    },
}

impl Page {
    pub(crate) fn parse(path: &str, source: &str) -> Option<Arc<Self>> {
        let ext = std::path::Path::new(path).extension()?.to_str()?;
        if !["html", "htm"].iter().any(|s| ext.eq_ignore_ascii_case(s))
            || source.len() > super::markdown::RENDER_LIMIT
        {
            return None;
        }
        let (runs, items) = parse::parse_document(source)?;
        if runs.is_empty() {
            return None;
        }
        let mut slab = SlabFind::default();
        for run in &runs {
            slab.push(&run.words);
        }
        Some(Arc::new(Page { runs, items, slab }))
    }

    /// Approximate heap bytes owned by this parsed HTML preview and its Find slab.
    pub(crate) fn estimated_bytes(&self) -> usize {
        let runs_bytes = self.runs.iter().fold(0usize, |acc, r| {
            acc.saturating_add(r.words.capacity())
                .saturating_add(r.marks.capacity().saturating_mul(std::mem::size_of::<SpanMark>()))
                .saturating_add(r.words.len())
                .saturating_add(std::mem::size_of::<usize>())
        });
        let items_bytes = self.items.iter().fold(0usize, |acc, it| {
            let entry = match it {
                Item::Table { col_weights, rows, .. } => {
                    let cell_bytes = rows.iter().fold(0usize, |c_acc, r| {
                        c_acc.saturating_add(
                            r.cells.capacity().saturating_mul(std::mem::size_of::<TableCell>()),
                        )
                    });
                    col_weights
                        .capacity()
                        .saturating_mul(std::mem::size_of::<f32>())
                        .saturating_add(rows.capacity().saturating_mul(std::mem::size_of::<TableRow>()))
                        .saturating_add(cell_bytes)
                }
                Item::Run(_) | Item::Rule { .. } => 0,
            };
            acc.saturating_add(entry)
        });
        self.runs
            .capacity()
            .saturating_mul(std::mem::size_of::<Run>())
            .saturating_add(self.items.capacity().saturating_mul(std::mem::size_of::<Item>()))
            .saturating_add(runs_bytes)
            .saturating_add(items_bytes)
    }
}

fn scope(sid: &str, path: &str) -> String {
    format!("file-html-{sid}-{path}-scroll")
}

fn key(n: usize) -> String {
    format!("html-run-{n}")
}

impl LabelDoc for Page {
    type Key = usize;
    fn scan(&self, query: &str) -> Vec<SlabMatch> {
        let mut hits = Vec::new();
        self.slab.find(query, |hit| hits.push(hit));
        hits
    }
    fn index(&self, n: usize) -> Option<usize> {
        (n < self.runs.len()).then_some(n)
    }
    fn reveal_hit(&self, sid: &str, path: &str, hit: &SlabMatch, tx: &mut Tx) {
        tx.scroll_center_in_instant(scope(sid, path), key(hit.row))
    }
}

fn resolve_spans(marks: &[SpanMark], p: &Pal, code_block: bool) -> Vec<Span> {
    marks
        .iter()
        .map(|m| {
            let mut span = Span::new(m.start, m.end);
            if m.bold {
                span = span.bold();
            }
            if m.italic {
                span = span.italic();
            }
            if m.mono && !code_block {
                span = span.mono().bg(p.inline_code_bg, 3.0);
            }
            if m.link {
                span = span.color(p.accent).underline(p.accent);
            } else if m.underline {
                span = span.underline(p.text);
            }
            if m.mark {
                span = span.bg(p.search_bg, 2.0);
            }
            span
        })
        .collect()
}

fn paint_run(
    p: &Pal,
    doc: &Arc<Page>,
    n: usize,
    marks: &impl Fn(&Arc<Page>, usize) -> Vec<TextHighlight>,
) -> El {
    let run = &doc.runs[n];
    let code_block = run.kind == RunKind::CodeBlock;
    let ink = match run.kind {
        RunKind::Muted | RunKind::Quote { .. } => p.muted,
        RunKind::Normal | RunKind::CodeBlock | RunKind::TableCell => p.text,
    };
    text(run.words.clone())
        .key(key(n))
        .w_full()
        .font(run.font)
        .color(ink)
        .spans(resolve_spans(&run.marks, p, code_block))
        .wrap()
        .wrap_anywhere()
        .selectable(true)
        .text_highlights(marks(doc, n))
}

fn paint_item(
    p: &Pal,
    doc: &Arc<Page>,
    item: &Item,
    marks: &impl Fn(&Arc<Page>, usize) -> Vec<TextHighlight>,
) -> El {
    match item {
        Item::Run(n) => {
            let run = &doc.runs[*n];
            let content = paint_run(p, doc, *n, marks);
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
                for cell in &r.cells {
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
                        box_el = box_el.child(paint_run(p, doc, run_idx, marks));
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
                el().key(format!("html-table-{id}")).w_full().scroll_x().child(grid)
            } else {
                grid
            };
            el().w_full().mt(*top).pl(*indent).child(wrapped)
        }
    }
}

pub(crate) fn view(
    sid: &str,
    path: &str,
    p: &Pal,
    doc: &Arc<Page>,
    marks: impl Fn(&Arc<Page>, usize) -> Vec<TextHighlight>,
) -> El {
    let body = doc.items.iter().fold(
        col()
            .key("html-document")
            .role("document")
            .label(path.to_owned())
            .w_full()
            .max_w(READ_MAX_W),
        |body, item| body.child(paint_item(p, doc, item, &marks)),
    );
    col()
        .key(scope(sid, path))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.bg_base)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(
            col()
                .w_full()
                .items_center()
                .px(24.0)
                .pt(16.0)
                .pb(40.0)
                .child(body),
        )
        .scroll_bar_styled(opencode_ui::scroller::native_bar(p))
}
