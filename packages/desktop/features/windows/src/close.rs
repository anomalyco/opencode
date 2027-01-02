//! ⌘W and ⇧⌘W, as Safari and Chrome have them. ⌘W closes the tab in front; a window with no
//! tab to close (an empty one showing Home) closes instead, unless it's the app's only window,
//! where ⌘W does nothing. ⇧⌘W always closes the window. On macOS the last window hides rather
//! than closing, so the app keeps running and its Dock icon brings the window back (Rune's
//! reopen shows the window it hid last).

#![forbid(unsafe_code)]

use rune::{Tx, WindowHandle};

use super::host::WindowsHost;
#[cfg(not(target_arch = "wasm32"))]
use super::host::{self, WindowCommand};
#[cfg(not(target_arch = "wasm32"))]
use super::registry::{self, PreRegEvent};
#[cfg(target_arch = "wasm32")]
use super::registry;
#[cfg(not(target_arch = "wasm32"))]
use super::store_impl;

/// Window `id`'s native handle, while it's open (excludes closed `Life::Kept` records; always
/// `None` on single-window `wasm32`).
#[inline]
pub fn handle(id: &str) -> Option<WindowHandle> {
    registry::open_handle(id)
}

/// What ⌘W does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseKey {
    Tab(String),
    Window,
    Nothing,
}

/// What Close Window does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseWindow {
    Close,
    /// The last window on macOS: it goes from the screen, and the app keeps running.
    Hide,
}

/// ⌘W: the tab in front; else, in a window with no tabs while another window is open, the window.
pub fn close_key(current_tab: Option<String>, has_tabs: bool, other_windows: bool) -> CloseKey {
    match current_tab {
        Some(id) => CloseKey::Tab(id),
        None if !has_tabs && other_windows => CloseKey::Window,
        None => CloseKey::Nothing,
    }
}

/// ⇧⌘W: the window closes, except the last one on macOS, which hides.
pub fn close_window(other_windows: bool, mac: bool) -> CloseWindow {
    if mac && !other_windows && !rune::quitting() {
        CloseWindow::Hide
    } else {
        CloseWindow::Close
    }
}

/// Closes every open saved/Settings window other than `exclude_id` and `keep_id`, clears deferred
/// `REST` launches, and requests close for pending `OPENING` (including promoted `PRE_REG`) windows.
#[cfg(not(target_arch = "wasm32"))]
fn close_other_windows(exclude_id: &str, keep_id: Option<&str>) {
    for id in registry::other_saved_or_settings_ids(exclude_id, keep_id) {
        host::dispatch_app(&id, WindowCommand::Close);
    }
    // Drain `REST` before reading `OPENING` so a `REST -> OPENING` handoff is never missed;
    // drop the `OPENING` lock before touching `PRE_REG` or requesting close.
    let dropped_rest = host::take_rest();
    for (id, handle) in registry::opening_snapshot_except(keep_id) {
        match handle {
            Some(h) if !h.is_closed() => h.close(),
            Some(_) => {}
            None => {
                registry::step_pre_reg_id(&id, PreRegEvent::ClosePending);
            }
        }
    }
    if !dropped_rest.is_empty() && !rune::quitting() {
        let ids = registry::saved_ids();
        if !ids.is_empty() {
            store_impl::save_ids(&ids);
        } else if let Some(first) = dropped_rest.first() {
            store_impl::save_ids(std::slice::from_ref(first));
        }
    }
}

/// Whether another window of the app is open (a torn-out tab's window still following the
/// pointer doesn't count).
pub fn other_windows(host: &dyn WindowsHost) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = host;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        registry::has_other_saved(host.window_cells_untracked().id)
    }
}

/// Whether any other live window (main, popped-out Settings, torn, or closing) exists beside
/// this one, sharing process-wide plugin `app_half` instances.
pub fn any_other_live_window(host: &dyn WindowsHost) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = host;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        registry::other_live_exists(host.window_cells_untracked().id)
    }
}

/// ⌘W / Ctrl+W and File › Close Tab: closes the open side region's selected closable tab
/// (or focused bottom dock tab) regardless of keyboard focus, falling through to closing the
/// active session tab only when no closable panel tab is open.
pub fn close_tab_key(host: &mut dyn WindowsHost, tx: &mut Tx) {
    // Popped-out Settings window: ⌘W closes the window (`shell.tsx` `settings.window.close`, `opencode#67759`).
    if host.window_snapshot().is_settings {
        tx.close_window();
        return;
    }
    if host.try_close_side_tab(tx) {
        return;
    }
    close_session_tab_key(host, tx);
}

