//! Desktop host adapter for `opencode_ui::keymap` (`crates/opencode-ui`).

pub use opencode_ui::keymap::*;

impl KeymapHost for crate::App {
    fn default_command_chord(&self, id: &str) -> Option<Chord> {
        self.command_bind(id)
            .and_then(|bind| bind.default_keybind().chords().first().copied())
            .or_else(|| default_non_table_chord(self, id))
    }

    fn command_bind(&self, id: &str) -> Option<Bind> {
        self.kernel.commands.get(id).and_then(|entry| entry.bind_id).and_then(Bind::by_id)
    }
}

/// Resolves the active display strokes for command `id` (static [`Bind`], user override, or
/// host/plugin default), returning an empty `Vec` when unbound.
pub(crate) fn active_command_strokes(app: &crate::App, id: &str) -> Vec<Chord> {
    command_strokes(app, id)
}

/// Resolves the default non-keymap chord of the first entry with id `command` in `App::catalog()`
/// without building, interning, sorting, or evaluating flags for the full catalog; only the
/// matched keybind string (or a lower-`order` override of the same id) is parsed, which allocates
/// a short chord `Vec` inside Rune.
pub(crate) fn default_non_table_chord(app: &crate::App, command: &str) -> Option<Chord> {
    let mut best = app.kernel.commands.get(command).map(|entry| {
        let chord = if entry.bind_id.and_then(Bind::by_id).is_some() { None } else { entry.chord() };
        (i64::from(entry.order), chord)
    });
    #[cfg(target_arch = "wasm32")]
    let mut seen_plugin = false;
    for (_, p) in app.plugins.listed() {
        for c in &p.half.contribs.borrow().commands {
            if c.key != command {
                continue;
            }
            #[cfg(target_arch = "wasm32")]
            {
                seen_plugin = true;
            }
            let order = c.spec.order.unwrap_or(i64::MAX);
            if best.is_none_or(|(best_order, _)| order < best_order) {
                let chord = c
                    .spec
                    .bind
                    .as_deref()
                    .and_then(|b| b.parse::<rune::Keybind>().ok())
                    .and_then(|k| k.chords().first().copied());
                best = Some((order, chord));
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    if !seen_plugin
        && let Some((order, chord)) = crate::plugin_host::runtime::psbc_web::loading_command_chord(app, command)
        && best.is_none_or(|(best_order, _)| order < best_order)
    {
        best = Some((order, chord));
    }
    best.and_then(|(_, chord)| chord)
}

/// Updates the process-wide ignored-override id set from `app`'s static `slash_only` commands
/// without re-applying saved keybinds, returning `true` if the set changed.
pub(crate) fn update_ignored_overrides(app: &crate::App) -> bool {
    let ids = crate::commands::slash_only_ids(app);
    let plugins = rune::Tracked::untracked(&app.plugins);
    if plugins.boot.is_started() && plugins.boot.later().is_empty() {
        overrides::set_ignored(ids)
    } else {
        overrides::extend_ignored(ids)
    }
}

/// Refreshes ignored non-table command overrides from `app`'s static `slash_only` commands and
/// re-applies saved keybinds when the set changed and `app` has saved overrides.
pub(crate) fn sync_ignored_overrides(app: &crate::App) {
    if update_ignored_overrides(app) {
        let keybinds = &rune::Tracked::untracked(&app.settings).keybinds;
        if !keybinds.is_empty() {
            overrides::apply(keybinds);
        }
    }
}

/// Installs desktop's native menu bar refresh hook for keybind override updates.
pub fn init() {
    overrides::set_on_changed(crate::menubar::refresh);
}
