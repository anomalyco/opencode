//! Sections in the shared sidebar. As with `pins`, the window's own (`tabs::sections`) stay what
//! the lists read; this carries their edits to the shared ones, and the shared ones' changes back.
//! Folds stay this app's own, and so do drafts, which are only here.

use opencode_kit::servers::ServerKey;
use opencode_sidebar::{Wanted, session_key};

use super::{Shared, with_shared};
use crate::App;
use crate::tabs::sections::{self, Doc, Section, model};
use crate::tabs::{session_uid, session_uid_eq};

const FACT: &str = "section";

impl Shared {
    /// The followed server and ID of the session that section member `uid` is. None for a draft
    /// or another server's session.
    fn session_of<'a>(&self, uid: &'a str) -> Option<(&ServerKey, &'a str)> {
        if !model::lasting(uid) {
            return None;
        }
        let id = uid.split_once('~').map_or(uid, |(id, _)| id);
        self.servers.keys().find(|server| session_uid_eq(server, id, uid)).map(|server| (server, id))
    }

    /// The shared sections as the window's, with the members of `mine` that `kept` picks where
    /// they were.
    fn sections(&self, mine: &Doc, kept: impl Fn(&str) -> bool) -> Doc {
        let copies = self.copies();
        let mut doc = Doc::default();
        for section in opencode_sidebar::sections(&copies) {
            let members = section.members.iter().map(|item| session_uid(&ServerKey::new(&item.server), &item.id)).collect();
            let collapsed = mine.get(&section.id).is_some_and(|own| own.collapsed);
            doc.sections.push(Section { id: section.id, name: section.name, collapsed, members });
        }
        let mut before = mine.clone();
        before.sections.retain(|section| !opencode_sidebar::is_deleted(&copies, &section.id));
        let shared: Vec<String> = before.sections.iter().flat_map(|section| &section.members).filter(|uid| !kept(uid)).cloned().collect();
        model::keep_unlisted(&mut doc, &before, &shared, None);
        doc.sections.retain(|section| !section.members.is_empty());
        doc
    }

    /// Shares what turned `before` into `after`. Section `removed` was removed, not only emptied.
    fn edit_sections(&mut self, before: &Doc, after: &Doc, removed: Option<&str>, now: i64) {
        let mut copies = self.copies();
        let mut changes = Vec::new();
        if let Some(id) = removed {
            changes.extend(opencode_sidebar::delete(&mut copies, id, now));
        }
        for section in &before.sections {
            if removed == Some(section.id.as_str()) {
                continue;
            }
            for uid in &section.members {
                let Some((server, id)) = self.session_of(uid) else { continue };
                if after.section_of(uid).is_none()
                    && let Some(entries) = copies.get(server.as_str())
                {
                    changes.push((server.as_str().to_owned(), opencode_sidebar::take_back(entries, id, FACT, now)));
                }
            }
        }
        let mut wanted = Vec::new();
        for section in &after.sections {
            let members: Vec<(&str, &str)> = section.members.iter().filter_map(|uid| self.session_of(uid)).map(|(server, id)| (server.as_str(), id)).collect();
            if !members.is_empty() {
                wanted.push(Wanted { id: &section.id, name: &section.name, members });
            }
        }
        changes.extend(opencode_sidebar::arrange_sections(&mut copies, &wanted, now));
        for (server, change) in changes {
            self.edit(&ServerKey::new(&server), vec![change]);
        }
    }
}

/// The window changed its sections, which were `before`. Section `removed` was removed.
pub fn changed(s: &App, before: &Doc, removed: Option<&str>) {
    with_shared(|shared| shared.edit_sections(before, &sections::state(s).doc, removed, *s.now_ms));
}

/// The first time `server` is followed: sessions of it that the shared sidebar has in no section
/// go in with the section they have here, or into the shared one of the same name.
pub(super) fn join(s: &App, server: &ServerKey, now: i64) {
    let mut mine = sections::state(s).doc.clone();
    with_shared(|shared| {
        let copies = shared.copies();
        let theirs = opencode_sidebar::sections(&copies);
        for section in &mut mine.sections {
            if theirs.iter().any(|x| x.id == section.id) || opencode_sidebar::is_deleted(&copies, &section.id) {
                continue;
            }
            if let Some(same) = theirs.iter().find(|x| x.name.eq_ignore_ascii_case(&section.name)) {
                section.id.clone_from(&same.id);
            }
        }
        let missing = |uid: &str| {
            shared.session_of(uid).is_some_and(|(of, id)| of == server && !copies.get(of.as_str()).is_some_and(|entries| entries.contains_key(&session_key(id, FACT))))
        };
        let wanted = shared.sections(&mine, missing);
        shared.edit_sections(&wanted, &wanted, None, now);
    });
}

/// Shows the shared sections in the window. Drafts and the sessions of a server that isn't
/// followed stay where they are. Whether anything changed.
pub(super) fn follow(s: &mut App) -> bool {
    let mine = &sections::state(s).doc;
    let next = with_shared(|shared| (!shared.servers.is_empty()).then(|| shared.sections(mine, |uid| shared.session_of(uid).is_none())));
    let Some(Some(next)) = next else { return false };
    sections::follow(s, next)
}