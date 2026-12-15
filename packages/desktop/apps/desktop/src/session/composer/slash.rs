//! Desktop host adapter for `opencode-feature-composer-input::slash`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::slash::*;

use opencode_kit::client::Server;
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

/// Hashes dynamic `enabled` predicate outcomes for listed plugin slash commands, reusing
/// `cx::answer`'s recorded-dependency cache (zero VM entry while deps and surface versions hold).
/// Returns `false` if a running plugin script is currently re-entered so the caller bypasses caching.
fn hash_plugin_slash_flags(app: &App, h: &mut std::hash::DefaultHasher) -> bool {
    use std::hash::Hash;
    let mut dynamic: Vec<(usize, &'static str, opencode_plugin_runtime::js::JsFn)> = Vec::new();
    for (i, p) in app.plugins.listed() {
        let dormant_bundled = p.tier == crate::plugin_host::Tier::Bundled
            && matches!(p.life, crate::plugin_host::Life::Dormant);
        let has_script = p.adopted_script().is_some();
        let contribs = p.half.contribs.borrow();
        for c in &contribs.commands {
            if c.spec.slash.is_none() {
                continue;
            }
            if has_script && let Some(f) = c.f("enabled") {
                dynamic.push((i, c.key, f.clone()));
            } else if dormant_bundled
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
    for (i, key, f) in dynamic {
        let Some(p) = app.plugins.list.get(i) else { continue };
        let Some(script) = p.adopted_script() else { continue };
        if script.is_entered() {
            return false;
        }
        let asked = p.half.surface_version(Some(script));
        let answer = crate::plugin_host::cx::answer(app, asked, format!("command:{key}:enabled"), || {
            script
                .eval_fn(&f, &[])
                .map_or(rune_psychoscript::Data::Nil, |d| rune_psychoscript::Data::Bool(data_truthy(&d)))
        });
        let enabled = match answer {
            rune_psychoscript::Data::Bool(b) => b,
            _ => true,
        };
        (key, asked, enabled).hash(h);
    }
    true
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
        let (session_id, scope) = match route {
            crate::Route::Session { id, .. } => (Some(id.as_str()), id.as_str()),
            crate::Route::Draft(id) => (None, id.as_str()),
            _ => (None, session_view::pickers::DRAFT),
        };
        let active_dir = match route {
            crate::Route::Session { id, .. } => self.session_untracked(id).map_or("", |s| s.directory.as_str()),
            _ => self.draft_dir(),
        };
        let active_server = crate::servers::runtime::active(self);
        let picked_model = self.composer_ext.pickers.selections.get(scope).map(|s| &s.model);
        let session_meta = session_id.and_then(|id| self.session_untracked(id)).map(|s| {
            (s.parent.is_some(), s.revert(), s.model.as_deref(), s.agent.as_str())
        });
        (
            crate::keymap::overrides::version(),
            crate::plugin_host::contrib::epoch(),
            opencode_i18n::locale().id(),
            session_id,
            active_server,
            active_dir,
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
            session_id.map(|id| self.own_transcript_version(id)),
            session_id.is_some_and(|id| self.exporting(active_server, id)),
            self.kernel.slots.version(&crate::session::meta::flags::FLAGS),
        )
            .hash(&mut h);
        (
            self.kernel.slots.version(&crate::session_menu::MENUS),
            self.kernel.slots.version(&crate::rewind::REWIND),
            rune::Tracked::id(&self.inboxes),
            rune::Tracked::version(&self.inboxes),
            rune::Tracked::id(&self.plugins),
            rune::Tracked::version(&self.plugins),
        )
            .hash(&mut h);
        if !hash_plugin_slash_flags(self, &mut h) {
            return 0;
        }
        h.finish().max(1)
    }

    fn builtin_slash_commands(&self) -> Vec<BuiltinSlashCommand> {
        let mut own: Vec<BuiltinSlashCommand> = self
            .commands()
            .into_iter()
            .filter(|c| !matches!(c.run, crate::commands::Run::Plugin(_)))
            .filter_map(|c| {
                let name = c.slash?;
                // Desktop's `/new` is `session.new`, which has no keys of its own (`use-session-commands.tsx:446-451`).
                let keys = if name == "new" { Vec::new() } else { c.strokes() };
                Some(BuiltinSlashCommand {
                    id: c.id,
                    name: name.into(),
                    title: c.title.into(),
                    description: c.description.into(),
                    keys,
                    // `/rename` takes a title (`message-timeline.tsx:306-307`).
                    args: self.kernel.commands.get(c.id).is_some_and(|e| e.words.is_some()),
                    complete: c.complete,
                })
            })
            .collect();
        // Plugin commands, hidden ones too (`/btw`), as Desktop's `slashCommands` lists them.
        own.extend(crate::plugin_host::slash_commands(self).into_iter().map(|c| BuiltinSlashCommand {
            id: c.id,
            name: c.name.into(),
            title: c.title.into(),
            description: c.description.into(),
            // A plugin's keys show too, as Desktop's `/terminal` shows Ctrl+` (`editor.tsx:1400-1402`).
            keys: crate::keymap::command_strokes(self, c.id),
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
        crate::plugin_host::run_slash(self, id, args, tx);
    }

    fn refresh_slash_suggestions(&mut self, tx: &mut Tx) {
        self.refresh_suggestions(tx);
    }
}

impl App {
    pub fn slash_query(&self) -> Option<String> {
        opencode_feature_composer_input::slash::slash_query(self)
    }

    pub fn slash_list(&self) -> Vec<Item> {
        opencode_feature_composer_input::slash::slash_list(self)
    }

    pub fn slash_items(&self) -> Vec<Item> {
        opencode_feature_composer_input::slash::slash_items(self)
    }

    pub fn slash_item_ids(&self) -> Vec<String> {
        opencode_feature_composer_input::slash::slash_item_ids(self)
    }

    pub fn slash_active(&self) -> Option<String> {
        opencode_feature_composer_input::slash::slash_active(self)
    }

    pub fn pick_command(&mut self, id: &str, menu: bool, tx: &mut Tx) {
        opencode_feature_composer_input::slash::pick_command(self, id, menu, tx);
    }

    pub fn run_slash(&mut self, text: &str, tx: &mut Tx) -> bool {
        opencode_feature_composer_input::slash::run_slash(self, text, tx)
    }

    pub fn poll_commands(&mut self, tx: &mut Tx) -> bool {
        let changed = opencode_feature_composer_input::slash::poll_commands(self, tx);
        if changed && self.slash_is_live() {
            let offered = self.slash_command("/automation").is_some();
            crate::automations::source::composer_commands(self, offered);
        }
        changed
    }

    pub fn slash_command(&self, text: &str) -> Option<(String, String)> {
        opencode_feature_composer_input::slash::slash_command(self, text)
    }
}

/// The `/` popover over the composer.
pub fn commands_view(s: &App, p: &Pal, cx: &Cx<App>) -> Option<El> {
    opencode_feature_composer_input::slash::commands_view::<App>(s, p, cx)
}
