//! Sidebar hover-peek trigger zones and header/titlebar toggle button (`sidebar-peek.ts`,
//! `sidebar-toggle.tsx`), extracted from `sidebar.rs` to keep the sidebar module under the file cap.

use super::*;
use crate::layout_state::PeekEvent;
use opencode_i18n::t;

/// The peek's edge zone starts this far below the sidebar's top, clear of the traffic lights
/// and the toggle (`sidebar-peek.ts`); the corridor reaches this far past the sidebar.
const EDGE_TOP: f32 = 56.0;
const CORRIDOR: f32 = 15.0;

/// How far in from the window's start the pointer must be for the sidebar to peek. Desktop's
/// 24 caught passes to the panel's first column.
const PEEK_EDGE: f32 = 6.0;
/// How long the pointer rests there first (Desktop's 40 ms).
pub const PEEK_DELAY: f32 = 0.08;
/// The slide in's and the slide out's springs, with no bounce (Desktop's 0.18 s both ways).
pub const PEEK_IN: f32 = 0.18;
pub const PEEK_OUT: f32 = 0.13;
/// The shadow along the peek's end edge: its strength, and the soft layer's blur.
pub const PEEK_SHADOW: f32 = 1.8;
pub const PEEK_SHADOW_BLUR: f32 = 28.0;

/// The hover peek's start-edge trigger zone (`sidebar-peek.ts`): resting on the window's edge
/// (`PEEK_EDGE`, over the page while the sidebar is closed) starts the dwell that slides the closed
/// sidebar out over the panel. The corridor is tracked by [`track_peek`] on the enclosing `window`
/// ancestor rather than as a later sibling here, because Rune's `on_hover_change` walks only
/// `top_hover_hit` and its ancestors — a sibling `peek-corridor` covering `peek-edge` shadowed the
/// edge zone completely, and `sidebar` / `main-content` shadowed `peek-corridor` once open.
pub(crate) fn peek(s: &App) -> Vec<El> {
    if !s.shows_sidebar() {
        return vec![];
    }
    let chrome = chrome();
    let edge = el()
        .key("peek-edge")
        .pin(Some(0.0), Some(chrome.top() + EDGE_TOP), None, Some(0.0))
        .w(PEEK_EDGE)
        .on_hover_change(|s: &mut App, inside, tx: &mut Tx| {
            tx.live_only();
            on_edge_hover(s, inside, tx);
        });
    // The page reaches the window's edge: the zone listens above it and lets its hover through.
    vec![if *s.sidebar_open { edge } else { edge.paint_order(1).hover_passes_below() }]
}

fn peek_tracking_active(state: SidebarPeekState) -> bool {
    !matches!(state, SidebarPeekState::Idle | SidebarPeekState::Suppressed)
}

/// Attaches edge and corridor pointer tracking to the enclosing `window-body` element while a
/// hover peek is active (`Dwelling`, `Peeking`, `Grace`, `Leaving`, or `HandingOff`). Mounting on
/// `window-body` keeps it painted **below** its children (`drag-inset`, `titlebar-band`,
/// `window-main`, and the raised peeking sidebar) so Windows `HTCAPTION` hit testing, titlebar
/// hover, and clicks/menus on descendant rows are never shadowed, while pointer moves and leaves
/// remain observable across the whole subtree with zero per-move work while idle at rest.
pub(crate) fn track_peek(s: &App, host: El) -> El {
    if !s.shows_sidebar() || !peek_tracking_active(s.peek_state()) {
        return host;
    }
    host.on_pointer_move_local(|s: &mut App, ev: rune::PointerEvent, tx: &mut Tx| {
        tx.live_only();
        update_peek_pointer(s, ev, tx);
    })
    .on_hover_change(|s: &mut App, inside: bool, tx: &mut Tx| {
        tx.live_only();
        if !inside {
            set_peek_zones(s, false, false, false, tx);
        }
    })
}

fn on_edge_hover(s: &mut App, inside: bool, tx: &mut Tx) {
    if inside {
        set_peek_zones(s, true, true, false, tx);
    } else if !s.peek_state_untracked().shown() {
        set_peek_zones(s, false, false, false, tx);
    }
}

/// Matches Rune's half-open rectangle containment (`[0, band_w)` in LTR, `[w - band_w, w)` in RTL).
fn in_start_band(x: f32, w: f32, band_w: f32, rtl: bool) -> bool {
    if rtl {
        x >= (w - band_w).max(0.0) && x < w
    } else {
        x >= 0.0 && x < band_w.min(w)
    }
}

