//! Project menu shared by the General tab and Projects rows.

use opencode_i18n::t;
use opencode_kit::model::Project;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, PopupHost};
use rune::{El, TextEdit, Tx};

use crate::host::SettingsHost;
use crate::pages::{Page, open_page, projects};

use super::{Tab, project_by_id};

/// `ProjectOptions`: Add project when it isn't in use, Edit and Rename where `row` offers them,
/// Reveal in the file manager, and Clear notifications for one in use.
pub fn options<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, x: &Project, key: &str, size: f32) -> El {
    options_with(s, p, x, key, size, false)
}

fn build_options_menu(s: &dyn SettingsHost, used: bool, unread: bool, row_menu: bool) -> Menu {
    let mut menu = Menu::new(t!("rune.settings.project.menu"))
        .align(rune::Align::End)
        .gap(4.0)
        .items((!used).then(|| Item::new("add", t!("home.project.add"))))
        .items(row_menu.then(|| Item::new("edit", t!("common.edit"))))
        .items(row_menu.then(|| Item::new("rename", t!("common.rename"))))
        .item(Item::new("reveal", s.reveal_label()))
        .items(used.then(|| Item::new("clear", t!("sidebar.project.clearNotifications")).enabled(unread)));
    if used {
        menu = menu.separator().item(Item::new("close", t!("common.close")));
    }
    menu.hug()
}

fn handle_option_pick(s: &mut dyn SettingsHost, picked: Option<&str>, dir: &str, id: &str, tx: &mut Tx) {
    match picked {
        Some("add") => {
            tx.instant();
            s.touch_project(id);
        }
        Some("edit") => open_page(s, Page::Project(dir.to_owned(), Tab::General), tx),
        Some("rename") => {
            tx.instant();
            let name = project_by_id(s, id).map(projects::name).unwrap_or_default();
            let st = &mut s.settings_pages_mut().project;
            st.renaming = Some(dir.to_owned());
            st.rename = TextEdit::new(&name);
            let end = st.rename.text.len();
            st.rename.set_selection(0, end);
            st.rename.focused = true;
        }
        Some("reveal") => {
            if let Err(e) = s.reveal_path(dir) {
                if e == "Path doesn't exist" {
                    let name = project_by_id(s, id)
                        .map(|p| p.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| opencode_kit::path::basename(dir).to_owned());
                    s.toast_fail(t!("home.project.missing.title").into(), t!("home.project.missing.description", name = name));
                } else {
                    s.toast_fail(t!("common.requestFailed").into(), e);
                }
            }
        }
        Some("clear") => {
            if let Some(x) = s.projects().iter().find(|p| p.directory == dir).cloned() { s.clear_project_notifications(&x, tx); }
        }
        Some("close") => s.hide_project(id, tx),
        _ => {}
    }
}

pub fn options_with<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, x: &Project, key: &str, size: f32, row_menu: bool) -> El {
    let (dir, id) = (x.directory.clone(), x.id.clone());
    let used = s.used_projects().iter().any(|u| u.id == x.id);
    let unread = used && s.project_has_unread(x);
    let anchor = key.to_owned();
    let anchor_open = anchor.clone();
    let open = s.popup().open_at(&anchor);
    popup::dots_menu_button::<H>(p, anchor, t!("common.moreOptions"), size, open, move |s: &mut H, tx: &mut Tx| {
        let menu = build_options_menu(s, used, unread, row_menu);
        let (dir, id) = (dir.clone(), id.clone());
        popup::open(s, menu, anchor_open.clone(), tx, move |s: &mut H, picked, tx| handle_option_pick(s, picked, &dir, &id, tx));
    })
}
