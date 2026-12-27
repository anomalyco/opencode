//! Archive undo/redo trail and in-flight archive/unarchive move machines.
//!
//! The archives ⌘Z walks back through, beyond Desktop, which has no undo for an archive
//! (`use-session-commands.tsx:375-391`: the session is only patched, and Restore or ⇧⌘S again
//! is the way back). Each batch is what one "Session archived" toast offers back: archives made
//! while that toast shows join it ("3 sessions archived"), so its Undo, or one ⌘Z, puts every one
//! of them back. ⌘Z takes the newest batch made in the last [`KEEP_SECS`], up to [`DEPTH`] back;
//! ⇧⌘Z archives the last one undone again, until a new archive starts a new line.
//!
//! [`Moves`] tracks optimistic archive and unarchive writes in flight. Desktop asks the server
//! first and moves the session when it has answered (`shell/titlebar/inbox-model.ts:476-492`,
//! `session/commands/use-session-commands.tsx:359-391`, `shell/titlebar/recent-sessions.tsx:914`).
//! Beyond Desktop the window shows the move at once, so a move the server refuses is put back:
//! the session where it was, its tab in its place again, the page it showed back on it, the Undo
//! offer gone, and Desktop's toast. A session's writes reach its server in the order they were
//! made (`opencode-kit`'s write lanes), so its answers come back in the order its moves went.

use opencode_kit::servers::ServerKey;

/// How long ⌘Z can still bring a batch back after its newest archive.
pub const KEEP_SECS: f64 = 300.0;
/// How many batches ⌘Z can walk back through.
pub const DEPTH: usize = 10;

/// A session archived, on its server.
pub type Archived = (ServerKey, String);

/// Where a session stood before a move, for putting it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Was {
    /// Listed, and archived by the move, which closed its tab.
    Listed { tab: TabWas },
    /// Archived at this time (wall-clock ms), and listed again by the move.
    Archived { at: i64, authoritative: bool },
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

/// The sessions one toast offers back, oldest archive first, each with how it showed before its
/// archive (the page shown, a tab behind it, or neither), so Undo shows it that way again.
#[derive(Clone, Debug)]
pub struct Batch {
    /// The toast that offered it: its id names the batch.
    pub toast: u64,
    pub sessions: Vec<(Archived, TabWas)>,
    /// The app clock (s) at its newest archive.
    at: f64,
}

#[derive(Default)]
pub struct Trail {
    /// Batches ⌘Z can take back, oldest first.
    done: Vec<Batch>,
    /// Batches taken back that ⇧⌘Z can archive again, the newest undo last.
    undone: Vec<Batch>,
}

pub enum Event {
    /// `session` was archived and toast `toast` offers it back: a batch of its own, or, when
    /// that toast offers the newest batch already, one more in it. `redo` keeps what ⇧⌘Z can
    /// still archive again.
    Archived { toast: u64, session: Archived, was: TabWas, redo: bool, now: f64 },
    /// The server refused the archive of `session`: it leaves its batch.
    Refused(Archived),
    /// Toast `toast`'s Undo: its batch goes back.
    UndoPressed { toast: u64 },
    /// ⌘Z: the newest batch still kept goes back.
    Undo { now: f64 },
    /// ⇧⌘Z: the last batch undone is archived again.
    Redo,
}

#[derive(Debug)]
pub enum Effect {
    /// Bring these back, and their tabs.
    Unarchive(Batch),
    /// Archive these again.
    Archive(Vec<Archived>),
    /// Batch `toast` holds `count` sessions now (none: it's gone).
    Count { toast: u64, count: usize },
}

