//! Execute's View code sheet (`ExecuteDetails`): an Editor Sheet (`10 pt` corners, `38 pt` header
//! with exception-only status, continuous `36 pt` left gutter rail with `1, 2…` on code, `↪` on
//! split >4 KB continuation chunks, and `→` / `!` on output/error, horizontal scroll, independent
//! per-zone scrolling, top-right hover-reveal copy icon with soft backdrop, and passive
//! triple-click-to-copy). Escape or a click outside closes it.

use std::borrow::Cow;
use std::rc::Rc;

use opencode_kit::model::{Message, Part, ToolStatus};
use rune::{
    Color, Cx, Direction, El, GrowthSpec, Key, KeyEvent, Shadow, Span, Spring, SpringPair,
    TextStyle, Transition, Tx, col, el, icon, row, text,
};

use super::Call;
use super::diff::{Side, expand_tabs, syntax};
use super::log::Excerpt;
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::scroller::{Bar, GUTTER as BAR_GUTTER, border_width, native_bar, scroller};
use crate::style::{
    CODE, HOVER_FADE, INSTANT, UI, UI_MED, activity_ring_sized, align_baseline, hover_none,
    readable,
};

const RADIUS: f32 = 10.0;
const HEADER_H: f32 = 38.0;
const GUTTER_MIN_W: f32 = 36.0;
const LINE_H: f32 = 22.0;
const PAD_Y: f32 = 7.0;
const OVERSIZED_BANNER_H: f32 = 28.0;
const CODE_PL: f32 = 14.0;
const CODE_PR: f32 = 38.0;

const MAX_JSON_FORMAT_BYTES: usize = 256 * 1024;
const MAX_SYNTAX_BYTES: usize = 64 * 1024;
const MAX_SHAPED_LINE_BYTES: usize = 4096;
const VIRTUAL_LINES: usize = 120;

const TITLE_FONT: TextStyle = TextStyle::new(13.5, 530.0).lh(18.0).tracking(-0.08);
const STATUS_FONT: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const CODE_FONT: TextStyle = CODE.lh(LINE_H);
const GUTTER_FONT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(LINE_H);

/// The key in [`TimelineHost::expanded`] that holds the dialog open on call `id` of `session`.
pub fn key(session: &str, id: &str) -> String {
    format!("execute-details:{session}:{id}")
}

/// Closes the open Execute sheet on unmodified Escape before session-level Escape handlers run.
pub fn on_key<S: TimelineHost>(s: &mut S, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if ev.key != Key::Escape || ev.mods.shift || ev.mods.ctrl || ev.mods.alt || ev.mods.cmd {
        return false;
    }
    if !s.expanded().iter().any(|k| k.starts_with("execute-details:")) {
        return false;
    }
    s.expanded_mut().retain(|k| !k.starts_with("execute-details:"));
    true
}

/// What the dialog shows, read from the call.
struct Details {
    id: String,
    code: String,
    output: String,
    error: Option<String>,
    status: ToolStatus,
}

/// Calibrated Editor Sheet surface tokens across Default (`oc-2`) and custom themes. Every zone
/// and gutter fill is resolved opaque so `sticky_left` rails and hover copy backdrops never bleed.
struct SheetPal {
    scrim: Color,
    bg: Color,
    gutter: Color,
    gutter_rule: Color,
    err_bg: Color,
    err_gutter: Color,
    err_gutter_rule: Color,
    elevation: [Shadow; 4],
}

