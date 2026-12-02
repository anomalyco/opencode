//! Customize sessions menu for New navigation's Sessions sidebar
//! (`packages/app/src/shell/navigation/customize-menu.tsx`, `opencode#67793`).

use opencode_feature_settings::new_navigation::{GroupBy, NavigationSettings, RowDetails};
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

const ANCHOR: &str = "navigation-customize";
const BADGE_FONT: TextStyle = TextStyle::new(10.0, 500.0).lh(14.0);

fn build_menu(s: &App, projects: &[NavProject], servers: &[NavServer]) -> Menu {
    let nav = &s.settings.new_navigation;
    let filters = &super::state(s).filters;
    let active = filters.active_count();
    let defaults = NavigationSettings::default();
    let is_default = nav.group_by == defaults.group_by && nav.row_details == defaults.row_details && filters.is_empty();

    let mut group_sub = Menu::new(t!("navigation.setting.groupBy.title")).min_width(172.0);
    for g in GroupBy::ALL {
        group_sub = group_sub.item(Item::new(format!("navc:group:{}", g.name()), g.label()).checked(nav.group_by == g));
    }

    let cur_detail = if nav.row_details == RowDetails::Compact { RowDetails::Compact } else { RowDetails::Detailed };
    let mut detail_sub = Menu::new(t!("navigation.setting.rowDetails.title")).min_width(172.0);
    for d in RowDetails::CHOICES {
        detail_sub = detail_sub.item(Item::new(format!("navc:detail:{}", d.name()), d.label()).checked(cur_detail == d));
    }

    let mut filter_sub = Menu::new(t!("navigation.customize.filter")).min_width(180.0);
    for st in Status::ALL {
        filter_sub = filter_sub.item(
            Item::new(format!("navc:fstatus:{}", st.name()), st.label())
                .checked(filters.status.contains(&st)),
        );
    }
    filter_sub = filter_sub.separator();
    for proj in projects {
        let pk = nav_key(&proj.server, &proj.id);
        filter_sub = filter_sub.item(
            Item::new(format!("navc:fproj:{pk}"), proj.name.clone())
                .checked(filters.project.contains(&pk)),
        );
    }
    filter_sub = filter_sub.item(
        Item::new("navc:fproj:none", t!("navigation.section.noProject"))
            .checked(filters.project.iter().any(|x| x == "none")),
    );
    if servers.len() > 1 {
        filter_sub = filter_sub.separator();
        for srv in servers {
            filter_sub = filter_sub.item(
                Item::new(format!("navc:fsrv:{}", srv.key.as_str()), srv.name.clone())
                    .checked(filters.server.contains(&srv.key)),
            );
        }
    }
    filter_sub = filter_sub
        .separator()
        .item(Item::new("navc:clear", t!("navigation.customize.clearFilters")).enabled(active > 0));

    Menu::new(t!("navigation.customize.title"))
        .align(Align::End)
        .min_width(200.0)
        .gap(4.0)
        .submenu("navc:sub:group", t!("navigation.setting.groupBy.title"), group_sub)
        .submenu("navc:sub:detail", t!("navigation.setting.rowDetails.title"), detail_sub)
        .submenu("navc:sub:filter", t!("navigation.customize.filter"), filter_sub)
        .separator()
        .item(Item::new("navc:more", t!("navigation.customize.moreSettings")))
        .item(Item::new("navc:reset", t!("navigation.customize.resetView")).enabled(!is_default))
}

fn handle_pick(s: &mut App, picked: &str, tx: &mut Tx) {
    let Some(rest) = picked.strip_prefix("navc:") else { return };
    if let Some(g) = rest.strip_prefix("group:") {
        let next = GroupBy::parse(Some(g));
        s.change_settings(|x| x.new_navigation.group_by = next);
        return;
    }
    if let Some(d) = rest.strip_prefix("detail:") {
        let next = RowDetails::parse(Some(d));
        s.change_settings(|x| x.new_navigation.row_details = next);
        return;
    }
    if let Some(st) = rest.strip_prefix("fstatus:").and_then(Status::parse) {
        let f = &mut super::state_mut(s).filters.status;
        if let Some(i) = f.iter().position(|x| *x == st) {
            f.remove(i);
        } else {
            f.push(st);
        }
        return;
    }
    if let Some(pk) = rest.strip_prefix("fproj:") {
        let f = &mut super::state_mut(s).filters.project;
        if let Some(i) = f.iter().position(|x| x == pk) {
            f.remove(i);
        } else {
            f.push(pk.to_owned());
        }
        return;
    }
    if let Some(sk) = rest.strip_prefix("fsrv:") {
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
        "more" => {
            tx.instant();
            s.open_settings_at(crate::settings::pages::Page::General);
        }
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

/// Sliders icon button opening the Customize sessions menu, with active filter count badge.
pub fn button(s: &App, p: &Pal, projects: Vec<NavProject>, servers: Vec<NavServer>) -> El {
    let active = super::state(s).filters.active_count();
    let open = s.popup.open_at(ANCHOR);
    let btn = el()
        .key(ANCHOR)
        .role("button")
        .label_static(t!("navigation.customize.title"))
        .help(t!("navigation.customize.title"))
        .expanded(open)
        .size(24.0, 24.0)
        .radius(4.0)
        .center()
        .focus_inset(p)
        .fill(if open { p.pressed } else { Color::TRANSPARENT })
        .hover(if open { p.pressed } else { p.hover })
        .press(p.pressed)
        .menu_button(ANCHOR, move |s: &mut App, tx: &mut Tx| {
            let menu = build_menu(s, &projects, &servers);
            popup::open(s, menu, ANCHOR, tx, |s: &mut App, picked, tx| {
                if let Some(id) = picked {
                    tx.instant();
                    handle_pick(s, id, tx);
                }
            });
        })
        .child(icon(&ic::SLIDERS, 14.0).color(if open { p.icon } else { p.icon_muted }));

    let badge = (active > 0).then(|| {
        el().key("navigation-customize-badge")
            .pin(None, Some(-2.0), Some(-2.0), None)
            .min_w(14.0)
            .h(14.0)
            .px(3.0)
            .radius(7.0)
            .fill(p.bg_accent)
            .center()
            .child(text(active.to_string()).font(BADGE_FONT).color(p.on_fill))
    });
    el().key("navigation-customize-wrap").size(24.0, 24.0).child(btn).children(badge)
}
