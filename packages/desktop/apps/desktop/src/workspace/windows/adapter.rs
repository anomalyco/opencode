//! Desktop host adapter implementing [`WindowsHost`] for [`App`], process-wide [`WindowsEnv`]
//! registration, desktop-only `AppHandle<App>` dispatch, kernel slot ownership
//! (`WINDOWS_PERSIST`), and thin `impl App` forwarding methods.

#![forbid(unsafe_code)]

mod pages;
#[cfg(not(target_arch = "wasm32"))]
mod taskbar;

use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;

use opencode_feature_windows::host::{
    self, WindowSnapshot, WindowsEnv, WindowsHost, WindowsStorage,
};
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_windows::host::{ClosedWindowArchive, WindowCells, WindowCommand};
use opencode_feature_windows::persist_poll_impl::{self, PersistDefer};
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_windows::reopen_impl;
use opencode_feature_windows::{close, persistence, registry, shown};
use opencode_kernel::Slot;
#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::{StorageOp, WindowFrame};
#[cfg(target_arch = "wasm32")]
use rune::{AppHandle, Tx};
#[cfg(not(target_arch = "wasm32"))]
use rune::{AppHandle, Tracked, Tx, Waker, WindowHandle};

#[cfg(not(target_arch = "wasm32"))]
use super::life::Life;
#[cfg(not(target_arch = "wasm32"))]
use super::tear::Tear;
use crate::App;

pub(crate) use pages::any_other_window_page_work_in_flight;
pub use pages::{sync_shown, visit_other_windows_cached_user_messages};

#[derive(Default)]
struct WindowsPersistSlot(Cell<PersistDefer>);

static WINDOWS_PERSIST: Slot<WindowsPersistSlot> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Desktop-only `AppHandle<App>` table kept synchronized with `registry::OPEN`.
    static OPEN_APPS: RefCell<Vec<(String, AppHandle<App>)>> = const { RefCell::new(Vec::new()) };
}

#[cfg(not(target_arch = "wasm32"))]
fn run_storage(op: StorageOp) {
    crate::storage::with_storage(op);
}

#[cfg(not(target_arch = "wasm32"))]
fn is_update_restart_quit() -> bool {
    crate::updater::installs_on_quit() || crate::updater::handoff_quit()
}

#[cfg(target_arch = "wasm32")]
fn web_initial_server_base() -> Option<String> {
    (crate::attended() && crate::arg("--fixture").is_none() && !crate::demo::requested())
        .then(|| crate::launch::initial_server().base.trim_end_matches('/').to_owned())
}

fn scale_arg() -> Option<f32> {
    crate::arg("--scale").and_then(|v| v.parse::<f32>().ok())
}

#[cfg(not(target_arch = "wasm32"))]
fn on_window_removed(id: &str) {
    OPEN_APPS.with(|a| a.borrow_mut().retain(|(k, _)| k != id));
    pages::remove_window(id);
    crate::servers::health::remove_window(id);
}

#[cfg(not(target_arch = "wasm32"))]
fn app_handle_any(id: &str) -> Option<AppHandle<App>> {
    OPEN_APPS.with(|a| a.borrow().iter().find(|(k, _)| k == id).map(|(_, app)| app.clone()))
}

#[cfg(not(target_arch = "wasm32"))]
fn dispatch_app(id: &str, cmd: WindowCommand) {
    let Some(app) = app_handle_any(id) else {
        return;
    };
    match cmd {
        WindowCommand::Close => app.close(),
        WindowCommand::Hide => app.hide(),
        WindowCommand::Open => app.open(),
        WindowCommand::PromoteTorn => {
            app.update_if(|s, _| {
                s.window.life = Life::Open;
                false
            });
        }
        WindowCommand::CloseAll => {
            app.update(|w, tx| w.close_all_windows(tx));
        }
        WindowCommand::OfferUndoReopen { id } => {
            app.update_if(move |s, _| {
                crate::undo::offer(
                    s,
                    opencode_i18n::t!("rune.undo.windowClosed"),
                    crate::undo::Undoable::Window { id },
                );
                true
            });
        }
    }
}

