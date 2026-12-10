//! Unarchive from Search sessions. A row's Unarchive lists the session again at once on its
//! server, as the Inbox's Unarchive does (`App::unarchive_session`, which puts it back if the
//! server refuses); Show archived sessions' restore waits for the server, then opens it.

use opencode_kit::model::{OptTimestamp, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::entries::{Action, Entry};
use crate::{Restore, Switcher, SwitcherHost, SwitcherMode, close};

impl Switcher {
    /// What the search knows of session `id` on `server`: what its server found, else the
    /// other servers' lists.
    pub fn known_session(&self, server: &ServerKey, id: &str) -> Option<&SessionInfo> {
        self.loaded.iter().find(|s| s.id == id).or_else(|| self.remotes.iter().find(|r| r.server == *server).and_then(|r| r.session(id)))
    }

    /// Its copies of session `id` say `archived` now: an Unarchive made, or one refused.
    pub fn set_archived(&mut self, id: &str, archived: Option<i64>) {
        for s in self.loaded.iter_mut().filter(|s| s.id == id) {
            s.set_archived(OptTimestamp::from_option(archived));
        }
        for r in &mut self.remotes {
            r.set_archived(id, archived);
        }
    }
}

/// An archived row's Unarchive: the session is listed again without opening, and the row shows
/// it at once (undimmed, or gone from the archived list).
pub(crate) fn unarchive_row(host: &mut dyn SwitcherHost, server: &ServerKey, id: &str, tx: &mut Tx) {
    tx.instant();
    unarchive(host, server, id);
}

/// Archived session `id` on `server` listed again, from any list that shows it (Search
/// sessions, the sidebar's Archived list): the window's lists at once, a refusal filing it back,
/// and the search's copies. Whether its write went.
pub fn unarchive(host: &mut dyn SwitcherHost, server: &ServerKey, id: &str) -> bool {
    let sent = host.unarchive_row(server, id);
    if sent {
        host.switcher_mut().set_archived(id, None);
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

/// The server answered a restore of archived session `id` (or it timed out, `ok` false).
pub fn restore_replied(host: &mut dyn SwitcherHost, id: String, ok: bool, why: &str, tx: &mut Tx) {
    let ours = matches!(&host.switcher().restore, Restore::Restoring { session, .. } if *session == id);
    if !ours {
        let detached = match &host.switcher().restore {
            Restore::Detached { session, .. } if *session == id => {
                match std::mem::take(&mut host.switcher_mut().restore) {
                    Restore::Detached { fallback, .. } => Some(fallback),
                    _ => None,
                }
            }
            _ => None,
        };
        // Restored after the dialog stopped waiting: it shows as restored, and no tab opens.
        if ok {
            listed_again(host, &id, detached);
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
            host.switcher_mut().restore = Restore::Detached { session: id, fallback };
        }
        let title = opencode_i18n::t!("common.requestFailed");
        host.toast_fail(title.to_owned(), (if why.is_empty() { title } else { why }).to_owned());
        return;
    }
    listed_again(host, &id, fallback);
    close(host, false);
    host.open_inbox_session(&id, tx);
}

/// The server restored session `id`: the window lists it (from what the search found, if the
/// window had never listed it), and the search's copies say so.
fn listed_again(host: &mut dyn SwitcherHost, id: &str, fallback: Option<Box<SessionInfo>>) {
    if host.session(id).is_none()
        && let Some(s) = fallback
            .map(|s| *s)
            .or_else(|| host.switcher().loaded.iter().find(|s| s.id == id).cloned())
    {
        host.push_session(s);
    }
    host.unarchive_session_locally(id);
    host.switcher_mut().set_archived(id, None);
}
