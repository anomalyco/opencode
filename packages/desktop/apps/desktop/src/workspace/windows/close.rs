//! ⌘W and ⇧⌘W, as Safari and Chrome have them. ⌘W closes the tab in front; a window with no
//! tab to close (an empty one showing Home) closes instead, unless it's the app's only window,
//! where ⌘W does nothing. ⇧⌘W always closes the window. On macOS the last window hides rather
//! than closing, so the app keeps running and its Dock icon brings the window back (Rune's
//! reopen shows the window it hid last).

use rune::{Tx, WindowHandle};

#[cfg(not(target_arch = "wasm32"))]
use super::{OPEN, life};
use crate::App;

/// Window `id`'s native handle, while it's open (always `None` on single-window `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn handle(_id: &str) -> Option<WindowHandle> {
    None
}

/// Window `id`'s native handle, while it's open (a kept window has closed: its frame was saved
/// as it did).
#[cfg(not(target_arch = "wasm32"))]
pub fn handle(id: &str) -> Option<WindowHandle> {
    OPEN.with(|o| o.borrow().iter().find(|w| w.id == id && w.life != life::Life::Kept).map(|w| w.handle.clone()))
}

/// Window `id`'s `AppHandle<App>`, while it is open (excludes closed `Life::Kept` records).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn app_handle_of(id: &str) -> Option<rune::AppHandle<App>> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .find(|w| w.id == id && w.life != life::Life::Kept)
            .map(|w| w.app.clone())
    })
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
    if mac && !other_windows && !rune::quitting() { CloseWindow::Hide } else { CloseWindow::Close }
}

/// Closes every open saved/Settings window other than `exclude_id` and `keep_id`, clears deferred
/// `REST` launches, and requests close for pending `OPENING` (including promoted `PRE_REG`) windows.
#[cfg(not(target_arch = "wasm32"))]
fn close_other_windows(exclude_id: &str, keep_id: Option<&str>) {
    let others: Vec<_> = OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && Some(w.id.as_str()) != keep_id && (w.life.saved() || w.life.is_settings()))
            .map(|w| w.app.clone())
            .collect()
    });
    for app in others {
        app.close();
    }
    // Drain `REST` before reading `OPENING` so a `REST -> OPENING` handoff is never missed;
    // drop the `OPENING` lock before touching `PRE_REG` or requesting close.
    let dropped_rest = super::open::take_rest();
    let opening: Vec<_> = super::OPENING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(id, _)| Some(id.as_str()) != keep_id)
        .cloned()
        .collect();
    for (id, handle) in opening {
        match handle {
            Some(h) if !h.is_closed() => h.close(),
            Some(_) => {}
            None => {
                super::step_pre_reg_id(&id, super::PreRegEvent::ClosePending);
            }
        }
    }
    if !dropped_rest.is_empty() && !rune::quitting() {
        let ids = super::saved_ids();
        if !ids.is_empty() {
            super::store::save_ids(&ids);
        } else if let Some(first) = dropped_rest.first() {
            super::store::save_ids(std::slice::from_ref(first));
        }
    }
}

