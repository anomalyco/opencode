//! The animated side column and the layout of its visible panes.

use std::cell::Cell;
use std::rc::Rc;

use opencode_ui::palette::{Elevate as _, Pal};
use rune::{Anim, Curve, Cx, Easing, El, Tx, col, el};

use super::{SIDE_SPRING, pane_box, split_handle, toggle_in_strip};
use crate::SessionPane;
use crate::drag::note_zones;
use crate::host::PanelsHost;
use crate::keys::closing_side_entry;
use crate::resize::SlotPhase;
use crate::state::flight::PaneFlight;
use crate::state::{
    CloseTabGuardEvent, ResolvedRegion, SPLIT_DEFAULT_RATIO, peek_resolved_side_region,
    resolve_side_region, side_mounted, side_open,
};
use crate::width::{side_slot_width, side_width, split_ratio};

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
/// How far the open side card's elevation shows past the side region's start edge.
const SIDE_BLEED: f32 = 4.0;
/// Corner radius of the raised side card and its fade scrim.
const CARD_RADIUS: f32 = 10.0;

const SLOT_EPS: f32 = 0.5;

#[derive(Clone, Copy, Debug)]
enum SlotEvent {
    View {
        target: f32,
        flight: PaneFlight,
        dragging: bool,
        at_target: bool,
        retarget_idle: bool,
    },
    Armed,
}

enum SlotEffect {
    Static(f32),
    Arm { from: f32 },
    Fly { publish: Option<f32> },
    Drag(f32),
}

fn step_slot_phase(state: &mut SlotPhase, event: SlotEvent) -> SlotEffect {
    match event {
        SlotEvent::Armed => {
            if let SlotPhase::Arming { from, target } = *state {
                *state = SlotPhase::Flying { from, target };
                SlotEffect::Fly { publish: Some(target) }
            } else {
                SlotEffect::Fly { publish: None }
            }
        }
        SlotEvent::View { target, flight, dragging, at_target, retarget_idle } => {
            if dragging {
                *state = SlotPhase::Dragging;
                return SlotEffect::Drag(target);
            }
            match *state {
                SlotPhase::Resting(from) => {
                    if flight == PaneFlight::Owed && (target - from).abs() > SLOT_EPS {
                        *state = SlotPhase::Arming { from, target };
                        SlotEffect::Arm { from }
                    } else {
                        *state = SlotPhase::Resting(target);
                        SlotEffect::Static(target)
                    }
                }
                SlotPhase::Arming { from, target: prev } => {
                    if (flight == PaneFlight::Owed || retarget_idle)
                        && (target - prev).abs() > SLOT_EPS
                    {
                        if (target - from).abs() <= SLOT_EPS || at_target {
                            *state = SlotPhase::Resting(target);
                            SlotEffect::Static(target)
                        } else {
                            *state = SlotPhase::Arming { from, target };
                            SlotEffect::Arm { from }
                        }
                    } else if (target - prev).abs() <= SLOT_EPS && !at_target {
                        SlotEffect::Arm { from }
                    } else {
                        *state = SlotPhase::Resting(target);
                        SlotEffect::Static(target)
                    }
                }
                SlotPhase::Flying { from, target: prev } => {
                    // Check `at_target` before retargeting so a rapid reversal back to the
                    // laid-out width before the first spring tick settles cleanly to `Resting`.
                    if at_target {
                        *state = SlotPhase::Resting(target);
                        SlotEffect::Static(target)
                    } else if (flight == PaneFlight::Owed || retarget_idle)
                        && (target - prev).abs() > SLOT_EPS
                    {
                        *state = SlotPhase::Flying { from, target };
                        SlotEffect::Fly { publish: Some(target) }
                    } else if (target - prev).abs() <= SLOT_EPS {
                        SlotEffect::Fly { publish: None }
                    } else {
                        *state = SlotPhase::Resting(target);
                        SlotEffect::Static(target)
                    }
                }
                SlotPhase::Dragging => {
                    *state = SlotPhase::Resting(target);
                    SlotEffect::Static(target)
                }
            }
        }
    }
}

