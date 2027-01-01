//! Non-generic side-column frame and layout helpers compiled once inside `panels`.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_ui::palette::{Elevate as _, Pal};
use rune::{Anim, El, col, el};

use super::super::{SIDE_SPRING, toggle_in_strip, toggle_in_strip_when_open};
use super::slot::SLOT_EPS;
use super::transition::{
    ResolvedTransition, allow_follow_sidebar, col_bottom, corner_mask, side_dim,
    trailing_toggle_scrim,
};
use super::{side_needs_bucket_commits, visible_side_panes};
use crate::drag::note_zones;
use crate::host::PanelsHost;
use crate::keys::closing_side_entry;
use crate::resize::SlotPhase;
use crate::state::flight::PaneFlight;
use crate::state::{
    CloseTabGuardEvent, FocusMode, ResolvedEntry, ResolvedRegion, resolve_side_region, side_open,
};
use crate::{SessionPane, SessionTabs};
use crate::width::{side_width, split_ratio};

/// How far the open side card's elevation shows past the side region's start edge.
const SIDE_BLEED: f32 = 4.0;
/// Corner radius of the raised side card and its fade scrim.
const CARD_RADIUS: f32 = 10.0;

pub(super) struct SideFramePrep {
    pub on_session: bool,
    pub w: f32,
    pub col_open: bool,
    pub expanded: bool,
    pub foot: f32,
    pub in_strip: bool,
    pub left_inset: f32,
    pub slot_w: f32,
    pub resizing_w: bool,
    pub resizing_split: bool,
    pub resizing_bottom: bool,
    pub sidebar_flying: bool,
    pub follow_sidebar: bool,
    pub animate: bool,
    pub layer_top: f32,
    pub top: f32,
    pub sliding: bool,
    pub effective: ResolvedTransition,
}

#[inline(never)]
pub(super) fn prepare_side_frame(
    host: &dyn PanelsHost,
    zoomed_w: f32,
    scale: f32,
    main_top: f32,
) -> SideFramePrep {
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
    let on_session = host.active_session_id().is_some() && !host.settings_open();
    let w = side_width(host, laid_w);
    let col_open = on_session && side_open(host) && w > 0.0;
    let in_strip = toggle_in_strip(host);
    let chrome = host.panel_chrome();
    let expanded = host.timeline_hidden();
    let left_inset = 0.0;
    let slot_w = if col_open { crate::width::side_slot_width(w) } else { 0.0 };
    let side = host.side();
    let resizing_w = side.chat_resize.dragging() || host.sidebar_resizing();
    let resizing_split = side.split_resize.dragging();
    let resizing_bottom = side.bottom_resize.dragging();

    // As in packages/app/src/session/screen.tsx, move the split by layout while sliding or
    // dragging so the header, timeline, pills and composer stay on the same frame, and detach
    // `live_width` once settled so resting shell nodes never block timeline boundary remounts.
    let side_phase = side.live_size.side_motion.phase.get();
    // An already open pane takes the space the sidebar gives back. Let its slot
    // start on the same frame as the sidebar instead of resizing chat up front.
    let sidebar_flying = host.sidebar_flying();
    let allow_follow = allow_follow_sidebar(side.transition.get(), expanded);
    let follow_sidebar = col_open
        && allow_follow
        && sidebar_flying
        && match side_phase {
            SlotPhase::Resting(from) => from > SLOT_EPS,
            SlotPhase::Arming(f) | SlotPhase::Flying(f) => f.from > SLOT_EPS,
            SlotPhase::Dragging => false,
        };
    let retarget = match side_phase {
        SlotPhase::Arming(f) | SlotPhase::Flying(f) => {
            (window_resized || sidebar_flying) && f.target > SLOT_EPS && slot_w > SLOT_EPS
        }
        SlotPhase::Resting(_) => follow_sidebar,
        SlotPhase::Dragging => false,
    };
    let col_bottom = col_bottom(chrome.foot);
    let top = chrome.top;
    let layer_top = if scale > 0.0 {
        ((main_top * scale + 0.5).floor() + ((top - main_top) * scale + 0.5).floor()) / scale
    } else {
        top
    };
    SideFramePrep {
        on_session,
        w,
        col_open,
        expanded,
        foot: chrome.foot,
        in_strip,
        left_inset,
        slot_w,
        resizing_w,
        resizing_split,
        resizing_bottom,
        sidebar_flying,
        follow_sidebar,
        animate: flight == PaneFlight::Owed || retarget,
        layer_top,
        top,
        sliding: false,
        effective: ResolvedTransition {
            w,
            expanded,
            col_bottom,
            bottom_reserve: 0.0,
            allow_follow_sidebar: col_open && allow_follow,
            hold_end: false,
            follow_slot: false,
        },
    }
}

