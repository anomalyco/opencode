//! Settings › Chat: session defaults, composer behavior, and the conversation timeline.

use std::borrow::Cow;

use opencode_i18n::{key, t};
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx, col};

use super::{header, page_with};
use crate::host::SettingsHost;
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription};
use crate::{BackgroundActivity, Choice as _, FollowUp, RevertFiles, Settings, StartIn, Worktree, change_settings, list};

const DEFAULTS: opencode_i18n::Key = key!("rune.settings.chat.section.defaults");
const COMPOSER: opencode_i18n::Key = key!("rune.settings.chat.section.composer");

fn start_in_description(st: &Settings, s: &dyn SettingsHost) -> Cow<'static, str> {
    match (st.start_in, s.server_directory()) {
        (StartIn::Directory, Some(dir)) => Cow::Owned(t!("rune.settings.newSession.startIn.directoryDescription", directory = dir)),
        (StartIn::Directory, None) => Cow::Borrowed(t!("rune.settings.newSession.startIn.directoryUnknown")),
        (StartIn::Project, _) => Cow::Borrowed(t!("rune.settings.newSession.startIn.description")),
    }
}

fn worktree_description(st: &Settings, _: &dyn SettingsHost) -> Cow<'static, str> {
    Cow::Borrowed(match st.worktree {
        Worktree::Default => t!("rune.settings.newSession.worktree.defaultDescription"),
        Worktree::New => t!("rune.settings.newSession.worktree.newDescription"),
        Worktree::LastUsed => t!("rune.settings.newSession.worktree.lastUsedDescription"),
    })
}

fn follow_up_description(_: &Settings, _: &dyn SettingsHost) -> Cow<'static, str> {
    let strokes = Bind::SubmitAlternate.strokes();
    if strokes.is_empty() {
        return Cow::Borrowed(t!("rune.settings.followUp.unbound"));
    }
    let alternate = opencode_ui::keymap::sequence::sentence(&strokes);
    Cow::Owned(t!("settings.general.row.followUpBehavior.description", keybind = alternate))
}

fn pick_worktree(host: &mut dyn SettingsHost, id: &str, _: &mut Tx) {
    let picked = Worktree::parse(Some(id));
    if host.settings().worktree == picked { return; }
    change_settings(host, |x| x.worktree = picked);
    host.sync_draft_worktree();
}

/// Session defaults: starting location, default worktree, and global permission approval.
pub(crate) const DEFAULT_PREFERENCES: &[PreferenceRow] = &[
    PreferenceRow::choice::<StartIn>(
        PreferencePage::Chat,
        PreferenceKey::new("settings-new-session-start", "settings-new-session-start-select"),
        key!("rune.settings.newSession.startIn.title"),
        RowDescription::Dynamic(start_in_description),
        |s| s.start_in.name(),
        |x, id| x.start_in = StartIn::parse(Some(id)),
    )
    .section(DEFAULTS)
    .search_description(key!("rune.settings.newSession.startIn.description"))
    .keywords("new session start project default directory folder"),
    PreferenceRow::select(
        PreferencePage::Chat,
        PreferenceKey::new("settings-new-session-worktree", "settings-new-session-worktree-select"),
        key!("rune.settings.newSession.worktree.title"),
        RowDescription::Dynamic(worktree_description),
        |_| preferences::map_options(Worktree::ALL, Worktree::name, Worktree::label),
        ChoiceCurrent::Static(|s| s.worktree.name()),
        ChoiceWrite::Host(pick_worktree),
    )
    .section(DEFAULTS)
    .search_description(key!("rune.settings.newSession.worktree.defaultDescription"))
    .keywords("worktree workspace checkout new last used")
    .visible(|st, _| st.start_in == StartIn::Project),
    PreferenceRow::switch_host(
        PreferencePage::Chat,
        PreferenceKey::new("settings-auto-accept-permissions", "auto-accept-switch"),
        key!("command.permissions.autoaccept.enable"),
        key!("settings.permissions.autoAccept.default.description"),
        |s| s.auto_accept,
        |s, on| s.set_auto_accept(on),
    )
    .section(DEFAULTS)
    .keywords("permissions approve allow auto accept default"),
];

/// Composer controls: agent picker, follow-up delivery, and background activity placement.
pub(crate) const COMPOSER_PREFERENCES: &[PreferenceRow] = &[
    PreferenceRow::switch(
        PreferencePage::Chat,
        PreferenceKey::new("settings-show-custom-agents", "show-agent"),
        key!("settings.general.row.showCustomAgents.title"),
        key!("settings.general.row.showCustomAgents.description"),
        |s| s.show_agent,
        |x, on| x.show_agent = on,
    )
    .section(COMPOSER)
    .keywords("show agent picker switcher build plan")
    .omit_search_description(),
    PreferenceRow::choice::<FollowUp>(
        PreferencePage::Chat,
        PreferenceKey::new("settings-follow-up-behavior", "settings-follow-up-behavior-select"),
        key!("settings.general.row.followUpBehavior.title"),
        RowDescription::Dynamic(follow_up_description),
        |s| s.follow_up.name(),
        |x, id| x.follow_up = FollowUp::parse(Some(id)),
    )
    .section(COMPOSER)
    .keywords("queue steer follow up")
    .omit_search_description(),
    PreferenceRow::choice::<RevertFiles>(
        PreferencePage::Chat,
        PreferenceKey::new("settings-revert-files", "settings-revert-files-select"),
        key!("rune.settings.revertFiles.title"),
        RowDescription::Static(key!("rune.settings.revertFiles.description")),
        |s| s.revert_files.name(),
        |x, id| x.revert_files = RevertFiles::parse(Some(id)),
    )
    .section(COMPOSER)
    .keywords("undo revert rollback files code keep ask"),
    PreferenceRow::choice::<BackgroundActivity>(
        PreferencePage::Chat,
        PreferenceKey::new("settings-background-activity", "settings-background-activity-select"),
        key!("settings.timeline.row.backgroundActivity.title"),
        RowDescription::Static(key!("settings.timeline.row.backgroundActivity.description")),
        |s| s.background_activity.name(),
        |x, id| x.background_activity = BackgroundActivity::parse(Some(id)),
    )
    .section(COMPOSER)
    .keywords("capsule panel subagent shell background activity position alignment hidden left center right"),
];

#[inline(never)]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let defaults = preferences::render_rows(s, p, DEFAULT_PREFERENCES);
    let composer = preferences::render_rows(s, p, COMPOSER_PREFERENCES);
    let body = col()
        .w_full()
        .gap(32.0)
        .child(super::section(
            p,
            "settings-chat-defaults",
            Some(t!("rune.settings.chat.section.defaults")),
            list(p, "settings-chat-defaults-list", super::rows(s, p, 20.0, defaults)),
        ))
        .child(super::section(
            p,
            "settings-chat-composer",
            Some(t!("rune.settings.chat.section.composer")),
            list(p, "settings-chat-composer-list", super::rows(s, p, 20.0, composer)),
        ))
        .child(super::timeline::section(s, p));
    page_with(
        p,
        "settings-chat-page",
        header(p, t!("rune.settings.tab.chat"), t!("rune.settings.chat.description")),
        body,
        true,
    )
}