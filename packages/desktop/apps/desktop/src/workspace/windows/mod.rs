//! The app's windows, all in this process as Desktop's are in its main process
//! (`packages/desktop/src/main/windows`): each has its own tabs, page and layout, and they share
//! the server connection's event stream (`opencode_kit::client::EventHub`) and one copy of the
//! session data it brings (`peer`), and the plugins' app halves (`plugin_host`).
//!
//! New Window (Ctrl+Shift+N, the ≡ menu) opens one with Rune's `open_window`; Close Window
//! (Ctrl+Shift+W) closes the one in front (`close`). Each keeps its tabs, closed tabs, panes, page and
//! drafts under its own id (`store`), and every window open at quit opens again where it was.
//! A tab dragged off the strip opens in a window of its own under the pointer (`tear`).

use std::cell::RefCell;
use std::sync::mpsc::Receiver;

use opencode_kit::client::{Incoming, Request, Write};
use rune::{AppHandle, WindowHandle};

use crate::App;

pub mod close;
mod life;
mod open;
pub mod peer;
pub mod placement;
pub mod reopen;
pub mod store;
pub mod taskbar;
pub mod tear;
pub(crate) mod tear_stories;

pub use open::{new_window, open_settings_window};

/// Persistent frame key and window id for the singleton popped-out Settings window
/// (`packages/desktop/src/main/windows/index.ts`, `opencode#67759`).
pub const SETTINGS_WINDOW_ID: &str = "settings";

/// What kind of top-level window this `App` runs in (`WindowKind`, `opencode#67759`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Main,
    Settings,
}
#[cfg(not(target_arch = "wasm32"))]
pub use open::{launch, open_rest, opened};
pub use reopen::reopen;

use placement::{PLACEMENT_SAVE_WAKE_KEY, PlacementSave, PlacementSaveEffect, PlacementSaveEvent};

