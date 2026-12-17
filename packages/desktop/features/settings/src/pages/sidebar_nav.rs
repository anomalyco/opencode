//! Settings > Preferences > Navigation: Tabs or Sidebar, with the few choices the sidebar's own
//! List options menu doesn't hold (`packages/app/src/shell/navigation/settings-page.tsx`,
//! `opencode#67793`, `opencode#67795`).

use opencode_i18n::{key, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use opencode_ui::style::UI_SMALL;
use rune::{Align, El, Tx, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::host::SettingsHost;
use crate::mode_card::{Sketch, card, group};
use crate::new_navigation::{AutoArchive, NavMode, RowAction, TabPosition, toggle_row_action};
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription, map_options};
use crate::{Settings, change_settings, setting, setting_at};

const NAV_SECTION: opencode_i18n::Key = key!("navigation.page.title");

fn nav_tabs(st: &Settings, _: &dyn SettingsHost) -> bool {
    st.new_navigation.mode == NavMode::Tabs
}

fn nav_sessions(st: &Settings, _: &dyn SettingsHost) -> bool {
    st.new_navigation.mode == NavMode::Sessions
}

fn pick_mode(host: &mut dyn SettingsHost, mode: NavMode, tx: &mut Tx) {
    change_settings(host, |x| x.new_navigation.mode = mode);
    host.sync_tab_layout(tx);
}

fn pick_tab_position(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    let pos = TabPosition::parse(Some(id));
    change_settings(host, |x| x.new_navigation.tab_position = pos);
    host.sync_tab_layout(tx);
}

const TAB_POSITION: PreferenceRow = PreferenceRow::select(
    PreferencePage::General,
    PreferenceKey::new("settings-navigation-tab-position", "settings-navigation-tab-position"),
    key!("navigation.setting.tabPosition.title"),
    RowDescription::Static(key!("navigation.setting.tabPosition.description")),
    |_| map_options(&TabPosition::ALL, TabPosition::name, TabPosition::label),
    ChoiceCurrent::Static(|s| s.new_navigation.tab_position.name()),
    ChoiceWrite::Host(pick_tab_position),
)
.section(NAV_SECTION)
.keywords("top side tabs position")
.visible(nav_tabs);

const AUTO_ARCHIVE: PreferenceRow = PreferenceRow::select(
    PreferencePage::General,
    PreferenceKey::new("settings-navigation-auto-archive", "settings-navigation-auto-archive"),
    key!("navigation.setting.autoArchive.title"),
    RowDescription::Static(key!("navigation.setting.autoArchive.description")),
    |_| map_options(&AutoArchive::ALL, AutoArchive::name, AutoArchive::label),
    ChoiceCurrent::Static(|s| s.new_navigation.auto_archive.name()),
    ChoiceWrite::Setting(|x, id| x.new_navigation.auto_archive = AutoArchive::parse(Some(id))),
)
.section(NAV_SECTION)
.keywords("auto archive days inactive")
.visible(nav_sessions);

pub(crate) const PREFERENCES: &[PreferenceRow] = &[TAB_POSITION, AUTO_ARCHIVE];

fn row_actions_picker<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    const ANCHOR: &str = "settings-navigation-row-actions";
    let list = &s.settings().new_navigation.row_actions;
    let label = if list.is_empty() {
        t!("navigation.setting.rowActions.none").to_owned()
    } else {
        let cap = list.iter().map(|a| a.label().len()).sum::<usize>() + list.len().saturating_sub(1) * 2;
        let mut out = String::with_capacity(cap);
        for (i, a) in list.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(a.label());
        }
        out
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

/// Navigation rows at the top of Settings > Preferences.
pub(crate) fn rows<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Vec<(&'static str, El)> {
    let nav = &s.settings().new_navigation;
    let side = nav.tab_position == TabPosition::Side;
    let cards = NavMode::ALL.into_iter().fold(
        group("new-navigation-mode", t!("navigation.setting.mode.title")),
        |r, mode| {
            let (key, sketch) = match mode {
                NavMode::Tabs => ("new-nav-mode-tabs", if side { Sketch::Side } else { Sketch::Top }),
                NavMode::Sessions => ("new-nav-mode-sessions", Sketch::List),
            };
            r.child(
                card(p, key, mode.label(), sketch, mode == nav.mode)
                    .on_press(move |s: &mut H, tx: &mut Tx| pick_mode(s, mode, tx)),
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
        preferences::push_row(s, p, &TAB_POSITION, &mut out);
        return out;
    }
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
    preferences::push_row(s, p, &AUTO_ARCHIVE, &mut out);
    out
}
