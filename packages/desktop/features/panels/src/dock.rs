//! The bottom pane across the session screen (`SessionPane::Bottom`), and the inset it reserves.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::{Cursor, Cx, Drag, El, Phase, Tx, col};
use opencode_ui::palette::{Elevate as _, Pal};

use crate::SessionPane;
use crate::host::PanelsHost;
use crate::resize::{DragAxis, DragDirection, ResizeEvent, StepOutcome, split_drag, step_resize_drag};
use crate::state::{BOTTOM_MIN_H, ResolvedRegion, bottom_open, session_side_mut};
use crate::tabs::session_tab_pane;
use crate::view::{SIDE_SPRING, pane_box};
use crate::width::bottom_height;

/// Pinned tabs always live at the side (`resolve_side_region_now`). A bottom tab must
/// therefore be stored in that pane, or be a New tab in it. Only ask providers then;
/// an empty dock doesn't need the Review file count or a terminal's title.
pub fn bottom_has_candidate(host: &dyn PanelsHost) -> bool {
    let Some(id) = host.panel_session_id() else { return false };
    let side = host.side();
    side.adding.iter().any(|n| n.session_id == id && n.pane == SessionPane::Bottom)
        || side.sessions.get(id).is_some_and(|s| {
            let tabs = &s.tab_state.tabs;
            tabs.all.iter().any(|k| session_tab_pane(tabs, k) == SessionPane::Bottom)
        })
}

/// Extra bottom inset reserved inside `window` when the bottom pane is open, so `panel` and
/// `side-column` sit cleanly above it without changing `window/panel`'s element path. `reg` is the
/// routed session's side region, resolved once per view for this and [`bottom_dock`].
pub fn bottom_reserve_height(host: &dyn PanelsHost, reg: Option<&ResolvedRegion>) -> f32 {
    if host.active_session_id().is_none() || host.settings_open() {
        return 0.0;
    }
    if let Some(reg) = reg {
        let has_bottom = !reg.pane_entries(SessionPane::Bottom).is_empty()
            || host
                .side()
                .adding
                .iter()
                .any(|n| n.session_id == reg.session_id && n.pane == SessionPane::Bottom);
        if has_bottom && bottom_open(host) {
            return bottom_height(host) + 8.0;
        }
    }
    0.0
}

/// The tallest a drag takes the bottom pane: 70% of the main area above `window.bottom`.
fn bottom_pane_max<H: PanelsHost + 'static>(host: &H, cx: &Cx<H>) -> f32 {
    let h = cx
        .layout_size("window-main")
        .or_else(|| cx.layout_size("zoom"))
        .map_or(820.0 / host.zoom(), |[_, h]| h);
    (h * 0.7).round()
}

