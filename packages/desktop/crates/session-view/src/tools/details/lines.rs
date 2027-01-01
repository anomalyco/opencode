//! Execute sheet line rows: soft-wrapped rows with an optional gutter (`1, 2…` on code, item
//! indices on an array result, `↪` on split continuation chunks), syntax-painted code rows,
//! virtualized long bodies, and the oversized-output preview with its save banner.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::rc::Rc;

use opencode_ui::virtual_key::format_index_key;
use rune::{Color, ColorSpan, Direction, El, GrowthSpec, Tx, col, row, text};

use super::super::diff::{Side, expand_tabs, syntax};
use super::{CODE_FONT, CODE_PL, CODE_PR, GUTTER_FONT, LINE_H, MAX_SHAPED_LINE_BYTES, OVERSIZED_BANNER_H, PAD_Y};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{UI, UI_MED, align_baseline, readable};

pub(super) const VIRTUAL_LINES: usize = 120;
/// Cap retained `VisualRow` storage per zone in `PreparedDetails` (`1 MiB`) so an extreme
/// newline-dense output stays bounded; larger zones re-wrap on demand.
const MAX_CACHED_VROWS_BYTES: usize = 1 << 20;

/// Monospace display columns for `s` (`\t` = 2 spaces, East Asian Wide / Emoji = 2 cols,
/// combining / variation selectors = 0 cols, other chars = 1 col) so UTF-8 text never inflates
/// horizontal scroll width by 2–4×.
pub(super) fn display_cols(s: &str) -> usize {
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
    pub(super) sticky_gutter: bool,
    /// Soft-wrap width in monospace columns (`None`: horizontal scroll, the current sheet).
    pub(super) wrap_cols: Option<usize>,
    /// Monospace advance of one column, for hanging indents of wrapped continuation rows.
    pub(super) ch: f32,
}

#[derive(Clone, Copy)]
pub(super) enum GutterMark {
    Glyph(&'static str),
    Number(usize),
    Blank,
}

#[derive(Clone, Copy)]
pub(super) struct VisualRow {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) mark: GutterMark,
    /// Hanging indent of a wrapped continuation row, in columns.
    pub(super) indent: u16,
}

fn char_cols(ch: char) -> usize {
    let mut buf = [0u8; 4];
    display_cols(ch.encode_utf8(&mut buf))
}

/// Soft-wraps one physical line at `cols` columns: breaks after a space, `,`, `;`, `(`, `[`,
/// `{` or `=`, or before a `.` member access, when such a point lies in the last 60 % of the
/// row; otherwise cuts at the column. Continuation rows hang `indent` columns in (the line's
/// leading whitespace plus two, at most half the width) and drop their leading spaces.
#[inline]
fn wrap_line_each(line: &str, cols: usize, mut emit: impl FnMut(usize, usize, u16, usize)) {
    wrap_line_each_inner(line, cols, &mut emit);
}

#[inline(never)]
fn wrap_line_each_inner(line: &str, cols: usize, emit: &mut dyn FnMut(usize, usize, u16, usize)) {
    let cols = cols.max(8);
    let line_cols = display_cols(line);
    if line_cols <= cols {
        emit(0, line.len(), 0, line_cols);
        return;
    }
    let lead = line.chars().take_while(|c| *c == ' ' || *c == '\t').map(char_cols).sum::<usize>();
    let indent = (lead + 2).min(cols / 2);
    // `used` drives break decisions (matching prior wrap points when `start > i` skips extra
    // spaces); `row_cols` tracks exact `display_cols(&line[start..i])` so emitted widths need no
    // second UTF-8 scan. `last_break` stores `(byte_end, row_cols_at_byte_end)`.
    let (mut start, mut used, mut row_cols, mut last_break) = (0usize, 0usize, 0usize, None::<(usize, usize)>);
    // A path or URL (a word with a `/`) never splits before its `.ext`; a member chain does.
    let mut slashed = false;
    let mut budget = cols;
    for (i, c) in line.char_indices() {
        let w = char_cols(c);
        if used + w > budget && i > start {
            let (cut, cut_cols) =
                last_break.filter(|&(b, _)| b > start && used >= budget * 2 / 5).unwrap_or((i, row_cols));
            emit(start, cut, if start == 0 { 0 } else { indent as u16 }, cut_cols);
            let resume = line[cut..].char_indices().find(|(_, c)| *c != ' ').map_or(line.len(), |(k, _)| cut + k);
            start = resume;
            budget = cols.saturating_sub(indent).max(8);
            last_break = None;
            if start > i {
                used = 0;
                row_cols = 0;
                continue;
            }
            // Every byte in `cut..start` is an ASCII space (1 byte, 1 display column).
            row_cols -= cut_cols + (start - cut);
            used = row_cols;
        }
        used += w;
        if i >= start {
            row_cols += w;
        }
        let after = i + c.len_utf8();
        slashed = match c {
            ' ' => false,
            '/' => true,
            _ => slashed,
        };
        let member = line[after..].starts_with('.') && line[after + 1..].chars().next().is_some_and(|n| n.is_alphabetic() || n == '_');
        if matches!(c, ' ' | ',' | ';' | '(' | '[' | '{' | '=') || (member && !slashed && c.is_alphanumeric()) {
            last_break = Some((after, row_cols));
        }
    }
    if start < line.len() {
        emit(start, line.len(), if start == 0 { 0 } else { indent as u16 }, row_cols);
    }
}

