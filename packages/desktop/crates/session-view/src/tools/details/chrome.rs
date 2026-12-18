//! Non-generic sheet layout, header, fold rows, zone specs and framing outlined from [`super`]:
//! compiled once in `session-view` rather than into every host's codegen. The generic
//! [`super::overlay`] only reads host state and attaches `on_press` handlers.

use std::cell::Cell;
use std::rc::Rc;

use rune::{El, Spring, TextStyle, col, el, icon, row, text};

use super::zone::{OversizedZone, SheetPal, ZoneContent, ZoneSpec, split_height};
use super::{
    BAR_GUTTER, CODE_FONT, CODE_PL, CODE_PR, Details, FOLD_H, GUTTER_FONT, HEADER_H, LINE_H, MAX_SYNTAX_BYTES, Metrics,
    OVERSIZED_BANNER_H, PAD_Y, PreparedDetails, RADIUS, STATUS_FONT, Shown, TITLE_FONT, calls,
};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::scroller::{border_width, device_scale};
use crate::style::{INSTANT, TOOL_CODE, activity_ring_sized};
use opencode_kit::model::ToolStatus;

pub(super) struct SheetSize {
    pub(super) w: f32,
    pub(super) max_dialog_h: f32,
    pub(super) top: f32,
    pub(super) hairline: f32,
    pub(super) metrics: Metrics,
}

#[derive(Clone, Copy)]
struct CharWidths {
    font_epoch: u64,
    scale_bits: u32,
    readability: u16,
    code_font: TextStyle,
    gutter_font: TextStyle,
    ch: f32,
    gutter_ch: f32,
}

thread_local! {
    static CHAR_WIDTHS: Cell<Option<CharWidths>> = const { Cell::new(None) };
}

pub(super) fn clear_char_widths() {
    CHAR_WIDTHS.try_with(|cell| cell.set(None)).unwrap_or_default();
}

/// Cached `"0"` advances for `code_font` and `gutter_font`, keyed on `font_epoch`, display scale,
/// readability stamp, and both full `TextStyle` values, cleared on thread rest.
fn char_widths(code_font: TextStyle, gutter_font: TextStyle) -> (f32, f32, u64) {
    let font_epoch = rune::text::font_epoch();
    let scale_bits = device_scale().to_bits();
    let readability = opencode_ui::readability::stamp();
    CHAR_WIDTHS.with(|cell| {
        if let Some(hit) = cell.get()
            && hit.font_epoch == font_epoch
            && hit.scale_bits == scale_bits
            && hit.readability == readability
            && hit.code_font == code_font
            && hit.gutter_font == gutter_font
        {
            return (hit.ch, hit.gutter_ch, font_epoch);
        }
        super::ensure_details_rest_hook();
        let ch = rune::text::measure("0", &[], code_font, None).0;
        let gutter_ch = rune::text::measure("0", &[], gutter_font, None).0;
        cell.set(Some(CharWidths { font_epoch, scale_bits, readability, code_font, gutter_font, ch, gutter_ch }));
        (ch, gutter_ch, font_epoch)
    })
}

#[inline(never)]
pub(super) fn sheet_size(win_w: f32, win_h: f32) -> SheetSize {
    let size = crate::dialog::DialogSize::Large;
    let w = size.width(win_w);
    let (ch, gutter_ch, font_epoch) = char_widths(CODE_FONT, GUTTER_FONT);
    SheetSize {
        w,
        max_dialog_h: size.height(win_h),
        top: size.top(win_h),
        hairline: border_width(0.5),
        metrics: Metrics { text_w: w - CODE_PL - CODE_PR - BAR_GUTTER, ch, gutter_ch, font_epoch },
    }
}

/// Which zones and fold rows the sheet shows, from what the call has and what the reader opened.
pub(super) struct Folds {
    pub(super) has_result: bool,
    pub(super) has_code: bool,
    pub(super) code_open: bool,
    pub(super) calls_row: bool,
    pub(super) calls_open: bool,
}

#[inline(never)]
pub(super) fn folds(prep: &PreparedDetails, code_wanted: bool, calls_wanted: bool) -> Folds {
    let has_result = !matches!(prep.shown, Shown::Nothing);
    let has_code = !prep.details.code.is_empty();
    let calls_row = has_result && prep.details.calls.len() >= 2;
    Folds {
        has_result,
        has_code,
        code_open: has_code && (!has_result || code_wanted),
        calls_row,
        calls_open: calls_row && calls_wanted,
    }
}

