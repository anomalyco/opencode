//! Execute sheet line rows: gutter marks (`1, 2…`, `↪` continuation chunks, `→` / `!` lead
//! glyphs), syntax-painted code rows, virtualized long bodies, and the oversized-output preview
//! with its save banner.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Color, Direction, El, GrowthSpec, Span, Tx, col, el, row, text};

use super::super::diff::{Side, expand_tabs, syntax};
use super::{CODE_FONT, CODE_PL, CODE_PR, GUTTER_FONT, LINE_H, MAX_SHAPED_LINE_BYTES, OVERSIZED_BANNER_H, PAD_Y};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{UI, UI_MED, align_baseline, readable};

const VIRTUAL_LINES: usize = 120;
const STATIC_LINE_KEYS: usize = 2048;
/// Fixed-stride 6-byte ASCII slots covering `"l-0"`..`"l-2047"` (max 6 bytes each).
const LINE_KEY_STRIDE: usize = 6;
const LINE_KEY_DATA: ([u8; STATIC_LINE_KEYS * LINE_KEY_STRIDE], [u8; STATIC_LINE_KEYS]) = {
    let (mut bytes, mut lens, mut i) = ([0u8; STATIC_LINE_KEYS * LINE_KEY_STRIDE], [0u8; STATIC_LINE_KEYS], 0usize);
    while i < STATIC_LINE_KEYS {
        let (base, mut digits, mut count, mut n) = (i * LINE_KEY_STRIDE, [0u8; 4], 0usize, i);
        bytes[base] = b'l';
        bytes[base + 1] = b'-';
        loop {
            digits[count] = b'0' + (n % 10) as u8;
            count += 1;
            n /= 10;
            if n == 0 { break; }
        }
        let mut d = 0usize;
        while d < count {
            bytes[base + 2 + d] = digits[count - 1 - d];
            d += 1;
        }
        lens[i] = (2 + count) as u8;
        i += 1;
    }
    (bytes, lens)
};
const LINE_KEY_BYTES: &[u8] = &LINE_KEY_DATA.0;
static LINE_KEY_STR: &str = match std::str::from_utf8(LINE_KEY_BYTES) { Ok(s) => s, Err(_) => "" };
static LINE_KEY_LENS: [u8; STATIC_LINE_KEYS] = LINE_KEY_DATA.1;

#[inline]
fn line_key(idx: usize) -> Cow<'static, str> {
    let table: &'static str = LINE_KEY_STR;
    if let Some(&len) = LINE_KEY_LENS.get(idx)
        && let Some(s) = table.get(idx * LINE_KEY_STRIDE..idx * LINE_KEY_STRIDE + usize::from(len))
    {
        return Cow::Borrowed(s);
    }
    Cow::Owned(format!("l-{idx}"))
}

/// Monospace display columns for `s` (`\t` = 2 spaces, East Asian Wide / Emoji = 2 cols,
/// combining / variation selectors = 0 cols, other chars = 1 col) so UTF-8 text never inflates
/// horizontal scroll width by 2–4×.
fn display_cols(s: &str) -> usize {
    if s.is_ascii() {
        return s.len() + s.bytes().filter(|&b| b == b'\t').count();
    }
    let mut cols = 0usize;
    for ch in s.chars() {
        cols += match ch {
            '\t' => 2,
            '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}' | '\u{200B}'..='\u{200F}' | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}' => 0,
            '\u{1100}'..='\u{115F}' | '\u{2E80}'..='\u{303E}' | '\u{3041}'..='\u{33BF}'
            | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{A4CF}' | '\u{AC00}'..='\u{D7A3}'
            | '\u{F900}'..='\u{FAFF}' | '\u{FE10}'..='\u{FE19}' | '\u{FE30}'..='\u{FE6F}'
            | '\u{FF01}'..='\u{FF60}' | '\u{FFE0}'..='\u{FFE6}' | '\u{1F300}'..='\u{1FAFF}'
            | '\u{20000}'..='\u{3FFFF}' => 2,
            _ => 1,
        };
    }
    cols
}

#[derive(Clone, Copy)]
pub(super) struct LineLayout {
    pub(super) dialog_w: f32,
    pub(super) gutter_w: f32,
    pub(super) hairline: f32,
    pub(super) rail_bg: Color,
    pub(super) rail_rule: Color,
    pub(super) num_ink: Color,
    pub(super) lead_glyph: Option<&'static str>,
    pub(super) sticky_gutter: bool,
}

