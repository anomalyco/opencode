//! Native main-window **"Inspect live capture"** wrapper control mounted beside [`PerfPanel`].
//!
//! Routes 1-click live `.runecap` captures through the window's existing `FrameHandoff` ->
//! `prepare_strict` -> off-UI `encode_strict` -> `diag_viewer::open_bytes` pipeline with zero
//! dialogs, zero forked recorders, and preserved `PerfAction` exhaustive-match compatibility.

use opencode_i18n::t;
use rune::{Cx, El, Side, TextStyle, Tx, col, el, icon, row, text};
use rune_perf_monitor::ui::{
    BOTTOM_AUTO_TAPE_HEIGHT, BOTTOM_TAPE_HEIGHT, CARD_CORNER_RADIUS, PerfAttribution, PerfLayout,
    PerfPanel, PerfPanelState, PerfTheme, RIGHT_TAPE_WIDTH, right_full_width,
};
use rune_theme_opencode::icons as ic;

use super::{PANEL_TITLE, SlotEdge, handle_action};
use crate::App;
use crate::diag_capture::LiveInspectStatus;

const INSPECT_CAPTURE_KEY: &str = "perf-inspect-capture";
const INSPECT_LABEL_FONT: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0).tracking(-0.02);

#[allow(clippy::too_many_arguments)]
pub(super) fn render_edge_with_inspect(
    state: &PerfPanelState,
    cx: &Cx<App>,
    edge: SlotEdge,
    saved_layout: PerfLayout,
    theme: PerfTheme,
    attr: PerfAttribution<'_>,
    export_busy: bool,
    vw: f32,
    vh: f32,
    close_hint: &str,
    status: LiveInspectStatus,
    seeded: bool,
) -> El {
    let effective = saved_layout.effective_for_viewport(vw, vh);
    let build_card = |panel_vw: f32, panel_vh: f32| {
        PerfPanel::new(state)
            .title(PANEL_TITLE)
            .theme(theme)
            .attribution(attr)
            .export_enabled(true)
            .export_busy(export_busy)
            .viewport(panel_vw, panel_vh)
            .auto_compact(true)
            .close_shortcut_hint(close_hint)
            .view(cx, handle_action)
    };
    // Omit inner `.key(...)`: `rune::region_with` keys the returned root with `region_key`.
    match (edge, effective) {
        (SlotEdge::Bottom, PerfLayout::BottomTape) => {
            let icon_only = vw < 760.0;
            let btn_w = if icon_only { BOTTOM_TAPE_HEIGHT } else { 164.0 };
            let panel_vw = (vw - btn_w - 6.0).max(256.0);
            let btn = inspect_button(
                &theme,
                status,
                seeded,
                Some(btn_w),
                BOTTOM_TAPE_HEIGHT,
                CARD_CORNER_RADIUS,
                icon_only,
                Side::Top,
            );
            row()
                .w_full()
                .px(8.0)
                .pb(8.0)
                .gap(6.0)
                .items_center()
                .shrink_by(0.0)
                .child(
                    el().grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .child(build_card(panel_vw, vh)),
                )
                .child(btn)
        }
        (SlotEdge::Bottom, _) => {
            let bar_h = 26.0f32;
            let gap = 4.0f32;
            let panel_vh = (vh - bar_h - gap).max(BOTTOM_AUTO_TAPE_HEIGHT);
            let btn = inspect_button(&theme, status, seeded, None, bar_h, 6.0, false, Side::Top);
            let bar = row()
                .key("perf-bottom-inspect-bar")
                .w_full()
                .h(bar_h)
                .justify_end()
                .items_center()
                .shrink_by(0.0)
                .child(btn);
            col()
                .w_full()
                .px(8.0)
                .pb(8.0)
                .gap(gap)
                .shrink_by(0.0)
                .child(bar)
                .child(build_card(vw, panel_vh))
        }
        (SlotEdge::Right, PerfLayout::RightTape) => {
            let bar_h = 28.0f32;
            let gap = 4.0f32;
            let panel_vh = (vh - bar_h - gap).max(200.0);
            let btn = inspect_button(
                &theme,
                status,
                seeded,
                Some(RIGHT_TAPE_WIDTH),
                bar_h,
                CARD_CORNER_RADIUS,
                true,
                Side::Left,
            );
            col()
                .h_full()
                .pr(8.0)
                .pb(8.0)
                .gap(gap)
                .shrink_by(0.0)
                .child(btn)
                .child(
                    el().w(RIGHT_TAPE_WIDTH)
                        .grow(1.0)
                        .shrink()
                        .min_h(0.0)
                        .child(build_card(vw, panel_vh)),
                )
        }
        (SlotEdge::Right, _) => {
            let bar_w = right_full_width(vw);
            let bar_h = 28.0f32;
            let gap = 4.0f32;
            let panel_vh = (vh - bar_h - gap).max(200.0);
            let btn = inspect_button(
                &theme,
                status,
                seeded,
                Some(bar_w),
                bar_h,
                CARD_CORNER_RADIUS,
                false,
                Side::Left,
            );
            col()
                .h_full()
                .pr(8.0)
                .pb(8.0)
                .gap(gap)
                .shrink_by(0.0)
                .child(btn)
                .child(
                    el().w(bar_w)
                        .grow(1.0)
                        .shrink()
                        .min_h(0.0)
                        .child(build_card(vw, panel_vh)),
                )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn inspect_button(
    theme: &PerfTheme,
    status: LiveInspectStatus,
    seeded: bool,
    fixed_w: Option<f32>,
    height: f32,
    radius: f32,
    icon_only: bool,
    help_side: Side,
) -> El {
    let capturing = status == LiveInspectStatus::Capturing;
    let save_busy = status == LiveInspectStatus::SaveBusy;
    let disabled = seeded || save_busy;
    let label = if capturing {
        t!("rune.diagCapture.inspectCancel")
    } else {
        t!("rune.diagCapture.inspectLive")
    };
    let help = if capturing {
        t!("rune.diagCapture.inspectCancelHelp")
    } else if save_busy {
        t!("rune.diagCapture.inspectSaveBusyHelp")
    } else {
        t!("rune.diagCapture.inspectLiveHelp")
    };
    let (fg, icon_fg, border) = if capturing {
        (theme.amber, theme.amber, theme.amber.alpha(0.55))
    } else if disabled {
        (theme.text_muted, theme.icon_weak, theme.border_base)
    } else {
        (theme.text_chrome, theme.icon_weak, theme.border_base)
    };
    let glyph = if capturing {
        icon(&ic::XMARK_SMALL, 12.0).color(icon_fg).shrink_by(0.0)
    } else {
        icon(&ic::MAGNIFYING_GLASS, 12.0)
            .color(icon_fg)
            .shrink_by(0.0)
    };

    let mut btn = row()
        .key(INSPECT_CAPTURE_KEY)
        .role("button")
        .label_static(label)
        .help(help)
        .help_side(help_side)
        .h(height)
        .center()
        .gap(6.0)
        .fill(theme.bg_base)
        .border(0.5, border)
        .radius(radius)
        .clip_rounded(radius)
        .shrink_by(0.0)
        .disabled(disabled)
        .focusable(!disabled)
        .focus_ring(1.5, 1.0, theme.focus_ring);
    btn = match fixed_w {
        Some(w) => btn.w(w).px(if icon_only { 0.0 } else { 10.0 }),
        None => btn.px(10.0),
    };
    if disabled {
        btn = btn.opacity(0.45);
    } else {
        btn = btn
            .press_on_return()
            .hover(theme.surface_hover)
            .press(theme.surface_press)
            .hover_motion(rune::tok::motion::INSTANT, rune::tok::motion::INSTANT_EXIT)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                if capturing {
                    crate::diag_capture::cancel_inspect(app, tx);
                } else {
                    let return_focus = tx
                        .focused()
                        .map(str::to_owned)
                        .or_else(|| Some(INSPECT_CAPTURE_KEY.to_owned()));
                    app.inspect_diagnostic_capture(return_focus, tx);
                }
            });
    }
    btn = btn.child(glyph);
    if !icon_only {
        btn = btn.child(
            text(label)
                .font(INSPECT_LABEL_FONT)
                .color(fg)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    }
    btn
}
