//! The sheet's zones: a scrolling band of rows with an optional gutter rail, a hover-reveal copy
//! button and passive triple-click-to-copy, plus the surface tokens every zone paints with.

use std::rc::Rc;

use rune::{Color, Direction, El, Shadow, col, el};

use super::lines::{LineLayout, PreparedLines, build_lines, build_oversized_preview, oversized_banner};
use super::tree::{TreeLine, build_tree_lines};
use super::{LINE_H, OVERSIZED_BANNER_H, PAD_Y};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::scroller::{Bar, GUTTER as BAR_GUTTER, native_bar, scroller};
use crate::style::{HOVER_FADE, hover_none};

/// Calibrated Editor Sheet surface tokens across Default (`oc-2`) and custom themes. Every zone
/// and gutter fill is resolved opaque so `sticky_left` rails and hover copy backdrops never bleed.
pub(super) struct SheetPal {
    pub(super) scrim: Color,
    pub(super) bg: Color,
    pub(super) chrome: Color,
    pub(super) gutter_rule: Color,
    pub(super) err_bg: Color,
    pub(super) err_gutter: Color,
    pub(super) err_gutter_rule: Color,
    pub(super) elevation: [Shadow; 4],
}

impl SheetPal {
    pub(super) fn new(p: &Pal) -> Self {
        let mixer = if p.dark { Color::WHITE } else { Color::BLACK };
        let bg = p.code_bg;
        let chrome = crate::palette::over(bg, mixer, if p.dark { 0.035 } else { 0.03 });
        let gutter_rule = opencode_ui::palette::flat(if p.forced { p.border } else { p.border_muted }, chrome);
        let err_bg = opencode_ui::palette::over(bg, p.danger, if p.dark { 0.10 } else { 0.06 });
        let err_gutter = opencode_ui::palette::over(err_bg, p.danger, if p.dark { 0.08 } else { 0.06 });
        let err_rule = p.danger_border.alpha(if p.forced { 0.80 } else { 0.45 });
        Self {
            scrim: p.scrim.alpha((p.scrim.a * 0.65).clamp(0.18, 0.45)),
            bg,
            chrome,
            gutter_rule,
            err_bg,
            err_gutter,
            err_gutter_rule: opencode_ui::palette::flat(err_rule, err_gutter),
            elevation: p.overlay,
        }
    }
}

/// Splits `avail` between two stacked zones. One that fits within half takes its exact natural
/// height and the other gets all the rest, so a short result never leaves the code cramped (and
/// the reverse); only when both exceed `half` do they split evenly.
pub(super) fn split_height(avail: f32, first_natural: f32, second_natural: f32) -> (f32, f32) {
    let min_zone = LINE_H + 2.0 * PAD_Y;
    let avail = avail.max(2.0 * min_zone);
    let half = (avail * 0.5).floor();
    if first_natural <= half {
        return (first_natural, (avail - first_natural).max(min_zone));
    }
    if second_natural <= half {
        return ((avail - second_natural).max(min_zone), second_natural);
    }
    (half, avail - half)
}

pub(super) struct ZoneSpec<'a> {
    pub(super) dialog_w: f32,
    pub(super) max_h: f32,
    pub(super) natural_h: f32,
    /// `0.0` draws no rail: the rows start at the band's left padding, as a console does.
    pub(super) gutter_w: f32,
    pub(super) hairline: f32,
    pub(super) wrap: usize,
    pub(super) ch: f32,
    pub(super) id: &'a str,
    pub(super) part: &'static str,
    pub(super) region_label: &'static str,
    pub(super) copy_text: Rc<str>,
    pub(super) copy_label: &'static str,
    pub(super) is_error: bool,
    pub(super) lines: Option<&'a PreparedLines>,
}

pub(super) struct OversizedZone {
    pub(super) session: String,
    pub(super) call_id: String,
    pub(super) first: Rc<str>,
    pub(super) last: Rc<str>,
    pub(super) bytes: usize,
}