impl SheetPal {
    fn new(p: &Pal) -> Self {
        let mixer = if p.dark { Color::WHITE } else { Color::BLACK };
        let bg = p.code_bg;
        let gutter = crate::palette::over(bg, mixer, if p.dark { 0.035 } else { 0.03 });
        let gutter_rule = opencode_ui::palette::flat(if p.forced { p.border } else { p.border_muted }, gutter);
        let err_bg = opencode_ui::palette::over(bg, p.danger, if p.dark { 0.10 } else { 0.06 });
        let err_gutter = opencode_ui::palette::over(err_bg, p.danger, if p.dark { 0.08 } else { 0.06 });
        let err_rule = p.danger_border.alpha(if p.forced { 0.80 } else { 0.45 });
        Self {
            scrim: p.scrim.alpha((p.scrim.a * 0.65).clamp(0.18, 0.45)),
            bg,
            gutter,
            gutter_rule,
            err_bg,
            err_gutter,
            err_gutter_rule: opencode_ui::palette::flat(err_rule, err_gutter),
            elevation: p.overlay,
        }
    }
}

/// Independent per-zone scroll height budgets inside `max_dialog_h`.
///
/// When only Code is present (`second_natural` is `None`), Code gets the full body budget.
/// When one zone fits within half of the available body height, it takes its exact natural height
/// and the sibling gets all remaining height (`avail - short`) with no artificial cap, avoiding
/// any height jump when a running script finishes with a short result. Only when both zones exceed
/// `half` do they split `avail` evenly.
fn zone_height_budget(
    max_dialog_h: f32,
    hairline: f32,
    code_natural: f32,
    second_natural: Option<f32>,
) -> (f32, f32) {
    let min_zone = LINE_H + 2.0 * PAD_Y;
    let Some(on) = second_natural else {
        return ((max_dialog_h - HEADER_H - hairline).max(min_zone), 0.0);
    };
    let avail = (max_dialog_h - HEADER_H - 2.0 * hairline).max(2.0 * min_zone);
    let half = (avail * 0.5).floor();
    if code_natural <= half {
        (code_natural, (avail - code_natural).max(min_zone))
    } else if on <= half {
        ((avail - on).max(min_zone), on)
    } else {
        (half, avail - half)
    }
}

