//! Settings › Notifications (`settings/notifications/notifications.tsx`): Desktop notifications
//! (Agent, Permissions, Questions, Errors) and Sound effects (a sound or None for each, and the
//! interface's sounds).

use opencode_i18n::{key, t};
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, col};

use super::{header, page_with};
use crate::host::SettingsHost;
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription};
use crate::prefs;
use crate::types::NotifyKind;
use crate::{change_settings, list};

const NOTIFICATIONS: opencode_i18n::Key = key!("settings.general.section.notifications");
const SOUNDS: opencode_i18n::Key = key!("settings.general.section.sounds");

fn preview_sound(s: &mut dyn SettingsHost, id: &str) {
    if id != "none" {
        s.play_sound(id);
    }
}

fn sound_options(_: &dyn SettingsHost) -> Vec<(String, String)> {
    std::iter::once(("none".to_owned(), t!("sound.option.none").to_owned()))
        .chain(prefs::SOUNDS.iter().map(|(id, l)| ((*id).to_owned(), opencode_i18n::I18N.text(*l).to_owned())))
        .collect()
}

fn agent_sound(s: &dyn SettingsHost) -> &str { s.settings().sounds.agent.as_deref().unwrap_or("none") }
fn permissions_sound(s: &dyn SettingsHost) -> &str { s.settings().sounds.permissions.as_deref().unwrap_or("none") }
fn questions_sound(s: &dyn SettingsHost) -> &str { s.settings().sounds.questions.as_deref().unwrap_or("none") }
fn errors_sound(s: &dyn SettingsHost) -> &str { s.settings().sounds.errors.as_deref().unwrap_or("none") }

/// Picks sound `id` (or none) for an event and plays it, as Desktop previews a pick.
fn set_sound(s: &mut dyn SettingsHost, which: fn(&mut prefs::Sounds) -> &mut Option<String>, id: &str) {
    let value = (id != "none").then(|| id.to_owned());
    change_settings(s, |x| *which(&mut x.sounds) = value.clone());
    if let Some(id) = value {
        s.play_sound(&id);
    }
}

pub(crate) const NOTIFY_PREFERENCES: &[PreferenceRow] = &[
    PreferenceRow::switch(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-notifications-agent", "notify-agent"),
        key!("settings.general.notifications.agent.title"),
        key!("settings.general.notifications.agent.description"),
        |s| s.notify.get(NotifyKind::Agent),
        |x, on| x.notify.set(NotifyKind::Agent, on),
    )
    .section(NOTIFICATIONS)
    .keywords("desktop notifications agent"),
    PreferenceRow::switch(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-notifications-permissions", "notify-permissions"),
        key!("settings.general.notifications.permissions.title"),
        key!("settings.general.notifications.permissions.description"),
        |s| s.notify.get(NotifyKind::Permission),
        |x, on| x.notify.set(NotifyKind::Permission, on),
    )
    .section(NOTIFICATIONS)
    .keywords("desktop notifications permissions"),
    PreferenceRow::switch(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-notifications-questions", "notify-questions"),
        key!("settings.general.notifications.questions.title"),
        key!("settings.general.notifications.questions.description"),
        |s| s.notify.get(NotifyKind::Question),
        |x, on| x.notify.set(NotifyKind::Question, on),
    )
    .section(NOTIFICATIONS)
    .keywords("desktop notifications questions mcp elicitation input"),
    PreferenceRow::switch(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-notifications-errors", "notify-errors"),
        key!("settings.general.notifications.errors.title"),
        key!("settings.general.notifications.errors.description"),
        |s| s.notify.get(NotifyKind::Error),
        |x, on| x.notify.set(NotifyKind::Error, on),
    )
    .section(NOTIFICATIONS)
    .keywords("desktop notifications errors"),
];

pub(crate) const SOUND_PREFERENCES: &[PreferenceRow] = &[
    PreferenceRow::select(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-sounds-agent", "settings-sounds-agent-select"),
        key!("settings.general.sounds.agent.title"),
        RowDescription::Static(key!("settings.general.sounds.agent.description")),
        sound_options,
        ChoiceCurrent::Borrowed(agent_sound),
        ChoiceWrite::Host(|s, id, _| set_sound(s, |x| &mut x.agent, id)),
    )
    .section(SOUNDS)
    .keywords("sound audio agent")
    .preview(preview_sound),
    PreferenceRow::select(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-sounds-permissions", "settings-sounds-permissions-select"),
        key!("settings.general.sounds.permissions.title"),
        RowDescription::Static(key!("settings.general.sounds.permissions.description")),
        sound_options,
        ChoiceCurrent::Borrowed(permissions_sound),
        ChoiceWrite::Host(|s, id, _| set_sound(s, |x| &mut x.permissions, id)),
    )
    .section(SOUNDS)
    .keywords("sound audio permissions")
    .preview(preview_sound),
    PreferenceRow::select(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-sounds-questions", "settings-sounds-questions-select"),
        key!("settings.general.sounds.questions.title"),
        RowDescription::Static(key!("settings.general.sounds.questions.description")),
        sound_options,
        ChoiceCurrent::Borrowed(questions_sound),
        ChoiceWrite::Host(|s, id, _| set_sound(s, |x| &mut x.questions, id)),
    )
    .section(SOUNDS)
    .keywords("sound audio questions mcp elicitation input")
    .preview(preview_sound),
    PreferenceRow::select(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-sounds-errors", "settings-sounds-errors-select"),
        key!("settings.general.sounds.errors.title"),
        RowDescription::Static(key!("settings.general.sounds.errors.description")),
        sound_options,
        ChoiceCurrent::Borrowed(errors_sound),
        ChoiceWrite::Host(|s, id, _| set_sound(s, |x| &mut x.errors, id)),
    )
    .section(SOUNDS)
    .keywords("sound audio errors")
    .preview(preview_sound),
    PreferenceRow::switch(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-sounds-interface", "sounds-interface-switch"),
        key!("settings.general.sounds.interface.title"),
        key!("settings.general.sounds.interface.description"),
        |s| s.sounds.interface,
        |x, on| x.sounds.interface = on,
    )
    .section(SOUNDS)
    .keywords("sound audio interface effects wordmark logo"),
];

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let notify = preferences::render_rows(s, p, NOTIFY_PREFERENCES);
    let sounds = preferences::render_rows(s, p, SOUND_PREFERENCES);
    let body = col()
        .w_full()
        .gap(32.0)
        .child(super::section(p, "settings-notifications-section", Some(t!("settings.general.section.notifications")), list(p, "notifications-list", super::rows(s, p, 20.0, notify))))
        .child(super::section(p, "settings-sounds-section", Some(t!("settings.general.section.sounds")), list(p, "sounds-list", super::rows(s, p, 20.0, sounds))));
    page_with(p, "settings-notifications-page", header(p, t!("settings.tab.notifications"), t!("settings.notifications.description")), body, true)
}
