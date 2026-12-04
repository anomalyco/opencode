//! Settings › Experimental (`settings/experimental/experimental.tsx`): Organize vertical sidebar,
//! New question UI, Smooth timeline and Rune's own Snooze tabs; then the host's Developer section (Rewind).

use opencode_i18n::t;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx, col};
use opencode_ui::palette::Pal;

use super::{header, page, select};
use crate::host::SettingsHost;
use crate::{Choice as _, Organize, change_settings, list, setting, switch};

fn toggle_question_composer(s: &mut dyn SettingsHost) {
    change_settings(s, |x| x.question_composer = Some(!x.question_composer()));
}

fn toggle_tab_groups(s: &mut dyn SettingsHost) {
    change_settings(s, |x| x.tab_groups = Some(!x.tab_groups()));
}

fn toggle_sidebar_sections(s: &mut dyn SettingsHost) {
    change_settings(s, |x| x.sidebar_sections = Some(!x.sidebar_sections()));
}

fn toggle_smooth_timeline(s: &mut dyn SettingsHost) {
    change_settings(s, |x| x.smooth_timeline = Some(!x.smooth_timeline()));
}

fn toggle_readability(s: &mut dyn SettingsHost) {
    change_settings(s, |x| x.readability = Some(!x.readability()));
}

fn toggle_snooze_tabs(s: &mut dyn SettingsHost) {
    change_settings(s, |x| x.snooze_tabs = Some(!x.snooze_tabs()));
}

fn toggle_justified_text(s: &mut dyn SettingsHost) {
    change_settings(s, |x| x.justified_text = Some(!x.justified_text.unwrap_or(false)));
}

fn toggle_new_code_mode_timeline(s: &mut dyn SettingsHost) {
    change_settings(s, |x| x.new_code_mode_timeline = Some(!x.new_code_mode_timeline()));
}

fn toggle_new_navigation(s: &mut dyn SettingsHost, tx: &mut Tx) {
    let enable = !s.settings().new_navigation.enabled;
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

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let st = s.settings();
    let new_nav_on = st.new_navigation_enabled();
    let mut rows = Vec::new();
    if crate::new_navigation::available() {
        rows.push((
            "settings-new-navigation",
            setting(
                p,
                "settings-new-navigation",
                t!("navigation.experiment.title"),
                t!("navigation.experiment.description"),
                switch(p, "new-navigation-switch", st.new_navigation.enabled)
                    .on_press_tx(|s: &mut H, tx: &mut Tx| toggle_new_navigation(s, tx)),
            ),
        ));
    }
    if !new_nav_on {
        rows.extend([
        (
            "settings-tab-groups",
            setting(
                p,
                "settings-tab-groups",
                t!("settings.experimental.row.tabGroups.title"),
                t!("settings.experimental.row.tabGroups.description"),
                switch(p, "tab-groups-switch", st.tab_groups()).on_press(|s: &mut H| toggle_tab_groups(s)),
            ),
        ),
        (
            "settings-sidebar-sections",
            setting(
                p,
                "settings-sidebar-sections",
                t!("rune.settings.experimental.row.sidebarSections.title"),
                t!("rune.settings.experimental.row.sidebarSections.description"),
                switch(p, "sidebar-sections-switch", st.sidebar_sections()).on_press(|s: &mut H| toggle_sidebar_sections(s)),
            ),
        ),
        (
            "settings-sidebar-organize",
            setting(
                p,
                "settings-sidebar-organize",
                t!("settings.experimental.row.sidebarOrganize.title"),
                t!("settings.experimental.row.sidebarOrganize.description"),
                organize(s, p),
            ),
        ),
        ]);
    }
    rows.extend([
        (
            "settings-question-composer",
            setting(
                p,
                "settings-question-composer",
                t!("settings.experimental.row.questionComposer.title"),
                t!("settings.experimental.row.questionComposer.description"),
                switch(p, "question-composer-switch", st.question_composer()).on_press(|s: &mut H| toggle_question_composer(s)),
            ),
        ),
        (
            "settings-new-code-mode-timeline",
            setting(
                p,
                "settings-new-code-mode-timeline",
                t!("settings.experimental.row.newCodeModeTimeline.title"),
                t!("settings.experimental.row.newCodeModeTimeline.description"),
                switch(p, "new-code-mode-timeline-switch", st.new_code_mode_timeline()).on_press(|s: &mut H| toggle_new_code_mode_timeline(s)),
            ),
        ),
        (
            "settings-smooth-timeline",
            setting(
                p,
                "settings-smooth-timeline",
                t!("rune.settings.experimental.row.smoothTimeline.title"),
                t!("rune.settings.experimental.row.smoothTimeline.description"),
                switch(p, "smooth-timeline-switch", st.smooth_timeline()).on_press(|s: &mut H| toggle_smooth_timeline(s)),
            ),
        ),
        (
            "settings-readability",
            setting(
                p,
                "settings-readability",
                t!("rune.settings.experimental.row.readability.title"),
                t!("rune.settings.experimental.row.readability.description"),
                switch(p, "readability-switch", st.readability()).on_press(|s: &mut H| toggle_readability(s)),
            ),
        ),
        (
            "settings-snooze-tabs",
            setting(
                p,
                "settings-snooze-tabs",
                t!("rune.settings.experimental.row.snoozeTabs.title"),
                t!("rune.settings.experimental.row.snoozeTabs.description"),
                switch(p, "snooze-tabs-switch", st.snooze_tabs()).on_press(|s: &mut H| toggle_snooze_tabs(s)),
            ),
        ),
    ]);
    // A choice inside High-readability, set in under it while it's on.
    if st.readability() {
        rows.push((
            "settings-justified-text",
            col().w_full().pl(24.0).child(setting(
                p,
                "settings-justified-text",
                t!("rune.settings.experimental.row.justifiedText.title"),
                t!("rune.settings.experimental.row.justifiedText.description"),
                switch(p, "justified-text-switch", st.justified_text()).on_press(|s: &mut H| toggle_justified_text(s)),
            )),
        ));
    }
    if !crate::question_composer_available() {
        rows.retain(|(id, _)| *id != "settings-question-composer");
    }
    let developer = s.developer_section(p).map(|section| super::revealable(s, p, "record-glitches", 0.0, section));
    let body = col()
        .w_full()
        .gap(32.0)
        .child(list(p, "experimental-list", super::rows(s, p, 20.0, rows)))
        .children(developer);
    page(p, "settings-experimental-page", header(p, t!("settings.tab.experimental"), t!("settings.experimental.description")), body)
}

/// Organize vertical sidebar's select (`experimental.tsx:32-45`): the choices this build offers.
fn organize<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let options = Organize::options().iter().map(|o| (o.name().to_owned(), o.label().to_owned())).collect();
    let current = s.settings().sidebar_organize.effective().name();
    select(s, p, "settings-sidebar-organize-select", t!("settings.experimental.row.sidebarOrganize.title"), options, current, pick_organize)
}
