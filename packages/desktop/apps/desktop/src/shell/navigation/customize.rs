//! List options menu for New navigation's Sessions sidebar
//! (`packages/app/src/shell/navigation/view-menu.tsx`, `opencode#68927`).

use opencode_feature_settings::new_navigation::GroupBy;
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
    tx.scroll_into_view_in(super::list::SCROLL_KEY, format!("nav-vhdr-{section}"));
}

fn build_menu(s: &App) -> Menu {
    let nav = &s.settings.new_navigation;
    let servers = crate::servers::registry::visible(s).len();
    let eff_group = nav.group_by.effective(servers);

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
        .item(Item::new("navv:toggle:groupStatus", t!("rune.navigation.groupByStatus")).checked(eff_group == GroupBy::Status))
        .submenu("navv:show", t!("navigation.view.show"), show)
        .separator()
        .item(Item::new("navv:toggle:project", t!("rune.navigation.row.project")).checked(nav.show_project))
        .items((servers > 1).then(|| Item::new("navv:toggle:server", t!("rune.navigation.row.server")).checked(nav.show_server)))
}

fn handle_pick(s: &mut App, picked: &str, _tx: &mut Tx) {
    let Some(rest) = picked.strip_prefix("navv:") else { return };
    match rest {
        "toggle:groupStatus" => s.change_settings(|x| {
            x.new_navigation.group_by = if x.new_navigation.group_by == GroupBy::Status { GroupBy::None } else { GroupBy::Status };
        }),
        "toggle:project" => s.change_settings(|x| x.new_navigation.show_project = !x.new_navigation.show_project),
        "toggle:server" => s.change_settings(|x| x.new_navigation.show_server = !x.new_navigation.show_server),
        "toggle:subagents" => s.change_settings(|x| x.new_navigation.subagents = !x.new_navigation.subagents),
        "toggle:archived" => s.change_settings(|x| x.new_navigation.archived = !x.new_navigation.archived),
        "toggle:runningAtBottom" => {
            s.change_settings(|x| x.new_navigation.running_at_bottom = !x.new_navigation.running_at_bottom)
        }
        _ => {}
    }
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
        .menu_button(ANCHOR, |s: &mut App, tx: &mut Tx| {
            let mut menu = build_menu(s);
            let mut targets = Vec::new();
            if s.settings.new_navigation.group_by == GroupBy::Project {
                let projects = closed_projects(s, &mut targets);
                if !projects.is_empty() {
                    menu = menu.separator().submenu("navv:open", t!("command.project.open"), projects);
                }
            }
            popup::open_drawn(s, menu, ANCHOR.to_owned(), tx, move |s: &mut App, picked, tx| {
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
        .child(icon(&ic::SLIDERS, 14.0).color(if open { p.icon } else { p.icon_muted }))
}
