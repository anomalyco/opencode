//! Saved message favorites (`session.favorites`, `dialog.favorites`): toggling a prompt or an
//! assistant response into a local list and jumping back to it from the Favorite messages dialog.
//!
//! Favorites are stored in `opencode.global.dat` under `session.favorites` in Desktop's shape
//! (`{ messages: [...] }`), so a server, session and message key identifies one entry across
//! windows and restarts. Assistant favorites remember the prompt row that owns their turn
//! (`anchorID`), because the timeline only scrolls to prompts. The dialog pages older history back
//! in when a saved message is no longer loaded (`machine.rs`).

pub mod dialog;
mod machine;
pub(crate) mod menu;
mod store;

use opencode_kit::model::Transcript;
use opencode_kit::servers::ServerKey;
use rune::{KeyEvent, TextEdit, Tx};
use serde_json::Value;

pub use store::{Favorite, FavoriteInput, FavoriteRole};

/// Overlay stack identifier for the Favorite messages dialog (`opencode_kernel::OverlayStack`).
pub const FAVORITES_OVERLAY_ID: &str = "dialog.favorites";

/// Describes how this window hydrates the global favorites row, as `session-menu` preferences do:
/// the boot packet is readable on the first frame, then full storage reconciles once ready.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StorePhase {
    #[default]
    Waiting,
    Booted,
    BootedDirty,
    Ready,
}

/// Per-window favorites state: the persisted list, its hydration phase, the change generation
/// used to invalidate row caches, and the Favorite messages dialog.
pub struct Favorites {
    phase: StorePhase,
    messages: Vec<Favorite>,
    generation: u64,
    pub(crate) dialog: machine::State<machine::OpenDialog>,
    pub(crate) search: TextEdit,
}

impl Default for Favorites {
    fn default() -> Self {
        Favorites {
            phase: StorePhase::Waiting,
            messages: Vec::new(),
            generation: 0,
            dialog: machine::State::default(),
            search: TextEdit::default(),
        }
    }
}

impl Favorites {
    fn has(&self, server: &str, session_id: &str, message_id: &str) -> bool {
        store::has_favorite(&self.messages, server, session_id, message_id)
    }

    fn list(&self, server: &str, session_id: &str) -> Vec<Favorite> {
        let mut list: Vec<Favorite> = self
            .messages
            .iter()
            .filter(|m| m.server == server && m.session_id == session_id)
            .cloned()
            .collect();
        list.sort_by_key(|m| std::cmp::Reverse(m.favorited));
        list
    }

    /// Monotonic counter bumped whenever the saved list changes; timeline rows include it in
    /// their memo keys so star buttons redraw.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the Favorite messages dialog is open.
    pub fn dialog_open(&self) -> bool {
        self.dialog.is_open()
    }

    /// Approximate heap bytes retained by saved favorites and the open dialog.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .messages
            .capacity()
            .saturating_mul(size_of::<Favorite>());
        for message in &self.messages {
            total = total
                .saturating_add(message.server.capacity())
                .saturating_add(message.session_id.capacity())
                .saturating_add(message.message_id.capacity())
                .saturating_add(message.text.capacity());
            if let Some(anchor) = &message.anchor_id {
                total = total.saturating_add(anchor.capacity());
            }
        }
        total = total.saturating_add(self.search.text.capacity());
        if let Some(open) = self.dialog.open_data() {
            total = total.saturating_add(open.session.capacity());
            if let Some(active) = &open.active {
                total = total.saturating_add(active.capacity());
            }
        }
        if let machine::State::Opening { favorite, .. } = &self.dialog {
            total = total
                .saturating_add(favorite.server.capacity())
                .saturating_add(favorite.session_id.capacity())
                .saturating_add(favorite.message_id.capacity())
                .saturating_add(favorite.text.capacity());
            if let Some(anchor) = &favorite.anchor_id {
                total = total.saturating_add(anchor.capacity());
            }
        }
        total
    }
}

/// Object-safe host boundary for saved message favorites and the Favorite messages dialog.
pub trait FavoritesHost: opencode_kernel::AppEnv + opencode_kernel::AppOverlays {
    fn favorites(&self) -> &Favorites;
    fn favorites_mut(&mut self) -> &mut Favorites;

    /// Active server key the saved list is scoped to.
    fn active_server(&self) -> ServerKey {
        ServerKey::sidecar()
    }

    /// Session ID whose timeline is currently displayed (defaults to the active session).
    fn displayed_session_id(&self) -> Option<&str> {
        self.active_session_id()
    }

    fn transcript(&self, session: &str) -> Option<&Transcript>;

    /// Whether every page of `session`'s messages has loaded, so an unloaded favorite cannot be
    /// paged back to.
    fn all_pages_loaded(&self, _session: &str) -> bool {
        true
    }

    /// Requests the next older page of messages for `session` toward a favorite being opened.
    fn read_toward_place(&mut self, _session: &str, _tx: &mut Tx) {}

    /// Puts prompt `prompt` of `session` at the timeline's top.
    fn jump_to_favorite(&mut self, _session: &str, _prompt: &str, _tx: &mut Tx) -> bool {
        false
    }