/// Kept for `details::tree`, which wraps one assembled JSON display line at a time.
pub(super) fn wrap_line(line: &str, cols: usize) -> Vec<(usize, usize, u16)> {
    let mut out = Vec::new();
    wrap_line_each(line, cols, |s, e, indent, _| out.push((s, e, indent)));
    out
}

/// Soft-wraps `line` directly into `rows` (anchored at byte offset `at`) and updates `max_cols`
/// in a single pass with no intermediate per-line `Vec` allocation or second width scan.
pub(super) fn wrap_line_into(
    line: &str,
    at: usize,
    first_mark: GutterMark,
    cols: usize,
    rows: &mut Vec<VisualRow>,
    max_cols: &mut usize,
) {
    wrap_line_each(line, cols, |s, e, indent, width| {
        *max_cols = (*max_cols).max(usize::from(indent) + width);
        let mark = if s == 0 { first_mark } else { GutterMark::Blank };
        rows.push(VisualRow { start: at + s, end: at + e, mark, indent });
    });
}

fn expand_visual_rows(raw: &str, wrap: Option<usize>) -> (Vec<VisualRow>, usize) {
    let mut rows = Vec::new();
    let (mut max_cols, mut at) = (0usize, 0usize);
    for (phys_idx, line) in raw.split('\n').enumerate() {
        let line_end = at + line.len();
        let first_mark = GutterMark::Number(phys_idx + 1);
        if let Some(cols) = wrap {
            wrap_line_into(line, at, first_mark, cols, &mut rows, &mut max_cols);
        } else if line.len() <= MAX_SHAPED_LINE_BYTES {
            max_cols = max_cols.max(display_cols(line));
            rows.push(VisualRow { start: at, end: line_end, mark: first_mark, indent: 0 });
        } else {
            let mut cur = 0usize;
            while cur < line.len() {
                let next = line.floor_char_boundary((cur + MAX_SHAPED_LINE_BYTES).min(line.len()));
                let cut = if next > cur { next } else { line.ceil_char_boundary(cur + 1) };
                let chunk = &line[cur..cut];
                max_cols = max_cols.max(display_cols(chunk));
                let mark = if cur == 0 { first_mark } else { GutterMark::Glyph("↪") };
                rows.push(VisualRow { start: at + cur, end: at + cut, mark, indent: 0 });
                cur = cut;
            }
        }
        at = line_end + 1;
    }
    (rows, max_cols)
}

/// The row's gutter cell; none when the zone draws no rail (`gutter_w == 0`).
pub(super) fn gutter_cell(layout: LineLayout, mark: GutterMark) -> Option<El> {
    if layout.gutter_w <= 0.0 {
        return None;
    }
    let label = match mark {
        GutterMark::Glyph(g) => Some(text(g)),
        GutterMark::Number(n) => Some(rune::el::text_fmt(format_args!("{n}"))),
        GutterMark::Blank => None,
    };
    let mut cell = row()
        .key("g").w(layout.gutter_w).h(LINE_H).pr(8.0).justify_end().center_y()
        .fill(layout.rail_bg)
        .border_sides([0.0, layout.hairline, 0.0, 0.0], layout.rail_rule);
    if layout.sticky_gutter {
        cell = cell.sticky_left(0.0);
    }
    if let Some(t) = label {
        cell = cell.child(align_baseline(t.font(GUTTER_FONT).color(layout.num_ink), CODE_FONT, GUTTER_FONT));
    }
    Some(cell)
}

