//! The file panel's decoded table, `ArtifactTable` in `gui-plugins/src/file/artifact-view.tsx`.
//! Cell content is plain text. The copy button copies that same value, including embedded
//! quotes and newlines; neither drawing nor copying interprets formulas or markup.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rune::{El, GrowthSpec, ScrollSpec, TextHighlight, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::ScrollBar;
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_MED, UI_SMALL};

use super::delimited::{Table, format_cell_key, scroll_key};

const ROW_H: f32 = 28.0;
const HEADER_FONT: TextStyle = UI_MED.features("\"tnum\"");
const CELL_FONT: TextStyle = UI.features("\"tnum\"");

fn column_width(chars: u8) -> f32 {
    48.0 + 7.5 * f32::from(chars)
}

/// Flatten embedded line breaks for single-line table cells while preserving 1:1 UTF-8 byte
/// offsets so Find highlights stay exact and hover Copy still reads the untouched cell text.
/// Single-line cells borrow directly from the table buffer without heap allocation.
fn display_cell(value: &str) -> Cow<'_, str> {
    if value.bytes().any(|b| b == b'\n' || b == b'\r') {
        Cow::Owned(value.replace(['\n', '\r'], " "))
    } else {
        Cow::Borrowed(value)
    }
}

/// Formats `"tv-{scope:x}-{n}"` onto a 48-byte stack buffer (`3 + 16 + 1 + 20 = 40 <= 48` bytes).
#[inline]
fn format_memo_key(scope: u64, n: usize, buf: &mut [u8; 48]) -> &str {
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
    pos -= 3;
    buf[pos..pos + 3].copy_from_slice(b"tv-");
    std::str::from_utf8(&buf[pos..]).unwrap_or("tv-0-0")
}

type TableMarks<'a> = &'a dyn Fn(&Arc<Table>, (usize, usize)) -> Vec<TextHighlight>;
type AttachCopy = fn(El, Arc<Table>, usize, usize) -> El;

struct TableMeta {
    key: String,
    width: f32,
    truncated: bool,
    scope: u64,
    row_ver_base: u64,
}

#[inline(never)]
fn prepare_table_meta(
    sid: &str,
    path: &str,
    p: &Pal,
    doc: &Arc<Table>,
    doc_rev: u64,
    find_stamp: u64,
) -> TableMeta {
    let key = scroll_key(sid, path);
    let width: f32 = doc.widths().iter().map(|c| column_width(*c)).sum();
    let truncated = doc.total_rows > doc.shown();
    let scope = {
        let mut h = DefaultHasher::new();
        (sid, path).hash(&mut h);
        h.finish()
    };
    let row_ver_base = {
        let mut h = DefaultHasher::new();
        (
            Arc::as_ptr(doc).addr(),
            doc_rev,
            doc.shown(),
            doc.total_rows,
            doc.columns,
            (p.theme, p.generation, p.dark, p.readable),
            opencode_ui::readability::stamp(),
            rune::text::font_epoch(),
            opencode_i18n::locale().id(),
            find_stamp,
        )
            .hash(&mut h);
        h.finish()
    };
    TableMeta { key, width, truncated, scope, row_ver_base }
}

#[inline(never)]
fn table_rows_shell(path: &str, width: f32) -> El {
    col()
        .key("rows")
        .role("table")
        .label(path.to_owned())
        .w_full()
        .min_w(width)
        .growth(GrowthSpec::default())
}

