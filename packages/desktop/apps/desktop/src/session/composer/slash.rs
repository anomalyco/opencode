//! Desktop host adapter for `opencode-feature-composer-input::slash`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::slash::{
    BuiltinSlashCommand, CommandRead, Item, Slash, SlashHost, commands, parse_slash,
};

use opencode_feature_annotations::quote::QuoteSlashItem;
use opencode_kit::client::Server;
use opencode_kit::model::{SessionInfo, Transcript};
use rune::{Cx, El, TextEdit, Tx};
use session_view::palette::Pal;

use crate::suggestions::Suggest;
use crate::{App, Source};

fn data_truthy(d: &rune_psychoscript::Data) -> bool {
    match d {
        rune_psychoscript::Data::Nil
        | rune_psychoscript::Data::Bool(false)
        | rune_psychoscript::Data::Integer(0) => false,
        rune_psychoscript::Data::Number(n) => *n != 0.0 && !n.is_nan(),
        rune_psychoscript::Data::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// Whether `t` contains at least one `Message::User` visible before `boundary`, matching the only
/// transcript-dependent built-in `/` command predicates (`/undo` via `can_undo_session` and
/// `/fork` via `can_fork_session`, which also checks `crate::fork::has_unloaded_history`).
fn transcript_has_visible_user_message(t: &Transcript, boundary: Option<&str>) -> bool {
    let Some(b) = boundary else {
        return t.has_user_message();
    };
    if let Some(pos) = t.hot_index_of(b) {
        return t.cold_chunks().iter().any(|c| !c.user_ids().is_empty())
            || t.first_user_in(0..pos).is_some();
    }
    !t.visible_user_message_ids(Some(b)).is_empty()
}

/// Hashes dynamic `enabled` predicate outcomes for listed plugin slash commands, reusing
/// `cx::answer`'s recorded-dependency cache (zero VM entry while deps and surface versions hold).
/// Preserves the two-phase hash order (dormant bundled first, then adopted-script predicates)
/// without allocating a temporary `Vec`, dropping each `contribs` borrow before calling
/// `cx::answer`. Returns `false` if a script is re-entered, detaches, or mutates contributions
/// during evaluation so the caller bypasses caching.
fn hash_plugin_slash_flags(app: &App, contrib_epoch: u64, h: &mut std::hash::DefaultHasher) -> bool {
    use std::hash::Hash;
    let plugins = &*app.plugins;
    let mut any_script = false;
    for (_, p) in plugins.listed() {
        if p.adopted_script().is_some() {
            any_script = true;
            continue;
        }
        if p.tier != crate::plugin_host::Tier::Bundled
            || !matches!(p.life, crate::plugin_host::Life::Dormant)
        {
            continue;
        }
        let contribs = p.half.contribs.borrow();
        for c in &contribs.commands {
            if c.spec.slash.is_some()
                && crate::plugin_host::dormant::recorded_fn(app, &p.manifest.id, "commands", c.key, "enabled")
            {
                (
                    c.key,
                    crate::plugin_host::bridge::command_flags::evaluate(app, &p.manifest.id, c.key, "enabled"),
                )
                    .hash(h);
            }
        }
    }
    if !any_script {
        return true;
    }
    for (_, p) in plugins.listed() {
        if p.adopted_script().is_none() {
            continue;
        }
        let mut cmd_idx = 0;
        loop {
            let next = {
                let contribs = p.half.contribs.borrow();
                let mut found = None;
                while let Some(c) = contribs.commands.get(cmd_idx) {
                    cmd_idx += 1;
                    if c.spec.slash.is_some()
                        && let Some(f) = c.f("enabled")
                    {
                        found = Some((c.key, f.clone(), cmd_idx < contribs.commands.len()));
                        break;
                    }
                }
                found
            };
            let Some((key, f, has_more)) = next else { break };
            let Some(script) = p.adopted_script() else { return false };
            if script.is_entered() {
                return false;
            }
            let asked = p.half.surface_version(Some(script));
            let answer = crate::plugin_host::cx::answer(app, asked, format!("command:{key}:enabled"), || {
                crate::plugin_host::runtime::engine::ready(app)
                    .and_then(|eng| (eng.eval_fn)(script, &f, &[]))
                    .map_or(rune_psychoscript::Data::Nil, |d| rune_psychoscript::Data::Bool(data_truthy(&d)))
            });
            if crate::plugin_host::contrib::epoch() != contrib_epoch {
                return false;
            }
            let enabled = match answer {
                rune_psychoscript::Data::Bool(b) => b,
                _ => true,
            };
            (key, asked, enabled).hash(h);
            if !has_more {
                break;
            }
        }
    }
    true
}

fn plugin_slash_strokes(app: &App, id: &str, default_chord: Option<rune::Chord>) -> Vec<rune::Chord> {
    if let Some(bind) = crate::keymap::Bind::by_id(id) { return bind.strokes(); }
    if app.kernel.commands.get(id).is_some() { return crate::keymap::command_strokes(app, id); }
    match crate::keymap::overrides::bindings(id) {
        Some(kb) => kb.first().map_or_else(Vec::new, |seq| seq.chords().to_vec()),
        None => default_chord.into_iter().collect(),
    }
}

/// The one built-in `/` command that carries a quote.
const BTW_ASK: &str = "btw.ask";
const MAX_QUOTE_SLASH_ITEMS: usize = 50;

/// Whether the open quote-comment `/` picker may still retry a failed catalog fetch or
/// `/api/info` probe. One retry
/// per `scope` (server, directory and quote), so neither keystrokes nor the retry's own failure
/// refetch in a loop.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum QuoteRetry {
    #[default]
    Armed,
    Spent { scope: u64 },
}

enum QuoteRetryEvent {
    Failed { scope: u64 },
    /// The catalog loaded, or the picker closed.
    Reset,
}

/// Steps `state`; true when the caller should retry the failed fetch.
fn step_quote_retry(state: &mut QuoteRetry, event: QuoteRetryEvent) -> bool {
    match event {
        QuoteRetryEvent::Failed { scope } => {
            let retry = *state != QuoteRetry::Spent { scope };
            *state = QuoteRetry::Spent { scope };
            retry
        }
        QuoteRetryEvent::Reset => {
            *state = QuoteRetry::Armed;
            false
        }
    }
}

static QUOTE_RETRY: opencode_kernel::Slot<QuoteRetry> = opencode_kernel::Slot::new_untracked_mut();

fn reset_quote_retry(app: &mut App) {
    if let Some(state) = app.kernel.slots.try_get_mut_untracked(&QUOTE_RETRY) {
        step_quote_retry(state, QuoteRetryEvent::Reset);
    }
}

/// The quote whose open comment editor holds a leading `/`.
fn quote_slash_draft(app: &App) -> Option<u64> {
    let comment = &app.kernel.slots.try_untracked(&crate::quote::QUOTE)?.comment;
    comment.draft().filter(|d| d.text.trim_start().starts_with('/'))?;
    comment.key()
}

impl SlashHost for App {
    fn slash(&self) -> &Slash {
        &self.kernel.slots.get(&crate::add_menu::ADD_MENU).slash
    }

    fn slash_mut(&mut self) -> &mut Slash {
        &mut self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash
    }

    fn slash_suggest(&self) -> &Suggest {
        self.kernel.slots.get(&crate::suggestions::SUGGEST)
    }

    fn slash_composer_mut(&mut self) -> &mut TextEdit {
        &mut self.composer
    }

    fn slash_server_key(&self) -> opencode_kit::servers::ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn slash_directory(&self) -> String {
        self.composer_directory()
    }

    fn slash_is_live(&self) -> bool {
        matches!(*self.source, Source::Live { .. })
    }

    fn slash_prefetch_ready(&self) -> bool {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if crate::attachments::split::ready_input_module(self).is_none() {
                return false;
            }
            if crate::attachments::split::lazy::forcing_slash_fetch() {
                return self.has_composer()
                    && matches!(*self.source, Source::Live { requests: Some(_), .. });
            }
        }
        self.has_composer()
            && matches!(*self.source, Source::Live { requests: Some(_), .. })
            && !self.composer_directory().is_empty()
    }

    fn slash_live_server(&self) -> Option<Server> {
        match &*self.source {
            Source::Live { server, .. } => Some(server.clone()),
            Source::Fixture => None,
        }
    }

    fn builtin_slash_stamp(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        let route = rune::Tracked::untracked(&self.route);
        let active_server = crate::servers::runtime::active(self);
        let (session_id, routed_id, scope) = match route {
            crate::Route::Session { server: route_server, id } => {
                let sid = (!self.live()
                    || crate::servers::runtime::same_peer_key(route_server, active_server))
                    .then_some(id.as_str());
                (sid, Some(id.as_str()), id.as_str())
            }
            crate::Route::Draft(id) => (None, None, id.as_str()),
            _ => (None, None, opencode_pickers::DRAFT),
        };
        let active_dir = self.composer_directory();
        let picked_model = self.composer_ext.pickers.selections.get(scope).map(|s| &s.model);
        let session = session_id.and_then(|id| self.session_untracked(id));
        let revert = session.and_then(SessionInfo::revert);
        let session_meta = session.map(|s| (s.parent.is_some(), revert, s.model.as_deref(), s.agent.as_str()));
        let is_root = session.is_none_or(|s| s.parent.is_none());
        let has_visible_user_message = is_root
            && session_id
                .and_then(|id| rune::Tracked::untracked(&self.transcripts).get(id))
                .is_some_and(|t| transcript_has_visible_user_message(t, revert));
        let can_fork = has_visible_user_message
            || (is_root && session_id.is_some_and(|id| crate::fork::has_unloaded_history(self, id)));
        // Only `/undo` (`App::can_undo_session`) reads `self.inboxes` among built-in `/` commands,
        // checking solely the routed session before `revert` when no transcript user message is visible.
        // Live/dormant plugin `enabled` predicates are hashed below via `hash_plugin_slash_flags`.
        let has_undoable_inbox_item = !has_visible_user_message
            && routed_id.is_some_and(|id| {
                let target = if session_id == Some(id) { session } else { self.session_untracked(id) };
                if target.is_some_and(|s| s.parent.is_some()) { return false; }
                let boundary = target.and_then(SessionInfo::revert);
                rune::Tracked::untracked(&self.inboxes)
                    .get(id)
                    .is_some_and(|ib| ib.items.iter().rev().any(|i| boundary.is_none_or(|b| i.id.as_str() < b)))
            });
        let contrib_epoch = crate::plugin_host::contrib::epoch();
        (
            crate::keymap::overrides::version(),
            contrib_epoch,
            opencode_i18n::locale().id(),
            session_id,
            active_server,
            active_dir.as_str(),
            self.has_composer(),
            self.slash_is_live(),
            self.narrow(),
        )
            .hash(&mut h);
        (
            rune::Tracked::id(&self.settings),
            rune::Tracked::version(&self.settings),
            rune::Tracked::id(&self.composer_ext.pickers.catalog),
            rune::Tracked::version(&self.composer_ext.pickers.catalog),
            picked_model,
            session_meta,
            has_visible_user_message,
            can_fork,
            session_id.is_some_and(|id| self.exporting(active_server, id)),
            self.kernel.slots.version(&crate::session::meta::flags::FLAGS),
        )
            .hash(&mut h);
        (
            self.kernel.slots.version(&crate::session_menu::MENUS),
            self.kernel.slots.version(&crate::rewind::REWIND),
            has_undoable_inbox_item,
            rune::Tracked::id(&self.plugins),
            rune::Tracked::version(&self.plugins),
        )
            .hash(&mut h);
        if !hash_plugin_slash_flags(self, contrib_epoch, &mut h) {
            return 0;
        }
        h.finish().max(1)
    }

    fn builtin_slash_commands(&self) -> Vec<BuiltinSlashCommand> {
        let mut own: Vec<BuiltinSlashCommand> = self.kernel.commands.iter_with_keybinds().filter_map(|(c, kb)| {
            let name = c.slash?;
            if !c.is_enabled(self) { return None; }
            // Desktop's `/new` is `session.new`, which has no keys of its own (`use-session-commands.tsx:446-451`).
            let keys = if name == "new" {
                Vec::new()
            } else if let Some(bind) = c.bind_id.and_then(crate::keymap::Bind::by_id) {
                bind.strokes()
            } else {
                crate::keymap::sequence::first(c.id).unwrap_or_else(|| {
                    crate::keymap::overrides::command(c.id)
                        .map_or_else(|| kb.and_then(|k| k.chords().first().copied()), |k| k.chords().first().copied())
                        .into_iter()
                        .collect()
                })
            };
            Some(BuiltinSlashCommand {
                id: c.id,
                name: name.into(),
                title: c.title_for(self).into(),
                description: c.description_text().unwrap_or("").into(),
                keys,
                // `/rename` takes a title (`message-timeline.tsx:306-307`).
                args: c.words.is_some(),
                complete: c.complete,
            })
        }).collect();
        // Plugin commands, hidden ones too (`/btw`), as Desktop's `slashCommands` lists them.
        own.extend(crate::plugin_host::slash_commands(self).into_iter().map(|c| BuiltinSlashCommand {
            id: c.id,
            name: c.name.into(),
            title: c.title.into(),
            description: c.description.into(),
            // A plugin's keys show too, as Desktop's `/terminal` shows Ctrl+` (`editor.tsx:1400-1402`).
            keys: plugin_slash_strokes(self, c.id, c.default_chord),
            args: c.args,
            complete: None,
        }));
        own
    }

    fn run_builtin_command(&mut self, id: &str, tx: &mut Tx) {
        if !crate::plugin_host::run_command(self, id, tx) {
            self.run_command(id, tx);
        }
    }

    fn run_slash_command(&mut self, id: &str, args: &str, tx: &mut Tx) {
        // An app command that takes words, else a plugin's.
        if let Some(words) = self.kernel.commands.get(id).copied().filter(|e| e.is_enabled(self)).and_then(|e| e.words) {
            return words(self, args, tx);
        }
        if id == "btw.ask" {
            self.run_btw_slash(args, tx);
            return;
        }
        crate::plugin_host::run_slash(self, id, args, tx);
    }

    fn refresh_slash_suggestions(&mut self, tx: &mut Tx) {
        self.refresh_suggestions(tx);
    }
}

