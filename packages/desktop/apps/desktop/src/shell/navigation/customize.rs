//! List options menu for New navigation's Sessions sidebar
//! (`packages/app/src/shell/navigation/view-menu.tsx`, `opencode#68927`).

use opencode_feature_settings::new_navigation::{GroupBy, RowDetails, ShowWindow};
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use rune::{Align, Color, El, Tx, el, icon};
use rune_theme_opencode::icons as ic;

use crate::App;

const ANCHOR: &str = "navigation-view";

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
    if s.settings.new_navigation.enabled {
        let (_, view) = super::cached_view(s);
        if view.sections.iter().find(|sec| sec.id == section).is_none_or(|sec| sec.rows.is_empty() && sec.more > 0) {
            // A reopened project may only have sessions older than the selected window.
            super::state_mut(s).expanded.entry(section.clone()).or_insert(1);
        }
    }
    tx.scroll_into_view_in(super::list::SCROLL_KEY, format!("nav-vhdr-{section}"));
}

fn build_menu(s: &App) -> Menu {
    let nav = &s.settings.new_navigation;
    let servers = if nav.enabled {
        crate::shell::navigation::source::eligible_server_count(s)
    } else {
        crate::servers::registry::visible(s).len()
    };
    let eff_group = nav.effective_group_by(servers);

    if nav.enabled {
        return experiment_menu(s, servers, eff_group);
    }
    Menu::new(t!("navigation.view.title"))
        .align(Align::End)
        .min_width(220.0)
        .gap(4.0)
        .item(Item::new("navv:toggle:groupStatus", t!("rune.navigation.groupByStatus")).checked(eff_group == GroupBy::Status))
        .separator()
        .item(Item::new("navv:toggle:project", t!("rune.navigation.row.project")).checked(nav.show_project))
        .items((servers > 1).then(|| Item::new("navv:toggle:server", t!("rune.navigation.row.server")).checked(nav.show_server)))
}

fn experiment_menu(s: &App, servers: usize, eff_group: GroupBy) -> Menu {
    let nav = &s.settings.new_navigation;
    let group_by = GroupBy::for_servers(servers).into_iter().fold(
        Menu::new(t!("navigation.setting.groupBy.title")).min_width(160.0),
        |m, g| m.item(Item::new(format!("navv:groupBy:{}", g.name()), g.label()).radio(g == eff_group)),
    );

    let mut row_details = RowDetails::ALL.iter().fold(
        Menu::new(t!("navigation.setting.rowDetails.title")).min_width(160.0),
        |m, &d| m.item(Item::new(format!("navv:rowDetails:{}", d.name()), d.label()).radio(d == nav.row_details)),
    );
    if nav.row_details == RowDetails::Custom {
        row_details = row_details
            .separator()
            .item(Item::new("navv:editLayout", t!("navigation.setting.rowDetails.edit")));
    }

    let sessions = ShowWindow::ALL.iter().fold(
        Menu::new(t!("navigation.view.sessions")).min_width(160.0),
        |m, &w| m.item(Item::new(format!("navv:show:{}", w.name()), w.menu_label(nav.show_days)).radio(w == nav.show)),
    );

    let show = Menu::new(t!("navigation.view.show"))
        .min_width(180.0)
        .item(Item::new("navv:toggle:subagents", t!("navigation.setting.subagents.title")).checked(nav.subagents))
        .item(Item::new("navv:toggle:archived", t!("navigation.setting.archived.title")).checked(nav.archived))
        .item(
            Item::new("navv:toggle:runningAtBottom", t!("navigation.setting.runningAtBottom.title"))
                .checked(nav.running_at_bottom),
        );

    Menu::new(t!("navigation.view.title"))
        .align(Align::End)
        .min_width(220.0)
        .gap(4.0)
        .submenu_value("navv:groupBy", t!("navigation.setting.groupBy.title"), eff_group.label(), group_by)
        .submenu_value(
            "navv:rowDetails",
            t!("navigation.setting.rowDetails.title"),
            nav.row_details.label(),
            row_details,
        )
        .submenu_value("navv:sessions", t!("navigation.view.sessions"), nav.show.menu_label(nav.show_days), sessions)
        .submenu("navv:show", t!("navigation.view.show"), show)
}

fn handle_pick(s: &mut App, picked: &str, tx: &mut Tx) {
    let Some(rest) = picked.strip_prefix("navv:") else { return };
    if let Some(v) = rest.strip_prefix("groupBy:") {
        let next = GroupBy::parse(Some(v));
        s.change_settings(|x| x.new_navigation.group_by = next);
        return;
    }
    if rest == "rowDetails:custom" || rest == "editLayout" {
        // Custom takes effect when the dialog's Done saves a layout, so cancelling keeps the previous Row details.
        super::layout_editor::open(s, ANCHOR, tx);
        return;
    }
    if let Some(v) = rest.strip_prefix("rowDetails:") {
        let next = RowDetails::parse(Some(v));
        s.change_settings(|x| x.new_navigation.row_details = next);
        return;
    }
    if let Some(v) = rest.strip_prefix("show:") {
        let next = ShowWindow::parse(Some(v));
        s.change_settings(|x| x.new_navigation.show = next);
        return;
    }
    match rest {
        "toggle:subagents" => s.change_settings(|x| x.new_navigation.subagents = !x.new_navigation.subagents),
        "toggle:archived" => s.change_settings(|x| x.new_navigation.archived = !x.new_navigation.archived),
        "toggle:runningAtBottom" => {
            s.change_settings(|x| x.new_navigation.running_at_bottom = !x.new_navigation.running_at_bottom)
        }
        "toggle:groupStatus" => s.change_settings(|x| {
            x.new_navigation.group_by = if x.new_navigation.group_by == GroupBy::Status { GroupBy::None } else { GroupBy::Status };
        }),
        "toggle:project" => s.change_settings(|x| x.new_navigation.show_project = !x.new_navigation.show_project),
        "toggle:server" => s.change_settings(|x| x.new_navigation.show_server = !x.new_navigation.show_server),
        _ => {}
    }
}

fn open_menu(s: &mut App, tx: &mut Tx) {
    let (menu, pick) = list_options(s);
    if !s.settings.new_navigation.enabled {
        popup::open_drawn(s, menu, ANCHOR, tx, pick);
        return;
    }
    popup::open_multi(s, (menu, pick), ANCHOR, tx, |s, id, tx| {
        if id.starts_with("navv:open:") || matches!(id, "navv:rowDetails:custom" | "navv:editLayout") {
            return None;
        }
        handle_pick(s, id, tx);
        Some(list_options(s))
    });
}

fn list_options(s: &App) -> (Menu, popup::Pick<App>) {
    let mut menu = build_menu(s);
    let mut targets = Vec::new();
    if s.settings.new_navigation.group_by == GroupBy::Project {
        let projects = closed_projects(s, &mut targets);
        if !projects.is_empty() {
            menu = menu.separator().submenu("navv:open", t!("command.project.open"), projects);
        }
    }
    let pick: popup::Pick<App> = Box::new(move |s, picked, tx| {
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
    (menu, pick)
}

/// Sliders icon button opening the List options menu (`NavigationViewMenu`).
pub fn button(s: &App, p: &Pal) -> El {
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
        .menu_button(ANCHOR, open_menu)
        // 15 pt: the sliders glyph then spans the same width as the rows' 14 pt activity ring.
        .child(icon(&ic::SLIDERS, 15.0).color(if open { p.icon } else { p.icon_muted }))
}