fn build_env() -> WindowsEnv {
    WindowsEnv {
        storage: WindowsStorage {
            window_ids: crate::storage::window_ids,
            save_window_ids: crate::storage::save_window_ids,
            boot_packet: crate::storage::boot_packet,
            set: crate::storage::set,
            #[cfg(target_arch = "wasm32")]
            set_json: crate::storage::set_json,
            set_json_owned: crate::storage::set_json_owned,
            delete: crate::storage::delete,
            text: crate::storage::text,
            #[cfg(target_arch = "wasm32")]
            text_fresh: crate::storage::text_fresh,
            #[cfg(target_arch = "wasm32")]
            in_memory: crate::storage::in_memory,
            window_rows: crate::storage::window_rows,
            #[cfg(not(target_arch = "wasm32"))]
            frame: crate::storage::frame,
            #[cfg(not(target_arch = "wasm32"))]
            set_frame: crate::storage::set_frame,
            #[cfg(not(target_arch = "wasm32"))]
            forget_window: crate::storage::forget_window,
            #[cfg(target_arch = "wasm32")]
            forget_web_window: crate::storage::forget_web_window,
            #[cfg(not(target_arch = "wasm32"))]
            with_storage: run_storage,
            flush: crate::storage::flush,
        },
        onboarding_init: crate::launch::onboarding::initialize_from_launch,
        snooze_row_key: crate::tabs::snooze::KEY,
        snooze_count_row: crate::tabs::snooze::count_row,
        #[cfg(not(target_arch = "wasm32"))]
        draft_days: crate::tabs::DRAFT_DAYS,
        #[cfg(not(target_arch = "wasm32"))]
        is_update_restart_quit,
        #[cfg(not(target_arch = "wasm32"))]
        on_host_window_closed: crate::plugin_host::on_host_window_closed,
        #[cfg(not(target_arch = "wasm32"))]
        on_window_removed,
        #[cfg(not(target_arch = "wasm32"))]
        dispatch_app,
        #[cfg(not(target_arch = "wasm32"))]
        rest_ids: super::open::rest_ids,
        #[cfg(not(target_arch = "wasm32"))]
        take_rest: super::open::take_rest,
        #[cfg(target_arch = "wasm32")]
        web_initial_server_base,
        harness_writes: crate::harness_writes,
        scale_arg,
    }
}

/// Ensures process-wide [`WindowsEnv`] callbacks are registered before entering movable helpers.
#[inline]
pub(super) fn ensure_env() {
    if !host::is_configured() {
        host::configure(build_env());
    }
}

/// Registers window `id` in both the desktop `AppHandle` side table and `registry::OPEN`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn register(id: &str, handle: WindowHandle, app: AppHandle<App>, life: Life) {
    ensure_env();
    OPEN_APPS.with(|a| {
        let mut a = a.borrow_mut();
        a.retain(|(k, _)| k != id);
        a.push((id.to_owned(), app));
    });
    pages::remove_window(id);
    registry::register(id, handle, life);
}

/// Window `id`'s `AppHandle<App>`, while it is open (excludes closed `Life::Kept` records).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn app_handle_of(id: &str) -> Option<AppHandle<App>> {
    registry::is_live_open(id).then(|| app_handle_any(id)).flatten()
}

/// Wakes every currently open host window so process-wide plugin updates apply promptly.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn wake_all_windows() {}

/// Wakes every currently open host window so process-wide plugin updates apply promptly.
#[cfg(not(target_arch = "wasm32"))]
pub fn wake_all_windows() {
    let apps: Vec<AppHandle<App>> = OPEN_APPS.with(|a| a.borrow().iter().map(|(_, app)| app.clone()).collect());
    for app in apps {
        app.wake();
    }
}

/// Runs `f` on every currently open live window other than `exclude_id`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn for_each_other_live_window(_exclude_id: &str, _f: impl FnMut(AppHandle<App>)) {}

/// Runs `f` on every currently open live window other than `exclude_id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn for_each_other_live_window(exclude_id: &str, mut f: impl FnMut(AppHandle<App>)) {
    let ids = registry::other_live_window_ids(exclude_id);
    let apps: Vec<AppHandle<App>> = OPEN_APPS.with(|a| {
        let a = a.borrow();
        ids.iter()
            .filter_map(|id| a.iter().find(|(k, _)| k == id).map(|(_, app)| app.clone()))
            .collect()
    });
    for app in apps {
        f(app);
    }
}

