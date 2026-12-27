//! The phases of a start from the new-session page, with its first prompt or, for a voice call,
//! without one.

use opencode_kit::client::Write;
use rune::Tx;
use rune::machine::Attempt;

use super::Place;
use super::machine::{Event, Held};
use crate::App;

impl App {
    /// Shows the draft's session `id` and runs its phases from the first. With nothing `held` to
    /// send, what the composer holds stays in it.
    pub(super) fn begin_phases(&mut self, id: &str, place: Place, directory: &str, held: Option<Held>, toggling: Vec<Attempt>, tx: &mut Tx) {
        let server = crate::servers::runtime::active(self).clone();
        let draft = self.prepare_start(id, directory, tx);
        if held.is_none() && let Some(draft) = &draft {
            self.promote_draft_composer(draft, id);
        }
        let now = *self.clock;
        // Register in `queue.starts` before `open_with` so its pending-start guard skips
        // server reads while the worktree or MCP setup is still running.
        let effects = self.queue.starts.step(id, Event::Begin { server, place, draft, held, toggling, now });
        self.open_with(id, crate::session::meta::open::OpenCommit::KeepMotion, tx);
        self.pages.mark_exhausted(id);
        self.start_effects(id, effects, tx);
    }

    /// Starts the new-session page's session as its first prompt would, without a prompt. The
    /// session's id, or None (the draft stays, and a toast says why) when it can't start yet.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn start_empty(&mut self, tx: &mut Tx) -> Option<String> {
        if !self.choices_ready(None, tx) {
            return None;
        }
        let id = opencode_kit::client::session_id();
        let place = self.start_place();
        let (directory, toggling) = match &place {
            Place::Existing(d) => (d.clone(), self.mcp_toggling_in(d)),
            Place::New { from, .. } => (from.clone(), Vec::new()),
        };
        crate::windows::peer::watch_session(self, &id);
        self.begin_phases(&id, place, &directory, None, toggling, tx);
        self.transcripts.entry(id.clone()).or_insert_with(|| opencode_kit::model::Transcript::new(id.clone(), vec![]));
        Some(id)
    }

    /// Asks the server for the empty session `id`, with the agent and model it shows.
    pub(super) fn create_empty(&mut self, id: &str, directory: String, tx: &mut Tx) {
        let info = self.session(id);
        let agent = info.map(|i| i.agent.to_string()).filter(|a| !a.is_empty());
        let model = info.and_then(|i| i.model.as_deref()).filter(|m| !m.id.is_empty()).cloned();
        if !self.write(Write::StartEmpty { session: id.to_owned(), directory, agent, model }) {
            self.step_start(id, Event::Failed, tx);
        }
    }
}
