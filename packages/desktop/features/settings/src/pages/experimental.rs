//! Settings › Experimental (`settings/experimental/experimental.tsx`): Rune's own Readability, Styled menus (macOS) and Snooze tabs; then the host's Developer section (Rewind).

use opencode_i18n::{key, t};
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, col};

use opencode_kit::servers::ServerKey;

use super::{header, page};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
use crate::preferences::{self, PreferenceKey, PreferencePage, PreferenceRow};
use crate::{Settings, list};

/// Explicit save state machine for the server-backed `mcp_apps` toggle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum McpAppsState {
    #[default]
    Idle,
    Saving {
        server: ServerKey,
        optimistic: bool,
    },
}

pub enum McpAppsEvent {
    Toggle { server: ServerKey, value: bool },
    Saved { server: ServerKey },
}

pub fn step_mcp_apps(state: &mut McpAppsState, event: McpAppsEvent) {
    match event {
        McpAppsEvent::Toggle { server, value } => {
            *state = McpAppsState::Saving { server, optimistic: value };
        }
        McpAppsEvent::Saved { server } => {
            if matches!(state, McpAppsState::Saving { server: s, .. } if *s == server) {
                *state = McpAppsState::Idle;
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
    if let McpAppsState::Saving { server: saving, optimistic } = &s.settings_pages().mcp_apps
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
    step_mcp_apps(
        &mut host.settings_pages_mut().mcp_apps,
        McpAppsEvent::Toggle { server: server.clone(), value: next },
    );
    host.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::SetMcpApps { key: server, value: next },
    });
}

const fn exp_switch(
    target: &'static str,
    control: &'static str,
    title: opencode_i18n::Key,
    description: opencode_i18n::Key,
    get: fn(&Settings) -> bool,
    write: fn(&mut Settings, bool),
    keywords: &'static str,
) -> PreferenceRow {
    PreferenceRow::switch(PreferencePage::Experimental, PreferenceKey::new(target, control), title, description, get, write).keywords(keywords)
}

/// Static descriptors shared between the Experimental page and Settings search (`search::index`).
pub const PREFERENCES: &[PreferenceRow] = &[
    exp_switch("settings-new-code-mode-timeline", "new-code-mode-timeline-switch", key!("settings.experimental.row.newCodeModeTimeline.title"), key!("settings.experimental.row.newCodeModeTimeline.description"), Settings::new_code_mode_timeline, |x, on| x.new_code_mode_timeline = Some(on), "new code mode timeline flatten execute scripts tools"),
    exp_switch("settings-transcript-media", "transcript-media-switch", key!("settings.experimental.row.transcriptMedia.title"), key!("settings.experimental.row.transcriptMedia.description"), Settings::transcript_media, |x, on| x.transcript_media = Some(on), "media images video audio gallery screenshots timeline transcript"),
    exp_switch("settings-model-roles", "model-roles-switch", key!("settings.experimental.row.modelRoles.title"), key!("settings.experimental.row.modelRoles.description"), Settings::model_roles, |x, on| x.model_roles = Some(on), "roles subagents general explore title model overrides"),
    exp_switch("settings-timeline-tiles", "timeline-tiles-switch", key!("rune.settings.experimental.row.timelineTiles.title"), key!("rune.settings.experimental.row.timelineTiles.description"), Settings::timeline_tiles, |x, on| x.timeline_tiles = Some(on), "timeline icon tiles squircle pip subagent script shell notice"),
    exp_switch("settings-readability", "readability-switch", key!("rune.settings.experimental.row.readability.title"), key!("rune.settings.experimental.row.readability.description"), Settings::readability, |x, on| x.readability = Some(on), "readability contrast line width measure typography halation font"),
    exp_switch("settings-snooze-tabs", "snooze-tabs-switch", key!("rune.settings.experimental.row.snoozeTabs.title"), key!("rune.settings.experimental.row.snoozeTabs.description"), Settings::snooze_tabs, |x, on| x.snooze_tabs = Some(on), "snooze later remind hide tabs away come back timer"),
    exp_switch("settings-sources", "sources-switch", key!("rune.settings.experimental.row.sources.title"), key!("rune.settings.experimental.row.sources.description"), Settings::sources, |x, on| x.sources = Some(on), "sources web search citations pages links"),
    exp_switch("settings-find-previews", "find-previews-switch", key!("rune.settings.experimental.row.findPreviews.title"), key!("rune.settings.experimental.row.findPreviews.description"), Settings::find_previews, |x, on| x.find_previews = Some(on), "find search preview matches results wheel marker rail jump"),
    exp_switch("settings-unified-search", "unified-search-switch", key!("rune.settings.experimental.row.unifiedSearch.title"), key!("rune.settings.experimental.row.unifiedSearch.description"), Settings::unified_search, |x, on| x.unified_search = Some(on), "unified search palette sessions projects commands archived tabs filter"),
    exp_switch("settings-home-folder", "home-folder-switch", key!("rune.settings.experimental.row.homeFolder.title"), key!("rune.settings.experimental.row.homeFolder.description"), Settings::home_folder, |x, on| x.home_folder = Some(on), "home folder directory no project default new session pin"),
    exp_switch("settings-sidebar-needs-attention", "sidebar-needs-attention-switch", key!("rune.settings.experimental.row.sidebarNeedsAttention.title"), key!("rune.settings.experimental.row.sidebarNeedsAttention.description"), |s| s.new_navigation.needs_attention_only, |x, on| x.new_navigation.needs_attention_only = on, "sidebar unread needs attention status group recent ordering"),
    exp_switch("settings-catalog-mentions", "catalog-mentions-switch", key!("rune.settings.experimental.row.catalogMentions.title"), key!("rune.settings.experimental.row.catalogMentions.description"), Settings::catalog_mentions, |x, on| x.catalog_mentions = Some(on), "composer @ mention project model provider folder autocomplete"),
    exp_switch("settings-subagent-model-mentions", "subagent-model-mentions-switch", key!("rune.settings.experimental.row.subagentModelMentions.title"), key!("rune.settings.experimental.row.subagentModelMentions.description"), Settings::subagent_model_mentions, |x, on| x.subagent_model_mentions = Some(on), "composer @ mention subagent model reasoning effort variant files autocomplete"),
    #[cfg(target_os = "macos")]
    exp_switch("settings-styled-menus", "styled-menus-switch", key!("rune.settings.experimental.row.styledMenus.title"), key!("rune.settings.experimental.row.styledMenus.description"), Settings::styled_menus, |x, on| x.styled_menus = Some(on), "styled menus drawn popover native nsmenu context menu"),
];

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let mut rows = preferences::render_rows(s, p, PREFERENCES);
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
        let insert_at = usize::from(rows.first().is_some_and(|(k, _)| *k == "settings-question-composer"));
        rows.insert(insert_at, ("settings-mcp-apps", row));
    }
    let developer = s.developer_section(p).map(|section| super::revealable(s, p, "record-glitches", 0.0, section));
    let body = col()
        .w_full()
        .gap(32.0)
        .child(list(p, "experimental-list", super::rows(s, p, 20.0, rows)))
        .children(developer);
    page(p, "settings-experimental-page", header(p, t!("settings.tab.experimental"), t!("settings.experimental.description")), body)
}