/// The bottom pane across the session screen, while any tab is in it.
///
/// The inner body is wrapped in `rune::region_with("bottom-body", ...)` beneath a thin outer height
/// wrapper so drags track at 1 px via Taffy while unrelated shell frames reuse the built subtree.
/// Replays `resolve_side_region(host)` inside the region so every `Tracked` dependency of `reg`
/// (including `launchers`, `tab.group`, `tab.fallback`, and `e.pane`) invalidates cleanly.
pub fn bottom_dock<H: PanelsHost + 'static>(
    host: &H,
    reg: Option<&ResolvedRegion>,
    p: &Pal,
    cx: &mut Cx<H>,
) -> Option<El> {
    if host.active_session_id().is_none() || host.settings_open() {
        return None;
    }

    let reg = reg?;
    let entries = reg.pane_entries(SessionPane::Bottom);
    let side = host.side();
    let has_adding = side.adding.iter().any(|n| n.session_id == reg.session_id && n.pane == SessionPane::Bottom);
    if entries.is_empty() && !has_adding {
        return None;
    }
    let open = bottom_open(host);
    let h = bottom_height(host);
    let max_h = bottom_pane_max(host, cx);
    let scale = cx.env().scale;
    let pane_w = side.laid_w.get() - host.sidebar_shown_w() - 16.0;
    let mut eh = DefaultHasher::new();
    (&reg.session_id, &reg.view_session, &reg.directory, side.resolved_gen.get(), entries.len()).hash(&mut eh);
    let pane_active = side
        .sessions
        .get(&reg.session_id)
        .and_then(|st| reg.pane_active(SessionPane::Bottom, &st.tab_state.tabs));
    let held_active = crate::keys::closing_side_entry(host, reg, SessionPane::Bottom).map(|e| e.key.as_str());
    let focused_key = held_active.or(pane_active.as_deref());
    for e in &entries {
        let active = focused_key == Some(e.key.as_str());
        (
            (&e.key, e.plugin, e.pane as u8, &e.tab.id, &e.tab.title, e.tab.icon.as_ref().map(|ic| (ic.name(), ic.as_dynamic().map(rune::OwnedIcon::id))), &e.tab.file),
            (&e.tab.badge, e.tab.group, e.tab.pinned, e.tab.first, e.tab.fallback, e.tab.closable as u8),
            (e.tab.missing, e.tab.hidden, e.tab.transient, e.tab.draggable),
            e.provider.lead_stamp(host, p, &e.tab, active),
        )
            .hash(&mut eh);
    }
    let compact = crate::width::active_compact_in_pane(host, SessionPane::Bottom);
    let resizing_w = host.sidebar_resizing();
    let resizing_h = side.bottom_resize.dragging();
    let bucket_step = host.needs_drag_bucket_commits(SessionPane::Bottom);
    let body_w = crate::width::quantize_drag_w(&side.bottom_drag_w, pane_w, resizing_w, compact.is_some(), bucket_step);
    let body_h = crate::width::quantize_drag_w(&side.bottom_drag_h, h, resizing_h, compact.is_some(), bucket_step);
    let pose_scroll = crate::menus::launcher_pose_scroll(host.knobs());
    let body_inputs = (
        (p.theme, p.generation, p.dark),
        opencode_i18n::locale().id(),
        (opencode_ui::keymap::overrides::version(), pose_scroll, rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()),
        (open, resizing_w, resizing_h, body_w.to_bits(), body_h.to_bits(), scale.to_bits()),
        compact,
        (host.panel_tabs_stamp(), host.pose_chrome_stamp()),
        host.plugin_surfaces_version(),
        host.plugin_tooltip_version(),
        (host.composer_focused_untracked(), host.stage_active(), host.narrow(), opencode_ui::style::a11y_active()),
        eh.finish(),
    );
    let body = rune::region_with("bottom-body", body_inputs, || {
        // Replays cached `ResolvedRegion` tracked reads into this region (O(1) cache hit).
        let Some(live_reg) = crate::state::resolve_side_region(host) else {
            return col().key("bottom-body").w_full().grow(1.0).min_h(0.0);
        };
        let geom_known = open
            && !resizing_w
            && !resizing_h
            && body_w.is_finite()
            && body_w > 0.0
            && body_h.is_finite()
            && body_h > 0.0
            && scale.is_finite()
            && scale > 0.0;
        let side_w = crate::width::side_width(host, host.side().laid_w.get());
        let pose_target =
            crate::menus::designated_pose_pane(host, &live_reg, side_w, body_w, geom_known);
        let pose_owner = pose_target
            .and_then(|(p, t)| (t == crate::menus::PosePaneTarget::Launcher).then_some(p));
        let bottom_corners = pose_target
            .and_then(|(p, t)| (p == SessionPane::Bottom).then_some(t.bottom_corners()));
        let mut frame = col()
            .key("bottom-body")
            .w_full()
            .grow(1.0)
            .min_h(0.0);
        frame = match bottom_corners {
            Some([br, bl]) => frame.clip_corners([10.0, 10.0, br, bl]),
            None => frame.clip_rounded(10.0),
        };
        // The dock spans the window past the sidebar, 8 in from each side.
        frame.child(
            pane_box(
                host,
                p,
                &live_reg,
                SessionPane::Bottom,
                (body_w, body_h),
                scale,
                false,
                pose_owner,
            )
            .grow(1.0)
            .min_h(0.0),
        )
    });
    let handle = rune::el()
        .key("bottom-resize")
        .w_full()
        .h(8.0)
        .cursor(Cursor::ResizeRow)
        .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| on_bottom_resize_drag(s, h, max_h, d, tx));
    let mut card = col()
        .key("bottom-panel")
        .role("region")
        .label_static(opencode_i18n::t!("session.panel.bottom"))
        .focusable(open)
        .tab_index(-1)
        .no_focus_ring()
        .w_full()
        .h(h)
        .paint_contained_self()
        .radius(10.0)
        .fill(p.bg_base)
        .elevate(p.raised)
        .on_press(|s: &mut H| focus_bottom_pane(s))
        .child(body);
    if open && resizing_h {
        side.live_size.bottom_h.snap(h);
        card = card.live_height(&side.live_size.bottom_h);
    }
    // Hidden rather than unmounted, so its terminals keep their screens (`screen.tsx:544`); its
    // height flies shut and open on the side region's spring. Keeping the height wrapper outside
    // `region_with("bottom-body", ...)` and binding `live_height` during active drags tracks the
    // pointer at 1 px via in-place Taffy relayout with 0 view rebuilds.
    let mut outer = col()
        .key("bottom-dock")
        .w_full()
        .h(if open { h + 16.0 } else { 0.0 })
        .clip_soft(0.0)
        .motion(SIDE_SPRING)
        .pl(8.0)
        .pr(8.0)
        .child(col().w_full().pb(8.0).child(handle).child(card));
    if open && resizing_h {
        side.live_size.bottom_dock_h.snap(h + 16.0);
        outer = outer.live_height(&side.live_size.bottom_dock_h);
    }
    Some(if open { outer } else { outer.inert() })
}

