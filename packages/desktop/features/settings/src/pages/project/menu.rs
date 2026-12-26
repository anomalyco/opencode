//! Project menu shared by the General tab and Projects rows.

#[cfg(target_arch = "wasm32")]
use std::any::Any;

use opencode_i18n::t;
use opencode_kit::model::Project;
use opencode_ui::palette::Pal;
#[cfg(not(target_arch = "wasm32"))]
use opencode_ui::popup::{self, Item, Menu, PopupHost};
#[cfg(target_arch = "wasm32")]
use opencode_ui::popup::{Item, Menu, PopupHost};
#[cfg(not(target_arch = "wasm32"))]
use rune::{El, TextEdit, Tx};
#[cfg(target_arch = "wasm32")]
use rune::{El, TextEdit, Tx, el};

use crate::host::SettingsHost;
use crate::pages::Page;

#[cfg(target_arch = "wasm32")]
use super::split_bridge;
use super::{Tab, open_page_op, project_by_id, project_name_op};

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
        Some("edit") => open_page_op(s, Page::Project(dir.to_owned(), Tab::General), tx),
        Some("rename") => {
            tx.instant();
            let name = project_by_id(s, id).map(project_name_op).unwrap_or_default();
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
    #[cfg(target_arch = "wasm32")]
    { split_bridge::options_with(s, p, x, key, size, row_menu) }
    #[cfg(not(target_arch = "wasm32"))]
    { options_with_impl(s, p, x, key, size, row_menu) }
}

#[cfg(not(target_arch = "wasm32"))]
fn options_with_impl<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, x: &Project, key: &str, size: f32, row_menu: bool) -> El {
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

#[cfg(target_arch = "wasm32")]
pub(super) fn options_with_any(host: &dyn Any, p: &Pal, x: &Project, key: &str, size: f32, row_menu: bool) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else { return el() };
    let (dir, id) = (x.directory.clone(), x.id.clone());
    let used = s.used_projects().iter().any(|u| u.id == x.id);
    let unread = used && s.project_has_unread(x);
    let anchor = key.to_owned();
    let anchor_open = anchor.clone();
    let open = split_bridge::menu_open(host, &anchor);
    split_bridge::dots_menu_button(p, anchor, t!("common.moreOptions"), size, open, Box::new(move |s: &mut dyn Any, tx: &mut Tx| {
        let Some(h) = split_bridge::as_settings_host(s) else { return };
        let menu = build_options_menu(h, used, unread, row_menu);
        let (dir, id) = (dir.clone(), id.clone());
        split_bridge::popup_open(s, menu, anchor_open.clone(), tx, Box::new(move |s: &mut dyn Any, picked: Option<&str>, tx: &mut Tx| {
            split_bridge::with_settings_host_mut(s, |h| handle_option_pick(h, picked, &dir, &id, tx));
        }));
    }))
}
