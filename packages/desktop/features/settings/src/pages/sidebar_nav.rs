//! Settings > Preferences > Navigation section while the New navigation experiment is enabled
//! (`packages/app/src/shell/navigation/settings-page.tsx`, `opencode#67793`, `opencode#67795`).

use opencode_i18n::{key, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use opencode_ui::style::UI_SMALL;
use opencode_ui::widgets;
use rune::{Align, El, Key, TextEdit, Tx, icon, row, text};
use rune_kit::{ButtonVariant, Select};
use rune_theme_opencode::icons as ic;

use super::select;
use crate::host::SettingsHost;
use crate::mode_card::{Sketch, card, group};
use crate::new_navigation::{
    AutoArchive, GroupBy, NavMode, RowAction, RowDetails, SHOW_DAYS_MAX, SHOW_DAYS_MIN, ShowWindow, TabPosition,
    clamp_show_days, toggle_row_action_for,
};
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription, map_options};
use std::borrow::Cow;

use crate::{Choice as _, SessionBrowser, Settings, change_settings, setting, setting_at};

const NAV_SECTION: opencode_i18n::Key = key!("navigation.page.title");

fn nav_tabs(st: &Settings, _: &dyn SettingsHost) -> bool {
    st.new_navigation.mode == NavMode::Tabs
}

fn nav_sessions(st: &Settings, _: &dyn SettingsHost) -> bool {
    st.new_navigation.mode == NavMode::Sessions
}

fn experimental_sessions(st: &Settings, host: &dyn SettingsHost) -> bool {
    st.new_navigation.enabled && nav_sessions(st, host)
}

fn group_by_options(s: &dyn SettingsHost) -> Vec<(String, String)> {
    let servers = s.eligible_server_count();
    map_options(&GroupBy::for_servers(servers), GroupBy::name, GroupBy::label)
}

fn current_group_by(s: &dyn SettingsHost) -> &str {
    let current = s.settings().new_navigation.group_by;
    if current == GroupBy::Server {
        current.effective(s.eligible_server_count()).name()
    } else {
        current.name()
    }
}

fn pick_mode(host: &mut dyn SettingsHost, mode: NavMode, tx: &mut Tx) {
    commit_show_days_on_leave(host);
    change_settings(host, |x| x.new_navigation.mode = mode);
    host.sync_tab_layout(tx);
}

fn pick_tab_position(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    let pos = TabPosition::parse(Some(id));
    change_settings(host, |x| x.new_navigation.tab_position = pos);
    host.sync_tab_layout(tx);
}

fn session_browser_description(st: &Settings, _: &dyn SettingsHost) -> Cow<'static, str> {
    Cow::Borrowed(match st.session_browser {
        SessionBrowser::Search => t!("rune.settings.sessionBrowser.searchDescription"),
        SessionBrowser::Home => t!("rune.settings.sessionBrowser.homeDescription"),
    })
}

fn pick_session_browser(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    change_settings(host, |x| x.session_browser = SessionBrowser::parse(Some(id)));
    host.sync_session_browser(tx);
}

