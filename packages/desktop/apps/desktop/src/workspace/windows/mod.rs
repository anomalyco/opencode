//! The app's windows, all in this process as Desktop's are in its main process
//! (`packages/desktop/src/main/windows`): each has its own tabs, page and layout, and they share
//! the server connection's event stream (`opencode_kit::client::EventHub`) and one copy of the
//! session data it brings (`peer`), and the plugins' app halves (`plugin_host`).
//!
//! Window registry, placement, storage, legacy web migration, closed-window reopen archiving,
//! deferred persistence scheduling, close policy, shown-session queries, and the taskbar state
//! machine live in `opencode-feature-windows` (`features/windows`) behind
//! `opencode_feature_windows::host::WindowsHost` and `WindowsEnv`. This module and [`adapter`]
//! preserve existing `crate::windows::*` paths, [`Window`], and `impl App` methods, while
//! `life`, `peer`, `open`, `tear`, `settings_sync`, `tray`, and `tear_stories` remain desktop-only.

use opencode_feature_windows::{close, persistence, registry, reopen_impl, shown, store_impl};
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_windows::{placement, taskbar};
#[cfg(not(target_arch = "wasm32"))]
use rune::WindowHandle;

mod adapter;
#[cfg(not(target_arch = "wasm32"))]
mod life;
mod open;
pub mod peer;
mod settings_sync;
pub mod tear;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod tear_stories;
#[cfg(windows)]
mod tray;

/// Scheduled `windows.persist` system adapter (`stage::PERSIST_FLUSH`).
pub(crate) mod persist_poll {
    pub(crate) use super::adapter::poll_persist as poll;
}

