//! Desktop `App` entrypoints and kernel [`Feature`] registration for Settings (commands,
//! overlays, and per-frame polling).

use super::{SETTINGS_PAGES, SETTINGS_SCREEN};
use opencode_feature_settings::{
    ABOUT_NOTICES_OVERLAY_ID, GO_USAGE_OVERLAY_ID, OVERLAY_ID, PROVIDER_REMOVAL_OVERLAY_ID, Scheme, Settings,
    THEME_PICKER_OVERLAY_ID, WORKTREE_DELETE_OVERLAY_ID, change_settings, pages, set_fold_user, set_scheme,
    set_show_agent,
};
use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration};
use opencode_kit::model::Project;
use rune::{KeyEvent, Tx};

use crate::App;
use crate::keymap::Bind;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[path = "theme_split.rs"]
mod theme_split;
#[cfg(target_arch = "wasm32")]
#[path = "about_split.rs"]
mod about_split;
#[cfg(target_arch = "wasm32")]
#[path = "models_split.rs"]
mod models_split;
#[cfg(target_arch = "wasm32")]
#[path = "shortcuts_split.rs"]
mod shortcuts_split;
#[cfg(target_arch = "wasm32")]
#[path = "worktrees_split.rs"]
mod worktrees_split;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod search_unicode_split {
    #[allow(unused_braces)]
    mod loader {
        use opencode_search::UnicodeOps;

        #[rune::split("settings", symbol = "search_unicode_ops")]
        pub(super) async fn load_search_unicode_ops() -> UnicodeOps {
            opencode_search::default_unicode_ops()
        }
    }

    /// Installs `opencode-search`'s Unicode tables synchronously once `settings` is already loaded.
    pub(super) fn install_when_loaded() {
        if !opencode_search::has_unicode_ops()
            && rune::split::is_chunk_loaded("settings")
            && let Some(Ok(ops)) =
                opencode_kit::async_task::try_block_on_ready(loader::load_search_unicode_ops())
        {
            opencode_search::install_unicode_ops(ops);
        }
    }
}

impl App {
    pub fn settings_open(&self) -> bool {
        self.kernel.slots.get(&SETTINGS_SCREEN).is_open()
    }

    pub fn settings_is_capturing(&self) -> bool {
        self.settings_open()
            && self.kernel.slots.untracked(&SETTINGS_PAGES).shortcuts.capture.is_capturing()
    }