/// Counts `(physical_lines, visual_rows)` in `raw`, splitting any physical line longer than
/// [`MAX_SHAPED_LINE_BYTES`] on UTF-8 char boundaries so oversized single-line payloads wrap into
/// readable continuation rows without dropping bytes.
fn line_counts(raw: &str) -> (usize, usize) {
    let (mut phys, mut vis) = (0usize, 0usize);
    for line in raw.split('\n') {
        phys += 1;
        if line.len() <= MAX_SHAPED_LINE_BYTES {
            vis += 1;
        } else {
            let mut cur = 0;
            while cur < line.len() {
                let next = line.floor_char_boundary((cur + MAX_SHAPED_LINE_BYTES).min(line.len()));
                cur = if next > cur { next } else { line.ceil_char_boundary(cur + 1) };
                vis += 1;
            }
        }
    }
    (phys, vis)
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

/// The open dialog, over the whole window: a scrim, and the Editor Sheet dialog.
pub fn overlay<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    let Some(open) = s.expanded().iter().find(|k| k.starts_with("execute-details:")).cloned() else { return Vec::new() };
    let Some((session, id)) = open.trim_start_matches("execute-details:").split_once(':') else { return Vec::new() };
    let Some(d) = s.with_transcript(session, |t| find(t, id)).flatten() else { return Vec::new() };
    let [win_w, win_h] = cx.layout_size("zoomed").or_else(|| cx.layout_size("window")).unwrap_or([1280.0, 820.0]);
    let size = crate::dialog::DialogSize::Large;
    let (w, max_dialog_h) = (size.width(win_w), size.height(win_h));
    let (sp, hairline) = (SheetPal::new(p), border_width(0.5));
    let close = move |s: &mut S| s.expanded_mut().retain(|k| !k.starts_with("execute-details:"));

    let (formatted_out, json_bytes) = if d.error.is_none() && !d.output.is_empty() && d.output.len() <= MAX_JSON_FORMAT_BYTES {
        format_execute_output(&d.output)
    } else {
        (String::new(), None)
    };
    let shown_out = if formatted_out.is_empty() { d.output.as_str() } else { formatted_out.as_str() };

    let natural_rows_h = |vis_rows: usize| 2.0 * PAD_Y + vis_rows as f32 * LINE_H;
    let (code_phys, code_vis) = line_counts(&d.code);
    let code_natural = natural_rows_h(code_vis);

    let (second_phys, second_natural) = match &d.error {
        Some(e) => {
            let (phys, vis) = line_counts(e);
            (phys, Some(natural_rows_h(vis)))
        }
        None if !shown_out.is_empty() => match Excerpt::new(shown_out) {
            Excerpt::Whole(t) => {
                let (phys, vis) = line_counts(t);
                (phys, Some(natural_rows_h(vis)))
            }
            Excerpt::Ends { first, last, .. } => {
                let (_, vis_first) = line_counts(first);
                let (_, vis_last) = line_counts(last);
                (1, Some(OVERSIZED_BANNER_H + natural_rows_h(vis_first + 1 + vis_last)))
            }
        },
        None => (0, None),
    };

    // One shared gutter width across Code and Output/Error (`>= 36 pt`) so the vertical divider
    // runs in a single unbroken column from header to bottom edge.
    let digits = code_phys.max(second_phys).to_string().len();
    let gutter_ch = rune::text::measure("0", &[], GUTTER_FONT, None).0;
    let gutter_w = (12.0 + gutter_ch * digits.max(1) as f32).max(GUTTER_MIN_W);

    let (code_max_h, out_max_h) = zone_height_budget(max_dialog_h, hairline, code_natural, second_natural);

    // The clip goes on a child: on the card it would clip the card's own shadow too.
    let mut body = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(RADIUS)
        .child(build_header(p, &sp, &d, close))
        .child(el().key("head-rule").w_full().h(hairline).fill(p.border))
        .child(zone(
            s,
            p,
            &sp,
            ZoneSpec {
                dialog_w: w, max_h: code_max_h, natural_h: code_natural, gutter_w, hairline,
                id: &d.id, part: "code", region_label: opencode_i18n::t!("ui.tool.execute.code"),
                copy_text: &d.code, copy_label: opencode_i18n::t!("ui.tool.execute.copyCode"),
                lead_glyph: None, is_error: false,
            },
            ZoneContent::Text { raw: &d.code, lang: (d.code.len() <= MAX_SYNTAX_BYTES).then_some(("js", d.code.len())), ink: None },
        ));

    if let Some((err, nat_h)) = d.error.as_ref().zip(second_natural) {
        body = body.child(el().key("zone-rule").w_full().h(hairline).fill(p.border)).child(zone(
            s,
            p,
            &sp,
            ZoneSpec {
                dialog_w: w, max_h: out_max_h, natural_h: nat_h, gutter_w, hairline,
                id: &d.id, part: "error", region_label: opencode_i18n::t!("ui.tool.execute.error"),
                copy_text: err, copy_label: opencode_i18n::t!("ui.toolErrorCard.copyError"),
                lead_glyph: Some("!"), is_error: true,
            },
            ZoneContent::Text { raw: err, lang: None, ink: Some(p.danger) },
        ));
    } else if let Some(nat_h) = second_natural {
        let content = match Excerpt::new(shown_out) {
            Excerpt::Whole(whole) => {
                let short_scalar = json_bytes.is_none() && second_phys <= 2 && whole.len() <= 64;
                let lang = json_bytes.filter(|&n| n <= MAX_SYNTAX_BYTES).map(|n| ("json", n));
                ZoneContent::Text { raw: whole, lang, ink: short_scalar.then_some(p.term_fg) }
            }
            Excerpt::Ends { first, last, bytes } => ZoneContent::Oversized {
                session: session.to_owned(), call_id: id.to_owned(), first: first.to_owned(), last: last.to_owned(), bytes,
            },
        };
        body = body.child(el().key("zone-rule").w_full().h(hairline).fill(p.border)).child(zone(
            s,
            p,
            &sp,
            ZoneSpec {
                dialog_w: w, max_h: out_max_h, natural_h: nat_h, gutter_w, hairline,
                id: &d.id, part: "output", region_label: opencode_i18n::t!("ui.tool.execute.output"),
                copy_text: shown_out, copy_label: opencode_i18n::t!("ui.tool.execute.copyOutput"),
                lead_glyph: Some("→"), is_error: false,
            },
            content,
        ));
    }

    let fade = SpringPair::new(Spring::new(0.15, 0.0), Spring::new(0.12, 0.0));
    let scrim_t = Transition::opacity().springs(fade);
    let sheet_t = if s.reduced_motion() {
        Transition::opacity().springs(fade)
    } else {
        Transition::scale(0.96).springs(fade)
    };

    let sheet = col()
        .key("execute-dialog")
        .role("dialog")
        .label_static(opencode_i18n::t!("ui.tool.execute"))
        .absolute(((win_w - w) * 0.5).max(0.0), size.top(win_h))
        .w(w)
        .max_h(max_dialog_h)
        .radius(RADIUS)
        .fill(sp.bg)
        .elevate(sp.elevation)
        .motion(Spring::NONE)
        .transition(sheet_t)
        .modal(true, close)
        .raise()
        .child(body);

    let scrim = el().key("execute-scrim").absolute(0.0, 0.0).w_full().h_full().fill(sp.scrim).transition(scrim_t);
    vec![scrim, sheet]
}