#[inline(never)]
pub(super) fn side_region_outer_base() -> El {
    el().key("side-region")
        .role("complementary")
        .label_static(opencode_i18n::t!("rune.settings.timeline.row.fileLinks.sidePanel"))
        .h_full()
        .motion(if opencode_ui::style::settled_software() {
            rune::Spring::NONE
        } else {
            SIDE_SPRING
        })
        // Desktop moves the side panel by layout (the chat's width springs, `session/screen.tsx`),
        // and Chromium paints a box layout moves on whole device pixels each frame, so the card's
        // ring and shadow keep their resting profile mid-flight instead of blending.
        .motion_snaps()
}

#[inline(never)]
pub(super) fn side_card_base(p: &Pal, col_open: bool) -> El {
    // Mount the card's frame with the column: its border follows the same track even on the
    // first open. At zero opacity no body, plugin output or row layout is needed.
    card_frame(p)
        .key("side-panel")
        .role("region")
        .label_static(opencode_i18n::t!("session.panel.reviewAndFiles"))
        // No ring, as `#review-panel` (`tabIndex={-1}`, `outline-none`, `side-region.tsx:105-109`).
        .focusable(col_open)
        .tab_index(-1)
        .no_focus_ring()
        .grow(1.0)
        .min_h(0.0)
}

#[inline(never)]
pub(super) fn finish_side_card(mut card: El, col_open: bool) -> El {
    if !col_open {
        // Detach the closing/closed side card from `A11yTree` so Review diff rows and
        // `TextRun`s do not slide through UIA during `CLOSE_FADE` (matching `sidebar.rs`).
        card = card.inert().a11y_hidden();
    }
    card
}

#[inline(never)]
pub(super) fn empty_side_body() -> El {
    col().key("side-body").w_full().grow(1.0).min_h(0.0)
}

#[inline(never)]
pub(super) fn wrap_side_body_inner(inner: El) -> El {
    col().w_full().grow(1.0).min_h(0.0).child(inner)
}

pub(super) struct OpenSideBodyPrep<'a> {
    pub reg: Option<Rc<ResolvedRegion>>,
    pub panes: &'static [SessionPane],
    pub held: (Option<&'a ResolvedEntry>, Option<&'a ResolvedEntry>),
    pub cs_key: Option<String>,
    pub csp_key: Option<String>,
    pub pose_target: Option<(SessionPane, crate::menus::PosePaneTarget)>,
    pub body_w: f32,
    pub exact_col_h: f32,
    pub body_col_h: f32,
    pub ratio: f32,
    pub pane_visible: bool,
    pub body_in_strip: bool,
    pub unlisted: bool,
    pub bottom_corners: Option<[f32; 2]>,
    pub body_inputs: u64,
}

