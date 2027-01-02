//! Settings › Experimental: preview toggles grouped by area, plus the host's Developer section
//! (`Rewind`). `PREFERENCES` stays a single flat slice so the live Knobs panel keeps mirroring
//! every client-side flag automatically.

use opencode_i18n::{key, t};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, col};

use super::{header, page_with};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
#[cfg(not(target_arch = "wasm32"))]
use crate::preferences::RowDescription;
use crate::preferences::{self, PreferenceKey, PreferencePage, PreferenceRow};
#[cfg(not(target_arch = "wasm32"))]
use crate::{Choice as _, DictationFeedback};
use crate::{Settings, list};

const SEC_CHAT: opencode_i18n::Key = key!("rune.settings.tab.chat");
const SEC_NAV: opencode_i18n::Key = key!("rune.settings.experimental.section.navigation");
const SEC_TOOLS: opencode_i18n::Key = key!("rune.settings.experimental.section.modelsTools");

/// Explicit save state machine for a server-backed boolean feature-flag toggle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ServerFlagState {
    #[default]
    Idle,
    Saving {
        server: ServerKey,
        optimistic: bool,
    },
}

pub enum ServerFlagEvent {
    Toggle { server: ServerKey, value: bool },
    Saved { server: ServerKey },
}

pub fn step_server_flag(state: &mut ServerFlagState, event: ServerFlagEvent) {
    match event {
        ServerFlagEvent::Toggle { server, value } => {
            *state = ServerFlagState::Saving { server, optimistic: value };
        }
        ServerFlagEvent::Saved { server } => {
            if matches!(state, ServerFlagState::Saving { server: s, .. } if *s == server) {
                *state = ServerFlagState::Idle;
            }
        }
    }
}

/// MCP Apps run on native desktop only, when the active server can be configured.
pub fn mcp_apps_visible(s: &dyn SettingsHost) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.can_write() && s.mcp_apps_flag(&s.active_server_key()).is_some()
    }
}

fn mcp_apps_checked(s: &dyn SettingsHost, server: &ServerKey) -> bool {
    if let ServerFlagState::Saving { server: saving, optimistic } = &s.settings_pages().mcp_apps
        && *saving == *server
    {
        return *optimistic;
    }
    s.mcp_apps_flag(server) == Some(true)
}

fn toggle_mcp_apps(host: &mut dyn SettingsHost) {
    if !host.can_write() {
        return;
    }
    let server = host.active_server_key();
    let next = !mcp_apps_checked(host, &server);
    step_server_flag(
        &mut host.settings_pages_mut().mcp_apps,
        ServerFlagEvent::Toggle { server: server.clone(), value: next },
    );
    host.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::SetMcpApps { key: server, value: next },
    });
}

#[allow(clippy::too_many_arguments)]
const fn exp_switch(
    section: opencode_i18n::Key,
    target: &'static str,
    control: &'static str,
    title: opencode_i18n::Key,
    description: opencode_i18n::Key,
    get: fn(&Settings) -> bool,
    write: fn(&mut Settings, bool),
    keywords: &'static str,
) -> PreferenceRow {
    PreferenceRow::switch(PreferencePage::Experimental, PreferenceKey::new(target, control), title, description, get, write)
        .section(section)
        .keywords(keywords)
}

