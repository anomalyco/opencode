//! Archive and Unarchive, sent. Desktop adapter over
//! [`opencode_runtime::machines::archive_trail::Moves`].

use opencode_kit::servers::ServerKey;
pub(super) use opencode_runtime::machines::archive_trail::{Moves, TabWas, Was};
use opencode_runtime::machines::archive_trail::{MoveEffect as Effect, MoveEvent as Event};
use rune::Tx;

use crate::App;

impl App {
    /// Runs `event` through the moves in flight and carries out what it asks.
    pub(crate) fn archive_move(&mut self, event: Event<'_>, tx: &mut Tx) {
        let Some(Effect::PutBack { server, session, was }) = self.sidebar_inbox.moves.step(event) else { return };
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
            Was::Archived(at) => {
                // Search sessions' copies too, which its row's Unarchive cleared.
                crate::workspace::search::split::set_archived_on(
                    s,
                    &active_server,
                    &server,
                    &session,
                    Some(at),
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

    /// `server` answered an archive (`archive`) or an unarchive of `session` this window sent.
    pub(crate) fn archive_move_replied_on(
        &mut self,
        server: &ServerKey,
        session: &str,
        archive: bool,
        ok: bool,
        tx: &mut Tx,
    ) {
        self.archive_move(Event::Replied { server, session, archive, ok }, tx);
    }

    /// The server the window works against answered an archive (`archive`) or an unarchive of
    /// `session` this window sent.
    pub(crate) fn archive_move_replied(&mut self, session: &str, archive: bool, ok: bool, tx: &mut Tx) {
        let server = crate::servers::runtime::active(self).clone();
        self.archive_move_replied_on(&server, session, archive, ok, tx);
    }
}