#[inline(never)]
pub(super) fn prepare_open_side_body<'a>(
    host: &'a dyn PanelsHost,
    p: &Pal,
    prep: &SideFramePrep,
    zoomed_w: f32,
    bottom_reserve: f32,
    scale: f32,
    measured: Option<f32>,
) -> OpenSideBodyPrep<'a> {
    let side = host.side();
    let compact_side = crate::width::active_compact_in_pane(host, SessionPane::Side);
    let compact_split = crate::width::active_compact_in_pane(host, SessionPane::Split);
    let eff_w = prep.effective.w;
    let compact_bar = eff_w <= 88.0;
    let bucket_step = (prep.resizing_w || prep.resizing_split || prep.resizing_bottom)
        && side_needs_bucket_commits(host);
    let body_w = crate::width::quantize_drag_w(
        &side.body_drag_w,
        eff_w,
        prep.resizing_w,
        compact_side.is_some() || eff_w < 96.0,
        bucket_step,
    );
    let ratio = split_ratio(host);
    let live_col_h = if prep.resizing_bottom {
        side.col_base_h
            .get()
            .map(|base| (base - bottom_reserve).max(0.0))
            .or_else(|| side.col_drag_h.get())
            .unwrap_or(720.0 / host.zoom())
    } else {
        0.0
    };
    let body_col_key = if prep.resizing_bottom {
        crate::width::quantize_drag_w(&side.col_drag_h, live_col_h, true, false, bucket_step)
            .to_bits()
    } else {
        0u32
    };
    let split_key = if prep.resizing_split {
        let est_h = side
            .col_base_h
            .get()
            .map(|base| (base - bottom_reserve).max(0.0))
            .or_else(|| side.col_drag_h.get())
            .unwrap_or(720.0 / host.zoom());
        let exact_sh = (est_h * (1.0 - ratio)).round();
        crate::width::quantize_drag_w(&side.split_drag_h, exact_sh, true, false, bucket_step)
            .to_bits()
    } else {
        ratio.to_bits()
    };
    let (exact_col_h, body_col_h, col_h_known) = if prep.resizing_bottom {
        // Derive exact `side-column` height from idle `col_base_h - bottom_reserve`
        // so split ratio tracks the dock 1:1 with zero `Phase::Down` shift and zero
        // raw `layout_with` registration; only `body_col_h` quantizes to 32 pt buckets.
        (live_col_h, f32::from_bits(body_col_key), false)
    } else {
        let exact = measured.unwrap_or(720.0 / host.zoom());
        side.col_drag_h.set(Some(exact));
        if prep.col_open
            && let Some(m) = measured
        {
            side.col_base_h.set(Some(m + bottom_reserve));
        }
        (
            exact,
            exact,
            measured.is_some_and(|m| m.is_finite() && m > 0.0),
        )
    };
    let pose_scroll = crate::menus::launcher_pose_scroll(host.knobs());
    let pose_chrome = host.pose_chrome_stamp();
    let flying_pose = (pose_scroll || pose_chrome != 0) && prep.sidebar_flying;
    let geom_known = !prep.resizing_w
        && !prep.resizing_split
        && !prep.resizing_bottom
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
    let (panes, held, cs_key, csp_key, pose_target, active_follows_open, reg_stamp) =
        match reg.as_deref() {
            Some(r) => {
                let panes = visible_side_panes(host, r);
                let hs = closing_side_entry(host, r, SessionPane::Side);
                let hsp = closing_side_entry(host, r, SessionPane::Split);
                let csk = compact_side
                    .filter(|(sid, _)| sid == &r.session_id)
                    .map(|(_, k)| k);
                let cspk = compact_split
                    .filter(|(sid, _)| sid == &r.session_id)
                    .map(|(_, k)| k);
                let pt = crate::menus::designated_pose_pane(host, r, body_w, bottom_w, geom_known);
                let stored = if let Some(st) = side.sessions.get(&r.session_id) {
                    &st.tab_state.tabs
                } else {
                    SessionTabs::empty()
                };
                let follows = panes.iter().any(|&pane| {
                    let pane_held = if pane == SessionPane::Split { hsp } else { hs };
                    let selected = pane_held
                        .or_else(|| r.pane_active(pane, stored).and_then(|k| r.entry(&k)));
                    selected.is_some_and(|e| e.plugin != "review" && e.plugin != "file")
                });
                let st = super::super::pane::hash_side_region_stamp(
                    host,
                    p,
                    r,
                    panes,
                    hs,
                    hsp,
                    csk.as_deref(),
                    cspk.as_deref(),
                    unlisted,
                    pt,
                    body_w,
                );
                (panes, (hs, hsp), csk, cspk, pt, follows, st)
            }
            None => (&[][..], (None, None), None, None, None, false, 0u64),
        };
    let pane_visible = if active_follows_open {
        prep.col_open || prep.sliding || host.stage_active()
    } else {
        true
    };
    let body_in_strip = if active_follows_open || prep.col_open {
        prep.in_strip
    } else {
        toggle_in_strip_when_open(host)
    };
    let bottom_corners = side_bottom_corners(panes, pose_target);
    if prep.resizing_bottom && panes.len() > 1 {
        // Keep the lower split pane's live height synced to exact `col_h` when `side-body-{id}`
        // hits its memo on a commit (including if `bottom_reserve` changes while dragging).
        side.live_size
            .split_h
            .snap((exact_col_h * (1.0 - ratio)).round());
    }
    // Hash `body_col_key` (held flat when `bucket_step` is false, else 32 pt quantized) instead of
    // unquantized `exact_col_h` while dragging the bottom dock; `side-bottom-spacer` and
    // `side.live_size.split_h` drive exact layout live, and release commits exact `exact_col_h`.
    let col_h_key = if prep.resizing_bottom {
        body_col_key
    } else {
        exact_col_h.to_bits()
    };
    // `strip::is_pane_focused` runs inside `side-body-{sid}`, so keep composer focus in the stamp
    // whenever it can dim an active strip tab, while skipping rebuilds when the strip is quiet or
    // unfocused with no focused plugin field in the displayed pane tab.
    let composer_dims_strip = host.composer_focused_untracked()
        && match side.focus.mode() {
            FocusMode::Quiet => false,
            FocusMode::Active => true,
            FocusMode::Unfocused => reg.as_deref().is_some_and(|r| {
                let stored = if let Some(st) = side.sessions.get(&r.session_id) {
                    &st.tab_state.tabs
                } else {
                    SessionTabs::empty()
                };
                panes.iter().any(|&pane| {
                    let pane_held = if pane == SessionPane::Split { held.1 } else { held.0 };
                    pane_held
                        .or_else(|| r.pane_active(pane, stored).and_then(|k| r.entry(&k)))
                        .is_some_and(|e| host.plugin_field_focused(e.plugin))
                })
            }),
        };
    let mut h = DefaultHasher::new();
    (
        (p.theme, p.generation, p.dark),
        (
            opencode_i18n::locale().id(),
            opencode_ui::keymap::overrides::version(),
            pose_scroll,
            rune_kit::syntax::web_ready_generation(),
            rune_kit::mermaid::web_ready_generation(),
        ),
        (
            pane_visible,
            body_in_strip,
            compact_bar,
            prep.resizing_w,
            prep.resizing_split,
            prep.resizing_bottom,
            flying_pose,
            geom_known,
        ),
        (body_w.to_bits(), split_key, col_h_key, scale.to_bits()),
        (host.panel_tabs_stamp(), pose_chrome, reg_stamp, host.panel_header_window_drag()),
        host.plugin_surfaces_version(),
        host.plugin_tooltip_version(),
        (composer_dims_strip, opencode_ui::style::a11y_active(), prep.effective.expanded),
        side.reveals_from_end(),
    )
        .hash(&mut h);
    OpenSideBodyPrep {
        reg,
        panes,
        held,
        cs_key,
        csp_key,
        pose_target,
        body_w,
        exact_col_h,
        body_col_h,
        ratio,
        pane_visible,
        body_in_strip,
        unlisted,
        bottom_corners,
        body_inputs: h.finish(),
    }
}