pub(super) struct Heights {
    pub(super) result: f32,
    pub(super) code: f32,
    /// The open `Calls` list's height, capped at two fifths of the sheet.
    pub(super) calls: Option<f32>,
    pub(super) result_natural: f32,
    pub(super) code_natural: f32,
}

#[inline(never)]
pub(super) fn heights(prep: &PreparedDetails, size: &SheetSize, f: &Folds, calls_natural: Option<f32>) -> Heights {
    let natural_h = |rows: usize| 2.0 * PAD_Y + rows as f32 * LINE_H;
    let folds = usize::from(f.has_result && f.has_code) + usize::from(f.calls_row);
    let avail = size.max_dialog_h - HEADER_H - size.hairline - folds as f32 * (FOLD_H + size.hairline);
    let calls = calls_natural.map(|h| h.min((avail * 0.4).floor()));
    let avail = avail - calls.map_or(0.0, |h| h + size.hairline);
    let result_natural = natural_h(prep.result_rows) + if matches!(prep.shown, Shown::Oversized { .. }) { OVERSIZED_BANNER_H } else { 0.0 };
    let code_natural = natural_h(prep.code_rows);
    let (result, code) = match (f.has_result, f.code_open) {
        (false, _) => (0.0, avail),
        (true, false) => (avail, 0.0),
        (true, true) => split_height(avail - size.hairline, result_natural, code_natural),
    };
    Heights { result, code, calls, result_natural, code_natural }
}

#[inline(never)]
pub(super) fn result_spec<'a>(prep: &'a PreparedDetails, size: &SheetSize, h: &Heights) -> ZoneSpec<'a> {
    let is_error = matches!(prep.shown, Shown::Error(_));
    ZoneSpec {
        dialog_w: size.w,
        max_h: h.result,
        natural_h: h.result_natural,
        gutter_w: prep.result_gutter_w,
        hairline: size.hairline,
        wrap: prep.result_cols,
        ch: size.metrics.ch,
        id: &prep.details.id,
        part: if is_error { "error" } else { "output" },
        region_label: if is_error { opencode_i18n::t!("ui.tool.execute.error") } else { opencode_i18n::t!("ui.tool.execute.output") },
        copy_text: prep.copy_text(),
        copy_label: if is_error { opencode_i18n::t!("ui.toolErrorCard.copyError") } else { opencode_i18n::t!("ui.tool.execute.copyOutput") },
        is_error,
        lines: prep.result_lines(),
    }
}

#[inline(never)]
pub(super) fn result_content<'a>(prep: &'a PreparedDetails, p: &Pal, session: &str, call_id: &str) -> ZoneContent<'a> {
    match &prep.shown {
        Shown::Nothing => unreachable!("has_result"),
        Shown::Error(lines) => ZoneContent::Ink { raw: lines.raw(), color: p.danger },
        Shown::Text(lines) => ZoneContent::Plain(lines.raw()),
        Shown::Json { lines, limit } if *limit <= MAX_SYNTAX_BYTES => ZoneContent::Syntax { raw: lines.raw(), lang: "json", limit: *limit },
        Shown::Json { lines, .. } => ZoneContent::Plain(lines.raw()),
        Shown::Tree { lines, .. } => ZoneContent::Tree(lines),
        Shown::Oversized { first, last, bytes, .. } => ZoneContent::Oversized(Box::new(OversizedZone {
            session: session.to_owned(),
            call_id: call_id.to_owned(),
            first: Rc::clone(first),
            last: Rc::clone(last),
            bytes: *bytes,
        })),
    }
}

#[inline(never)]
pub(super) fn code_spec<'a>(prep: &'a PreparedDetails, size: &SheetSize, h: &Heights) -> ZoneSpec<'a> {
    ZoneSpec {
        dialog_w: size.w,
        max_h: h.code,
        natural_h: h.code_natural,
        gutter_w: prep.code_gutter_w,
        hairline: size.hairline,
        wrap: prep.code_cols,
        ch: size.metrics.ch,
        id: &prep.details.id,
        part: "code",
        region_label: opencode_i18n::t!("ui.tool.execute.code"),
        copy_text: Rc::clone(&prep.details.code),
        copy_label: opencode_i18n::t!("ui.tool.execute.copyCode"),
        is_error: false,
        lines: Some(&prep.code_lines),
    }
}

