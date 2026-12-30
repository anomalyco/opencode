//! Explicit side-column geometry hold across `Split <-> Expanded` flips and open/close slides,
//! plus the corner-wedge mask and trailing toggle scrim rendered while sliding or resizing.

use opencode_ui::palette::Pal;
use rune::{Anim, Curve, Easing, El, Transition, el};

use crate::state::{OpenSnapshot, SideTransition};

/// Desktop's `panelOpacity` (`panel-motion.ts`): a side card's contents fade only across the
/// last 15% of its travel, `min(1, (1 - closed) / 0.15)`. Over SIDE_SPRING (critically damped,
/// ω = 2π / 0.3 s, travel `1 - (1 + ωt)e^-ωt`) that is opacity 1 for the first 161 ms of a
/// close, then down to 0 by about 400 ms; an open reaches 1 after its first 15%, 32.5 ms in.
/// Baked as the share of the change done at each share of the time.
const CLOSE_FADE: Anim = Anim::new(Curve::tween(
    0.4,
    Easing::Piecewise(&[
        [0.0, 0.0],
        [0.4035, 0.0],
        [0.45, 0.267],
        [0.5, 0.475],
        [0.55, 0.627],
        [0.6, 0.736],
        [0.65, 0.814],
        [0.7, 0.87],
        [0.75, 0.909],
        [0.8, 0.937],
        [0.9, 0.97],
        [1.0, 1.0],
    ]),
));
const OPEN_FADE: Anim = Anim::new(Curve::tween(
    0.0325,
    Easing::Piecewise(&[
        [0.0, 0.0],
        [0.23, 0.074],
        [0.46, 0.267],
        [0.69, 0.545],
        [0.92, 0.875],
        [1.0, 1.0],
    ]),
));

/// Inputs observed for one build of `side_region` after `side_motion` has stepped.
pub(super) struct TransitionInput {
    pub col_open: bool,
    pub sliding: bool,
    pub resizing_w: bool,
    pub w: f32,
    pub expanded: bool,
    pub foot: f32,
    pub bottom_reserve: f32,
}

/// Effective side-column geometry for the current frame after applying any active flight hold.
#[derive(Clone, Copy, Debug)]
pub(super) struct ResolvedTransition {
    pub w: f32,
    pub expanded: bool,
    pub col_bottom: f32,
    pub bottom_reserve: f32,
    pub allow_follow_sidebar: bool,
    /// A slide into, out of or across Full panel: the card's trailing edge stays put while
    /// `side-region-clip` uncovers or covers its leading side.
    pub hold_end: bool,
    /// Crossing between Split and Full panel: the card's leading edge follows the slot's, so the
    /// card stays whole while its contents lay out at its live width instead of snapping to the
    /// destination layout and being revealed under a clip.
    pub follow_slot: bool,
}

/// Bottom pin inset of `side-column`.
#[inline]
pub(super) fn col_bottom(foot: f32) -> f32 {
    8.0 + foot
}

fn last_snapshot(state: SideTransition) -> Option<OpenSnapshot> {
    match state {
        SideTransition::Closed => None,
        SideTransition::Open(snap)
        | SideTransition::SlidingOpen { shown: snap }
        | SideTransition::ModeSwitch { shown: snap, .. }
        | SideTransition::Closing(snap) => Some(snap),
    }
}

/// Whether `side-column` may track the sidebar's live edge during a pure sidebar toggle.
///
/// Disabled across `Split <-> Expanded` flips (and mid-flight reversals) so `side-column` does
/// not stretch/shrink every frame while the sidebar closes or reopens.
#[inline]
pub(super) fn allow_follow_sidebar(state: SideTransition, expanded: bool) -> bool {
    match state {
        SideTransition::ModeSwitch { .. } => false,
        _ => last_snapshot(state).is_none_or(|snap| snap.expanded == expanded),
    }
}

/// Advances `state` for one frame and returns the effective column width, mode, and insets.
pub(super) fn step(state: &mut SideTransition, input: TransitionInput) -> ResolvedTransition {
    let live = OpenSnapshot {
        w: input.w,
        expanded: input.expanded,
        bottom_reserve: input.bottom_reserve,
    };
    let held_w = |snap: OpenSnapshot, prev_expanded: bool| {
        if !input.expanded && prev_expanded && snap.w > 0.0 {
            snap.w
        } else {
            input.w
        }
    };
    let next = match (input.col_open, input.sliding, *state) {
        (true, false, _) => SideTransition::Open(live),
        (true, true, _) if input.resizing_w => SideTransition::Open(live),
        (true, true, SideTransition::ModeSwitch { shown, prev_expanded }) => {
            let next_prev_expanded = if input.expanded == shown.expanded { prev_expanded } else { shown.expanded };
            SideTransition::ModeSwitch {
                shown: OpenSnapshot {
                    w: held_w(shown, next_prev_expanded),
                    expanded: input.expanded,
                    bottom_reserve: input.bottom_reserve,
                },
                prev_expanded: next_prev_expanded,
            }
        }
        (true, true, prev) => match last_snapshot(prev) {
            Some(snap) if snap.expanded != input.expanded => {
                // Hold the full-width snapshot for layout metadata while the card itself follows
                // the side slot's live spring width in `finish_side_region` (`follow_slot`), so a
                // `Split <-> Expanded` switch resizes its contents smoothly instead of snapping to
                // the destination layout and revealing it under a clip.
                SideTransition::ModeSwitch {
                    shown: OpenSnapshot {
                        w: held_w(snap, snap.expanded),
                        expanded: input.expanded,
                        bottom_reserve: input.bottom_reserve,
                    },
                    prev_expanded: snap.expanded,
                }
            }
            _ => SideTransition::SlidingOpen { shown: live },
        },
        (false, true, prev) => match last_snapshot(prev) {
            Some(snap) => SideTransition::Closing(snap),
            None => SideTransition::Closed,
        },
        (false, false, _) => SideTransition::Closed,
    };
    *state = next;

    match next {
        SideTransition::Closed => ResolvedTransition {
            w: input.w,
            expanded: input.expanded,
            col_bottom: col_bottom(input.foot),
            bottom_reserve: 0.0,
            allow_follow_sidebar: false,
            hold_end: false,
            follow_slot: false,
        },
        SideTransition::Open(snap) | SideTransition::SlidingOpen { shown: snap } => {
            ResolvedTransition {
                w: snap.w,
                expanded: snap.expanded,
                col_bottom: col_bottom(input.foot),
                bottom_reserve: snap.bottom_reserve,
                allow_follow_sidebar: true,
                hold_end: matches!(next, SideTransition::SlidingOpen { .. }) && snap.expanded,
                follow_slot: false,
            }
        }
        SideTransition::ModeSwitch { shown, .. } => ResolvedTransition {
            w: shown.w,
            expanded: shown.expanded,
            col_bottom: col_bottom(input.foot),
            bottom_reserve: shown.bottom_reserve,
            allow_follow_sidebar: false,
            hold_end: true,
            follow_slot: true,
        },
        SideTransition::Closing(snap) => ResolvedTransition {
            w: snap.w,
            expanded: snap.expanded,
            col_bottom: col_bottom(input.foot),
            bottom_reserve: snap.bottom_reserve,
            allow_follow_sidebar: false,
            hold_end: snap.expanded,
            follow_slot: false,
        },
    }
}

