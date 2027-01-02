//! Side region, split pane, bottom pane, tab strip, New Tab launchers, and `Recently closed` UI
//! (`packages/app/src/runtime/plugin/side-region.tsx`, `closed-tabs-view.tsx`).

mod pane;
mod region;
mod strip;

use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use rune::{Anim, Cursor, Drag, El, Icon, Phase, Spring, Tx, el, icon};

use crate::SessionPane;
use crate::host::PanelsHost;
use crate::resize::{DragAxis, DragDirection, ResizeEvent, StepOutcome, split_drag, step_resize_drag};
use crate::state::{SPLIT_MIN_H, press_side_toggle, session_side_mut, side_open};
use crate::width::{
    SESSION_MIN_W, TARGET_WIDTH_KEY, chat_width, chat_width_max, session_row_available,
    side_slot_width, side_width, split_ratio, target_timeline_width,
};

pub use crate::dock::{bottom_dock, bottom_dock_active, bottom_reserve_height};
pub use crate::menus::context_menus;
pub use region::{header_slot_width, side_region, story_card};
pub use strip::TAB_UI;

pub(crate) use pane::{pane_box, pane_shows_new_tab_view};
pub(crate) use region::{SLOT_EPS, apply_slot_height, arm_pending_slots, side_needs_bucket_commits, visible_side_panes};
pub(crate) use strip::safe_id;

/// Shared panel spring matching `view/sidebar.rs::SIDEBAR_SPRING` and `panel-motion.ts`.
pub const SIDE_SPRING: Spring = Spring::new(0.3, 0.0);
/// How long a SIDE_SPRING flight takes to come wholly to rest, its last stretch far under a
/// thousandth of a point, so what changes once it lands changes out of sight.
pub const SIDE_REST: f64 = 1.0;

const INSTANT: Anim = Anim::INSTANT;

/// Three-state panel layout glyphs on the `20×20` layout grid (`2.917..17.084`):
/// - `LAYOUT_RIGHT`: chat only (unfilled frame with centered bottom composer bar).
/// - `LAYOUT_RIGHT_FULL`: 50/50 split (unfilled left pane, tinted right pane).
/// - `LAYOUT_FULL`: full panel (full tinted canvas with centered bottom composer bar).
pub static LAYOUT_RIGHT: Icon = Icon {
    name: "layout-right",
    view: 20.0,
    body: r#"<path d="M2.917 2.916H17.084V17.083H2.917Z" stroke="currentColor" stroke-linecap="square"/><rect x="6.25" y="13.3" width="7.5" height="1.6" fill="currentColor"/>"#,
};

pub static LAYOUT_RIGHT_FULL: Icon = Icon {
    name: "layout-right-full",
    view: 20.0,
    body: r#"<path d="M10 2.916H17.084V17.083H10Z" fill="currentColor" fill-opacity="0.20"/><path d="M2.917 2.916H17.084V17.083H2.917ZM10 2.916V17.083" stroke="currentColor" stroke-linecap="square"/>"#,
};

pub static LAYOUT_FULL: Icon = Icon {
    name: "layout-full",
    view: 20.0,
    body: r#"<path d="M2.917 2.916H17.084V17.083H2.917Z" fill="currentColor" fill-opacity="0.20"/><path d="M2.917 2.916H17.084V17.083H2.917Z" stroke="currentColor" stroke-linecap="square"/><rect x="6.25" y="13.3" width="7.5" height="1.6" fill="currentColor"/>"#,
};

