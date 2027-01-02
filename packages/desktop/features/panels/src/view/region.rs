//! The animated side column and the layout of its visible panes.

mod frame;
mod slot;
mod transition;

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Cx, El, Tx, el};

use self::frame::{
    assemble_region_body, empty_side_body, finish_side_card, finish_side_region,
    finish_story_card, focus_side_body, prepare_open_side_body, prepare_region_body,
    prepare_side_frame, prepare_story_card, side_bottom_corners, side_card_base,
    side_region_outer_base, wrap_body_clip, wrap_side_body_inner,
};
pub(crate) use self::slot::{SLOT_EPS, arm_pending_slots};
use self::slot::{SlotAxis, SlotEvent, SlotWidthPrep, dispatch_slot, prepare_slot};
use super::{pane_box, split_handle};
use crate::SessionPane;
use crate::host::PanelsHost;
use crate::keys::closing_side_entry;
use crate::resize::{SlotMotion, SlotPhase};
#[cfg(target_arch = "wasm32")]
use crate::split_bridge::{
    OpenSideBodyCall, OpenSideBodyFn, PaneChromeRegistrar, RegionChromeProvider, SideLayoutQuery,
    StoryCardFn,
};
use crate::state::{ResolvedEntry, ResolvedRegion, side_mounted};

/// Keep a slot subscribed only until its own live width or height settles.
#[allow(clippy::too_many_arguments)]
fn apply_slot<H: PanelsHost + 'static>(
    host: &H,
    node: El,
    axis: SlotAxis,
    slot: &rune::Live<f32>,
    motion: &Rc<SlotMotion>,
    target: f32,
    animate: bool,
    dragging: bool,
) -> El {
    let (node, token) =
        match prepare_slot(host, node, axis, slot, motion, target, animate, dragging) {
            SlotWidthPrep::Ready(done) => return done,
            SlotWidthPrep::Flight { node, token } => (node, token),
        };
    let (m_mount, l_mount) = (Rc::clone(motion), slot.clone());
    let (m_done, l_done) = (Rc::clone(motion), slot.clone());
    node.on_mount(move |_: &mut H, tx| {
        let next = dispatch_slot(&m_mount, &l_mount, SlotEvent::Mounted(token));
        if matches!(next, SlotPhase::Arming(f) if f.token == token) {
            m_mount.seeded_frame.set(tx.frame_id());
            // Keep `live_only` so `deliver_mounts` does not re-commit before this frame's
            // `latch_live` snaps `from`; the next frame's poll still runs and arms the flight.
            tx.wake_after(std::time::Duration::ZERO);
        }
        if !matches!(next, SlotPhase::Resting(_)) {
            tx.live_only();
        }
    })
    .on_anim_complete(move |_: &mut H, token, _, tx| {
        let was_flying = matches!(m_done.phase.get(), SlotPhase::Flying(_));
        if was_flying
            && matches!(
                dispatch_slot(&m_done, &l_done, SlotEvent::Completed(token)),
                SlotPhase::Resting(_)
            )
        {
            // If a same-frame re-toggle re-arms on this same node, `on_mount` stays seen
            // and will not re-fire; wake the next frame's poll as a fallback.
            tx.wake_after(std::time::Duration::ZERO);
        }
    })
}

fn apply_slot_width<H: PanelsHost + 'static>(
    host: &H,
    node: El,
    slot: &rune::Live<f32>,
    motion: &Rc<SlotMotion>,
    target: f32,
    animate: bool,
    dragging: bool,
) -> El {
    apply_slot(host, node, SlotAxis::Width, slot, motion, target, animate, dragging)
}

pub(crate) fn apply_slot_height<H: PanelsHost + 'static>(
    host: &H,
    node: El,
    slot: &rune::Live<f32>,
    motion: &Rc<SlotMotion>,
    target: f32,
    animate: bool,
    dragging: bool,
) -> El {
    apply_slot(host, node, SlotAxis::Height, slot, motion, target, animate, dragging)
}

/// Sizes the chat header's trailing toggle slot. `animate` must be captured before
/// `side_region` consumes `pane_flight`, because `session-header-retained` expands after it.
pub fn header_slot_width<H: PanelsHost + 'static>(
    host: &H,
    reserve: bool,
    animate: bool,
    node: El,
) -> El {
    let side = host.side_untracked();
    apply_slot_width(
        host,
        node,
        &side.live_size.header_slot_w,
        &side.live_size.header_motion,
        if reserve { host.side_toggle_slot_width() + 8.0 } else { 0.0 },
        animate,
        false,
    )
}

