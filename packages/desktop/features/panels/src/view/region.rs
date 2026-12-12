//! The animated side column and the layout of its visible panes.

use opencode_ui::palette::{Elevate as _, Pal};
use rune::{Anim, Curve, Cx, Easing, El, col, el};

use super::{SIDE_SPRING, pane_box, split_handle, toggle_in_strip};
use crate::SessionPane;
use crate::drag::note_zones;
use crate::host::PanelsHost;
use crate::keys::closing_side_entry;
use crate::state::flight::PaneFlight;
use crate::state::{
    CloseTabGuardEvent, ResolvedRegion, SPLIT_DEFAULT_RATIO, peek_resolved_side_region,
    resolve_side_region, side_mounted, side_open,
};
use crate::width::{side_width, split_ratio};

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

/// A drag or a new width from navigation/resize lands directly. Rebuilding
/// with the same target preserves a flight even after consuming `Owed`.
fn slot_width(slot: &rune::Live<f32>, target: f32, flight: PaneFlight, dragging: bool) -> rune::live::Binding<f32> {
    if dragging || (flight == PaneFlight::Idle && slot.get() != target) {
        slot.snap(target);
        return slot.into();
    }
    if flight == PaneFlight::Owed {
        slot.set(target);
    }
    slot.smooth(SIDE_SPRING)
}

