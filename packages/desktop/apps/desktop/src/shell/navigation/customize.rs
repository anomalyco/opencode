//! List options menu for New navigation's Sessions sidebar
//! (`packages/app/src/shell/navigation/view-menu.tsx`, `opencode#68927`): Sort first, then Group by,
//! Show on row and Actions (sorted by Manual, its own Group by).

use opencode_feature_settings::new_navigation::{GroupBy, HideAction, ManualGroupBy, ProjectSessionLimit, RowAction, SidebarSort, toggle_row_action};
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use rune::{Align, Color, El, Tx, el, icon};
use rune_theme_opencode::icons as ic;

use crate::App;

pub(crate) const ANCHOR: &str = "navigation-view";

// Close in packages/app/src/shell/navigation/sidebar.tsx hides the project until it's used
// again. Offer the reverse here too: otherwise even the last project can disappear with no
// way to bring it back from the list. Only look up closed folders when opening the menu.
fn closed_projects(s: &App, targets: &mut Vec<(ServerKey, String)>) -> Menu {
    let (input, _) = super::cached_view(s);
    let mut items = Vec::new();
    for server in &input.servers {
        let mut collect = |projects: &[opencode_kit::model::Project], closed: &[String]| {
            if closed.is_empty() {
                return;
            }
            let mut seen = rustc_hash::FxHashSet::default();
            for p in projects.iter().filter(|p| closed.contains(&p.id)) {
                if !seen.insert(opencode_servers::home::same_directory_key(&p.directory)) {
                    continue;
                }
                let mut item = Item::new(format!("navv:open:{}", targets.len()), p.name.clone());
                if input.servers.len() > 1 {
                    item = item.hint(server.name.clone());
                }
                targets.push((server.key.clone(), p.id.clone()));
                items.push(item);
            }
        };
        if server.key == *crate::servers::runtime::active(s) {
            collect(&s.projects, &s.project_state.closed);
        } else {
            s.checkout.with_parked_nav(&server.key, |link, closed, _, _, _| {
                link.with_home_data(|projects, _, _, _, _| collect(projects, closed))
            });
        }
    }
    Menu::new(t!("command.project.open")).items(items)
}

fn reopen(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    // Use the same persisted, directory-aware path as opening one of its sessions
    // (packages/app/src/runtime/server/registry.tsx), without changing the active session.
    crate::servers::runtime::with_server(s, server, |s| {
        if s.project(id).is_some() && s.is_project_closed(id) {
            s.touch_project(id);
        }
    });
    let section = format!("project:{}\0{id}", server.as_str());
    super::state_mut(s).collapsed.remove(&section);
    tx.scroll_into_view_in(super::list::SCROLL_KEY, format!("nav-vhdr-{section}"));
}

/// Sort: Recent (every session) or Manual (your open tabs, like side tabs).
fn sort_menu(s: &App) -> Menu {
    let current = s.settings.new_navigation.sidebar_sort;
    let sort = SidebarSort::ALL.into_iter().fold(Menu::new(t!("rune.navigation.sort.title")).min_width(160.0), |m, o| {
        m.item(Item::new(format!("navv:sort:{}", o.name()), o.label()).radio(o == current))
    });
    Menu::new(t!("navigation.view.title"))
        .align(Align::End)
        .min_width(220.0)
        .gap(4.0)
        .submenu_value("navv:sort", t!("rune.navigation.sort.title"), current.label(), sort)
}

/// Show on row: toggles that stay open. Server only while more than one server is connected.
/// Session count is the badge on a folded section's header.
fn row_menu(s: &App) -> Menu {
    let nav = &s.settings.new_navigation;
    let servers = crate::servers::registry::visible(s).len();
    Menu::new(t!("rune.navigation.view.row"))
        .min_width(160.0)
        .item(Item::new("navv:toggle:time", t!("navigation.layout.item.time")).checked(nav.show_time).keep_open())
        .item(Item::new("navv:toggle:project", t!("rune.navigation.row.project")).checked(nav.show_project).keep_open())
        .items((servers > 1).then(|| Item::new("navv:toggle:server", t!("rune.navigation.row.server")).checked(nav.show_server).keep_open()))
        .item(Item::new("navv:toggle:count", t!("rune.navigation.row.count")).checked(nav.show_count).keep_open())
}