#[inline(never)]
pub(super) fn finish_side_region(
    host: &dyn PanelsHost,
    p: &Pal,
    prep: &SideFramePrep,
    outer: El,
    card: Option<El>,
    main: [f32; 2],
) -> El {
    let side = host.side();
    let eff = prep.effective;
    // Keep the clip outset and the card's matching inset constant. Animating the
    // inset separately from the live clip would halve the gutter on the first frame.
    // The column's fade track lives on a single pinned leaf scrim (`"side-dim"`, matching
    // `"sidebar-dim"` in `sidebar.rs`) instead of subtree opacity on `"side-column"`, so
    // opening/closing fades into `p.bg_deep` in the main pass with zero off-screen render passes.
    // Its heavy body mounts only if this session has shown it; another session's pane never pays
    // for it here. `layer_top` aligns vertically with `<main>`, while `paint_contained_self`
    // locks horizontal snapping to the panel's own left edge while it moves with resizes and
    // `SIDE_SPRING` slides.
    let show_scrim = prep.sliding
        && if prep.col_open { prep.in_strip } else { toggle_in_strip_when_open(host) };
    let clip_right = if show_scrim || (prep.sliding && eff.expanded) { 8.0 } else { 0.0 };
    // Into, out of or across Full panel the column holds its trailing edge at the resting gutter,
    // so the toolbar's trailing controls stay still while the slot's leading edge travels.
    let hold_end = prep.sliding && eff.hold_end && !prep.follow_sidebar;
    // Between Split and Full panel, the leading edge also follows the slot's: the card stays whole
    // and its contents lay out at its live width, rather than the destination layout snapping in
    // under the slot's edge or a held Full-width layout passing under it.
    let follow_slot = hold_end && eff.follow_slot;
    let right = if prep.follow_sidebar {
        Some(prep.slot_w - eff.w - prep.left_inset)
    } else {
        hold_end.then(|| crate::width::side_slot_width(eff.w) - eff.w - clip_right)
    };
    let column = col()
        .key("side-column")
        .pin(
            (!hold_end || follow_slot).then_some(SIDE_BLEED + prep.left_inset),
            Some(prep.layer_top),
            right,
            Some(eff.col_bottom - (prep.layer_top - prep.top)),
        );
    // Its parent's width changes every frame of the slide, and the card takes its new width in
    // the commit that starts it: land both at once, or layout springs drag the card's trailing
    // edge and its toolbar along from where they were. Its trailing edge stays put, so it snaps
    // to whole device pixels where it rests, as it does at rest: a Split and a Full card share
    // their trailing edge, and at fractional scales snapping from their different leading edges
    // would step the toolbar's trailing controls a pixel on the switch.
    let column = if hold_end {
        column.instant_changes()
    } else if prep.sliding || prep.resizing_w {
        column.paint_contained_self()
    } else {
        column
    };
    let mut column = if prep.follow_sidebar || follow_slot {
        column
    } else {
        column.w(eff.w)
    };
    if prep.col_open && prep.resizing_w {
        side.live_size.side_w.snap(eff.w);
        column = column.live_width(&side.live_size.side_w);
    }
    if let Some(card) = card {
        column = column.child(card);
    }
    let shown = prep.col_open || prep.sliding;
    if prep.col_open && prep.resizing_w {
        column = column.child(
            el().key("side-panel-resizing")
                .pin(Some(0.0), Some(0.0), None, None)
                .size(0.0, 0.0)
                .a11y_hidden(),
        );
    }
    let col_bottom_inset = eff.col_bottom - (prep.layer_top - prep.top);
    // These wrappers track the side region's live spring width. Land their own frames with it:
    // if a commit starts a layout spring on either (such as the clip's trailing inset changing at
    // slide start), every later live width step would retarget that spring and leave the trailing
    // edge lagging behind the slot, showing a gap that closes only after the slide settles.
    let reduced = host.reduced_motion() || opencode_ui::style::settled_software();
    let col_area = el()
        .key("side-column-area")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .frame_motion(Anim::INSTANT)
        .child(if prep.col_open { column } else { column.inert() })
        .children(show_scrim.then(|| {
            trailing_toggle_scrim(p, prep.layer_top, CARD_RADIUS, 8.0 - clip_right)
        }))
        .child(side_dim(
            p,
            [SIDE_BLEED + prep.left_inset, prep.layer_top, col_bottom_inset, eff.w],
            CARD_RADIUS,
            prep.col_open,
            prep.sliding,
            eff.expanded,
            reduced,
        ));
    // Fade the whole column area, not the card alone: the trailing toggle scrim is a sibling of
    // the card and would otherwise stay at its fixed `bg_base` colour while the card fades in.
    let col_area = if shown && !reduced {
        col_area.opacity(1.0)
    } else {
        col_area.opacity(if shown { 1.0 } else { 0.0 }).opacity_motion(opencode_ui::style::INSTANT)
    };
    let mut bottom_spacer =
        el().key("side-bottom-spacer")
            .w_full()
            .h(if shown { eff.bottom_reserve } else { 0.0 });
    if prep.col_open && prep.resizing_bottom && eff.bottom_reserve > 0.0 {
        side.live_size.bottom_reserve_h.snap(eff.bottom_reserve);
        bottom_spacer = bottom_spacer.live_height(&side.live_size.bottom_reserve_h);
    }
    let clip = col()
        .key("side-region-clip")
        .pin(Some(-SIDE_BLEED), Some(0.0), Some(clip_right), Some(0.0))
        .clip_soft(0.0)
        .frame_motion(Anim::INSTANT)
        .child(col_area)
        .child(bottom_spacer);
    el().key("side-region-wrap")
        .h_full()
        .paint_contained(main)
        .child(outer.child(clip))
}