/// The chat header is built before the side region consumes the pending flight.
/// Move SessionHeaderSpacer (packages/app/src/session/header/session-header.tsx)
/// in layout too: otherwise its siblings lose the full 28 + 8 pt on frame one.
pub fn header_slot_width(host: &dyn PanelsHost, reserve: bool) -> rune::live::Binding<f32> {
    let side = host.side_untracked();
    slot_width(&side.live_size.header_slot_w, if reserve { 36.0 } else { 0.0 }, side.pane_flight.get(), false)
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
    let active_sid = host.active_session_id();
    let on_session = active_sid.is_some() && !host.settings_open();
    let col_open = on_session && side_open(host);
    let in_strip = toggle_in_strip(host);
    let w = side_width(host, laid_w);
    let scale = cx.env().scale;
    let chrome = host.panel_chrome();
    let slot_w = if col_open { w + 8.0 } else { 0.0 };
    // Project layout reads to discrete booleans so `view()` only rebuilds on threshold
    // crossings (at most twice per toggle) instead of every `SIDE_SPRING` animation frame.
    let shown = col_open || cx.layout_with("side-region", |r| r[2] > 0.5).unwrap_or(false);
    let sliding = !col_open
        || cx.layout_with("side-region", move |r| r[2] + 0.5 < slot_w).unwrap_or(false);

    let side = host.side();
    let resizing_w = side.chat_resize.dragging() || host.sidebar_resizing();
    let resizing_split = side.split_resize.dragging();
    let resizing_bottom = side.bottom_resize.dragging();

    // As in packages/app/src/session/screen.tsx, move the split by layout. One live
    // width keeps the header, timeline, pills and composer on the same frame.
    let width = slot_width(&side.live_size.side_slot_w, slot_w, flight, resizing_w);
    let outer = el()
        .key("side-region")
        .role("complementary")
        .live_width(width)
        .h_full()
        .motion(SIDE_SPRING)
        // Desktop moves the side panel by layout (the chat's width springs, `session/screen.tsx`),
        // and Chromium paints a box layout moves on whole device pixels each frame, so the card's
        // ring and shadow keep their resting profile mid-flight instead of blending.
        .motion_snaps();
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
    let mut column = col()
        .key("side-column")
        .pin(Some(SIDE_BLEED), Some(layer_top), None, Some(col_bottom - (layer_top - top)))
        .w(w)
        .paint_contained_self();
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
            .min_h(0.0);
        if shown && side_mounted(host) {
            let body = if !col_open {
                // Closing flight (`CLOSE_FADE`): validate the cached `ResolvedRegion` against the
                // active pane's session so rapid tab switches never mix outgoing panel content into
                // an incoming session, while freezing same-session closes via `rune::memo` with
                // zero tracked route reads inside `"side-body"`.
                let panel_sid = host.panel_session_id();
                let reg = peek_resolved_side_region(side).filter(|r| {
                    panel_sid == Some(r.session_id.as_str())
                        && active_sid == Some(r.view_session.as_str())
                });
                let closing_ver = {
                    use std::hash::{DefaultHasher, Hash, Hasher};
                    let mut h = DefaultHasher::new();
                    let reg_key = reg.as_ref().map(|r| {
                        (
                            r.session_id.as_str(),
                            r.view_session.as_str(),
                            std::rc::Rc::as_ptr(r) as usize,
                            side.resolved_gen.get(),
                        )
                    });
                    (
                        false,
                        (p.theme, p.generation, p.dark),
                        (w.to_bits(), scale.to_bits()),
                        reg_key,
                    )
                        .hash(&mut h);
                    h.finish()
                };
                rune::memo("side-body", closing_ver, || {
                    let Some(reg) = reg else {
                        return col().key("side-body").w_full().grow(1.0).min_h(0.0);
                    };
                    let col_h = side.col_drag_h.get().unwrap_or_else(|| 720.0 / host.zoom());
                    let ratio = side
                        .sessions
                        .get(&reg.session_id)
                        .and_then(|st| st.split_ratio)
                        .unwrap_or(SPLIT_DEFAULT_RATIO);
                    region_body(host, p, &reg, w, col_h, col_h, scale, false, ratio, false)
                })
            } else {
                let compact = crate::width::active_compact_in_pane(host, SessionPane::Side);
                let compact_bar = w <= 88.0;
                let bucket_step = (resizing_w || resizing_split || resizing_bottom) && side_needs_bucket_commits(host);
                let body_w = crate::width::quantize_drag_w(
                    &side.body_drag_w,
                    w,
                    resizing_w,
                    compact.is_some() || w < 96.0,
                    bucket_step,
                );
                let flying = side.edge_flight.is_flying();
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
                let pose_scroll = crate::menus::launcher_pose_scroll(host.knobs());
                let clip_rounded = !sliding;
                let body_inputs = (
                    (p.theme, p.generation, p.dark),
                    (opencode_i18n::locale().id(), opencode_ui::keymap::overrides::version(), pose_scroll, rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()),
                    (col_open, in_strip, compact, compact_bar, resizing_w, resizing_split, resizing_bottom, flying, clip_rounded),
                    (body_w.to_bits(), split_key, body_col_key, scale.to_bits()),
                    (host.panel_tabs_stamp(), host.pose_chrome_stamp()),
                    host.plugin_surfaces_version(),
                    host.plugin_tooltip_version(),
                    (host.composer_focused_untracked(), opencode_ui::style::a11y_active()),
                );
                // Leave the `region_with` placeholder unmodified for Rune's `same_root_el` reuse.
                rune::region_with("side-body", body_inputs, || {
                    let Some(reg) = resolve_side_region(host) else {
                        return col().key("side-body").w_full().grow(1.0).min_h(0.0);
                    };
                    let (exact_col_h, body_col_h, col_h_known) = if resizing_bottom {
                        // Derive exact `side-column` height from idle `col_base_h - bottom_reserve`
                        // so split ratio tracks the dock 1:1 with zero `Phase::Down` shift and zero
                        // raw `layout_with` registration; only `body_col_h` quantizes to 32 pt buckets.
                        let bch = f32::from_bits(body_col_key);
                        (live_col_h, bch, false)
                    } else {
                        let measured = cx.layout_with("side-column", |r| r[3]);
                        let exact = measured.unwrap_or(720.0 / host.zoom());
                        side.col_drag_h.set(Some(exact));
                        if let Some(m) = measured {
                            side.col_base_h.set(Some(m + bottom_reserve));
                        }
                        (exact, exact, measured.is_some_and(|m| m.is_finite() && m > 0.0))
                    };
                    let geom_known = !resizing_w
                        && !resizing_split
                        && !resizing_bottom
                        && !flying
                        && zoomed_w.is_finite()
                        && zoomed_w > 0.0
                        && body_w.is_finite()
                        && body_w > 0.0
                        && scale.is_finite()
                        && scale > 0.0
                        && col_h_known;
                    region_body(host, p, &reg, body_w, exact_col_h, body_col_h, scale, geom_known, ratio, clip_rounded)
                })
            };
            card = card.child(body);
        }
        if !col_open {
            card = card.inert();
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
    card_frame(p)
        .child(region_body(host, p, &reg, width, height, height, 2.0, geom_known, ratio, true))
        .key("side-panel")
        .size(width, height)
}

fn card_frame(p: &Pal) -> El {
    col().w_full().radius(CARD_RADIUS).fill(p.bg_base).elevate(p.raised)
}

#[allow(clippy::too_many_arguments)]
fn region_body<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    reg: &ResolvedRegion,
    width: f32,
    col_h: f32,
    body_col_h: f32,
    env_scale: f32,
    geom_known: bool,
    ratio: f32,
    clip_rounded: bool,
) -> El {
    // A tab switch lands the contents at once. While the sidebar's flight moves the region's edge
    // they glide with it instead (`App::toggle_sidebar`): what keeps to the start rides the edge,
    // what keeps to the end stays, as Desktop's holdLandingWidth "blocks" does (`screen.tsx:171`).
    let side = host.side();
    let flying = side.edge_flight.is_flying();
    let split_dragging = side.split_resize.dragging();
    let bottom_dragging = side.bottom_resize.dragging();
    let live_split = split_dragging || bottom_dragging;
    let panes = visible_side_panes(host, reg);
    let bottom_w = (side.laid_w.get() - host.sidebar_shown_w() - 16.0).max(0.0);
    let pose_target =
        crate::menus::designated_pose_pane(host, reg, width, bottom_w, geom_known);
    let pose_owner = pose_target
        .and_then(|(p, t)| (t == crate::menus::PosePaneTarget::Launcher).then_some(p));
    let bottom_corners = panes
        .last()
        .and_then(|&last| pose_target.and_then(|(p, t)| (p == last).then_some(t.bottom_corners())));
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
    // While the side slot slides open or shut (`slot_w < w`), `side-region-clip` cuts across
    // `side-body`; using axis-aligned `clip_soft(0.0)` mid-flight avoids forcing a full-panel
    // off-screen render pass (`cut != mask`) on every slide frame. Settled open restores exact
    // rounded corner clipping with zero extra passes (`cut == mask`).
    body = if !clip_rounded {
        body.clip_soft(0.0)
    } else {
        match bottom_corners {
            // Drop bottom clip corner(s) on the certified `PoseOnly` column (leaving `10.0` on any
            // open `ui.panelSidebar` tree edge, while `files-panel` / `html::view` round their bottom
            // `bg_base` paint quads) so `trim_round_mask` clears inherited rounded clipping ahead of
            // `El::retained_layer` without losing a single corner pixel.
            Some([br, bl]) => body.clip_corners([10.0, 10.0, br, bl]),
            None => body.clip_rounded(10.0),
        }
    };

    for (idx, &pane) in panes.iter().enumerate() {
        let ph = if panes.len() == 1 {
            body_col_h
        } else if idx == 0 {
            (body_col_h - body_split_h).max(0.0)
        } else {
            body_split_h
        };
        let pane_el = pane_box(host, p, reg, pane, (width, ph), env_scale, idx == 0, pose_owner);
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

    if !clip_rounded {
        // Mask the 4 outer corner wedges against `p.bg_deep` inside `side-body`'s axis-aligned
        // `clip_soft(0.0)` so full-bleed browser/office/PDF surfaces never paint square corners
        // outside `card_frame`'s `CARD_RADIUS` while sliding, without opening an off-screen pass
        // or touching `card_frame`'s outer raised shadow.
        body = body.child(
            el().key("side-corners")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .corners([CARD_RADIUS; 4])
                .outline(CARD_RADIUS, 0.0, p.bg_deep)
                .a11y_hidden(),
        );
    }

    if flying { body } else { body.instant_changes() }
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
