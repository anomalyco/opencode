//! Saves window placement and flushes open windows on close and quit.

/// Browsers run single-window without native OS placement, so quit flushes browser storage
/// directly and placement/multi-window hooks stay no-ops on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn quit_saved(_id: &str) {
    crate::storage::flush(opencode_storage::FlushReason::Quit, true);
}

#[cfg(target_arch = "wasm32")]
impl crate::App {
    /// `rune::App::on_placement` discards this callback on `wasm32`, so LTO drops it while
    /// keeping cross-target visibility hooks wired without desktop placement state.
    pub(crate) fn on_window_placement(&mut self, p: rune::WindowPlacement, tx: &mut rune::Tx) -> bool {
        let effective_minimized = p.minimized && !tx.window_visible();
        crate::incoming::on_minimized(self, effective_minimized, tx);
        if effective_minimized {
            crate::view::tab_preview::on_visibility(self, false, tx);
        }
        self.set_browser_window_minimized(effective_minimized);
        let _ = crate::plugin_host::services::app_meta::step_visibility(
            self,
            crate::plugin_host::services::app_meta::VisibilityEvent::Minimized(effective_minimized),
        );
        false
    }

    #[inline]
    pub(crate) fn flush_pending_placement(&self, tx: &mut rune::Tx) {
        super::persist_poll::flush_deferred(self, Some(tx));
    }

    #[inline]
    pub(crate) fn poll_window_sync(&mut self) {}

    #[inline]
    pub(crate) fn poll_placement_save(&self, _now: f64, _tx: &mut rune::Tx) {}

    #[inline]
    pub(crate) fn window_closed(&mut self) {
        self.window.focused = false;
        super::persist_poll::flush_deferred(self, None);
    }

    #[inline]
    pub(crate) fn window_quitting(&mut self) {
        super::persist_poll::flush_deferred(self, None);
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::RefCell;

    use super::super::placement::{PLACEMENT_SAVE_WAKE_KEY, PlacementSaveEffect, PlacementSaveEvent};
    use super::super::{OPEN, close_settings_window, close_torn, handle, host_window_count, is_torn, life, saved_ids, set_focused, store};
    use crate::App;

    thread_local! {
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
            let reason = if crate::updater::installs_on_quit() || crate::updater::handoff_quit() {
                opencode_storage::FlushReason::UpdateRestart
            } else {
                opencode_storage::FlushReason::Quit
            };
            crate::storage::flush(reason, true);
        }
    }

    impl App {
        fn persists_window(&self) -> bool {
            !rune::Tracked::untracked(&self.window).id.is_empty() && self.persists()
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
                    store::save_frame(&win.id, self.persistable_frame(frame));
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
            crate::incoming::on_minimized(self, effective_minimized, tx);
            if effective_minimized {
                crate::view::tab_preview::on_visibility(self, false, tx);
            }
            let (frame, vis_changed) = self.apply_placement(p, effective_minimized);
            if vis_changed && let Some(w) = &self.plugins.waker {
                w();
            }
            if self.persists_window() {
                if let Some(frame) = frame {
                    self.run_placement_save(PlacementSaveEvent::Observed { frame, now: tx.clock() }, Some(tx));
                } else if p.minimized {
                    // Persist any unsaved restored frame before the window rests minimized.
                    self.run_placement_save(PlacementSaveEvent::Flush, Some(tx));
                }
            }
            false
        }

        /// `rune::App::on_window_geometry`: receives native content size, scale, output presence,
        /// and maximized/full-screen state on Wayland, where `App::on_placement` never fires.
        /// Wired only when the active Linux backend is Wayland so X11 avoids per-turn server
        /// queries; never overwrites a `Placed` state.
        #[cfg(target_os = "linux")]
        pub(crate) fn on_window_geometry(&mut self, g: rune::WindowGeometry, tx: &mut rune::Tx) -> bool {
            let win = rune::Tracked::untracked(&self.window);
            let cur = win.placement.get();
            if matches!(cur, super::super::placement::Placement::Placed { .. }) {
                return false;
            }
            let display = g
                .has_output
                .then(|| {
                    let displays = super::super::open::DISPLAYS.lock().unwrap_or_else(|e| e.into_inner());
                    super::super::placement::display_bounds_for_scale(&displays, g.scale_factor)
                })
                .flatten();
            let (next, frame) = cur.step_geometry(g, display);
            if cur != next {
                win.placement.set(next);
            }
            if self.persists_window() {
                if let Some(frame) = frame.map(|f| self.persistable_frame(f)) {
                    self.run_placement_save(PlacementSaveEvent::Observed { frame, now: tx.clock() }, Some(tx));
                } else if !g.has_output {
                    // Persist any unsaved frame before the window leaves its last output (e.g. unmapped).
                    self.run_placement_save(PlacementSaveEvent::Flush, Some(tx));
                }
            }
            false
        }

        /// Flushes any debounced placement frame and deferred window persistence on hide/occlusion
        /// or rest and cancels their wakes.
        pub(crate) fn flush_pending_placement(&self, tx: &mut rune::Tx) {
            super::super::persist_poll::flush_deferred(self, Some(tx));
            if self.persists_window() {
                self.run_placement_save(PlacementSaveEvent::Flush, Some(tx));
            }
        }

        /// Synchronous per-frame reconciliation: cancels orphaned tab tear-out drags when active
        /// (zero storage or OS placement work).
        pub(crate) fn poll_window_sync(&mut self) {
            if !matches!(rune::Tracked::untracked(&self.window).tear, super::super::tear::Tear::Idle) {
                self.poll_tear();
            }
        }

