//! The animated side column and the layout of its visible panes.

mod frame;
mod slot;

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
use crate::state::flight::PaneFlight;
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

/// The chat header is built before the side region consumes the pending flight.
pub fn header_slot_width<H: PanelsHost + 'static>(host: &H, reserve: bool, node: El) -> El {
    let side = host.side_untracked();
    apply_slot_width(
        host,
        node,
        &side.live_size.header_slot_w,
        &side.live_size.header_motion,
        if reserve { 36.0 } else { 0.0 },
        side.pane_flight.get() == PaneFlight::Owed,
        false,
    )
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
    let mut prep = prepare_side_frame(host, zoomed_w, scale, main[1]);
    let side = host.side();
    let mut outer = apply_slot_width(
        host,
        side_region_outer_base(),
        &side.live_size.side_slot_w,
        &side.live_size.side_motion,
        prep.slot_w,
        prep.animate,
        prep.resizing_w,
    );
    let side_phase = side.live_size.side_motion.phase.get();
    let sliding = matches!(side_phase, SlotPhase::Arming(_) | SlotPhase::Flying(_));
    if prep.col_open && prep.sidebar_flying {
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
        let mut card =
            side_card_base(p, prep.col_open).on_drawn_layout_tx(|s: &mut H, r, tx: &mut Tx| {
                s.side_untracked().drawn_rects.side.set(Some(r));
                tx.live_only();
            });
        if side_mounted(host) {
            let measured = if !prep.col_open {
                side.col_drag_win_h.set(None);
                side.col_drag_h.get()
            } else if prep.resizing_bottom {
                side.col_drag_win_h.set(None);
                None
            } else {
                let avail_h = cx.window_height() - prep.top - prep.col_bottom;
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
                    let fresh = if bottom_reserve > 0.5
                        && cx.layout_with("side-bottom-spacer", |r| r[3] <= 0.5) == Some(true)
                    {
                        side.col_base_h
                            .get()
                            .map(|base| (base - bottom_reserve).max(0.0))
                            .or_else(|| side.col_drag_h.get())
                            .or_else(|| {
                                cx.layout_with("side-column", |r| r[3])
                                    .map(|m| (m - bottom_reserve).max(0.0))
                            })
                    } else {
                        cx.layout_with("side-column", |r| r[3])
                    };
                    side.col_drag_win_h.set(
                        (avail_h.is_finite() && fresh.is_some_and(|h| h.is_finite() && h > 0.0))
                            .then_some(avail_h),
                    );
                    fresh
                }
            };
            let open = prepare_open_side_body(
                host,
                p,
                &prep,
                zoomed_w,
                bottom_reserve,
                scale,
                measured,
            );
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
                                p,
                                reg,
                                open.panes,
                                open.body_w,
                                open.exact_col_h,
                                open.body_col_h,
                                scale,
                                open.ratio,
                                open.pose_target,
                                open.held,
                                (open.cs_key.as_deref(), open.csp_key.as_deref()),
                                (open.pane_visible, open.body_in_strip, open.unlisted),
                            ),
                            None => empty_side_body(),
                        };
                        wrap_side_body_inner(inner)
                    })
                },
            );
            card = card.child(wrap_body_clip(p, body, !(sliding || prep.resizing_w), bottom_corners));
        }
        finish_side_card(card, prep.col_open, shown)
    });
    finish_side_region(host, p, &prep, outer, card, bottom_reserve, main)
}

pub(crate) fn side_needs_bucket_commits(host: &dyn PanelsHost) -> bool {
    host.needs_drag_bucket_commits(SessionPane::Side)
        || host.needs_drag_bucket_commits(SessionPane::Split)
}

/// Standalone card for storybook stages (`side_stories.rs`).
pub fn story_card<H: PanelsHost + 'static>(host: &H, p: &Pal, width: f32, height: f32) -> El {
    let Some(prep) = prepare_story_card(host, width, height) else {
        return el().key("side-panel").size(width, height);
    };
    let body = region_body(
        host,
        p,
        &prep.reg,
        prep.panes,
        width,
        height,
        height,
        2.0,
        prep.ratio,
        prep.pose_target,
        prep.held,
        (prep.cs_key.as_deref(), prep.csp_key.as_deref()),
        prep.flags,
    );
    finish_story_card(
        p,
        width,
        height,
        body,
        side_bottom_corners(prep.panes, prep.pose_target),
    )
}

#[allow(clippy::too_many_arguments)]
fn region_body<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    reg: &ResolvedRegion,
    panes: &'static [SessionPane],
    width: f32,
    col_h: f32,
    body_col_h: f32,
    env_scale: f32,
    ratio: f32,
    pose_target: Option<(SessionPane, crate::menus::PosePaneTarget)>,
    held: (Option<&ResolvedEntry>, Option<&ResolvedEntry>),
    compact: (Option<&str>, Option<&str>),
    flags: (bool, bool, bool),
) -> El {
    let (pane_visible, in_strip, unlisted) = flags;
    let prep = prepare_region_body(host, panes.len(), col_h, body_col_h, ratio, pose_target);
    let body = empty_side_body().on_background_press(|s: &mut H| focus_side_body(s));
    let mut pane_els: [Option<El>; 2] = [None, None];
    for (idx, &pane) in panes.iter().enumerate() {
        let (pane_held, pane_compact) = if pane == SessionPane::Split {
            (held.1, compact.1)
        } else {
            (held.0, compact.0)
        };
        pane_els[idx] = Some(pane_box(
            host,
            p,
            reg,
            pane,
            (width, prep.pane_hs[idx]),
            env_scale,
            prep.pose_owner,
            pane_held,
            pane_compact,
            (idx == 0, pane_visible, in_strip, unlisted),
        ));
    }
    let handle = (panes.len() > 1).then(|| split_handle::<H>(col_h, prep.split_h, prep.anchor_h));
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