struct SlotGoal {
    target: f32,
    animate: bool,
    dragging: bool,
}

struct RegionFrame {
    scale: f32,
    zoomed_w: f32,
    bottom_reserve: f32,
    main: [f32; 2],
}

struct PaneBoxInput<'a> {
    reg: &'a ResolvedRegion,
    pane: SessionPane,
    pane_size: (f32, f32),
    env_scale: f32,
    pose_owner: Option<SessionPane>,
    held: Option<&'a ResolvedEntry>,
    compact_key: Option<&'a str>,
    flags: (bool, bool, bool, bool),
}

struct RegionBodyInput<'a> {
    reg: &'a ResolvedRegion,
    panes: &'static [SessionPane],
    width: f32,
    col_h: f32,
    body_col_h: f32,
    env_scale: f32,
    ratio: f32,
    pose_target: Option<(SessionPane, crate::menus::PosePaneTarget)>,
    held: (Option<&'a ResolvedEntry>, Option<&'a ResolvedEntry>),
    compact: (Option<&'a str>, Option<&'a str>),
    flags: (bool, bool, bool),
}

trait BodyOps {
    fn wire_body_background_press(&self, body: El) -> El;
    fn pane_box(&self, p: &Pal, input: PaneBoxInput<'_>) -> El;
    fn split_handle(&self, col_h: f32, split_h: f32, anchor_h: f32) -> El;
}

const _: Option<&dyn BodyOps> = None;

impl<H: PanelsHost + 'static> BodyOps for H {
    fn wire_body_background_press(&self, body: El) -> El {
        body.on_background_press(|s: &mut H| focus_side_body(s))
    }

    fn pane_box(&self, p: &Pal, input: PaneBoxInput<'_>) -> El {
        pane_box(
            self,
            p,
            input.reg,
            input.pane,
            input.pane_size,
            input.env_scale,
            input.pose_owner,
            input.held,
            input.compact_key,
            input.flags,
        )
    }

    fn split_handle(&self, col_h: f32, split_h: f32, anchor_h: f32) -> El {
        split_handle::<H>(col_h, split_h, anchor_h)
    }
}

#[cfg(not(target_arch = "wasm32"))]
trait SideLayoutQuery {
    fn window_height(&self) -> f32;
    fn spacer_collapsed(&self) -> bool;
    fn column_height(&self) -> Option<f32>;
}

#[derive(Clone, Copy)]
struct OpenBodyFrame {
    zoomed_w: f32,
    bottom_reserve: f32,
    scale: f32,
    sliding: bool,
}

trait SideOps {
    fn apply_slot_width(
        &self,
        node: El,
        slot: &rune::Live<f32>,
        motion: &Rc<SlotMotion>,
        goal: SlotGoal,
    ) -> El;
    fn wire_drawn_layout(&self, card: El) -> El;
    fn open_side_body(&self, p: &Pal, prep: &frame::SideFramePrep, meta: OpenBodyFrame) -> Option<El>;
}

const _: Option<&dyn SideOps> = None;

struct HostSideOps<'a, H> {
    host: &'a H,
    cx: &'a Cx<H>,
}

impl<H: PanelsHost + 'static> SideLayoutQuery for HostSideOps<'_, H> {
    fn window_height(&self) -> f32 {
        self.cx.window_height()
    }

    fn spacer_collapsed(&self) -> bool {
        self.cx.layout_with("side-bottom-spacer", |r| r[3] <= 0.5) == Some(true)
    }

    fn column_height(&self) -> Option<f32> {
        self.cx.layout_with("side-column", |r| r[3])
    }
}

impl<H: PanelsHost + 'static> SideOps for HostSideOps<'_, H> {
    fn apply_slot_width(
        &self,
        node: El,
        slot: &rune::Live<f32>,
        motion: &Rc<SlotMotion>,
        goal: SlotGoal,
    ) -> El {
        apply_slot_width(self.host, node, slot, motion, goal.target, goal.animate, goal.dragging)
    }

    fn wire_drawn_layout(&self, card: El) -> El {
        card.on_drawn_layout_tx(|s: &mut H, r, tx: &mut Tx| {
            s.side_untracked().drawn_rects.side.set(Some(r));
            tx.live_only();
        })
    }

