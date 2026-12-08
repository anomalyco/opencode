//! Settings > Preferences > Navigation section while the New navigation experiment is enabled
//! (`packages/app/src/shell/navigation/settings-page.tsx`, `opencode#67793`, `opencode#67795`).

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use opencode_ui::style::UI_SMALL;
use rune::{Align, Color, El, Tx, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::select;
use crate::host::SettingsHost;
use crate::mode_card::{GAP, Sketch, card};
use crate::new_navigation::{
    AutoArchive, GroupBy, NavMode, RowAction, RowDetails, ShowCount, TabPosition, toggle_row_action,
};
use crate::{change_settings, setting, setting_at, switch};

fn pick_mode(host: &mut dyn SettingsHost, mode: NavMode, tx: &mut Tx) {
    change_settings(host, |x| x.new_navigation.mode = mode);
    host.sync_tab_layout(tx);
}

fn pick_tab_position(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    let pos = TabPosition::parse(Some(id));
    change_settings(host, |x| x.new_navigation.tab_position = pos);
    host.sync_tab_layout(tx);
}

fn pick_group_by(host: &mut dyn SettingsHost, id: &str, _tx: &mut Tx) {
    let g = GroupBy::parse(Some(id));
    change_settings(host, |x| x.new_navigation.group_by = g);
}

fn pick_row_details(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    let d = RowDetails::parse(Some(id));
    if d == RowDetails::Custom {
        host.open_navigation_layout_editor(tx);
        return;
    }
    change_settings(host, |x| x.new_navigation.row_details = d);
}

fn pick_show(host: &mut dyn SettingsHost, id: &str, _tx: &mut Tx) {
    let v = ShowCount::parse(Some(id));
    change_settings(host, |x| x.new_navigation.show = v);
}

fn pick_auto_archive(host: &mut dyn SettingsHost, id: &str, _tx: &mut Tx) {
    let v = AutoArchive::parse(Some(id));
    change_settings(host, |x| x.new_navigation.auto_archive = v);
}

fn row_actions_picker<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    const ANCHOR: &str = "settings-navigation-row-actions";
    let list = &s.settings().new_navigation.row_actions;
    let label = if list.is_empty() {
        t!("navigation.setting.rowActions.none").to_owned()
    } else {
        list.iter().map(|a| a.label()).collect::<Vec<_>>().join(", ")
    };
    let open = s.popup().open_at(ANCHOR);
    row()
        .key(ANCHOR)
        .role("button")
        .label_static(t!("navigation.setting.rowActions.title"))
        .expanded(open)
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if open { p.pressed } else { p.layer1 })
        .hover(if open { p.pressed } else { p.hover })
        .press(p.pressed)
        .focus_inset(p)
        .menu_button(ANCHOR, |s: &mut H, tx: &mut Tx| {
            let cur = s.settings().new_navigation.row_actions.clone();
            let mut menu = Menu::new(t!("navigation.setting.rowActions.title")).align(Align::End).min_width(180.0).gap(6.0);
            for act in RowAction::ALL {
                menu = menu.item(Item::new(act.name(), act.label()).checked(cur.contains(&act)));
            }
            popup::open(s, menu, ANCHOR, tx, |s: &mut H, picked, tx| {
                let Some(act) = picked.and_then(RowAction::parse) else { return };
                tx.instant();
                let next_on = !s.settings().new_navigation.row_actions.contains(&act);
                change_settings(s, |x| {
                    x.new_navigation.row_actions = toggle_row_action(&x.new_navigation.row_actions, act, next_on);
                });
            });
        })
        .child(text(label).font(UI_SMALL).color(p.text).truncate())
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted))
}

