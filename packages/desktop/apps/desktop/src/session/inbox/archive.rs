//! Archive and Unarchive, made in the window (`inbox.archive`, `inbox.unarchive`): the session
//! moves at once and its write goes; `moves` puts it back if the server refuses, and
//! `crate::undo` offers an archive back (its toast, ⌘Z).

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::{App, Route};

impl App {
    /// Archive (`inbox.archive`): beyond Desktop, which waits for the server, the session leaves
    /// the list and its tabs at once; a refusal puts it back (`archive_moves`).
    pub fn archive_session(&mut self, id: &str, tx: &mut Tx) {
        self.archive_session_as(id, crate::undo::By::Person, tx);
    }

    /// [`Self::archive_session`], made `by` a person or by ⇧⌘Z redoing an undone archive.
    pub(crate) fn archive_session_as(&mut self, id: &str, by: crate::undo::By, tx: &mut Tx) {
        let now = *self.now_ms;
        let here = crate::servers::runtime::active(self).clone();
        // Only root sessions archive; subagents follow their root.
        if self.session(id).is_none_or(|s| s.parent.is_some()) {
            return;
        }
        crate::tabs::pins::unpin_session(self, id);
        let gone_key = crate::tabs::session_uid(&here, id);
        let archive_current = self.nav_current().as_deref() == Some(gone_key.as_str())
            || matches!(&*self.route, Route::Session { server, id: rid }
                if !self.settings_open() && *server == here && self.ancestors(rid).any(|a| a == id));
        let Some(info) = self.sessions.iter_mut().find(|s| s.id == id) else { return };
        let at = opencode_kit::model::OptTimestamp::some(info.archived().unwrap_or(now));
        info.set_archived(at);
        let info = info.clone();
        self.inbox_file(info);
        let session_list = self.session_list_surface();
        let tab = self.tabs.iter().find(|t| t.is(&here, id) && !t.is_draft()).map(crate::tabs::Tab::uid);
        let was = if session_list {
            if archive_current { super::moves::TabWas::Shown } else { super::moves::TabWas::Absent }
        } else {
            match &tab {
                None => super::moves::TabWas::Absent,
                Some(uid) if self.current_tab().as_deref() == Some(uid.as_str()) => super::moves::TabWas::Shown,
                Some(_) => super::moves::TabWas::Behind,
            }
        };
        let close = if session_list { None } else { tab.as_deref() };
        if let Some(uid) = close {
            // Its page goes now, the tab next frame, on its springs (`tabs::strip_motion`).
            crate::tabs::strip_motion::close(self, uid, tx);
        } else {
            if archive_current {
                self.go_home(tx);
            }
            let routed_family = matches!(&*self.route, Route::Session { server, id: rid }
                if *server == here
                    && (rid == id
                        || self.ancestors(rid).any(|a| a == id)
                        || self.ancestors(id).any(|a| a == rid.as_str()))
            );
            if !routed_family && !(session_list && tab.is_some()) {
                self.hibernate_browser_tabs_for_session(&here, id);
            }
        }
        let sent = crate::servers::runtime::with_server(self, &here, |s| {
            let sent = send_archive_write(s, &here, id, true);
            s.archive_move_sent(id, super::moves::Was::Listed { tab: was }, sent, tx);
            sent
        })
        .unwrap_or(false);
        if sent {
            // Beyond Desktop: the toast offers it back, tab and all, and so does ⌘Z.
            // As it showed: the page shown (a tab or not), a tab behind it, or neither.
            let shown = if archive_current { super::moves::TabWas::Shown } else { was };
            crate::undo::archived(self, (here, id.to_owned()), shown, by);
        }
    }

