//! Settings › Worktrees' project filter menu in the toolbar.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use rune::{Align, El, Tx, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::Filter;
use super::list::with_worktrees;
use crate::host::SettingsHost;

fn pick_project_filter(s: &mut dyn SettingsHost, picked: Option<&str>) {
    let Some(id) = picked else { return };
    s.settings_pages_mut().worktrees.filter = if id == ALL { Filter::All } else { Filter::Project(id.to_owned()) };
}

pub(super) fn project_menu<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, selected: Option<&str>) -> Option<El> {
    let projects = with_worktrees(s);
    if projects.len() < 2 {
        return None;
    }
    let all = t!("settings.workspaces.filter.all").to_owned();
    let label = selected.and_then(|id| projects.iter().find(|(p, _)| p == id)).map_or(all.clone(), |(_, name)| name.clone());
    let current = selected.unwrap_or(ALL).to_owned();
    let open = s.popup().open_at(FILTER);
    let b = row()
        .key(FILTER)
        .role("button")
        .label(label.clone())
        .h(24.0)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .max_w(192.0)
        .min_w(0.0)
        .focus_default(p)
        .child(text(label).font(rune::TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04)).color(p.muted).truncate().shrink().min_w(0.0))
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted));
    let b = if open { b.fill(p.pressed) } else { b.hover(p.hover) };
    Some(b.press(p.pressed).menu_button(FILTER, move |s: &mut H, tx: &mut Tx| {
        tx.instant();
        let items = std::iter::once((ALL.to_owned(), all.clone())).chain(projects.iter().cloned()).map(|(id, name)| Item::new(id.clone(), name).checked(id == current));
        let menu = Menu::new(t!("settings.tab.workspaces")).align(Align::End).gap(6.0).items(items).hug().min_width(160.0);
        popup::open(s, menu, FILTER, tx, |s: &mut H, picked, _| pick_project_filter(s, picked));
    }))
}

const FILTER: &str = "settings-workspaces-filter";
const ALL: &str = "workspaces-filter-all";