    fn open_side_body(&self, p: &Pal, prep: &frame::SideFramePrep, meta: OpenBodyFrame) -> Option<El> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Some(build_open_side_body(self.host, self.host, self, p, prep, meta))
        }
        #[cfg(target_arch = "wasm32")]
        {
            crate::split_bridge::open_side_body::<H>(
                p,
                OpenSideBodyCall {
                    host: self.host,
                    prep,
                    layout: self,
                    zoomed_w: meta.zoomed_w,
                    bottom_reserve: meta.bottom_reserve,
                    scale: meta.scale,
                    col_open: prep.col_open,
                    sliding: meta.sliding,
                    resizing_w: prep.resizing_w,
                    compact: prep.effective.w <= 88.0,
                },
            )
        }
    }
}

/// Right-hand column of `Side` tabs, animated on `SIDE_SPRING`.
///
/// The thin outer width frame (`side-region`, `side-region-clip`, `side-column`, `side-panel`)
/// sits outside `region_with("side-body", ...)`. The slot's live width drives both the
/// open/close spring and divider drags. Hold the body size until release unless
/// a visible consumer needs stepped dimensions. Native Files observes its own layout breakpoints.
pub fn side_region<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    zoomed_w: f32,
    bottom_reserve: f32,
    main: [f32; 2],
    cx: &mut Cx<H>,
) -> El {
    let scale = cx.env().scale;
    side_region_inner(
        host,
        &HostSideOps { host, cx },
        p,
        RegionFrame { scale, zoomed_w, bottom_reserve, main },
    )
}

#[inline(never)]
fn side_region_inner(
    host: &dyn PanelsHost,
    side_ops: &dyn SideOps,
    p: &Pal,
    frame: RegionFrame,
) -> El {
    let RegionFrame { scale, zoomed_w, bottom_reserve, main } = frame;
    let mut prep = prepare_side_frame(host, zoomed_w, scale, main[1]);
    let side = host.side();
    let mut outer = side_ops.apply_slot_width(
        side_region_outer_base(),
        &side.live_size.side_slot_w,
        &side.live_size.side_motion,
        SlotGoal { target: prep.slot_w, animate: prep.animate, dragging: prep.resizing_w },
    );
    let side_phase = side.live_size.side_motion.phase.get();
    let sliding = matches!(side_phase, SlotPhase::Arming(_) | SlotPhase::Flying(_));
    let mut state = side.transition.get();
    let effective = transition::step(
        &mut state,
        transition::TransitionInput {
            col_open: prep.col_open,
            sliding,
            resizing_w: prep.resizing_w,
            w: prep.w,
            expanded: prep.expanded,
            foot: prep.foot,
            bottom_reserve,
        },
    );
    side.transition.set(state);
    prep.effective = effective;
    prep.sliding = sliding;
    if !effective.allow_follow_sidebar {
        prep.follow_sidebar = false;
    } else if prep.col_open && prep.sidebar_flying {
        prep.follow_sidebar |= matches!(
            side_phase,
            SlotPhase::Arming(f) | SlotPhase::Flying(f) if f.from > SLOT_EPS
        );
    }
    let shown = prep.col_open || sliding;
    if !shown {
        outer = outer.a11y_hidden();
    }
    let card = prep.on_session.then(|| {
        let mut card = side_ops.wire_drawn_layout(side_card_base(p, prep.col_open));
        if side_mounted(host)
            && let Some(body) = side_ops.open_side_body(
                p,
                &prep,
                OpenBodyFrame {
                    zoomed_w,
                    bottom_reserve: effective.bottom_reserve,
                    scale,
                    sliding,
                },
            )
        {
            card = card.child(body);
        }
        finish_side_card(card, prep.col_open)
    });
    #[cfg(target_arch = "wasm32")]
    if crate::split_bridge::tracks_reopen()
        && (!prep.on_session || (!prep.col_open && !crate::split_bridge::bottom_dock_visible(host)))
    {
        crate::split_bridge::arm_reopen();
    }
    finish_side_region(host, p, &prep, outer, card, main)
}