/// One window's identity and what it tracks of itself.
#[derive(Default)]
pub struct Window {
    /// Its persistent id (`opencode.window.<id>.dat`); empty for headless runs and tests, which
    /// keep nothing.
    pub id: String,
    /// Main app window or dedicated popped-out Settings window (`opencode#67759`).
    pub kind: Kind,
    /// Initial `(page, server)` handed to a freshly opened Settings window.
    pub settings_target: Option<(crate::settings::pages::Page, opencode_kit::servers::ServerKey)>,
    /// The one window of a profile that never saved a window list: Desktop's tabs come into it
    /// (`crate::seed`).
    pub fresh: bool,
    /// Where it is, and the frame restoring it returns to. Stored in a `Cell` so coalesced
    /// `on_placement` updates do not bump `Tracked<Window>` during window drags.
    pub placement: std::cell::Cell<placement::Placement>,
    /// Last saved frame and debounced pending save driven by `App::on_placement`.
    placement_save: std::cell::Cell<PlacementSave>,
    /// What its taskbar button shows.
    pub taskbar: taskbar::Taskbar,
    /// The tab strip's rect in window points, where a tab dropped from another window lands.
    pub strip: Option<[f32; 4]>,
    /// A tab being dragged out of this window's strip into a window of its own.
    pub tear: tear::Tear,
    /// Tabs the window opened with (a torn-out tab), and their drafts.
    pub seed: Option<open::Seed>,
    /// How it starts its life: open, or a torn-out tab's window following the pointer.
    pub life: life::Life,
    /// The last window, hidden by Close Window on macOS while the app keeps running.
    pub hidden: bool,
    /// Its display scale before or outside `view` (from the opening display, `placement`, or web).
    pub scale: f32,
    /// It holds the keyboard (`on_focus`): only then does it report what's seen as viewed.
    pub focused: bool,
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

/// The profile's first saved window (a new one when none was saved), so a headless harness run
/// that writes (`--harness-writes`) reads and writes the rows the app's first window keeps
/// (`opencode.window.<id>.dat`): its tabs, page and drafts.
pub fn first_saved() -> Window {
    let (mut ids, fresh) = store::launch_ids();
    Window::new(ids.swap_remove(0), fresh)
}

/// An open window: its handles, where its strip is, and its life.
struct Open {
    id: String,
    handle: WindowHandle,
    app: AppHandle<App>,
    strip: Option<[f32; 4]>,
    life: life::Life,
    /// When it last came to the front (`FOCUSES`): of windows under one point, the latest is on top.
    focused: u64,
    /// Whether this window currently holds OS focus (`on_focus`).
    #[cfg(target_os = "linux")]
    has_focus: bool,
    /// False between `register` and this window's first `sync_shown` (`servers::runtime::leave`):
    /// while unreported, another window's `App::rest` treats this window as showing everything so
    /// shared transcripts and user-message metadata are never evicted in the startup gap.
    reported: bool,
    /// Stamp of `(tabs, route)` when `shown` was last refreshed.
    shown_stamp: u64,
    /// Every `(server, session_id)` this window holds in its tabs or active route, so another
    /// window resting (`App::rest`) never evicts a session still open here.
    shown: Vec<(opencode_kit::servers::ServerKey, String)>,
    /// Weak handles to every `Pages` prefetch cache in this window (active and parked servers)
    /// so another window's `App::rest` never prunes user-message metadata for pages cached here.
    pages: Vec<crate::session_pages::CacheRef>,
}

thread_local! {
    /// Every open window, in the order they opened (the UI thread's, which all windows share),
    /// and a window kept at its close while the app ends.
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    /// Counts windows coming to the front.
    static FOCUSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static QUIT: RefCell<QuitSave> = const { RefCell::new(QuitSave::Idle) };
}

/// The quit's save: Rune runs `on_quit` in every open window, one after another; each queues
/// what it keeps, and the last lands all of it in one transaction (a Windows session may end
/// the process once the hooks returned).
#[derive(Debug, Default, PartialEq, Eq)]
enum QuitSave {
    #[default]
    Idle,
    /// The windows whose `on_quit` hasn't run yet.
    Saving { left: Vec<String> },
}

enum QuitEvent {
    /// Window `id`'s `on_quit` queued its rows; `open` are the windows open now.
    Saved { id: String, open: Vec<String> },
}

#[derive(Debug, PartialEq, Eq)]
enum QuitEffect {
    None,
    /// Every window queued: land it all.
    Flush,
}

impl QuitSave {
    fn step(self, event: QuitEvent) -> (QuitSave, QuitEffect) {
        let QuitEvent::Saved { id, open } = event;
        let left: Vec<String> = match self {
            QuitSave::Idle => open.into_iter().filter(|w| *w != id).collect(),
            QuitSave::Saving { left } => left.into_iter().filter(|w| *w != id && open.contains(w)).collect(),
        };
        if left.is_empty() {
            return (QuitSave::Idle, QuitEffect::Flush);
        }
        (QuitSave::Saving { left }, QuitEffect::None)
    }
}

/// Window `id` queued what it keeps for the quit; the last window to do so lands every window's
/// rows in one transaction and waits for it.
pub fn quit_saved(id: &str) {
    let open = OPEN.with(|o| o.borrow().iter().map(|w| w.id.clone()).collect());
    let effect = QUIT.with(|q| {
        let state = std::mem::take(&mut *q.borrow_mut());
        let (next, effect) = state.step(QuitEvent::Saved { id: id.to_owned(), open });
        *q.borrow_mut() = next;
        effect
    });
    if effect == QuitEffect::Flush {
        crate::storage::flush(opencode_storage::FlushReason::Quit, true);
    }
}

/// Window `id` is on screen: other windows can reach it from now on.
pub fn register(id: &str, handle: WindowHandle, app: AppHandle<App>, life: life::Life) {
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        o.retain(|w| w.id != id);
        o.push(Open {
            id: id.to_owned(),
            handle,
            app,
            strip: None,
            life,
            focused: 0,
            #[cfg(target_os = "linux")]
            has_focus: false,
            reported: false,
            shown_stamp: 0,
            shown: Vec::new(),
            pages: Vec::new(),
        });
    });
    focused(id);
}

/// Records the `(server, session_id)` entries this window holds in its open tabs and active route
/// (plus its `Pages` prefetch cache handle), so another window's `App::rest` never evicts sessions
/// or user-message metadata still live here.
pub fn sync_shown(s: &App) {
    if s.window.id.is_empty() {
        return;
    }
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    rune::Tracked::version(&s.tabs).hash(&mut h);
    rune::Tracked::version(&s.route).hash(&mut h);
    let stamp = h.finish().max(1);
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let Some(w) = o.iter_mut().find(|w| w.id == s.window.id) else { return };
        w.reported = true;
        if !crate::servers::runtime::same_cache_refs(s, &w.pages) {
            w.pages = crate::servers::runtime::all_cache_refs(s);
        }
        if w.shown_stamp == stamp {
            return;
        }
        w.shown_stamp = stamp;
        w.shown.clear();
        for t in s.tabs.iter().filter(|t| !t.is_draft()) {
            w.shown.push((t.server.clone(), t.id.clone()));
        }
        if let crate::Route::Session { server, id } = &*s.route
            && !w.shown.iter().any(|(srv, sid)| srv == server && sid == id)
        {
            w.shown.push((server.clone(), id.clone()));
        }
    });
}

