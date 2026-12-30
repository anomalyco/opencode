//! Desktop host adapter for `opencode_feature_composer_input::prompt_history`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::prompt_history::*;

use crate::App;

pub(crate) static PROMPTS: opencode_kernel::Slot<PromptHistory> = opencode_kernel::Slot::new();

impl App {
    /// Runs `send`, and records the prompt in the composer if that sent it (the composer is
    /// empty afterwards). A send that failed or waits leaves the text, and records nothing.
    pub fn record_sent(&mut self, send: impl FnOnce(&mut App)) {
        crate::model_prefs::ensure_prompt_history(self);
        let (entry, shell) = PromptHistory::capture(&self.composer, self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell());
        send(self);
        crate::attachments::undo::trim(self);
        // The send lands the composer on its session — including a plain draft's, whose id is
        // chosen before the write. A command send from the draft page creates its session on the
        // server instead, so it has no scope yet: it waits in the store's pending queue and is
        // filed when the `Incoming::Created` promotion files it into the new session.
        let scope = self.active_session_id().map(str::to_owned);
        if self.composer.text.is_empty() && !entry.text.is_empty() {
            let prompts = self.kernel.slots.get_mut(&PROMPTS);
            match scope.as_deref() {
                Some(scope) => prompts.record_if_sent(&self.composer, entry, shell, Some(scope)),
                None => prompts.stash_pending(entry, shell),
            }
        }
    }
}
