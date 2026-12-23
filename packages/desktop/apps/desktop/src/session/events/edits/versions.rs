//! `App` accessors for a session's own transcript versions.

use crate::App;

impl App {
    fn transcript_state(&self, session: &str) -> (u64, u64, bool) {
        (rune::Tracked::id(&self.transcripts), rune::Tracked::version(&self.transcripts), rune::Tracked::untracked(&self.transcripts).contains_key(session))
    }

    /// Monotonic version of `session`'s own transcript: unaffected by sibling subagent, tab close,
    /// or unrelated root session stream deltas, and globally unique across servers and tab reopens.
    pub(crate) fn own_transcript_version(&self, session: &str) -> u64 {
        let (cell, now, present) = self.transcript_state(session);
        self.transcript_edits.own_version(cell, now, session, present)
    }

    /// Monotonic summary version of `session`'s own transcript: invariant across pure
    /// `Part::Text` / `Part::Reasoning` streaming deltas on open steps (and all other sessions'
    /// edits), while advancing on every tool call, step start/end, message/key change, cold unpack,
    /// or unaccounted write.
    pub(crate) fn own_transcript_summary_version(&self, session: &str) -> u64 {
        let (cell, now, present) = self.transcript_state(session);
        self.transcript_edits.summary_version(cell, now, session, present)
    }

    /// Session `session`'s first message that may have changed since [`Self::own_transcript_version`]
    /// returned `since`. Survives interleaved multi-subagent and background streams.
    pub(crate) fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> {
        let (cell, now, present) = self.transcript_state(session);
        self.transcript_edits.changed_from(cell, now, session, present, since)
    }

    /// Returns `(prepended, dirty_from)` in current message indices since `since`.
    pub(crate) fn transcript_change_since(&self, session: &str, since: u64) -> Option<(usize, usize)> {
        let (cell, now, present) = self.transcript_state(session);
        self.transcript_edits.change_since(cell, now, session, present, since)
    }

    /// Session `session`'s first message whose summary-visible fields (including `Part::Tool`)
    /// may have changed since [`Self::own_transcript_summary_version`] returned `since`.
    /// Survives high-frequency streaming text/reasoning deltas without overflowing the edit ring.
    pub(crate) fn transcript_summary_changed_from(&self, session: &str, since: u64) -> Option<usize> {
        let (cell, now, present) = self.transcript_state(session);
        self.transcript_edits.summary_changed_from(cell, now, session, present, since)
    }
}