fn shape_visual_row(
    p: &Pal,
    raw: &str,
    vrow: VisualRow,
    paint: Option<(&Side, &rune_kit::syntax::SyntaxTheme, usize)>,
    ink: Option<Color>,
    layout: LineLayout,
) -> El {
    let slice = &raw[vrow.start..vrow.end];
    let content = match (ink, paint) {
        (None, Some((side, theme, limit))) if !slice.is_empty() && vrow.start < limit => {
            let end = vrow.end.min(limit);
            let lo = side.0.partition_point(|(r, _)| r.end <= vrow.start);
            let hi = lo + side.0[lo..].iter().take_while(|(r, _)| r.start < end).count();
            let segs = &side.0[lo..hi];
            if !slice.contains('\t') {
                if segs.is_empty() {
                    text(slice)
                } else if !theme.has_weights_in(segs) && u32::try_from(end - vrow.start).is_ok() {
                    let cspans: Rc<[ColorSpan]> = segs
                        .iter()
                        .map(|(r, kind)| {
                            ColorSpan::new(
                                (r.start.max(vrow.start) - vrow.start) as u32,
                                (r.end.min(end) - vrow.start) as u32,
                                theme.paint(*kind),
                            )
                        })
                        .collect();
                    text(slice).color_spans_shared(cspans)
                } else {
                    text(slice).spans(theme.spans(&side.within(vrow.start..end), 0))
                }
            } else if segs.is_empty() {
                text(slice.replace('\t', "  "))
            } else if let Some(el) = tabbed_color_text(slice, vrow.start, end, segs, theme) {
                el
            } else {
                let (shown, spans) = expand_tabs(slice, theme.spans(&side.within(vrow.start..end), 0));
                if spans.is_empty() { text(shown) } else { text(shown).spans(spans) }
            }
        }
        _ if slice.contains('\t') => text(slice.replace('\t', "  ")),
        _ => text(slice),
    };
    let base_ink = ink.unwrap_or(p.syntax.parameter);
    row()
        .w_full().h(LINE_H).items_start()
        .children(gutter_cell(layout, vrow.mark))
        .child(row().key("c").h(LINE_H).pl(CODE_PL + layout.ch * f32::from(vrow.indent)).pr(CODE_PR).center_y().child(readable(p, content.font(CODE_FONT).color(base_ink).nowrap())))
}

/// Expands each `\t` in `slice` to two spaces and shifts `segs` (clamped to `row_start..end`)
/// into compact 24-byte [`ColorSpan`]s, matching [`expand_tabs`]'s strictly-before-endpoint rule.
/// Returns `None` when `segs` carries a font-weight override or the expanded length exceeds `u32`.
fn tabbed_color_text(
    slice: &str,
    row_start: usize,
    end: usize,
    segs: &[rune_kit::syntax::Highlight],
    theme: &rune_kit::syntax::SyntaxTheme,
) -> Option<El> {
    if theme.has_weights_in(segs) {
        return None;
    }
    let tab_count = slice.bytes().filter(|&b| b == b'\t').count();
    let expanded = slice.len().checked_add(tab_count).filter(|&n| u32::try_from(n).is_ok())?;
    let mut shown = String::with_capacity(expanded);
    let mut last = 0usize;
    for (t, _) in slice.match_indices('\t') {
        shown.push_str(&slice[last..t]);
        shown.push_str("  ");
        last = t + 1;
    }
    shown.push_str(&slice[last..]);
    let bytes = slice.as_bytes();
    let (mut cur, mut tabs_before) = (0usize, 0usize);
    let mut shift = |at: usize| -> u32 {
        while cur > at {
            cur -= 1;
            tabs_before -= usize::from(bytes[cur] == b'\t');
        }
        while cur < at {
            tabs_before += usize::from(bytes[cur] == b'\t');
            cur += 1;
        }
        (at + tabs_before) as u32
    };
    let cspans: Rc<[ColorSpan]> = if segs.iter().all(|(r, _)| r.start.max(row_start) < r.end.min(end)) {
        segs.iter()
            .map(|(r, kind)| {
                let start = shift(r.start.max(row_start) - row_start);
                let stop = shift(r.end.min(end) - row_start);
                ColorSpan::new(start, stop, theme.paint(*kind))
            })
            .collect()
    } else {
        let mut out = Vec::with_capacity(segs.len());
        for (r, kind) in segs {
            let (a, b) = (r.start.max(row_start), r.end.min(end));
            if a < b {
                let start = shift(a - row_start);
                let stop = shift(b - row_start);
                out.push(ColorSpan::new(start, stop, theme.paint(*kind)));
            }
        }
        if out.is_empty() {
            return Some(text(shown));
        }
        Rc::from(out)
    };
    Some(if cspans.is_empty() { text(shown) } else { text(shown).color_spans_shared(cspans) })
}