    pub fn set_settings_open(&mut self, open: bool) {
        if self.settings_open() != open {
            crate::start_location::cancel_pending_new_session(self);
        }
        self.kernel.slots.get_mut(&SETTINGS_SCREEN).set_open(open);
        if open {
            super::split::on_screen_opened_direct(self);
        } else {
            super::split::on_screen_closed_direct(self);
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                worktrees_split::on_settings_closed(self);
                shortcuts_split::on_settings_closed(self);
                about_split::on_settings_closed(self);
                models_split::on_settings_closed(self);
            }
        }
    }

    /// Effective theme id painted this frame: active theme-picker live preview when open, else saved theme.
    pub fn effective_theme_id(&self) -> &str {
        if self.settings_open()
            && let Some(id) = self.kernel.slots.try_get(&SETTINGS_PAGES).and_then(|p| p.theme_picker.preview_id())
        {
            return id;
        }
        self.settings.theme.as_str()
    }

    pub fn dark(&self, cx: &rune::Cx<App>) -> bool {
        self.settings.is_dark(cx.system_contrast().map(|c| c.window), cx.system_dark())
    }

    pub fn open_settings(&mut self) {
        super::split::open_at(self, pages::Page::General);
    }

    pub fn open_settings_at(&mut self, page: pages::Page) {
        super::split::open_at(self, page);
    }

    pub fn close_settings(&mut self) {
        super::split::close_app(self);
    }

    pub(crate) fn change_settings(&mut self, f: impl FnOnce(&mut Settings)) {
        change_settings(self, f);
    }

    pub fn set_show_agent(&mut self, on: bool) {
        set_show_agent(self, on);
    }

    pub fn set_fold_user(&mut self, on: bool) {
        set_fold_user(self, on);
    }

    pub fn set_scheme(&mut self, scheme: Scheme, tx: &mut Tx) {
        set_scheme(self, scheme, tx);
        if !self.window.id.is_empty() {
            crate::windows::sync_color_scheme(&self.window.id, scheme);
        }
    }

    pub fn set_keep_service_running(&mut self, enabled: bool) {
        self.change_settings(|x| x.keep_service_running = enabled);
        if !self.window.id.is_empty() {
            crate::windows::sync_keep_service_running(&self.window.id, enabled);
        }
    }

    pub fn set_disable_local_server(&mut self, disabled: bool, tx: &mut Tx) {
        if !crate::servers::has_local_server_slot() {
            return;
        }
        if !disabled && crate::servers::local_server_forced_disabled() {
            return;
        }
        tx.instant();
        self.change_settings(|x| x.disable_local_server = disabled);
        self.apply_local_server_disabled(disabled, tx);
    }

    pub(crate) fn apply_local_server_disabled(&mut self, disabled: bool, tx: &mut Tx) {
        crate::servers::sync_local_server_disabled(disabled, self.persists());
        if crate::servers::local_server_disabled() {
            #[cfg(not(target_arch = "wasm32"))]
            crate::servers::sidecar::disable();
            crate::servers::runtime::clear_sidecar();
            crate::launch::clear_sidecar(self);
            self.leave_hidden_server(tx);
            if self.kernel.slots.get(&SETTINGS_PAGES).server.key.is_sidecar()
                && let Some(next_key) = crate::servers::registry::visible(self).into_iter().next().map(|e| e.key())
            {
                self.kernel.slots.get_mut(&SETTINGS_PAGES).server.key = next_key;
            }
        } else {
            if crate::servers::runtime::own_server().is_none() {
                crate::servers::runtime::set_sidecar(&crate::launch::initial_server());
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                crate::servers::sidecar::start();
                if let Some(wake) = (*self.waker).clone() {
                    crate::servers::sidecar::register_wake(wake);
                }
            }
        }
        tx.wake_after(std::time::Duration::ZERO);
    }

    pub fn settings_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        super::split::key_app(self, ev, tx)
    }

    pub fn toggle_settings(&mut self, tx: &mut Tx) {
        let was_open = self.settings_open();
        super::split::toggle_app(self, tx);
        if was_open && !self.settings_open() && self.window.focused {
            crate::notifications::seen_routed(self);
        }
    }

    pub fn zoom_by(&mut self, dir: i32, tx: &mut Tx) {
        tx.instant();
        self.set_zoom(dir);
    }

    /// Sets the window's zoom to `level` (Appearance › Zoom), clamped as the zoom keys clamp it.
    pub fn set_zoom_level(&mut self, level: f32) {
        *self.zoom = level.clamp(crate::shortcuts::ZOOM_MIN, crate::shortcuts::ZOOM_MAX);
        self.gestures.zoom_pinch.leveled();
        if self.persists() {
            crate::tabs::save_zoom(*self.zoom);
        }
        if !self.window.id.is_empty() {
            crate::windows::sync_zoom(&self.window.id, *self.zoom);
        }
    }

    /// Whether Settings can be popped out into its own window from this window (`opencode#67759`).
    pub fn can_pop_out_settings(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            !self.window.is_settings() && self.persists() && !self.window.id.is_empty()
        }
    }

    /// Opens (or focuses and navigates) Settings in a dedicated window and closes inline Settings
    /// here if it was open (`surface.popOut()`, `opencode#67759`).
    pub fn pop_out_settings(&mut self, tx: &mut Tx) -> bool {
        if !self.can_pop_out_settings() {
            return false;
        }
        let was_open = self.settings_open();
        let (page, server) = if was_open {
            let pages = self.kernel.slots.get(&SETTINGS_PAGES);
            (pages.page.clone(), pages.server.key.clone())
        } else {
            (pages::Page::General, crate::servers::runtime::desired(self))
        };
        let opened = crate::windows::open_settings_window(self, page, server);
        if opened && was_open {
            tx.instant();
            self.close_settings();
            if self.has_composer() && crate::auto_focus_composer(tx) {
                self.composer.focused = true;
            } else {
                tx.blur();
            }
        }
        opened
    }

    /// Initializes a freshly opened dedicated Settings window at `(page, server)`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_settings_window_target(&mut self, page: pages::Page, server: opencode_kit::servers::ServerKey) {
        if self.kernel.slots.untracked(&SETTINGS_PAGES).server.key != server {
            self.kernel.slots.get_mut(&SETTINGS_PAGES).server.key = server;
        }
        self.open_settings_at(page);
    }

    /// Navigates an already-open dedicated Settings window to `(page, server)`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn navigate_settings_window(&mut self, page: pages::Page, server: opencode_kit::servers::ServerKey, tx: &mut Tx) {
        if self.kernel.slots.untracked(&SETTINGS_PAGES).server.key != server {
            self.kernel.slots.get_mut(&SETTINGS_PAGES).server.key = server;
        }
        self.open_settings_page(page, tx);
    }

    pub fn open_settings_page(&mut self, page: pages::Page, tx: &mut Tx) {
        super::split::open_page(self, page, tx);
    }

    pub fn edit_project(&mut self, dir: &str, tx: &mut Tx) {
        super::split::edit_project_app(self, dir, tx);
    }

    pub fn apply_project(&mut self, mut updated: Project) {
        crate::projects::preserve_project_activity(rune::Tracked::untracked(&self.projects), std::slice::from_mut(&mut updated));
        match self.projects.iter_mut().find(|p| crate::projects::same_project_entry(p, &updated)) {
            Some(p) => *p = updated,
            None => self.projects.push(updated),
        }
    }
}