/// Masks the 4 outer corner wedges against `p.bg_deep` inside `side-body-clip`'s axis-aligned
/// `clip_soft(0.0)` so full-bleed browser/office/PDF surfaces never paint square corners outside
/// `card_frame`'s radius while sliding, without opening an off-screen pass or leaving a stray exit
/// fade over `clip_rounded` when settling at rest.
#[inline(never)]
pub(super) fn corner_mask(p: &Pal, radius: f32) -> El {
    el().key("side-corners")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .corners([radius; 4])
        .outline(radius, 0.5, p.bg_deep)
        .transition(Transition::none())
        .a11y_hidden()
}

/// Transient trailing `p.bg_base` gradient scrim inside `side-column-area` (below `side-dim`) so sliding tabs and `+`
/// fade out over `24 pt` before passing behind the transparent `28 pt` `side-toggle` icon
/// (`12 pt` trailing pad + `28 pt` toggle + `24 pt` ramp = `64 pt`). Wrapped in an axis-aligned
/// clip inset by `4.0 pt` (`frame::SIDE_BLEED`) on the leading edge and `right_inset`
/// (`8.0 - clip_right`) on the trailing edge so the scrim stays flush with the `8.0 pt` outer
/// gutter and never spills or double-insets when `side-region-clip` already clips at `8.0 pt`
/// (when `side-region-clip` shrinks below `4.0 + right_inset`, `rune-layout` clamps the inset
/// width to `0.0` via `finite_non_neg`). Rune mirrors `pin`, non-uniform `corners`, and
/// `linear_gradient` angles automatically in RTL.
#[inline(never)]
pub(super) fn trailing_toggle_scrim(p: &Pal, top: f32, radius: f32, right_inset: f32) -> El {
    el().key("side-toggle-scrim-clip")
        .pin(Some(4.0), Some(top), Some(right_inset), None)
        .h(48.0)
        .clip_soft(0.0)
        .paint_contained_self()
        .transition(Transition::none())
        .inert()
        .a11y_hidden()
        .child(
            el().key("side-toggle-scrim")
                .pin(None, Some(0.0), Some(0.0), None)
                .size(64.0, 48.0)
                .corners([0.0, radius, 0.0, 0.0])
                .linear_gradient(
                    std::f32::consts::FRAC_PI_2,
                    [(0.0, p.bg_base.alpha(0.0)), (24.0 / 64.0, p.bg_base), (1.0, p.bg_base)],
                )
                .transition(Transition::none())
                .inert()
                .a11y_hidden(),
        )
        .child(
            el().key("side-toggle-scrim-corner")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .corners([radius, 0.0, 0.0, 0.0])
                .outline(radius, 0.0, p.bg_deep)
                .transition(Transition::none())
                .inert()
                .a11y_hidden(),
        )
}

/// Always-mounted `p.bg_deep` veil pinned over both `side-column` and `side-toggle-scrim-clip`
/// inside `side-column-area` so `OPEN_FADE` / `CLOSE_FADE` dims the card and trailing scrim
/// uniformly in the main pass (zero off-screen pass and zero `p.bg_base` patch over `p.bg_deep`).
#[inline(never)]
pub(super) fn side_dim(
    p: &Pal,
    rect: [f32; 4],
    radius: f32,
    col_open: bool,
    sliding: bool,
    expanded: bool,
) -> El {
    let [left, top, bottom, width] = rect;
    let sw = opencode_ui::style::settled_software();
    let shown = col_open || sliding;
    let opacity = if col_open || (sliding && expanded) { 0.0 } else { 1.0 };
    let motion = if sw || expanded || !shown {
        opencode_ui::style::INSTANT
    } else if col_open {
        OPEN_FADE
    } else {
        CLOSE_FADE
    };
    el().key("side-dim")
        .pin(Some(left), Some(top), None, Some(bottom))
        .w(width)
        .corners([radius; 4])
        .fill(p.bg_deep)
        .opacity(opacity)
        .opacity_motion(motion)
        .paint_contained_self()
        .inert()
        .a11y_hidden()
}
