//! The per-session review load state machine (`Load`), split from [`super::SessionReview`].

use crate::{Anchor, ChangeMode};

/// Where a session's changes stand, as Desktop's `gui-plugins/src/review/machine.ts`
/// (`ReviewDiffState`) shows them (`ReviewDiffView`): loading, or landed for a mode and file
/// revision, where a project without a repository has none to show (`no-vcs`). A newer revision
/// reads again while the landed changes stay shown (`refreshing`).
#[derive(Debug)]
pub enum Load {
    /// The mode's changes haven't landed; `focus` is a change to scroll to once they do.
    Loading { focus: Option<(String, Option<Anchor>)> },
    Ready { mode: ChangeMode, revision: u64 },
    NoVcs { mode: ChangeMode, revision: u64 },
    /// Beyond Desktop, which shows "No file changes yet" when the read fails: the read failed,
    /// `why` in the host's words; the changes it showed before stay.
    Failed { mode: ChangeMode, revision: u64, why: String, offline: bool },
}

impl Load {
    /// The changes landed: what's listed is what there is.
    pub fn ready(&self) -> bool { matches!(self, Load::Ready { .. } | Load::NoVcs { .. }) }
    /// Why the last read failed, when it did.
    pub fn failed(&self) -> Option<&str> { match self { Load::Failed { why, .. } => Some(why), _ => None } }
    /// The last read failed for want of the server.
    pub fn offline(&self) -> bool { matches!(self, Load::Failed { offline: true, .. }) }
    pub fn no_git(&self) -> bool { matches!(self, Load::NoVcs { .. }) }

    /// The mode and revision whose changes landed.
    pub fn loaded_revision(&self) -> Option<(ChangeMode, u64)> {
        match *self {
            Load::Loading { .. } => None,
            Load::Ready { mode, revision } | Load::NoVcs { mode, revision } | Load::Failed { mode, revision, .. } => Some((mode, revision)),
        }
    }

    /// Changes of `mode` at `revision` landed; returns the change waiting to be shown.
    pub(crate) fn landed(&mut self, mode: ChangeMode, revision: u64, no_git: bool) -> Option<(String, Option<Anchor>)> {
        let next = if no_git { Load::NoVcs { mode, revision } } else { Load::Ready { mode, revision } };
        match std::mem::replace(self, next) {
            Load::Loading { focus } => focus,
            Load::Ready { .. } | Load::NoVcs { .. } | Load::Failed { .. } => None,
        }
    }

    /// The read of `mode` at `revision` failed; a change waiting to be shown waits for the next.
    pub(crate) fn failed_with(&mut self, mode: ChangeMode, revision: u64, why: String, offline: bool) {
        *self = Load::Failed { mode, revision, why, offline };
    }
    /// Another mode: its changes load from scratch.
    pub(crate) fn restart(&mut self) { *self = Load::Loading { focus: None }; }
}