#[inline(never)]
pub(super) fn code_content(d: &Details) -> ZoneContent<'_> {
    if d.code.len() <= MAX_SYNTAX_BYTES {
        return ZoneContent::Syntax { raw: &d.code, lang: "js", limit: d.code.len() };
    }
    ZoneContent::Plain(&d.code)
}

#[inline(never)]
pub(super) fn rule(key: &'static str, hairline: f32, p: &Pal) -> El {
    el().key(key).w_full().h(hairline).fill(p.border)
}

/// The body's clip goes on this child: on the card it would clip the card's own shadow too.
#[inline(never)]
pub(super) fn body_frame(p: &Pal, sp: &SheetPal, d: &Details, hairline: f32, close_btn: El) -> El {
    col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(RADIUS)
        .child(header_frame(p, sp, d, close_btn))
        .child(rule("head-rule", hairline, p))
}

#[inline(never)]
pub(super) fn close_button_face(p: &Pal) -> El {
    row()
        .key("close")
        .role("button")
        .label_static(opencode_i18n::t!("ui.common.close"))
        .help(opencode_i18n::t!("ui.common.close"))
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .hover_group_focus()
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .child(icon(&rune_theme_opencode::icons::CLOSE, 16.0).color(p.icon_muted).group_color(p.icon))
}

#[inline(never)]
fn header_frame(p: &Pal, sp: &SheetPal, d: &Details, close_btn: El) -> El {
    let named = calls::named(&d.calls).map(|c| {
        let ink = if c.failed { p.danger } else { p.muted };
        let mut call = row().key("named-call").gap(8.0).center_y().shrink().min_w(0.0)
            .child(text(c.tool.to_string()).font(TOOL_CODE).color(ink));
        if let Some(t) = c.title.as_deref() {
            call = call.child(text(t.to_owned()).font(TOOL_CODE).color(if c.failed { p.danger } else { p.faint }).truncate_fade().shrink().min_w(0.0));
        }
        call
    });
    let running = (d.error.is_none() && matches!(d.status, ToolStatus::Running | ToolStatus::Pending)).then(|| {
        row().key("status-running").gap(5.0).center_y()
            .child(activity_ring_sized(p, 13.0))
            .child(text(opencode_i18n::t!("ui.tool.execute.running")).font(STATUS_FONT).color(p.muted))
    });

    row()
        .key("header").w_full().h(HEADER_H).pl(12.0).pr(9.0).gap(10.0).center_y().fill(sp.chrome)
        .child(text(opencode_i18n::t!("ui.tool.execute")).key("title").font(TITLE_FONT).color(p.text))
        .children(named)
        .children(running)
        .child(el().grow(1.0))
        .child(close_btn)
}

/// A `Code` or `Calls` row: a chevron and its label. The caller attaches the toggle.
#[inline(never)]
pub(super) fn fold_face(p: &Pal, sp: &SheetPal, key: &'static str, label: &'static str, open: bool) -> El {
    let glyph = if open { &rune_theme_opencode::icons::CHEVRON_DOWN } else { &rune_theme_opencode::icons::CHEVRON_RIGHT };
    row()
        .key(key).role("button").expanded(open).label_static(label)
        .w_full().h(FOLD_H).px(12.0).gap(8.0).center_y().fill(sp.chrome)
        .focus_default(p).hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
        .child(el().w(14.0).center().child(icon(glyph, 12.0).color(p.icon_muted)))
        .child(text(label).font(STATUS_FONT).color(p.text))
}

/// The scrim and the sheet card. The caller makes the card modal.
#[inline(never)]
pub(super) fn sheet_frame(sp: &SheetPal, win_w: f32, size: &SheetSize, reduced_motion: bool, body: El) -> (El, El) {
    let scrim_t = crate::dialog::scrim_transition();
    let sheet_t = if reduced_motion { scrim_t } else { crate::dialog::transition() };
    let sheet = col()
        .key("execute-dialog")
        .role("dialog")
        .label_static(opencode_i18n::t!("ui.tool.execute"))
        .absolute(((win_w - size.w) * 0.5).max(0.0), size.top)
        .w(size.w)
        .max_h(size.max_dialog_h)
        .radius(RADIUS)
        .fill(sp.chrome)
        .elevate(sp.elevation)
        .motion(Spring::NONE)
        .transition(sheet_t)
        .raise()
        .child(body);
    let scrim = el().key("execute-scrim").absolute(0.0, 0.0).w_full().h_full().fill(sp.scrim).transition(scrim_t);
    (scrim, sheet)
}