#[derive(Clone, Copy)]
enum GutterMark {
    Glyph(&'static str),
    Number(usize),
    Blank,
}

#[derive(Clone, Copy)]
struct VisualRow {
    start: usize,
    end: usize,
    mark: GutterMark,
}

fn expand_visual_rows(raw: &str, lead_glyph: Option<&'static str>) -> (Vec<VisualRow>, usize) {
    let mut rows = Vec::new();
    let (mut max_cols, mut at) = (0usize, 0usize);
    for (phys_idx, line) in raw.split('\n').enumerate() {
        let line_end = at + line.len();
        let first_mark = match (phys_idx, lead_glyph) {
            (0, Some(g)) => GutterMark::Glyph(g),
            _ => GutterMark::Number(phys_idx + 1),
        };
        if line.len() <= MAX_SHAPED_LINE_BYTES {
            max_cols = max_cols.max(display_cols(line));
            rows.push(VisualRow { start: at, end: line_end, mark: first_mark });
        } else {
            let mut cur = 0usize;
            while cur < line.len() {
                let next = line.floor_char_boundary((cur + MAX_SHAPED_LINE_BYTES).min(line.len()));
                let cut = if next > cur { next } else { line.ceil_char_boundary(cur + 1) };
                let chunk = &line[cur..cut];
                max_cols = max_cols.max(display_cols(chunk));
                let mark = if cur == 0 { first_mark } else { GutterMark::Glyph("↪") };
                rows.push(VisualRow { start: at + cur, end: at + cut, mark });
                cur = cut;
            }
        }
        at = line_end + 1;
    }
    (rows, max_cols)
}

fn gutter_cell(layout: LineLayout, mark: GutterMark) -> El {
    let label_str: Option<Cow<'static, str>> = match mark {
        GutterMark::Glyph(g) => Some(Cow::Borrowed(g)),
        GutterMark::Number(n) => Some(Cow::Owned(n.to_string())),
        GutterMark::Blank => None,
    };
    let mut cell = row()
        .key("g").w(layout.gutter_w).h(LINE_H).pr(8.0).justify_end().center_y()
        .fill(layout.rail_bg);
    if layout.sticky_gutter {
        cell = cell.sticky_left(0.0);
    }
    if let Some(s) = label_str {
        cell = cell.child(align_baseline(text(s.into_owned()).font(GUTTER_FONT).color(layout.num_ink), CODE_FONT, GUTTER_FONT));
    }
    cell.child(el().pin(None, Some(0.0), Some(0.0), Some(0.0)).w(layout.hairline).fill(layout.rail_rule).inert())
}

fn shape_visual_row(
    p: &Pal,
    raw: &str,
    vrow: VisualRow,
    paint: Option<(&Side, &rune_kit::syntax::SyntaxTheme, usize)>,
    ink: Option<Color>,
    layout: LineLayout,
    idx: usize,
) -> El {
    let slice = &raw[vrow.start..vrow.end];
    let spans: Vec<Span> = match (ink, paint) {
        (None, Some((side, theme, limit))) if vrow.start < limit => {
            theme.spans(&side.within(vrow.start..vrow.end.min(limit)), 0)
        }
        _ => Vec::new(),
    };
    let (shown, spans) = expand_tabs(slice, spans);
    let base_ink = ink.unwrap_or(p.syntax.parameter);
    row()
        .key(line_key(idx).into_owned()).w_full().h(LINE_H).items_start()
        .child(gutter_cell(layout, vrow.mark))
        .child(row().key("c").h(LINE_H).pl(CODE_PL).pr(CODE_PR).center_y().child(readable(p, text(shown).font(CODE_FONT).color(base_ink).spans(spans).nowrap())))
}

