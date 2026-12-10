//! The archives ⌘Z walks back through, beyond Desktop, which has no undo for an archive
//! (`use-session-commands.tsx:375-391`: the session is only patched, and Restore or ⇧⌘S again
//! is the way back). Each batch is what one "Session archived" toast offers back: archives made
//! while that toast shows join it ("3 sessions archived"), so its Undo, or one ⌘Z, puts every one
//! of them back. ⌘Z takes the newest batch made in the last [`KEEP_SECS`], up to [`DEPTH`] back;
//! ⇧⌘Z archives the last one undone again, until a new archive starts a new line.
//!
//! It also holds the Archive shortcut (⇧⌘S) for [`HOLD_SECS`] after a press. An archive opens
//! the next session in the open one's place (`inbox-successor.ts`), so a press repeated before
//! the person has seen what happened archives that one too: four presses 0.7–1.5 s apart once
//! archived four sessions in 3.5 s. A press while held archives nothing and holds on. Desktop has
//! no such hold; its repeated press is the same accident, so this one is not copied. Only a press
//! that archives holds, and an Undo, or a refusal that leaves nothing to undo, lets go: the next
//! press archives what shows.

use opencode_kit::servers::ServerKey;

pub use super::moves::TabWas;

/// How long ⌘Z can still bring a batch back after its newest archive.
pub const KEEP_SECS: f64 = 300.0;
/// How many batches ⌘Z can walk back through.
pub const DEPTH: usize = 10;
/// How long the Archive shortcut waits after a press before it archives again.
pub const HOLD_SECS: f64 = 2.0;

/// A session archived, on its server.
pub type Archived = (ServerKey, String);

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

/// The Archive shortcut.
#[derive(Clone, Copy, Debug, Default)]
enum Hold {
    /// A press archives.
    #[default]
    Open,
    /// A press before `until` archives nothing.
    Held { until: f64 },
}

#[derive(Default)]
pub struct Trail {
    /// Batches ⌘Z can take back, oldest first.
    done: Vec<Batch>,
    /// Batches taken back that ⇧⌘Z can archive again, the newest undo last.
    undone: Vec<Batch>,
    hold: Hold,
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
    /// The Archive shortcut was pressed on a session it archives (`repeat`: by a held key).
    Shortcut { repeat: bool, now: f64 },
}

#[derive(Debug)]
pub enum Effect {
    /// Bring these back, and their tabs.
    Unarchive(Batch),
    /// Archive these again.
    Archive(Vec<Archived>),
    /// Batch `toast` holds `count` sessions now (none: it's gone).
    Count { toast: u64, count: usize },
    /// The shortcut runs.
    Shortcut,
    /// The shortcut is held: nothing is archived.
    Held,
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
                    // Nothing it held was archived: the next press archives what shows.
                    self.hold = Hold::Open;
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
            Event::Shortcut { repeat, now } => {
                let held = repeat || matches!(self.hold, Hold::Held { until } if now < until);
                // A held key's repeats don't restart the hold: it ends HOLD_SECS after the press.
                if !repeat {
                    self.hold = Hold::Held { until: now + HOLD_SECS };
                }
                Some(if held { Effect::Held } else { Effect::Shortcut })
            }
        }
    }

    fn undo(&mut self, at: usize, now: f64) -> Effect {
        // What the press archived is back: the next press archives what shows.
        self.hold = Hold::Open;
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