//! Settings › Experimental (`settings/experimental/experimental.tsx`): New navigation opt-in, then
//! Rune's own Readability, Styled menus (macOS) and Snooze tabs; then the host's Developer section (Rewind).

use opencode_i18n::{key, t};
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx, col};

use super::{header, page};
use crate::host::SettingsHost;
use crate::preferences::{self, PreferenceKey, PreferencePage, PreferenceRow};
use crate::{Settings, change_settings, list};

/// The one list is a way to show the preset menu, so its switch shows with Model favorites on.
fn model_presets_list_visible(st: &Settings, _: &dyn SettingsHost) -> bool {
    st.model_presets()
}

/// Flips the explicit opt-in, swapping active and dormant preferences for legacy-off profiles;
/// legacy `enabled` is not reinterpreted.
fn set_new_navigation(s: &mut dyn SettingsHost, enable: bool, tx: &mut Tx) {
    change_settings(s, |x| x.new_navigation.set_enabled(enable));
    s.sync_tab_layout(tx);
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
    PreferenceRow::switch_host_tx(
        PreferencePage::Experimental,
        PreferenceKey::new("settings-new-navigation", "new-navigation-switch"),
        key!("navigation.experiment.title"),
        key!("rune.settings.experimental.row.newNavigation.description"),
        |s| s.new_navigation.enabled,
        set_new_navigation,
    )
    .keywords("new navigation sidebar tabs sessions experiment"),
    exp_switch("settings-new-code-mode-timeline", "new-code-mode-timeline-switch", key!("settings.experimental.row.newCodeModeTimeline.title"), key!("settings.experimental.row.newCodeModeTimeline.description"), Settings::new_code_mode_timeline, |x, on| x.new_code_mode_timeline = Some(on), "new code mode timeline flatten execute scripts tools"),
    exp_switch("settings-transcript-media", "transcript-media-switch", key!("settings.experimental.row.transcriptMedia.title"), key!("settings.experimental.row.transcriptMedia.description"), Settings::transcript_media, |x, on| x.transcript_media = Some(on), "media images video audio gallery screenshots timeline transcript"),
    exp_switch("settings-model-presets", "model-presets-switch", key!("settings.experimental.row.modelPresets.title"), key!("settings.experimental.row.modelPresets.description"), Settings::model_presets, |x, on| x.model_presets = Some(on), "model picker selector presets effort variant speed fast provider loadout"),
    exp_switch("settings-model-presets-list", "model-presets-list-switch", key!("rune.settings.experimental.row.modelPresetsList.title"), key!("rune.settings.experimental.row.modelPresetsList.description"), Settings::model_presets_list, |x, on| x.model_presets_list = Some(on), "model picker favorites recent one list single views all presets")
        .visible(model_presets_list_visible),
    exp_switch("settings-model-roles", "model-roles-switch", key!("settings.experimental.row.modelRoles.title"), key!("settings.experimental.row.modelRoles.description"), Settings::model_roles, |x, on| x.model_roles = Some(on), "roles subagents general explore title model overrides"),
    exp_switch("settings-timeline-tiles", "timeline-tiles-switch", key!("rune.settings.experimental.row.timelineTiles.title"), key!("rune.settings.experimental.row.timelineTiles.description"), Settings::timeline_tiles, |x, on| x.timeline_tiles = Some(on), "timeline icon tiles squircle pip subagent script shell notice"),
    exp_switch("settings-readability", "readability-switch", key!("rune.settings.experimental.row.readability.title"), key!("rune.settings.experimental.row.readability.description"), Settings::readability, |x, on| x.readability = Some(on), "readability contrast line width measure typography halation font"),
    exp_switch("settings-snooze-tabs", "snooze-tabs-switch", key!("rune.settings.experimental.row.snoozeTabs.title"), key!("rune.settings.experimental.row.snoozeTabs.description"), Settings::snooze_tabs, |x, on| x.snooze_tabs = Some(on), "snooze later remind hide tabs away come back timer"),
    exp_switch("settings-sources", "sources-switch", key!("rune.settings.experimental.row.sources.title"), key!("rune.settings.experimental.row.sources.description"), Settings::sources, |x, on| x.sources = Some(on), "sources web search citations pages links"),
    exp_switch("settings-find-previews", "find-previews-switch", key!("rune.settings.experimental.row.findPreviews.title"), key!("rune.settings.experimental.row.findPreviews.description"), Settings::find_previews, |x, on| x.find_previews = Some(on), "find search preview matches results wheel marker rail jump"),
    #[cfg(target_os = "macos")]
    exp_switch("settings-styled-menus", "styled-menus-switch", key!("rune.settings.experimental.row.styledMenus.title"), key!("rune.settings.experimental.row.styledMenus.description"), Settings::styled_menus, |x, on| x.styled_menus = Some(on), "styled menus drawn popover native nsmenu context menu"),
];

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let rows = preferences::render_rows(s, p, PREFERENCES);
    let developer = s.developer_section(p).map(|section| super::revealable(s, p, "record-glitches", 0.0, section));
    let body = col()
        .w_full()
        .gap(32.0)
        .child(list(p, "experimental-list", super::rows(s, p, 20.0, rows)))
        .children(developer);
    page(p, "settings-experimental-page", header(p, t!("settings.tab.experimental"), t!("settings.experimental.description")), body)
}
