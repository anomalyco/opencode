//! Desktop host adapter for `opencode-feature-history::favorites` (`features/history`).

pub use opencode_feature_history::favorites::*;

use opencode_kernel::Slot;
use opencode_kit::model::Transcript;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use serde_json::Value;

use crate::App;
use crate::pickers::PickerHost as _;

pub(crate) static FAVORITES: Slot<Favorites> = Slot::new();

impl FavoritesHost for App {
    fn favorites(&self) -> &Favorites {
        self.kernel.slots.get(&FAVORITES)
    }

    fn favorites_mut(&mut self) -> &mut Favorites {
        self.kernel.slots.get_mut(&FAVORITES)
    }

    fn active_server(&self) -> ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn displayed_session_id(&self) -> Option<&str> {
        let id = App::active_session_id(self)?;
        self.displayed_session(id)
    }

    fn transcript(&self, session: &str) -> Option<&Transcript> {
        self.transcripts.get(session)
    }

    fn all_pages_loaded(&self, session: &str) -> bool {
        self.pages.first_read_done(session)
            && !self.pages.more_above(session)
            && !self
                .transcripts
                .get(session)
                .is_some_and(Transcript::has_cold)
    }

    fn read_toward_place(&mut self, session: &str, tx: &mut Tx) {
        App::read_toward_place(self, session, tx);
    }

    fn jump_to_favorite(&mut self, session: &str, prompt: &str, tx: &mut Tx) -> bool {
        opencode_feature_history::message_nav::jump_to(self, session, prompt, tx)
    }

    fn favorite_target_visible(&self, session: &str, prompt: &str) -> bool {
        opencode_feature_history::message_nav::prompt_ids(self, session)
            .iter()
            .any(|id| id == prompt)
    }

    fn before_favorites_open(&mut self) -> bool {
        let restore = self.composer.focused
            || self
                .kernel
                .slots
                .get(&crate::switcher::SWITCHER)
                .restore_composer();
        self.close_jump_dialog(false);
        self.close_fork_dialog(false);
        self.close_picker(false);
        self.close_switcher(false);
        self.close_project_switcher(false);
        self.close_message_menu();
        self.composer.focused = false;
        restore
    }

    fn restore_composer_focus(&mut self, focused: bool) {
        self.composer.focused = focused && self.has_composer();
    }

    fn handle_shortcut(&mut self, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        self.shortcut(ev, tx)
    }

    fn storage_boot_readable(&self) -> bool {
        crate::storage::is_ready() || crate::storage::boot_packet().is_some()
    }

    fn storage_ready(&self) -> bool {
        crate::storage::is_ready()
    }

    fn storage_read_json(&self, namespace: &str, key: &str) -> Option<Value> {
        crate::storage::json(namespace, key)
    }

    fn storage_write_json(&mut self, namespace: &str, key: &str, value: &Value) {
        crate::storage::set_json(namespace, key, value);
    }

    fn touch_peers(&mut self) {
        crate::windows::peer::touch(self);
    }
}

impl App {
    /// Opens the Favorite messages dialog over the displayed session (`session.favorites`).
    pub fn open_favorites_dialog(&mut self, tx: &mut Tx) -> bool {
        if let Some(id) = <App as FavoritesHost>::displayed_session_id(self).map(str::to_owned) {
            self.unpack_all_cold(&id);
        }
        opencode_feature_history::favorites::open(self, tx)
    }

    /// Whether message `message_id` of `session` is a saved favorite.
    pub fn is_message_favorite(&self, session: &str, message_id: &str) -> bool {
        opencode_feature_history::favorites::favorite_has(self, session, message_id)
    }

    /// Saves or removes a message favorite on the active server.
    pub fn toggle_message_favorite(&mut self, session: &str, input: FavoriteInput) {
        opencode_feature_history::favorites::toggle_favorite(self, session, input);
    }

    /// Saved favorites version for timeline row memo keys.
    pub fn favorites_version(&self) -> u64 {
        self.kernel.slots.get(&FAVORITES).generation()
    }
}
