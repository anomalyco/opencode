//! Non-generic sheet layout, header, and zone framing helpers outlined from [`super`].

use rune::{Direction, El, Spring, col, el, icon, row, text};

use super::{
    BAR_GUTTER, Details, GUTTER_FONT, GUTTER_MIN_W, HEADER_H, LINE_H, OVERSIZED_BANNER_H, PAD_Y,
    PreparedDetails, RADIUS, STATUS_FONT, SecondLayout, SheetPal, TITLE_FONT, ZoneSpec,
    zone_height_budget,
};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::scroller::border_width;
use crate::style::{HOVER_FADE, INSTANT, activity_ring_sized, hover_none};
use opencode_kit::model::ToolStatus;

pub(super) struct SheetMetrics {
    pub(super) w: f32,
    pub(super) max_dialog_h: f32,
    pub(super) top: f32,
    pub(super) left: f32,
    pub(super) hairline: f32,
    pub(super) code_natural: f32,
    pub(super) second_natural: Option<f32>,
    pub(super) gutter_w: f32,
    pub(super) code_max_h: f32,
    pub(super) out_max_h: f32,
}

#[inline(never)]
pub(super) fn sheet_metrics(prep: &PreparedDetails, win_w: f32, win_h: f32) -> SheetMetrics {
    let size = crate::dialog::DialogSize::Large;
    let (w, max_dialog_h) = (size.width(win_w), size.height(win_h));
    let hairline = border_width(0.5);
    let natural_rows_h = |vis_rows: usize| 2.0 * PAD_Y + vis_rows as f32 * LINE_H;
    let code_natural = natural_rows_h(prep.code_vis);
    let second_natural = prep.second_layout.as_ref().map(|layout| match layout {
        SecondLayout::Normal { vis_rows } => natural_rows_h(*vis_rows),
        SecondLayout::Oversized { vis_rows, .. } => OVERSIZED_BANNER_H + natural_rows_h(*vis_rows),
    });
    // One shared gutter width across Code and Output/Error (`>= 36 pt`) so the vertical divider
    // runs in a single unbroken column from header to bottom edge.
    let digits = prep.code_phys.max(prep.second_phys).to_string().len();
    let gutter_ch = rune::text::measure("0", &[], GUTTER_FONT, None).0;
    let gutter_w = (12.0 + gutter_ch * digits.max(1) as f32).max(GUTTER_MIN_W);
    let (code_max_h, out_max_h) =
        zone_height_budget(max_dialog_h, hairline, code_natural, second_natural);
    SheetMetrics {
        w,
        max_dialog_h,
        top: size.top(win_h),
        left: ((win_w - w) * 0.5).max(0.0),
        hairline,
        code_natural,
        second_natural,
        gutter_w,
        code_max_h,
        out_max_h,
    }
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
        .child(
            icon(&rune_theme_opencode::icons::CLOSE, 16.0)
                .color(p.icon_muted)
                .group_color(p.icon),
        )
}

#[inline(never)]
pub(super) fn header_frame(p: &Pal, sp: &SheetPal, d: &Details, close_btn: El) -> El {
    let exception = if d.error.is_some() {
        Some(
            row()
                .key("status-failed")
                .gap(5.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(p.danger))
                .child(
                    text(opencode_i18n::t!("ui.toolErrorCard.failed"))
                        .font(STATUS_FONT)
                        .color(p.danger),
                ),
        )
    } else if matches!(d.status, ToolStatus::Running | ToolStatus::Pending) {
        Some(
            row()
                .key("status-running")
                .gap(5.0)
                .center_y()
                .child(activity_ring_sized(p, 13.0))
                .child(
                    text(opencode_i18n::t!("ui.tool.execute.running"))
                        .font(STATUS_FONT)
                        .color(p.muted),
                ),
        )
    } else {
        None
    };

    row()
        .key("header")
        .w_full()
        .h(HEADER_H)
        .pl(12.0)
        .pr(9.0)
        .gap(8.0)
        .center_y()
        .fill(sp.gutter)
        .child(
            text(opencode_i18n::t!("ui.tool.execute"))
                .key("title")
                .font(TITLE_FONT)
                .color(p.text),
        )
        .children(exception)
        .child(el().grow(1.0))
        .child(close_btn)
}