/// ⌥⌘W / Ctrl+Alt+W (`Bind::TabCloseSession`): closes the active session tab directly.
pub fn close_session_tab_key(host: &mut dyn WindowsHost, tx: &mut Tx) {
    if host.window_snapshot().is_settings {
        tx.close_window();
        return;
    }
    if host.try_close_session_page(tx) {
        return;
    }
    let (current_tab, has_tabs) = host.tab_close_state();
    match close_key(current_tab, has_tabs, other_windows(host)) {
        CloseKey::Tab(id) => host.close_tab_animated(&id, tx),
        CloseKey::Window => close_window_for(host, tx),
        CloseKey::Nothing => {}
    }
}

/// Marks this window hidden and unfocused, updates visibility hooks, and hides its OS window.
#[cfg(not(target_arch = "wasm32"))]
pub fn hide_window(host: &mut dyn WindowsHost, tx: &mut Tx) {
    host.set_window_focus_flags(Some(true), Some(false));
    host.on_window_hidden_changed(true, Some(tx));
    let id = host.window_snapshot().id.to_owned();
    host::dispatch_app(&id, WindowCommand::Hide);
}

/// Applies the last-window hide/defer policy for a main window given whether `others` remain.
/// Returns whether the window stays; the caller closes it otherwise.
#[cfg(not(target_arch = "wasm32"))]
fn keeps_main_window(host: &mut dyn WindowsHost, others: bool, tx: &mut Tx) -> bool {
    match close_window(others, cfg!(target_os = "macos")) {
        CloseWindow::Close => !cfg!(target_os = "macos") && !others && host.defer_last_close(tx),
        CloseWindow::Hide => {
            // A run without the window list (headless) has nothing to hide with.
            let listed = registry::contains_open(host.window_snapshot().id);
            if listed {
                hide_window(host, tx);
            }
            listed
        }
    }
}

/// The native close button: whether the window stays (hidden or deferred) instead of closing,
/// by the same policy as Close Window.
#[cfg(not(target_arch = "wasm32"))]
pub fn defers_native_close(host: &mut dyn WindowsHost, tx: &mut Tx) -> bool {
    if host.window_snapshot().is_settings {
        return false;
    }
    let others = other_windows(host);
    keeps_main_window(host, others, tx)
}

/// Closes a main window unless the last-window policy keeps it.
fn finish_main_close(host: &mut dyn WindowsHost, others: bool, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    let _ = (host, others);
    #[cfg(not(target_arch = "wasm32"))]
    if keeps_main_window(host, others, tx) {
        return;
    }
    tx.close_window();
}

/// ⇧⌘W and Close Window.
pub fn close_window_for(host: &mut dyn WindowsHost, tx: &mut Tx) {
    if host.window_snapshot().is_settings {
        tx.close_window();
        return;
    }
    let others = other_windows(host);
    finish_main_close(host, others, tx);
}

/// ⌥⇧⌘W and File › Close All (AppKit's alternate of Close Window): every other window closes,
/// and this one goes as Close Window takes the last (on macOS it hides; the app keeps running).
pub fn close_all_windows(host: &mut dyn WindowsHost, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = host;
        tx.close_window();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (id, is_settings) = {
            let snap = host.window_snapshot();
            (snap.id.to_owned(), snap.is_settings)
        };
        if is_settings {
            let lead = registry::focused_main().filter(|(lead_id, _)| lead_id != &id);
            close_other_windows(&id, lead.as_ref().map(|(lead_id, _)| lead_id.as_str()));
            // Delegate to the lead main window's `close_all_windows` so it applies the
            // last-window hide/defer policy even while async sibling closes stay in `OPEN`.
            if let Some((lead_id, _)) = lead {
                host::dispatch_app(&lead_id, WindowCommand::CloseAll);
            }
            tx.close_window();
            return;
        }
        close_other_windows(&id, Some(id.as_str()));
        finish_main_close(host, false, tx);
    }
}

/// A menu item acts in this window: bring it back first if hidden.
pub fn reveal(host: &mut dyn WindowsHost) -> bool {
    if !host.take_window_hidden() {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let id = host.window_snapshot().id.to_owned();
        host::dispatch_app(&id, WindowCommand::Open);
    }
    host.on_window_hidden_changed(false, None);
    true
}
