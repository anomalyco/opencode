//! The sections' right-click menus. On a tab among two or more selected: what to do with all of
//! them. On any other tab: the tab's own menu, its Add to section ▸ among the rest (the selection
//! goes). On a header: rename, fold, remove the section (its tabs stay open), close its tabs. The
//! Recent sidebar's session rows and section headers have theirs too.

use super::*;
use crate::popup::{self, Item, Menu};
use crate::session_menu::{self, Line};
use crate::tabs::sections as sec;
use opencode_i18n::{plural, t};
use super::super::project_head;
use opencode_kit::model::SharedStr;
use rune::{PointerPress, PopupAnchor};
use rune_kit::shell::TabItemStatus;

/// `Bind::GroupTabs` (⌘G by default), as the menus show it.
fn group_keys() -> Vec<String> {
    crate::keymap::Bind::GroupTabs.keycaps()
}

/// Move to section: every section but `except`.
fn move_menu(s: &App, except: Option<&str>) -> Option<Menu> {
    let doc = &sec::state(s).doc;
    let others: Vec<&sec::Section> = doc.sections.iter().filter(|x| Some(x.id.as_str()) != except).collect();
    if others.is_empty() {
        return None;
    }
    Some(others.into_iter().fold(Menu::new(t!("rune.sections.moveTo")).min_width(160.0), |m, x| m.item(Item::new(format!("sec:in:{}", x.id), x.name.clone()))))
}

/// A right-click on tab `uid`.
pub(super) fn tab(s: &mut App, uid: &str, press: PointerPress, tx: &mut Tx) {
    let sel = sec::state(s).selection.uids().to_vec();
    if sel.len() >= 2 && sel.iter().any(|u| u == uid) {
        return batch(s, sel, press.into(), tx);
    }
    sec::clear_selection(s);
    single(s, uid, press.into(), tx);
}

fn batch(s: &mut App, uids: Vec<String>, at: PopupAnchor, tx: &mut Tx) {
    let n = uids.len();
    let sessions = sec::session_count(s, &uids);
    let doc = &sec::state(s).doc;
    let grouped = uids.iter().any(|u| doc.section_of(u).is_some());
    let mut menu = Menu::new(t!("rune.sections.selected", count = n)).min_width(208.0).item(Item::new("sec:new", t!("rune.sections.newWith", count = n)).keycaps(group_keys()));
    if let Some(m) = move_menu(s, None) {
        menu = menu.submenu("sec:move", t!("rune.sections.moveTo"), m);
    }
    if grouped {
        menu = menu.item(Item::new("sec:out", t!("rune.sections.removeFrom")));
    }
    menu = menu.separator().item(Item::new("sec:close", t!("rune.sections.close", count = n)));
    if sessions > 0 {
        menu = menu.item(Item::new("sec:delete", t!("rune.sections.delete", count = sessions)).danger(true));
    }
    menu = menu.separator().item(Item::new("sec:clear", t!("rune.sections.clearSelection")));
    tx.instant();
    let again = at.clone();
    popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        tx.instant();
        let before = (*s.route).clone();
        if let Some(id) = picked {
            run(s, &uids, id, again, tx);
        }
        crate::shell::navigation::archive::animate_unless_switched(s, &before, tx);
    });
}

fn single(s: &mut App, uid: &str, at: PopupAnchor, tx: &mut Tx) {
    session_menu::hydrate(s);
    let Some(t) = s.tab(uid).cloned() else { return };
    let target = crate::view::tab_strip::target(s, &t);
    // No Hide here: Manual lists open tabs, and a hidden session's tab would stay open.
    let lines = session_menu::open_lines(s, &target);
    if lines.is_empty() {
        return;
    }
    s.finish_rename(true);
    s.kernel.slots.get_mut(&session_menu::MENUS).on = Some(target.clone());
    tx.instant();
    popup::open(s, session_menu::menu(&lines), at, tx, move |s: &mut App, picked, tx| {
        s.kernel.slots.get_mut(&session_menu::MENUS).on = None;
        tx.instant();
        let before = (*s.route).clone();
        if let Some(id) = picked {
            session_menu::run(s, &target, id, tx);
        }
        crate::shell::navigation::archive::animate_unless_switched(s, &before, tx);
    });
}

