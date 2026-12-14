//! The file panel's decoded table, `ArtifactTable` in `gui-plugins/src/file/artifact-view.tsx`.
//! Cell content is plain text. The copy button copies that same value, including embedded
//! quotes and newlines; neither drawing nor copying interprets formulas or markup.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rune::{El, GrowthSpec, ScrollSpec, TextHighlight, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::ScrollBar;
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_MED, UI_SMALL};

use super::delimited::{Table, cell_key, scroll_key};

const ROW_H: f32 = 28.0;

/// Stack-formats `"tr-{n}"` matching `delimited::row_key(n)` with zero heap allocation per row.
#[inline]
fn emit_row_key(mut n: usize, emit: &mut dyn FnMut(&str)) {
    let mut buf = [0u8; 24];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    pos -= 3;
    buf[pos..pos + 3].copy_from_slice(b"tr-");
    if let Ok(s) = std::str::from_utf8(&buf[pos..]) {
        emit(s);
    }
}
const HEADER_FONT: TextStyle = UI_MED.features("\"tnum\"");
const CELL_FONT: TextStyle = UI.features("\"tnum\"");

fn column_width(chars: u8) -> f32 {
    48.0 + 7.5 * f32::from(chars)
}

/// Flatten embedded line breaks for single-line table cells while preserving 1:1 UTF-8 byte
/// offsets so Find highlights stay exact and hover Copy still reads the untouched cell text.
fn display_cell(value: &str) -> String {
    if value.bytes().any(|b| b == b'\n' || b == b'\r') {
        value.replace(['\n', '\r'], " ")
    } else {
        value.to_owned()
    }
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
    let key = scroll_key(sid, path);
    let width: f32 = doc.widths().iter().map(|c| column_width(*c)).sum();
    let pal = *p;
    let truncated = doc.total_rows > doc.shown();
    let scope = {
        let mut h = DefaultHasher::new();
        (sid, path).hash(&mut h);
        h.finish()
    };
    let row_ver_base = {
        let mut h = DefaultHasher::new();
        (
            Arc::as_ptr(&doc).addr(),
            doc_rev,
            doc.shown(),
            doc.total_rows,
            doc.columns,
            (pal.theme, pal.generation, pal.dark, pal.readable),
            opencode_ui::readability::stamp(),
            rune::text::font_epoch(),
            opencode_i18n::locale().id(),
            find_stamp,
        )
            .hash(&mut h);
        h.finish()
    };
    let rows = col()
        .key("rows")
        .role("table")
        .label(path.to_owned())
        .w_full()
        .min_w(width)
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            doc.shown() + usize::from(truncated),
            ROW_H,
            |_: &H, n, emit| emit_row_key(n, emit),
            move |_: &H, n| {
                let memo_key = format!("tv-{scope:x}-{n}");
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
                            let src = Arc::clone(&doc);
                            let copy = el()
                                .key("copy")
                                .role("button")
                                .label_static(opencode_i18n::t!("plugin.file.view.table.copyCell"))
                                .help(opencode_i18n::t!("plugin.file.view.table.copyCell"))
                                .size(24.0, 24.0)
                                .radius(4.0)
                                .center()
                                .hover(pal.hover)
                                .group_opacity(0.0, 1.0)
                                .on_press(move |_: &mut H, tx: &mut Tx| {
                                    tx.copy(src.cell(n, i).unwrap_or("").to_owned())
                                })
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
                                .text_highlights(marks(&doc, (n, i)));
                            // Keep each column on a deterministic flex track across rows:
                            // `.flex_basis(col_w)` after `.grow(col_w)` sets `flex: col_w 1 col_w`
                            // and `.min_w(col_w)` overrides `min-width: auto` so cell contents
                            // never widen a column in one row past the others.
                            let cell = row()
                                .key(cell_key(n, i))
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
            },
        )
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