fn update_peek_pointer(s: &mut App, ev: rune::PointerEvent, tx: &mut Tx) {
    let ch = chrome();
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let in_edge = in_start_band(ev.x, ev.w, PEEK_EDGE, rtl) && ev.y >= ch.top() + EDGE_TOP && ev.y < ev.h;
    let peek_gap = if s.peek_state_untracked().shown() { GAP_ROOM } else { 0.0 };
    let corridor_w = effective_w_untracked(s) + peek_gap + CORRIDOR;
    let in_corridor = in_start_band(ev.x, ev.w, corridor_w, rtl) && ev.y >= ch.row_h && ev.y < ev.h;
    set_peek_zones(s, in_edge, in_corridor, ev.pressing, tx);
}

fn set_peek_zones(s: &mut App, edge: bool, corridor: bool, pressing: bool, tx: &mut Tx) {
    let held = peek_held(s);
    let input = s.kernel.slots.untracked(&crate::layout_state::PEEK_INPUT);
    let edge_changed = input.replace_edge(edge);
    let corridor_changed = input.replace_corridor(corridor);
    let held_changed = input.replace_held(held);
    if !edge_changed && !corridor_changed && !held_changed {
        return;
    }
    // Queue corridor before edge so entering via `peek-edge` already sets `keep_open` before
    // `Peeking` begins and `sidebar-inner` slides over `peek-edge`. Also emit corridor when only
    // `held` changes so clearing a menu/rename outside the corridor never stays stuck open.
    if corridor_changed || (held_changed && !edge_changed) {
        s.queue_peek(PeekEvent::Corridor { inside: corridor, held }, tx);
    }
    if edge_changed {
        let can_peek = !pressing && !*rune::Tracked::untracked(&s.sidebar_open) && can_peek(s);
        s.queue_peek(PeekEvent::Edge { inside: edge, can_peek, held }, tx);
    }
}

/// Whether a menu or inline rename currently holds an open peek (read strictly untracked).
pub(crate) fn peek_held(s: &App) -> bool {
    rune::Tracked::untracked(&s.popup).is_open()
        || s.kernel.slots.untracked(&crate::session_menu::MENUS).renaming().is_some()
        || s.kernel.slots.untracked(&crate::tabs::sections::SECTIONS).naming.editing().is_some()
}

/// Nothing holds the pointer elsewhere: no drag, resize or menu.
fn can_peek(s: &App) -> bool {
    !s.popup.is_open()
        && s.gestures.tab_drag.dragging().is_none()
        && !crate::tabs::sections::state(s).drag.is_gesture()
        && matches!(*s.gestures.sidebar_drag, Resize::Idle)
        && s.kernel.slots.get(&crate::session_menu::MENUS).confirming().is_none()
        && !selection::confirming_delete(s)
}