/// Actions: the row's hover buttons, toggles that stay open. Hide picks what its button does:
/// off, always one choice, or ask each time; Manual (open tabs) has no Hide.
fn actions_menu(s: &App, manual: bool) -> Menu {
    let nav = &s.settings.new_navigation;
    RowAction::ALL.iter().filter(|&&a| !(manual && a == RowAction::HideUntilReply)).fold(Menu::new(t!("rune.navigation.view.actions")).min_width(160.0), |m, &a| {
        let on = nav.row_actions.contains(&a);
        if a != RowAction::HideUntilReply {
            return m.item(Item::new(format!("navv:action:{}", a.name()), a.label()).checked(on).keep_open());
        }
        let pick = |h: HideAction| Item::new(format!("navv:hide:{}", h.name()), h.label()).radio(on && nav.hide_action == h).keep_open();
        let hide = Menu::new(a.label())
            .min_width(160.0)
            .item(Item::new("navv:hide:off", t!("rune.navigation.hide.off")).radio(!on).keep_open())
            .separator()
            .items(HideAction::ALL.into_iter().filter(|&h| h != HideAction::Ask).map(pick))
            .separator()
            .item(pick(HideAction::Ask));
        let value = if on { nav.hide_action.label() } else { t!("rune.navigation.hide.off") };
        m.submenu_value("navv:hideAction", a.label(), value, hide)
    })
}

/// The Sidebar sorted by Manual's menu: Sort, Group by (none, or project), Show on row and Actions.
fn manual_menu(s: &App) -> Menu {
    let current = s.settings.new_navigation.manual_group_by;
    let group_by = ManualGroupBy::ALL.into_iter().fold(
        Menu::new(t!("navigation.setting.groupBy.title")).min_width(160.0),
        |m, g| m.item(Item::new(format!("navv:manualGroupBy:{}", g.name()), g.label()).radio(g == current)),
    );
    sort_menu(s)
        .submenu_value("navv:manualGroupBy", t!("navigation.setting.groupBy.title"), current.label(), group_by)
        .submenu("navv:row", t!("rune.navigation.view.row"), row_menu(s))
        .submenu("navv:actions", t!("rune.navigation.view.actions"), actions_menu(s, true))
}

fn project_limit_menu(s: &App) -> Menu {
    let current = s.settings.new_navigation.project_session_limit;
    ProjectSessionLimit::ALL.into_iter().fold(
        Menu::new(t!("navigation.setting.show.title")).min_width(160.0),
        |m, option| m.item(Item::new(format!("navv:projectLimit:{}", option.name()), option.label()).radio(option == current)),
    )
}

fn build_menu(s: &App) -> Menu {
    if s.settings.new_navigation.manual_list() {
        return manual_menu(s);
    }
    let nav = &s.settings.new_navigation;
    let servers = crate::servers::registry::visible(s).len();
    let eff_group = nav.group_by.effective(servers);
    let group_by = GroupBy::for_servers(servers).into_iter().fold(
        Menu::new(t!("navigation.setting.groupBy.title")).min_width(160.0),
        |m, g| m.item(Item::new(format!("navv:groupBy:{}", g.name()), g.label()).radio(g == eff_group)),
    );

    let mut menu = sort_menu(s)
        .submenu_value("navv:groupBy", t!("navigation.setting.groupBy.title"), eff_group.label(), group_by);
    if nav.recent_list() && eff_group == GroupBy::Project {
        menu = menu.submenu_value(
            "navv:projectLimit",
            t!("navigation.setting.show.title"),
            nav.project_session_limit.label(),
            project_limit_menu(s),
        );
    }
    menu.submenu("navv:row", t!("rune.navigation.view.row"), row_menu(s))
        .submenu("navv:actions", t!("rune.navigation.view.actions"), actions_menu(s, false))
}

