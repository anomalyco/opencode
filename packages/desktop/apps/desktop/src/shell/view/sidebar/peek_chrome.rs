//! Sidebar hover-peek trigger zones and header/titlebar toggle button (`sidebar-peek.ts`,
//! `sidebar-toggle.tsx`), extracted from `sidebar.rs` to keep the sidebar module under the file cap.

use super::*;
use crate::layout_state::PeekEvent;
use opencode_i18n::t;

/// The peek's edge zone starts this far below the sidebar's top, clear of the traffic lights
/// and the toggle (`sidebar-peek.ts`); the corridor reaches this far past the sidebar.
const EDGE_TOP: f32 = 56.0;
pub(super) const CORRIDOR: f32 = 15.0;

/// How far in from the sidebar edge the pointer must be for the sidebar to peek. Desktop's
/// 24 (its 8pt gutter and 16 more) caught passes to the panel's first column.
const PEEK_EDGE: f32 = 6.0;
/// How long the pointer rests there first (Desktop's 40 ms).
pub const PEEK_DELAY: f32 = 0.08;
/// The slide in's and the slide out's springs, with no bounce (Desktop's 0.18 s both ways).
pub const PEEK_IN: f32 = 0.18;
pub const PEEK_OUT: f32 = 0.13;
/// The shadow along the peek's end edge: its strength, and the soft layer's blur.
pub const PEEK_SHADOW: f32 = 1.8;
pub const PEEK_SHADOW_BLUR: f32 = 28.0;

/// The hover peek's two zones (`sidebar-peek.ts`): resting at the sidebar edge slides
/// the closed sidebar out over the panel (see `sidebar`), and straying past the corridor over
/// it and the toggle sends it back. They only read where the pointer is, never taking a press,
/// and stay mounted with the sidebar, open or closed, so neither misses an enter or a leave. The
/// window draws them first, under the sidebar: on top, a right-click on a row found them, not
/// the row, and opened no menu.
pub(crate) fn peek(s: &App) -> Vec<El> {
    if !s.shows_sidebar() {
        return vec![];
    }
    let chrome = chrome();
    let end = at_end(s);
    let zone = |top| el().pin((!end).then_some(0.0), Some(top), end.then_some(0.0), Some(0.0));
    let edge = zone(chrome.top() + EDGE_TOP)
        .key("peek-edge")
        .w(PEEK_EDGE)
        .on_hover_change(|s: &mut App, inside, tx: &mut Tx| {
            tx.live_only();
            let can_peek = !*s.sidebar_open && can_peek(s);
            s.queue_peek(PeekEvent::Edge { inside, can_peek, held: held(s) }, tx);
        });
    let corridor_w = surface_width(s) + CORRIDOR;
    let mut corridor = zone(chrome.row_h)
        .key("peek-corridor")
        .w(corridor_w)
        .on_hover_change(|s: &mut App, inside, tx: &mut Tx| {
            tx.live_only();
            s.queue_peek(PeekEvent::Corridor { inside, held: held(s) }, tx);
        });
    if *s.sidebar_open && matches!(*s.gestures.sidebar_drag, Resize::Dragging(_)) {
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        lv.corridor_w.snap(corridor_w);
        corridor = corridor.live_width(&lv.corridor_w);
    }
    vec![edge, corridor]
}

/// A menu or a rename holds an open peek.
fn held(s: &App) -> bool {
    s.popup.is_open()
        || s.kernel.slots.get(&crate::session_menu::MENUS).renaming().is_some()
        || crate::tabs::sections::state(s).naming.editing().is_some()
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
    let current = s.current_tab();
    let unread = !open
        && s.tabs.iter().any(|t| {
            s.tab_visible(t)
                && Some(t.uid()) != current
                && matches!(s.tab_status_of(t), Some(TabStatus::Unread | TabStatus::Failed))
        });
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
        .hover_motion(INSTANT, INSTANT)
        .on_secondary_press(menu::position)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_sidebar(tx);
        });
    let (outline_icon, full_icon) = if at_end(s) {
        (&ic::LAYOUT_RIGHT, &ic::LAYOUT_RIGHT_FULL)
    } else {
        (&ic::LAYOUT_LEFT, &ic::LAYOUT_LEFT_FULL)
    };
    if handoff {
        let outline = el()
            .key("outline")
            .absolute(6.0, 6.0)
            .size(16.0, 16.0)
            .opacity(if open { 0.0 } else { 1.0 })
            .opacity_motion(SIDEBAR_SPRING)
            .child(icon(outline_icon, 16.0).color(p.icon_muted).mirror_in_rtl())
            .children(unread.then(|| badge(16.0 - ring / 2.0 - 1.0, -ring / 2.0 + 1.0, p.bg_base)));
        b.child(
            icon(full_icon, 16.0)
                .color(p.icon_muted)
                .mirror_in_rtl()
                .absolute(6.0, 6.0)
                .opacity(if open { 1.0 } else { 0.0 })
                .opacity_motion(SIDEBAR_SPRING),
        )
        .child(outline)
    } else {
        b.child(
            icon(if open { full_icon } else { outline_icon }, 16.0)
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
    // On the opposite edge keep the toggle by the window controls rather than flying
    // across the whole workspace or colliding with the review toggle.
    if at_end(s) {
        let (x, y) = chrome().toggle_at(false, w);
        return toggle_button(s, p, open, true).absolute(x, y).frame_motion(INSTANT);
    }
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
        let dx = sidebar_direction(s).apply(w - from);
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
        let open = !s.shows_sidebar() || (!at_end(s) && *s.sidebar_open);
        chrome().toggle_space(open)
    }
}

pub(crate) fn collapsed_slot(s: &App) -> El {
    let slot = el().key("toggle-space").w(collapsed_width(s)).h(28.0).motion(SIDEBAR_SPRING);
    if chrome().sidebar_header() && !at_end(s) && docked_flight(s) {
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        slot.live_width(lv.space_w.smooth(SIDEBAR_SPRING))
    } else {
        slot
    }
}