#[inline(never)]
fn build_open_side_body(
    host: &dyn PanelsHost,
    body_ops: &dyn BodyOps,
    layout: &dyn SideLayoutQuery,
    p: &Pal,
    prep: &frame::SideFramePrep,
    meta: OpenBodyFrame,
) -> El {
    let OpenBodyFrame { zoomed_w, bottom_reserve, scale, sliding } = meta;
    let side = host.side();
    let measured = if !prep.col_open {
        side.col_drag_win_h.set(None);
        side.col_drag_h.get().or_else(|| {
            let win_h = layout.window_height();
            (win_h.is_finite() && win_h > 0.0).then(|| {
                (win_h - prep.top - prep.effective.col_bottom - bottom_reserve).max(1.0)
            })
        })
    } else if prep.resizing_bottom {
        side.col_drag_win_h.set(None);
        None
    } else if (prep.expanded
        || prep.effective.expanded
        || matches!(side.transition.get(), crate::state::SideTransition::ModeSwitch { .. }))
        && layout.window_height().is_finite()
        && layout.window_height() > 0.0
    {
        // `Cx::window_height()` is already in zoomed logical view points (minus any system
        // headerbar), so deriving the column height directly avoids the 2-pass `+8 pt`
        // `side-column` relayout across `Split <-> Expanded`. Keep `column_height()` in normal
        // Split view so `window.bottom` slots, `touch_bar`, and `web-root` padding stay exact.
        let avail_h = layout.window_height() - prep.top - prep.effective.col_bottom;
        side.col_drag_win_h.set(Some(avail_h));
        Some((avail_h - bottom_reserve).max(1.0))
    } else {
        let avail_h = layout.window_height() - prep.top - prep.effective.col_bottom;
        let held = (prep.resizing_w
            && avail_h.is_finite()
            && side
                .col_drag_win_h
                .get()
                .is_some_and(|prev| (avail_h - prev).abs() <= 0.01))
        .then(|| {
            side.col_drag_h
                .get()
                .filter(|&h| {
                    h.is_finite()
                        && h > 0.0
                        && side
                            .col_base_h
                            .get()
                            .is_none_or(|base| (base - h - bottom_reserve).abs() <= 0.01)
                })
                .or_else(|| {
                    side.col_base_h
                        .get()
                        .map(|base| (base - bottom_reserve).max(0.0))
                        .filter(|&h| h.is_finite() && h > 0.0)
                })
        })
        .flatten();
        if held.is_some() {
            held
        } else {
            let fresh = if bottom_reserve > 0.5 && layout.spacer_collapsed() {
                side.col_base_h
                    .get()
                    .map(|base| (base - bottom_reserve).max(0.0))
                    .or_else(|| side.col_drag_h.get())
                    .or_else(|| layout.column_height().map(|m| (m - bottom_reserve).max(0.0)))
            } else {
                layout.column_height()
            };
            side.col_drag_win_h.set(
                (avail_h.is_finite() && fresh.is_some_and(|h| h.is_finite() && h > 0.0))
                    .then_some(avail_h),
            );
            fresh
        }
    };
    let open = prepare_open_side_body(host, p, prep, zoomed_w, bottom_reserve, scale, measured);
    let bottom_corners = open.bottom_corners;
    // Leave the `region_with` placeholder unmodified for Rune's `same_root_el` reuse.
    let body = with_prefixed_key(
        "side-body-",
        host.active_session_id().unwrap_or("none"),
        |body_key| {
            rune::region_with(body_key, open.body_inputs, || {
                let inner = match open.reg.as_deref() {
                    Some(reg) => region_body(
                        host,
                        body_ops,
                        p,
                        RegionBodyInput {
                            reg,
                            panes: open.panes,
                            width: open.body_w,
                            col_h: open.exact_col_h,
                            body_col_h: open.body_col_h,
                            env_scale: scale,
                            ratio: open.ratio,
                            pose_target: open.pose_target,
                            held: open.held,
                            compact: (open.cs_key.as_deref(), open.csp_key.as_deref()),
                            flags: (open.pane_visible, open.body_in_strip, open.unlisted),
                        },
                    ),
                    None => empty_side_body(),
                };
                wrap_side_body_inner(inner)
            })
        },
    );
    wrap_body_clip(p, body, !(sliding || prep.resizing_w), bottom_corners)
}

#[cfg(target_arch = "wasm32")]
fn open_side_body_hook<H: PanelsHost + 'static>(p: &Pal, call: OpenSideBodyCall<'_>) -> El {
    let (Some(host), Some(prep)) = (
        call.host.downcast_ref::<H>(),
        call.prep.downcast_ref::<frame::SideFramePrep>(),
    ) else {
        return empty_side_body();
    };
    build_open_side_body(
        host,
        host,
        call.layout,
        p,
        prep,
        OpenBodyFrame {
            zoomed_w: call.zoomed_w,
            bottom_reserve: call.bottom_reserve,
            scale: call.scale,
            sliding: call.sliding,
        },
    )
}

