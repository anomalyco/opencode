//! List options menu for New navigation's Sessions sidebar
//! (`packages/app/src/shell/navigation/view-menu.tsx`, `opencode#68927`).

use opencode_feature_settings::new_navigation::{GroupBy, RowDetails, ShowWindow};
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use rune::{Align, Color, El, Tx, el, icon};
use rune_theme_opencode::icons as ic;

use crate::App;

const ANCHOR: &str = "navigation-view";

fn build_menu(s: &App) -> Menu {
    let nav = &s.settings.new_navigation;
    let servers = crate::servers::registry::visible(s).len();
    let eff_group = nav.group_by.effective(servers);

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
        super::layout_editor::open(s, tx);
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
            let menu = build_menu(s);
            popup::open_drawn(s, menu, ANCHOR.to_owned(), tx, |s: &mut App, picked, tx| {
                if let Some(id) = picked {
                    tx.instant();
                    handle_pick(s, id, tx);
                }
            });
        })
        .child(icon(&ic::SLIDERS, 14.0).color(if open { p.icon } else { p.icon_muted }))
}