fn pick_row_details(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    let d = RowDetails::parse(Some(id));
    if d == RowDetails::Custom {
        host.open_navigation_layout_editor("settings-navigation-row-details-trigger", tx);
        return;
    }
    change_settings(host, |x| x.new_navigation.row_details = d);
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

const SESSION_BROWSER: PreferenceRow = PreferenceRow::select(
    PreferencePage::General,
    PreferenceKey::new("settings-session-browser", "settings-session-browser-select"),
    key!("rune.settings.sessionBrowser.title"),
    RowDescription::Dynamic(session_browser_description),
    |_| map_options(SessionBrowser::ALL, SessionBrowser::name, SessionBrowser::label),
    ChoiceCurrent::Static(|s| s.session_browser.name()),
    ChoiceWrite::Host(pick_session_browser),
)
.section(NAV_SECTION)
.search_description(key!("rune.settings.sessionBrowser.homeDescription"))
.keywords("session browser home all sessions search projects servers overview");

const GROUP_BY: PreferenceRow = PreferenceRow::select(
    PreferencePage::General,
    PreferenceKey::new("settings-navigation-group-by", "settings-navigation-group-by"),
    key!("navigation.setting.groupBy.title"),
    RowDescription::Static(key!("navigation.setting.groupBy.description")),
    group_by_options,
    ChoiceCurrent::Borrowed(current_group_by),
    ChoiceWrite::Setting(|x, id| x.new_navigation.group_by = GroupBy::parse(Some(id))),
)
.section(NAV_SECTION)
.keywords("group status project date")
.visible(experimental_sessions);

/// Syncs the Custom days input text with the saved `show_days` value.
pub(crate) fn sync_show_days_field(s: &mut dyn SettingsHost) {
    let saved = s.settings().new_navigation.show_days.to_string();
    let field = &mut s.settings_pages_mut().nav_show_days;
    if field.text != saved {
        let focused = field.focused;
        *field = TextEdit::new(&saved);
        field.focused = focused;
    }
}

fn show_days_changed(s: &mut dyn SettingsHost, tx: &mut Tx) {
    let raw = s.settings_pages().nav_show_days.text.as_str();
    let filtered: String = raw.chars().filter(char::is_ascii_digit).take(3).collect();
    if filtered != raw {
        let focused = s.settings_pages().nav_show_days.focused;
        let field = &mut s.settings_pages_mut().nav_show_days;
        *field = TextEdit::new(&filtered);
        field.focused = focused;
    }
    if let Ok(days) = filtered.parse::<u16>()
        && (SHOW_DAYS_MIN..=SHOW_DAYS_MAX).contains(&days)
        && s.settings().new_navigation.show_days != days
    {
        change_settings(s, |x| x.new_navigation.show_days = days);
    }
    tx.instant();
}

fn commit_show_days(s: &mut dyn SettingsHost) {
    let raw = s.settings_pages().nav_show_days.text.trim();
    if let Ok(days) = raw.parse::<i64>() {
        let clamped = clamp_show_days(days);
        if s.settings().new_navigation.show_days != clamped {
            change_settings(s, |x| x.new_navigation.show_days = clamped);
        }
    }
    sync_show_days_field(s);
}

/// Flushes an uncommitted Custom days input when leaving Preferences or closing Settings.
pub fn commit_show_days_on_leave(s: &mut dyn SettingsHost) {
    if experimental_sessions(s.settings(), s) && s.settings().new_navigation.show == ShowWindow::Custom {
        commit_show_days(s);
    }
}

fn pick_show(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    commit_show_days_on_leave(host);
    let show = ShowWindow::parse(Some(id));
    change_settings(host, |x| x.new_navigation.show = show);
    if show == ShowWindow::Custom {
        sync_show_days_field(host);
    }
}

fn show_days_input<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let edit = &s.settings_pages().nav_show_days;
    let mut box_el = row()
        .key("settings-navigation-show-days")
        .w(96.0)
        .h(28.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .border(0.5, p.border_muted)
        .fill(p.layer2)
        .child(
            opencode_ui::style::field(edit, UI_SMALL)
                .key("settings-navigation-show-days-input")
                .single_line()
                .spellcheck(false)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .color(p.text)
                .caret(p.text, p.selection)
                .selection_style(p.field_selection)
                .label(t!("navigation.setting.show.days.title"))
                .on_edit(|s: &mut H| &mut s.settings_pages_mut().nav_show_days)
                .on_input_change(|s: &mut H, tx: &mut Tx| show_days_changed(s, tx))
                .on_input_key(|s: &mut H, ev, tx| {
                    if ev.key == Key::Enter {
                        commit_show_days(s);
                        tx.instant();
                        tx.blur();
                        true
                    } else {
                        false
                    }
                })
                .on_focus_change(|s: &mut H, focused, tx: &mut Tx| {
                    if !focused {
                        commit_show_days(s);
                        tx.instant();
                    }
                }),
        )
        .child(text(t!("navigation.setting.show.days.unit")).font(UI_SMALL).color(p.faint));
    if edit.focused {
        box_el = box_el.box_shadow(rune::Shadow { spread: 1.0, color: p.v2.border_focus, inset: true, ..rune::Shadow::default() });
    }
    box_el
}

const SUBAGENTS: PreferenceRow = PreferenceRow::switch(
    PreferencePage::General,
    PreferenceKey::new("settings-navigation-subagents", "navigation-subagents-switch"),
    key!("navigation.setting.subagents.title"),
    key!("navigation.setting.subagents.description"),
    |s| s.new_navigation.subagents,
    |x, on| x.new_navigation.subagents = on,
)
.section(NAV_SECTION)
.keywords("subagents children nested")
.visible(experimental_sessions);

const ARCHIVED: PreferenceRow = PreferenceRow::switch(
    PreferencePage::General,
    PreferenceKey::new("settings-navigation-archived", "navigation-archived-switch"),
    key!("navigation.setting.archived.title"),
    key!("navigation.setting.archived.description"),
    |s| s.new_navigation.archived,
    |x, on| x.new_navigation.archived = on,
)
.section(NAV_SECTION)
.keywords("archived hidden sessions")
.visible(experimental_sessions);

const RUNNING_AT_BOTTOM: PreferenceRow = PreferenceRow::switch(
    PreferencePage::General,
    PreferenceKey::new("settings-navigation-runningAtBottom", "navigation-running-bottom-switch"),
    key!("navigation.setting.runningAtBottom.title"),
    key!("navigation.setting.runningAtBottom.description"),
    |s| s.new_navigation.running_at_bottom,
    |x, on| x.new_navigation.running_at_bottom = on,
)
.section(NAV_SECTION)
.keywords("running working bottom shelf")
.visible(experimental_sessions);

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

const SESSIONS_TAIL: &[PreferenceRow] = &[SUBAGENTS, ARCHIVED, RUNNING_AT_BOTTOM, AUTO_ARCHIVE];

pub(crate) const PREFERENCES: &[PreferenceRow] = &[
    TAB_POSITION,
    SESSION_BROWSER,
    // Search caches row visibility. These mutually exclusive entries invalidate the
    // Server keyword when the second eligible server signs in or out.
    GROUP_BY.visible(|st, s| experimental_sessions(st, s) && s.eligible_server_count() < 2),
    GROUP_BY
        .keywords("group status project date server")
        .visible(|st, s| experimental_sessions(st, s) && s.eligible_server_count() >= 2),
    SUBAGENTS,
    ARCHIVED,
    RUNNING_AT_BOTTOM,
    AUTO_ARCHIVE,
];

const ANCHOR: &str = "settings-navigation-row-actions";

fn actions_menu(s: &dyn SettingsHost) -> Menu {
    let nav = &s.settings().new_navigation;
    let mut menu = Menu::new(t!("navigation.setting.rowActions.title")).align(Align::End).min_width(180.0).gap(6.0);
    for &act in RowAction::display_order(nav.enabled) {
        menu = menu.item(Item::new(act.name(), act.label()).checked(nav.row_actions.contains(&act)));
    }
    menu
}

fn toggle_action(s: &mut dyn SettingsHost, act: RowAction) {
    change_settings(s, |x| {
        let nav = &mut x.new_navigation;
        let on = !nav.row_actions.contains(&act);
        nav.row_actions = toggle_row_action_for(&nav.row_actions, act, on, nav.enabled);
    });
}

fn open_actions<H: SettingsHost + PopupHost + 'static>(s: &mut H, tx: &mut Tx) {
    let menu = actions_menu(s);
    if s.settings().new_navigation.enabled {
        popup::open_multi(s, (menu, Box::new(|_, _, _| {})), ANCHOR, tx, |s, id, _| {
            toggle_action(s, RowAction::parse(id)?);
            Some((actions_menu(s), Box::new(|_, _, _| {})))
        });
        return;
    }
    popup::open(s, menu, ANCHOR, tx, |s: &mut H, picked, tx| {
        let Some(act) = picked.and_then(RowAction::parse) else { return };
        tx.instant();
        toggle_action(s, act);
    });
}

