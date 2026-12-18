//! Settings > Preferences > Navigation: Tabs or Sidebar, and the Sidebar's Sort (Recent or Manual);
//! the sidebar's own List options menu holds the rest (`packages/app/src/shell/navigation/settings-page.tsx`,
//! `opencode#67793`, `opencode#67795`).

use opencode_i18n::{key, t};
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx};

use crate::host::SettingsHost;
use crate::mode_card::{Sketch, card, group};
use crate::new_navigation::{NavMode, SidebarSort};
use crate::preferences::{self, ChoiceCurrent, ChoiceWrite, PreferenceKey, PreferencePage, PreferenceRow, RowDescription, map_options};
use crate::{Settings, change_settings, setting_at};

const NAV_SECTION: opencode_i18n::Key = key!("navigation.page.title");

fn nav_sidebar(st: &Settings, _: &dyn SettingsHost) -> bool {
    st.new_navigation.mode == NavMode::Sessions
}

fn pick_mode(host: &mut dyn SettingsHost, mode: NavMode, tx: &mut Tx) {
    change_settings(host, |x| x.new_navigation.mode = mode);
    host.sync_tab_layout(tx);
}

fn pick_sort(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    let sort = SidebarSort::parse(Some(id));
    change_settings(host, |x| x.new_navigation.sidebar_sort = sort);
    host.sync_tab_layout(tx);
}

const SIDEBAR_SORT: PreferenceRow = PreferenceRow::select(
    PreferencePage::General,
    PreferenceKey::new("settings-navigation-sidebar-sort", "settings-navigation-sidebar-sort"),
    key!("rune.navigation.sort.title"),
    RowDescription::Static(key!("rune.navigation.sort.description")),
    |_| map_options(&SidebarSort::ALL, SidebarSort::name, SidebarSort::label),
    ChoiceCurrent::Static(|s| s.new_navigation.sidebar_sort.name()),
    ChoiceWrite::Host(pick_sort),
)
.section(NAV_SECTION)
.keywords("sort order recent manual side tabs sections")
.visible(nav_sidebar);

pub(crate) const PREFERENCES: &[PreferenceRow] = &[SIDEBAR_SORT];

/// Navigation rows at the top of Settings > Preferences.
pub(crate) fn rows<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Vec<(&'static str, El)> {
    let nav = &s.settings().new_navigation;
    let cards = NavMode::ALL.into_iter().fold(
        group("new-navigation-mode", t!("navigation.setting.mode.title")),
        |r, mode| {
            let (key, sketch) = match mode {
                NavMode::Tabs => ("new-nav-mode-tabs", Sketch::Top),
                NavMode::Sessions if nav.sidebar_sort == SidebarSort::Manual => ("new-nav-mode-sessions", Sketch::Side),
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
    if nav.mode == NavMode::Sessions {
        preferences::push_row(s, p, &SIDEBAR_SORT, &mut out);
    }
    out
}
