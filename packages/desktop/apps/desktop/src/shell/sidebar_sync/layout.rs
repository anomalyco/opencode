//! The List options in the shared sidebar: Tabs or the Sidebar, its order and grouping, and what
//! its rows show. The window's settings stay what the lists read.

use std::collections::BTreeMap;

use opencode_feature_settings::new_navigation::{GroupBy, HideAction, ManualGroupBy, NavMode, NavigationSettings, RowAction, SidebarSort, toggle_row_action};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use serde_json::{Value, json};

use super::{Shared, with_shared};
use crate::App;

/// Each setting's shared name and value.
fn values(nav: &NavigationSettings) -> Vec<(&'static str, Value)> {
    let action = |action| nav.row_actions.contains(&action);
    let hide = if action(RowAction::HideUntilReply) { nav.hide_action.name() } else { "off" };
    vec![
        ("main/layout", json!(if nav.mode == NavMode::Sessions { "sidebar" } else { "tabs" })),
        ("main/sort", json!(nav.sidebar_sort.name())),
        ("recent/group", json!(nav.group_by.name())),
        ("manual/group", json!(nav.manual_group_by.name())),
        ("row/time", json!(nav.show_time)),
        ("row/project", json!(nav.show_project)),
        ("row/server", json!(nav.show_server)),
        ("row/count", json!(nav.show_count)),
        ("row/pin-button", json!(action(RowAction::Pin))),
        ("row/read-button", json!(action(RowAction::MarkRead))),
        ("row/hide-button", json!(hide)),
    ]
}

/// Takes a shared setting. A choice this app doesn't have reads as its default, and a setting it
/// doesn't have is ignored.
fn take(nav: &mut NavigationSettings, name: &str, value: &Value) {
    let text = value.as_str();
    let on = value.as_bool().unwrap_or_default();
    let mut action = |action, on| nav.row_actions = toggle_row_action(&nav.row_actions, action, on);
    match name {
        "main/layout" => nav.mode = if text == Some("sidebar") { NavMode::Sessions } else { NavMode::Tabs },
        "main/sort" => nav.sidebar_sort = SidebarSort::parse(text),
        "recent/group" => nav.group_by = GroupBy::parse(text),
        "manual/group" => nav.manual_group_by = ManualGroupBy::parse(text),
        "row/time" => nav.show_time = on,
        "row/project" => nav.show_project = on,
        "row/server" => nav.show_server = on,
        "row/count" => nav.show_count = on,
        "row/pin-button" => action(RowAction::Pin, on),
        "row/read-button" => action(RowAction::MarkRead, on),
        "row/hide-button" => {
            action(RowAction::HideUntilReply, text != Some("off"));
            if text != Some("off") {
                nav.hide_action = HideAction::parse(text);
            }
        }
        _ => {}
    }
}

/// `nav` with the shared settings in place of its own.
fn with_settings(nav: &NavigationSettings, settings: &BTreeMap<String, Value>) -> NavigationSettings {
    let mut nav = nav.clone();
    for (name, value) in settings {
        take(&mut nav, name, value);
    }
    nav
}

impl Shared {
    fn set_setting(&mut self, name: &str, value: &Value, now: i64) {
        for (server, change) in opencode_sidebar::set_setting(&self.copies(), name, value, now) {
            self.edit(&ServerKey::new(&server), vec![change]);
        }
    }
}

/// The window changed its settings, which were `before`.
pub fn changed(s: &App, before: &NavigationSettings) {
    let after = values(&s.settings.new_navigation);
    with_shared(|shared| {
        // Compared as this app reads them: `follow` changes the settings too, and a choice this app
        // doesn't have, which it shows as the default, must stay in the shared sidebar.
        let there = values(&with_settings(before, &opencode_sidebar::settings(&shared.copies())));
        for (((name, value), (_, was)), (_, there)) in after.into_iter().zip(values(before)).zip(there) {
            if value != was && value != there {
                shared.set_setting(name, &value, *s.now_ms);
            }
        }
    });
}

/// The first time a server is followed: settings that aren't the default and that the shared
/// sidebar lacks go in, as older than any choice made since. An app nobody has set up says nothing.
pub(super) fn join(s: &App) {
    let own = values(&s.settings.new_navigation);
    with_shared(|shared| {
        let there = opencode_sidebar::settings(&shared.copies());
        for ((name, value), (_, default)) in own.into_iter().zip(values(&NavigationSettings::default())) {
            if value != default && !there.contains_key(name) {
                shared.set_setting(name, &value, 1);
            }
        }
    });
}

/// Shows the shared settings in the window. Whether anything changed.
pub(super) fn follow(s: &mut App, tx: &mut Tx) -> bool {
    let Some(shared) = with_shared(|shared| opencode_sidebar::settings(&shared.copies())) else { return false };
    let nav = with_settings(&s.settings.new_navigation, &shared);
    if nav == s.settings.new_navigation {
        return false;
    }
    let before = (*s.settings).clone();
    s.change_settings(|settings| settings.new_navigation = nav);
    s.apply_settings_diff(&before, tx);
    true
}
