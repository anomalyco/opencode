//! The page a window shows (Desktop's `LayoutRoute`, `shell/state/layout.tsx:72-78`): Home, a
//! draft tab's new-session page, or a session on one of the servers the app keeps live at once
//! (`/server/<base64 server>/session/<id>`).

use opencode_kit::servers::ServerKey;

impl crate::App {
    /// Keeps Home open when a returning window explicitly saved an empty tab list (`tabs: []`),
    /// distinguishing it from a brand-new window (`tabs` absent) or an explicit `--directory`.
    pub(crate) fn keep_restored_empty_home(&mut self) {
        if *self.route == Route::Home
            && !self.window.fresh
            && crate::arg("--directory").is_none()
            && !crate::storage::seed_deferred()
            && !(crate::launch::onboarding::eligible_for_onboarding(self) && crate::launch::onboarding::is_pending())
        {
            *self.gestures.home_open = true;
        }
    }

    /// Home is still the persisted fallback for an empty window. Resolve it after
    /// restore and first-launch onboarding have had a chance to choose a tab.
    pub(crate) fn resolve_landing(&mut self, tx: &mut rune::Tx) -> bool {
        if crate::start_location::poll_pending_new_session(self, tx) {
            return true;
        }
        if *self.route != Route::Home {
            if *self.gestures.home_open {
                *self.gestures.home_open = false;
            }
            return false;
        }
        if *self.gestures.home_open {
            return false;
        }
        if self.settings_open() || self.window.is_settings()
            || self.opening.is_some() || crate::launch::waiting(self)
            || crate::storage::seed_deferred() || !crate::storage::is_ready()
            || (crate::launch::onboarding::eligible_for_onboarding(self) && crate::launch::onboarding::is_pending())
        {
            return false;
        }
        if let Some(tab) = self.tabs.iter().rev().find(|t| self.tab_visible(t)) {
            self.select_tab(&tab.uid(), tx);
            return true;
        }
        if crate::view::home::connection_required(self) {
            return false;
        }
        if let Some(dir) = crate::start_location::resolve_landing(self) {
            *self.default_dir = dir;
        }
        self.new_draft_tab(tx);
        if crate::auto_focus_composer(tx) {
            self.composer.focused = true;
        }
        true
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Route {
    /// Empty window, including restored legacy Home routes and server setup.
    #[default]
    Home,
    /// Automations screen (`/automations`, opencode#66393).
    Automations,
    /// Session `id` on `server`. The window works against `server` while it shows it
    /// (`servers::runtime`'s checkout).
    Session { server: ServerKey, id: String },
    /// "New session": an empty page with the composer, shown by the draft tab with this id.
    Draft(String),
}

impl Route {
    /// Session `id` on the server the window is working against now (the checkout), the server
    /// every session id this turn reads or hears comes from.
    pub fn here(id: String) -> Route {
        Route::Session { server: crate::servers::runtime::current(), id }
    }

    pub fn session(server: ServerKey, id: impl Into<String>) -> Route {
        Route::Session { server, id: id.into() }
    }

    /// Whether it shows session `id` (a session route is always on the checked-out server).
    pub fn is_session(&self, id: &str) -> bool {
        matches!(self, Route::Session { id: open, .. } if open == id)
    }

    /// The server a session route is on.
    pub fn server(&self) -> Option<&ServerKey> {
        match self {
            Route::Session { server, .. } => Some(server),
            Route::Home | Route::Automations | Route::Draft(_) => None,
        }
    }
}
