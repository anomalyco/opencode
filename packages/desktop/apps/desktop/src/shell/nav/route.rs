//! The page a window shows (Desktop's `LayoutRoute`, `shell/state/layout.tsx:72-78`): Home, a
//! draft tab's new-session page, or a session on one of the servers the app keeps live at once
//! (`/server/<base64 server>/session/<id>`).

use opencode_kit::servers::ServerKey;

impl crate::App {
    /// Whether the Session browser preference makes Home a reachable page (`general.sessionBrowser`).
    pub(crate) fn uses_home_browser(&self) -> bool {
        self.settings.session_browser == crate::settings::SessionBrowser::Home
    }

    /// Explicit Home when Session browser is Home; in Search mode Home is unreachable and the
    /// entry point opens session search instead.
    pub(crate) fn open_home(&mut self, tx: &mut rune::Tx) {
        if !self.uses_home_browser() {
            self.open_session_search(tx);
            return;
        }
        self.enter_home(tx);
    }

    /// Enters the explicit Home page, remembering the open tab to return to and closing Settings.
    pub(crate) fn enter_home(&mut self, tx: &mut rune::Tx) {
        self.clear_header_launch();
        if *self.route != Route::Home && let Some(cur) = self.current_tab() {
            *self.gestures.home_return_tab = Some(cur);
        }
        self.close_settings();
        *self.opening = None;
        *self.route = Route::Home;
        tx.settle();
    }

    /// Leaves the current page for the empty Landing state; the shell resolves it to the
    /// restored tab or a new draft (or connection recovery when no server can start a session).
    pub(crate) fn go_landing(&mut self, tx: &mut rune::Tx) {
        self.clear_header_launch();
        self.close_settings();
        *self.opening = None;
        *self.route = Route::Landing;
        tx.settle();
    }

    /// Shows Home where the app has one: explicit Home when Session browser is Home, otherwise
    /// the empty Landing state so the shell opens a session instead.
    pub(crate) fn go_home(&mut self, tx: &mut rune::Tx) {
        if self.uses_home_browser() {
            self.enter_home(tx);
        } else {
            self.go_landing(tx);
        }
    }

    /// Reconciles the active route after Session browser changes: switching from Home to Search
    /// leaves explicit Home for Landing, so a restored tab or draft opens once Settings closes.
    pub(crate) fn sync_session_browser(&mut self, tx: &mut rune::Tx) {
        if self.uses_home_browser() {
            return;
        }
        self.forget_home_history();
        if *self.route != Route::Home {
            return;
        }
        self.clear_header_launch();
        *self.opening = None;
        *self.route = Route::Landing;
        let _ = self.resolve_landing(tx);
        tx.settle();
    }

    /// Resolves the empty Landing page after restore and first-launch onboarding have had a
    /// chance to choose a tab: opens the last visible tab or a fresh draft, unless no server can
    /// start a session yet (connection recovery shows instead).
    pub(crate) fn resolve_landing(&mut self, tx: &mut rune::Tx) -> bool {
        if *self.route != Route::Landing || self.settings_open() || self.window.is_settings()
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
        if self.default_dir.is_empty() && let Some(dir) = crate::start_location::server_directory(self) {
            *self.default_dir = dir.to_owned();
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
    /// Empty window before the shell resolves the next tab: startup, restored legacy Home routes,
    /// a closed/archived/deleted/torn last tab, and server setup.
    #[default]
    Landing,
    /// Explicitly opened Home (`general.sessionBrowser = home`).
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
            Route::Landing | Route::Home | Route::Automations | Route::Draft(_) => None,
        }
    }
}
