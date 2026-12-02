//! Settings > Preferences > Sidebar section while the New navigation experiment is enabled
//! (`packages/app/src/shell/navigation/settings-page.tsx`, `opencode#67793`).

use opencode_i18n::t;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx, row};

use super::select;
use crate::host::SettingsHost;
use crate::mode_card::{GAP, Sketch, card};
use crate::new_navigation::{GroupBy, NavMode, RowDetails, TabPosition};
use crate::{change_settings, setting, setting_at};

fn pick_mode(host: &mut dyn SettingsHost, mode: NavMode, tx: &mut Tx) {
    change_settings(host, |x| x.new_navigation.mode = mode);
    host.sync_tab_layout(tx);
}

fn pick_tab_position(host: &mut dyn SettingsHost, id: &str, tx: &mut Tx) {
    let pos = TabPosition::parse(Some(id));
    change_settings(host, |x| x.new_navigation.tab_position = pos);
    host.sync_tab_layout(tx);
}

fn pick_group_by(host: &mut dyn SettingsHost, id: &str, _tx: &mut Tx) {
    let g = GroupBy::parse(Some(id));
    change_settings(host, |x| x.new_navigation.group_by = g);
}

fn pick_row_details(host: &mut dyn SettingsHost, id: &str, _tx: &mut Tx) {
    let d = RowDetails::parse(Some(id));
    change_settings(host, |x| x.new_navigation.row_details = d);
}

/// Rows replacing legacy Interface mode in Settings > Preferences when New navigation is on.
pub(crate) fn rows<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Vec<(&'static str, El)> {
    let nav = &s.settings().new_navigation;
    let side = nav.tab_position == TabPosition::Side;
    let cards = NavMode::ALL.into_iter().fold(
        row()
            .key("new-navigation-mode")
            .role("radiogroup")
            .label_static(t!("navigation.setting.mode.title"))
            .focus_group()
            .gap(GAP)
            .shrink()
            .min_w(0.0),
        |r, mode| {
            let (key, sketch) = match mode {
                NavMode::Tabs => ("new-nav-mode-tabs", if side { Sketch::Side } else { Sketch::Top }),
                NavMode::Sessions => ("new-nav-mode-sessions", Sketch::List),
            };
            r.child(
                card(p, key, mode.label(), sketch, mode == nav.mode)
                    .on_press_tx(move |s: &mut H, tx: &mut Tx| pick_mode(s, mode, tx)),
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
    if nav.mode == NavMode::Tabs {
        let title = t!("navigation.setting.tabPosition.title");
        let opts = TabPosition::ALL.iter().map(|v| (v.name().to_owned(), v.label().to_owned())).collect();
        let ctrl = select(s, p, "settings-navigation-tab-position", title, opts, nav.tab_position.name(), pick_tab_position);
        out.push((
            "settings-navigation-tab-position",
            setting(p, "settings-navigation-tab-position", title, t!("navigation.setting.tabPosition.description"), ctrl),
        ));
    } else {
        let g_title = t!("navigation.setting.groupBy.title");
        let g_opts = GroupBy::ALL.iter().map(|v| (v.name().to_owned(), v.label().to_owned())).collect();
        let g_ctrl = select(s, p, "settings-navigation-group-by", g_title, g_opts, nav.group_by.name(), pick_group_by);
        out.push((
            "settings-navigation-group-by",
            setting(p, "settings-navigation-group-by", g_title, t!("navigation.setting.groupBy.description"), g_ctrl),
        ));
        let d_title = t!("navigation.setting.rowDetails.title");
        let d_opts = RowDetails::CHOICES.iter().map(|v| (v.name().to_owned(), v.label().to_owned())).collect();
        let d_cur = if nav.row_details == RowDetails::Compact { RowDetails::Compact } else { RowDetails::Detailed };
        let d_ctrl = select(s, p, "settings-navigation-row-details", d_title, d_opts, d_cur.name(), pick_row_details);
        out.push((
            "settings-navigation-row-details",
            setting(p, "settings-navigation-row-details", d_title, t!("navigation.setting.rowDetails.description"), d_ctrl),
        ));
    }
    out
}
