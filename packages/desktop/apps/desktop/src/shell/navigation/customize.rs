//! Filter sessions menu for New navigation's Sessions sidebar
//! (`packages/app/src/shell/navigation/filter-menu.tsx`, `opencode#67978`).

use opencode_feature_settings::new_navigation::NavigationSettings;
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use rune::{Align, Color, El, TextStyle, Tx, el, icon, text};
use rune_theme_opencode::icons as ic;

use super::groups::nav_key;
use super::view_model::{Filters, NavProject, NavServer, Status};
use crate::App;

const ANCHOR: &str = "navigation-filter";
const BADGE_FONT: TextStyle = TextStyle::new(10.0, 500.0).lh(14.0);

fn build_menu(s: &App, projects: &[NavProject], servers: &[NavServer]) -> Menu {
    let nav = &s.settings.new_navigation;
    let filters = &super::state(s).filters;
    let active = filters.active_count();
    let defaults = NavigationSettings::default();
    let is_default = nav.group_by == defaults.group_by && nav.row_details == defaults.row_details && filters.is_empty();

    let mut menu = Menu::new(t!("navigation.filter.title"))
        .align(Align::End)
        .min_width(180.0)
        .gap(4.0);

    menu = menu.group(t!("navigation.setting.groupBy.status"));
    for st in Status::ALL {
        menu = menu.item(
            Item::new(format!("navf:status:{}", st.name()), st.label())
                .checked(filters.status.contains(&st)),
        );
    }
    menu = menu.separator().group(t!("navigation.setting.groupBy.project"));
    for proj in projects {
        let pk = nav_key(&proj.server, &proj.id);
        menu = menu.item(
            Item::new(format!("navf:proj:{pk}"), proj.name.clone())
                .checked(filters.project.contains(&pk)),
        );
    }
    menu = menu.item(
        Item::new("navf:proj:none", t!("navigation.section.noProject"))
            .checked(filters.project.iter().any(|x| x == "none")),
    );
    if servers.len() > 1 {
        menu = menu.separator().group(t!("navigation.setting.groupBy.server"));
        for srv in servers {
            menu = menu.item(
                Item::new(format!("navf:srv:{}", srv.key.as_str()), srv.name.clone())
                    .checked(filters.server.contains(&srv.key)),
            );
        }
    }
    menu
        .separator()
        .item(Item::new("navf:clear", t!("navigation.filter.clear")).enabled(active > 0))
        .item(Item::new("navf:reset", t!("navigation.filter.resetView")).enabled(!is_default))
}

fn handle_pick(s: &mut App, picked: &str) {
    let Some(rest) = picked.strip_prefix("navf:") else { return };
    if let Some(st) = rest.strip_prefix("status:").and_then(Status::parse) {
        let f = &mut super::state_mut(s).filters.status;
        if let Some(i) = f.iter().position(|x| *x == st) {
            f.remove(i);
        } else {
            f.push(st);
        }
        return;
    }
    if let Some(pk) = rest.strip_prefix("proj:") {
        let f = &mut super::state_mut(s).filters.project;
        if let Some(i) = f.iter().position(|x| x == pk) {
            f.remove(i);
        } else {
            f.push(pk.to_owned());
        }
        return;
    }
    if let Some(sk) = rest.strip_prefix("srv:") {
        let key = ServerKey::new(sk);
        let f = &mut super::state_mut(s).filters.server;
        if let Some(i) = f.iter().position(|x| *x == key) {
            f.remove(i);
        } else {
            f.push(key);
        }
        return;
    }
    match rest {
        "clear" => super::state_mut(s).filters = Filters::default(),
        "reset" => {
            let defaults = NavigationSettings::default();
            s.change_settings(|x| {
                x.new_navigation.group_by = defaults.group_by;
                x.new_navigation.row_details = defaults.row_details;
            });
            super::state_mut(s).filters = Filters::default();
        }
        _ => {}
    }
}

/// Sliders icon button opening the Filter sessions menu, with active filter count badge.
pub fn button(s: &App, p: &Pal) -> El {
    let active = super::state(s).filters.active_count();
    let open = s.popup.open_at(ANCHOR);
    let btn = el()
        .key(ANCHOR)
        .role("button")
        .label_static(t!("navigation.filter.title"))
        .help(t!("navigation.filter.title"))
        .expanded(open)
        .size(24.0, 24.0)
        .radius(4.0)
        .center()
        .focus_inset(p)
        .fill(if open { p.pressed } else { Color::TRANSPARENT })
        .hover(if open { p.pressed } else { p.hover })
        .press(p.pressed)
        .menu_button(ANCHOR, |s: &mut App, tx: &mut Tx| {
            let (input, _) = super::cached_view(s);
            let menu = build_menu(s, &input.projects, &input.servers);
            popup::open(s, menu, ANCHOR, tx, |s: &mut App, picked, tx| {
                if let Some(id) = picked {
                    tx.instant();
                    handle_pick(s, id);
                }
            });
        })
        .child(icon(&ic::SLIDERS, 14.0).color(if open { p.icon } else { p.icon_muted }));

    let badge = (active > 0).then(|| {
        el().key("navigation-filter-badge")
            .pin(None, Some(-2.0), Some(-2.0), None)
            .min_w(14.0)
            .h(14.0)
            .px(3.0)
            .radius(7.0)
            .fill(p.bg_accent)
            .center()
            .child(text(active.to_string()).font(BADGE_FONT).color(p.on_fill))
    });
    el().key("navigation-filter-wrap").size(24.0, 24.0).child(btn).children(badge)
}
