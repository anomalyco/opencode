//! The sheet's zones: a scrolling band of rows with an optional gutter rail, a hover-reveal copy
//! button and passive triple-click-to-copy, plus the surface tokens every zone paints with.

use std::rc::Rc;

use rune::{Color, Direction, El, Shadow, col, el};

use super::lines::{LineLayout, PreparedLines, build_oversized_preview};
use super::tree::TreeLine;
use super::{LINE_H, OVERSIZED_BANNER_H, PAD_Y};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::scroller::GUTTER as BAR_GUTTER;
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

struct LinesCall<'a> {
    raw: &'a str,
    lang: Option<(&'static str, usize)>,
    ink: Option<Color>,
    layout: LineLayout,
    cached: Option<&'a PreparedLines>,
    a11y_label: Option<&'static str>,
}

struct TriplePressArgs {
    copy_key: String,
    copied: Rc<str>,
    copy_right: f32,
    gutter_w: f32,
    overflows_y: bool,
    overflows_x: bool,
}

#[inline(never)]
fn zone_press_in_bounds(rect: [f32; 4], copy_right: f32, gutter_w: f32, overflows: (bool, bool)) -> bool {
    let [x, y, w, h] = rect;
    let inside = (0.0..=w).contains(&x) && (0.0..=h).contains(&y);
    let on_copy_btn = x >= w - (copy_right + 26.0) && y <= 32.0;
    let on_v_bar = overflows.0 && x >= w - BAR_GUTTER;
    let on_h_bar = overflows.1 && x >= gutter_w && y >= h - BAR_GUTTER;
    inside && !on_copy_btn && !on_v_bar && !on_h_bar
}

mod ops {
    use std::rc::Rc;

    use rune::El;

    use super::super::lines::{LineLayout, build_lines, oversized_banner};
    use super::super::tree::{TreeLine, build_tree_lines};
    use super::{LinesCall, OversizedZone, TriplePressArgs, zone_press_in_bounds};
    use crate::TimelineHost;
    use crate::palette::Pal;
    use crate::scroller::{Bar, native_bar, scroller};