fn step_cell(cell: &Cell<SlotPhase>, event: SlotEvent) -> SlotEffect {
    let mut phase = cell.get();
    let effect = step_slot_phase(&mut phase, event);
    cell.set(phase);
    effect
}

fn arm_slot(slot: &rune::Live<f32>, phase: &Cell<SlotPhase>) {
    if let SlotEffect::Fly { publish: Some(target) } = step_cell(phase, SlotEvent::Armed) {
        slot.set(target);
    }
}

/// Applies static `El::w(target)` when settled at rest, unsmoothed `El::live_width` during drags,
/// and smoothed `SIDE_SPRING` `El::live_width` only while a pane flight is arming or in-flight.
#[allow(clippy::too_many_arguments)]
fn apply_slot_width(
    node: El,
    slot: &rune::Live<f32>,
    phase: &Rc<Cell<SlotPhase>>,
    target: f32,
    flight: PaneFlight,
    dragging: bool,
    at_target: bool,
    retarget_idle: bool,
) -> El {
    let effect = step_cell(
        phase,
        SlotEvent::View { target, flight, dragging, at_target, retarget_idle },
    );
    match effect {
        SlotEffect::Static(w) => {
            slot.snap(w);
            node.w(w)
        }
        SlotEffect::Arm { from } => {
            slot.snap(from);
            let live = slot.clone();
            let phase_rc = Rc::clone(phase);
            node.live_width(slot.smooth(SIDE_SPRING)).on_layout_any(move |_, tx| {
                arm_slot(&live, &phase_rc);
                tx.live_only();
            })
        }
        SlotEffect::Fly { publish } => {
            if let Some(w) = publish {
                slot.set(w);
            }
            node.live_width(slot.smooth(SIDE_SPRING))
        }
        SlotEffect::Drag(w) => {
            slot.snap(w);
            node.w(w).live_width(slot)
        }
    }
}

