//! Side region empty-state launcher cards and tab/`+` contextual menus.

use opencode_ui::keymap::{self, Bind};
use rune::{Align, Anim, El, Icon, Key, KeyEvent, PointerPress, ScrollSpec, Side, Tx, col, el, icon, row, text};
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self, MENU, Opt};
use opencode_ui::style::UI;

use crate::host::PanelsHost;
use crate::state::{ResolvedRegion, SideMenu, close_side_tab, release_strip_width_holds, resolve_side_region};
use crate::tabs::split_panel_key;
use crate::{Launch, PanelLauncherDesc, SessionPane};

const INSTANT: Anim = Anim::INSTANT;

pub(crate) fn pane_add_key(pane: SessionPane) -> &'static str {
    match pane {
        SessionPane::Side => "side-add-side",
        SessionPane::Split => "side-add-split",
        SessionPane::Bottom => "side-add-bottom",
    }
}

/// Launchers shown in the `+` dropdown: hides items already opened (e.g. Review), falling back to
/// every registered launcher if all are opened.
pub(crate) fn add_menu_entries(reg: &ResolvedRegion) -> Vec<(&'static str, PanelLauncherDesc, Launch)> {
    let available: Vec<_> = reg.launchers.iter().filter(|(_, d, _)| !d.opened).cloned().collect();
    if available.is_empty() {
        reg.launchers.clone()
    } else {
        available
    }
}

/// Keyboard navigation for `SideMenu::Add` (runs directly on the focused `side-add-menu` surface
/// ahead of background buttons/trees/inputs, and as a fallback in `panels_key`).
pub(crate) fn add_menu_key(host: &mut dyn PanelsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let SideMenu::Add { pane, active } = host.side().menu else {
        return false;
    };
    if ev.key == Key::Escape || ev.key == Key::Tab || Bind::PaneTabNew.matches_tx(ev, tx) {
        tx.instant();
        host.side_mut().menu = SideMenu::Closed;
        tx.focus(pane_add_key(pane), ev.key != Key::Tab && tx.focus_visible());
        return true;
    }
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    let Some(reg) = resolve_side_region(host) else {
        return false;
    };
    let entries = add_menu_entries(&reg);
    if entries.is_empty() {
        return false;
    }
    let len = entries.len();
    let cur = active.filter(|&i| i < len);
    match &ev.key {
        Key::Down => {
            tx.instant();
            let next = cur.map_or(0, |i| (i + 1) % len);
            host.side_mut().menu = SideMenu::Add { pane, active: Some(next) };
            true
        }
        Key::Up => {
            tx.instant();
            let next = cur.map_or(len - 1, |i| (i + len - 1) % len);
            host.side_mut().menu = SideMenu::Add { pane, active: Some(next) };
            true
        }
        k if *k == Key::Enter || matches!(k, Key::Text(t) if t == " ") => {
            let idx = cur.unwrap_or(0);
            if let Some((_, desc, launch)) = entries.get(idx) {
                tx.instant();
                host.side_mut().menu = SideMenu::Closed;
                launch.run(host, desc.id, pane, tx);
                return true;
            }
            false
        }
        _ => false,
    }
}

pub fn new_tab_view<H: PanelsHost + 'static>(host: &H, p: &Pal, reg: &ResolvedRegion, pane: SessionPane, _pane_w: f32) -> El {
    // `Launchers`: flat card stack, rows 12 apart in a 560 column, 48 from the strip.
    let mut list = col().key("side-launchers").w_full().max_w(560.0).pt(48.0).pb(40.0).gap(12.0);

    for &(plugin, ref desc, launch) in &reg.launchers {
        if desc.opened {
            continue;
        }
        let id = desc.id;
        let card = launcher_card_shell(host, p, plugin, desc)
            .on_press_tx(move |s: &mut H, tx: &mut Tx| on_launch_card_press(s, launch, id, pane, tx))
            .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| on_launch_hover(s, launch, id, inside, tx));
        list = list.child(card);
    }

    let scroller = col()
        .key("side-new-tab-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(24.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(row().w_full().center().child(list));

    col()
        .key("side-new-tab-view")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(scroller)
}