pub(super) struct StoryCardPrep<'a> {
    pub reg: Rc<ResolvedRegion>,
    pub panes: &'static [SessionPane],
    pub ratio: f32,
    pub pose_target: Option<(SessionPane, crate::menus::PosePaneTarget)>,
    pub held: (Option<&'a ResolvedEntry>, Option<&'a ResolvedEntry>),
    pub cs_key: Option<String>,
    pub csp_key: Option<String>,
    pub flags: (bool, bool, bool),
}

#[inline(never)]
pub(super) fn prepare_story_card<'a>(
    host: &'a dyn PanelsHost,
    width: f32,
    height: f32,
) -> Option<StoryCardPrep<'a>> {
    crate::state::flight::note_committed(host);
    let reg = resolve_side_region(host)?;
    let geom_known = width.is_finite() && width > 0.0 && height.is_finite() && height > 0.0;
    let ratio = split_ratio(host);
    let panes = visible_side_panes(host, &reg);
    let bottom_w = (host.side().laid_w.get() - host.sidebar_shown_w() - 16.0).max(0.0);
    let pose_target = crate::menus::designated_pose_pane(host, &reg, width, bottom_w, geom_known);
    let held = (
        closing_side_entry(host, &reg, SessionPane::Side),
        closing_side_entry(host, &reg, SessionPane::Split),
    );
    let cs_key = crate::width::active_compact_in_pane(host, SessionPane::Side)
        .filter(|(sid, _)| sid == &reg.session_id)
        .map(|(_, k)| k);
    let csp_key = crate::width::active_compact_in_pane(host, SessionPane::Split)
        .filter(|(sid, _)| sid == &reg.session_id)
        .map(|(_, k)| k);
    let flags = (
        side_open(host) || host.stage_active(),
        toggle_in_strip(host),
        crate::state::routed_unlisted(host),
    );
    Some(StoryCardPrep {
        reg,
        panes,
        ratio,
        pose_target,
        held,
        cs_key,
        csp_key,
        flags,
    })
}

