//! Unarchive from Search sessions. A row's Unarchive lists the session again at once on its
//! server, as the Inbox's Unarchive does (`App::unarchive_session`, which puts it back if the
//! server refuses); Show archived sessions' restore waits for the server, then opens it.

use opencode_kit::model::{OptTimestamp, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::entries::{Action, Entry};
use crate::{Restore, Switcher, SwitcherHost, SwitcherMode, close_with_tx};

impl Switcher {
    /// What the search knows of session `id` on `server`: searches `server`'s remote snapshot
    /// first when `!same_peer(server, active_server)`, and consults `loaded` only when
    /// `same_peer(server, active_server)`.
    pub fn known_session(
        &self,
        active_server: &ServerKey,
        server: &ServerKey,
        id: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> Option<&SessionInfo> {
        if !same_peer(server, active_server) {
            return self.remotes.iter().filter(|r| same_peer(&r.server, server)).find_map(|r| r.session(id));
        }
        self.loaded
            .iter()
            .find(|s| s.id == id)
            .or_else(|| self.remotes.iter().filter(|r| same_peer(&r.server, server)).find_map(|r| r.session(id)))
    }

    /// Its copies of session `id` say `archived` now: an Unarchive made, or one refused.
    pub fn set_archived(&mut self, id: &str, archived: Option<i64>) {
        self.set_loaded_archived(id, archived);
        for r in &mut self.remotes {
            r.set_archived(id, archived);
        }
    }

    /// Its copies of session `id` on `server` say `archived` now: updates matching remote snapshots
    /// for `server`, and updates `loaded` (bumping `loaded_rev`) only when
    /// `same_peer(server, active_server)`.
    pub fn set_archived_on(
        &mut self,
        active_server: &ServerKey,
        server: &ServerKey,
        id: &str,
        archived: Option<i64>,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) {
        for r in &mut self.remotes {
            if same_peer(&r.server, server) {
                r.set_archived(id, archived);
            }
        }
        if same_peer(server, active_server) {
            self.set_loaded_archived(id, archived);
        }
    }

    fn set_loaded_archived(&mut self, id: &str, archived: Option<i64>) {
        let ts = OptTimestamp::from_option(archived);
        let mut touched = false;
        for s in self.loaded.iter_mut().filter(|s| s.id == id) {
            s.set_archived(ts);
            touched = true;
        }
        if touched {
            self.loaded_rev = self.loaded_rev.wrapping_add(1);
        }
    }
}

/// An archived row's Unarchive: the session is listed again without opening, and the row shows
/// it at once (undimmed, or gone from the archived list).
pub(crate) fn unarchive_row(host: &mut dyn SwitcherHost, server: &ServerKey, id: &str, tx: &mut Tx) {
    tx.instant();
    unarchive(host, server, id);
}

fn set_archived_host(host: &mut dyn SwitcherHost, loaded_owner: &ServerKey, server: &ServerKey, id: &str, archived: Option<i64>) {
    let is_owner = host.same_peer_key(server, loaded_owner);
    let len = host.switcher().remotes.len();
    for i in 0..len {
        let matched = {
            let h: &dyn SwitcherHost = &*host;
            h.same_peer_key(&h.switcher().remotes[i].server, server)
        };
        if matched {
            host.switcher_mut().remotes[i].set_archived(id, archived);
        }
    }
    if is_owner && host.switcher().loaded.iter().any(|s| s.id == id) {
        host.switcher_mut().set_loaded_archived(id, archived);
    }
}

/// Archived session `id` on `server` listed again, from any list that shows it (Search
/// sessions, the sidebar's Archived list): the window's lists at once, a refusal filing it back,
/// and the search's copies. Whether its write went.
pub fn unarchive(host: &mut dyn SwitcherHost, server: &ServerKey, id: &str) -> bool {
    let sent = host.unarchive_row(server, id);
    if sent {
        let owner = host.foreground_server();
        set_archived_host(host, &owner, server, id, None);
    }
    sent
}

/// The archived session a row's Unarchive lists again, on its server.
pub(crate) fn unarchive_target(s: &dyn SwitcherHost, e: &Entry) -> Option<(ServerKey, String)> {
    if !e.archived || !matches!(s.switcher().mode, SwitcherMode::Sessions | SwitcherMode::Archived | SwitcherMode::QuickOpen) {
        return None;
    }
    match &e.action {
        Action::Session(id) => Some((s.active_server(), id.clone())),
        Action::RemoteSession { server, id } => Some((server.clone(), id.clone())),
        _ => None,
    }
}

/// The checked-out server answered a restore of archived session `id` (or it timed out, `ok` false).
pub fn restore_replied(host: &mut dyn SwitcherHost, id: String, ok: bool, why: &str, tx: &mut Tx) {
    let server = host.active_server();
    restore_replied_on(host, &server, id, ok, why, tx);
}

/// `server` answered a restore of archived session `id` (or it timed out, `ok` false).
pub fn restore_replied_on(host: &mut dyn SwitcherHost, server: &ServerKey, id: String, ok: bool, why: &str, tx: &mut Tx) {
    let (ours, is_detached) = {
        let h: &dyn SwitcherHost = &*host;
        match &h.switcher().restore {
            Restore::Restoring { server: s, session, .. } => (h.same_peer_key(s, server) && *session == id, false),
            Restore::Detached { server: s, session, .. } => (false, h.same_peer_key(s, server) && *session == id),
            Restore::Idle => (false, false),
        }
    };
    if !ours {
        let detached = if is_detached {
            match std::mem::take(&mut host.switcher_mut().restore) {
                Restore::Detached { fallback, .. } => Some(fallback),
                _ => None,
            }
        } else {
            None
        };
        // Restored after the dialog stopped waiting: it shows as restored, and no tab opens.
        if ok {
            listed_again(host, server, &id, detached);
        }
        return;
    }
    let prev = std::mem::take(&mut host.switcher_mut().restore);
    let fallback = match prev {
        Restore::Restoring { fallback, .. } => fallback,
        _ => None,
    };
    if !ok {
        // Timeout (`why.is_empty()`): the HTTP request may still succeed later, so retain only
        // this single fallback row in `Restore::Detached` until the late reply lands.
        if why.is_empty()
            && let Some(fallback) = fallback
        {
            host.switcher_mut().restore = Restore::Detached { server: server.clone(), session: id, fallback };
        }
        let title = opencode_i18n::t!("common.requestFailed");
        host.toast_fail(title.to_owned(), (if why.is_empty() { title } else { why }).to_owned());
        return;
    }
    listed_again(host, server, &id, fallback);
    close_with_tx(host, false, tx);
    host.open_restored_session(server, &id, tx);
}

/// `server` restored session `id`: the window lists it (from what the search found for
/// `server`, if the window had never listed it), and the search's copies for `server` say so.
fn listed_again(host: &mut dyn SwitcherHost, server: &ServerKey, id: &str, fallback: Option<Box<SessionInfo>>) {
    let checked_out = host.active_server();
    let loaded_owner = host.foreground_server();
    if host.same_peer_key(server, &checked_out) {
        if host.session(id).is_none() {
            let found = fallback.map(|s| *s).or_else(|| {
                let h: &dyn SwitcherHost = &*host;
                h.switcher().known_session(&loaded_owner, server, id, |a, b| h.same_peer_key(a, b)).cloned()
            });
            if let Some(s) = found {
                host.push_session(s);
            }
        }
        host.unarchive_session_locally(id);
    }
    set_archived_host(host, &loaded_owner, server, id, None);
}