/// True when any other open window was registered but has not yet completed its first turn and
/// reported its shown tabs/route.
pub fn any_other_window_unreported(exclude_id: &str) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.id != exclude_id && !w.reported))
}

/// Every session id open in a tab or active route of any OTHER open window on `server`.
pub fn other_windows_shown(exclude_id: &str, server: &opencode_kit::servers::ServerKey) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id)
            .flat_map(|w| w.shown.iter().filter(|(srv, _)| srv == server).map(|(_, sid)| sid.clone()))
            .collect()
    })
}

/// Every session id open in a tab or active route of any OTHER live window, across all servers.
pub(crate) fn other_windows_all_shown(exclude_id: &str) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .flat_map(|w| w.shown.iter().map(|(_, sid)| sid.clone()))
            .collect()
    })
}

/// Whether any OTHER live window besides `exclude_id` is currently open.
pub(crate) fn any_other_live_window(exclude_id: &str) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.id != exclude_id && w.life != life::Life::Kept))
}

/// User message ids held by every OTHER open window's per-window `Pages` prefetch cache.
pub fn other_windows_cached_user_messages(exclude_id: &str) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id)
            .flat_map(|w| w.pages.iter())
            .flat_map(crate::session_pages::CacheRef::user_message_ids)
            .collect()
    })
}

/// Window `id` came to the front.
pub fn focused(id: &str) {
    let n = FOCUSES.with(|f| {
        f.set(f.get() + 1);
        f.get()
    });
    OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| w.focused = n));
}

/// Records whether window `id` currently holds OS focus (`on_focus`).
pub fn set_focused(id: &str, has_focus: bool) {
    if has_focus {
        focused(id);
    }
    #[cfg(target_os = "linux")]
    OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| w.has_focus = has_focus));
}

/// Whether any live window of this process currently holds OS focus (from `on_focus`).
#[cfg(target_os = "linux")]
pub fn any_focused() -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.life != life::Life::Kept && w.has_focus))
}

/// Whether any window of the app currently holds OS focus.
///
/// On macOS and Windows, `rune_notify::app_focused()` asks the OS directly. On Linux,
/// `rune_notify::app_focused()` always returns `false` because Wayland has no process-wide
/// foreground query, so we read the focus state tracked from each window's `on_focus` events.
pub(crate) fn app_focused(s: &App) -> bool {
    #[cfg(target_os = "linux")]
    {
        (!s.window.hidden && s.window.focused) || any_focused()
    }
    #[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
    {
        let _ = s;
        rune_notify::app_focused()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
}

/// Steps window `id`'s life (`life::Life`); the list saved for the next launch follows.
/// Returns what the window does itself (keeping its frame).
pub fn life(id: &str, event: life::LifeEvent) -> life::LifeEffect {
    let effect = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let w = o.iter_mut().find(|w| w.id == id)?;
        let (next, effect) = w.life.step(event);
        w.life = next;
        o.retain(|w| w.life != life::Life::Closed);
        Some(effect)
    }).unwrap_or(life::LifeEffect::None);
    match effect {
        life::LifeEffect::SaveIds => store::save_ids(&saved_ids()),
        life::LifeEffect::Forget => {
            store::save_ids(&saved_ids());
            store::forget(id);
        }
        life::LifeEffect::None | life::LifeEffect::Keep => {}
    }
    effect
}

/// The windows that open again next launch, in the order they opened: the open ones, and one
/// kept at its close (`Life::Kept`: the last window's close button or Alt+F4, which the app's
/// quit follows).
fn saved_ids() -> Vec<String> {
    OPEN.with(|o| o.borrow().iter().filter(|w| w.life.listed()).map(|w| w.id.clone()).collect())
}

/// Number of currently open main host windows (`App:HostWindowCount`).
pub fn host_window_count() -> usize {
    OPEN.with(|o| o.borrow().iter().filter(|w| w.life.saved()).count())
}