    /// A session archived elsewhere (`session.archived`): its open tabs close through
    /// [`crate::tabs::strip_motion::close`], so the page switches away and the tabs stay in
    /// Recently closed (⇧⌘T), unless an archive or unarchive of it made here is still in flight
    /// (an Archive followed by Undo before the echo arrives keeps its restored tab). Returns
    /// `(moved, closed)`: whether the page switched away, and whether any tab closed.
    pub(crate) fn close_archived_session_tabs(&mut self, server: &ServerKey, id: &str, tx: &mut Tx) -> (bool, bool) {
        if self.sidebar_inbox.moves.pending(server, id) {
            return (false, false);
        }
        if self.session_list_surface() {
            let archived_current = self.nav_current().as_deref() == Some(crate::tabs::session_uid(server, id).as_str())
                || matches!(&*self.route, Route::Session { server: on, id: rid }
                    if !self.settings_open() && on == server && self.ancestors(rid).any(|a| a == id));
            if archived_current {
                self.go_home(tx);
            }
            return (archived_current, false);
        }
        let uids: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| !t.is_draft() && t.server == *server && t.id == id && !crate::tabs::strip_motion::closing(self, t))
            .map(crate::tabs::Tab::uid)
            .collect();
        if uids.is_empty() {
            return (false, false);
        }
        let moved = self.current_tab_str().is_some_and(|cur| uids.iter().any(|u| u.as_str() == cur));
        for uid in &uids {
            crate::tabs::strip_motion::close(self, uid, tx);
        }
        (moved, true)
    }

    /// Moves an archived root session to the front of the archived list (`inbox-archive.ts`, `opencode#67546`).
    pub(crate) fn inbox_file(&mut self, info: SessionInfo) {
        if info.parent.is_some() { return; }
        let here = crate::servers::runtime::active(self).clone();
        let id_owned = info.id.to_string();
        #[cfg(not(target_arch = "wasm32"))]
        crate::restore::copies::meta::update_if_cached(self, &here, &id_owned, crate::restore::session_meta_of(&info));
        self.hide_home_project_sessions(&here, std::slice::from_ref(&id_owned));
        let filed = &mut self.sidebar_inbox.archives.entry(here).or_default().list;
        match filed.iter().position(|a| a.id == info.id) {
            // Filed again: replace it in place and move it first with one shift of its prefix.
            Some(at) => {
                if filed[at + 1..].iter().any(|a| a.id == info.id) {
                    let mut seen = false;
                    filed.retain(|a| a.id != info.id || !std::mem::replace(&mut seen, true));
                }
                filed[at] = info;
                filed[..=at].rotate_right(1);
            }
            None => filed.insert(0, info),
        }
    }

    /// Unarchive (`inbox.unarchive`): beyond Desktop, which waits for the server, it comes back
    /// to its group at once; a refusal files it again (`archive_moves`).
    pub fn unarchive_session(&mut self, id: &str) {
        self.unarchive_session_sent(id);
    }

    /// [`Self::unarchive_session`]; whether its write went.
    pub(crate) fn unarchive_session_sent(&mut self, id: &str) -> bool {
        let was = self.session(id).or_else(|| self.inbox_archived().iter().find(|a| a.id == id)).and_then(|i| i.archived().get());
        let server = crate::servers::runtime::active(self).clone();
        self.unarchive_session_locally(id);
        let sent = send_archive_write(self, &server, id, false);
        if let Some(at) = was {
            // Putting an archived session back opens no tab: nothing here acts on the window.
            self.archive_move_sent(id, super::moves::Was::Archived(at), sent, &mut Tx::default());
        }
        sent
    }

    /// Shows the session as restored: off the archived list, and among the sessions, not
    /// archived (`inbox-model.ts` `move`).
    pub(crate) fn unarchive_session_locally(&mut self, id: &str) {
        let here = crate::servers::runtime::active(self).clone();
        let filed = self.sidebar_inbox.archives.get_mut(&here).and_then(|a| a.list.iter().position(|a| a.id == id).map(|at| a.list.remove(at)));
        match self.sessions.iter_mut().find(|s| s.id == id) {
            Some(info) => info.set_archived(opencode_kit::model::OptTimestamp::NONE),
            None => if let Some(mut info) = filed {
                info.set_archived(opencode_kit::model::OptTimestamp::NONE);
                self.sessions.insert(0, info);
            },
        }
        #[cfg(not(target_arch = "wasm32"))]
        crate::restore::copies::meta::set_archived_if_cached(self, &here, id, false);
        self.note_tab_titles();
        self.invalidate_home_project_sessions(&here);
    }
}

/// Sends an archive (`archive == true`) or unarchive request for `session` to `server`, which
/// the window is checked out on (`with_server`). Uses the window's serial write lane when it is
/// attached; a parked server the window never connected to has no writer, so the request goes
/// straight to its server handle instead of failing with "disconnected".
fn send_archive_write(s: &mut App, server: &ServerKey, session: &str, archive: bool) -> bool {
    if s.fixture_run.stage.is_some() {
        return true;
    }
    if !matches!(&*s.source, crate::Source::Live { writes: None, .. }) {
        let write = if archive {
            opencode_kit::client::Write::Archive(session.to_owned())
        } else {
            opencode_kit::client::Write::Unarchive(session.to_owned())
        };
        return s.write(write);
    }
    let server_key = server.clone();
    let session_id = session.to_owned();
    s.job_async(move |srv| async move {
        let result = if archive {
            srv.archive(&session_id).await
        } else {
            srv.unarchive(&session_id).await
        };
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let ok = result.is_ok();
            if let Err(ref error) = result {
                crate::status_toast::failed_wire_on(
                    s,
                    &server_key,
                    opencode_i18n::t!("common.requestFailed"),
                    error,
                );
            }
            s.archive_move_replied_on(&server_key, &session_id, archive, ok, tx);
        }) as crate::jobs::Apply
    });
    true
}