fn launcher_card_shell(host: &dyn PanelsHost, p: &Pal, plugin: &'static str, desc: &PanelLauncherDesc) -> El {
    let mut left = row()
        .gap(8.0)
        .center_y()
        .grow(1.0)
        .min_w(0.0)
        .child(icon(&desc.icon, 16.0).color(p.icon_muted))
        .child(text(desc.title.clone()).font(UI).color(p.text));
    if let Some(detail) = &desc.description {
        left = left.child(text(detail.clone()).font(UI).color(p.muted).truncate_fade().shrink());
    }

    // `LauncherRow`: 41 tall, 8 corners, a 0.5 `border-base` edge on `layer-01`.
    let mut card = row()
        .key(format!("side-launch-{plugin}-{}", desc.id))
        .role("button")
        .label(desc.title.clone())
        .w_full()
        .h(41.0)
        .px(14.0)
        .gap(16.0)
        .center_y()
        .radius(8.0)
        .fill(p.layer1)
        .border(0.5, p.border)
        .border_layout()
        .hover(p.layer2)
        .hover_motion(INSTANT, INSTANT)
        .child(left);
    // Its shortcut as Desktop's neutral `Keybind` chips.
    let caps = desc.keycaps(host);
    if !caps.is_empty() {
        card = card.child(keymap::chips(p, caps));
    }
    card
}

/// The side panel's tab and `+` menus, drawn on every platform with the one popover every menu
/// is built from (`popover::MENU`). Returns scrim and menu as siblings so the anchored menu keeps
/// its overlay paint and hit-test rank above underlying panels.
pub fn context_menus<H: PanelsHost + 'static>(host: &H, p: &Pal) -> Vec<El> {
    // Desktop's strip menu (`side-region.tsx:375-401`): Close tab, Close other tabs and Close tabs
    // to the right, each disabled when there's nothing it closes; tabs move between panes by
    // dragging.
    match &host.side().menu {
        SideMenu::Closed => Vec::new(),
        SideMenu::Tab { key: target_key, x, y } => {
            let (tk, x, y) = (target_key.clone(), *x, *y);
            let meta = tab_menu_meta(host, target_key);
            let has_others = !meta.others.is_empty();
            let has_after = !meta.after.is_empty();
            let others = meta.others;
            let after = meta.after;

            let mut rows = col().key("side-tab-menu-rows").w_full().padding(MENU.inset);
            // A browser tab's page: open it in the default browser, or copy its address.
            if let Some((id, url)) = meta.browser {
                let copy = url.clone();
                rows = rows
                    .child(menu_row::<H>(
                        p,
                        "side-tab-menu-open-out",
                        None,
                        opencode_i18n::t!("plugin.browser.menu.openPage"),
                        &[],
                        url.is_some(),
                        move |s: &mut H, tx: &mut Tx| on_tab_menu_open_out(s, id, tx),
                    ))
                    .child(menu_row::<H>(
                        p,
                        "side-tab-menu-copy-url",
                        None,
                        opencode_i18n::t!("plugin.browser.link.copy"),
                        &[],
                        copy.is_some(),
                        move |s: &mut H, tx: &mut Tx| on_tab_menu_copy_url(s, copy.as_deref(), tx),
                    ))
                    .child(col().w_full().py(4.0).child(popover::divider(p, "side-tab-menu-divider")));
            }
            let rows = rows
                .child(menu_row::<H>(
                    p,
                    "side-tab-menu-close",
                    None,
                    opencode_i18n::t!("common.closeTab"),
                    &[],
                    meta.can_close,
                    move |s: &mut H, tx: &mut Tx| on_tab_menu_close(s, &tk, tx),
                ))
                .child(menu_row::<H>(
                    p,
                    "side-tab-menu-close-others",
                    None,
                    opencode_i18n::t!("session.tab.closeOthers"),
                    &[],
                    has_others,
                    move |s: &mut H, tx: &mut Tx| on_tab_menu_close_list(s, &others, tx),
                ))
                .child(menu_row::<H>(
                    p,
                    "side-tab-menu-close-after",
                    None,
                    meta.after_label,
                    &[],
                    has_after,
                    move |s: &mut H, tx: &mut Tx| on_tab_menu_close_list(s, &after, tx),
                ));
            let menu = popover::surface::<H>(p, MENU, "side-tab-menu", opencode_i18n::t!("common.key.tab"))
                .min_w(160.0)
                .child(rows);
            layer(host, (x, y), menu, clear_menu)
        }
        SideMenu::Add { pane, active } => {
            let pane = *pane;
            let Some(reg) = resolve_side_region(host) else { return Vec::new() };
            let entries = add_menu_entries(&reg);
            if entries.is_empty() {
                return Vec::new();
            }
            let active = active.filter(|&i| i < entries.len());
            let mut rows = col().key("side-add-menu-rows").w_full().padding(MENU.inset);
            for (idx, (pl, desc, launch)) in entries.into_iter().enumerate() {
                let key = format!("side-add-menu-{pl}-{}", desc.id);
                let id = desc.id;
                let caps = desc.keycaps(host);
                let lit = active == Some(idx);
                let mut o = Opt::new(key, desc.title.clone()).role("menuitem").active(lit);
                o = o.lead(icon(&desc.icon, popover::SLOT).color(p.icon_muted));
                if !caps.is_empty() {
                    let tone = if lit { opencode_ui::keycap::Tone::Selected } else { opencode_ui::keycap::Tone::Row };
                    o = o.trailing(opencode_ui::keycap::chord(p, &caps, opencode_ui::keycap::Size::Md, tone).key("hint"));
                }
                let row = popover::option_tx::<H>(
                    p,
                    MENU,
                    o,
                    move |s: &mut H, tx: &mut Tx| {
                        s.side_mut().menu = SideMenu::Add { pane, active: Some(idx) };
                        on_launch_hover(s, launch, id, true, tx);
                    },
                    move |s: &mut H, tx: &mut Tx| on_add_menu_pick(s, launch, id, pane, tx),
                );
                rows = rows.child(row);
            }
            let menu = popover::surface::<H>(p, MENU, "side-add-menu", opencode_i18n::t!("session.tab.add"))
                .min_w(220.0)
                .focusable(true)
                .tab_index(-1)
                .no_focus_ring()
                .on_key(|s: &mut H, ev, tx: &mut Tx| add_menu_key(s, ev, tx))
                .child(rows);
            anchored_layer(host, pane_add_key(pane), menu, clear_menu)
        }
    }
}