/// Expand glyph (`⤢`) for the per-pane layout switcher's Split state.
pub static PANEL_EXPAND: Icon = Icon {
    name: "panel-expand",
    view: 20.0,
    body: r#"<path d="M11.5 4.5h4v4M8.5 15.5h-4v-4M15.5 4.5l-4.5 4.5M4.5 15.5L9 11" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Restore glyph (`⤡`) for the per-pane layout switcher's Full panel state.
pub static PANEL_RESTORE: Icon = Icon {
    name: "panel-restore",
    view: 20.0,
    body: r#"<path d="M15 9h-4V5M5 11h4v4M11 9l4.5-4.5M9 11l-4.5 4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// The review toggle's own glyphs (`session-header-actions.tsx`), mirrored so its pane sits on
/// the right, as Desktop draws them at 16 px, while the layout tray is off.
static REVIEW_RIGHT: Icon = Icon {
    name: "review-right",
    view: 20.0,
    body: r#"<g transform="matrix(-1 0 0 1 20 0)"><path d="M2.917 2.916H17.084V17.083H2.917ZM7.917 2.916V17.083" stroke="currentColor" stroke-linecap="square"/></g>"#,
};

static REVIEW_RIGHT_FULL: Icon = Icon {
    name: "review-right-full",
    view: 20.0,
    body: r#"<g transform="matrix(-1 0 0 1 20 0)"><path d="M2.917 2.916H7.917V17.083H2.917Z" fill="currentColor"/><path d="M2.917 2.916H17.084V17.083H2.917ZM7.917 2.916V17.083" stroke="currentColor" stroke-linecap="square"/></g>"#,
};

/// Interior fill-only overlay for `side-toggle` so `Chat only <-> Full` fades the tint over the
/// opaque `LAYOUT_RIGHT` stroke/bar without a mid-crossfade stroke opacity dip.
static LAYOUT_FULL_TINT: Icon = Icon {
    name: "layout-full-tint",
    view: 20.0,
    body: r#"<path d="M2.917 2.916H17.084V17.083H2.917Z" fill="currentColor" fill-opacity="0.20"/>"#,
};

/// The split's `ResizeHandle` (`direction="vertical" edge="start"`, `resize-handle.css`,
/// `opencode#67765`): 8 tall across the lower pane's top edge, sizing it between `SPLIT_MIN_H`
/// and the column less `SPLIT_MIN_H`.
fn split_handle<H: PanelsHost + 'static>(col_h: f32, split_h: f32, anchor_h: f32) -> El {
    el().key("side-split-resize")
        .pin(Some(0.0), None, Some(0.0), Some(anchor_h - 4.0))
        .h(8.0)
        .cursor(Cursor::ResizeRow)
        .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| on_split_resize_drag(s, col_h, split_h, d, tx))
}

/// Persistent top-end side-panel toggle button (`SessionReviewToggle` in `packages/app/src/session/screen.tsx`,
/// mirroring `sidebar_toggle`): one mounted button rides `SIDE_SPRING` across its reserved slots in
/// the session header and the open side strip (`side-toggle-slot`) without unmounting or clipping
/// inside `side-region-clip` while its glyph cross-fades `LAYOUT_RIGHT` <-> `LAYOUT_RIGHT_FULL`.
/// Pressing toggles the side region (hovering also opens the layout tray when enabled); while the open strip owns the toggle
/// (`toggle_in_strip`), `side-toggle-slot` holds the Tab stop right after the strip's `+`
/// (`opencode#65213`, `UP-131`) and `side-toggle` draws its focus ring. The host pins the unpinned
/// 28×28 button at its `(top, right)` anchor insets in `window`.
pub struct SideToggle {
    pub el: El,
    pub top: f32,
    pub right: f32,
    pub resizing: bool,
}

pub fn side_toggle<H: PanelsHost + 'static>(host: &H, p: &Pal) -> Option<SideToggle> {
    let toggle = side_toggle_shell(host, p)?;
    Some(SideToggle { el: toggle.el.on_press(|s: &mut H, tx: &mut Tx| press_side_toggle(s, tx)), ..toggle })
}

/// Whether the floating top-end `side-toggle` chrome button is shown: active session header in a
/// wide non-settings window outside Storybook `--stage` captures (matching `shell/view/header.rs`
/// and `view/pane.rs`, where neither slot is reserved on stage).
fn side_toggle_shown(host: &dyn PanelsHost) -> bool {
    let Some(sid) = host.active_session_id() else { return false };
    !host.settings_open() && !host.narrow() && !host.stage_active() && host.session_has_header(sid)
}

/// Whether the open side region's first strip reserves the toggle's slot and Tab stop instead of
/// the chat header (`opencode#65213`, `UP-131`). Returns `false` when the open `Side` pane is a
/// chromeless sole-tab compact strip so the chat header reserves `header-side-slot` beside the
/// sliding toggle.
/// Like [`toggle_in_strip`], ignoring `side_open(host)` so retained closed side bodies hash and
/// render the same toggle-slot flag they use when open without duplicating the condition.
pub(super) fn toggle_in_strip_when_open(host: &dyn PanelsHost) -> bool {
    side_toggle_shown(host)
        && !crate::width::side_bar_hidden(host)
        && session_row_available(host, host.side().laid_w.get()) > 0.0
}

