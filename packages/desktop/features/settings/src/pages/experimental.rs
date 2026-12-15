//! Settings › Experimental (`settings/experimental/experimental.tsx`): Organize vertical sidebar,
//! New question UI, and Rune's own Readability, Styled menus (macOS) and Snooze tabs; then the host's Developer section (Rewind).

use opencode_i18n::{key, t};
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx, col};

use super::{header, page};
use crate::host::SettingsHost;
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription, map_options};
use crate::{Choice as _, Organize, Settings, change_settings, list};

fn legacy_sidebar(st: &Settings, _: &dyn SettingsHost) -> bool {
    !st.new_navigation_enabled()
}

fn new_navigation_available(_: &Settings, _: &dyn SettingsHost) -> bool {
    crate::new_navigation::available()
}

/// The one list is a way to show the preset menu, so its switch shows with Model favorites on.
fn model_presets_list_visible(st: &Settings, _: &dyn SettingsHost) -> bool {
    st.model_presets()
}

fn question_composer_visible(_: &Settings, _: &dyn SettingsHost) -> bool {
    crate::question_composer_available()
}

/// Handwritten one-time migration and seeding for the New navigation experiment (`opencode#67793`).
fn set_new_navigation(s: &mut dyn SettingsHost, enable: bool, tx: &mut Tx) {
    if enable && !s.settings().new_navigation.seeded {
        s.migrate_new_navigation();
    }
    change_settings(s, |x| {
        if enable && !x.new_navigation.seeded {
            x.new_navigation = crate::new_navigation::seed(
                x.tab_layout,
                x.sidebar_organize,
                x.navigation,
                x.tab_grouping,
                &x.new_navigation,
            );
        } else {
            x.new_navigation.enabled = enable;
        }
    });
    s.sync_tab_layout(tx);
}

fn pick_organize(s: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    change_settings(s, |x| x.sidebar_organize = Organize::parse(Some(id)));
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
        key!("navigation.experiment.description"),
        |s| s.new_navigation.enabled,
        set_new_navigation,
    )
    .keywords("new navigation sidebar tabs sessions experiment")
    .visible(new_navigation_available),
    exp_switch("settings-tab-groups", "tab-groups-switch", key!("settings.experimental.row.tabGroups.title"), key!("settings.experimental.row.tabGroups.description"), Settings::tab_groups, |x, on| x.tab_groups = Some(on), "tab groups server project colors drag organize search sessions")
        .visible(legacy_sidebar),
    exp_switch("settings-sidebar-sections", "sidebar-sections-switch", key!("rune.settings.experimental.row.sidebarSections.title"), key!("rune.settings.experimental.row.sidebarSections.description"), Settings::sidebar_sections, |x, on| x.sidebar_sections = Some(on), "sections select multiple batch group headers collapse side tabs")
        .visible(legacy_sidebar),
    PreferenceRow::select(
        PreferencePage::Experimental,
        PreferenceKey::new("settings-sidebar-organize", "settings-sidebar-organize-select"),
        key!("settings.experimental.row.sidebarOrganize.title"),
        RowDescription::Static(key!("settings.experimental.row.sidebarOrganize.description")),
        |_| map_options(Organize::options(), Organize::name, Organize::label),
        ChoiceCurrent::Static(|s| s.sidebar_organize.effective().name()),
        ChoiceWrite::Host(pick_organize),
    )
    .keywords("vertical side tabs projects recents organize sidebar")
    .visible(legacy_sidebar),
    exp_switch("settings-question-composer", "question-composer-switch", key!("settings.experimental.row.questionComposer.title"), key!("settings.experimental.row.questionComposer.description"), Settings::question_composer, |x, on| x.question_composer = Some(on), "question answers composer dock redesign")
        .visible(question_composer_visible),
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
    PreferenceRow::switch_host_tx(
        PreferencePage::Experimental,
        PreferenceKey::new("settings-antigravity-sidebar", "antigravity-sidebar-switch"),
        key!("rune.settings.experimental.row.antigravitySidebar.title"),
        key!("rune.settings.experimental.row.antigravitySidebar.description"),
        Settings::antigravity_sidebar,
        |s, on, tx| {
            change_settings(s, |x| x.antigravity_sidebar = Some(on));
            s.sync_tab_layout(tx);
        },
    )
    .keywords("sidebar flat unread idle server switcher antigravity classic"),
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