pub(super) enum ZoneContent<'a> {
    Plain(&'a str),
    Syntax { raw: &'a str, lang: &'static str, limit: usize },
    Ink { raw: &'a str, color: Color },
    Oversized(Box<OversizedZone>),
    Tree(&'a Rc<[TreeLine]>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ZoneContent<'_>>() == 48);

pub(super) fn zone<S: TimelineHost>(s: &S, p: &Pal, sp: &SheetPal, spec: ZoneSpec<'_>, content: ZoneContent<'_>) -> El {
    let f = zone_faces(p, sp, &spec);
    let copy_key = format!("copy-execute-{}-{}", spec.id, spec.part);
    let done = crate::copied::is_copied(s, &copy_key);

    let assistive = s.assistive();
    let (top_banner, scroll_body, viewport_max_h, overflows_x, allow_triple) = match content {
        ZoneContent::Plain(raw) => {
            let (rows, min_w) = build_lines::<S>(p, raw, None, None, f.layout, spec.lines, assistive);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Syntax { raw, lang, limit } => {
            let (rows, min_w) = build_lines::<S>(p, raw, Some((lang, limit)), None, f.layout, spec.lines, assistive);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Ink { raw, color } => {
            let (rows, min_w) = build_lines::<S>(p, raw, None, Some(color), f.layout, spec.lines, assistive);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Tree(lines) => {
            let (rows, min_w) = build_tree_lines::<S>(p, lines, f.layout, assistive);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Oversized(ov) => {
            let banner = oversized_banner::<S>(p, &ov.session, &ov.call_id, ov.bytes, f.layout);
            let (rows, min_w) = build_oversized_preview(p, &ov.first, &ov.last, f.layout, assistive);
            let vp_h = (spec.max_h - OVERSIZED_BANNER_H).max(LINE_H + 2.0 * PAD_Y);
            (Some(banner), rows, vp_h, min_w - spec.dialog_w > 0.5, false)
        }
    };

    let mut viewport = viewport_face(viewport_max_h, spec.region_label);
    if allow_triple {
        let (copy_key, copied) = (copy_key.clone(), Rc::clone(&spec.copy_text));
        let (copy_right, overflows_y, gutter_w) = (f.copy_right, f.overflows_y, spec.gutter_w);
        viewport = viewport.on_any_press(move |s: &mut S, btn, pe, tx| {
            let inside = (0.0..=pe.w).contains(&pe.x) && (0.0..=pe.h).contains(&pe.y);
            let on_copy_btn = pe.x >= pe.w - (copy_right + 26.0) && pe.y <= 32.0;
            let on_v_bar = overflows_y && pe.x >= pe.w - BAR_GUTTER;
            let on_h_bar = overflows_x && pe.x >= gutter_w && pe.y >= pe.h - BAR_GUTTER;
            if !inside || on_copy_btn || on_v_bar || on_h_bar {
                tx.live_only();
                return;
            }
            crate::copied::observe_zone_press(s, &copy_key, btn, [pe.window_x, pe.window_y], &copied, tx);
        });
    }

    let scrolled = scroller(format!("execute-scroll-{}-{}", spec.id, spec.part))
        .scroll_xy()
        .horizontal_track_offset(spec.gutter_w)
        .bar(Bar::Styled(native_bar(p)))
        .build::<S>(p, viewport, scroll_body);

    let glyph = crate::copied::glyph(s, &copy_key, 14.0, if done { p.success } else { p.icon_muted });
    let copied = spec.copy_text;
    let button = crate::copied::icon_button_with::<S>(
        p,
        "copy",
        copy_key,
        done,
        spec.copy_label,
        true,
        glyph,
        move |_| Some(copied.as_ref().to_owned()),
    )
    .hover_group_focus();

    let holder = copy_holder(&f, done, button);
    zone_frame(spec.part, f, top_banner, scrolled, holder)
}

/// The surface a zone paints with, from its spec: row layout, band colour, the gutter rail and
/// where the copy button sits beside the scrollbar.
struct ZoneFaces {
    layout: LineLayout,
    band_bg: Color,
    copy_right: f32,
    bg_right: f32,
    overflows_y: bool,
    rail_w: f32,
    rail_bg: Color,
    rail_rule: Color,
    hairline: f32,
}

#[inline(never)]
fn zone_faces(p: &Pal, sp: &SheetPal, spec: &ZoneSpec<'_>) -> ZoneFaces {
    let band_bg = if spec.is_error { sp.err_bg } else { sp.bg };
    let rail_bg = if spec.is_error { sp.err_gutter } else { sp.chrome };
    let rail_rule = if spec.is_error { sp.err_gutter_rule } else { sp.gutter_rule };
    let num_ink = if spec.is_error { p.danger } else { p.faint };
    let overflows_y = spec.natural_h - spec.max_h > 0.5;
    let copy_right = BAR_GUTTER + 2.0;
    ZoneFaces {
        layout: LineLayout {
            dialog_w: spec.dialog_w, gutter_w: spec.gutter_w, hairline: spec.hairline,
            rail_bg, rail_rule, num_ink, sticky_gutter: false, wrap_cols: Some(spec.wrap), ch: spec.ch,
        },
        band_bg,
        copy_right,
        bg_right: if overflows_y { -(copy_right - BAR_GUTTER) } else { -copy_right },
        overflows_y,
        rail_w: spec.gutter_w,
        rail_bg,
        rail_rule,
        hairline: spec.hairline,
    }
}

#[inline(never)]
fn viewport_face(max_h: f32, region_label: &'static str) -> El {
    col()
        .w_full().max_h(max_h).shrink().min_h(0.0)
        .focusable(true).tab_index(-1).no_focus_ring().role("region").label_static(region_label)
}

#[inline(never)]
fn copy_holder(f: &ZoneFaces, done: bool, button: El) -> El {
    let backdrop = el()
        .key("copy-bg").pin(Some(-28.0), Some(-6.0), Some(f.bg_right), Some(-6.0))
        .clip_fade_linear(28.0, 0.0, 0.0, 6.0).inert()
        .child(el().w_full().h_full().fill(f.band_bg));
    let idle = if done || hover_none() { 1.0 } else { 0.0 };
    el().key("copy-holder").size(24.0, 24.0).pin(None, Some(6.0), Some(f.copy_right), None)
        .group_opacity(idle, 1.0).child(backdrop).child(button)
}

#[inline(never)]
fn zone_frame(part: &'static str, f: ZoneFaces, top_banner: Option<El>, scrolled: El, copy_holder: El) -> El {
    let rail_underlay = (f.rail_w > 0.0).then(|| {
        el().key("rail-bg").pin(Some(0.0), Some(0.0), None, Some(0.0)).w(f.rail_w).fill(f.rail_bg).inert()
            .child(el().pin(None, Some(0.0), Some(0.0), Some(0.0)).w(f.hairline).fill(f.rail_rule).inert())
    });
    col()
        .key(part).dir(Direction::Ltr).w_full().fill(f.band_bg)
        .hover_group_focus().hover_motion(HOVER_FADE, HOVER_FADE)
        .children(rail_underlay)
        .children(top_banner)
        .child(scrolled)
        .child(copy_holder)
}