pub fn toggle_in_strip(host: &dyn PanelsHost) -> bool {
    side_open(host) && toggle_in_strip_when_open(host)
}

fn side_toggle_shell(host: &dyn PanelsHost, p: &Pal) -> Option<SideToggle> {
    // A narrow window has none (`screen.tsx:456`).
    if !side_toggle_shown(host) {
        return None;
    }
    let open = side_open(host);
    let expanded = open && host.timeline_hidden();
    let laid_w = host.side().laid_w.get();
    let in_strip = open && !crate::width::side_bar_hidden(host) && session_row_available(host, laid_w) > 0.0;
    // On the session header's and strip's centre line, 12 pt inside the card's end edge (`8 + 12 = 20`).
    // When the side region is open without a tab bar (sole-tab compact strip), slide inward on
    // `SIDE_SPRING` along the chat panel's end edge (never when expanded full width).
    let side_offset = if open && !in_strip && !expanded {
        side_slot_width(side_width(host, laid_w))
    } else {
        0.0
    };
    let top = host.panel_chrome().top + 10.0;
    let right = 20.0 + side_offset;
    let sw = opencode_ui::style::settled_software();
    let resizing = host.side().is_resizing() || host.sidebar_resizing();
    let icon_fade: Anim = if sw { INSTANT } else { SIDE_SPRING.into() };
    let tray = host.layout_tray();
    let (split_glyph, closed_glyph) = if tray { (&LAYOUT_RIGHT_FULL, &LAYOUT_RIGHT) } else { (&REVIEW_RIGHT_FULL, &REVIEW_RIGHT) };
    let label = if tray { opencode_i18n::t!("rune.panel.toggle") } else { opencode_i18n::t!("command.review.toggle") };
    let toggle = el()
        .key("side-toggle")
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .no_window_drag();
    // Omit the tooltip while the layout tray is on so it does not overlap the hover tray.
    let toggle = if tray { toggle } else { toggle.help(label).help_keys(Bind::SideToggle.keycaps()) };
    let toggle = if in_strip {
        toggle
            .focusable(false)
            .a11y_hidden()
            .focus_ring_for("side-toggle-slot", opencode_ui::focus::WIDTH, opencode_ui::focus::INSET, opencode_ui::focus::color(p))
    } else {
        toggle
            .role("button")
            // `SessionHeaderActions`: toggle label (and keybind tooltip when the tray is off).
            .label_static(label)
            .expanded(open)
            .focus_inset(p)
    };
    let el = toggle
        .child(
            icon(split_glyph, 16.0)
                .color(p.icon_muted)
                .mirror_in_rtl()
                .absolute(6.0, 6.0)
                .opacity(if open && !expanded { 1.0 } else { 0.0 })
                .opacity_motion(icon_fade),
        )
        .child(
            icon(closed_glyph, 16.0)
                .color(p.icon_muted)
                .mirror_in_rtl()
                .absolute(6.0, 6.0)
                .opacity(if open && !expanded { 0.0 } else { 1.0 })
                .opacity_motion(icon_fade),
        )
        .child(
            icon(&LAYOUT_FULL_TINT, 16.0)
                .color(p.icon_muted)
                .absolute(6.0, 6.0)
                .opacity(if expanded { 1.0 } else { 0.0 })
                .opacity_motion(icon_fade),
        );
    Some(SideToggle { el, top, right, resizing })
}