/// Wakes every currently open host window so process-wide plugin updates (dock badge,
/// `App.HostWindowClosed`, `Workspace.Removed`) apply promptly.
pub fn wake_all_windows() {
    let apps: Vec<AppHandle<App>> = OPEN.with(|o| o.borrow().iter().map(|w| w.app.clone()).collect());
    for app in apps {
        app.wake();
    }
}

/// Syncs `settings.scheme` and the native window color scheme across every other open window.
pub fn sync_color_scheme(exclude_id: &str, scheme: crate::settings::Scheme) {
    let color_scheme = scheme.color_scheme();
    let others: Vec<AppHandle<App>> = OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .map(|w| w.app.clone())
            .collect()
    });
    for app in others {
        app.update_if(move |s, tx| {
            if s.settings.scheme == scheme {
                return false;
            }
            s.settings.scheme = scheme;
            tx.set_color_scheme(color_scheme);
            tx.instant();
            true
        });
    }
}

/// Syncs `settings.keep_service_running` across every other open host window so quitting from
/// another window cannot overwrite the process-wide quit policy with a stale value.
pub fn sync_keep_service_running(exclude_id: &str, enabled: bool) {
    let others: Vec<AppHandle<App>> = OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .map(|w| w.app.clone())
            .collect()
    });
    for app in others {
        app.update_if(move |s, _| {
            if s.settings.keep_service_running == enabled {
                return false;
            }
            s.settings.keep_service_running = enabled;
            true
        });
    }
}

/// Syncs persisted `Settings` across every other open window (`settings/model.tsx` `sync: true`,
/// `opencode#67759`): changes made in the popped-out Settings window or `settings_set` apply live.
pub fn sync_settings(exclude_id: &str, next: &crate::settings::Settings) {
    let others: Vec<AppHandle<App>> = OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .map(|w| w.app.clone())
            .collect()
    });
    for app in others {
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
    }
}

/// Syncs interface zoom set from Settings > Appearance across every other open window.
pub fn sync_zoom(exclude_id: &str, level: f32) {
    let others: Vec<AppHandle<App>> = OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .map(|w| w.app.clone())
            .collect()
    });
    for app in others {
        app.update_if(move |s, tx| {
            if (*s.zoom - level).abs() < f32::EPSILON {
                return false;
            }
            *s.zoom = level;
            s.gestures.zoom_pinch.leveled();
            tx.instant();
            true
        });
    }
}

/// Closes the popped-out Settings window when the last main window closes
/// (`packages/desktop/src/main/windows/index.ts`, `opencode#67759`).
fn close_settings_window() {
    let settings: Vec<AppHandle<App>> = OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.life.is_settings())
            .map(|w| w.app.clone())
            .collect()
    });
    for app in settings {
        app.close();
    }
}
/// Window `id`'s native handle, while it's open (a kept window has closed: its frame was saved
/// as it did).
pub fn handle(id: &str) -> Option<WindowHandle> {
    OPEN.with(|o| o.borrow().iter().find(|w| w.id == id && w.life != life::Life::Kept).map(|w| w.handle.clone()))
}

/// Window `s`'s view scale (`device_scale`) before or outside `view`: its live OS window's
/// `scale_factor` (including a second monitor or after a monitor move), else the display it opened
/// on (Wayland, or before `on_created`), else `--scale` (headless).
pub fn view_scale(s: &App) -> f32 {
    let win = handle(&s.window.id)
        .and_then(|h| h.scale().map(|s| s as f32))
        .or_else(|| (s.window.scale > 0.0).then_some(s.window.scale))
        .or_else(|| crate::arg("--scale").and_then(|v| v.parse::<f32>().ok()))
        .filter(|&v| v > 0.0);
    match win {
        Some(w) => w * (*s.zoom).clamp(0.25, 4.0),
        None => session_view::scroller::device_scale(),
    }
}

/// A window's own reads and writes on `server`. The event stream is its server's, which every
/// window on it shares (`peer`).
pub fn connect(server: &opencode_kit::client::Server, wake: rune::Waker) -> (rune::task::Queue<Request>, rune::task::Queue<Write>, Receiver<Incoming>) {
    opencode_kit::client::connect_workers(server.clone(), wake)
}