/// `(physical_lines, visual_rows)` of `raw` as [`build_lines`] lays it out at `wrap` columns.
pub(super) fn wrapped_counts(raw: &str, wrap: Option<usize>) -> (usize, usize) {
    let phys = raw.split('\n').count();
    (phys, expand_visual_rows(raw, wrap).0.len())
}

/// Wrapped visual-row geometry and lazy, theme-independent syntax highlights for one zone of
/// `PreparedDetails`, reused across frames while the owning cache entry stays valid.
pub(super) struct PreparedLines {
    raw: Rc<str>,
    wrap: Option<usize>,
    vrows: Option<Rc<[VisualRow]>>,
    row_count: usize,
    max_cols: usize,
    ascii: bool,
    /// Populated on the first rendered frame that requests syntax highlighting, so folded `Code` is
    /// never lexed while closed. `Side` holds theme-independent `Rc<[Highlight]>` shared with
    /// Rune's built-in highlight cache; `SyntaxTheme` is resolved fresh from `Pal` each frame.
    paint: OnceCell<Side>,
}

impl PreparedLines {
    pub(super) fn new(raw: Rc<str>, wrap: Option<usize>) -> Self {
        let (vrows, max_cols) = expand_visual_rows(&raw, wrap);
        let row_count = vrows.len();
        let vrows = (row_count.saturating_mul(std::mem::size_of::<VisualRow>()) <= MAX_CACHED_VROWS_BYTES)
            .then(|| Rc::<[VisualRow]>::from(vrows));
        let ascii = raw.len() <= 65_536 && raw.is_ascii();
        Self { raw, wrap, vrows, row_count, max_cols, ascii, paint: OnceCell::new() }
    }

    pub(super) fn raw(&self) -> &str {
        &self.raw
    }

    pub(super) fn raw_rc(&self) -> Rc<str> {
        Rc::clone(&self.raw)
    }

    pub(super) fn row_count(&self) -> usize {
        self.row_count
    }

    /// Approximate heap bytes retained by this zone, skipping `self.raw` when it aliases
    /// `shared_raw` and reading `self.paint` via `OnceCell::get` without triggering lexing.
    /// `Side`'s `Rc<[Highlight]>` may be shared with `Highlighter::builtin()`, whose internal
    /// cache has no separate `rune.*` breakdown row, so it is counted here once populated.
    pub(super) fn heap_bytes(&self, shared_raw: Option<&Rc<str>>) -> usize {
        let raw = if shared_raw.is_some_and(|other| Rc::ptr_eq(&self.raw, other)) { 0 } else { self.raw.len() };
        let vrows = self.vrows.as_ref().map_or(0, |vr| vr.len().saturating_mul(std::mem::size_of::<VisualRow>()));
        let paint = self
            .paint
            .get()
            .map_or(0, |side| side.0.len().saturating_mul(std::mem::size_of::<rune_kit::syntax::Highlight>()));
        raw.saturating_add(vrows).saturating_add(paint)
    }

    fn paint_for(&self, lang: &'static str, limit: usize) -> (Side, usize) {
        let side = self.paint.get_or_init(|| highlight_prefix(&self.raw, lang, limit));
        (side.clone(), limit)
    }
}

fn highlight_prefix(raw: &str, lang: &'static str, limit: usize) -> Side {
    let prefix = &raw[..raw.floor_char_boundary(limit.min(raw.len()))];
    Side(rune_kit::syntax::Highlighter::builtin().highlight(Some(lang), prefix))
}

struct BuildLinesArgs<'a> {
    raw: &'a str,
    lang: Option<(&'static str, usize)>,
    ink: Option<Color>,
    layout: LineLayout,
    cached: Option<&'a PreparedLines>,
    a11y_label: Option<&'static str>,
}

struct VirtualLinesSpec {
    count: usize,
    pal: Pal,
    raw: Rc<str>,
    vrows: Rc<[VisualRow]>,
    paint: Option<(Side, usize)>,
    theme: Option<rune_kit::syntax::SyntaxTheme>,
    ink: Option<Color>,
    layout: LineLayout,
}