        /// Flushes a debounced placement frame once settled. Performs zero periodic OS `placement()` queries.
        pub(crate) fn poll_placement_save(&self, now: f64, tx: &mut rune::Tx) {
            if self.persists_window() {
                self.run_placement_save(PlacementSaveEvent::Poll { now }, Some(tx));
            }
        }

        /// Clears `full_screen` when temporary video full screen currently owns the window's OS
        /// full-screen state so closing, quitting, or crashing while watching a side-panel video
        /// never persists a windowed app as full screen.
        fn persistable_frame(&self, mut frame: store::Frame) -> store::Frame {
            if self
                .kernel
                .slots
                .try_untracked(&crate::files::FILES)
                .is_some_and(crate::files::FilesPane::owns_window_full_screen)
            {
                frame.full_screen = false;
            }
            frame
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
            (frame.map(|f| self.persistable_frame(f)), vis_changed)
        }

        /// Final synchronous placement sample used only on close and quit (including macOS Space-only
        /// moves, where `on_placement` does not re-fire). Returns `None` on Wayland (where close/quit
        /// flushes any unsaved frame from `on_window_geometry`) or while minimized.
        fn window_frame(&mut self) -> Option<store::Frame> {
            let p = handle(&rune::Tracked::untracked(&self.window).id)?.placement()?;
            self.apply_placement(p, p.minimized).0
        }

        /// The window is closing. Unless it's the last one open or the app is quitting
        /// (`rune::quitting`: macOS Quit, the end of a Windows session), it's forgotten, files and
        /// all (Desktop's `registry.closed`); otherwise it opens again next launch where it was.
        pub(crate) fn window_closed(&mut self) {
            super::super::persist_poll::flush_deferred(self, None);
            let id = rune::Tracked::untracked(&self.window).id.clone();
            let was_opening = super::super::clear_opening(&id);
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
            let latest = save_state.latest().map(|f| self.persistable_frame(f));
            let pending = save_state.pending().map(|f| self.persistable_frame(f));
            if rune::Tracked::untracked(&self.window).is_settings() {
                life(&id, life::LifeEvent::Closing { keep: true });
                life(&id, life::LifeEvent::Closed);
                if let Some(frame) = frame.or(latest) {
                    store::save_frame(&id, frame);
                }
                self.run_placement_save(PlacementSaveEvent::Close, None);
                return;
            }
            // An unpromoted torn-tab preview window (`Life::Torn`) was never a standalone host
            // window: skip `keep_closed_window` (no bogus Undo toast / `rune.closedWindows` entry)
            // and `on_host_window_closed`, and unconditionally forget its rows so closing before
            // `on_created` never strands `opencode.window.<id>.dat` on disk.
            if is_torn(&id, rune::Tracked::untracked(&self.window).life) {
                close_torn(&id, was_opening);
                self.run_placement_save(PlacementSaveEvent::Close, None);
                return;
            }
            let last = !super::super::has_other_saved(&id);
            let keep = rune::quitting() || last;
            // A window closed while others stay is kept, to open again (`reopen`).
            if !keep {
                // Where it was: as it closed, or (closed minimized) as it last settled.
                self.keep_closed_window(frame.or(latest));
            }
            let registered = OPEN.with(|o| o.borrow().iter().any(|w| w.id == id));
            let effect = if registered {
                let effect = life(&id, life::LifeEvent::Closing { keep });
                life(&id, life::LifeEvent::Closed);
                effect
            } else {
                let was_pending_kept = super::super::step_pre_reg_id(&id, super::super::PreRegEvent::ClearPending)
                    == super::super::PreRegEffect::ClearedPendingKept;
                if was_opening || was_pending_kept {
                    if keep {
                        super::super::step_pre_reg_id(&id, super::super::PreRegEvent::Keep);
                        life::LifeEffect::Keep
                    } else {
                        store::save_ids(&saved_ids());
                        store::forget(&id);
                        life::LifeEffect::None
                    }
                } else {
                    life::LifeEffect::None
                }
            };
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
            super::super::persist_poll::flush_deferred(self, None);
            if !self.persists_window() {
                return;
            }
            let id = rune::Tracked::untracked(&self.window).id.clone();
            // Programmatic quit runs `on_quit` without `on_close`: forget any unpromoted torn
            // preview's rows and cancel placement persistence (while leaving `OPEN` intact so
            // `quit_saved` still completes the quit flush) so next-launch orphan recovery never
            // archives a ghost window.
            if !rune::Tracked::untracked(&self.window).is_settings()
                && is_torn(&id, rune::Tracked::untracked(&self.window).life)
            {
                store::forget(&id);
                self.run_placement_save(PlacementSaveEvent::Close, None);
                return;
            }
            if !rune::Tracked::untracked(&self.window).is_settings() {
                let mut ids = saved_ids();
                super::super::reopen::include_pending_for_quit(&mut ids);
                store::save_ids(&ids);
            }
            let pending = rune::Tracked::untracked(&self.window)
                .placement_save
                .get()
                .pending()
                .map(|f| self.persistable_frame(f));
            if let Some(frame) = self.window_frame().or(pending) {
                self.run_placement_save(PlacementSaveEvent::RecordSaved(frame), None);
                store::save_frame(&id, frame);
            }
        }

        /// Saves the restored window list (including any pending reopen) when `.on_quit` runs
        /// after `.on_close` already completed quit teardown for this window.
        pub(crate) fn save_quit_window_ids(&self) {
            if !self.persists_window() {
                return;
            }
            let win = rune::Tracked::untracked(&self.window);
            if win.is_settings() || is_torn(&win.id, win.life) {
                return;
            }
            let mut ids = saved_ids();
            super::super::reopen::include_pending_for_quit(&mut ids);
            store::save_ids(&ids);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::quit_saved;
