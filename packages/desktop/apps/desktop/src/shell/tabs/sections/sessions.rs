//! Sections from the Recent sidebar, which lists every session, open as a tab or not: a session
//! goes into a section, a new one or out of its own by its uid (`tabs::session_uid`, its tab's).
//! A section folds there in its persisted `collapsed` flag (`section:<id>` in the list).

use opencode_i18n::t;
use rune::Tx;

use super::{Section, model, naming, naming_step, state, state_mut, update};
use crate::App;

/// Session `uid` to the end of section `id`.
pub fn add(s: &mut App, uid: &str, id: &str) {
    let doc = &state(s).doc;
    if doc.get(id).is_none() || doc.section_of(uid).is_some_and(|x| x.id == id) {
        return;
    }
    let uid = uid.to_owned();
    update(s, |d| {
        d.pull(std::slice::from_ref(&uid));
        if let Some(sec) = d.get_mut(id) {
            sec.members.push(uid);
        }
    });
}

/// A new section of session `uid`, after the others, its name field open in its header.
pub fn create(s: &mut App, uid: &str, tx: &mut Tx) {
    let id = crate::windows::store::new_id();
    let name = state(s).doc.unique_name(t!("rune.sections.new"), &id);
    let section = Section { id: id.clone(), name: name.clone(), collapsed: false, members: vec![uid.to_owned()] };
    update(s, |d| {
        d.pull(&section.members);
        d.sections.push(section);
    });
    naming_step(s, naming::Event::Start { section: &id, text: "", before: &name, created: true }, tx);
    tx.scroll_into_view_in(crate::shell::navigation::list::SCROLL_KEY, format!("nav-vhdr-{}", list_id(&id)));
}

/// Session `uid` out of its section.
pub fn remove(s: &mut App, uid: &str) {
    if state(s).doc.section_of(uid).is_some() {
        let gone = [uid.to_owned()];
        update(s, |d| d.pull(&gone));
    }
}

/// Folds or unfolds a person's own section `id` in the Recent sidebar. The fold is the
/// persisted `Section::collapsed` shared with Manual, so it survives a relaunch
/// (opencode#72347).
pub fn fold(s: &mut App, id: &str, tx: &mut Tx) {
    fold_list_id(s, &list_id(id), tx);
}

/// Folds or unfolds a Recent list section by its list id (`section:<id>` for a person's
/// own section, `project:<server>\0<project>` / `project:none` for a project group).
/// Project groups and own sections fold in the persisted sections state shared with
/// Manual (`folded`, `Section::collapsed`); the automatic sections (status, date,
/// server, …) keep the list's own in-memory collapse state.
pub fn fold_list_id(s: &mut App, id: &str, tx: &mut Tx) {
    if let Some(raw) = id.strip_prefix("section:") {
        super::toggle(s, raw, tx);
    } else if id == crate::shell::navigation::view_model::NO_PROJECT {
        super::toggle(s, model::GROUP, tx);
    } else if id.starts_with(model::GROUP) {
        super::toggle(s, id, tx);
    } else {
        let c = &mut crate::shell::navigation::state_mut(s).collapsed;
        if !c.remove(id) {
            c.insert(id.to_owned());
        }
    }
}

/// Expands the project group `id` (`model::GROUP` format, as Manual stores it) in the
/// persisted folds, if it was folded; the in-memory set is left to the caller.
pub fn unfold_group(s: &mut App, id: &str) {
    if state(s).folded.iter().any(|f| f == id) {
        state_mut(s).folded.retain(|f| f != id);
        update(s, |_| {});
    }
}

/// Section `id`'s own id among the Recent sidebar's sections.
pub fn list_id(id: &str) -> String {
    format!("section:{id}")
}
