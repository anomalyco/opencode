//! Non-generic timeline scroll wrapper and Jump-to-latest control builders outlined from [`super`].

use std::cell::Cell;

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, col, el, row, spacer};
use rune_kit::ScrollBar;

use super::{Align, Ends, Fit, GAP, LiftSlot, Look, TOP_FADE_HEIGHT, chip_height, fit, lane, styles};
use crate::knobs::JUMP_STYLE;
use crate::palette::Pal;
use crate::style::DOCK_SIDE;

type FloatingFitFn<'a> = dyn Fn(Option<&str>, styles::JumpStyle, f32, &Cell<Fit>) -> (Option<f32>, Fit) + 'a;

pub(super) struct ControlsHooks<'a> {
    pub(super) clock: &'a dyn Fn() -> f64,
    pub(super) is_executing: &'a dyn Fn() -> bool,
    pub(super) composer_rim_card: &'a dyn Fn() -> bool,
    pub(super) align: Align,
    pub(super) floating_fit: &'a FloatingFitFn<'a>,
    pub(super) attach_press: &'a dyn Fn(El) -> El,
}

#[inline(never)]
pub(super) fn wrap_timeline_scroll(
    p: &Pal,
    id: &str,
    scroll: El,
    top: f32,
    edge: f32,
    (fade_top, landing): (bool, bool),
) -> El {
    let scroll = scroll.scroll_bar_styled(crate::palette::scroll_bar(p).track_offset(top, 0.0).hover_target());
    let top_fade = (fade_top && !landing).then(|| {
        el().key("timeline-top-fade")
            .transition(rune::Transition::none())
            .pin(Some(10.0), Some(top), Some(10.0), None)
            .h(TOP_FADE_HEIGHT)
            .linear_gradient(std::f32::consts::PI, [(0.0, p.bg_base), (1.0, p.bg_base.alpha(0.0))])
            .inert()
            .a11y_hidden()
    });
    let bottom_fade = (edge > 0.0).then(|| {
        let bg = p.bg_base;
        let stops = [
            (0.0, bg),
            (0.25, bg.alpha(0.84)),
            (0.50, bg.alpha(0.50)),
            (0.75, bg.alpha(0.16)),
            (1.0, bg.alpha(0.0)),
        ];
        el().key("timeline-bottom-fade")
            .pin(Some(10.0), None, Some(10.0), Some(0.0))
            .h(edge)
            .linear_gradient(0.0, stops)
            .inert()
            .a11y_hidden()
    });
    let stage = with_prefixed_key("timeline-stage-", id, |k| col().key(k))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .mt(top)
        .clip_fade_linear(0.0, if landing { TOP_FADE_HEIGHT } else { 0.0 }, 0.0, 0.0)
        .child(scroll.mt(-top));
    let fade = with_prefixed_key("timeline-fade-", id, |k| col().key(k))
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .fill(p.bg_base)
        .clip_soft(0.0);
    let fade = if top > 0.0 { fade.corners([10.0, 10.0, 0.0, 0.0]) } else { fade };
    fade.child(stage).children(top_fade).children(bottom_fade)
}

fn with_scoped_key<R>(primary: bool, base: &str, prefix: &str, id: &str, f: impl FnOnce(&str) -> R) -> R {
    if primary {
        f(base)
    } else {
        with_prefixed_key(prefix, id, f)
    }
}