impl App {
    /// Runs `/btw` with pending composer quotes formatted via [`opencode_kit::quote::model_text`]
    /// (including an unsaved open quote-comment draft, and leaving in-flight sends, file review
    /// comments, and plugin notes untouched), removing consumed quotes only when dispatch succeeds.
    fn run_btw_slash(&mut self, args: &str, tx: &mut Tx) {
        let body = args.trim();
        let (keys, quotes) = {
            let slot = self.kernel.slots.get(&crate::quote::QUOTE);
            if !slot.any() {
                (Vec::new(), Vec::new())
            } else {
                let sending = slot.comment.key().filter(|_| slot.comment.sending());
                let mut keys = Vec::new();
                let mut quotes = Vec::new();
                for (item, comment) in slot
                    .items
                    .iter()
                    .filter(|item| sending != Some(item.key))
                    .zip(slot.quotes())
                {
                    if comment.quote().is_some() {
                        keys.push(item.key);
                        quotes.push(comment);
                    }
                }
                (keys, quotes)
            }
        };
        let has_question = !body.is_empty() || quotes.iter().any(|c| c.comment().is_some());
        if keys.is_empty() || !has_question {
            crate::plugin_host::run_slash(self, "btw.ask", args, tx);
            return;
        }
        let has_session = self
            .active_session_id()
            .and_then(|id| self.session_untracked(id))
            .is_some_and(|s| !s.id.is_empty());
        if !has_session {
            crate::plugin_host::run_slash(self, "btw.ask", args, tx);
            return;
        }
        let input = opencode_kit::quote::model_text(body, &quotes);
        crate::plugin_host::run_slash_then(self, "btw.ask", &input, Some(args), tx, move |app| {
            let slot = app.kernel.slots.get_mut(&crate::quote::QUOTE);
            for key in keys {
                slot.remove(key);
            }
        });
    }