struct TabMenuMeta {
    can_close: bool,
    others: Vec<String>,
    after: Vec<String>,
    after_label: &'static str,
    browser: Option<(u64, Option<String>)>,
}

fn tab_menu_meta(host: &dyn PanelsHost, target_key: &str) -> TabMenuMeta {
    let reg = resolve_side_region(host);
    let entry = reg.as_ref().and_then(|r| r.entry(target_key));
    let can_close = entry.is_some_and(|e| e.tab.can_close());
    let pane = entry.map_or(SessionPane::Side, |e| e.pane);
    let others: Vec<String> = reg
        .as_ref()
        .map(|r| {
            r.pane_entries(pane)
                .into_iter()
                .filter(|e| e.key != *target_key && e.tab.can_close())
                .map(|e| e.key.clone())
                .collect()
        })
        .unwrap_or_default();
    // Close tabs to the right (left, right to left) of the target, in its pane (`after`).
    let after: Vec<String> = reg
        .as_ref()
        .map(|r| {
            r.pane_entries(pane)
                .into_iter()
                .skip_while(|e| e.key != *target_key)
                .skip(1)
                .filter(|e| e.tab.can_close())
                .map(|e| e.key.clone())
                .collect()
        })
        .unwrap_or_default();
    let after_label = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
        opencode_i18n::t!("common.closeTabsToLeft")
    } else {
        opencode_i18n::t!("common.closeTabsToRight")
    };
    let browser = split_panel_key(target_key)
        .filter(|(plugin, _)| *plugin == "browser")
        .and_then(|(_, tid)| tid.parse::<u64>().ok())
        .map(|id| (id, host.browser_tab_external_url(id)));
    TabMenuMeta { can_close, others, after, after_label, browser }
}

/// `menu` at the point (`x`, `y`), kept inside the window, over a dismiss scrim as siblings.
fn layer<H: PanelsHost + 'static>(host: &H, (x, y): (f32, f32), menu: El, close: fn(&mut dyn PanelsHost)) -> Vec<El> {
    let scrim = menu_scrim::<H>(close);
    let point = el().key("side-menu-point").absolute(x, y).size(0.0, 0.0);
    let placed = popover::place(host.knobs(), menu, "side-menu-point", Side::Bottom, Align::Start, 2.0);
    vec![scrim, point, placed]
}