#[inline(never)]
pub(super) fn finish_story_card(
    p: &Pal,
    width: f32,
    height: f32,
    body: El,
    bottom_corners: Option<[f32; 2]>,
) -> El {
    card_frame(p)
        .child(wrap_body_clip(p, body, true, bottom_corners))
        .key("side-panel")
        .size(width, height)
}

#[inline(never)]
fn card_frame(p: &Pal) -> El {
    col().w_full().radius(CARD_RADIUS).fill(p.bg_base).elevate(p.raised)
}

pub(super) fn side_bottom_corners(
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
#[inline(never)]
pub(super) fn wrap_body_clip(
    p: &Pal,
    body: El,
    clip_rounded: bool,
    bottom_corners: Option<[f32; 2]>,
) -> El {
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
            // the scrollport without losing a single corner pixel.
            Some([br, bl]) => wrap.clip_corners([CARD_RADIUS, CARD_RADIUS, br, bl]),
            None => wrap.clip_rounded(CARD_RADIUS),
        }
    };
    wrap = wrap.child(body);
    if !clip_rounded { wrap = wrap.child(corner_mask(p, CARD_RADIUS)); }
    wrap
}

pub(super) struct RegionBodyPrep {
    pub live_split: bool,
    pub pose_owner: Option<SessionPane>,
    pub split_h: f32,
    pub body_split_h: f32,
    pub pane_hs: [f32; 2],
    pub anchor_h: f32,
}