fn build_header<S: TimelineHost>(p: &Pal, sp: &SheetPal, d: &Details, close: impl Fn(&mut S) + 'static) -> El {
    let exception = if d.error.is_some() {
        Some(
            row().key("status-failed").gap(5.0).center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(p.danger))
                .child(text(opencode_i18n::t!("ui.toolErrorCard.failed")).font(STATUS_FONT).color(p.danger)),
        )
    } else if matches!(d.status, ToolStatus::Running | ToolStatus::Pending) {
        Some(
            row().key("status-running").gap(5.0).center_y()
                .child(activity_ring_sized(p, 13.0))
                .child(text(opencode_i18n::t!("ui.tool.execute.running")).font(STATUS_FONT).color(p.muted)),
        )
    } else {
        None
    };

    row()
        .key("header").w_full().h(HEADER_H).pl(12.0).pr(9.0).gap(8.0).center_y().fill(sp.gutter)
        .child(text(opencode_i18n::t!("ui.tool.execute")).key("title").font(TITLE_FONT).color(p.text))
        .children(exception)
        .child(el().grow(1.0))
        .child(
            row()
                .key("close").role("button").label_static(opencode_i18n::t!("ui.common.close"))
                .help(opencode_i18n::t!("ui.common.close")).size(20.0, 20.0).center().radius(4.0)
                .focus_default(p).hover_group_focus().hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
                .on_press_tx(move |s: &mut S, _: &mut Tx| {
                    close(s);
                })
                .child(icon(&rune_theme_opencode::icons::CLOSE, 16.0).color(p.icon_muted).group_color(p.icon)),
        )
}

struct ZoneSpec<'a> {
    dialog_w: f32,
    max_h: f32,
    natural_h: f32,
    gutter_w: f32,
    hairline: f32,
    id: &'a str,
    part: &'static str,
    region_label: &'static str,
    copy_text: &'a str,
    copy_label: &'static str,
    lead_glyph: Option<&'static str>,
    is_error: bool,
}

enum ZoneContent<'a> {
    Text { raw: &'a str, lang: Option<(&'static str, usize)>, ink: Option<Color> },
    Oversized { session: String, call_id: String, first: String, last: String, bytes: usize },
}