#[inline(never)]
fn render_table_row(
    scope: u64,
    row_ver_base: u64,
    pal: &Pal,
    doc: &Arc<Table>,
    n: usize,
    marks: TableMarks<'_>,
    attach_copy: AttachCopy,
) -> El {
    let mut memo_key_buf = [0u8; 48];
    let memo_key = format_memo_key(scope, n, &mut memo_key_buf);
    rune::memo(memo_key, (row_ver_base, n), || {
        if n == doc.shown() {
            return row().role("note").h(ROW_H).px(16.0).center_y().child(
                text(opencode_i18n::t!(
                    "plugin.file.view.table.truncated",
                    shown = doc.shown().saturating_sub(1),
                    total = doc.total_rows.saturating_sub(1)
                ))
                .font(UI_SMALL)
                .color(pal.muted),
            );
        }
        doc.widths()
            .iter()
            .enumerate()
            .fold(row().role("row").h(ROW_H).w_full(), |line, (i, chars)| {
                let value = doc.cell(n, i).unwrap_or("");
                let col_w = column_width(*chars);
                let src = Arc::clone(doc);
                let copy = attach_copy(
                    el().key("copy")
                        .role("button")
                        .label_static(opencode_i18n::t!("plugin.file.view.table.copyCell"))
                        .help(opencode_i18n::t!("plugin.file.view.table.copyCell"))
                        .size(24.0, 24.0)
                        .radius(4.0)
                        .center()
                        .hover(pal.hover)
                        .group_opacity(0.0, 1.0),
                    src,
                    n,
                    i,
                )
                .child(icon(&ic::OUTLINE_COPY, 14.0).color(pal.icon_muted));
                let words = text(display_cell(value))
                    .key("value")
                    .font(if n == 0 { HEADER_FONT } else { CELL_FONT })
                    .color(pal.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .shrink()
                    .selectable(true)
                    .truncate()
                    .text_highlights(marks(doc, (n, i)));
                // Keep each column on a deterministic flex track across rows:
                // `.flex_basis(col_w)` after `.grow(col_w)` sets `flex: col_w 1 col_w`
                // and `.min_w(col_w)` overrides `min-width: auto` so cell contents
                // never widen a column in one row past the others.
                let mut cell_key_buf = [0u8; 48];
                let cell = row()
                    .key(format_cell_key(n, i, &mut cell_key_buf))
                    .role(if n == 0 { "columnheader" } else { "cell" })
                    .w(col_w)
                    .min_w(col_w)
                    .grow(col_w)
                    .flex_basis(col_w)
                    .h(ROW_H)
                    .pl(12.0)
                    .pr(6.0)
                    .gap(6.0)
                    .center_y()
                    .clip_x()
                    .hover_group_focus()
                    .child(words)
                    .child(copy)
                    .child(
                        el().pin(None, None, Some(0.0), Some(0.0))
                            .w(0.5)
                            .h_full()
                            .fill(pal.border_muted),
                    )
                    .child(
                        el().pin(Some(0.0), None, None, Some(0.0))
                            .h(0.5)
                            .w_full()
                            .fill(pal.border_muted),
                    );
                line.child(cell)
            })
    })
}

#[inline(never)]
fn wrap_table_view(key: String, p: &Pal, rows: El) -> El {
    let rows = rows
        .virtual_overscan(0.5, 0.25)
        // A row's key is its index's alone (`"tr-{n}"`), so no list of this count ever keys
        // differently and progressive `doc.shown()` growth only appends at the tail.
        .virtual_rows_version(())
        .virtual_rows_append_only();
    col()
        .key(key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.bg_base)
        .scroll(ScrollSpec { stick_bottom: false })
        .scroll_xy()
        .child(rows)
        .scroll_bar_styled(opencode_ui::scroller::native_bar(p))
}

/// Search supplies marks in decoded cell bytes for this immutable table. Only mounted cells
/// ask for paint. `marks` receives the document identity so results from a previous read can
/// be discarded, even when a new document has the same number of rows and columns.
pub(crate) fn view<H: 'static>(
    sid: &str,
    path: &str,
    p: &Pal,
    doc: Arc<Table>,
    doc_rev: u64,
    find_stamp: u64,
    marks: impl Fn(&Arc<Table>, (usize, usize)) -> Vec<TextHighlight> + 'static,
) -> El {
    let meta = prepare_table_meta(sid, path, p, &doc, doc_rev, find_stamp);
    let pal = *p;
    let count = doc.shown() + usize::from(meta.truncated);
    let (scope, row_ver_base) = (meta.scope, meta.row_ver_base);
    let rows = table_rows_shell(path, meta.width).virtual_rows_key_with(
        count,
        ROW_H,
        |_: &H, n, emit| opencode_ui::virtual_key::emit_index_key("tr-", n, emit),
        move |_: &H, n| {
            render_table_row(scope, row_ver_base, &pal, &doc, n, &marks, |btn, src, r, c| {
                btn.on_press(move |_: &mut H, tx: &mut Tx| {
                    tx.copy(src.cell(r, c).unwrap_or("").to_owned())
                })
            })
        },
    );
    wrap_table_view(meta.key, p, rows)
}