impl App {
    /// Applies every live window side effect after `self.settings` changes from `prev`.
    pub(crate) fn apply_settings_diff(&mut self, prev: &crate::settings::Settings, tx: &mut rune::Tx) {
        tx.instant();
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
        let prev_fonts = crate::settings::families(prev);
        let next_fonts = crate::settings::families(&self.settings);
        if prev_fonts != next_fonts {
            tx.set_font_families(next_fonts.0, next_fonts.1);
        }
        let term_font_changed = (prev.terminal_font, prev.terminal_font_name.as_str())
            != (self.settings.terminal_font, self.settings.terminal_font_name.as_str());
        if term_font_changed {
            self.diag.knobs.set(&crate::terminal::TERM_FONT, self.settings.terminal_font as f32);
            crate::terminal::set_custom_font(&self.settings.terminal_font_name);
        }
        let fonts_changed = prev.ui_font != self.settings.ui_font
            || prev.ui_font_name != self.settings.ui_font_name
            || prev.code_font != self.settings.code_font
            || prev.code_font_name != self.settings.code_font_name
            || term_font_changed;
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

    /// Notes the strip's rect for drops from other windows: laid out in the view's points, kept
    /// in the window's (times the zoom), as other windows find it.
    pub(crate) fn strip_laid_out(&mut self, rect: [f32; 4]) {
        let rect = rect.map(|v| v * *self.zoom);
        self.window.strip = Some(rect);
        let id = rune::Tracked::untracked(&self.window).id.clone();
        OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| w.strip = Some(rect)));
    }

    fn run_placement_save(&self, event: PlacementSaveEvent, tx: Option<&mut rune::Tx>) {
        let win = rune::Tracked::untracked(&self.window);
        let mut state = win.placement_save.get();
        let effect = state.step(event);
        win.placement_save.set(state);
        match effect {
            PlacementSaveEffect::None => {}
            PlacementSaveEffect::WakeAt(due) => {
                if let Some(tx) = tx {
                    tx.wake_at_key(PLACEMENT_SAVE_WAKE_KEY, due);
                }
            }
            PlacementSaveEffect::CancelWake => {
                if let Some(tx) = tx {
                    tx.cancel_wake(PLACEMENT_SAVE_WAKE_KEY);
                }
            }
            PlacementSaveEffect::Save { frame, cancel_wake } => {
                if cancel_wake && let Some(tx) = tx {
                    tx.cancel_wake(PLACEMENT_SAVE_WAKE_KEY);
                }
                store::save_frame(&win.id, frame);
            }
        }
    }

    /// `rune::App::on_placement`: receives initial, coalesced, deduplicated native window
    /// placement (never called on Wayland, headless, or web). Updates browser minimization and
    /// plugin visibility immediately, and debounces frame persistence without forcing a redraw.
    pub(crate) fn on_window_placement(&mut self, p: rune::WindowPlacement, tx: &mut rune::Tx) -> bool {
        // On macOS, AppKit's `isMiniaturized` can stay true briefly into deminiaturize after
        // `on_visibility(true)` with no later event; keep raw `p` for `Placement::step` and
        // flush-on-minimize, and gate visibility sync on `!tx.window_visible()`.
        let effective_minimized = p.minimized && !tx.window_visible();
        if effective_minimized {
            crate::view::tab_preview::on_visibility(self, false, tx);
        }
        let (frame, vis_changed) = self.apply_placement(p, effective_minimized);
        if vis_changed && let Some(w) = &self.plugins.waker {
            w();
        }
        if !rune::Tracked::untracked(&self.window).id.is_empty() && self.persists() {
            if let Some(frame) = frame {
                self.run_placement_save(PlacementSaveEvent::Observed { frame, now: tx.clock() }, Some(tx));
            } else if p.minimized {
                // Persist any unsaved restored frame before the window rests minimized.
                self.run_placement_save(PlacementSaveEvent::Flush, Some(tx));
            }
        }
        false
    }

    /// Flushes any debounced placement frame on hide/occlusion or rest and cancels its wake.
    pub(crate) fn flush_pending_placement(&self, tx: &mut rune::Tx) {
        if rune::Tracked::untracked(&self.window).id.is_empty() || !self.persists() {
            return;
        }
        self.run_placement_save(PlacementSaveEvent::Flush, Some(tx));
    }

    /// `poll`: reconciles active tab tear-out, clears the drop-target strip in Inbox layout, and
    /// flushes a debounced frame once settled. Performs zero periodic OS `placement()` queries.
    pub(crate) fn poll_window(&mut self, now: f64, tx: &mut rune::Tx) {
        self.poll_tear();
        if rune::Tracked::untracked(&self.window).strip.is_some()
            && self.tab_layout() == crate::layout_state::TabLayout::Inbox
        {
            // The inbox has no strip to drop a tab on.
            self.window.strip = None;
            let id = rune::Tracked::untracked(&self.window).id.clone();
            OPEN.with(|o| o.borrow_mut().iter_mut().filter(|w| w.id == id).for_each(|w| w.strip = None));
        }
        if rune::Tracked::untracked(&self.window).id.is_empty() || !self.persists() {
            return;
        }
        self.run_placement_save(PlacementSaveEvent::Poll { now }, Some(tx));
    }

    fn apply_placement(&mut self, p: rune::WindowPlacement, minimized: bool) -> (Option<store::Frame>, bool) {
        self.set_browser_window_minimized(minimized);
        let vis_changed = crate::plugin_host::services::app_meta::step_visibility(
            self,
            crate::plugin_host::services::app_meta::VisibilityEvent::Minimized(minimized),
        );
        if vis_changed {
            crate::plugin_host::bump();
        }
        let win = rune::Tracked::untracked(&self.window);
        let cur = win.placement.get();
        let (next, frame) = cur.step(p);
        if cur != next {
            win.placement.set(next);
        }
        (frame, vis_changed)
    }

    /// Final synchronous placement sample used only on close and quit (including macOS Space-only
    /// moves, where `on_placement` does not re-fire). Returns `None` on Wayland or while minimized.
    fn window_frame(&mut self) -> Option<store::Frame> {
        let p = handle(&rune::Tracked::untracked(&self.window).id)?.placement()?;
        self.apply_placement(p, p.minimized).0
    }

    /// The window is closing. Unless it's the last one open or the app is quitting
    /// (`rune::quitting`: macOS Quit, the end of a Windows session), it's forgotten, files and
    /// all (Desktop's `registry.closed`); otherwise it opens again next launch where it was.
    pub(crate) fn window_closed(&mut self) {
        let id = rune::Tracked::untracked(&self.window).id.clone();
        if id.is_empty() {
            self.run_placement_save(PlacementSaveEvent::Close, None);
            return;
        }
        self.window.focused = false;
        set_focused(&id, false);
        let frame = self.window_frame();
        if !self.persists() {
            OPEN.with(|o| o.borrow_mut().retain(|w| w.id != id));
            crate::plugin_host::on_host_window_closed(host_window_count());
            self.run_placement_save(PlacementSaveEvent::Close, None);
            return;
        }
        let save_state = rune::Tracked::untracked(&self.window).placement_save.get();
        let latest = save_state.latest();
        let pending = save_state.pending();
        if rune::Tracked::untracked(&self.window).is_settings() {
            let _ = life(&id, life::LifeEvent::Closing { keep: true });
            life(&id, life::LifeEvent::Closed);
            if let Some(frame) = frame.or(latest) {
                store::save_frame(&id, frame);
            }
            self.run_placement_save(PlacementSaveEvent::Close, None);
            return;
        }
        let last = OPEN.with(|o| !o.borrow().iter().any(|w| w.id != id && w.life.saved()));
        // A window closed while others stay is kept, to open again (`reopen`).
        if !last && !rune::quitting() {
            // Where it was: as it closed, or (closed minimized) as it last settled.
            self.keep_closed_window(frame.or(latest));
        }
        let effect = life(&id, life::LifeEvent::Closing { keep: rune::quitting() || last });
        life(&id, life::LifeEvent::Closed);
        if last {
            close_settings_window();
        }
        crate::plugin_host::on_host_window_closed(host_window_count());
        if effect == life::LifeEffect::Keep
            && let Some(frame) = frame.or(pending)
        {
            store::save_frame(&id, frame);
        }
        self.run_placement_save(PlacementSaveEvent::Close, None);
    }

    /// The app starts to quit (`App::on_quit`, in every open window): the open windows' ids,
    /// this window's frame and everything it keeps go out now, so a quit, an update's restart or
    /// a Windows logoff opens every window again where it was.
    pub(crate) fn window_quitting(&mut self) {
        let id = rune::Tracked::untracked(&self.window).id.clone();
        if id.is_empty() || !self.persists() {
            return;
        }
        if !rune::Tracked::untracked(&self.window).is_settings() {
            store::save_ids(&saved_ids());
        }
        let pending = rune::Tracked::untracked(&self.window).placement_save.get().pending();
        if let Some(frame) = self.window_frame().or(pending) {
            self.run_placement_save(PlacementSaveEvent::RecordSaved(frame), None);
            store::save_frame(&id, frame);
        }
    }
}
