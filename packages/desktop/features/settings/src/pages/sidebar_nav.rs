//! Settings > Preferences > Navigation: Tabs or Sidebar; the sidebar's own List options menu holds
//! the rest, its Sort included (`packages/app/src/shell/navigation/settings-page.tsx`,
//! `opencode#67793`, `opencode#67795`).

use opencode_i18n::t;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx};

use crate::host::SettingsHost;
use crate::mode_card::{Sketch, card, group};
use crate::new_navigation::{NavMode, SidebarSort};
use crate::preferences::PreferenceRow;
use crate::{change_settings, setting_at};

fn pick_mode(host: &mut dyn SettingsHost, mode: NavMode, tx: &mut Tx) {
    change_settings(host, |x| x.new_navigation.mode = mode);
    host.sync_tab_layout(tx);
}

pub(crate) const PREFERENCES: &[PreferenceRow] = &[];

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
    vec![(
        "settings-navigation-mode",
        setting_at(
            p,
            "settings-navigation-mode",
            t!("navigation.setting.mode.title"),
            t!("navigation.setting.mode.description"),
            cards,
            false,
        ),
    )]
}