/// Handle and `AppHandle` of the live singleton popped-out Settings window, if open.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn settings_window() -> Option<(WindowHandle, AppHandle<App>)> {
    let handle = registry::settings_window_handle()?;
    let app = app_handle_any(registry::SETTINGS_WINDOW_ID)?;
    Some((handle, app))
}

/// Snapshot of live saved windows (excluding `skip`) paired with their `AppHandle<App>` for tab tear-out.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn saved_window_targets(
    skip: &[&str],
) -> Vec<(String, WindowHandle, AppHandle<App>, Option<[f32; 4]>, u64)> {
    let entries = registry::saved_window_entries(skip);
    OPEN_APPS.with(|a| {
        let a = a.borrow();
        entries
            .into_iter()
            .filter_map(|e| {
                let app = a.iter().find(|(k, _)| *k == e.id).map(|(_, app)| app.clone())?;
                Some((e.id, e.handle, app, e.strip, e.focused))
            })
            .collect()
    })
}

/// The most recently focused open main window (`Life::Open`): its id, native handle, and app handle.
#[cfg(not(target_arch = "wasm32"))]
pub fn focused_main() -> Option<(String, WindowHandle, AppHandle<App>)> {
    let (id, handle) = registry::focused_main()?;
    let app = app_handle_any(&id)?;
    Some((id, handle, app))
}

/// Any live window's `AppHandle<App>` (preferring the focused main window), used for
/// process-wide quit consent requests such as update restarts.
#[cfg(not(target_arch = "wasm32"))]
pub fn any_app_handle() -> Option<AppHandle<App>> {
    let id = registry::any_live_window_id()?;
    app_handle_any(&id)
}

pub(crate) fn any_window_settings_open(s: &App) -> bool {
    shown::any_window_settings_open(s)
}

pub(crate) fn app_focused(s: &App) -> bool {
    registry::app_focused(s)
}