    pub(super) trait ZoneOps: 'static {
        fn is_copied(&self, key: &str) -> bool;
        fn assistive(&self) -> bool;
        fn build_lines(&self, p: &Pal, a: LinesCall<'_>) -> (El, f32);
        fn build_tree(&self, p: &Pal, lines: &Rc<[TreeLine]>, layout: LineLayout, a11y_label: Option<&'static str>) -> (El, f32);
        fn oversized_banner(&self, p: &Pal, ov: &OversizedZone, layout: LineLayout) -> El;
        fn wire_triple_press(&self, viewport: El, a: TriplePressArgs) -> El;
        fn build_scroller(&self, p: &Pal, key: String, gutter_w: f32, viewport: El, body: El) -> El;
        fn copy_button(&self, p: &Pal, key: String, done: bool, label: &'static str, copied: Rc<str>) -> El;
    }

    const _: Option<&dyn ZoneOps> = None;

    impl<S: TimelineHost> ZoneOps for S {
        fn is_copied(&self, key: &str) -> bool { crate::copied::is_copied(self, key) }
        fn assistive(&self) -> bool { <S as TimelineHost>::assistive(self) }
        fn build_lines(&self, p: &Pal, a: LinesCall<'_>) -> (El, f32) {
            build_lines::<S>(p, a.raw, a.lang, a.ink, a.layout, a.cached, a.a11y_label)
        }
        fn build_tree(&self, p: &Pal, lines: &Rc<[TreeLine]>, layout: LineLayout, a11y_label: Option<&'static str>) -> (El, f32) {
            build_tree_lines::<S>(p, lines, layout, a11y_label)
        }
        fn oversized_banner(&self, p: &Pal, ov: &OversizedZone, layout: LineLayout) -> El {
            oversized_banner::<S>(p, &ov.session, &ov.call_id, ov.bytes, layout)
        }
        fn wire_triple_press(&self, viewport: El, a: TriplePressArgs) -> El {
            viewport.on_any_press(move |s: &mut S, btn, pe, tx| {
                if !zone_press_in_bounds(
                    [pe.x, pe.y, pe.w, pe.h],
                    a.copy_right,
                    a.gutter_w,
                    (a.overflows_y, a.overflows_x),
                ) {
                    tx.live_only();
                    return;
                }
                crate::copied::observe_zone_press(s, &a.copy_key, btn, [pe.window_x, pe.window_y], &a.copied, tx);
            })
        }
        fn build_scroller(&self, p: &Pal, key: String, gutter_w: f32, viewport: El, body: El) -> El {
            scroller(key)
                .scroll_xy()
                .horizontal_track_offset(gutter_w)
                .bar(Bar::Styled(native_bar(p)))
                .build::<S>(p, viewport, body)
        }
        fn copy_button(&self, p: &Pal, key: String, done: bool, label: &'static str, copied: Rc<str>) -> El {
            let glyph = crate::copied::glyph(self, &key, 14.0, if done { p.success } else { p.icon_muted });
            crate::copied::icon_button_with::<S>(
                p,
                "copy",
                key,
                done,
                label,
                true,
                glyph,
                move |_| Some(copied.as_ref().to_owned()),
            )
            .hover_group_focus()
        }
    }
}

#[inline(never)]
fn zone_inner(s: &dyn ops::ZoneOps, p: &Pal, sp: &SheetPal, spec: ZoneSpec<'_>, content: ZoneContent<'_>) -> El {
    let f = zone_faces(p, sp, &spec);
    let copy_key = format!("copy-execute-{}-{}", spec.id, spec.part);
    let done = s.is_copied(&copy_key);

    let a11y_label = s.assistive().then_some(spec.region_label);
    let (top_banner, scroll_body, viewport_max_h, overflows_x, allow_triple) = match content {
        ZoneContent::Plain(raw) => {
            let (rows, min_w) = s.build_lines(p, LinesCall { raw, lang: None, ink: None, layout: f.layout, cached: spec.lines, a11y_label });
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Syntax { raw, lang, limit } => {
            let (rows, min_w) = s.build_lines(p, LinesCall { raw, lang: Some((lang, limit)), ink: None, layout: f.layout, cached: spec.lines, a11y_label });
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Ink { raw, color } => {
            let (rows, min_w) = s.build_lines(p, LinesCall { raw, lang: None, ink: Some(color), layout: f.layout, cached: spec.lines, a11y_label });
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Tree(lines) => {
            let (rows, min_w) = s.build_tree(p, lines, f.layout, a11y_label);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Oversized(ov) => {
            let banner = s.oversized_banner(p, &ov, f.layout);
            let (rows, min_w) = build_oversized_preview(p, &ov.first, &ov.last, f.layout, a11y_label);
            let vp_h = (spec.max_h - OVERSIZED_BANNER_H).max(LINE_H + 2.0 * PAD_Y);
            (Some(banner), rows, vp_h, min_w - spec.dialog_w > 0.5, false)
        }
    };

    let mut viewport = viewport_face(viewport_max_h, spec.region_label);
    if allow_triple {
        viewport = s.wire_triple_press(
            viewport,
            TriplePressArgs {
                copy_key: copy_key.clone(),
                copied: Rc::clone(&spec.copy_text),
                copy_right: f.copy_right,
                gutter_w: spec.gutter_w,
                overflows_y: f.overflows_y,
                overflows_x,
            },
        );
    }

    let scrolled = s.build_scroller(
        p,
        format!("execute-scroll-{}-{}", spec.id, spec.part),
        spec.gutter_w,
        viewport,
        scroll_body,
    );
    let button = s.copy_button(p, copy_key, done, spec.copy_label, spec.copy_text);
    let holder = copy_holder(&f, done, button);
    zone_frame(spec.part, f, top_banner, scrolled, holder)
}

#[inline]
pub(super) fn zone<S: TimelineHost>(s: &S, p: &Pal, sp: &SheetPal, spec: ZoneSpec<'_>, content: ZoneContent<'_>) -> El {
    zone_inner(s, p, sp, spec, content)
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