/// `menu` anchored beneath `anchor` (`bottom-start`, 4 pt gap), over a dismiss scrim as siblings.
fn anchored_layer<H: PanelsHost + 'static>(host: &H, anchor: &str, menu: El, close: fn(&mut dyn PanelsHost)) -> Vec<El> {
    let scrim = menu_scrim::<H>(close);
    let placed = popover::place(host.knobs(), menu, anchor, Side::Bottom, Align::Start, 4.0);
    vec![scrim, placed]
}

fn menu_scrim<H: PanelsHost + 'static>(close: fn(&mut dyn PanelsHost)) -> El {
    let scrim = el()
        .key("side-menu-backdrop")
        .transition(rune::Transition::none())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(false)
        .press_focuses_below()
        .on_press_tx(move |s: &mut H, tx: &mut Tx| close_menu_layer(s, close, tx))
        .on_secondary_press(move |s: &mut H, _: PointerPress, tx: &mut Tx| close_menu_layer(s, close, tx));
    if opencode_ui::popup::PRESS_ON_DOWN {
        scrim.press_on_down()
    } else {
        scrim
    }
}

/// A menu row as the shared popover draws one: lit while the pointer is on it.
#[allow(clippy::too_many_arguments)]
fn menu_row<H: PanelsHost + 'static>(
    p: &Pal,
    key: &str,
    glyph: Option<&'static Icon>,
    label: &str,
    caps: &[String],
    enabled: bool,
    pick: impl Fn(&mut H, &mut Tx) + 'static,
) -> El {
    let mut o = Opt::new(key.to_owned(), label.to_owned()).role("menuitem").disabled(!enabled);
    if let Some(glyph) = glyph {
        o = o.lead(icon(glyph, popover::SLOT).color(p.icon_muted));
    }
    if !caps.is_empty() {
        o = o.trailing(opencode_ui::keycap::chord(p, caps, opencode_ui::keycap::Size::Md, opencode_ui::keycap::Tone::Row).key("hint"));
    }
    popover::option::<H>(p, MENU, o, |_| {}, pick)
        .hover(p.row_active)
        .hover_motion(INSTANT, INSTANT)
}

fn on_launch_card_press(host: &mut dyn PanelsHost, launch: Launch, id: &str, pane: SessionPane, tx: &mut Tx) {
    tx.instant();
    launch.run(host, id, pane, tx);
}

fn on_launch_hover(host: &mut dyn PanelsHost, launch: Launch, id: &str, inside: bool, tx: &mut Tx) {
    if inside {
        launch.hover(host, id, tx);
    }
}

fn on_tab_menu_open_out(host: &mut dyn PanelsHost, id: u64, tx: &mut Tx) {
    tx.instant();
    host.side_mut().menu = SideMenu::Closed;
    host.open_browser_tab_externally(id, tx);
}

fn on_tab_menu_copy_url(host: &mut dyn PanelsHost, url: Option<&str>, tx: &mut Tx) {
    tx.instant();
    host.side_mut().menu = SideMenu::Closed;
    if let Some(url) = url {
        tx.copy(url.to_owned());
    }
}

fn on_tab_menu_close(host: &mut dyn PanelsHost, key: &str, tx: &mut Tx) {
    release_strip_width_holds(host);
    host.side_mut().menu = SideMenu::Closed;
    close_side_tab(host, key, tx);
}

fn on_tab_menu_close_list(host: &mut dyn PanelsHost, keys: &[String], tx: &mut Tx) {
    tx.instant();
    release_strip_width_holds(host);
    host.side_mut().menu = SideMenu::Closed;
    for k in keys {
        close_side_tab(host, k, tx);
    }
}

fn on_add_menu_pick(host: &mut dyn PanelsHost, launch: Launch, id: &str, pane: SessionPane, tx: &mut Tx) {
    tx.instant();
    host.side_mut().menu = SideMenu::Closed;
    launch.run(host, id, pane, tx);
}

fn close_menu_layer(host: &mut dyn PanelsHost, close: fn(&mut dyn PanelsHost), tx: &mut Tx) {
    tx.instant();
    close(host);
}

fn clear_menu(host: &mut dyn PanelsHost) {
    host.side_mut().menu = SideMenu::Closed;
}