#[inline(never)]
fn render_virtual_row(v: &VirtualLinesSpec, idx: usize) -> El {
    let paint_ref = v.paint.as_ref().zip(v.theme.as_ref()).map(|((side, limit), t)| (side, t, *limit));
    shape_visual_row(&v.pal, &v.raw, v.vrows[idx], paint_ref, v.ink, v.layout)
}

mod ops {
    use std::marker::PhantomData;

    use rune::El;

    use super::{LINE_H, VirtualLinesSpec, render_virtual_row};
    use crate::TimelineHost;

    pub(super) struct Wire<S>(PhantomData<fn(&S)>);

    pub(super) const fn wire<S: TimelineHost>() -> Wire<S> {
        Wire(PhantomData)
    }

    pub(super) trait LinesOps: 'static {
        fn attach_virtual_rows(&self, list: El, spec: VirtualLinesSpec) -> El;
    }

    const _: Option<&dyn LinesOps> = None;

    impl<S: TimelineHost> LinesOps for Wire<S> {
        fn attach_virtual_rows(&self, list: El, spec: VirtualLinesSpec) -> El {
            list.virtual_rows_key_with(
                spec.count,
                LINE_H,
                |_: &S, idx, emit| opencode_ui::virtual_key::emit_index_key("l-", idx, emit),
                move |_: &S, idx| render_virtual_row(&spec, idx),
            )
        }
    }
}

#[inline(never)]
fn build_lines_inner(wire: &dyn ops::LinesOps, p: &Pal, a: BuildLinesArgs<'_>) -> (El, f32) {
    let BuildLinesArgs { raw, lang, ink, layout, cached, a11y_label } = a;
    let cached = cached.filter(|c| c.wrap == layout.wrap_cols);
    let theme = lang.is_some().then(|| syntax(p));
    let paint = lang.map(|(l, limit)| match cached {
        Some(c) => c.paint_for(l, limit),
        None => (highlight_prefix(raw, l, limit), limit),
    });

    let (rows, max_cols, ascii) = match cached {
        Some(c) => {
            let rows = match &c.vrows {
                Some(vr) => Cow::Borrowed(vr.as_ref()),
                None => Cow::Owned(expand_visual_rows(raw, layout.wrap_cols).0),
            };
            (rows, c.max_cols, c.ascii)
        }
        None => {
            let (vr, mc) = expand_visual_rows(raw, layout.wrap_cols);
            (Cow::Owned(vr), mc, raw.len() <= 65_536 && raw.is_ascii())
        }
    };
    let min_w = layout.dialog_w.max(layout.gutter_w + CODE_PL + layout.ch * max_cols as f32 + CODE_PR);
    let layout = LineLayout { sticky_gutter: !ascii || min_w - layout.dialog_w > 0.5, ..layout };
    let mut list = col().key("rows").dir(Direction::Ltr).w_full().min_w(min_w).py(PAD_Y).selection_group(true);
    if let Some(label) = a11y_label { list = list.caret_browsing(true).tab_index(-1).no_focus_ring().label_static(label); }

    if rows.len() <= VIRTUAL_LINES {
        let paint_ref = paint.as_ref().zip(theme.as_ref()).map(|((side, limit), t)| (side, t, *limit));
        return (static_rows(p, raw, &rows, paint_ref, ink, layout, list), min_w);
    }
    let count = rows.len();
    let raw_rc = cached.map_or_else(|| Rc::<str>::from(raw), PreparedLines::raw_rc);
    let vrows: Rc<[VisualRow]> = match (cached.and_then(|c| c.vrows.as_ref()), rows) {
        (Some(vr), _) => Rc::clone(vr),
        (None, Cow::Owned(v)) => Rc::from(v),
        (None, Cow::Borrowed(s)) => Rc::from(s),
    };
    let el = wire
        .attach_virtual_rows(
            list.growth(GrowthSpec::default()),
            VirtualLinesSpec { count, pal: *p, raw: raw_rc, vrows, paint, theme, ink, layout },
        )
        .virtual_rows_version(())
        .virtual_rows_append_only()
        .virtual_overscan(0.5, 0.25);
    (el, min_w)
}