/// Kernel feature registration for the Settings screen, overlays, and per-frame poll.
pub struct SettingsFeature;

impl Feature<App> for SettingsFeature {
    fn id(&self) -> &'static str {
        "feature.settings"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&SETTINGS_SCREEN)
            .register_slot(&SETTINGS_PAGES)
            .register_slot(&super::split::SETTINGS_SPLIT)
            .register_slot(&crate::appearance::custom_themes::CUSTOM_THEMES);
        builder.add_setup("settings.split_waker", |s, w| {
            rune::split::set_stale_build_waker(w.clone());
            s.kernel.slots.get_or_default_mut_untracked(&super::split::SETTINGS_SPLIT).set_waker(w);
        });
        builder.add_command(
            CommandEntry::<App>::from_key(
                "settings",
                opencode_i18n::key!("command.settings.open"),
                crate::commands::order::SETTINGS,
                |s, tx| s.toggle_settings(tx),
            )
            .bind_id(Bind::Settings.id()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "settings.openWindow",
                opencode_i18n::key!("command.settings.openWindow"),
                crate::commands::order::SETTINGS_WINDOW,
                |s, tx| {
                    s.pop_out_settings(tx);
                },
            )
            .bind_id(Bind::SettingsWindow.id())
            .when(|s: &App| s.can_pop_out_settings()),
        );
        // Flips Text rendering from the palette, to compare renderers on the same screen.
        builder.add_command(CommandEntry::<App>::from_key(
            "text-rendering.cycle",
            opencode_i18n::key!("rune.textRendering.cycle"),
            crate::commands::order::TEXT_RENDERING_CYCLE,
            |s, _| s.set_text_renderer(s.settings.text_renderer.cycle()),
        ));
        use super::split::{self, SettingsOverlay};
        builder.register_overlay(
            OverlayRegistration::<App>::new(ABOUT_NOTICES_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    split::render_overlay(s, cx, SettingsOverlay::AboutNotices)
                })
                .above(crate::terminal::PASTE_OVERLAY_ID)
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, SettingsOverlay::AboutNotices)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(WORKTREE_DELETE_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    split::render_overlay(s, cx, SettingsOverlay::WorktreeDelete)
                })
                .above(crate::terminal::PASTE_OVERLAY_ID)
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, SettingsOverlay::WorktreeDelete)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                // Full-page Settings renders inside `shell`'s main panel (not as an overlay), so its
                // key handler runs last in `key_band::LOW`, after both switchers.
                .with_key_in(crate::overlays::key_band::LOW, |s, ev, tx| s.settings_key(ev, tx))
                .with_dismiss(split::back_to_app_app),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(GO_USAGE_OVERLAY_ID)
                // Rendered inline from `pages::go_usage::trigger` via `El::portal(POPOVERS, ...)`.
                .with_key_in(crate::overlays::key_band::POPUP, |s, ev, tx| {
                    split::key_overlay(s, ev, tx, SettingsOverlay::GoUsage)
                })
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, SettingsOverlay::GoUsage)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(THEME_PICKER_OVERLAY_ID)
                // Rendered inline from `pages::theme_picker::trigger` via `El::portal(POPOVERS, ...)`.
                .with_key_in(crate::overlays::key_band::POPUP, |s, ev, tx| {
                    split::key_overlay(s, ev, tx, SettingsOverlay::ThemePicker)
                })
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, SettingsOverlay::ThemePicker)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(PROVIDER_REMOVAL_OVERLAY_ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    split::render_overlay(s, cx, SettingsOverlay::ProviderRemoval)
                })
                .above("dialog.servers")
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, SettingsOverlay::ProviderRemoval)),
        );
        use crate::tick::stage;
        builder.schedule(stage::INGEST_LOCAL, "settings.split", |s, _, tx| {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                search_unicode_split::install_when_loaded();
                models_split::install_core_when_loaded();
            }
            let changed = split::poll(s, tx);
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                search_unicode_split::install_when_loaded();
                models_split::install_core_when_loaded();
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let changed = changed
                | shortcuts_split::poll_if_pending(s, tx)
                | models_split::poll_if_requested(s, tx);
            changed
        });
        builder.schedule(stage::INGEST_LOCAL, "settings.search", |s, _, tx| {
            split::poll_with(s, |m, s| (m.poll_search_and_models)(s, tx))
        }).after("settings.split");
        builder.schedule(stage::INGEST_LOCAL, "settings.servers_unavailable", |s, _, tx| {
            split::poll_with(s, |m, s| {
                (m.poll_servers_unavailable)(s, tx);
                false
            })
        });
        builder.schedule(stage::DERIVE_TIMELINE, "settings.worktrees", |s, _, tx| {
            let changed = split::poll_with(s, |m, s| (m.poll_worktrees)(s, tx));
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let changed = changed | worktrees_split::poll_if_pending(s, tx);
            changed
        });
        builder.schedule(stage::REACT_STATUS, "settings.project", |s, _, tx| {
            split::poll_with(s, |m, s| (m.poll_project)(s, tx))
        });
        builder.schedule(stage::REACT_STATUS, "settings.about", |s, now, tx| {
            let changed = split::poll_with(s, |m, s| (m.poll_about)(s, now, tx));
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let changed = changed | about_split::poll_if_pending(s, tx);
            changed
        });
        builder.schedule(stage::REACT_STATUS, "settings.theme_picker", |s, now, tx| {
            split::poll_with(s, |m, s| (m.poll_theme_picker)(s, now, tx))
        });
        // Precaution: shares `SETTINGS_PAGES.project` with `settings.project`.
        builder.schedule(stage::REACT_STATUS, "settings.projects", |s, _, _| {
            split::poll_with(s, |m, s| (m.poll_projects)(s))
        }).after("settings.project");
        #[cfg(target_arch = "wasm32")]
        {
            #[cfg(not(rune_wasm_split))]
            {
                builder.add_setup("settings_about.eager", |_, _| about_split::install_eager());
                builder.add_setup("settings_worktrees.eager", |_, _| worktrees_split::install_eager());
                builder.add_setup("settings_shortcuts.eager", |_, _| shortcuts_split::install_eager());
                builder.add_setup("settings_models.eager", |_, _| models_split::install_eager());
                builder.add_setup("search_unicode.eager", |_, _| {
                    opencode_search::install_unicode_ops(opencode_search::default_unicode_ops());
                });
            }
            #[cfg(rune_wasm_split)]
            {
                builder.add_setup("theme_catalog.waker", theme_split::setup_waker);
                builder.add_setup("settings_about.waker", about_split::setup_waker);
                builder.add_close("settings_about.close", about_split::on_close);
                builder.add_setup("settings_worktrees.waker", worktrees_split::setup_waker);
                builder.add_close("settings_worktrees.close", worktrees_split::on_close);
                builder.add_setup("settings_shortcuts.waker", shortcuts_split::setup_waker);
                builder.add_close("settings_shortcuts.close", shortcuts_split::on_close);
                builder.add_setup("settings_models.waker", models_split::setup_waker);
                builder.add_close("settings_models.close", models_split::on_close);
            }
            builder.add_setup("settings.themes_waker", |_, w| {
                opencode_ui::themes::register_waker(w);
            });
            builder.schedule(stage::REACT_STATUS, "settings.themes_catalog", |_, _, tx| {
                thread_local! {
                    static SEEN_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
                }
                let generation = opencode_ui::themes::generation();
                if SEEN_GENERATION.replace(generation) != generation {
                    tx.instant();
                    return true;
                }
                false
            });
        }
    }
}
