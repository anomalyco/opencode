//! List options menu for New navigation's Sessions sidebar
//! (`packages/app/src/shell/navigation/view-menu.tsx`, `opencode#68927`).

use opencode_feature_settings::new_navigation::{
    GroupBy, NavSection, RowAction, RowDetails, ShowWindow, move_section, toggle_row_action_for, toggle_section,
};
use opencode_feature_settings::row_layout::{RowItem, RowLayout};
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

/// What List options can put on a row, in the order they read.
const ROW_ITEMS: [RowItem; 4] = [RowItem::Time, RowItem::ProjectName, RowItem::Branch, RowItem::Server];

fn row_item_on(layout: Option<&RowLayout>, item: RowItem) -> bool {
    layout.is_some_and(|l| l.visible_lines().iter().any(|line| line.contains(&item)))
}

/// Title and time on the first line, project and branch on the second, server on the third.
/// Nothing but the title is a Compact row.
fn row_layout_for(on: &[RowItem]) -> Option<RowLayout> {
    if on.is_empty() {
        return None;
    }
    let pick = |items: &[RowItem]| items.iter().copied().filter(|i| on.contains(i)).collect::<Vec<_>>();
    let line1 = std::iter::once(RowItem::Title).chain(pick(&[RowItem::Time])).collect();
    let (line2, line3) = (pick(&[RowItem::ProjectName, RowItem::Branch]), pick(&[RowItem::Server]));
    let hidden = RowItem::ALL.into_iter().filter(|&i| i != RowItem::Title && !on.contains(&i)).collect();
    Some(RowLayout { line1, line2, line3, hidden, ..RowLayout::default_custom() })
}

fn experiment_menu(s: &App, servers: usize, eff_group: GroupBy) -> Menu {
    let nav = &s.settings.new_navigation;
    let group_by = GroupBy::for_servers(servers).into_iter().fold(
        Menu::new(t!("navigation.setting.groupBy.title")).min_width(160.0),
        |m, g| m.item(Item::new(format!("navv:groupBy:{}", g.name()), g.label()).radio(g == eff_group)),
    );

    let slots = &nav.sections;
    let last = slots.len().saturating_sub(1);
    let mut sections = Menu::new(t!("rune.navigation.view.sections")).min_width(180.0);
    for slot in slots {
        let item = Item::new(format!("navv:section:{}", slot.id.name()), slot.id.label()).checked(slot.on || slot.id == NavSection::Sessions);
        sections = sections.item(item.enabled(slot.id != NavSection::Sessions));
    }
    let move_menu = |title: &str, dir: &str, skip: usize| {
        slots.iter().enumerate().filter(|&(i, _)| i != skip).fold(Menu::new(title).min_width(160.0), |m, (_, slot)| {
            m.item(Item::new(format!("navv:move{dir}:{}", slot.id.name()), slot.id.label()))
        })
    };
    sections = sections
        .separator()
        .submenu("navv:moveUp", t!("sidebar.recent.moveUp"), move_menu(t!("sidebar.recent.moveUp"), "Up", 0))
        .submenu("navv:moveDown", t!("sidebar.recent.moveDown"), move_menu(t!("sidebar.recent.moveDown"), "Down", last));

    let layout = nav.shown_layout();
    let row = ROW_ITEMS.iter().fold(Menu::new(t!("rune.navigation.view.row")).min_width(160.0), |m, &item| {
        m.item(Item::new(format!("navv:row:{}", item.name()), item.label()).checked(row_item_on(layout.as_ref(), item)))
    });

    let actions = nav.effective_row_actions();
    let actions_menu = RowAction::CANONICAL.iter().fold(Menu::new(t!("rune.navigation.view.actions")).min_width(160.0), |m, &a| {
        m.item(Item::new(format!("navv:action:{}", a.name()), a.label()).checked(actions.contains(&a)))
    });

    let window = ShowWindow::ALL.iter().fold(
        Menu::new(t!("navigation.view.show")).min_width(160.0),
        |m, &w| m.item(Item::new(format!("navv:show:{}", w.name()), w.menu_label(nav.show_days)).radio(w == nav.show)),
    );
    let window = window
        .separator()
        .item(Item::new("navv:toggle:subagents", t!("navigation.setting.subagents.title")).checked(nav.subagents));

    Menu::new(t!("navigation.view.title"))
        .align(Align::End)
        .min_width(220.0)
        .gap(4.0)
        .submenu_value("navv:groupBy", t!("navigation.setting.groupBy.title"), eff_group.label(), group_by)
        .submenu("navv:sections", t!("rune.navigation.view.sections"), sections)
        .submenu("navv:row", t!("rune.navigation.view.row"), row)
        .submenu("navv:actions", t!("rune.navigation.view.actions"), actions_menu)
        .submenu_value("navv:show", t!("navigation.view.show"), nav.show.menu_label(nav.show_days), window)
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
    if let Some(id) = rest.strip_prefix("section:").and_then(NavSection::parse) {
        s.change_settings(|x| x.new_navigation.sections = toggle_section(&x.new_navigation.sections, id));
        return;
    }
    for (prefix, delta) in [("moveUp:", -1), ("moveDown:", 1)] {
        if let Some(id) = rest.strip_prefix(prefix).and_then(NavSection::parse) {
            s.change_settings(|x| x.new_navigation.sections = move_section(&x.new_navigation.sections, id, delta));
            return;
        }
    }
    if let Some(item) = rest.strip_prefix("row:").and_then(RowItem::parse) {
        let layout = s.settings.new_navigation.shown_layout();
        let on: Vec<RowItem> = ROW_ITEMS
            .into_iter()
            .filter(|&i| row_item_on(layout.as_ref(), i) != (i == item))
            .collect();
        let next = row_layout_for(&on);
        s.change_settings(|x| {
            x.new_navigation.row_details = if next.is_some() { RowDetails::Custom } else { RowDetails::Compact };
            x.new_navigation.row_layout = next;
        });
        return;
    }
    if let Some(action) = rest.strip_prefix("action:").and_then(RowAction::parse) {
        s.change_settings(|x| {
            let on = !x.new_navigation.effective_row_actions().contains(&action);
            x.new_navigation.row_actions = toggle_row_action_for(&x.new_navigation.row_actions, action, on, true);
        });
        return;
    }
    match rest {
        "toggle:subagents" => s.change_settings(|x| x.new_navigation.subagents = !x.new_navigation.subagents),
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