fn on_bottom_resize_drag(host: &mut dyn PanelsHost, h: f32, max_h: f32, d: &Drag, tx: &mut Tx) {
    use crate::width::{CompactDrag, CompactDragEffect, CompactDragEvent, active_compact_in_pane, set_panel_compact};
    let mut stored = match host.panel_session_id() {
        Some(sid) => host.side().sessions.get(host.panel_root(sid)).and_then(|st| st.bottom_height),
        None if matches!(d.phase, Phase::Up) => None,
        None => return tx.live_only(),
    };
    let min_h = BOTTOM_MIN_H;
    let hi_h = max_h.max(min_h);
    let mut mutated = false;
    match d.phase {
        Phase::Down => {
            let active_compact = active_compact_in_pane(host, SessionPane::Bottom);
            if (active_compact.is_some() && d.clicks <= 1) || !matches!(host.side().compact.bottom_drag, CompactDrag::Idle) {
                mutated = true;
                host.side_mut().compact.bottom_drag.step(CompactDragEvent::Down { active_compact, clicks: d.clicks });
            }
        }
        Phase::Move => {
            if matches!(host.side().compact.bottom_drag, CompactDrag::Armed { .. })
                && let CompactDragEffect::Promote(ps, pk) = host.side_mut().compact.bottom_drag.step(CompactDragEvent::Move)
            {
                mutated = true;
                set_panel_compact(host, &ps, &pk, false);
                // Seed anchor and initial size from the promoted full-mode minimum so there is
                // zero dead drag zone and zero 1-frame flash while keeping original `stored`.
                let promoted_h = min_h.min(hi_h);
                {
                    let side = host.side();
                    side.bottom_resize.reanchor(promoted_h, min_h, hi_h);
                    side.live_drag.clear(DragAxis::Bottom);
                }
                if stored.map(f32::to_bits) != Some(promoted_h.to_bits()) {
                    if let Some(sid) = host.panel_session_id().map(str::to_owned) {
                        session_side_mut(host, &sid).bottom_height = Some(promoted_h);
                    }
                    stored = Some(promoted_h);
                }
            }
        }
        Phase::Up => {
            if !matches!(host.side().compact.bottom_drag, CompactDrag::Idle) {
                mutated = true;
                if let CompactDragEffect::Restore(ps, pk) = host.side_mut().compact.bottom_drag.step(CompactDragEvent::Up { cancelled: d.cancelled() }) {
                    set_panel_compact(host, &ps, &pk, true);
                }
            }
        }
    }
    let event = match d.phase {
        Phase::Down => ResizeEvent::Down { size: h, min: min_h, max: hi_h, stored, clicks: d.clicks },
        Phase::Move => ResizeEvent::Move { position: d.dy, direction: DragDirection::Reversed },
        Phase::Up => ResizeEvent::Up { cancelled: d.cancelled() },
    };
    let outcome = step_resize_drag(
        host,
        DragAxis::Bottom,
        event,
        |s| &s.bottom_resize,
        |s| &mut s.bottom_resize,
        stored,
        |next_h| split_drag::clamp_value(next_h, min_h, hi_h),
        |st, v| st.bottom_height = v,
    );
    let sync_live = |host: &dyn PanelsHost| -> (f32, Option<f32>) {
        let next_h = bottom_height(host);
        let next_reserve = next_h + 8.0;
        let side = host.side();
        side.live_size.bottom_h.snap(next_h);
        side.live_size.bottom_dock_h.snap(next_h + 16.0);
        side.live_size.bottom_reserve_h.snap(next_reserve);
        let next_col_h = side.col_base_h.get().map(|base| (base - next_reserve).max(0.0));
        if let Some(col_h) = next_col_h {
            let next_split_h = (col_h * (1.0 - crate::width::split_ratio(host))).round();
            side.live_size.split_h.snap(next_split_h);
        }
        (next_h, next_col_h)
    };
    match outcome {
        StepOutcome::Unchanged if !mutated => tx.live_only(),
        StepOutcome::LiveMoved(_) if !mutated => {
            let (next_h, next_col_h) = sync_live(host);
            let side = host.side();
            let threshold = !bottom_open(host) || active_compact_in_pane(host, SessionPane::Bottom).is_some();
            let bottom_crossed = host.needs_drag_bucket_commits(SessionPane::Bottom)
                && crate::width::drag_bucket_crossed(&side.bottom_drag_h, next_h);
            let side_crossed = crate::state::side_open(host)
                && crate::view::side_needs_bucket_commits(host)
                && next_col_h.is_some_and(|ch| crate::width::drag_bucket_crossed(&side.col_drag_h, ch));
            if threshold || bottom_crossed || side_crossed { tx.instant(); } else { tx.live_only(); }
        }
        StepOutcome::Unchanged | StepOutcome::LiveMoved(_) | StepOutcome::Committed => {
            let _ = sync_live(host);
            tx.instant();
        }
    }
}

fn focus_bottom_pane(host: &mut dyn PanelsHost) {
    {
        let side = host.side_mut();
        side.focus.focus();
        side.active_pane_focus = SessionPane::Bottom;
    }
    host.set_composer_focused(false);
}