/// The sidebar toggle (`packages/app/src/shell/sidebar-toggle.tsx:121-139` `SidebarToggle`):
/// stationary titlebar toggles (`handoff == false`, `titlebar.tsx:810`, `sidebar-toggle.tsx:130-138`)
/// swap glyphs immediately with a `bg_deep` unread ring so `titlebar` stays static across
/// `SIDEBAR_SPRING` frames; the travelling toggle (`handoff == true`, `sidebar-toggle.tsx:121-128`)
/// crossfades the icons and keeps its `bg_base` unread ring inside the fading outline layer.
pub(crate) fn toggle_button(s: &App, p: &Pal, open: bool, handoff: bool) -> El {
    let unread = !open && !s.tabs.is_empty() && {
        let current = s.current_tab_str();
        let mut snap = None;
        s.tabs.iter().any(|t| {
            if !s.tab_visible(t) || Some(t.uid_str()) == current {
                return false;
            }
            let snap = snap.get_or_insert_with(|| s.marks_snapshot());
            matches!(s.tab_status_of_with(t, snap), Some(TabStatus::Unread | TabStatus::Failed))
        })
    };
    let ring = 7.0 + 3.0;
    let badge = |x, y, fill| {
        el().key("unread")
            .absolute(x, y)
            .size(ring, ring)
            .radius(ring / 2.0)
            .fill(fill)
            .center()
            .child(el().size(7.0, 7.0).radius(3.5).fill(p.bg_accent))
    };
    let b = el()
        .key("sidebar-toggle")
        .role("button")
        .label(if unread { t!("command.sidebar.toggle.unread") } else { t!("command.sidebar.toggle") })
        .help(t!("command.sidebar.toggle"))
        .help_keys(crate::keymap::Bind::Sidebar.keycaps())
        .size(28.0, 28.0)
        .radius(6.0)
        .focus_inset(p)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_sidebar(tx);
        });
    if handoff {
        let icon_fade: rune::Anim = if opencode_ui::style::settled_software() {
            INSTANT
        } else {
            SIDEBAR_SPRING.into()
        };
        let outline = el()
            .key("outline")
            .absolute(6.0, 6.0)
            .size(16.0, 16.0)
            .opacity(if open { 0.0 } else { 1.0 })
            .opacity_motion(icon_fade)
            .child(icon(&ic::LAYOUT_LEFT, 16.0).color(p.icon_muted).mirror_in_rtl())
            .children(unread.then(|| badge(16.0 - ring / 2.0 - 1.0, -ring / 2.0 + 1.0, p.bg_base)));
        b.child(
            icon(&ic::LAYOUT_LEFT_FULL, 16.0)
                .color(p.icon_muted)
                .mirror_in_rtl()
                .absolute(6.0, 6.0)
                .opacity(if open { 1.0 } else { 0.0 })
                .opacity_motion(icon_fade),
        )
        .child(outline)
    } else {
        b.child(
            icon(if open { &ic::LAYOUT_LEFT_FULL } else { &ic::LAYOUT_LEFT }, 16.0)
                .color(p.icon_muted)
                .mirror_in_rtl()
                .absolute(6.0, 6.0),
        )
        .children(
            unread.then(|| {
                badge(6.0 + 16.0 - ring / 2.0 - 1.0, 6.0 - ring / 2.0 + 1.0, p.bg_deep)
                    .transition(rune::Transition::none())
            }),
        )
    }
}

/// One toggle that reads as the header's and the collapsed one: it rides the sidebar's edge
/// to the collapsed spot past the traffic lights while its glyph turns (`sidebar-toggle.tsx`).
pub(crate) fn sidebar_toggle(s: &App, p: &Pal, open: bool, w: f32) -> El {
    let drag = *s.gestures.sidebar_drag;
    let mut toggle = if docked_flight(s) {
        // Keep the layout anchor fixed across reversals. The offset and aside width
        // start together; never spring the change of coordinate system itself.
        let (x, y) = chrome().toggle_at(false, w);
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        toggle_button(s, p, open, true).absolute(x, y).frame_motion(INSTANT)
            .live_offset(lv.toggle_offset.smooth(SIDEBAR_SPRING))
    } else if open && let Resize::Dragging(from) = drag {
        let (x, y) = chrome().toggle_at(open, from);
        let dx = sidebar_direction().apply(w - from);
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        lv.toggle_offset.snap([dx, 0.0]);
        toggle_button(s, p, open, true).absolute(x, y).live_offset(&lv.toggle_offset).motion(SIDEBAR_SPRING)
    } else {
        let (x, y) = chrome().toggle_at(open, w);
        let motion = if s.switching_layout() { GLIDE.into() } else { INSTANT };
        toggle_button(s, p, open, true).absolute(x, y).frame_motion(motion)
    };
    // Above a peek, which is raised over the panel.
    if s.peek_state().shown() {
        toggle = toggle.raise();
    }
    toggle
}

/// Room the session header keeps for the collapsed toggle.
pub(crate) fn collapsed_width(s: &App) -> f32 {
    // Only read `sidebar_open` when the header actually reserves space for the toggle
    // (macOS/Linux without a titlebar row). On Windows the toggle sits in the titlebar row, so
    // skipping the tracked read keeps `session-header` and `timeline-fade` cached across toggles.
    if chrome().collapsed_slot() == 0.0 {
        0.0
    } else {
        let open = *s.sidebar_open || !s.shows_sidebar();
        chrome().toggle_space(open)
    }
}

pub(crate) fn collapsed_slot(s: &App) -> El {
    let slot_spring = if opencode_ui::style::settled_software() {
        Spring::NONE
    } else {
        SIDEBAR_SPRING
    };
    let slot = el()
        .key("toggle-space")
        .w(collapsed_width(s))
        .h(28.0)
        .motion(slot_spring);
    if chrome().sidebar_header() && docked_flight(s) {
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        slot.live_width(lv.space_w.smooth(SIDEBAR_SPRING))
    } else {
        slot
    }
}