fn handle_pick(s: &mut App, picked: &str, tx: &mut Tx) {
    let Some(rest) = picked.strip_prefix("navv:") else { return };
    if let Some(v) = rest.strip_prefix("sort:") {
        let next = SidebarSort::parse(Some(v));
        s.change_settings(|x| x.new_navigation.sidebar_sort = next);
        s.sync_tab_layout(tx);
        return;
    }
    if let Some(v) = rest.strip_prefix("manualGroupBy:") {
        let next = ManualGroupBy::parse(Some(v));
        s.change_settings(|x| x.new_navigation.manual_group_by = next);
        return;
    }
    if let Some(v) = rest.strip_prefix("groupBy:") {
        let next = GroupBy::parse(Some(v));
        super::state_mut(s).project_show_all.clear();
        s.change_settings(|x| x.new_navigation.group_by = next);
        return;
    }
    if let Some(v) = rest.strip_prefix("projectLimit:") {
        let next = ProjectSessionLimit::parse(Some(v));
        if next != s.settings.new_navigation.project_session_limit {
            super::state_mut(s).project_show_all.clear();
            s.change_settings(|x| x.new_navigation.project_session_limit = next);
        }
        return;
    }
    if let Some(v) = rest.strip_prefix("hide:") {
        let off = v == "off";
        let next = HideAction::parse(Some(v));
        s.change_settings(|x| {
            let nav = &mut x.new_navigation;
            nav.row_actions = toggle_row_action(&nav.row_actions, RowAction::HideUntilReply, !off);
            if !off {
                nav.hide_action = next;
            }
        });
        return;
    }
    if let Some(action) = rest.strip_prefix("action:").and_then(RowAction::parse) {
        s.change_settings(|x| {
            let on = !x.new_navigation.row_actions.contains(&action);
            x.new_navigation.row_actions = toggle_row_action(&x.new_navigation.row_actions, action, on);
        });
        return;
    }
    match rest {
        "toggle:time" => s.change_settings(|x| x.new_navigation.show_time = !x.new_navigation.show_time),
        "toggle:project" => s.change_settings(|x| x.new_navigation.show_project = !x.new_navigation.show_project),
        "toggle:server" => s.change_settings(|x| x.new_navigation.show_server = !x.new_navigation.show_server),
        "toggle:count" => s.change_settings(|x| x.new_navigation.show_count = !x.new_navigation.show_count),
        _ => {}
    }
}

/// The List options menu with Recent's Open project rows, `targets` taking each one's project.
fn full_menu(s: &App, targets: &mut Vec<(ServerKey, String)>) -> Menu {
    let menu = build_menu(s);
    if !(s.settings.new_navigation.recent_list() && s.settings.new_navigation.group_by == GroupBy::Project) {
        return menu;
    }
    let projects = closed_projects(s, targets);
    if projects.is_empty() { menu } else { menu.separator().submenu("navv:open", t!("command.project.open"), projects) }
}

/// Sliders icon button opening the List options menu (`NavigationViewMenu`). On a section
/// header the header doesn't light up too.
pub fn button(s: &App, p: &Pal) -> El {
    revealed_button(s, p).hover_alone()
}

/// [`button`] for a header that shows it only while hovered (`group_opacity`): the header stays
/// hovered under it, so the button doesn't vanish when the pointer reaches it.
pub fn revealed_button(s: &App, p: &Pal) -> El {
    let open = s.popup.open_at(ANCHOR);
    el()
        .key(ANCHOR)
        .role("button")
        .label_static(t!("navigation.view.title"))
        .help(t!("navigation.view.title"))
        .expanded(open)
        .size(24.0, 24.0)
        .radius(4.0)
        .center()
        .focus_inset(p)
        .fill(if open { p.pressed } else { Color::TRANSPARENT })
        .hover(if open { p.pressed } else { p.hover })
        .press(p.pressed)
        .menu_button(ANCHOR, |s: &mut App, tx: &mut Tx| {
            let mut targets = Vec::new();
            full_menu(s, &mut targets);
            // Show on row and Actions are toggles: flipping one leaves the menu open.
            let rows = |s: &App| full_menu(s, &mut Vec::new());
            let toggle = |s: &mut App, id: &str, tx: &mut Tx| {
                tx.instant();
                handle_pick(s, id, tx);
            };
            popup::open_drawn_live(s, rows, ANCHOR.to_owned(), tx, toggle, move |s: &mut App, picked, tx| {
                if let Some(id) = picked {
                    tx.instant();
                    let picked = id.strip_prefix("navv:open:").and_then(|n| n.parse::<usize>().ok());
                    if let Some((server, project)) = picked.and_then(|i| targets.get(i)) {
                        reopen(s, server, project, tx);
                    } else {
                        handle_pick(s, id, tx);
                    }
                }
            });
        })
        // 15 pt: the sliders glyph then spans the same width as the rows' 14 pt activity ring.
        .child(icon(&ic::SLIDERS, 15.0).color(if open { p.icon } else { p.icon_muted }))
}