/// The chat header is built before the side region consumes the pending flight.
/// Move SessionHeaderSpacer (packages/app/src/session/header/session-header.tsx)
/// in layout too: otherwise its siblings lose the full 28 + 8 pt on frame one.
/// At rest, detaches `El::live_width` so `session-header` stays parkable and free of
/// cross-boundary layout-size hazards.
pub fn header_slot_width(host: &dyn PanelsHost, reserve: bool, node: El) -> El {
    let side = host.side_untracked();
    let slot = &side.live_size.header_slot_w;
    let phase = &side.live_size.header_slot_phase;
    let target = if reserve { 36.0 } else { 0.0 };
    let flight = side.pane_flight.get();
    let active = flight == PaneFlight::Owed
        || matches!(phase.get(), SlotPhase::Arming { .. } | SlotPhase::Flying { .. });
    let at_target = if active {
        rune::memo::layout_with("header-side-slot", move |r| (r[2] - target).abs() <= SLOT_EPS)
            .unwrap_or(false)
    } else {
        true
    };
    apply_slot_width(node, slot, phase, target, flight, false, at_target, false)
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
    // A drag's drop zones are read from the last layout every build, region or not.
    note_zones(host);
    let flight = crate::state::flight::note_committed(host);
    // Until the window is first measured, the last width it had.
    if zoomed_w > 0.0 {
        host.side().laid_w.set(zoomed_w);
    }
    let laid_w = host.side().laid_w.get();
    let prev_slot_laid_w = host.side().live_size.side_slot_laid_w.replace(laid_w);
    let window_resized =
        zoomed_w > 0.0 && prev_slot_laid_w > 0.0 && (laid_w - prev_slot_laid_w).abs() > 0.01;
    let active_sid = host.active_session_id();
    let on_session = active_sid.is_some() && !host.settings_open();
    let w = side_width(host, laid_w);
    let col_open = on_session && side_open(host) && w > 0.0;
    let in_strip = toggle_in_strip(host);
    let scale = cx.env().scale;
    let chrome = host.panel_chrome();
    let slot_w = if col_open { side_slot_width(w) } else { 0.0 };
    let side = host.side();
    let resizing_w = side.chat_resize.dragging() || host.sidebar_resizing();
    let resizing_split = side.split_resize.dragging();
    let resizing_bottom = side.bottom_resize.dragging();

    // As in packages/app/src/session/screen.tsx, move the split by layout while sliding or
    // dragging so the header, timeline, pills and composer stay on the same frame, and detach
    // `live_width` once settled so resting shell nodes never block timeline boundary remounts.
    let side_phase = side.live_size.side_slot_phase.get();
    // An already open pane takes the space the sidebar gives back. Let its slot
    // start on the same frame as the sidebar instead of resizing chat up front.
    let sidebar_flying = host.sidebar_flying();
    let follow_sidebar = col_open && sidebar_flying && match side_phase {
        SlotPhase::Resting(from) | SlotPhase::Arming { from, .. } | SlotPhase::Flying { from, .. } => from > SLOT_EPS,
        SlotPhase::Dragging => false,
    };
    let flight = if follow_sidebar && matches!(side_phase, SlotPhase::Resting(_)) {
        PaneFlight::Owed
    } else {
        flight
    };
    let side_active = flight == PaneFlight::Owed
        || matches!(side_phase, SlotPhase::Arming { .. } | SlotPhase::Flying { .. });
    // Project layout reads to discrete booleans so `view()` only rebuilds on threshold
    // crossings (at most twice per toggle) instead of every `SIDE_SPRING` animation frame.
    // When opening instantaneously without a pending or in-flight slide (for example switching
    // from a closed-panel tab to an open-panel tab), `apply_slot_width` snaps directly to
    // `slot_w`; skip reading the outgoing tab's stale `r[2] == 0.0` rect so Pass 1 keeps
    // `clip_rounded = true` on the outer `side-body-clip` wrapper without a Pass 2 toggle.
    let shown = col_open || cx.layout_with("side-region", |r| r[2] > 0.5).unwrap_or(false);
    let sliding = !col_open
        || (side_active
            && cx.layout_with("side-region", move |r| r[2] + 0.5 < slot_w).unwrap_or(false));
    let at_target = if !col_open {
        !shown
    } else if side_active {
        cx.layout_with("side-region", move |r| (r[2] - slot_w).abs() <= SLOT_EPS).unwrap_or(false)
    } else {
        true
    };
    let retarget_idle = match side_phase {
        SlotPhase::Arming { target: prev, .. } | SlotPhase::Flying { target: prev, .. } => {
            (window_resized || sidebar_flying)
                && prev > SLOT_EPS
                && slot_w > SLOT_EPS
        }
        SlotPhase::Resting(_) | SlotPhase::Dragging => false,
    };
    let outer = apply_slot_width(
        el().key("side-region")
            .role("complementary")
            .h_full()
            .motion(SIDE_SPRING)
            // Desktop moves the side panel by layout (the chat's width springs, `session/screen.tsx`),
            // and Chromium paints a box layout moves on whole device pixels each frame, so the card's
            // ring and shadow keep their resting profile mid-flight instead of blending.
            .motion_snaps(),
        &side.live_size.side_slot_w,
        &side.live_size.side_slot_phase,
        slot_w,
        flight,
        resizing_w,
        at_target,
        retarget_idle,
    );
    // Keep the clip outset and the card's matching inset constant. Animating the
    // inset separately from the live clip would halve the gutter on the first frame.

    // The column's fade track lives on a single pinned leaf scrim (`"side-dim"`, matching
    // `"sidebar-dim"` in `sidebar.rs`) instead of subtree opacity on `"side-column"`, so
    // opening/closing fades into `p.bg_deep` in the main pass with zero off-screen render passes.
    // Its heavy body mounts only if this session has shown it; another session's pane never pays
    // for it here. `layer_top` aligns vertically with `<main>`, while `paint_contained_self`
    // locks horizontal snapping to the panel's own left edge during resizes and `SIDE_SPRING` slides.
    let col_bottom = 8.0 + chrome.foot;
    let top = chrome.top;
    let main_top = main[1];
    let layer_top = if scale > 0.0 {
        ((main_top * scale + 0.5).floor() + ((top - main_top) * scale + 0.5).floor()) / scale
    } else {
        top
    };
    let column = col()
        .key("side-column")
        .pin(Some(SIDE_BLEED), Some(layer_top), follow_sidebar.then_some(slot_w - w), Some(col_bottom - (layer_top - top)))
        .paint_contained_self();
    let mut column = if follow_sidebar { column } else { column.w(w) };
    if col_open && resizing_w {
        side.live_size.side_w.snap(w);
        column = column.live_width(&side.live_size.side_w);
    }
    if on_session {
        // Mount the card's frame with the column: its border follows the same track even on the
        // first open. At zero opacity no body, plugin output or row layout is needed.
        let mut card = card_frame(p)
            .key("side-panel")
            .role("region")
            .label_static(opencode_i18n::t!("session.panel.reviewAndFiles"))
            // No ring, as `#review-panel` (`tabIndex={-1}`, `outline-none`, `side-region.tsx:105-109`).
            .focusable(col_open)
            .tab_index(-1)
            .no_focus_ring()
            .grow(1.0)
            .min_h(0.0)
            .on_drawn_layout_tx(|s: &mut H, r, tx: &mut Tx| {
                s.side_untracked().drawn_rects.side.set(Some(r));
                tx.live_only();
            });
        if shown && side_mounted(host) {
            let view_sid = active_sid.unwrap_or("none");
            let (mut body_key_buf, mut body_key_owned) = ([0u8; 160], String::new());
            let body_key = super::pane::stack_region_key(
                &mut body_key_buf,
                &mut body_key_owned,
                "side-body-",
                view_sid,
            );
            let (body, bottom_corners) = if !col_open {
                // Closing flight (`CLOSE_FADE`): validate the cached `ResolvedRegion` against the
                // active pane's session so rapid tab switches never mix outgoing panel content into
                // an incoming session, while freezing same-session closes via `rune::memo` with
                // zero tracked route reads inside `"side-body-{view_session}"`.
                let panel_sid = host.panel_session_id();
                let reg = peek_resolved_side_region(side).filter(|r| {
                    panel_sid == Some(r.session_id.as_str())
                        && active_sid == Some(r.view_session.as_str())
                });
                let closing_ver = {
                    use std::hash::{DefaultHasher, Hash, Hasher};
                    let mut h = DefaultHasher::new();
                    (false, (p.theme, p.generation, p.dark), (w.to_bits(), scale.to_bits())).hash(&mut h);
                    if let Some(r) = reg.as_ref() {
                        (r.session_id.as_str(), r.view_session.as_str(), r.active.as_deref(), r.entries.len(), Rc::as_ptr(r) as usize).hash(&mut h);
                    }
                    h.finish()
                };
                let body = rune::memo(body_key, closing_ver, || {
                    let inner = match reg {
                        Some(reg) => {
                            let col_h = side.col_drag_h.get().unwrap_or_else(|| 720.0 / host.zoom());
                            let ratio = side
                                .sessions
                                .get(&reg.session_id)
                                .and_then(|st| st.split_ratio)
                                .unwrap_or(SPLIT_DEFAULT_RATIO);
                            let panes = visible_side_panes(host, &reg);
                            let held = (closing_side_entry(host, &reg, SessionPane::Side), closing_side_entry(host, &reg, SessionPane::Split));
                            region_body(host, p, &reg, panes, w, col_h, col_h, scale, ratio, None, held, (None, None), (false, in_strip, false))
                        }
                        None => col().key("side-body").w_full().grow(1.0).min_h(0.0),
                    };
                    col().w_full().grow(1.0).min_h(0.0).child(inner)
                });
                (body, None)
            } else {
                let compact_side = crate::width::active_compact_in_pane(host, SessionPane::Side);
                let compact_split = crate::width::active_compact_in_pane(host, SessionPane::Split);
                let compact_bar = w <= 88.0;
                let bucket_step = (resizing_w || resizing_split || resizing_bottom) && side_needs_bucket_commits(host);
                let body_w = crate::width::quantize_drag_w(
                    &side.body_drag_w,
                    w,
                    resizing_w,
                    compact_side.is_some() || w < 96.0,
                    bucket_step,
                );
                let ratio = split_ratio(host);
                let live_col_h = if resizing_bottom {
                    side.col_base_h
                        .get()
                        .map(|base| (base - bottom_reserve).max(0.0))
                        .or_else(|| side.col_drag_h.get())
                        .unwrap_or(720.0 / host.zoom())
                } else {
                    0.0
                };
                let body_col_key = if resizing_bottom {
                    crate::width::quantize_drag_w(&side.col_drag_h, live_col_h, true, false, bucket_step).to_bits()
                } else {
                    0u32
                };
                let split_key = if resizing_split {
                    let est_h = side
                        .col_base_h
                        .get()
                        .map(|base| (base - bottom_reserve).max(0.0))
                        .or_else(|| side.col_drag_h.get())
                        .unwrap_or(720.0 / host.zoom());
                    let exact_sh = (est_h * (1.0 - ratio)).round();
                    crate::width::quantize_drag_w(&side.split_drag_h, exact_sh, true, false, bucket_step).to_bits()
                } else {
                    ratio.to_bits()
                };
                let (exact_col_h, body_col_h, col_h_known) = if resizing_bottom {
                    // Derive exact `side-column` height from idle `col_base_h - bottom_reserve`
                    // so split ratio tracks the dock 1:1 with zero `Phase::Down` shift and zero
                    // raw `layout_with` registration; only `body_col_h` quantizes to 32 pt buckets.
                    (live_col_h, f32::from_bits(body_col_key), false)
                } else {
                    let measured = cx.layout_with("side-column", |r| r[3]);
                    let exact = measured.unwrap_or(720.0 / host.zoom());
                    side.col_drag_h.set(Some(exact));
                    if let Some(m) = measured {
                        side.col_base_h.set(Some(m + bottom_reserve));
                    }
                    (exact, exact, measured.is_some_and(|m| m.is_finite() && m > 0.0))
                };
                let pose_scroll = crate::menus::launcher_pose_scroll(host.knobs());
                let pose_chrome = host.pose_chrome_stamp();
                let flying_pose = (pose_scroll || pose_chrome != 0) && sidebar_flying;
                let geom_known = !resizing_w
                    && !resizing_split
                    && !resizing_bottom
                    && !flying_pose
                    && zoomed_w.is_finite()
                    && zoomed_w > 0.0
                    && body_w.is_finite()
                    && body_w > 0.0
                    && scale.is_finite()
                    && scale > 0.0
                    && col_h_known;
                // Resolve the active panel spec and route-derived flags OUTSIDE `side-body-{view_session}`
                // so the cached region never subscribes to `&*self.route` or global `resolved_gen`.
                let reg = resolve_side_region(host);
                let unlisted = crate::state::routed_unlisted(host);
                let bottom_w = (side.laid_w.get() - host.sidebar_shown_w() - 16.0).max(0.0);
                let (panes, held_side, held_split, cs_key, csp_key, pose_target, reg_stamp) = match reg.as_deref() {
                    Some(r) => {
                        let panes = visible_side_panes(host, r);
                        let hs = closing_side_entry(host, r, SessionPane::Side);
                        let hsp = closing_side_entry(host, r, SessionPane::Split);
                        let csk = compact_side.as_ref().filter(|(sid, _)| sid == &r.session_id).map(|(_, k)| k.as_str());
                        let cspk = compact_split.as_ref().filter(|(sid, _)| sid == &r.session_id).map(|(_, k)| k.as_str());
                        let pt = crate::menus::designated_pose_pane(host, r, body_w, bottom_w, geom_known);
                        let st = super::pane::hash_side_region_stamp(host, p, r, panes, hs, hsp, csk, cspk, unlisted, pt, body_w);
                        (panes, hs, hsp, csk, cspk, pt, st)
                    }
                    None => (&[][..], None, None, None, None, None, 0u64),
                };
                let pane_visible = col_open || host.stage_active();
                let bottom_corners = side_bottom_corners(panes, pose_target);
                let body_inputs = (
                    (p.theme, p.generation, p.dark),
                    (opencode_i18n::locale().id(), opencode_ui::keymap::overrides::version(), pose_scroll, rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()),
                    (col_open, in_strip, compact_bar, resizing_w, resizing_split, resizing_bottom, flying_pose, geom_known),
                    (body_w.to_bits(), split_key, body_col_key, exact_col_h.to_bits(), scale.to_bits()),
                    (host.panel_tabs_stamp(), pose_chrome, reg_stamp),
                    host.plugin_surfaces_version(),
                    host.plugin_tooltip_version(),
                    (host.composer_focused_untracked(), opencode_ui::style::a11y_active()),
                );
                // Leave the `region_with` placeholder unmodified for Rune's `same_root_el` reuse.
                let body = rune::region_with(body_key, body_inputs, || {
                    let inner = match reg.as_deref() {
                        Some(reg) => region_body(
                            host, p, reg, panes, body_w, exact_col_h, body_col_h, scale, ratio,
                            pose_target, (held_side, held_split), (cs_key, csp_key), (pane_visible, in_strip, unlisted),
                        ),
                        None => col().key("side-body").w_full().grow(1.0).min_h(0.0),
                    };
                    col().w_full().grow(1.0).min_h(0.0).child(inner)
                });
                (body, bottom_corners)
            };
            card = card.child(wrap_body_clip(p, body, !sliding, bottom_corners));
        }
        if !col_open {
            // Detach the closing/closed side card from `A11yTree` so Review diff rows and
            // `TextRun`s do not slide through UIA during `CLOSE_FADE` (matching `sidebar.rs`).
            card = card.inert().a11y_hidden();
        }
        if !shown {
            // Completely shut at rest: skip painting the card and its raised shadow so nothing
            // bleeds into the constant `-SIDE_BLEED` clip outset while closed.
            card = card.opacity(0.0);
        }
        column = column.child(card);
    }
    column = column.child(
        el().key("side-dim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .corners([CARD_RADIUS; 4])
            .fill(p.bg_deep)
            .opacity(if col_open { 0.0 } else { 1.0 })
            .opacity_motion(if col_open { OPEN_FADE } else { CLOSE_FADE })
            .a11y_hidden(),
    );
    if col_open && resizing_w {
        column = column.child(
            el().key("side-panel-resizing")
                .pin(Some(0.0), Some(0.0), None, None)
                .size(0.0, 0.0)
                .a11y_hidden(),
        );
    }
    let col_area = el()
        .key("side-column-area")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(if col_open { column } else { column.inert() });
    let mut bottom_spacer = el()
        .key("side-bottom-spacer")
        .w_full()
        .h(if col_open { bottom_reserve } else { 0.0 });
    if col_open && resizing_bottom && bottom_reserve > 0.0 {
        side.live_size.bottom_reserve_h.snap(bottom_reserve);
        bottom_spacer = bottom_spacer.live_height(&side.live_size.bottom_reserve_h);
    }
    let clip = col()
        .key("side-region-clip")
        .pin(Some(-SIDE_BLEED), Some(0.0), Some(0.0), Some(0.0))
        .clip_soft(0.0)
        .child(col_area)
        .child(bottom_spacer);
    el().key("side-region-wrap").h_full().paint_contained(main).child(outer.child(clip))
}

pub(crate) fn side_needs_bucket_commits(host: &dyn PanelsHost) -> bool {
    host.needs_drag_bucket_commits(SessionPane::Side) || host.needs_drag_bucket_commits(SessionPane::Split)
}

/// Standalone card for storybook stages (`side_stories.rs`).
pub fn story_card<H: PanelsHost + 'static>(host: &H, p: &Pal, width: f32, height: f32) -> El {
    crate::state::flight::note_committed(host);
    let Some(reg) = resolve_side_region(host) else {
        return el().key("side-panel").size(width, height);
    };
    let geom_known = width.is_finite() && width > 0.0 && height.is_finite() && height > 0.0;
    let ratio = split_ratio(host);
    let panes = visible_side_panes(host, &reg);
    let bottom_w = (host.side().laid_w.get() - host.sidebar_shown_w() - 16.0).max(0.0);
    let pose_target = crate::menus::designated_pose_pane(host, &reg, width, bottom_w, geom_known);
    let held = (closing_side_entry(host, &reg, SessionPane::Side), closing_side_entry(host, &reg, SessionPane::Split));
    let cs = crate::width::active_compact_in_pane(host, SessionPane::Side);
    let csp = crate::width::active_compact_in_pane(host, SessionPane::Split);
    let compact = (
        cs.as_ref().filter(|(sid, _)| sid == &reg.session_id).map(|(_, k)| k.as_str()),
        csp.as_ref().filter(|(sid, _)| sid == &reg.session_id).map(|(_, k)| k.as_str()),
    );
    let flags = (side_open(host) || host.stage_active(), toggle_in_strip(host), crate::state::routed_unlisted(host));
    let body = region_body(host, p, &reg, panes, width, height, height, 2.0, ratio, pose_target, held, compact, flags);
    card_frame(p)
        .child(wrap_body_clip(p, body, true, side_bottom_corners(panes, pose_target)))
        .key("side-panel")
        .size(width, height)
}