impl Trail {
    pub fn step(&mut self, event: Event) -> Option<Effect> {
        match event {
            Event::Archived { toast, session, was, redo, now } => {
                if !redo {
                    self.undone.clear();
                }
                let count = match self.done.last_mut().filter(|b| b.toast == toast) {
                    Some(batch) => {
                        batch.sessions.retain(|(s, _)| *s != session);
                        batch.sessions.push((session, was));
                        batch.at = now;
                        batch.sessions.len()
                    }
                    None => {
                        self.done.push(Batch { toast, sessions: vec![(session, was)], at: now });
                        let over = self.done.len().saturating_sub(DEPTH);
                        self.done.drain(..over);
                        1
                    }
                };
                Some(Effect::Count { toast, count })
            }
            Event::Refused(session) => {
                let at = self.done.iter().position(|b| b.sessions.iter().any(|(s, _)| *s == session))?;
                let batch = &mut self.done[at];
                batch.sessions.retain(|(s, _)| *s != session);
                let (toast, count) = (batch.toast, batch.sessions.len());
                if count == 0 {
                    self.done.remove(at);
                }
                Some(Effect::Count { toast, count })
            }
            Event::UndoPressed { toast } => {
                let at = self.done.iter().position(|b| b.toast == toast)?;
                let stamp = self.done[at].at;
                Some(self.undo(at, stamp))
            }
            Event::Undo { now } => {
                self.done.retain(|b| now - b.at <= KEEP_SECS);
                let at = self.done.len().checked_sub(1)?;
                Some(self.undo(at, now))
            }
            Event::Redo => self.undone.pop().map(|b| Effect::Archive(b.sessions.into_iter().map(|(s, _)| s).collect())),
        }
    }

    fn undo(&mut self, at: usize, now: f64) -> Effect {
        let batch = self.done.remove(at);
        let mut redo_entry = batch.clone();
        redo_entry.at = now;
        self.undone.push(redo_entry);
        let over = self.undone.len().saturating_sub(DEPTH);
        self.undone.drain(..over);
        Effect::Unarchive(batch)
    }

    /// The newest batch's toast, which an archive made while it shows joins, and its count.
    pub fn newest(&self) -> Option<(u64, usize)> {
        self.done.last().map(|b| (b.toast, b.sessions.len()))
    }

    /// Clock timestamp of the newest undoable or redoable archive batch at `now`.
    pub fn latest_at(&self, redo: bool, now: f64) -> Option<f64> {
        if redo {
            self.undone.last().map(|b| b.at)
        } else {
            self.done.iter().rev().find(|b| now - b.at <= KEEP_SECS).map(|b| b.at)
        }
    }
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

pub enum MoveEvent<'a> {
    /// The window moved `session` and asked `server` for it.
    Sent { server: ServerKey, session: String, was: Was },
    /// `server` answered an archive (`archive`) or an unarchive of `session`. A write that
    /// couldn't go answers at once, refused; a story's, which goes nowhere, at once, taken.
    Replied { server: &'a ServerKey, session: &'a str, archive: bool, ok: bool },
}

#[derive(Debug)]
pub enum MoveEffect {
    /// The server refused the move: show `session` on `server` as it `was`.
    PutBack { server: ServerKey, session: String, was: Was },
}

impl Moves {
    /// Whether `session` on `server` has an archive or unarchive move still in flight.
    pub fn pending(&self, server: &ServerKey, session: &str) -> bool {
        self.0.iter().any(|m| m.server == *server && m.session == session)
    }

    pub fn step(&mut self, event: MoveEvent<'_>) -> Option<MoveEffect> {
        match event {
            MoveEvent::Sent { server, session, was } => {
                self.0.push(Move { server, session, was });
                None
            }
            MoveEvent::Replied { server, session, archive, ok } => {
                let at = self
                    .0
                    .iter()
                    .position(|m| m.server == *server && m.session == session && matches!(m.was, Was::Listed { .. }) == archive)?;
                let Move { server, session, was } = self.0.remove(at);
                if ok {
                    return None;
                }
                // What the window did to the session after this move stood on it: those moves'
                // answers put nothing back.
                self.0.retain(|m| !(m.server == server && m.session == session));
                Some(MoveEffect::PutBack { server, session, was })
            }
        }
    }
}
