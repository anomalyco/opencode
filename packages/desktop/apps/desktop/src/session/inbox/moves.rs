//! Archive and Unarchive, sent. Desktop asks the server first and moves the session when it has
//! answered (`shell/titlebar/inbox-model.ts:476-492`, `session/commands/use-session-commands.tsx:
//! 359-391`, `shell/titlebar/recent-sessions.tsx:914`), so a session the server refuses to move
//! stays where it is, with a toast. Beyond Desktop the window shows the move at once, so a move
//! the server refuses is put back: the session where it was, its tab in its place again, the
//! page it showed back on it, the Undo offer gone, and Desktop's toast. A session that was not the
//! page shown comes back without being shown: Desktop, which moved nothing, leaves the page
//! where it is (`inbox-model.ts:476-487`: the move and the tabs' removal run only once the server
//! has answered).
//!
//! One machine for the moves in flight. A session's writes reach its server in the order they
//! were made (`opencode-kit`'s write lanes), so its answers come back in the order its moves went.

use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::App;

/// Where a session stood before a move, for putting it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Was {
    /// Listed, and archived by the move, which closed its tab.
    Listed { tab: TabWas },
    /// Archived at this time (wall-clock ms), and listed again by the move.
    Archived(i64),
    /// The navigation Restore action also unhides the session, but only after acceptance.
    Restore { at: i64, hidden_at: Option<i64> },
}

/// The window's tab for a session when its archive closed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabWas {
    /// It had none.
    Absent,
    /// One that was not the page shown.
    Behind,
    /// The page shown.
    Shown,
}

/// A move the window made and asked `server` for.
#[derive(Clone, Debug)]
struct Move {
    server: ServerKey,
    session: String,
    was: Was,
}

/// The moves sent and not answered yet, oldest first.
#[derive(Clone, Debug, Default)]
pub struct Moves(Vec<Move>);

pub enum Event<'a> {
    /// The window moved `session` and asked `server` for it.
    Sent { server: ServerKey, session: String, was: Was },
    /// `server` answered an archive (`archive`) or an unarchive of `session`. A write that
    /// couldn't go answers at once, refused; a story's, which goes nowhere, at once, taken.
    Replied { server: &'a ServerKey, session: &'a str, archive: bool, ok: bool },
}

#[derive(Debug)]
pub enum Effect {
    Unhide { server: ServerKey, session: String, hidden_at: Option<i64> },
    /// The server refused the move: show `session` on `server` as it `was`.
    PutBack { server: ServerKey, session: String, was: Was },
}

impl Moves {
    /// Whether `session` on `server` has an archive or unarchive move still in flight.
    pub(crate) fn pending(&self, server: &ServerKey, session: &str) -> bool {
        self.0.iter().any(|m| m.server == *server && m.session == session)
    }

    pub fn step(&mut self, event: Event<'_>) -> Option<Effect> {
        match event {
            Event::Sent { server, session, was } => {
                self.0.push(Move { server, session, was });
                None
            }
            Event::Replied { server, session, archive, ok } => {
                let at = self.0.iter().position(|m| m.server == *server && m.session == session && matches!(m.was, Was::Listed { .. }) == archive)?;
                let Move { server, session, was } = self.0.remove(at);
                if ok {
                    return match was {
                        Was::Restore { hidden_at, .. } => Some(Effect::Unhide { server, session, hidden_at }),
                        _ => None,
                    };
                }
                // What the window did to the session after this move stood on it: those moves'
                // answers put nothing back.
                self.0.retain(|m| !(m.server == server && m.session == session));
                Some(Effect::PutBack { server, session, was })
            }
        }
    }
}

impl App {
    /// Navigation distinguishes a local Unhide from a server-backed Restore. An undo or
    /// a search result's Unarchive continues to use the ordinary archive move.
    pub(crate) fn restore_nav_session(&mut self, id: &str, tx: &mut Tx) {
        let server = crate::servers::runtime::active(self).clone();
        let Some(info) = self.session(id).or_else(|| self.inbox_archived().iter().find(|a| a.id == id)) else { return };
        let Some(at) = info.archived().get() else {
            if !self.sidebar_inbox.moves.pending(&server, id) {
                crate::shell::navigation::hide::restore(self, &server, id);
            }
            return;
        };
        if info.parent.is_some() {
            return;
        }
        let hidden_at = crate::session_menu::preferences::hidden_at(&server, id);
        self.unarchive_session_locally(id);
        let sent = self.write(opencode_kit::client::Write::Unarchive(id.to_owned()));
        self.archive_move_sent(id, Was::Restore { at, hidden_at }, sent, tx);
    }

    /// Runs `event` through the moves in flight and carries out what it asks.
    pub(crate) fn archive_move(&mut self, event: Event<'_>, tx: &mut Tx) {
        let (server, session, was) = match self.sidebar_inbox.moves.step(event) {
            None => return,
            Some(Effect::Unhide { server, session, hidden_at }) => {
                // A new Hide command while the write was in flight takes precedence.
                if crate::session_menu::preferences::hidden_at(&server, &session) == hidden_at {
                    crate::shell::navigation::hide::restore(self, &server, &session);
                }
                return;
            }
            Some(Effect::PutBack { server, session, was }) => (server, session, was),
        };
        if let Was::Listed { tab } = was {
            crate::servers::runtime::with_server(self, &server, |s| {
                s.unarchive_session_locally(&session);
                crate::undo::withdraw_archived(s, &server, &session);
            });
            // Its tab as it was, its close called off if it hasn't run yet.
            crate::tabs::strip_motion::restore(self, &server, &session, tab, tx);
            return;
        }
        let active_server = if self.live() {
            crate::servers::runtime::desired(self)
        } else {
            crate::servers::runtime::active(self).clone()
        };
        crate::servers::runtime::with_server(self, &server, |s| match was {
            Was::Listed { .. } => {}
            Was::Archived(at) | Was::Restore { at, .. } => {
                // Search sessions' copies too, which its row's Unarchive cleared.
                opencode_feature_switcher::SwitcherHost::switcher_mut(s).set_archived_on(
                    &active_server,
                    &server,
                    &session,
                    Some(at),
                    crate::servers::runtime::same_peer_key,
                );
                let Some(info) = s.sessions.iter_mut().find(|i| i.id == session) else { return };
                info.set_archived(opencode_kit::model::OptTimestamp::some(at));
                let info = info.clone();
                s.inbox_file(info);
            }
        });
    }

    /// The move of `session` on the server the window works against was just made and its write
    /// made (`sent`: it went).
    pub(crate) fn archive_move_sent(&mut self, session: &str, was: Was, sent: bool, tx: &mut Tx) {
        let server = crate::servers::runtime::active(self).clone();
        self.archive_move(Event::Sent { server: server.clone(), session: session.to_owned(), was }, tx);
        if self.fixture_run.stage.is_some() || !sent {
            self.archive_move(Event::Replied { server: &server, session, archive: matches!(was, Was::Listed { .. }), ok: sent }, tx);
        }
    }

    /// The server the window works against answered an archive (`archive`) or an unarchive of
    /// `session` this window sent.
    pub(crate) fn archive_move_replied(&mut self, session: &str, archive: bool, ok: bool, tx: &mut Tx) {
        let server = crate::servers::runtime::active(self).clone();
        self.archive_move(Event::Replied { server: &server, session, archive, ok }, tx);
    }
}
