//! A raw Running part can outlive the step that owned it (no tool.failed on
//! some abort paths). Only an independent owner can carry it past that step.
//! See packages/app/src/session/requests/background.ts and packages/core/src/session/runner/step.ts.

use opencode_kit::model::{Message, NoticeKind, Part, Transcript};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallActivity {
    Foreground,
    Detached,
    Settled,
    Orphan,
}

impl CallActivity {
    pub fn resolve(foreground: bool, detached: bool, terminal: bool) -> Self {
        if terminal { Self::Settled }
        else if detached { Self::Detached }
        else if foreground { Self::Foreground }
        else { Self::Orphan }
    }

    /// A shell listing also contains foreground processes. Only a job or a
    /// successful handoff makes the listing independent of the launching step.
    pub fn shell(owner: bool, job: bool, handed_off: bool, terminal: bool) -> Self {
        Self::resolve(owner, job || handed_off, terminal)
    }

    pub fn live(self) -> bool {
        matches!(self, Self::Foreground | Self::Detached)
    }
}

/// Match the exact call, not just the session: a later turn must never restart
/// a clock on an earlier failed step.
pub fn owns_call(t: &Transcript, id: &str) -> bool {
    let last = t.messages.iter().rev().find(|m| match m {
        Message::Notice(n) => matches!(n.kind, NoticeKind::Idle(_)),
        _ => true,
    });
    matches!(last, Some(Message::Assistant(step)) if step.completed.is_none() && !step.has_error()
        && step.parts.iter().any(|p| matches!(p, Part::Tool(tool) if &*tool.id == id)))
}