/// The chat panel's `ResizeHandle` (`screen.tsx`): 8 wide across the gap after the chat panel.
/// A drag sets the session's chat width, 1:1 with the pointer, between `SESSION_MIN_W` and what
/// leaves the side region `SIDE_PANE_MIN_W`; the side region takes the rest. A double press
/// does nothing, as Desktop's handle ignores one.
pub fn resize_handle<H: PanelsHost + 'static>(host: &H, _p: &Pal, zoomed_w: f32) -> Option<El> {
    if host.active_session_id().is_none() || host.settings_open() {
        return None;
    }
    let side = host.side();
    let resizing_w = side.chat_resize.dragging() || host.sidebar_resizing();
    let side_flying = side.is_side_flying();
    if side_flying {
        rune::Tracked::token(&side.live_size.side_motion.settled).record();
    }
    let sidebar_flying = !resizing_w && host.sidebar_flying();
    let flying = sidebar_flying || side_flying;
    // Hold only the estimates during live layout. Mounted text wraps at the real
    // width; removing the marker on release or landing refreshes cold row heights.
    let estimate = if resizing_w || flying {
        let key = "timeline-estimate-width";
        rune::memo::layout_with(key, |r| r[2])
            .or_else(|| rune::memo::layout_with("timeline", |r| r[2]))
            .map(|held| el().key(key).absolute(0.0, 0.0).size(held, 0.0).inert())
    } else {
        None
    };
    // Publish the destination timeline width only while a non-drag width spring is in flight so
    // tables solve directly for the landing width and idle/drag frames never read `window-main`.
    let target = if flying && !resizing_w && !host.narrow() {
        let main_w = if zoomed_w > 0.0 {
            zoomed_w
        } else {
            rune::memo::layout_with("window-main", |r| r[2])
                .or_else(|| rune::memo::layout_with("zoom", |r| r[2]))
                .unwrap_or(0.0)
        };
        target_timeline_width(host, main_w)
            .map(|w| el().key(TARGET_WIDTH_KEY).absolute(0.0, 0.0).size(w, 0.0).inert())
    } else {
        None
    };
    let markers = match (estimate, target) {
        (Some(e), Some(t)) => Some(e.child(t)),
        (e, t) => e.or(t),
    };
    // The left sidebar can resize the timeline without a mounted side region.
    if host.timeline_hidden() || !side_open(host) || zoomed_w <= 0.0 {
        return markers;
    }
    let side_w = side_width(host, zoomed_w);
    if side_w <= 0.0 {
        return markers;
    }
    let exact_x = (zoomed_w - side_w - 16.0).max(0.0);
    // Hold the invisible captured handle's laid-out `x` steady while a horizontal drag runs via
    // `El::live_width` + `Tx::live_only()` so debug `live_only` verification sees matching rects;
    // lands on the exact new edge on `Phase::Up`.
    let x = if resizing_w {
        match side.side_handle_anchor_x.get() {
            Some(held) => held,
            None => {
                side.side_handle_anchor_x.set(Some(exact_x));
                exact_x
            }
        }
    } else {
        side.side_handle_anchor_x.set(Some(exact_x));
        exact_x
    };
    let chat = chat_width(host, zoomed_w);
    let max = chat_width_max(host, zoomed_w);
    Some(
        el().key("side-resize")
            .pin(Some(x), Some(host.panel_chrome().top), None, Some(8.0))
            .w(8.0)
            .children(markers)
            .cursor(Cursor::ResizeColumn)
            .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| on_chat_resize_drag(s, chat, max, d, tx)),
    )
}

fn on_split_resize_drag(host: &mut dyn PanelsHost, col_h: f32, split_h: f32, d: &Drag, tx: &mut Tx) {
    let stored = match host.panel_session_id() {
        Some(sid) => host.side().sessions.get(host.panel_root(sid)).and_then(|st| st.split_ratio),
        None if matches!(d.phase, Phase::Up) => None,
        None => return tx.live_only(),
    };
    let max_h = SPLIT_MIN_H.max(col_h - SPLIT_MIN_H);
    let event = match d.phase {
        Phase::Down => ResizeEvent::Down { size: split_h, min: SPLIT_MIN_H, max: max_h, stored, clicks: d.clicks },
        Phase::Move => ResizeEvent::Move { position: d.dy, direction: DragDirection::Reversed },
        Phase::Up => ResizeEvent::Up { cancelled: d.cancelled() },
    };
    match step_resize_drag(
        host,
        DragAxis::Split,
        event,
        |s| &s.split_resize,
        |s| &mut s.split_resize,
        stored,
        |h| (col_h > 1.0).then(|| split_drag::clamp_value(h, SPLIT_MIN_H, max_h).map(|c| 1.0 - c / col_h)).flatten(),
        |st, v| st.split_ratio = v,
    ) {
        StepOutcome::Unchanged => tx.live_only(),
        StepOutcome::Committed => {
            let next_h = (col_h * (1.0 - split_ratio(host))).round();
            host.side().live_size.split_h.snap(next_h);
            tx.instant();
        }
        StepOutcome::LiveMoved(next_ratio) => {
            let next_h = (col_h * (1.0 - next_ratio)).round();
            host.side().live_size.split_h.snap(next_h);
            let crossed = side_needs_bucket_commits(host)
                && crate::width::drag_bucket_crossed(&host.side().split_drag_h, next_h);
            if crossed { tx.instant(); } else { tx.live_only(); }
        }
    }
}