pub fn view_scale(s: &App) -> f32 {
    ensure_env();
    registry::view_scale(s)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn reopen(s: &App, id: &str) {
    ensure_env();
    reopen_impl::reopen(s, id);
}

impl WindowsHost for App {
    fn window_snapshot(&self) -> WindowSnapshot<'_> {
        let win = &*self.window;
        WindowSnapshot {
            id: &win.id,
            is_settings: win.is_settings(),
            #[cfg(target_os = "linux")]
            hidden: win.hidden,
            #[cfg(target_os = "linux")]
            focused: win.focused,
            scale: win.scale,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn window_cells_untracked(&self) -> WindowCells<'_> {
        let win = Tracked::untracked(&self.window);
        WindowCells {
            id: &win.id,
            is_settings: win.is_settings(),
            life: win.life,
            placement: &win.placement,
            placement_save: &win.placement_save,
        }
    }

    fn persists(&self) -> bool {
        App::persists(self)
    }

    fn effective_zoom(&self) -> f32 {
        App::effective_zoom(self)
    }

    fn settings_open(&self) -> bool {
        App::settings_open(self)
    }

    fn take_window_hidden(&mut self) -> bool {
        std::mem::take(&mut self.window.hidden)
    }

    fn set_window_focus_flags(&mut self, hidden: Option<bool>, focused: Option<bool>) {
        if let Some(hidden) = hidden {
            self.window.hidden = hidden;
        }
        if let Some(focused) = focused {
            self.window.focused = focused;
        }
    }

    fn try_close_side_tab(&mut self, tx: &mut Tx) -> bool {
        App::try_close_side_tab(self, tx)
    }

    fn try_close_session_page(&mut self, tx: &mut Tx) -> bool {
        if !self.session_list_surface() || !matches!(&*self.route, crate::Route::Session { .. }) {
            return false;
        }
        let crate::Route::Session { server, id } = (*self.route).clone() else { return false };
        let root = self.root_of(&id).to_owned();
        let activity = self.session(&root).map(|info| self.recent_page.time(info)).unwrap_or(*self.now_ms);
        let has_next = self.nav_current().is_some_and(|uid| {
            let (_, view) = crate::shell::navigation::cached_view(self);
            crate::shell::navigation::archive::next_after_removal(&view, &uid).is_some()
        });
        crate::shell::navigation::quick_hide(self, &server, &root, activity, tx);
        if !has_next {
            self.go_home(tx);
        }
        true
    }

    fn tab_close_state(&self) -> (Option<String>, bool) {
        if self.session_list_surface() {
            return (None, !matches!(&*self.route, crate::Route::Home));
        }
        let has_tabs = self.tabs.iter().any(|t| !crate::tabs::strip_motion::closing(self, t));
        (self.current_tab(), has_tabs)
    }

    fn close_tab_animated(&mut self, id: &str, tx: &mut Tx) {
        App::close_tab_animated(self, id, tx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn defer_last_close(&mut self, tx: &mut Tx) -> bool {
        App::defer_last_close(self, tx)
    }

    fn on_window_hidden_changed(&mut self, hidden: bool, tx: Option<&mut Tx>) {
        if hidden {
            crate::incoming::on_hidden(self, true, tx);
            if crate::plugin_host::services::app_meta::step_visibility(
                self,
                crate::plugin_host::services::app_meta::VisibilityEvent::Hidden(true),
            ) {
                crate::plugin_host::bump();
            }
            #[cfg(not(target_arch = "wasm32"))]
            registry::set_focused(&self.window.id, false);
            crate::plugin_host::aux_windows::hide_all(self);
            self.sync_visible_browser_tabs();
        } else {
            self.on_window_shown(tx);
        }
    }

    fn on_minimized_changed(&mut self, minimized: bool, tx: &mut Tx) {
        crate::incoming::on_minimized(self, minimized, tx);
        if minimized {
            crate::view::tab_preview::on_visibility(self, false, tx);
        }
    }

    fn apply_minimized_visibility(&mut self, minimized: bool) -> bool {
        self.set_browser_window_minimized(minimized);
        #[cfg(target_arch = "wasm32")]
        {
            let _ = crate::plugin_host::services::app_meta::step_visibility(
                self,
                crate::plugin_host::services::app_meta::VisibilityEvent::Minimized(minimized),
            );
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let vis_changed = crate::plugin_host::services::app_meta::step_visibility(
                self,
                crate::plugin_host::services::app_meta::VisibilityEvent::Minimized(minimized),
            );
            if vis_changed {
                crate::plugin_host::bump();
            }
            vis_changed
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wake_plugins(&self) {
        if let Some(w) = &self.plugins.waker {
            w();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn owns_temporary_full_screen(&self) -> bool {
        self.kernel
            .slots
            .try_untracked(&crate::files::FILES)
            .is_some_and(crate::files::FilesPane::owns_window_full_screen)
    }

    fn persist_defer_cell(&self) -> Option<&Cell<PersistDefer>> {
        self.kernel.slots.try_untracked(&WINDOWS_PERSIST).map(|slot| &slot.0)
    }

    fn persist_defer_cell_or_init(&mut self) -> &Cell<PersistDefer> {
        &self.kernel.slots.get_or_default_untracked(&WINDOWS_PERSIST).0
    }

    fn is_persist_frame_busy(&self) -> bool {
        crate::tick::can_throttle(self) && crate::tick::is_persist_frame_busy()
    }

    fn flush_host_persistence(&mut self) {
        if self.kernel.slots.untracked(&crate::prompt_history::PROMPTS).needs_hydrate() {
            self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).hydrate((*self.waker).clone());
        }
        crate::knobs::persist(self);
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_taskbar();
        crate::jump_list::poll(self);
        // A window with its own id saves its frame itself (`windows`), as AppKit's one autosave
        // name can't tell windows apart.
        #[cfg(not(target_arch = "wasm32"))]
        if !*self.kernel.slots.untracked(&crate::app::FRAMED) && Tracked::untracked(&self.window).id.is_empty() {
            *self.kernel.slots.get_mut(&crate::app::FRAMED) = rune_mac::remember_frame("OpenCodeRuneMain");
        }
    }

    fn persist_knobs(&self) {
        crate::knobs::persist(self);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn poll_window_sync(&mut self) {
        if !matches!(Tracked::untracked(&self.window).tear, Tear::Idle) {
            self.poll_tear();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn waker(&self) -> Option<Waker> {
        (*self.waker).clone()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn closed_window_archive(&self) -> Option<ClosedWindowArchive> {
        let id = self.window.id.clone();
        // Snoozed tabs count: a window holding only those still has tabs to come back.
        if id.is_empty() || (self.tabs.is_empty() && !crate::tabs::snooze::any(self)) {
            return None;
        }
        Some(ClosedWindowArchive {
            id,
            now_ms: *self.now_ms,
            tab_count: self.tabs.len(),
            drafts: self.draft_documents(),
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn open_reopened_window(&self, id: String, frame: Option<WindowFrame>) {
        let _ = super::open::open(self, super::Window::new(id, false), frame.and_then(super::open::refit), false);
    }
}

/// Scheduled `windows.persist` system body (`stage::PERSIST_FLUSH`, after `restore.persist`).
pub(crate) fn poll_persist(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    ensure_env();
    #[cfg(not(target_arch = "wasm32"))]
    super::tray::sync(s);
    persist_poll_impl::poll(s, now, tx)
}

impl App {
    /// Notes the strip's rect for drops from other windows: laid out in the view's points, kept
    /// in the window's (times the zoom), as other windows find it (no-op on single-window `wasm32`).
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(crate) fn strip_laid_out(&mut self, _rect: [f32; 4]) {}

    /// Notes the strip's rect for drops from other windows: laid out in the view's points, kept
    /// in the window's (times the zoom), as other windows find it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn strip_laid_out(&mut self, rect: [f32; 4]) {
        let zoom = self.effective_zoom();
        let strip = Some(rect.map(|v| v * zoom));
        self.window.strip = strip;
        let id = Tracked::untracked(&self.window).id.clone();
        registry::set_strip(&id, strip);
    }

    /// Whether another window of the app is open (a torn-out tab's window still following the
    /// pointer doesn't count).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn other_windows(&self) -> bool {
        close::other_windows(self)
    }

    /// Whether any other live window (main, popped-out Settings, torn, or closing) exists beside
    /// this one, sharing process-wide plugin `app_half` instances.
    pub(crate) fn any_other_live_window(&self) -> bool {
        close::any_other_live_window(self)
    }

    /// ⌘W / Ctrl+W and File › Close Tab.
    pub(crate) fn close_tab_key(&mut self, tx: &mut Tx) {
        ensure_env();
        close::close_tab_key(self, tx);
    }

    /// ⌥⌘W / Ctrl+Alt+W (`Bind::TabCloseSession`): closes the active session tab directly.
    pub(crate) fn close_session_tab_key(&mut self, tx: &mut Tx) {
        ensure_env();
        close::close_session_tab_key(self, tx);
    }

    /// Native close and File > Close Window both pass through the last-window policy.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn defer_last_close(&mut self, tx: &mut Tx) -> bool {
        if self.try_close_to_tray(tx) {
            return true;
        }
        #[cfg(not(target_os = "macos"))]
        {
            crate::background_notice::holds_quit(self, tx)
        }
        // On macOS closing the last window never quits the app: without close-to-tray the
        // window hides or closes through the existing Dock-backed behavior.
        #[cfg(target_os = "macos")]
        {
            false
        }
    }

    /// Hides the last window to the system tray when `close_to_tray` is enabled. Falls back to a
    /// minimize on Linux/Windows when no tray host can show the icon, and returns `false` on
    /// macOS so the normal hide/close path applies.
    #[cfg(not(target_arch = "wasm32"))]
    fn try_close_to_tray(&mut self, tx: &mut Tx) -> bool {
        if !self.settings.close_to_tray || rune::quit_reason().is_some() {
            return false;
        }
        let Some(app) = self.app_handle() else {
            return false;
        };
        let sessions = super::tray::snapshot(self);
        // Explorer or the desktop tray host can be unavailable. Leave a taskbar button if there
        // is no way back via the tray (Linux resolves its host asynchronously; a late
        // `HostChanged(false)` brings the window back).
        match super::tray::create(app, sessions) {
            Ok(icon) if icon.host_shown() != Some(false) => {
                self.kernel.slots.insert(&super::tray::ICON, icon);
                close::hide_window(self, tx);
                return true;
            }
            _ => {}
        }
        #[cfg(not(target_os = "macos"))]
        {
            tx.minimize();
            true
        }
        #[cfg(target_os = "macos")]
        {
            false
        }
    }

    /// ⇧⌘W and Close Window.
    pub(crate) fn close_window(&mut self, tx: &mut Tx) {
        ensure_env();
        close::close_window_for(self, tx);
    }

    /// ⌥⇧⌘W and File › Close All.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn close_all_windows(&mut self, tx: &mut Tx) {
        ensure_env();
        close::close_all_windows(self, tx);
    }

    /// Quits the app across all windows, bypassing `close_to_tray` while honoring the first-quit
    /// background-service notice.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn quit(&mut self, tx: &mut Tx) {
        if crate::background_notice::holds_quit(self, tx) {
            self.reveal();
        } else {
            tx.quit();
        }
    }

    /// A menu item acts in this window: bring it back first if hidden.
    pub(crate) fn reveal(&mut self) -> bool {
        ensure_env();
        close::reveal(self)
    }

    /// Reveals this window if hidden (including Dock/tray-hidden or externally hidden, such as
    /// Win32 `SW_HIDE`) and brings it to the front.
    pub(crate) fn activate_window(&mut self, token: Option<&str>) {
        let revealed = self.reveal();
        #[cfg(target_os = "linux")]
        {
            if let Some(handle) = close::handle(&self.window.id) {
                match token.filter(|t| !t.is_empty()) {
                    Some(token) => handle.activate(token),
                    None if !revealed => handle.open(),
                    None => {}
                }
            }
        }
        #[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
        {
            let _ = token;
            match close::handle(&self.window.id) {
                Some(handle) => {
                    // `reveal()` only opens a window marked `window.hidden` (Dock/tray-hidden);
                    // call `open()` otherwise so Rune's `Reveal::Open` also restores a window
                    // hidden externally (such as Win32 `SW_HIDE`).
                    if !revealed {
                        handle.open();
                    }
                    handle.focus();
                    // With one live window, `bring_to_front` targets it unambiguously and keeps
                    // `AttachThreadInput` / topmost recovery; multi-window needs a per-HWND helper.
                    #[cfg(target_os = "windows")]
                    if !revealed && !shown::any_other_live_window(&self.window.id) {
                        rune_notify::bring_to_front();
                    }
                }
                None if !revealed => rune_notify::bring_to_front(),
                None => {}
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (token, revealed);
            rune_notify::bring_to_front();
        }
    }

    pub(super) fn on_window_shown(&mut self, tx: Option<&mut Tx>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.kernel.slots.remove(&super::tray::ICON);
            super::tray::released();
        }
        if crate::plugin_host::services::app_meta::step_visibility(
            self,
            crate::plugin_host::services::app_meta::VisibilityEvent::Hidden(false),
        ) {
            crate::plugin_host::bump();
        }
        crate::plugin_host::aux_windows::show_all(self);
        crate::incoming::on_hidden(self, false, tx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn app_handle(&self) -> Option<AppHandle<App>> {
        app_handle_any(&self.window.id)
    }

    /// `rune::App::on_placement`.
    pub(crate) fn on_window_placement(&mut self, p: rune::WindowPlacement, tx: &mut Tx) -> bool {
        ensure_env();
        persistence::on_window_placement(self, p, tx)
    }

    /// `rune::App::on_window_geometry` (Wayland).
    #[cfg(target_os = "linux")]
    pub(crate) fn on_window_geometry(&mut self, g: rune::WindowGeometry, tx: &mut Tx) -> bool {
        ensure_env();
        persistence::on_window_geometry(self, g, tx)
    }

    /// Flushes any debounced placement frame and deferred window persistence on hide/occlusion or rest.
    pub(crate) fn flush_pending_placement(&self, tx: &mut Tx) {
        ensure_env();
        persistence::flush_pending_placement(self, tx);
    }

    /// Finalizes registry, reopen archiving, and frame persistence when the window closes.
    pub(crate) fn window_closed(&mut self) {
        ensure_env();
        persistence::window_closed(self);
    }

    /// Persists open window ids and frames when the app starts to quit.
    pub(crate) fn window_quitting(&mut self) {
        ensure_env();
        persistence::window_quitting(self);
    }

    /// Saves the restored window list when `.on_quit` runs after `.on_close` completed quit teardown.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn save_quit_window_ids(&self) {
        ensure_env();
        persistence::save_quit_window_ids(self);
    }
}