#[inline(never)]
pub(super) fn sheet_frame(
    p: &Pal,
    sp: &SheetPal,
    m: &SheetMetrics,
    header: El,
    code_zone: El,
    second_zone: Option<El>,
    reduced_motion: bool,
) -> (El, El) {
    // The clip goes on a child: on the card it would clip the card's own shadow too.
    let mut body = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(RADIUS)
        .child(header)
        .child(el().key("head-rule").w_full().h(m.hairline).fill(p.border))
        .child(code_zone);
    if let Some(second) = second_zone {
        body = body
            .child(el().key("zone-rule").w_full().h(m.hairline).fill(p.border))
            .child(second);
    }
    let scrim_t = crate::dialog::scrim_transition();
    let sheet_t = if reduced_motion {
        scrim_t
    } else {
        crate::dialog::transition()
    };
    let sheet = col()
        .key("execute-dialog")
        .role("dialog")
        .label_static(opencode_i18n::t!("ui.tool.execute"))
        .absolute(m.left, m.top)
        .w(m.w)
        .max_h(m.max_dialog_h)
        .radius(RADIUS)
        .fill(sp.bg)
        .elevate(sp.elevation)
        .motion(Spring::NONE)
        .transition(sheet_t)
        .child(body);
    let scrim = el()
        .key("execute-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(sp.scrim)
        .transition(scrim_t);
    (scrim, sheet)
}

#[inline(never)]
pub(super) fn zone_viewport_face(viewport_max_h: f32, region_label: &'static str) -> El {
    col()
        .w_full()
        .max_h(viewport_max_h)
        .shrink()
        .min_h(0.0)
        .focusable(true)
        .tab_index(-1)
        .no_focus_ring()
        .role("region")
        .label_static(region_label)
}

#[inline(never)]
pub(super) fn zone_frame(
    sp: &SheetPal,
    spec: &ZoneSpec<'_>,
    top_banner: Option<El>,
    scrolled: El,
    button: El,
    done: bool,
) -> El {
    let band_bg = if spec.is_error { sp.err_bg } else { sp.bg };
    let rail_bg = if spec.is_error {
        sp.err_gutter
    } else {
        sp.gutter
    };
    let rail_rule = if spec.is_error {
        sp.err_gutter_rule
    } else {
        sp.gutter_rule
    };
    let overflows_y = spec.natural_h - spec.max_h > 0.5;
    let copy_right = BAR_GUTTER + 2.0;
    let bg_right = if overflows_y {
        -(copy_right - BAR_GUTTER)
    } else {
        -copy_right
    };

    let rail_underlay = el()
        .key("rail-bg")
        .pin(Some(0.0), Some(0.0), None, Some(0.0))
        .w(spec.gutter_w)
        .fill(rail_bg)
        .inert()
        .child(
            el().pin(None, Some(0.0), Some(0.0), Some(0.0))
                .w(spec.hairline)
                .fill(rail_rule)
                .inert(),
        );

    let backdrop = el()
        .key("copy-bg")
        .pin(Some(-28.0), Some(-6.0), Some(bg_right), Some(-6.0))
        .clip_fade_linear(28.0, 0.0, 0.0, 6.0)
        .inert()
        .child(el().w_full().h_full().fill(band_bg));
    let idle = if done || hover_none() { 1.0 } else { 0.0 };
    let copy_holder = el()
        .key("copy-holder")
        .size(24.0, 24.0)
        .pin(None, Some(6.0), Some(copy_right), None)
        .group_opacity(idle, 1.0)
        .child(backdrop)
        .child(button);

    col()
        .key(spec.part)
        .dir(Direction::Ltr)
        .w_full()
        .fill(band_bg)
        .hover_group_focus()
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .child(rail_underlay)
        .children(top_banner)
        .child(scrolled)
        .child(copy_holder)
}