#[inline(never)]
pub(super) fn controls_counted_inner(
    ends: &Ends,
    knobs: &rune_knobs::Knobs,
    p: &Pal,
    id: &str,
    (pill_count, pills, quiet, primary): (usize, Vec<El>, bool, bool),
    hooks: &ControlsHooks<'_>,
) -> (El, Option<El>) {
    let shown = ends.is_far_untracked(id);
    let init_rise = if quiet { 0.0 } else { knobs.get(&crate::knobs::JUMP_RISE) };
    let look = {
        let mut looks = ends.looks.borrow_mut();
        if let Some(l) = looks.get(id) {
            l.clone()
        } else {
            let l = Look::new(shown, init_rise);
            looks.insert(id.to_owned(), l.clone());
            l
        }
    };
    let settle = knobs.get(&crate::knobs::JUMP_IN).max(knobs.get(&crate::knobs::JUMP_OUT)) as f64;
    look.show(shown, init_rise, quiet, hooks.clock, settle);
    let style = styles::JumpStyle::from_knob(knobs.get(&JUMP_STYLE));
    let placement = styles::placement(style);
    let executing = style == styles::JumpStyle::LatestPill && (hooks.is_executing)();
    let rim_attached = matches!(placement, styles::Placement::ComposerRim { .. }) && (hooks.composer_rim_card)();
    let (has_pills, align) = (pill_count > 0 && !pills.is_empty(), hooks.align);
    let (knob_stamp, hover_none, dock_w) = (crate::knobs::jump_knobs_stamp(knobs), crate::style::hover_none(), crate::style::dock_w());
    let settled_sw = crate::style::settled_software();
    let pal_key = (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp());
    let btn_key = (id, look.id, (shown, executing, rim_attached, quiet, hover_none, settled_sw), opencode_i18n::locale().id(), (crate::scroller::device_scale().to_bits(), rune::text::font_epoch()), knob_stamp, pal_key);
    let (offset, pills_bottom, centre_dy, room) = match placement {
        styles::Placement::Floating { lift } => {
            let (offset, room) = if has_pills {
                with_prefixed_key("activity-pills-", id, |k| (hooks.floating_fit)(Some(k), style, lift, &look.fit))
            } else {
                (hooks.floating_fit)(None, style, lift, &look.fit)
            };
            (offset, GAP, offset.map(|y| styles::LIFT_DEFAULT - y), room)
        }
        styles::Placement::ComposerRim { end_inset } => {
            let room = if !shown || !has_pills {
                Fit::Beside
            } else if align == Align::End {
                Fit::Above
            } else {
                with_prefixed_key("activity-pills-", id, |k| fit(k, style, &look.fit, |pills, button| {
                    pills + (if align == Align::Center { 2.0 } else { 1.0 }) * (end_inset + button + GAP)
                }))
            };
            let base = if rim_attached { 0.0 } else { styles::TAB_DETACHED_LIFT };
            (None, if room == Fit::Beside { GAP } else { base + styles::TAB_H + 6.0 }, None, room)
        }
    };
    let (was_lane, was_centre) = look.lifts.get();
    look.lifts.set((
        was_lane.sync(&look.lane_lift, Some(GAP - pills_bottom), quiet, room),
        was_centre.sync(&look.centre_lift, centre_dy.filter(|_| shown), quiet, room),
    ));
    let pills_h = if has_pills { GAP - look.lane_lift.get()[1] + chip_height() } else { 0.0 };
    let jump_h = match placement {
        _ if !shown => 0.0,
        styles::Placement::ComposerRim { .. } => styles::TAB_H + if rim_attached { 0.0 } else { styles::TAB_DETACHED_LIFT },
        _ if centre_dy.is_some() => styles::LIFT_DEFAULT - look.centre_lift.get()[1] + chip_height(),
        _ => lane(true),
    };
    let controls = pills_h.max(jump_h);
    let landing = room != Fit::Measuring && was_lane == LiftSlot::Unmounted;
    let base_fade = knobs.get(&crate::knobs::COMPOSER_FADE);
    look.footer.sync(base_fade.max(if controls > 0.0 { controls + 8.0 } else { 0.0 }), quiet || landing);
    let build_button = || with_scoped_key(primary, "jump-rise", "jump-rise-", id, |k| rune::region_with(k, btn_key, || {
        let (enter, leave) = (crate::knobs::jump(knobs, true), crate::knobs::jump(knobs, false));
        let mut button = styles::face_styled(p, style, knobs, executing, quiet, shown, rim_attached)
            .live_offset(look.rise_out.smooth_with(leave));
        if shown {
            button = (hooks.attach_press)(button);
        } else {
            button = button.inert().a11y_hidden();
        }
        el().shrink_by(0.0).live_opacity(look.fade.smooth_with(enter).rest_with(leave)).live_offset(look.rise_in.smooth_with(enter)).child(button)
    }));
    let inline_btn = matches!(placement, styles::Placement::Floating { .. }) && offset.is_none();
    let build_lane = |pill_group: Option<El>| {
        let mut activity = with_scoped_key(primary, "activity-lane", "activity-lane-", id, |k| row().key(k))
            .w_full().max_w(dock_w).min_h(chip_height()).center_y();
        if !quiet { activity = activity.animate_layout().animated_changes().motion(opencode_ui::roll::SLIDE); }
        let mut activity = match align {
            Align::Start => activity.children(pill_group).child(spacer()),
            Align::End => activity.child(spacer()).children(pill_group),
            Align::Center => activity.child(spacer()).children(pill_group.map(|grp| {
                row().key("activity-centre").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().child(grp)
            })),
        };
        if inline_btn { activity = activity.child(build_button()); }
        row().pin(Some(0.0), None, Some(0.0), Some(GAP)).px(DOCK_SIDE).center()
            .live_offset(look.lane_lift.smooth_with(opencode_ui::roll::SLIDE)).child(activity)
    };
    let jump_lane = if has_pills {
        let grp = with_prefixed_key("activity-pills-", id, |k| row().key(k).shrink().min_w(0.0).center_y().children(pills));
        with_scoped_key(primary, "jump-lane", "jump-lane-", id, |k| build_lane(Some(grp)).key(k))
    } else {
        with_scoped_key(primary, "jump-lane", "jump-lane-", id, |k| {
            rune::region_with(k, (id, look.id, quiet, align, dock_w.to_bits(), hover_none, inline_btn, inline_btn.then_some(btn_key)), || build_lane(None))
        })
    };
    let overlay = match placement {
        styles::Placement::Floating { .. } => offset.map(|_| with_scoped_key(primary, "jump-centre", "jump-centre-", id, |k| rune::region_with(k, btn_key, || {
            row().pin(Some(0.0), None, Some(0.0), Some(styles::LIFT_DEFAULT))
                .center().live_offset(look.centre_lift.smooth_with(opencode_ui::roll::SLIDE)).child(build_button())
        }))),
        styles::Placement::ComposerRim { end_inset } => Some(with_scoped_key(primary, "jump-dock-tab", "jump-dock-tab-", id, |k| rune::region_with(k, (btn_key, dock_w.to_bits()), || {
            let (tab_slot, tab_bottom) = if rim_attached {
                let pad_x = 8.0_f32.min(end_inset);
                (el().key("jump-tab-clip").pt(12.0).px(pad_x).mr((end_inset - pad_x).max(0.0)).clip_soft(0.0).child(build_button()), 0.0)
            } else {
                (el().key("jump-tab-slot").mr(end_inset).child(build_button()), styles::TAB_DETACHED_LIFT)
            };
            row().pin(Some(0.0), None, Some(0.0), Some(tab_bottom)).px(DOCK_SIDE).justify_center().items_end()
                .child(row().w_full().max_w(dock_w).items_end().child(spacer()).child(tab_slot))
        }))),
    };
    (jump_lane, overlay)
}
