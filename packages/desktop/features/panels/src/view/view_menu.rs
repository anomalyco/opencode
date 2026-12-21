//! The conversation header and side panel strip share one docking menu.
//! Hovering previews the controls without redirecting input away from an editor.

use std::time::Duration;

use opencode_ui::focus::FocusExt;
use opencode_ui::keycap;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self, MENU};
use opencode_ui::style::UI_SMALL;
use rune::{Align, El, HasPopup, Icon, Key, KeyEvent, Side, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::{side_toggle_shown, toggle_in_strip};
use crate::host::PanelsHost;
use crate::state::layout::{self, Edge, MenuSource};
use crate::state::{SideMenu, press_side_toggle, side_open};

const MENU_KEY: &str = "side-view-menu";
const HEADER: &str = "side-toggle";
const STRIP: &str = "side-toggle-slot";
const LEFT: &str = "side-view-left";
const RIGHT: &str = "side-view-right";
const TOGGLE: &str = "side-view-toggle";
// A short grace period lets the pointer cross the gutter below the button.
const GRACE: Duration = Duration::from_millis(165);

/// The side body and its independently cached tab strip both depend on the
/// toggle in `host` and any space the session list reserves beside it.
pub(super) fn strip_stamp(host: &dyn PanelsHost) -> impl std::hash::Hash {
    let navigation = layout::reserves_navigation(host)
        .then(|| (host.navigation_width().to_bits(), host.sidebar_flying()));
    (host.panel_docking(), layout::edge(host), navigation, matches!(host.side().menu, SideMenu::View { .. }))
}

/// Show the saved physical `edge` as an outline when closed and a filled
/// pane when `open`, following the original `session-header-actions.tsx` toggle.
pub(super) fn panel_icon(edge: Edge, open: bool) -> &'static Icon {
    match (edge, open) {
        (Edge::Left, false) => &ic::LAYOUT_LEFT,
        (Edge::Left, true) => &ic::LAYOUT_LEFT_FULL,
        (Edge::Right, false) => &ic::LAYOUT_RIGHT,
        (Edge::Right, true) => &ic::LAYOUT_RIGHT_FULL,
    }
}

/// The trigger in `host` belongs to the strip when the panel has a tab bar.
fn anchor(host: &dyn PanelsHost) -> &'static str {
    if toggle_in_strip(host) { STRIP } else { HEADER }
}

/// Open the menu in `host` from `source`, using `tx` for immediate feedback.
fn open(host: &mut dyn PanelsHost, source: MenuSource, tx: &mut Tx) {
    if !side_toggle_shown(host) || !host.panel_docking() { return; }
    if source == MenuSource::Hover && (host.side().menu.is_open() || host.popup_holds_focus()) {
        return;
    }
    let Some(session) = host.active_session_id().map(str::to_owned) else { return };
    host.side_mut().menu = SideMenu::View { session, source };
    tx.instant();
}

/// Dismiss a hover preview only when `tx` places the pointer outside both
/// the current button and its menu in `host`. Other menus own their dismissal.
fn leave(host: &mut dyn PanelsHost, tx: &mut Tx) {
    if matches!(host.side().menu, SideMenu::View { source: MenuSource::Hover, .. })
        && !tx.is_hovered(MENU_KEY) && !tx.is_hovered(HEADER) && !tx.is_hovered(STRIP)
    {
        host.side_mut().menu.close();
        tx.instant();
    }
}

/// Give the keyboard stop `node` in `host` the panel's `open` state. When the
/// project opts out, retain the original tooltip and accessibility label.
pub(super) fn button(host: &dyn PanelsHost, node: El, open: bool) -> El {
    let node = node.role("button");
    if !host.panel_docking() {
        let label = opencode_i18n::t!("command.review.toggle");
        return node.label_static(label).expanded(open).help(label).help_keys(Bind::SideToggle.keycaps());
    }
    // The menu supplies the label and shortcut. A second tooltip would cover the choices.
    node.label_static(opencode_i18n::t!("rune.panel.view.toggle"))
        .description(Bind::SideToggle.label()).has_popup(HasPopup::Menu)
        .checked(open).expanded(matches!(host.side().menu, SideMenu::View { .. }))
}

/// Wire the visible `node` to `host`'s existing toggle and optional menu.
pub(super) fn trigger<H: PanelsHost + 'static>(host: &H, node: El) -> El {
    let node = node.on_press(|s: &mut H, tx: &mut Tx| press_side_toggle(s, tx));
    if !host.panel_docking() { return node; }
    node
        .hover_delays(Duration::from_millis(155), GRACE)
        .on_hover_change(|s: &mut H, inside, tx| {
            if inside { self::open(s, MenuSource::Hover, tx); }
            else { leave(s, tx); }
        })
        .on_long_press(|s: &mut H, _, tx| self::open(s, MenuSource::LongPress, tx))
}