pub(super) fn build_lines<S: TimelineHost>(
    p: &Pal,
    raw: &str,
    lang: Option<(&'static str, usize)>,
    ink: Option<Color>,
    layout: LineLayout,
) -> (El, f32) {
    let theme = syntax(p);
    let paint = lang.map(|(l, limit)| {
        let prefix = &raw[..raw.floor_char_boundary(limit.min(raw.len()))];
        (Side(rune_kit::syntax::Highlighter::builtin().highlight(Some(l), prefix)), limit)
    });

    let (vrows, max_cols) = expand_visual_rows(raw, layout.lead_glyph);
    let code_ch = rune::text::measure("0", &[], CODE_FONT, None).0;
    let min_w = layout.dialog_w.max(layout.gutter_w + CODE_PL + code_ch * max_cols as f32 + CODE_PR);
    let ascii = raw.len() <= 65_536 && raw.is_ascii();
    let layout = LineLayout { sticky_gutter: !ascii || min_w - layout.dialog_w > 0.5, ..layout };
    let list = col().key("rows").dir(Direction::Ltr).w_full().min_w(min_w).py(PAD_Y).selection_group(true);

    if vrows.len() <= VIRTUAL_LINES {
        let mut list = list;
        let paint_ref = paint.as_ref().map(|(side, limit)| (side, &theme, *limit));
        for (idx, &vrow) in vrows.iter().enumerate() {
            list = list.child(shape_visual_row(p, raw, vrow, paint_ref, ink, layout, idx));
        }
        return (list, min_w);
    }

    let (count, raw_rc, vrows, pal) = (vrows.len(), Rc::<str>::from(raw), Rc::new(vrows), *p);
    let version = (raw.len(), count, pal.theme, pal.generation, pal.dark, ink.is_some(), layout.sticky_gutter);
    let el = list
        .growth(GrowthSpec::default())
        .virtual_rows(count, LINE_H, move |_: &S, idx| line_key(idx), move |_: &S, idx| {
            let paint_ref = paint.as_ref().map(|(side, limit)| (side, &theme, *limit));
            shape_visual_row(&pal, &raw_rc, vrows[idx], paint_ref, ink, layout, idx)
        })
        .virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25);
    (el, min_w)
}

pub(super) fn oversized_banner<S: TimelineHost>(p: &Pal, session: &str, call_id: &str, bytes: usize, layout: LineLayout) -> El {
    let (session, call_id) = (session.to_owned(), call_id.to_owned());
    let save = opencode_i18n::t!("rune.scale.save");
    let notice = opencode_i18n::t!("rune.scale.tooLarge", size = format!("{} B", opencode_i18n::integer(bytes as i64)));
    row()
        .key("oversized-banner").w_full().h(OVERSIZED_BANNER_H).gap(8.0)
        .pl(layout.gutter_w + CODE_PL).pr(CODE_PR + 24.0).pt(4.0).center_y()
        .child(text(notice).font(UI).color(p.muted))
        .child(
            row()
                .key("save-raw").role("button").focusable(true).focus_default(p).label_static(save)
                .px(8.0).min_h(22.0).center().radius(5.0).fill(p.layer2).hover(p.hover)
                .on_press(move |s: &mut S, tx: &mut Tx| s.save_tool_output(&session, &call_id, tx))
                .child(text(save).font(UI_MED).color(p.text)),
        )
}

pub(super) fn build_oversized_preview(p: &Pal, first: &str, last: &str, layout: LineLayout) -> (El, f32) {
    let (first_rows, c1) = expand_visual_rows(first, layout.lead_glyph);
    let (mut last_rows, c2) = expand_visual_rows(last, None);
    for (i, r) in last_rows.iter_mut().enumerate() {
        r.mark = if i == 0 { GutterMark::Blank } else { GutterMark::Glyph("↪") };
    }
    let code_ch = rune::text::measure("0", &[], CODE_FONT, None).0;
    let min_w = layout.dialog_w.max(layout.gutter_w + CODE_PL + code_ch * c1.max(c2).max(1) as f32 + CODE_PR);
    let ascii = first.len() + last.len() <= 65_536 && first.is_ascii() && last.is_ascii();
    let layout = LineLayout { sticky_gutter: !ascii || min_w - layout.dialog_w > 0.5, ..layout };
    let mut rows = col().key("rows").dir(Direction::Ltr).w_full().min_w(min_w).py(PAD_Y).selection_group(true);
    let mut idx = 0usize;
    for r in first_rows {
        rows = rows.child(shape_visual_row(p, first, r, None, None, layout, idx));
        idx += 1;
    }
    rows = rows.child(shape_visual_row(
        p,
        "…",
        VisualRow { start: 0, end: "…".len(), mark: GutterMark::Glyph("⋮") },
        None,
        Some(p.faint),
        layout,
        idx,
    ));
    idx += 1;
    for r in last_rows {
        rows = rows.child(shape_visual_row(p, last, r, None, None, layout, idx));
        idx += 1;
    }
    (rows, min_w)
}