fn row_actions_picker<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let nav = &s.settings().new_navigation;
    let list = &nav.row_actions;
    let label = if list.is_empty() {
        t!("navigation.setting.rowActions.none").to_owned()
    } else {
        let cap = list.iter().map(|a| a.label().len()).sum::<usize>() + list.len().saturating_sub(1) * 2;
        let mut out = String::with_capacity(cap);
        let selected = RowAction::display_order(nav.enabled).iter().copied().filter(|a| list.contains(a));
        for (i, a) in selected.enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(a.label());
        }
        out
    };
    let open = s.popup().open_at(ANCHOR);
    if nav.enabled {
        // RowActionsPicker uses the inline select face over a checkbox menu.
        return Select::new(ANCHOR, &[label.as_str()])
            .current(Some(&label))
            .label(t!("navigation.setting.rowActions.title").to_owned())
            .open(open)
            .trigger(&kit(p))
            .key(ANCHOR)
            .role("button")
            .menu_button(ANCHOR, open_actions::<H>);
    }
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
        .menu_button(ANCHOR, open_actions::<H>)
        .child(text(label).font(UI_SMALL).color(p.text).truncate())
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted))
}

/// The default layout keeps the basic rows in General. The experiment has its own card.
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
        preferences::push_row(s, p, &SESSION_BROWSER, &mut out);
        return out;
    }
    preferences::push_row(s, p, &SESSION_BROWSER, &mut out);
    if nav.enabled {
        preferences::push_row(s, p, &GROUP_BY, &mut out);
        let d_title = t!("navigation.setting.rowDetails.title");
        let d_opts = map_options(&RowDetails::ALL, RowDetails::name, RowDetails::label);
        let d_select = select(s, p, "settings-navigation-row-details", d_title, d_opts, nav.row_details.name(), pick_row_details);
        #[allow(deprecated)] // ButtonSize::Small matches button-v2 small (24 pt, 9 pt inset).
        let edit_btn = (nav.row_details == RowDetails::Custom).then(|| {
            widgets::button(t!("navigation.setting.rowDetails.edit"), ButtonVariant::Ghost)
                .size(rune_kit::ButtonSize::Small)
                .on_press(|s: &mut H, tx: &mut Tx| s.open_navigation_layout_editor("settings-navigation-edit-layout", tx))
                .build(&kit(p))
                .key("settings-navigation-edit-layout")
        });
        let d_ctrl = row().gap(4.0).center_y().children(edit_btn).child(d_select);
        out.push((
            "settings-navigation-row-details",
            setting(p, "settings-navigation-row-details", d_title, t!("navigation.setting.rowDetails.description"), d_ctrl),
        ));
        let show_title = t!("navigation.setting.show.title");
        let show_opts = map_options(&ShowWindow::ALL, ShowWindow::name, ShowWindow::label);
        let show_select = select(s, p, "settings-navigation-show", show_title, show_opts, nav.show.name(), pick_show);
        let show_days = (nav.show == ShowWindow::Custom).then(|| show_days_input(s, p));
        let show_ctrl = row().gap(8.0).center_y().children(show_days).child(show_select);
        out.push((
            "settings-navigation-show",
            setting(p, "settings-navigation-show", show_title, t!("navigation.setting.show.description"), show_ctrl),
        ));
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
    preferences::push_rows(s, p, SESSIONS_TAIL, &mut out);
    out
}