fn card_frame(p: &Pal) -> El {
    col().w_full().radius(CARD_RADIUS).fill(p.bg_base).elevate(p.raised)
}

fn side_bottom_corners(
    panes: &[SessionPane],
    pose_target: Option<(SessionPane, crate::menus::PosePaneTarget)>,
) -> Option<[f32; 2]> {
    panes
        .last()
        .and_then(|&last| pose_target.and_then(|(p, t)| (p == last).then_some(t.bottom_corners())))
}

/// Thin clip + mid-flight corner-wedge wrapper kept outside `region_with("side-body-{sid}", ...)`
/// so slide start and settle switch between axis-aligned `clip_soft(0.0)` and rounded clipping
/// without rebuilding the retained side-body region.
fn wrap_body_clip(p: &Pal, body: El, clip_rounded: bool, bottom_corners: Option<[f32; 2]>) -> El {
    let mut wrap = col().key("side-body-clip").w_full().grow(1.0).min_h(0.0);
    // While the side slot slides open or shut (`slot_w < w`), `side-region-clip` cuts across the
    // panel; axis-aligned `clip_soft(0.0)` avoids forcing an off-screen pass (`cut != mask`) each
    // slide frame, while settled open restores exact rounded clipping with zero extra passes.
    wrap = if !clip_rounded {
        wrap.clip_soft(0.0)
    } else {
        match bottom_corners {
            // Drop bottom clip corner(s) on the certified `PoseOnly` column (leaving `10.0` on any
            // open `ui.panelSidebar` tree edge, while `files-panel` / `html::view` round their bottom
            // `bg_base` paint quads) so `trim_round_mask` clears inherited rounded clipping ahead of
            // `El::retained_layer` without losing a single corner pixel.
            Some([br, bl]) => wrap.clip_corners([CARD_RADIUS, CARD_RADIUS, br, bl]),
            None => wrap.clip_rounded(CARD_RADIUS),
        }
    };
    wrap = wrap.child(body);
    if !clip_rounded {
        // Mask the 4 outer corner wedges against `p.bg_deep` inside `side-body-clip`'s axis-aligned
        // `clip_soft(0.0)` so full-bleed browser/office/PDF surfaces never paint square corners
        // outside `card_frame`'s `CARD_RADIUS` while sliding, without opening an off-screen pass
        // or touching `card_frame`'s outer raised shadow.
        wrap = wrap.child(
            el().key("side-corners")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .corners([CARD_RADIUS; 4])
                .outline(CARD_RADIUS, 0.0, p.bg_deep)
                .a11y_hidden(),
        );
    }
    wrap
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
    held: (Option<&crate::state::ResolvedEntry>, Option<&crate::state::ResolvedEntry>),
    compact: (Option<&str>, Option<&str>),
    flags: (bool, bool, bool),
) -> El {
    let (pane_visible, in_strip, unlisted) = flags;
    let side = host.side();
    let split_dragging = side.split_resize.dragging();
    let bottom_dragging = side.bottom_resize.dragging();
    let live_split = split_dragging || bottom_dragging;
    let pose_owner = pose_target
        .and_then(|(p, t)| (t == crate::menus::PosePaneTarget::Launcher).then_some(p));
    // Split layout height always uses exact `col_h` (never quantized) so dragging the bottom dock
    // scales both panes proportionally with zero `Phase::Down` jump.
    let split_h = (col_h * (1.0 - ratio)).round();
    let body_split_h = if split_dragging {
        side.split_drag_h.get().unwrap_or(split_h)
    } else if bottom_dragging {
        (body_col_h * (1.0 - ratio)).round()
    } else {
        side.split_drag_h.set(Some(split_h));
        split_h
    };

    let mut body = col()
        .key("side-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_background_press(|s: &mut H| focus_side_body(s));

    for (idx, &pane) in panes.iter().enumerate() {
        let ph = if panes.len() == 1 {
            body_col_h
        } else if idx == 0 {
            (body_col_h - body_split_h).max(0.0)
        } else {
            body_split_h
        };
        let (pane_held, pane_compact) = if pane == SessionPane::Split { (held.1, compact.1) } else { (held.0, compact.0) };
        let pane_el = pane_box(
            host, p, reg, pane, (width, ph), env_scale, pose_owner, pane_held, pane_compact,
            (idx == 0, pane_visible, in_strip, unlisted),
        );
        // The lower pane takes its height from the split, under a 1 px `border-base` rule.
        let sized = if idx == 0 {
            pane_el.grow(1.0).min_h(0.0)
        } else {
            let mut lower = col()
                .key("side-split-lower")
                .w_full()
                .h(split_h)
                .paint_contained_self()
                .child(el().w_full().h(1.0).fill(p.border))
                .child(pane_el.grow(1.0).min_h(0.0));
            if live_split {
                side.live_size.split_h.snap(split_h);
                lower = lower.live_height(&side.live_size.split_h);
            }
            lower
        };
        body = body.child(sized);
    }
    if panes.len() > 1 {
        let anchor_h = if live_split {
            match side.split_handle_anchor_h.get() {
                Some(h) => h,
                None => {
                    side.split_handle_anchor_h.set(Some(split_h));
                    split_h
                }
            }
        } else {
            side.split_handle_anchor_h.set(Some(split_h));
            split_h
        };
        body = body.child(split_handle::<H>(col_h, split_h, anchor_h));
    }

    body
}

pub(crate) fn visible_side_panes(host: &dyn PanelsHost, reg: &ResolvedRegion) -> &'static [SessionPane] {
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

fn focus_side_body(host: &mut dyn PanelsHost) {
    {
        let side = host.side_mut();
        side.focus.press();
        side.menu.close();
        side.close_guard.step(CloseTabGuardEvent::RegionOpened);
    }
    host.set_composer_focused(false);
}