fn zone<S: TimelineHost>(s: &S, p: &Pal, sp: &SheetPal, spec: ZoneSpec<'_>, content: ZoneContent<'_>) -> El {
    let band_bg = if spec.is_error { sp.err_bg } else { sp.bg };
    let rail_bg = if spec.is_error { sp.err_gutter } else { sp.gutter };
    let rail_rule = if spec.is_error { sp.err_gutter_rule } else { sp.gutter_rule };
    let num_ink = if spec.is_error { p.danger } else { p.faint };
    let layout = LineLayout {
        dialog_w: spec.dialog_w, gutter_w: spec.gutter_w, hairline: spec.hairline,
        rail_bg, rail_rule, num_ink, lead_glyph: spec.lead_glyph, sticky_gutter: false,
    };

    let overflows_y = spec.natural_h - spec.max_h > 0.5;
    let copy_right = BAR_GUTTER + 2.0;
    let bg_right = if overflows_y { -(copy_right - BAR_GUTTER) } else { -copy_right };

    let copy_key = format!("copy-execute-{}-{}", spec.id, spec.part);
    let done = crate::copied::is_copied(s, &copy_key);
    let tip = if done { opencode_i18n::t!("ui.message.copied") } else { spec.copy_label };

    let rail_underlay = el()
        .key("rail-bg").pin(Some(0.0), Some(0.0), None, Some(0.0)).w(spec.gutter_w).fill(rail_bg).inert()
        .child(el().pin(None, Some(0.0), Some(0.0), Some(0.0)).w(spec.hairline).fill(rail_rule).inert());

    let (top_banner, scroll_body, viewport_max_h, overflows_x, allow_triple) = match content {
        ZoneContent::Text { raw, lang, ink } => {
            let (rows, min_w) = build_lines::<S>(p, raw, lang, ink, layout);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Oversized { session, call_id, first, last, bytes } => {
            let banner = oversized_banner::<S>(p, &session, &call_id, bytes, layout);
            let (rows, min_w) = build_oversized_preview(p, &first, &last, layout);
            let vp_h = (spec.max_h - OVERSIZED_BANNER_H).max(LINE_H + 2.0 * PAD_Y);
            (Some(banner), rows, vp_h, min_w - spec.dialog_w > 0.5, false)
        }
    };

    let mut viewport = col()
        .w_full().max_h(viewport_max_h).shrink().min_h(0.0)
        .focusable(true).tab_index(-1).no_focus_ring().role("region").label_static(spec.region_label);

    if allow_triple {
        let (copy_key, copied) = (copy_key.clone(), spec.copy_text.to_owned());
        viewport = viewport.on_any_press(move |s: &mut S, btn, pe, tx| {
            let inside = (0.0..=pe.w).contains(&pe.x) && (0.0..=pe.h).contains(&pe.y);
            let on_copy_btn = pe.x >= pe.w - (copy_right + 26.0) && pe.y <= 32.0;
            let on_v_bar = overflows_y && pe.x >= pe.w - BAR_GUTTER;
            let on_h_bar = overflows_x && pe.x >= spec.gutter_w && pe.y >= pe.h - BAR_GUTTER;
            if !inside || on_copy_btn || on_v_bar || on_h_bar {
                tx.live_only();
                return;
            }
            crate::copied::observe_zone_press(s, &copy_key, btn, [pe.window_x, pe.window_y], &copied, tx);
        });
    }

    let scroll_key = format!("execute-scroll-{}-{}", spec.id, spec.part);
    let scrolled = scroller(scroll_key)
        .scroll_xy()
        .horizontal_track_offset(spec.gutter_w, 0.0)
        .bar(Bar::Styled(native_bar(p)))
        .build::<S>(p, viewport, scroll_body);

    let copied = spec.copy_text.to_owned();
    let button = row()
        .key("copy").role("button").label(tip).help(tip).help_above().help_open(done)
        .size(24.0, 24.0).center().radius(6.0)
        .focus_default(p).hover_group_focus().hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
        .on_press_tx({
            let copy_key = copy_key.clone();
            move |s: &mut S, tx: &mut Tx| {
                tx.copy(copied.clone());
                crate::copied::mark_copied(s, copy_key.clone(), tx);
            }
        })
        .child(crate::copied::glyph(s, &copy_key, 14.0, if done { p.success } else { p.icon_muted }));

    let backdrop = el()
        .key("copy-bg").pin(Some(-28.0), Some(-6.0), Some(bg_right), Some(-6.0))
        .clip_fade_linear(28.0, 0.0, 0.0, 6.0).inert()
        .child(el().w_full().h_full().fill(band_bg));
    let idle = if done || hover_none() { 1.0 } else { 0.0 };
    let copy_holder = el()
        .key("copy-holder").size(24.0, 24.0).pin(None, Some(6.0), Some(copy_right), None)
        .group_opacity(idle, 1.0).child(backdrop).child(button);

    col()
        .key(spec.part).dir(Direction::Ltr).w_full().fill(band_bg)
        .hover_group_focus().hover_motion(HOVER_FADE, HOVER_FADE)
        .child(rail_underlay)
        .children(top_banner)
        .child(scrolled)
        .child(copy_holder)
}

#[derive(Clone, Copy)]
struct LineLayout {
    dialog_w: f32,
    gutter_w: f32,
    hairline: f32,
    rail_bg: Color,
    rail_rule: Color,
    num_ink: Color,
    lead_glyph: Option<&'static str>,
    sticky_gutter: bool,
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
        .key(format!("l-{idx}")).w_full().h(LINE_H).items_start()
        .child(gutter_cell(layout, vrow.mark))
        .child(row().key("c").h(LINE_H).pl(CODE_PL).pr(CODE_PR).center_y().child(readable(p, text(shown).font(CODE_FONT).color(base_ink).spans(spans).nowrap())))
}

fn build_lines<S: TimelineHost>(
    p: &Pal,
    raw: &str,
    lang: Option<(&'static str, usize)>,
    ink: Option<Color>,
    layout: LineLayout,
) -> (El, f32) {
    let theme = syntax(p);
    let paint = lang.map(|(l, limit)| {
        let prefix = &raw[..raw.floor_char_boundary(limit.min(raw.len()))];
        (Side(rune_kit::syntax::highlight(Some(l), prefix)), limit)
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
        .virtual_rows(count, LINE_H, move |_: &S, idx| Cow::Owned(format!("l-{idx}")), move |_: &S, idx| {
            let paint_ref = paint.as_ref().map(|(side, limit)| (side, &theme, *limit));
            shape_visual_row(&pal, &raw_rc, vrows[idx], paint_ref, ink, layout, idx)
        })
        .virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25);
    (el, min_w)
}

fn oversized_banner<S: TimelineHost>(p: &Pal, session: &str, call_id: &str, bytes: usize, layout: LineLayout) -> El {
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
                .on_press_tx(move |s: &mut S, tx| s.save_tool_output(&session, &call_id, tx))
                .child(text(save).font(UI_MED).color(p.text)),
        )
}

fn build_oversized_preview(p: &Pal, first: &str, last: &str, layout: LineLayout) -> (El, f32) {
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

/// Pretty-prints compact JSON results from Code Mode `execute` output while preserving any
/// trailing `Warnings:` / `Logs:` section (`packages/util/src/execute-output.ts`), returning
/// the byte length of the JSON prefix when valid JSON was formatted.
fn format_execute_output(output: &str) -> (String, Option<usize>) {
    let split_at = output.find("\n\nWarnings:\n").into_iter().chain(output.find("\n\nLogs:\n")).min();
    let (result, rest) = match split_at {
        Some(at) => (&output[..at], Some(output[at..].trim())),
        None => (output, None),
    };
    let pretty = (result.starts_with('{') || result.starts_with('['))
        .then(|| serde_json::from_str::<serde_json::Value>(result).ok())
        .flatten()
        .and_then(|v| serde_json::to_string_pretty(&v).ok());
    let json_len = pretty.as_ref().map(String::len);
    let head = pretty.as_deref().unwrap_or(result);
    let text = match rest {
        Some(r) => format!("{head}\n\n{r}"),
        None => head.to_owned(),
    };
    (text, json_len)
}

fn is_viewable_execute(part: &Part) -> Option<&str> {
    match part {
        Part::Tool { id, name, status, input, .. }
            if name == "execute"
                && *status != ToolStatus::Pending
                && !input["code"].as_str().unwrap_or("").trim_end().is_empty() =>
        {
            Some(id.as_str())
        }
        _ => None,
    }
}

/// Whether parent `execute` call `id` has finished streaming non-empty code (`canViewExecuteCode`,
/// `packages/session-ui/src/timeline-next/tools/script.tsx:52-56`, `opencode#67515`).
/// Indexed once per `(source_id, session, transcript_version)` so groups with dozens of flattened
/// Code Mode calls pay `O(1)` per lookup instead of `O(calls × messages)`.
pub(super) fn can_view_code<S: TimelineHost>(s: &S, session: &str, id: &str) -> bool {
    type Entry = ((u64, String), u64, std::collections::HashSet<String>);
    const KEPT: usize = 4;
    thread_local! {
        static VIEWABLE: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let source = s.transcript_source_id();
    let Some(ver) = s.transcript_version(session).filter(|_| source != 0) else {
        return s.with_transcript(session, |t| {
            t.messages.iter().rev().any(|m| {
                let a = match m {
                    Message::Assistant(a) => a,
                    Message::Note { step, .. } => step,
                    _ => return false,
                };
                a.parts.iter().any(|part| is_viewable_execute(part) == Some(id))
            })
        }).unwrap_or(false);
    };
    if let Some(hit) = VIEWABLE.with_borrow_mut(|cache| {
        let pos = cache.iter().position(|((src, sid), _, _)| *src == source && sid == session)?;
        if cache[pos].1 == ver {
            let hit = cache[pos].2.contains(id);
            if pos + 1 < cache.len() {
                let entry = cache.remove(pos);
                cache.push(entry);
            }
            return Some(hit);
        }
        cache.remove(pos);
        None
    }) {
        return hit;
    }
    let Some(ids) = s.with_transcript(session, |t| {
        let mut set = std::collections::HashSet::new();
        for m in &t.messages {
            let a = match m {
                Message::Assistant(a) => a,
                Message::Note { step, .. } => step,
                _ => continue,
            };
            for part in &a.parts {
                if let Some(exec_id) = is_viewable_execute(part) {
                    set.insert(exec_id.to_owned());
                }
            }
        }
        set
    }) else {
        return false;
    };
    let hit = ids.contains(id);
    VIEWABLE.with_borrow_mut(|cache| {
        cache.retain(|((src, sid), _, _)| !(*src == source && sid == session));
        if cache.len() >= KEPT {
            cache.remove(0);
        }
        cache.push(((source, session.to_owned()), ver, ids));
    });
    hit
}

/// Call `id` of the transcript, as the dialog shows it.
fn find(t: &opencode_kit::model::Transcript, id: &str) -> Option<Details> {
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
    t.messages.iter().find_map(|m| {
        let a = match m {
            Message::Assistant(a) => a,
            Message::Note { step, .. } => step,
            _ => return None,
        };
        a.parts.iter().find_map(|part| match part {
            Part::Tool { id: i, name, status, input, metadata, .. } if i == id => {
                let c = Call { id, name, status, input, metadata };
                let error = super::execute::error(&c).map(|e| norm(&e));
                let output = if *status != ToolStatus::Completed || error.is_some() {
                    String::new()
                } else {
                    let t = norm(&super::plain::clean(super::output(&c))).trim_end().to_owned();
                    if t.is_empty() || t == "undefined" { String::new() } else { t }
                };
                let code = norm(input["code"].as_str().unwrap_or("")).trim_end().to_owned();
                Some(Details { id: id.to_owned(), code, output, error, status: status.clone() })
            }
            _ => None,
        })
    })
}