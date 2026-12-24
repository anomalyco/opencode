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

fn set_notify(s: &mut dyn SettingsHost, kind: NotifyKind, on: bool) {
    let enabling = on && !s.settings().notify.get(kind);
    change_settings(s, |x| x.notify.set(kind, on));
    if enabling {
        s.request_notification_permission();
    }
}

const fn notify_row(
    target: &'static str,
    control: &'static str,
    title: opencode_i18n::Key,
    description: opencode_i18n::Key,
    get: fn(&crate::Settings) -> bool,
    write: fn(&mut dyn SettingsHost, bool),
    keywords: &'static str,
) -> PreferenceRow {
    PreferenceRow::switch_host(
        PreferencePage::Notifications,
        PreferenceKey::new(target, control),
        title,
        description,
        get,
        write,
    )
    .section(NOTIFICATIONS)
    .keywords(keywords)
}

const fn sound_row(
    target: &'static str,
    control: &'static str,
    title: opencode_i18n::Key,
    description: opencode_i18n::Key,
    current: fn(&dyn SettingsHost) -> &str,
    write: fn(&mut dyn SettingsHost, &str, &mut rune::Tx),
    keywords: &'static str,
) -> PreferenceRow {
    PreferenceRow::select(
        PreferencePage::Notifications,
        PreferenceKey::new(target, control),
        title,
        RowDescription::Static(description),
        sound_options,
        ChoiceCurrent::Borrowed(current),
        ChoiceWrite::Host(write),
    )
    .section(SOUNDS)
    .keywords(keywords)
    .preview(preview_sound)
}

pub(crate) const NOTIFY_PREFERENCES: &[PreferenceRow] = &[
    notify_row(
        "settings-notifications-agent",
        "notify-agent",
        key!("settings.general.notifications.agent.title"),
        key!("settings.general.notifications.agent.description"),
        |s| s.notify.get(NotifyKind::Agent),
        |s, on| set_notify(s, NotifyKind::Agent, on),
        "desktop notifications agent",
    ),
    notify_row(
        "settings-notifications-permissions",
        "notify-permissions",
        key!("settings.general.notifications.permissions.title"),
        key!("settings.general.notifications.permissions.description"),
        |s| s.notify.get(NotifyKind::Permission),
        |s, on| set_notify(s, NotifyKind::Permission, on),
        "desktop notifications permissions",
    ),
    notify_row(
        "settings-notifications-questions",
        "notify-questions",
        key!("settings.general.notifications.questions.title"),
        key!("settings.general.notifications.questions.description"),
        |s| s.notify.get(NotifyKind::Question),
        |s, on| set_notify(s, NotifyKind::Question, on),
        "desktop notifications questions mcp elicitation input",
    ),
    notify_row(
        "settings-notifications-errors",
        "notify-errors",
        key!("settings.general.notifications.errors.title"),
        key!("settings.general.notifications.errors.description"),
        |s| s.notify.get(NotifyKind::Error),
        |s, on| set_notify(s, NotifyKind::Error, on),
        "desktop notifications errors",
    ),
    PreferenceRow::switch(
        PreferencePage::Notifications,
        PreferenceKey::new("settings-notifications-previews", "notify-previews"),
        key!("rune.settings.notifications.previews.title"),
        key!("rune.settings.notifications.previews.description"),
        |s| s.notify.previews,
        |x, on| x.notify.previews = on,
    )
    .section(NOTIFICATIONS)
    .keywords("desktop notifications message previews reply error privacy screen share"),
];

pub(crate) const SOUND_PREFERENCES: &[PreferenceRow] = &[
    sound_row("settings-sounds-agent", "settings-sounds-agent-select", key!("settings.general.sounds.agent.title"), key!("settings.general.sounds.agent.description"), agent_sound, |s, id, _| set_sound(s, |x| &mut x.agent, id), "sound audio agent"),
    sound_row("settings-sounds-permissions", "settings-sounds-permissions-select", key!("settings.general.sounds.permissions.title"), key!("settings.general.sounds.permissions.description"), permissions_sound, |s, id, _| set_sound(s, |x| &mut x.permissions, id), "sound audio permissions"),
    sound_row("settings-sounds-questions", "settings-sounds-questions-select", key!("settings.general.sounds.questions.title"), key!("settings.general.sounds.questions.description"), questions_sound, |s, id, _| set_sound(s, |x| &mut x.questions, id), "sound audio questions mcp elicitation input"),
    sound_row("settings-sounds-errors", "settings-sounds-errors-select", key!("settings.general.sounds.errors.title"), key!("settings.general.sounds.errors.description"), errors_sound, |s, id, _| set_sound(s, |x| &mut x.errors, id), "sound audio errors"),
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