    /// Whether prompt `prompt` is currently a visible prompt row of `session`, so jumping to it
    /// actually scrolls the timeline.
    fn favorite_target_visible(&self, _session: &str, _prompt: &str) -> bool {
        true
    }

    /// Prepares the shell before opening the dialog (closes conflicting dialogs/pickers/menus,
    /// blurs the composer) and returns whether composer focus should be restored on dismiss.
    fn before_favorites_open(&mut self) -> bool {
        false
    }

    /// Restores composer focus to `focused` when the dialog closes with `restore_focus == true`.
    fn restore_composer_focus(&mut self, _focused: bool) {}

    /// Fallback handler for unhandled keys inside the dialog's search field.
    fn handle_shortcut(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool {
        false
    }

    /// Whether `opencode.global.dat` is readable from the boot packet before full storage is ready.
    fn storage_boot_readable(&self) -> bool {
        self.storage_ready()
    }

    /// Whether persistent storage is hydrated and ready to read/write.
    fn storage_ready(&self) -> bool {
        false
    }

    /// Reads a JSON value from `(namespace, key)` in persistent storage.
    fn storage_read_json(&self, _namespace: &str, _key: &str) -> Option<Value> {
        None
    }

    /// Persists a JSON value under `(namespace, key)` in persistent storage.
    fn storage_write_json(&mut self, _namespace: &str, _key: &str, _value: &Value) {}

    /// Notifies peer windows that shared favorites state changed.
    fn touch_peers(&mut self) {}
}

fn read_store(host: &dyn FavoritesHost) -> Vec<Favorite> {
    host.storage_read_json(store::NAMESPACE, store::KEY)
        .map(|value| store::store_from_json(&value))
        .unwrap_or_default()
}

fn hydrate(host: &mut dyn FavoritesHost) -> bool {
    let ready = host.storage_ready();
    let boot_readable = ready || host.storage_boot_readable();
    match host.favorites().phase {
        StorePhase::Waiting => {
            if !boot_readable {
                return false;
            }
            let messages = read_store(host);
            let state = host.favorites_mut();
            state.messages = messages;
            state.phase = if ready {
                StorePhase::Ready
            } else {
                StorePhase::Booted
            };
            state.generation = state.generation.wrapping_add(1);
            true
        }
        StorePhase::Booted if ready => {
            let stored = read_store(host);
            let state = host.favorites_mut();
            let changed = state.messages != stored;
            state.messages = stored;
            state.phase = StorePhase::Ready;
            if changed {
                state.generation = state.generation.wrapping_add(1);
            }
            true
        }
        StorePhase::BootedDirty if ready => {
            host.favorites_mut().phase = StorePhase::Ready;
            false
        }
        StorePhase::Booted | StorePhase::BootedDirty | StorePhase::Ready => false,
    }
}

fn persist(host: &mut dyn FavoritesHost) {
    let value = store::store_to_json(&host.favorites().messages);
    host.storage_write_json(store::NAMESPACE, store::KEY, &value);
    host.touch_peers();
}

/// Each frame: hydrates the favorites row from boot or full storage, and advances the dialog.
pub fn poll(host: &mut dyn FavoritesHost, tx: &mut Tx) -> bool {
    let mut changed = hydrate(host);
    changed |= dialog::poll(host, tx);
    changed
}

/// Whether message `message_id` of `session` on the active server is saved.
pub fn favorite_has(host: &dyn FavoritesHost, session: &str, message_id: &str) -> bool {
    let server = host.active_server();
    host.favorites().has(server.as_str(), session, message_id)
}

/// Monotonic version of the saved list for the timeline's row memo keys.
pub fn favorite_version(host: &dyn FavoritesHost) -> u64 {
    host.favorites().generation()
}

/// Saves or removes the message described by `input` in `session` on the active server.
pub fn toggle_favorite(host: &mut dyn FavoritesHost, session: &str, input: FavoriteInput) {
    hydrate(host);
    let server = host.active_server().as_str().to_owned();
    let now = host.now_ms();
    let state = host.favorites_mut();
    let exists = store::has_favorite(&state.messages, &server, session, &input.message_id);
    if exists {
        store::remove_favorite(&mut state.messages, &server, session, &input.message_id);
    } else {
        store::add_favorite(
            &mut state.messages,
            Favorite {
                server,
                session_id: session.to_owned(),
                message_id: input.message_id,
                anchor_id: input.anchor_id,
                role: input.role,
                text: input.text,
                created: input.created,
                favorited: now,
            },
        );
    }
    state.phase = match state.phase {
        StorePhase::Booted => StorePhase::BootedDirty,
        StorePhase::Waiting => StorePhase::Ready,
        phase => phase,
    };
    state.generation = state.generation.wrapping_add(1);
    persist(host);
}

/// Drops every favorite of the deleted `sessions` on `server`.
pub fn forget_favorites(host: &mut dyn FavoritesHost, server: &ServerKey, sessions: &[String]) {
    if sessions.is_empty() {
        return;
    }
    hydrate(host);
    let changed = {
        let state = host.favorites_mut();
        let changed =
            store::forget_session_favorites(&mut state.messages, server.as_str(), sessions);
        if changed {
            state.generation = state.generation.wrapping_add(1);
        }
        changed
    };
    if changed {
        persist(host);
    }
}

pub use dialog::{close, key, open, view};