#[inline(never)]
pub(super) fn prepare_region_body(
    host: &dyn PanelsHost,
    panes_len: usize,
    col_h: f32,
    body_col_h: f32,
    ratio: f32,
    pose_target: Option<(SessionPane, crate::menus::PosePaneTarget)>,
) -> RegionBodyPrep {
    let side = host.side_untracked();
    let split_dragging = side.split_resize.dragging();
    let bottom_dragging = side.bottom_resize.dragging();
    let live_split = split_dragging || bottom_dragging;
    let pose_owner =
        pose_target.and_then(|(p, t)| (t == crate::menus::PosePaneTarget::Launcher).then_some(p));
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
    let pane_hs = if panes_len == 1 {
        [body_col_h, body_col_h]
    } else {
        [(body_col_h - body_split_h).max(0.0), body_split_h]
    };
    let anchor_h = if panes_len > 1 {
        if live_split {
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
        }
    } else {
        split_h
    };
    RegionBodyPrep {
        live_split,
        pose_owner,
        split_h,
        body_split_h,
        pane_hs,
        anchor_h,
    }
}

#[inline(never)]
pub(super) fn assemble_region_body(
    host: &dyn PanelsHost,
    p: &Pal,
    mut body: El,
    prep: &RegionBodyPrep,
    pane_els: [Option<El>; 2],
    handle: Option<El>,
) -> El {
    let side = host.side_untracked();
    for (idx, pane_el) in pane_els.into_iter().enumerate() {
        let Some(pane_el) = pane_el else { continue };
        // The lower pane takes its height from the split, under a 1 px `border-base` rule.
        let sized = if idx == 0 {
            pane_el.grow(1.0).min_h(0.0)
        } else {
            // Keep authored `.h(...)` on `body_split_h` so `side-body-{id}` debug reuse checks
            // match across live-size drags while `live_height` drives exact `split_h`
            // (at rest `body_split_h == split_h`).
            let mut lower = col()
                .key("side-split-lower")
                .w_full()
                .h(prep.body_split_h)
                .paint_contained_self()
                .child(el().w_full().h(1.0).fill(p.border))
                .child(pane_el.grow(1.0).min_h(0.0));
            if prep.live_split {
                side.live_size.split_h.snap(prep.split_h);
                lower = lower.live_height(&side.live_size.split_h);
            }
            lower
        };
        body = body.child(sized);
    }
    if let Some(handle) = handle {
        body = body.child(handle);
    }
    body
}

pub(super) fn focus_side_body(host: &mut dyn PanelsHost) {
    {
        let side = host.side_mut();
        side.focus.press();
        side.menu.close();
        side.close_guard.step(CloseTabGuardEvent::RegionOpened);
    }
    host.set_composer_focused(false);
}
