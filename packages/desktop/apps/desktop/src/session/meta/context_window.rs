//! Which of a session's messages Desktop holds. Desktop adapter over
//! `opencode_runtime::machines::context_window`.

pub use opencode_kit::model::MessageStub as Stub;
use opencode_kit::servers::ServerKey;
pub(crate) use opencode_runtime::machines::context_window::oldest_position;
pub use opencode_runtime::machines::context_window::{Held, Start, Window};
use opencode_runtime::machines::context_window as machine;
use rune::time::Instant;

use crate::App;

/// Desktop wrapper over `opencode_runtime::machines::context_window::Windows` binding alias-aware peer-key checks on `wasm32`.
#[derive(Default)]
pub struct Windows(machine::Windows);

impl std::ops::Deref for Windows {
    type Target = machine::Windows;
    fn deref(&self) -> &Self::Target { &self.0 }
}

impl std::ops::DerefMut for Windows {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.0 }
}

impl Windows {
    /// True when any cached context window or active reader state belongs to `server`.
    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        self.0.has_server(server, same_server_str)
    }

    /// Drops every cached context window for `server` and resets the reader when it pointed there.
    pub(crate) fn forget_server(&mut self, server: &ServerKey) {
        self.0.forget_server(server, same_server_str);
    }
}

impl App {
    /// Session `id` opened: its window starts now, unless this window holds it from an earlier
    /// opening on the same connection, as Desktop's store keeps a session's pages.
    pub(crate) fn window_opened(&mut self, id: &str) {
        if rune::Tracked::untracked(&self.context_windows).is_current(server_str(self), id) {
            return;
        }
        let first = if self.settings.timeline_detail.preset() == Some(COMPACT) { 40 } else { 20 };
        let srv = server_str(self).to_owned();
        let opened = *self.now_ms;
        self.context_windows.open(srv, id.to_owned(), opened, first);
    }

    /// A page of session `id`'s messages Rune has read (`stubs`, newest first); `first` when it
    /// reached the session's first message (no cursor past it, or fewer than it asked for: the
    /// server hands out a cursor at the end too).
    pub(crate) fn window_read(&mut self, id: &str, stubs: &[Stub], older: bool, first: bool) {
        let srv = server_str(self).to_owned();
        self.context_windows.record_read(&srv, id, stubs, older, first);
    }

    /// The active server's connection came back: its sessions read afresh at their next opening.
    /// The open one keeps what it holds until then, as Desktop's open timeline does.
    pub(crate) fn windows_forgotten(&mut self) {
        let srv = server_str(self);
        if !rune::Tracked::untracked(&self.context_windows).has_current(srv) {
            return;
        }
        let srv = srv.to_owned();
        self.context_windows.mark_forgotten(&srv);
    }

    /// Each poll: the open session's timeline coming near its top reads Desktop's next page.
    pub(crate) fn poll_context_window(&mut self) -> bool {
        let (nt_id, nt_ver) = rune::Tracked::untracked(&self.pages).near_top_version();
        let near_key = (nt_id, nt_ver, rune::Tracked::version(&self.route), self.checkout.version());
        let unchanged = {
            let cw = rune::Tracked::untracked(&self.context_windows);
            if cw.near_top_cached(near_key) {
                return false;
            }
            let near = rune::Tracked::untracked(&self.pages).near_top();
            cw.is_poll_unchanged(server_str(self), &near, near_key, Instant::now)
        };
        if unchanged {
            return false;
        }
        let near = String::from(&*rune::Tracked::untracked(&self.pages).near_top());
        let Some((reader, approached)) = rune::Tracked::untracked(&self.context_windows)
            .plan_poll(server_str(self), &near, near_key, Instant::now())
        else {
            return false;
        };
        let Some(id) = self.context_windows.apply_reader(reader, near_key).map(str::to_owned) else {
            return false;
        };
        // Rune paints a short latest page before the history behind it; standing at the top of
        // that is no reader's approach.
        let read = self.pages.first_read_done(&id);
        if !(approached && read) {
            return false;
        }
        let srv = server_str(self).to_owned();
        self.context_windows.record_approach(&srv, &id)
    }

    /// A page of Rune's own landed above session `id`'s reader. Ignored unless the checked-out
    /// `(server, id)` matches the routed `Route::Session`, so parked-server `per_server` history
    /// responses (and non-routed sessions) cannot overwrite the active timeline's shared `Reader`.
    pub(crate) fn context_window_landed(&mut self, id: &str) {
        let server = self.checkout.active_untracked();
        if !matches!(
            rune::Tracked::untracked(&self.route),
            crate::Route::Session { server: rsrv, id: rid } if crate::servers::runtime::same_peer_key(rsrv, server) && rid.as_str() == id
        ) {
            return;
        }
        self.context_windows.landed(server.as_str(), id, Instant::now());
    }

    /// What Desktop holds of session `id`: none before this window opened it (all of it counts).
    pub fn held(&self, id: &str) -> Option<Held<'_>> {
        self.context_windows.held(server_str(self), id)
    }

    /// Whether Desktop holds message `message` of session `id`. A message Rune hasn't read in a
    /// page (one that arrived since) is held.
    pub fn holds(&self, id: &str, message: &str) -> bool {
        self.context_windows.holds(server_str(self), id, message)
    }
}

fn same_server_str(raw: &str, server: &ServerKey) -> bool {
    raw == server.as_str()
        || (cfg!(target_arch = "wasm32")
            && crate::servers::runtime::same_peer_key(&ServerKey::new(raw), server))
}

fn server_str(app: &App) -> &str {
    crate::servers::runtime::active(app).as_str()
}

/// `session_view::detail::PRESETS`' Compact.
const COMPACT: usize = 2;