/// Thin desktop shim over `store_impl` ensuring `opencode_feature_windows::host::WindowsEnv` is initialized.
pub mod store {
    #[cfg(not(target_arch = "wasm32"))]
    pub use super::store_impl::Frame;
    pub use super::store_impl::new_id;

    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_ids(ids: &[String]) {
        super::adapter::ensure_env();
        super::store_impl::save_ids(ids);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn launch_ids() -> (Vec<String>, bool) {
        super::adapter::ensure_env();
        super::store_impl::launch_ids()
    }

    pub fn save(w: &super::Window, key: &str, value: &serde_json::Value) {
        super::adapter::ensure_env();
        super::store_impl::save(&w.id, key, value);
    }

    pub fn save_owned(w: &super::Window, key: &str, value: serde_json::Value) {
        super::adapter::ensure_env();
        super::store_impl::save_owned(&w.id, key, value);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_frame_for(id: &str, displays: &[rune::Display]) -> Option<Frame> {
        super::adapter::ensure_env();
        super::store_impl::load_frame_for(id, displays)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_layout(id: &str) -> Option<rune::LayoutSeed> {
        super::adapter::ensure_env();
        super::store_impl::load_layout(id)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_layout(id: &str, seed: &rune::LayoutSeed) {
        super::adapter::ensure_env();
        super::store_impl::save_layout(id, seed);
    }

    #[cfg(target_os = "linux")]
    pub fn load_appearance() -> Option<rune::Appearance> {
        super::adapter::ensure_env();
        super::store_impl::load_appearance()
    }

    #[cfg(target_os = "linux")]
    pub fn save_appearance(seen: rune::Appearance) {
        super::adapter::ensure_env();
        super::store_impl::save_appearance(seen);
    }
}

/// Thin desktop shim over `reopen_impl` ensuring `opencode_feature_windows::host::WindowsEnv` is initialized.
pub mod reopen {
    pub fn expire(now_ms: i64) {
        super::adapter::ensure_env();
        super::reopen_impl::expire(now_ms);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn sweep_lost(now_ms: i64) {
        super::adapter::ensure_env();
        super::reopen_impl::sweep_lost(now_ms);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn reopen_newest(s: &crate::App) {
        super::adapter::ensure_env();
        super::reopen_impl::reopen_newest(s);
    }
}

pub(crate) use adapter::{
    any_other_window_page_work_in_flight, any_window_settings_open, app_focused,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use adapter::app_handle_of;
#[cfg(not(target_arch = "wasm32"))]
pub use adapter::{any_app_handle, focused_main, reopen};
pub use adapter::{sync_shown, view_scale, visit_other_windows_cached_user_messages, wake_all_windows};
pub use close::handle;
#[cfg(not(target_arch = "wasm32"))]
pub use open::{launch, open_rest, opened};
pub use open::{new_window, open_settings_window};
pub(crate) use registry::fnv1a_64;
#[cfg(not(target_arch = "wasm32"))]
pub use registry::SETTINGS_WINDOW_ID;
pub use registry::{Kind, connect, host_window_count};
pub use settings_sync::{
    sync_color_scheme, sync_keep_service_running, sync_sections, sync_server_removed,
    sync_settings, sync_zoom,
};
pub use shown::{any_other_window_unreported, other_windows_shown};
pub(crate) use shown::{
    any_other_live_window, other_windows_all_shown, other_windows_all_shown_scoped,
    other_windows_use_server, session_shown_servers, session_window, window_shows_session,
};

use adapter::for_each_other_live_window;
#[cfg(not(target_arch = "wasm32"))]
use adapter::{register, saved_window_targets, settings_window};
#[cfg(not(target_arch = "wasm32"))]
use registry::set_focused;

#[cfg(not(target_arch = "wasm32"))]
use placement::PlacementSave;

/// One window's identity and what it tracks of itself.
#[derive(Default)]
pub struct Window {
    /// Its persistent id (`opencode.window.<id>.dat`); empty for headless runs and tests, which
    /// keep nothing.
    pub id: String,
    /// Main app window or dedicated popped-out Settings window (`opencode#67759`).
    pub kind: Kind,
    /// Initial `(page, server)` handed to a freshly opened Settings window.
    #[cfg(not(target_arch = "wasm32"))]
    pub settings_target: Option<(crate::settings::pages::Page, opencode_kit::servers::ServerKey)>,
    /// The one window of a profile that never saved a window list: Desktop's tabs come into it
    /// (`crate::seed`).
    pub fresh: bool,
    /// Where it is, and the frame restoring it returns to. Stored in a `Cell` so coalesced
    /// `on_placement` updates do not bump `Tracked<Window>` during window drags.
    #[cfg(not(target_arch = "wasm32"))]
    pub placement: std::cell::Cell<placement::Placement>,
    /// Last saved frame and debounced pending save driven by `App::on_placement`.
    #[cfg(not(target_arch = "wasm32"))]
    placement_save: std::cell::Cell<PlacementSave>,
    /// What its taskbar button shows.
    #[cfg(not(target_arch = "wasm32"))]
    pub taskbar: taskbar::Taskbar,
    /// The tab strip's rect in window points, where a tab dropped from another window lands.
    #[cfg(not(target_arch = "wasm32"))]
    pub strip: Option<[f32; 4]>,
    /// A tab being dragged out of this window's strip into a window of its own.
    #[cfg(not(target_arch = "wasm32"))]
    pub tear: tear::Tear,
    /// Tabs the window opened with (a torn-out tab), and their drafts.
    #[cfg(not(target_arch = "wasm32"))]
    pub seed: Option<open::Seed>,
    /// How it starts its life: open, or a torn-out tab's window following the pointer.
    #[cfg(not(target_arch = "wasm32"))]
    pub life: life::Life,
    /// A torn-tab preview opened from a full-screen window on macOS: it joins that full-screen
    /// Space as an auxiliary window while dragging instead of making a new Space.
    #[cfg(not(target_arch = "wasm32"))]
    pub torn_auxiliary: bool,
    /// The last window, hidden in the macOS Dock or Windows system tray.
    pub hidden: bool,
    /// Its display scale before or outside `view` (from the opening display, `placement`, or web).
    pub scale: f32,
    /// It holds the keyboard (`on_focus`): only then does it report what's seen as viewed.
    pub focused: bool,
    /// True once `.on_close` has finished quit teardown (`is_quit == true`) for this window,
    /// preventing Rune's immediate post-close `.on_quit` pass from repeating quit teardown while
    /// keeping direct `.on_quit` -> `.on_close` paths and cancelled OS shutdowns unlocked.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) quit_closed: bool,
}

impl Window {
    /// A window with its own rows.
    pub fn new(id: String, fresh: bool) -> Window {
        Window { id, fresh, ..Window::default() }
    }

    /// The dedicated popped-out Settings window (`opencode#67759`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn settings(page: crate::settings::pages::Page, server: opencode_kit::servers::ServerKey) -> Window {
        Window {
            id: SETTINGS_WINDOW_ID.to_owned(),
            kind: Kind::Settings,
            settings_target: Some((page, server)),
            life: life::Life::Settings,
            ..Window::default()
        }
    }

    /// Whether this window is the dedicated popped-out Settings window.
    pub fn is_settings(&self) -> bool {
        self.kind == Kind::Settings
    }

    /// A window that keeps nothing: headless runs and tests.
    pub fn unsaved() -> Window {
        Window::default()
    }
}

/// Initial window identity for [`crate::App::new`].
pub fn initial_window() -> Window {
    adapter::ensure_env();
    let (id, fresh) = registry::initial_window_id();
    Window::new(id, fresh)
}

/// Whether any window other than `exclude_id` is open, opening, kept for relaunch, or deferred at launch.
pub(crate) fn has_other_windows(exclude_id: &str) -> bool {
    adapter::ensure_env();
    registry::has_other_windows(exclude_id)
}

/// Updates whether the current window is currently visible on screen (for cross-window tear targets).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn set_window_visible(s: &crate::App, visible: bool) {
    if s.window.id.is_empty() {
        return;
    }
    adapter::ensure_env();
    registry::set_window_visible(&s.window.id, visible);
}

/// Window `id` queued what it keeps for the quit; the last window to do so lands every window's
/// rows in one transaction and waits for it.
pub fn quit_saved(id: &str) {
    adapter::ensure_env();
    persistence::quit_saved(id);
}

/// AppKit `NSWindowCollectionBehaviorFullScreenAuxiliary`.
#[cfg(target_os = "macos")]
const FULL_SCREEN_AUXILIARY: usize = 1 << 8;

/// A torn-tab preview over a full-screen window joins its Space as an auxiliary window.
/// `tabbing_mode` defers ordering the window in until this collection behavior is applied.
#[cfg(target_os = "macos")]
pub(super) fn apply_torn_auxiliary(spec: rune::WindowSpec<crate::App>, torn: bool) -> rune::WindowSpec<crate::App> {
    if torn {
        spec.macos_window(
            rune::MacWindowOptions::default()
                .collection_behavior(FULL_SCREEN_AUXILIARY)
                .tabbing_mode(rune::MacTabbingMode::Disallowed),
        )
    } else {
        spec
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn note_opening(id: &str) {
    adapter::ensure_env();
    registry::note_opening(id);
}

#[cfg(not(target_arch = "wasm32"))]
fn attach_opening_handle(id: &str, handle: WindowHandle) {
    adapter::ensure_env();
    registry::attach_opening_handle(id, handle);
}

#[cfg(not(target_arch = "wasm32"))]
fn keep_torn(id: &str, handle: &WindowHandle) -> bool {
    adapter::ensure_env();
    registry::keep_torn(id, handle)
}

#[cfg(not(target_arch = "wasm32"))]
fn saved_ids() -> Vec<String> {
    adapter::ensure_env();
    registry::saved_ids()
}