    pub fn slash_query(&self) -> Option<String> {
        self.kernel.slots.get(&crate::suggestions::SUGGEST).state.commands().map(|l| l.query.clone())
    }

    pub fn slash_list(&self) -> Vec<Item> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().slash_list)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::attachments::split::ready_module(self).map_or_else(Vec::new, |m| (m.slash_list)(self))
    }

    pub fn slash_items(&self) -> Vec<Item> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().slash_items)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::attachments::split::ready_module(self).map_or_else(Vec::new, |m| (m.slash_items)(self))
    }

    pub fn slash_item_ids(&self) -> Vec<String> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().slash_item_ids)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::attachments::split::ready_module(self).map_or_else(Vec::new, |m| (m.slash_item_ids)(self))
    }

    pub fn slash_active(&self) -> Option<String> {
        self.kernel.slots.get(&crate::suggestions::SUGGEST).state.commands().and_then(|l| l.active.id()).map(str::to_owned)
    }

    pub fn pick_command(&mut self, id: &str, menu: bool, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (crate::attachments::split::eager_module().pick_command)(self, id, menu, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = crate::attachments::split::ready_module(self) {
            crate::attachments::split::actions::pick_command_ready(self, m, id, menu, tx);
        }
    }

    pub fn run_slash(&mut self, text: &str, tx: &mut Tx) -> bool {
        self.run_slash_with_mode(text, crate::send::SubmitMode::Default, tx)
    }

    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) fn run_slash_with_mode(&mut self, text: &str, _mode: crate::send::SubmitMode, tx: &mut Tx) -> bool {
        (crate::attachments::split::eager_module().run_slash)(self, text, tx)
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) fn run_slash_with_mode(&mut self, text: &str, mode: crate::send::SubmitMode, tx: &mut Tx) -> bool {
        if let Some(m) = crate::attachments::split::ready_module(self) {
            crate::attachments::split::actions::run_slash_ready(self, m, text, mode, tx)
        } else {
            crate::attachments::split::actions::run_slash(self, text, mode, tx)
        }
    }

    pub fn poll_commands(&mut self, tx: &mut Tx) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().poll_commands)(self, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let Some(m) = crate::attachments::split::ready_module(self) else {
                return false;
            };
            let changed = (m.poll_commands)(self, tx);
            let replayed = crate::attachments::split::actions::poll_awaiting_slash(self, m, tx);
            changed || replayed
        }
    }

    pub fn slash_command(&self, text: &str) -> Option<(String, String)> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (crate::attachments::split::eager_module().slash_command)(self, text) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::attachments::split::ready_module(self).and_then(|m| (m.slash_command)(self, text))
    }

    /// Whether the active server takes quotes and comments with a server command
    /// (`capabilities.commandContext` of its `/api/info`). Older servers silently drop them, so
    /// a live server counts only once it has confirmed support.
    pub(crate) fn server_supports_command_context(&self) -> bool {
        match &*self.source {
            Source::Fixture => true,
            Source::Live { .. } => crate::servers::health::command_context(crate::servers::runtime::active(self)),
        }
    }

    /// Whether server command `/name args` carries attached quotes. `/goal` does only when it
    /// sets an objective; parsing matches `unquote` and the controls in `core/src/plugin/goal.ts`.
    pub(crate) fn command_consumes_quotes(name: &str, args: &str) -> bool {
        if name != "goal" {
            return true;
        }
        let text = args.trim();
        let objective = [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')]
            .into_iter()
            .find_map(|(open, close)| text.strip_prefix(open)?.strip_suffix(close))
            .unwrap_or(text)
            .trim();
        !objective.is_empty()
            && !["pause", "resume", "clear"].iter().any(|control| objective.eq_ignore_ascii_case(control))
    }

    /// Structural stamp of what [`Self::quote_slash_items`] offers, read without waking plugins.
    pub(crate) fn quote_slash_stamp(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        let server = crate::servers::runtime::active(self);
        let dir = crate::mentions::composer_dir(self).unwrap_or_default();
        let live = self.slash_is_live();
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let ready = crate::attachments::split::ready_input_module(self).is_some();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let ready = true;
        let contrib_epoch = crate::plugin_host::contrib::epoch();
        (
            ready,
            server,
            dir,
            self.slash().catalog_stamp(live, server, dir),
            self.server_supports_command_context(),
            self.active_session_id(),
            opencode_i18n::locale().id(),
            App::narrow(self),
            contrib_epoch,
            rune::Tracked::id(&self.plugins),
            rune::Tracked::version(&self.plugins),
        )
            .hash(&mut h);
        hash_plugin_slash_flags(self, contrib_epoch, &mut h).hash(&mut h);
        h.finish()
    }

    /// Ranked commands matching `query` that can run with a quote: `/btw`, and the server's when
    /// it supports command context. Starts loading the `composer_input` chunk and the server
    /// catalog when needed.
    pub(crate) fn quote_slash_items(&mut self, query: &str, tx: &mut Tx) -> Vec<QuoteSlashItem> {
        use crate::attachments::split;
        let supported = self.server_supports_command_context();
        if !supported {
            self.retry_quote_server_info(tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let Some(module) = split::lazy::ensure_input_module(self, query.is_empty(), tx) else {
            return Vec::new();
        };
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let module = split::eager_module();
        if supported {
            self.ensure_quote_catalog(module, tx);
        }
        (module.slash_matches)(self, query)
            .into_iter()
            .filter(|item| item.builtin.map_or(supported, |id| id == BTW_ASK))
            .take(MAX_QUOTE_SLASH_ITEMS)
            .map(|item| QuoteSlashItem { name: item.name, description: item.description })
            .collect()
    }

    /// Whether sending a quote commented `text` runs a command that carries the quote. Trims as
    /// `send_prompt`'s wire text does.
    pub(crate) fn quote_slash_runnable(&self, text: &str) -> bool {
        let trimmed = text.trim();
        let Some((name, args)) = parse_slash(trimmed) else { return false };
        if self.slash_command(trimmed).is_some() {
            return self.server_supports_command_context() && App::command_consumes_quotes(name, args);
        }
        // `side` aliases `btw` in `opencode_feature_composer_input::slash`.
        matches!(name, "btw" | "side")
            && !args.trim().is_empty()
            && self.active_session_id().is_some()
            && crate::plugin_host::slash_commands(self).iter().any(|c| c.id == BTW_ASK)
    }

    /// Retries a failed `/api/info` probe once ([`QuoteRetry`]) when the quote `/` picker opens.
    /// `servers::health` probes every listed server on its own and again on reconnect.
    fn retry_quote_server_info(&mut self, tx: &mut Tx) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let server = crate::servers::runtime::active(self);
        if !matches!(*self.source, Source::Live { requests: Some(_), .. })
            || !crate::servers::health::probe_failed(server)
        {
            return;
        }
        let server = server.clone();
        let mut h = DefaultHasher::new();
        (&server, crate::mentions::composer_dir(self).unwrap_or_default(), quote_slash_draft(self)).hash(&mut h);
        let event = QuoteRetryEvent::Failed { scope: h.finish() };
        if step_quote_retry(self.kernel.slots.get_or_default_mut_untracked(&QUOTE_RETRY), event) {
            crate::servers::health::nudge(self, &server, tx);
        }
    }

    /// Fetches the active server catalog for the quote `/` picker when it has none or a stale
    /// one, and retries a failed one once ([`QuoteRetry`]). Fixtures never fetch.
    fn ensure_quote_catalog(&mut self, module: crate::attachments::split::ComposerInputModule, tx: &mut Tx) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let reachable = self.has_composer() && matches!(*self.source, Source::Live { requests: Some(_), .. });
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let reachable = self.slash_prefetch_ready();
        if !reachable {
            return;
        }
        let server = self.slash_server_key();
        let dir = self.composer_directory();
        let slash = self.slash();
        let (loaded, failed) = match slash.command_read(&server, &dir) {
            CommandRead::Loaded(_) => (true, false),
            CommandRead::Pending if slash.catalog_awaits_fetch(&server, &dir) => (false, false),
            CommandRead::Pending => return,
            CommandRead::Failed => (false, true),
        };
        if loaded {
            reset_quote_retry(self);
            return;
        }
        if failed {
            let mut h = DefaultHasher::new();
            (&server, dir.as_str(), quote_slash_draft(self)).hash(&mut h);
            let event = QuoteRetryEvent::Failed { scope: h.finish() };
            if !step_quote_retry(self.kernel.slots.get_or_default_mut_untracked(&QUOTE_RETRY), event) {
                return;
            }
            self.slash_mut().invalidate(&server, Some(dir.as_str()));
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let _polled = crate::attachments::split::lazy::poll_commands_for_catalog(self, module, tx);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            let _polled = (module.poll_commands)(self, tx);
            crate::tick::record_slash_poll_stamp(self);
        }
    }

    /// Runs ahead of `quote.poll`, which ticks before `composer_input.commands`: takes in a landed
    /// catalog fetch now so an open quote `/` picker sees the new stamp in the same frame.
    pub(crate) fn land_quote_catalog(&mut self, tx: &mut Tx) -> bool {
        if quote_slash_draft(self).is_none() {
            reset_quote_retry(self);
            return false;
        }
        let slots = &self.kernel.slots;
        let pending = slots.try_untracked(&crate::add_menu::ADD_MENU).is_some_and(|m| m.slash.has_pending_fetch());
        if !pending || slots.try_untracked(&crate::suggestions::SUGGEST).is_some_and(|s| s.state.commands().is_some()) {
            return false;
        }
        let changed = self.poll_commands(tx);
        crate::tick::record_slash_poll_stamp(self);
        changed
    }
}

/// The `/` popover over the composer.
pub fn commands_view(s: &App, p: &Pal, cx: &Cx<App>) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (crate::attachments::split::eager_module().commands_view)(s, p, cx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::attachments::split::lazy::ready_tracked(s).and_then(|m| (m.commands_view)(s, p, cx))
}
