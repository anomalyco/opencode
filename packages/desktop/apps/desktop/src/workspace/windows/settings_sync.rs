//! Cross-window settings synchronization and live `Settings` diff application.

use crate::App;

use super::for_each_other_live_window;

/// Syncs `settings.scheme` and the native window color scheme across every other open window.
pub fn sync_color_scheme(exclude_id: &str, scheme: crate::settings::Scheme) {
    let color_scheme = scheme.color_scheme();
    for_each_other_live_window(exclude_id, |app| {
        app.update_if(move |s, tx| {
            if s.settings.scheme == scheme {
                return false;
            }
            s.settings.scheme = scheme;
            tx.set_color_scheme(color_scheme);
            tx.instant();
            true
        });
    });
}

/// Syncs `settings.keep_service_running` across every other open host window so quitting from
/// another window cannot overwrite the process-wide quit policy with a stale value.
pub fn sync_keep_service_running(exclude_id: &str, enabled: bool) {
    for_each_other_live_window(exclude_id, |app| {
        app.update_if(move |s, _| {
            if s.settings.keep_service_running == enabled {
                return false;
            }
            s.settings.keep_service_running = enabled;
            true
        });
    });
}

/// Syncs persisted `Settings` across every other open window (`settings/model.tsx` `sync: true`,
/// `opencode#67759`): changes made in the popped-out Settings window or `settings_set` apply live.
pub fn sync_settings(exclude_id: &str, next: &crate::settings::Settings) {
    for_each_other_live_window(exclude_id, |app| {
        let next = next.clone();
        app.update_if(move |s, tx| {
            if *s.settings == next {
                return false;
            }
            let prev = (*s.settings).clone();
            *s.settings = next;
            s.apply_settings_diff(&prev, tx);
            true
        });
    });
}

/// Syncs interface zoom set from Settings > Appearance across every other open window.
pub fn sync_zoom(exclude_id: &str, level: f32) {
    for_each_other_live_window(exclude_id, |app| {
        app.update_if(move |s, tx| {
            if (*s.zoom - level).abs() < f32::EPSILON {
                return false;
            }
            *s.zoom = level;
            s.gestures.zoom_pinch.leveled();
            tx.instant();
            true
        });
    });
}

/// Closes orphaned tabs belonging to deleted or replaced server `key` across every other open
/// live window and syncs any open Edit server dialog there.
pub fn sync_server_removed(exclude_id: &str, key: &opencode_kit::servers::ServerKey) {
    for_each_other_live_window(exclude_id, |app| {
        let key = key.clone();
        app.update(move |s, tx| {
            s.remove_server_tabs(&key, tx);
            crate::servers::dialog::sync(s, tx);
        });
    });
}

impl App {
    /// Applies every live window side effect after `self.settings` changes from `prev`.
    pub(crate) fn apply_settings_diff(&mut self, prev: &crate::settings::Settings, tx: &mut rune::Tx) {
        tx.instant();
        #[cfg(windows)]
        if prev.close_to_tray && !self.settings.close_to_tray {
            self.reveal();
        }
        if !prev.new_navigation.enabled
            && self.settings.new_navigation.enabled
            && !self.settings.new_navigation.seeded
        {
            crate::shell::navigation::migrate::run(self);
            self.settings.new_navigation = crate::settings::new_navigation::seed(
                self.settings.tab_layout,
                self.settings.sidebar_organize,
                self.settings.navigation,
                self.settings.tab_grouping,
                &self.settings.new_navigation,
            );
        }
        if prev.scheme != self.settings.scheme {
            tx.set_color_scheme(self.settings.scheme.color_scheme());
        }
        if prev.theme != self.settings.theme {
            crate::themes::set_active(&self.settings.theme);
        }
        crate::appearance::fonts::ensure_for_settings(&self.settings, Some(tx));
        let next_fonts = crate::settings::families(&self.settings);
        if crate::settings::families(prev) != next_fonts {
            tx.set_font_families(next_fonts.0, next_fonts.1);
        }
        let term_font_changed = (prev.terminal_font, prev.terminal_font_name.as_str())
            != (self.settings.terminal_font, self.settings.terminal_font_name.as_str());
        if term_font_changed {
            self.diag.knobs.set(&crate::terminal::TERM_FONT, self.settings.terminal_font as f32);
            crate::terminal::set_custom_font(&self.settings.terminal_font_name);
        }
        let fonts_changed = term_font_changed
            || prev.ui_font != self.settings.ui_font
            || prev.ui_font_name != self.settings.ui_font_name
            || prev.code_font != self.settings.code_font
            || prev.code_font_name != self.settings.code_font_name;
        if fonts_changed {
            let fields = crate::settings::pages::appearance::Fields::from(&self.settings);
            if let Some(pages) = self.kernel.slots.try_get_mut(&crate::settings::SETTINGS_PAGES) {
                pages.fonts = fields;
            }
        }
        if prev.reduce_motion != self.settings.reduce_motion {
            self.apply_reduce_motion();
        }
        if prev.language != self.settings.language {
            crate::language::sync_setting(self, tx);
        }
        if prev.keybinds != self.settings.keybinds {
            crate::keymap::overrides::apply(&self.settings.keybinds);
            crate::menubar::refresh();
        }
        if prev.terminal_leader_key != self.settings.terminal_leader_key {
            crate::key_sequence::disarm_leader(self, tx);
        }
        if prev.spellcheck_languages != self.settings.spellcheck_languages {
            rune::spell::set_languages(&self.settings.spellcheck_languages);
        }
        if prev.disable_local_server != self.settings.disable_local_server {
            self.apply_local_server_disabled(self.settings.disable_local_server, tx);
        }
        crate::knobs::reseed_mirrors(self);
        // Run last so `sync_tab_layout`'s `tx.animated()` flight is not clobbered by `tx.instant()`.
        let nav_changed = prev.tab_layout != self.settings.tab_layout
            || prev.sidebar_organize != self.settings.sidebar_organize
            || prev.navigation != self.settings.navigation
            || prev.new_navigation.enabled != self.settings.new_navigation.enabled
            || prev.new_navigation.mode != self.settings.new_navigation.mode
            || prev.new_navigation.tab_position != self.settings.new_navigation.tab_position
            || prev.effective_tab_layout() != self.settings.effective_tab_layout();
        if nav_changed {
            self.sync_tab_layout(tx);
        }
    }
}