/// Rows replacing legacy Interface mode in Settings > Preferences when New navigation is on.
pub(crate) fn rows<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Vec<(&'static str, El)> {
    let nav = &s.settings().new_navigation;
    let side = nav.tab_position == TabPosition::Side;
    let cards = NavMode::ALL.into_iter().fold(
        row()
            .key("new-navigation-mode")
            .role("radiogroup")
            .label_static(t!("navigation.setting.mode.title"))
            .focus_group()
            .gap(GAP)
            .shrink()
            .min_w(0.0),
        |r, mode| {
            let (key, sketch) = match mode {
                NavMode::Tabs => ("new-nav-mode-tabs", if side { Sketch::Side } else { Sketch::Top }),
                NavMode::Sessions => ("new-nav-mode-sessions", Sketch::List),
            };
            r.child(
                card(p, key, mode.label(), sketch, mode == nav.mode)
                    .on_press_tx(move |s: &mut H, tx: &mut Tx| pick_mode(s, mode, tx)),
            )
        },
    );
    let mut out = vec![(
        "settings-navigation-mode",
        setting_at(
            p,
            "settings-navigation-mode",
            t!("navigation.setting.mode.title"),
            t!("navigation.setting.mode.description"),
            cards,
            false,
        ),
    )];
    if nav.mode == NavMode::Tabs {
        let title = t!("navigation.setting.tabPosition.title");
        let opts = TabPosition::ALL.iter().map(|v| (v.name().to_owned(), v.label().to_owned())).collect();
        let ctrl = select(s, p, "settings-navigation-tab-position", title, opts, nav.tab_position.name(), pick_tab_position);
        out.push((
            "settings-navigation-tab-position",
            setting(p, "settings-navigation-tab-position", title, t!("navigation.setting.tabPosition.description"), ctrl),
        ));
    } else {
        let servers = s.servers_inventory().into_iter().filter(|e| !s.server_is_hidden(&e.key)).count();
        let g_title = t!("navigation.setting.groupBy.title");
        let g_opts = GroupBy::for_servers(servers).into_iter().map(|v| (v.name().to_owned(), v.label().to_owned())).collect();
        let g_ctrl = select(s, p, "settings-navigation-group-by", g_title, g_opts, nav.group_by.effective(servers).name(), pick_group_by);
        out.push((
            "settings-navigation-group-by",
            setting(p, "settings-navigation-group-by", g_title, t!("navigation.setting.groupBy.description"), g_ctrl),
        ));
        let d_title = t!("navigation.setting.rowDetails.title");
        let d_opts = RowDetails::ALL.iter().map(|v| (v.name().to_owned(), v.label().to_owned())).collect();
        let d_select = select(s, p, "settings-navigation-row-details", d_title, d_opts, nav.row_details.name(), pick_row_details);
        let edit_btn = (nav.row_details == RowDetails::Custom).then(|| {
            row()
                .key("settings-navigation-edit-layout")
                .role("button")
                .label_static(t!("navigation.setting.rowDetails.edit"))
                .h(26.0)
                .px(8.0)
                .radius(6.0)
                .center()
                .fill(Color::TRANSPARENT)
                .hover(p.hover)
                .press(p.pressed)
                .focus_inset(p)
                .on_press_tx(|s: &mut H, tx: &mut Tx| s.open_navigation_layout_editor(tx))
                .child(text(t!("navigation.setting.rowDetails.edit")).font(UI_SMALL).color(p.muted))
        });
        let d_ctrl = row().gap(4.0).center_y().children(edit_btn).child(d_select);
        out.push((
            "settings-navigation-row-details",
            setting(p, "settings-navigation-row-details", d_title, t!("navigation.setting.rowDetails.description"), d_ctrl),
        ));
        let s_title = t!("navigation.setting.show.title");
        let s_opts = ShowCount::ALL.iter().map(|v| (v.name().to_owned(), v.label().to_owned())).collect();
        let s_ctrl = select(s, p, "settings-navigation-show", s_title, s_opts, nav.show.name(), pick_show);
        out.push((
            "settings-navigation-show",
            setting(p, "settings-navigation-show", s_title, t!("navigation.setting.show.description"), s_ctrl),
        ));
        out.push((
            "settings-navigation-row-actions",
            setting(
                p,
                "settings-navigation-row-actions",
                t!("navigation.setting.rowActions.title"),
                t!("navigation.setting.rowActions.description"),
                row_actions_picker(s, p),
            ),
        ));
        out.push((
            "settings-navigation-subagents",
            setting(
                p,
                "settings-navigation-subagents",
                t!("navigation.setting.subagents.title"),
                t!("navigation.setting.subagents.description"),
                switch(p, "navigation-subagents-switch", nav.subagents)
                    .on_press(|s: &mut H| change_settings(s, |x| x.new_navigation.subagents = !x.new_navigation.subagents)),
            ),
        ));
        out.push((
            "settings-navigation-archived",
            setting(
                p,
                "settings-navigation-archived",
                t!("navigation.setting.archived.title"),
                t!("navigation.setting.archived.description"),
                switch(p, "navigation-archived-switch", nav.archived)
                    .on_press(|s: &mut H| change_settings(s, |x| x.new_navigation.archived = !x.new_navigation.archived)),
            ),
        ));
        out.push((
            "settings-navigation-runningAtBottom",
            setting(
                p,
                "settings-navigation-runningAtBottom",
                t!("navigation.setting.runningAtBottom.title"),
                t!("navigation.setting.runningAtBottom.description"),
                switch(p, "navigation-running-bottom-switch", nav.running_at_bottom)
                    .on_press(|s: &mut H| change_settings(s, |x| x.new_navigation.running_at_bottom = !x.new_navigation.running_at_bottom)),
            ),
        ));
        let a_title = t!("navigation.setting.autoArchive.title");
        let a_opts = AutoArchive::ALL.iter().map(|v| (v.name().to_owned(), v.label().to_owned())).collect();
        let a_ctrl = select(s, p, "settings-navigation-auto-archive", a_title, a_opts, nav.auto_archive.name(), pick_auto_archive);
        out.push((
            "settings-navigation-auto-archive",
            setting(p, "settings-navigation-auto-archive", a_title, t!("navigation.setting.autoArchive.description"), a_ctrl),
        ));
    }
    out
}