impl App {
    /// Whether another window of the app is open (a torn-out tab's window still following the
    /// pointer doesn't count).
    pub(crate) fn other_windows(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let id = &rune::Tracked::untracked(&self.window).id;
            super::has_other_saved(id)
        }
    }

    /// Whether any other live window (main, popped-out Settings, torn, or closing) exists beside
    /// this one, sharing process-wide plugin `app_half` instances.
    pub(crate) fn any_other_live_window(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let id = &rune::Tracked::untracked(&self.window).id;
            OPEN.with(|o| {
                o.borrow().iter().any(|w| {
                    w.id != *id
                        && matches!(
                            w.life,
                            super::life::Life::Open
                                | super::life::Life::Torn
                                | super::life::Life::Settings
                                | super::life::Life::Closing
                        )
                })
            })
        }
    }

    /// ⌘W / Ctrl+W and File › Close Tab: closes the open side region's selected closable tab
    /// (or focused bottom dock tab) regardless of keyboard focus, falling through to closing the
    /// active session tab only when no closable panel tab is open.
    pub(crate) fn close_tab_key(&mut self, tx: &mut Tx) {
        // Popped-out Settings window: ⌘W closes the window (`shell.tsx` `settings.window.close`, `opencode#67759`).
        if self.window.is_settings() {
            tx.close_window();
            return;
        }
        if self.try_close_side_tab(tx) {
            return;
        }
        self.close_session_tab_key(tx);
    }

    /// ⌥⌘W / Ctrl+Alt+W (`Bind::TabCloseSession`): closes the active session tab directly.
    pub(crate) fn close_session_tab_key(&mut self, tx: &mut Tx) {
        if self.window.is_settings() {
            tx.close_window();
            return;
        }
        let has_tabs = self.tabs.iter().any(|t| !crate::tabs::strip_motion::closing(self, t));
        match close_key(self.current_tab(), has_tabs, self.other_windows()) {
            CloseKey::Tab(id) => self.close_tab_animated(&id, tx),
            CloseKey::Window => self.close_window(tx),
            CloseKey::Nothing => {}
        }
    }

    /// Native close and File > Close Window both pass through the last-window policy.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn defer_last_close(&mut self, tx: &mut Tx) -> bool {
        #[cfg(windows)]
        if self.settings.close_to_tray
            && rune::quit_reason().is_none()
            && let Some(app) = self.app_handle()
        {
            // Explorer can be unavailable. Leave a taskbar button if there's no way back via the tray.
            match super::tray::create(app.clone()) {
                Ok(icon) if icon.host_shown() == Some(true) => {
                    self.kernel.slots.insert(&super::tray::ICON, icon);
                    self.hide_window(app, tx);
                }
                _ => tx.minimize(),
            }
            return true;
        }
        crate::background_notice::holds_quit(self, tx)
    }

    fn hide_window(&mut self, app: rune::AppHandle<App>, tx: &mut Tx) {
        self.window.hidden = true;
        self.window.focused = false;
        crate::incoming::on_hidden(self, true, Some(tx));
        if crate::plugin_host::services::app_meta::step_visibility(
            self,
            crate::plugin_host::services::app_meta::VisibilityEvent::Hidden(true),
        ) {
            crate::plugin_host::bump();
        }
        super::set_focused(&self.window.id, false);
        crate::plugin_host::aux_windows::hide_all(self);
        self.sync_visible_browser_tabs();
        app.hide();
    }

    /// Applies the last-window hide/defer policy for a main window given whether `others` remain.
    fn finish_main_close(&mut self, others: bool, tx: &mut Tx) {
        match close_window(others, cfg!(target_os = "macos")) {
            CloseWindow::Close => {
                #[cfg(not(target_arch = "wasm32"))]
                if !cfg!(target_os = "macos") && !others && self.defer_last_close(tx) {
                    return;
                }
                tx.close_window();
            }
            // A run without the window list (headless) has nothing to hide with.
            CloseWindow::Hide => match self.app_handle() {
                Some(app) => self.hide_window(app, tx),
                None => tx.close_window(),
            },
        }
    }

    /// ⇧⌘W and Close Window.
    pub(crate) fn close_window(&mut self, tx: &mut Tx) {
        if self.window.is_settings() {
            tx.close_window();
            return;
        }
        self.finish_main_close(self.other_windows(), tx);
    }

    /// ⌥⇧⌘W and File › Close All (AppKit's alternate of Close Window): every other window closes,
    /// and this one goes as Close Window takes the last (on macOS it hides; the app keeps running).
    pub(crate) fn close_all_windows(&mut self, tx: &mut Tx) {
        #[cfg(target_arch = "wasm32")]
        {
            tx.close_window();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let id = self.window.id.clone();
            if self.window.is_settings() {
                let lead = super::focused_main().filter(|(lead_id, _, _)| lead_id != &id);
                close_other_windows(&id, lead.as_ref().map(|(lead_id, _, _)| lead_id.as_str()));
                // Delegate to the lead main window's `close_all_windows` so it applies the
                // last-window hide/defer policy even while async sibling closes stay in `OPEN`.
                if let Some((_, _, lead_app)) = lead {
                    lead_app.update(|w, tx| w.close_all_windows(tx));
                }
                tx.close_window();
                return;
            }
            close_other_windows(&id, Some(id.as_str()));
            self.finish_main_close(false, tx);
        }
    }

    /// A menu item acts in this window: bring it back first if hidden.
    pub(crate) fn reveal(&mut self) -> bool {
        if !std::mem::take(&mut self.window.hidden) {
            return false;
        }
        if let Some(app) = self.app_handle() {
            app.open();
        }
        self.on_window_shown(None);
        true
    }

    pub(super) fn on_window_shown(&mut self, tx: Option<&mut Tx>) {
        #[cfg(windows)]
        self.kernel.slots.remove(&super::tray::ICON);
        if crate::plugin_host::services::app_meta::step_visibility(
            self,
            crate::plugin_host::services::app_meta::VisibilityEvent::Hidden(false),
        ) {
            crate::plugin_host::bump();
        }
        crate::plugin_host::aux_windows::show_all(self);
        crate::incoming::on_hidden(self, false, tx);
    }

    pub(crate) fn app_handle(&self) -> Option<rune::AppHandle<App>> {
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let id = &self.window.id;
            OPEN.with(|o| o.borrow().iter().find(|w| &w.id == id).map(|w| w.app.clone()))
        }
    }
}
