//! Desktop host adapter for `opencode-feature-composer-input::suggestions`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::suggestions::{
    ComposerEdit, Suggest, SuggestionsHost, Target, machine, mention_trigger, popover,
};

use rune::{KeyEvent, TextEdit, Tx};

use crate::App;
use crate::prompt_history::PromptHistory;

/// `App`-specialized history popover wrapper.
pub mod history {
    use rune::{Cx, El};
    use session_view::palette::Pal;

    use crate::App;

    pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Option<El> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().history_view)(s, p, cx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::attachments::split::lazy::ready_tracked(s).and_then(|m| (m.history_view)(s, p, cx))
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

    fn composer(&self) -> ComposerEdit<'_> {
        match self.kernel.slots.get(&SUGGEST).target {
            Target::Main => ComposerEdit::Direct(&self.composer),
            Target::Embedded { editor, .. } => {
                let store = rune::Tracked::untracked(&self.plugins).editors.borrow();
                match std::cell::Ref::filter_map(store, |s| s.get("btw", editor)) {
                    Ok(edit) => ComposerEdit::Stored(edit),
                    // A stale list must not read the main draft before the next
                    // focus check dismisses it.
                    Err(_) => ComposerEdit::Detached(Box::new(TextEdit::new(""))),
                }
            }
        }
    }

    fn composer_mut(&mut self) -> &mut TextEdit {
        match self.kernel.slots.get(&SUGGEST).target {
            Target::Main => &mut self.composer,
            Target::Embedded { editor, .. } => crate::plugin_host::editors::get_mut(self, "btw", editor),
        }
    }

    fn prompts(&self) -> &PromptHistory {
        self.kernel.slots.get(&crate::prompt_history::PROMPTS)
    }

    fn shell_mode(&self) -> bool {
        self.kernel.slots.get(&SUGGEST).target == Target::Main && self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()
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
        self.kernel.slots.get(&SUGGEST).target == Target::Main && self.kernel.commands.iter().any(|c| {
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

    fn pick_mention(&mut self, key: &str, tx: &mut Tx) {
        App::pick_mention(self, key);
        self.suggestion_edited(tx);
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
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).close_search();
    }

    fn on_command_trigger(&mut self) {
        crate::plugin_host::dormant::wake_kind(self, "commands", &["enabled", "hidden"]);
    }
}

impl App {
    /// Transfer the one open suggestion list to `target`. Searches and
    /// keyboard selection from the previous field cannot cross this boundary.
    pub(crate) fn target_suggestions(&mut self, target: Target) {
        if self.kernel.slots.untracked(&SUGGEST).target != target {
            self.suggest_drop();
            if target != Target::Main {
                self.kernel.slots.get_mut(&SUGGEST).target = target;
            }
        }
    }

    /// Return the suggestion list owned by editor `scope` (`None` for the
    /// main composer), including when the open list has no selected option.
    pub(crate) fn suggestion_popup(&self, scope: Option<&str>) -> Option<&'static str> {
        let suggest = self.kernel.slots.get(&SUGGEST);
        if suggest.target.scope() != scope || suggest.search.focused {
            return None;
        }
        if self.mention_query().is_some() {
            Some("mentions")
        } else if suggest.state.directory().is_some()
            && !crate::mentions::directory::paths(self).is_empty()
        {
            Some("directory")
        } else if suggest.state.commands().is_some() {
            Some("commands")
        } else {
            None
        }
    }

    /// Only the editor identified by `scope` (or the main input for `None`)
    /// announces the highlighted option to assistive technology.
    pub(crate) fn suggestion_option(&self, scope: Option<&str>) -> Option<String> {
        let list = self.kernel.slots.get(&SUGGEST);
        if list.target.scope() != scope || list.search.focused { return None; }
        self.mention_active()
            .map(|k| format!("mention-{k}"))
            .or_else(|| self.directory_active().map(|id| format!("directory-{id}")))
            .or_else(|| self.slash_active().map(|id| format!("command-{id}")))
    }

    /// Notify the plugin of edits made by the list rather than the keyboard
    /// during `tx`, so the side draft survives tab changes and reloads.
    pub(crate) fn suggestion_edited(&mut self, tx: &mut Tx) {
        if let Target::Embedded { editor, .. } = self.kernel.slots.get(&SUGGEST).target {
            crate::plugin_host::input_changed(self, "btw", editor, tx);
        }
    }

    pub fn suggest(&mut self, event: machine::Event<'_>, tx: &mut Tx) -> bool {
        crate::model_prefs::ensure_prompt_history(self);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().suggest)(self, event, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.suggest)(self, event, tx)
        } else {
            crate::attachments::split::actions::suggest_unloaded(self, event, tx)
        }
    }

    pub fn suggestion_ids(&self) -> Vec<String> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().suggestion_ids)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::attachments::split::ready_module(self).map_or_else(Vec::new, |m| (m.suggestion_ids)(self))
    }

    pub fn refresh_suggestions(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().refresh_suggestions)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.refresh_suggestions)(self, tx);
        } else {
            crate::attachments::split::actions::refresh_suggestions(self, tx);
        }
    }

    pub fn suggest_input(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().suggest_input)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            crate::attachments::split::lazy::prune_slash_if_invalid(self);
            (m.suggest_input)(self, tx);
        } else {
            crate::attachments::split::actions::suggest_input(self, tx);
        }
    }

    pub fn suggest_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().suggest_key)(self, ev, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.suggest_key)(self, ev, tx) || crate::attachments::split::lazy::overlay_key(self, ev, tx)
        } else {
            crate::attachments::split::actions::suggest_key(self, ev, tx)
        }
    }

    pub fn history_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.kernel.slots.untracked(&SUGGEST).target != Target::Main { return false; }
        crate::model_prefs::ensure_prompt_history(self);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().history_key)(self, ev, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.history_key)(self, ev, tx)
        } else {
            crate::attachments::split::actions::history_key(self, ev, tx)
        }
    }

    pub fn open_commands(&mut self, tx: &mut Tx) {
        self.target_suggestions(Target::Main);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().open_commands)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.open_commands)(self, tx);
        } else {
            crate::attachments::split::actions::open_commands(self, tx);
        }
    }

    pub fn open_context(&mut self, tx: &mut Tx) {
        self.target_suggestions(Target::Main);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().open_context)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.open_context)(self, tx);
        } else {
            crate::attachments::split::actions::open_context(self, tx);
        }
    }

    pub fn suggest_mode(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().suggest_mode)(self);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if SuggestionsHost::shell_mode(self) {
                crate::attachments::split::lazy::cancel_suggest_and_slash(self);
            }
            if let Some(m) = crate::attachments::split::ready_module(self) {
                (m.suggest_mode)(self);
            }
        }
    }

    /// The highlighted `/cd` directory row.
    pub fn directory_active(&self) -> Option<String> {
        self.kernel.slots.get(&SUGGEST).state.directory().and_then(|(_, list)| list.active.id()).map(str::to_owned)
    }

    pub fn suggest_drop(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().suggest_drop)(self);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            crate::attachments::split::lazy::cancel_suggest_and_slash(self);
            if let Some(m) = crate::attachments::split::ready_module(self) {
                (m.suggest_drop)(self);
            } else {
                if self.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| !matches!(sg.state, machine::Popover::Closed)) {
                    let _step = machine::step(&mut self.kernel.slots.get_mut(&SUGGEST).state, machine::Event::HistoryReset);
                }
                SuggestionsHost::close_mention_search(self);
                SuggestionsHost::close_directory_search(self);
            }
        }
        if self.kernel.slots.untracked(&SUGGEST).target != Target::Main {
            self.kernel.slots.get_mut(&SUGGEST).target = Target::Main;
        }
    }

    pub fn suggest_edited(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().suggest_edited)(self);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.suggest_edited)(self);
        } else if self.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| matches!(sg.state, machine::Popover::Browsing { .. })) {
            let _step = machine::step(&mut self.kernel.slots.get_mut(&SUGGEST).state, machine::Event::DraftEdited);
        }
    }

    pub fn suggest_query(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().suggest_query)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.suggest_query)(self, tx);
        }
    }

    pub fn suggest_pointed(&mut self, id: &str, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().suggest_pointed)(self, id, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.suggest_pointed)(self, id, tx);
        }
    }

    pub fn suggest_pick(&mut self, id: &str, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().suggest_pick)(self, id, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            (m.suggest_pick)(self, id, tx);
        }
    }

    pub fn poll_suggestions(&mut self, tx: &mut Tx) -> bool {
        let list = self.kernel.slots.untracked(&SUGGEST);
        if let Target::Embedded { scope, editor } = &list.target {
            if !list.state.is_open()
                || !crate::plugin_host::native::side::owns_editor(self, scope, *editor)
                || !crate::plugin_host::editors::focused_in(self, "btw", *editor)
            {
                self.suggest_drop();
                return true;
            }
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().poll_suggestions)(self, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::attachments::split::ready_module(self).is_some_and(|m| (m.poll_suggestions)(self, tx))
    }

    pub fn history_rows(&self, query: &str) -> Vec<(String, String)> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().history_rows)(self, query) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::attachments::split::ready_module(self).map_or_else(Vec::new, |m| (m.history_rows)(self, query))
    }
}