#[cfg(target_arch = "wasm32")]
fn story_card_hook<H: PanelsHost + 'static>(host: &dyn Any, p: &Pal, width: f32, height: f32) -> El {
    match host.downcast_ref::<H>() {
        Some(h) => story_card_inner(h, h, p, width, height),
        None => el().key("side-panel").size(width, height),
    }
}

#[cfg(target_arch = "wasm32")]
impl<H: PanelsHost + 'static> RegionChromeProvider<H> for PaneChromeRegistrar {
    fn open_side_body_hook() -> OpenSideBodyFn {
        open_side_body_hook::<H>
    }

    fn story_card_hook() -> StoryCardFn {
        story_card_hook::<H>
    }
}

pub(crate) fn side_needs_bucket_commits(host: &dyn PanelsHost) -> bool {
    host.needs_drag_bucket_commits(SessionPane::Side)
        || host.needs_drag_bucket_commits(SessionPane::Split)
}

/// Standalone card for storybook stages (`side_stories.rs`).
pub fn story_card<H: PanelsHost + 'static>(host: &H, p: &Pal, width: f32, height: f32) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    {
        story_card_inner(host, host, p, width, height)
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::story_card(host, p, width, height)
    }
}

#[inline(never)]
fn story_card_inner(host: &dyn PanelsHost, ops: &dyn BodyOps, p: &Pal, width: f32, height: f32) -> El {
    let Some(prep) = prepare_story_card(host, width, height) else {
        return el().key("side-panel").size(width, height);
    };
    let body = region_body(
        host,
        ops,
        p,
        RegionBodyInput {
            reg: &prep.reg,
            panes: prep.panes,
            width,
            col_h: height,
            body_col_h: height,
            env_scale: 2.0,
            ratio: prep.ratio,
            pose_target: prep.pose_target,
            held: prep.held,
            compact: (prep.cs_key.as_deref(), prep.csp_key.as_deref()),
            flags: prep.flags,
        },
    );
    finish_story_card(
        p,
        width,
        height,
        body,
        side_bottom_corners(prep.panes, prep.pose_target),
    )
}

#[inline(never)]
fn region_body(host: &dyn PanelsHost, ops: &dyn BodyOps, p: &Pal, input: RegionBodyInput<'_>) -> El {
    let RegionBodyInput {
        reg,
        panes,
        width,
        col_h,
        body_col_h,
        env_scale,
        ratio,
        pose_target,
        held,
        compact,
        flags,
    } = input;
    let (pane_visible, in_strip, unlisted) = flags;
    let prep = prepare_region_body(host, panes.len(), col_h, body_col_h, ratio, pose_target);
    let body = ops.wire_body_background_press(empty_side_body());
    let mut pane_els: [Option<El>; 2] = [None, None];
    for (idx, &pane) in panes.iter().enumerate() {
        let (pane_held, pane_compact) = if pane == SessionPane::Split {
            (held.1, compact.1)
        } else {
            (held.0, compact.0)
        };
        pane_els[idx] = Some(ops.pane_box(
            p,
            PaneBoxInput {
                reg,
                pane,
                pane_size: (width, prep.pane_hs[idx]),
                env_scale,
                pose_owner: prep.pose_owner,
                held: pane_held,
                compact_key: pane_compact,
                flags: (idx == 0, pane_visible, in_strip, unlisted),
            },
        ));
    }
    let handle = (panes.len() > 1).then(|| ops.split_handle(col_h, prep.split_h, prep.anchor_h));
    assemble_region_body(host, p, body, &prep, pane_els, handle)
}

pub(crate) fn visible_side_panes(
    host: &dyn PanelsHost,
    reg: &ResolvedRegion,
) -> &'static [SessionPane] {
    let has_split = !reg.pane_entries(SessionPane::Split).is_empty()
        || closing_side_entry(host, reg, SessionPane::Split).is_some()
        || host
            .side()
            .adding
            .iter()
            .any(|n| n.session_id == reg.session_id && n.pane == SessionPane::Split);
    let has_side = !reg.pane_entries(SessionPane::Side).is_empty()
        || host
            .side()
            .adding
            .iter()
            .any(|n| n.session_id == reg.session_id && n.pane == SessionPane::Side);

    match (has_side, has_split) {
        (_, false) => &[SessionPane::Side],
        (false, true) => &[SessionPane::Split],
        (true, true) => &[SessionPane::Side, SessionPane::Split],
    }
}