#[inline]
pub(super) fn build_lines<S: TimelineHost>(
    p: &Pal, raw: &str, lang: Option<(&'static str, usize)>, ink: Option<Color>,
    layout: LineLayout, cached: Option<&PreparedLines>, a11y_label: Option<&'static str>,
) -> (El, f32) {
    build_lines_inner(&ops::wire::<S>(), p, BuildLinesArgs { raw, lang, ink, layout, cached, a11y_label })
}

#[inline(never)]
fn static_rows(
    p: &Pal,
    raw: &str,
    vrows: &[VisualRow],
    paint: Option<(&Side, &rune_kit::syntax::SyntaxTheme, usize)>,
    ink: Option<Color>,
    layout: LineLayout,
    list: El,
) -> El {
    let mut key_buf = [0u8; 32];
    vrows.iter().enumerate().fold(list, |list, (idx, &vrow)| {
        let key = format_index_key(b"l-", idx, &mut key_buf);
        list.child(shape_visual_row(p, raw, vrow, paint, ink, layout).key(&*key))
    })
}

pub(super) fn oversized_banner<S: TimelineHost>(p: &Pal, session: &str, call_id: &str, bytes: usize, layout: LineLayout) -> El {
    let (session, call_id) = (session.to_owned(), call_id.to_owned());
    let save = save_button_face(p).on_press(move |s: &mut S, tx: &mut Tx| s.save_tool_output(&session, &call_id, tx));
    oversized_banner_frame(p, bytes, layout, save)
}

#[inline(never)]
fn save_button_face(p: &Pal) -> El {
    let save = opencode_i18n::t!("rune.scale.save");
    row()
        .key("save-raw").role("button").focusable(true).focus_default(p).label_static(save)
        .px(8.0).min_h(22.0).center().radius(5.0).fill(p.layer2).hover(p.hover)
        .child(text(save).font(UI_MED).color(p.text))
}

#[inline(never)]
fn oversized_banner_frame(p: &Pal, bytes: usize, layout: LineLayout, save: El) -> El {
    let notice = opencode_i18n::t!("rune.scale.tooLarge", size = format!("{} B", opencode_i18n::integer(bytes as i64)));
    row()
        .key("oversized-banner").w_full().h(OVERSIZED_BANNER_H).gap(8.0)
        .pl(layout.gutter_w + CODE_PL).pr(CODE_PR + 24.0).pt(4.0).center_y()
        .child(text(notice).font(UI).color(p.muted))
        .child(save)
}
pub(super) fn build_oversized_preview(p: &Pal, first: &str, last: &str, layout: LineLayout, a11y_label: Option<&'static str>) -> (El, f32) {
    let (first_rows, c1) = expand_visual_rows(first, layout.wrap_cols);
    let (mut last_rows, c2) = expand_visual_rows(last, layout.wrap_cols);
    for (i, r) in last_rows.iter_mut().enumerate() {
        r.mark = if i == 0 { GutterMark::Blank } else { GutterMark::Glyph("↪") };
    }
    let min_w = layout.dialog_w.max(layout.gutter_w + CODE_PL + layout.ch * c1.max(c2).max(1) as f32 + CODE_PR);
    let ascii = first.len() + last.len() <= 65_536 && first.is_ascii() && last.is_ascii();
    let layout = LineLayout { sticky_gutter: !ascii || min_w - layout.dialog_w > 0.5, ..layout };
    let mut rows = col().key("rows").dir(Direction::Ltr).w_full().min_w(min_w).py(PAD_Y).selection_group(true);
    if let Some(label) = a11y_label { rows = rows.caret_browsing(true).tab_index(-1).no_focus_ring().label_static(label); }
    let mut idx = 0usize;
    let mut key_buf = [0u8; 32];
    for r in first_rows {
        let key = format_index_key(b"l-", idx, &mut key_buf);
        rows = rows.child(shape_visual_row(p, first, r, None, None, layout).key(&*key));
        idx += 1;
    }
    let key = format_index_key(b"l-", idx, &mut key_buf);
    rows = rows.child(
        shape_visual_row(
            p,
            "…",
            VisualRow { start: 0, end: "…".len(), mark: GutterMark::Glyph("⋮"), indent: 0 },
            None,
            Some(p.faint),
            layout,
        )
        .key(&*key),
    );
    idx += 1;
    for r in last_rows {
        let key = format_index_key(b"l-", idx, &mut key_buf);
        rows = rows.child(shape_visual_row(p, last, r, None, None, layout).key(&*key));
        idx += 1;
    }
    (rows, min_w)
}