/// Add to section ▸ in side tab `uid`'s own menu (`SessionMenuHost::tab_menu_extra`): a new
/// section, every section (its own checked), and out of its own.
pub(crate) fn tab_menu_lines(s: &App, uid: &str) -> Vec<Line> {
    if !sec::on(s) || s.tab(uid).is_none() {
        return Vec::new();
    }
    vec![Line::Sub { id: "sec:add".into(), title: t!("rune.sections.addTo").into(), enabled: true, menu: add_to(s, uid, group_keys()) }]
}

/// Add to section ▸ for `uid`: a new section (`keys` beside it), every section (its own
/// checked), and out of its own.
fn add_to(s: &App, uid: &str, keys: Vec<String>) -> Menu {
    let doc = &sec::state(s).doc;
    let own = doc.section_of(uid).map(|x| x.id.as_str());
    let mut sub = Menu::new(t!("rune.sections.addTo"))
        .min_width(164.0)
        .item(Item::new("sec:new", t!("rune.sections.new")).icon(&ic::PLUS).keycaps(keys));
    if !doc.sections.is_empty() {
        sub = sub.separator();
        for x in &doc.sections {
            sub = sub.item(Item::new(format!("sec:in:{}", x.id), x.name.clone()).checked(own == Some(x.id.as_str())));
        }
    }
    if own.is_some() {
        sub = sub.separator().item(Item::new("sec:out", t!("rune.sections.removeFrom")));
    }
    sub
}

/// Add to section ▸ in a Recent sidebar row's menu, for session `uid` (open as a tab or not).
pub(crate) fn session_add_to(s: &App, uid: &str) -> Menu {
    add_to(s, uid, Vec::new())
}

/// Runs an item [`session_add_to`] added; `false` for another id.
pub(crate) fn run_session_menu(s: &mut App, uid: &str, id: &str, tx: &mut Tx) -> bool {
    match id {
        "sec:new" => sec::sessions::create(s, uid, tx),
        "sec:out" => sec::sessions::remove(s, uid),
        _ => match id.strip_prefix("sec:in:") {
            Some(section) => sec::sessions::add(s, uid, section),
            None => return false,
        },
    }
    true
}

/// Runs an item [`tab_menu_lines`] added; `false` for another id.
pub(crate) fn run_tab_menu(s: &mut App, uid: &str, id: &str, tx: &mut Tx) -> bool {
    if !id.starts_with("sec:") || s.tab(uid).is_none() {
        return false;
    }
    let uids = [uid.to_owned()];
    match id {
        "sec:new" => sec::create(s, &uids, tx),
        "sec:out" => sec::ungroup(s, &uids),
        _ => match id.strip_prefix("sec:in:") {
            Some(section) if sec::state(s).doc.section_of(uid).is_some_and(|x| x.id == section) => {}
            Some(section) => sec::move_to(s, &uids, section),
            None => return false,
        },
    }
    true
}

fn run(s: &mut App, uids: &[String], id: &str, at: PopupAnchor, tx: &mut Tx) {
    match id {
        "sec:new" => sec::create(s, uids, tx),
        "sec:out" => sec::ungroup(s, uids),
        "sec:close" => sec::close_tabs(s, uids, tx),
        "sec:delete" => confirm_delete(s, uids.to_vec(), at, tx),
        "sec:clear" => sec::clear_selection(s),
        _ => {
            if let Some(section) = id.strip_prefix("sec:in:") {
                sec::move_to(s, uids, section);
            }
        }
    }
}

/// Deleting several sessions asks once more, in place: a second, deliberate press.
fn confirm_delete(s: &mut App, uids: Vec<String>, at: PopupAnchor, tx: &mut Tx) {
    let n = sec::session_count(s, &uids);
    let menu = Menu::new(t!("rune.sections.deleteTitle", count = n))
        .min_width(208.0)
        .group(t!("rune.sections.deleteTitle", count = n))
        .item(Item::new("confirm", t!("rune.sections.deleteConfirm", count = n)).danger(true))
        .item(Item::new("cancel", t!("common.cancel")));
    popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        tx.instant();
        if picked == Some("confirm") {
            sec::delete(s, &uids, tx);
        }
    });
}

fn toggle_mute(s: &mut App, id: &str) {
    sec::update(s, |doc| {
        if let Some(section) = doc.get_mut(id) { section.muted = !section.muted; }
    });
}