/// Static descriptors shared between the Experimental page, Settings search, and the Knobs panel.
pub const PREFERENCES: &[PreferenceRow] = &[
    // Chat
    exp_switch(SEC_CHAT, "settings-new-code-mode-timeline", "new-code-mode-timeline-switch", key!("settings.experimental.row.newCodeModeTimeline.title"), key!("settings.experimental.row.newCodeModeTimeline.description"), Settings::new_code_mode_timeline, |x, on| x.new_code_mode_timeline = Some(on), "new code mode timeline flatten execute scripts tools"),
    exp_switch(SEC_CHAT, "settings-readability", "readability-switch", key!("rune.settings.experimental.row.readability.title"), key!("rune.settings.experimental.row.readability.description"), Settings::readability, |x, on| x.readability = Some(on), "readability contrast line width measure typography halation font"),
    exp_switch(SEC_CHAT, "settings-timeline-tiles", "timeline-tiles-switch", key!("rune.settings.experimental.row.timelineTiles.title"), key!("rune.settings.experimental.row.timelineTiles.description"), Settings::timeline_tiles, |x, on| x.timeline_tiles = Some(on), "timeline icon tiles squircle pip subagent script shell notice"),
    exp_switch(SEC_CHAT, "settings-transcript-media", "transcript-media-switch", key!("settings.experimental.row.transcriptMedia.title"), key!("settings.experimental.row.transcriptMedia.description"), Settings::transcript_media, |x, on| x.transcript_media = Some(on), "media images video audio gallery screenshots timeline transcript"),
    exp_switch(SEC_CHAT, "settings-sources", "sources-switch", key!("rune.settings.experimental.row.sources.title"), key!("rune.settings.experimental.row.sources.description"), Settings::sources, |x, on| x.sources = Some(on), "sources web search citations pages links"),
    exp_switch(SEC_CHAT, "settings-catalog-mentions", "catalog-mentions-switch", key!("rune.settings.experimental.row.catalogMentions.title"), key!("rune.settings.experimental.row.catalogMentions.description"), Settings::catalog_mentions, |x, on| x.catalog_mentions = Some(on), "composer @ mention project model provider folder autocomplete"),
    #[cfg(not(target_arch = "wasm32"))]
    PreferenceRow::choice::<DictationFeedback>(
        PreferencePage::Experimental,
        PreferenceKey::new("settings-dictation-feedback", "dictation-feedback-select"),
        key!("rune.settings.experimental.row.dictationFeedback.title"),
        RowDescription::Static(key!("rune.settings.experimental.row.dictationFeedback.description")),
        |s| s.dictation_feedback().name(),
        |x, id| x.dictation_feedback = Some(DictationFeedback::parse(Some(id))),
    )
    .section(SEC_CHAT)
    .keywords("dictation voice hex microphone waveform meter dot scope compact levels"),
    // Navigation and window
    exp_switch(SEC_NAV, "settings-unified-search", "unified-search-switch", key!("rune.settings.experimental.row.unifiedSearch.title"), key!("rune.settings.experimental.row.unifiedSearch.description"), Settings::unified_search, |x, on| x.unified_search = Some(on), "unified search palette sessions projects commands archived tabs filter"),
    exp_switch(SEC_NAV, "settings-find-previews", "find-previews-switch", key!("rune.settings.experimental.row.findPreviews.title"), key!("rune.settings.experimental.row.findPreviews.description"), Settings::find_previews, |x, on| x.find_previews = Some(on), "find search preview matches results wheel marker rail jump"),
    exp_switch(SEC_NAV, "settings-full-panel", "full-panel-switch", key!("rune.settings.experimental.row.fullPanel.title"), key!("rune.settings.experimental.row.fullPanel.description"), Settings::full_panel, |x, on| x.full_panel = Some(on), "full panel focus mode expanded side browser floating composer hide chat"),
    exp_switch(SEC_NAV, "settings-home-folder", "home-folder-switch", key!("rune.settings.experimental.row.homeFolder.title"), key!("rune.settings.experimental.row.homeFolder.description"), Settings::home_folder, |x, on| x.home_folder = Some(on), "home folder directory no project default new session pin"),
    exp_switch(SEC_NAV, "settings-sidebar-needs-attention", "sidebar-needs-attention-switch", key!("rune.settings.experimental.row.sidebarNeedsAttention.title"), key!("rune.settings.experimental.row.sidebarNeedsAttention.description"), |s| s.new_navigation.needs_attention_only, |x, on| x.new_navigation.needs_attention_only = on, "sidebar unread needs attention status group recent ordering"),
    exp_switch(SEC_NAV, "settings-snooze-tabs", "snooze-tabs-switch", key!("rune.settings.experimental.row.snoozeTabs.title"), key!("rune.settings.experimental.row.snoozeTabs.description"), Settings::snooze_tabs, |x, on| x.snooze_tabs = Some(on), "snooze later remind hide tabs away come back timer"),
    #[cfg(target_os = "macos")]
    exp_switch(SEC_NAV, "settings-styled-menus", "styled-menus-switch", key!("rune.settings.experimental.row.styledMenus.title"), key!("rune.settings.experimental.row.styledMenus.description"), Settings::styled_menus, |x, on| x.styled_menus = Some(on), "styled menus drawn popover native nsmenu context menu"),
    // Models and tools
    exp_switch(SEC_TOOLS, "settings-model-roles", "model-roles-switch", key!("settings.experimental.row.modelRoles.title"), key!("settings.experimental.row.modelRoles.description"), Settings::model_roles, |x, on| x.model_roles = Some(on), "roles subagents general explore title model overrides"),
];

fn rows_for<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, sec: opencode_i18n::Key) -> Vec<(&'static str, El)> {
    let mut out = Vec::new();
    for r in PREFERENCES {
        if r.section == Some(sec) {
            preferences::push_row(s, p, r, &mut out);
        }
    }
    out
}

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let chat = rows_for(s, p, SEC_CHAT);
    let nav = rows_for(s, p, SEC_NAV);
    let mut tools = rows_for(s, p, SEC_TOOLS);
    if mcp_apps_visible(s) {
        let server = s.active_server_key();
        let checked = mcp_apps_checked(s, &server);
        let control = crate::switch(p, "mcp-apps-switch", checked)
            .on_press(|host: &mut H| toggle_mcp_apps(host));
        let row = crate::setting(
            p,
            "settings-mcp-apps",
            t!("rune.settings.experimental.row.mcpApps.title"),
            t!("rune.settings.experimental.row.mcpApps.description"),
            control,
        );
        tools.push(("settings-mcp-apps", row));
    }
    let developer = s.developer_section(p).map(|section| super::revealable(s, p, "record-glitches", 0.0, section));
    let body = col()
        .w_full()
        .gap(32.0)
        .child(super::section(p, "settings-experimental-chat", Some(t!("rune.settings.tab.chat")), list(p, "experimental-list", super::rows(s, p, 20.0, chat))))
        .child(super::section(p, "settings-experimental-nav", Some(t!("rune.settings.experimental.section.navigation")), list(p, "experimental-nav-list", super::rows(s, p, 20.0, nav))))
        .child(super::section(p, "settings-experimental-tools", Some(t!("rune.settings.experimental.section.modelsTools")), list(p, "experimental-tools-list", super::rows(s, p, 20.0, tools))))
        .children(developer);
    page_with(p, "settings-experimental-page", header(p, t!("settings.tab.experimental"), t!("settings.experimental.description")), body, true)
}