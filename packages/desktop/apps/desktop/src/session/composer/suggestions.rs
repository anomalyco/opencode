//! Desktop host adapter for `opencode-feature-composer-input::suggestions`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::suggestions::*;

use rune::{KeyEvent, TextEdit, Tx};

use crate::App;
use crate::prompt_history::PromptHistory;

/// `App`-specialized history popover wrapper.
pub mod history {
    use rune::{Cx, El};
    use session_view::palette::Pal;

    use crate::App;

    pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Option<El> {
        opencode_feature_composer_input::suggestions::history::view::<App>(s, p, cx)
    }
}

pub(crate) static SUGGEST: opencode_kernel::Slot<Suggest> = opencode_kernel::Slot::new();

impl SuggestionsHost for App {
    fn suggest(&self) -> &Suggest {
        self.kernel.slots.get(&SUGGEST)
    }

    fn suggest_mut(&mut self) -> &mut Suggest {
        self.kernel.slots.get_mut(&SUGGEST)
    }

    fn composer(&self) -> &TextEdit {
        &self.composer
    }

    fn composer_mut(&mut self) -> &mut TextEdit {
        &mut self.composer
    }

    fn prompts(&self) -> &PromptHistory {
        self.kernel.slots.get(&crate::prompt_history::PROMPTS)
    }

    fn shell_mode(&self) -> bool {
        self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()
    }

    fn has_composer(&self) -> bool {
        App::has_composer(self)
    }

    fn history_key_blocked(&self) -> bool {
        self.kernel.slots.get(&crate::add_menu::ADD_MENU).open()
            || self.composer_ext.pickers.open().is_some()
            || self.kernel.slots.get(&crate::switcher::SWITCHER).is_open()
            || self.settings_open()
    }

    fn composer_has_attachments_or_quotes(&self) -> bool {
        self.composer_ext.attach.any() || self.kernel.slots.get(&crate::quote::QUOTE).any()
    }

    fn auto_focus_composer(&self, tx: &Tx) -> bool {
        crate::auto_focus_composer(tx)
    }

    fn mention_suggestion_ids(&self, query: &str) -> Vec<String> {
        let stale = !matches!(*self.source, crate::Source::Fixture) && self.kernel.slots.get(&crate::mentions::MENTIONS).search.files_stale(query);
        self.mention_items_shared()
            .iter()
            .filter(|i| !(stale && i.kind == crate::mentions::Kind::File && !i.recent))
            .map(|i| i.key.clone())
            .collect()
    }

    fn slash_suggestion_ids(&self) -> Vec<String> {
        self.slash_item_ids()
    }

    fn mention_whitespace_empty(&self, query: &str) -> bool {
        !self.kernel.slots.get(&crate::mentions::MENTIONS).search.sessions_pending(query, self.mention_server()) && self.mention_items_shared().is_empty()
    }

    fn is_directory_command(&self, name: &str) -> bool {
        self.kernel.commands.iter().any(|c| {
            c.complete == Some(opencode_kernel::SlashComplete::Directory)
                && c.slash == Some(name)
                && c.is_enabled(self)
        })
    }

    fn directory_suggestion_ids(&self, _query: &str) -> Vec<String> {
        crate::mentions::directory::paths(self)
    }

    fn directory_stale(&self, query: &str) -> bool {
        crate::mentions::directory::stale(self, query)
    }

    fn sync_directory_search(&mut self, tx: &mut Tx) {
        let query = self.kernel.slots.get(&crate::suggestions::SUGGEST).state.directory().map(|(_, list)| list.query.clone());
        crate::mentions::directory::sync(self, query.as_deref(), tx);
    }

    fn close_directory_search(&mut self) {
        crate::mentions::directory::close(self);
    }

    fn pick_mention(&mut self, key: &str) {
        App::pick_mention(self, key);
    }

    fn pick_command(&mut self, id: &str, menu: bool, tx: &mut Tx) {
        App::pick_command(self, id, menu, tx);
    }

    fn sync_mention_search(&mut self, tx: &mut Tx) {
        App::sync_mention_search(self, tx);
    }

    fn close_mention_search(&mut self) {
        if matches!(
            self.kernel.slots.untracked(&crate::mentions::MENTIONS).search,
            crate::mentions::search::Search::Closed
        ) {
            return;
        }
        let m = self.kernel.slots.get_mut(&crate::mentions::MENTIONS);
        crate::mentions::search::step(&mut m.seq, &mut m.search, crate::mentions::search::Event::Closed);
    }

    fn on_command_trigger(&mut self) {
        crate::plugin_host::dormant::wake_kind(self, "commands", &["enabled", "hidden"]);
    }
}

impl App {
    pub fn suggest(&mut self, event: machine::Event<'_>, tx: &mut Tx) -> bool {
        crate::model_prefs::ensure_prompt_history(self);
        opencode_feature_composer_input::suggestions::suggest(self, event, tx)
    }

    pub fn suggestion_ids(&self) -> Vec<String> {
        opencode_feature_composer_input::suggestions::suggestion_ids(self)
    }

    pub fn refresh_suggestions(&mut self, tx: &mut Tx) {
        opencode_feature_composer_input::suggestions::refresh_suggestions(self, tx);
    }

    pub fn suggest_input(&mut self, tx: &mut Tx) {
        opencode_feature_composer_input::suggestions::suggest_input(self, tx);
    }

    pub fn suggest_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        opencode_feature_composer_input::suggestions::suggest_key(self, ev, tx)
    }

    pub fn history_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        crate::model_prefs::ensure_prompt_history(self);
        opencode_feature_composer_input::suggestions::history_key(self, ev, tx)
    }

    pub fn open_commands(&mut self, tx: &mut Tx) {
        opencode_feature_composer_input::suggestions::open_commands(self, tx);
    }

    pub fn open_context(&mut self, tx: &mut Tx) {
        opencode_feature_composer_input::suggestions::open_context(self, tx);
    }

    pub fn suggest_mode(&mut self) {
        opencode_feature_composer_input::suggestions::suggest_mode(self);
    }

    /// The highlighted `/cd` directory row.
    pub fn directory_active(&self) -> Option<String> {
        self.kernel.slots.get(&SUGGEST).state.directory().and_then(|(_, list)| list.active.id()).map(str::to_owned)
    }

    pub fn suggest_drop(&mut self) {
        opencode_feature_composer_input::suggestions::suggest_drop(self);
    }

    pub fn suggest_edited(&mut self) {
        opencode_feature_composer_input::suggestions::suggest_edited(self);
    }

    pub fn suggest_query(&mut self, tx: &mut Tx) {
        opencode_feature_composer_input::suggestions::suggest_query(self, tx);
    }

    pub fn suggest_pointed(&mut self, id: &str, tx: &mut Tx) {
        opencode_feature_composer_input::suggestions::suggest_pointed(self, id, tx);
    }

    pub fn suggest_pick(&mut self, id: &str, tx: &mut Tx) {
        opencode_feature_composer_input::suggestions::suggest_pick(self, id, tx);
    }

    pub fn poll_suggestions(&mut self, tx: &mut Tx) -> bool {
        opencode_feature_composer_input::suggestions::poll_suggestions(self, tx)
    }

    pub fn history_rows(&self, query: &str) -> Vec<(String, String)> {
        opencode_feature_composer_input::suggestions::history_rows(self, query)
    }
}