/// A right-click on section `id`'s header in the Recent sidebar: rename, fold, remove.
pub(super) fn recent_header(s: &mut App, id: &str, collapsed: bool, at: PopupAnchor, tx: &mut Tx) {
    let Some(section) = sec::state(s).doc.get(id).cloned() else { return };
    let menu = Menu::new(section.name.clone())
        .min_width(192.0)
        .item(Item::new("rename", t!("rune.sections.rename")))
        .item(Item::new("toggle", if collapsed { t!("rune.sections.expand") } else { t!("rune.sections.collapse") }))
        .item(Item::new("mute", if section.muted { t!("sidebar.recent.unmute") } else { t!("sidebar.recent.mute") }))
        .item(Item::new("remove", t!("rune.sections.remove")));
    tx.instant();
    let id = id.to_owned();
    popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        tx.instant();
        match picked {
            Some("rename") => sec::start_rename(s, &id, tx),
            Some("toggle") => sec::sessions::fold(s, &id),
            Some("remove") => sec::remove_section(s, &id, tx),
            Some("mute") => toggle_mute(s, &id),
            _ => {}
        }
    });
}

/// A right-click on section `id`'s header.
pub(super) fn header(s: &mut App, id: &str, at: PopupAnchor, tx: &mut Tx) {
    let Some(section) = sec::state(s).doc.get(id).cloned() else { return };
    let open: Vec<String> = section.members.iter().filter(|u| s.tab(u).is_some()).cloned().collect();
    let menu = Menu::new(section.name.clone())
        .min_width(192.0)
        .item(Item::new("rename", t!("rune.sections.rename")))
        .item(Item::new("toggle", if section.collapsed { t!("rune.sections.expand") } else { t!("rune.sections.collapse") }))
        .item(Item::new("mute", if section.muted { t!("sidebar.recent.unmute") } else { t!("sidebar.recent.mute") }))
        .item(Item::new("remove", t!("rune.sections.remove")))
        .separator()
        .item(Item::new("close", plural!("rune.sections.closeAll", open.len())).enabled(!open.is_empty()));
    tx.instant();
    let id = id.to_owned();
    popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        tx.instant();
        match picked {
            Some("rename") => sec::start_rename(s, &id, tx),
            Some("toggle") => sec::toggle(s, &id, tx),
            Some("remove") => sec::remove_section(s, &id, tx),
            Some("close") => sec::close_tabs(s, &open, tx),
            Some("mute") => toggle_mute(s, &id),
            _ => {}
        }
    });
}

/// A right-click on project group `id`'s header (Manual's Group by Project): the project's menu
/// over the group's open tabs (`project_head`), its Close all in place of Recent's Hide all.
pub(super) fn project_group(s: &mut App, id: &str, at: PopupAnchor, tx: &mut Tx) {
    let g = sec::grouping(s);
    let Some((_, name)) = g.groups.iter().find(|(gid, _)| gid == id) else { return };
    let name = name.clone();
    let collapsed = g.folded.iter().any(|f| f == id);
    let tabs: Vec<usize> = s.tabs.iter().enumerate().filter(|(_, t)| g.group_of(&t.uid()) == id).map(|(i, _)| i).collect();
    let uids: Vec<String> = tabs.iter().filter_map(|&i| s.tabs.get(i)).map(crate::tabs::Tab::uid).collect();
    let unread = tabs
        .iter()
        .filter_map(|&i| s.tabs.get(i))
        .filter(|t| !t.is_draft() && matches!(crate::view::tab_strip::status(s, t), Some(TabItemStatus::Unread | TabItemStatus::Failed)))
        .map(|t| (t.server.clone(), SharedStr::from(t.id.as_str())))
        .collect();
    let section = sec::Section { id: id.to_owned(), name: name.clone(), collapsed, members: uids.clone(), ..sec::Section::default() };
    let project = super::header::group_project(s, &section, &tabs);
    let (server, project) = match super::header::group_place(s, &tabs, project) {
        Some((server, project)) => (server, Some(project)),
        None => (crate::servers::runtime::active(s).clone(), None),
    };
    let fold_id = id.to_owned();
    let group = project_head::Group {
        server,
        name,
        project,
        unread,
        clear: project_head::Clear::Close(uids),
        collapsed,
        fold: std::rc::Rc::new(move |s: &mut App, tx: &mut Tx| sec::toggle(s, &fold_id, tx)),
    };
    project_head::open_menu(s, group, at, tx);
}