/// Route `ev` before the focused field sees Escape. For a hover preview,
/// every editing key still goes to that field. `tx` focuses the actual
/// menu item in `host` so a screen reader announces the current choice.
pub fn view_key(host: &mut dyn PanelsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let focused = tx.focused();
    let trigger = matches!(focused, Some(HEADER | STRIP));
    let menu_item = matches!(focused, Some(LEFT | RIGHT | TOGGLE));
    if let SideMenu::View { session, .. } = &host.side_untracked().menu {
        if host.active_session_id() != Some(session) || !side_toggle_shown(host) || !host.panel_docking() {
            host.side_mut().menu.close();
            return false;
        }
        if ev.key == Key::Escape || ev.key == Key::Tab {
            host.side_mut().menu.close();
            if menu_item { tx.focus(anchor(host), true); }
            tx.instant();
            return menu_item || ev.key == Key::Escape;
        }
    } else if !trigger || !host.panel_docking() {
        return false;
    }
    if !(trigger || menu_item) || ev.mods != Default::default() { return false; }
    let current = if layout::edge(host) == Edge::Left { LEFT } else { RIGHT };
    let target = match ev.key {
        Key::Left => LEFT,
        Key::Right => RIGHT,
        // Start on the saved placement. A second vertical arrow reaches the toggle.
        Key::Down | Key::Up => match focused {
            Some(LEFT | RIGHT) => TOGGLE,
            _ => current,
        },
        _ => return false,
    };
    if !menu_item { open(host, MenuSource::Keyboard, tx); }
    tx.focus_when_shown(target, true);
    true
}

/// Draw a button for physical `edge` in palette `p`, highlighting the `current` placement.
fn choice(p: &Pal, edge: Edge, current: Edge) -> El {
    let (key, label) = match edge {
        Edge::Left => (LEFT, opencode_i18n::t!("rune.panel.view.dockLeft")),
        Edge::Right => (RIGHT, opencode_i18n::t!("rune.panel.view.dockRight")),
    };
    let selected = edge == current;
    el().key(key).role("menuitemradio").checked(selected)
        .label_static(label).help(label).help_above().focusable(true).tab_index(-1).focus_inset(p)
        .grow(1.0).h(MENU.row_h_for_pointer()).center().radius(MENU.row_radius)
        .fill(popover::lit(p, selected)).hover(p.hover).press(p.pressed)
        .child(icon(panel_icon(edge, true), popover::SLOT).color(if selected { p.text } else { p.icon_muted }))
}

/// Render the toggle for `edge` and visibility `shown` in palette `p`. Its
/// translated name and the configured shortcut set the width of both rows.
fn toggle_row(p: &Pal, edge: Edge, shown: bool) -> El {
    let label = opencode_i18n::t!("rune.panel.view.toggle");
    let caps = Bind::SideToggle.keycaps();
    row().key(TOGGLE).role("menuitemcheckbox").checked(shown).label_static(label)
        .focusable(true).tab_index(-1).focus_inset(p).description(Bind::SideToggle.label())
        .min_h(MENU.row_h_for_pointer()).px(6.0).gap(6.0).center_y().radius(MENU.row_radius)
        .hover(p.hover).press(p.pressed)
        .child(icon(panel_icon(edge, shown), popover::SLOT).color(p.icon_muted))
        .child(text(label).font(UI_SMALL).color(p.text))
        .children((!caps.is_empty()).then(|| keycap::chord(p, caps, keycap::Size::Sm, keycap::Tone::Row)))
}

/// Choose `edge` from the menu in `host`. An open panel keeps its trigger
/// focused through `tx` when the selected item disappears. Opening a closed
/// panel already moves focus into its content.
fn select(host: &mut dyn PanelsHost, edge: Edge, tx: &mut Tx) {
    let open = side_open(host);
    layout::dock(host, edge, tx);
    if open {
        tx.focus_when_shown(anchor(host), tx.focus_visible());
    }
}

/// Draw the choices for `session` in palette `p` while it owns the page in `host`.
pub(crate) fn menu<H: PanelsHost + 'static>(host: &H, p: &Pal, session: &str) -> Vec<El> {
    if host.active_session_id() != Some(session) || !side_toggle_shown(host) || !host.panel_docking() { return Vec::new(); }
    let current = layout::edge(host);
    // Rune mirrors the row in right-to-left locales. The arrows and icons represent physical sides.
    let options = [Edge::default().opposite(), Edge::default()].map(|edge| {
        choice(p, edge, current).on_press(move |s: &mut H, tx: &mut Tx| select(s, edge, tx))
    });
    let surface = popover::surface::<H>(p, MENU, MENU_KEY, opencode_i18n::t!("rune.panel.view.toggle"))
        .padding(MENU.inset)
        .child(row().w_full().gap(MENU.inset).children(options))
        .child(col().w_full().py(3.0).child(popover::divider(p, "side-view-divider")))
        .child(toggle_row(p, current, side_open(host)).on_press(|s: &mut H, tx: &mut Tx| press_side_toggle(s, tx)))
        .on_drawn_layout_tx(|s: &mut H, r, tx| crate::menus::note_menu_drawn(s, r, tx))
        .hover_delays(Duration::ZERO, GRACE)
        .on_hover_change(|s: &mut H, inside, tx| { if !inside { leave(s, tx); } });
    vec![popover::place(host.knobs(), surface, anchor(host), Side::Bottom, Align::Center, 4.0)]
}