fn on_chat_resize_drag(host: &mut dyn PanelsHost, chat: f32, max: f32, d: &Drag, tx: &mut Tx) {
    use crate::width::{CompactDrag, CompactDragEffect, CompactDragEvent, active_compact_in_pane, set_panel_compact};
    let mut stored = match host.panel_session_id() {
        Some(sid) => host.side().sessions.get(host.panel_root(sid)).and_then(|st| st.session_width),
        None if matches!(d.phase, Phase::Up) => None,
        None => return tx.live_only(),
    };
    let laid_w = host.side().laid_w.get();
    let prev_w = side_width(host, laid_w);
    let lo_w = SESSION_MIN_W.min(max);
    let hi_w = max.max(lo_w);
    let mut mutated = false;
    match d.phase {
        Phase::Down => {
            let active_compact = active_compact_in_pane(host, SessionPane::Side);
            if (active_compact.is_some() && d.clicks <= 1) || !matches!(host.side().compact.chat_drag, CompactDrag::Idle) {
                mutated = true;
                host.side_mut().compact.chat_drag.step(CompactDragEvent::Down { active_compact, clicks: d.clicks });
            }
        }
        Phase::Move => {
            if matches!(host.side().compact.chat_drag, CompactDrag::Armed { .. })
                && let CompactDragEffect::Promote(ps, pk) = host.side_mut().compact.chat_drag.step(CompactDragEvent::Move)
            {
                mutated = true;
                set_panel_compact(host, &ps, &pk, false);
                // Seed anchor and initial size at the promoted full-mode side minimum (`hi_w`) so
                // dragging immediately widens the side pane with zero dead zone or 1-frame flash.
                {
                    let side = host.side();
                    side.chat_resize.reanchor(hi_w, lo_w, hi_w);
                    side.live_drag.clear(DragAxis::Chat);
                }
                if stored.map(f32::to_bits) != Some(hi_w.to_bits()) {
                    if let Some(sid) = host.panel_session_id().map(str::to_owned) {
                        session_side_mut(host, &sid).session_width = Some(hi_w);
                    }
                    stored = Some(hi_w);
                }
            }
        }
        Phase::Up => {
            if !matches!(host.side().compact.chat_drag, CompactDrag::Idle) {
                mutated = true;
                if let CompactDragEffect::Restore(ps, pk) = host.side_mut().compact.chat_drag.step(CompactDragEvent::Up { cancelled: d.cancelled() }) {
                    set_panel_compact(host, &ps, &pk, true);
                }
            }
        }
    }
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let event = match d.phase {
        Phase::Down => ResizeEvent::Down { size: chat, min: lo_w, max: hi_w, stored, clicks: d.clicks },
        // The chat grows toward the side region: right, or left in a right-to-left window.
        Phase::Move => ResizeEvent::Move { position: d.dx, direction: DragDirection::from_reversed(rtl) },
        Phase::Up => ResizeEvent::Up { cancelled: d.cancelled() },
    };
    let outcome = step_resize_drag(
        host,
        DragAxis::Chat,
        event,
        |s| &s.chat_resize,
        |s| &mut s.chat_resize,
        stored,
        |w| split_drag::clamp_value(w, lo_w, hi_w),
        |st, v| st.session_width = v,
    );
    match outcome {
        StepOutcome::Unchanged if !mutated => tx.live_only(),
        StepOutcome::LiveMoved(_) if !mutated => {
            let next_w = side_width(host, laid_w);
            let side = host.side();
            side.live_size.side_w.snap(next_w);
            side.live_size.side_slot_w.snap(side_slot_width(next_w));
            let threshold = !side_open(host) || crate::width::side_bar_hidden(host)
                || (prev_w < 96.0) != (next_w < 96.0) || (prev_w <= 88.0) != (next_w <= 88.0);
            let crossed = crate::width::drag_bucket_crossed(&side.body_drag_w, next_w)
                && side_needs_bucket_commits(host);
            if threshold || crossed { tx.instant(); } else { tx.live_only(); }
        }
        StepOutcome::Unchanged | StepOutcome::LiveMoved(_) | StepOutcome::Committed => {
            let next_w = side_width(host, laid_w);
            let side = host.side();
            side.live_size.side_w.snap(next_w);
            side.live_size.side_slot_w.snap(side_slot_width(next_w));
            tx.instant();
        }
    }
}
