//! Saves window placement and flushes open windows on close and quit.

#![forbid(unsafe_code)]

/// Browsers run single-window without native OS placement, so quit flushes browser storage
/// directly and placement/multi-window hooks stay no-ops on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn quit_saved(_id: &str) {
    super::host::storage_flush(opencode_storage::FlushReason::Quit, true);
}

#[cfg(target_arch = "wasm32")]
pub fn on_window_placement(
    host: &mut dyn super::host::WindowsHost,
    p: rune::WindowPlacement,
    tx: &mut rune::Tx,
) -> bool {
    let effective_minimized = p.minimized && !tx.window_visible();
    host.on_minimized_changed(effective_minimized, tx);
    let _ = host.apply_minimized_visibility(effective_minimized);
    false
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn flush_pending_placement(host: &dyn super::host::WindowsHost, tx: &mut rune::Tx) {
    super::persist_poll_impl::flush_deferred(host, Some(tx));
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn window_closed(host: &mut dyn super::host::WindowsHost) {
    host.set_window_focus_flags(None, Some(false));
    super::persist_poll_impl::flush_deferred(host, None);
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn window_quitting(host: &mut dyn super::host::WindowsHost) {
    super::persist_poll_impl::flush_deferred(host, None);
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::RefCell;

    use super::super::host::{self, WindowsHost};
    use super::super::life;
    use super::super::persist_poll_impl;
    use super::super::placement::{PLACEMENT_SAVE_WAKE_KEY, PlacementSaveEffect, PlacementSaveEvent};
    use super::super::registry::{self, PreRegEffect, PreRegEvent};
    use super::super::reopen_impl;
    use super::super::store_impl::{self, Frame};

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
    /// rows in one transaction and waits for it, except on a non-session-ending update restart
    /// where `launch::quit_last` waits on `storage::close_with` after window teardown.
    pub fn quit_saved(id: &str) {
        let open = registry::open_ids();
        let effect = QUIT.with(|q| {
            let state = std::mem::take(&mut *q.borrow_mut());
            let (next, effect) = state.step(QuitEvent::Saved { id: id.to_owned(), open });
            *q.borrow_mut() = next;
            effect
        });
        if effect == QuitEffect::Flush {
            let reason = if host::is_update_restart_quit() {
                opencode_storage::FlushReason::UpdateRestart
            } else {
                opencode_storage::FlushReason::Quit
            };
            let wait = reason != opencode_storage::FlushReason::UpdateRestart || rune::session_ending();
            host::storage_flush(reason, wait);
        }
    }

    fn persists_window(host: &dyn WindowsHost) -> bool {
        !host.window_cells_untracked().id.is_empty() && host.persists()
    }

    fn persistable_frame(host: &dyn WindowsHost, mut frame: Frame) -> Frame {
        if host.owns_temporary_full_screen() {
            frame.full_screen = false;
        }
        frame
    }

    fn run_placement_save(host: &dyn WindowsHost, event: PlacementSaveEvent, tx: Option<&mut rune::Tx>) {
        let win = host.window_cells_untracked();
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
                store_impl::save_frame(win.id, persistable_frame(host, frame));
            }
        }
    }

    /// Receives initial, coalesced, deduplicated native window placement (never called on Wayland,
    /// headless, or web). Updates browser minimization and plugin visibility immediately, and
    /// debounces frame persistence without forcing a redraw.
    pub fn on_window_placement(host: &mut dyn WindowsHost, p: rune::WindowPlacement, tx: &mut rune::Tx) -> bool {
        // On macOS, AppKit's `isMiniaturized` can stay true briefly into deminiaturize after
        // `on_visibility(true)` with no later event; keep raw `p` for `Placement::step` and
        // flush-on-minimize, and gate visibility sync on `!tx.window_visible()`.
        let effective_minimized = p.minimized && !tx.window_visible();
        host.on_minimized_changed(effective_minimized, tx);
        let (frame, vis_changed) = apply_placement(host, p, effective_minimized);
        if vis_changed {
            host.wake_plugins();
        }
        if persists_window(host) {
            if let Some(frame) = frame {
                run_placement_save(host, PlacementSaveEvent::Observed { frame, now: tx.clock() }, Some(tx));
            } else if p.minimized {
                // Persist any unsaved restored frame before the window rests minimized.
                run_placement_save(host, PlacementSaveEvent::Flush, Some(tx));
            }
        }
        false
    }

    /// Receives native content size, scale, output presence, and maximized/full-screen state on
    /// Wayland, where `on_placement` never fires.
    #[cfg(target_os = "linux")]
    pub fn on_window_geometry(host: &dyn WindowsHost, g: rune::WindowGeometry, tx: &mut rune::Tx) -> bool {
        let win = host.window_cells_untracked();
        let cur = win.placement.get();
        if matches!(cur, super::super::placement::Placement::Placed { .. }) {
            return false;
        }
        let display = g.has_output.then(|| super::super::placement::encode_wayland_scale(g.scale_factor)).flatten();
        let (next, frame) = cur.step_geometry(g, display);
        if cur != next {
            win.placement.set(next);
        }
        if persists_window(host) {
            if let Some(frame) = frame.map(|f| persistable_frame(host, f)) {
                run_placement_save(host, PlacementSaveEvent::Observed { frame, now: tx.clock() }, Some(tx));
            } else if !g.has_output {
                // Persist any unsaved frame before the window leaves its last output (e.g. unmapped).
                run_placement_save(host, PlacementSaveEvent::Flush, Some(tx));
            }
        }
        false
    }

    /// Flushes any debounced placement frame and deferred window persistence on hide/occlusion
    /// or rest and cancels their wakes.
    pub fn flush_pending_placement(host: &dyn WindowsHost, tx: &mut rune::Tx) {
        persist_poll_impl::flush_deferred(host, Some(tx));
        if persists_window(host) {
            run_placement_save(host, PlacementSaveEvent::Flush, Some(tx));
        }
    }

    /// Flushes a debounced placement frame once settled. Performs zero periodic OS `placement()` queries.
    pub fn poll_placement_save(host: &dyn WindowsHost, now: f64, tx: &mut rune::Tx) {
        if persists_window(host) {
            run_placement_save(host, PlacementSaveEvent::Poll { now }, Some(tx));
        }
    }

    fn apply_placement(host: &mut dyn WindowsHost, p: rune::WindowPlacement, minimized: bool) -> (Option<Frame>, bool) {
        let vis_changed = host.apply_minimized_visibility(minimized);
        let frame = {
            let win = host.window_cells_untracked();
            let cur = win.placement.get();
            let (next, frame) = cur.step(p);
            if cur != next {
                win.placement.set(next);
            }
            frame
        };
        (frame.map(|f| persistable_frame(host, f)), vis_changed)
    }

    /// Final synchronous placement sample used only on close and quit (including macOS Space-only
    /// moves, where `on_placement` does not re-fire). Returns `None` on Wayland (where close/quit
    /// flushes any unsaved frame from `on_window_geometry`) or while minimized.
    fn window_frame(host: &mut dyn WindowsHost) -> Option<Frame> {
        let p = registry::open_handle(host.window_cells_untracked().id)?.placement()?;
        apply_placement(host, p, p.minimized).0
    }

    /// The window is closing. Unless it's the last one open or the app is quitting
    /// (`rune::quitting`: macOS Quit, the end of a Windows session), it's forgotten, files and
    /// all (Desktop's `registry.closed`); otherwise it opens again next launch where it was.
    pub fn window_closed(host: &mut dyn WindowsHost) {
        persist_poll_impl::flush_deferred(host, None);
        let id = host.window_cells_untracked().id.to_owned();
        let was_opening = registry::clear_opening(&id);
        if id.is_empty() {
            run_placement_save(host, PlacementSaveEvent::Close, None);
            return;
        }
        host.set_window_focus_flags(None, Some(false));
        registry::set_focused(&id, false);
        let frame = window_frame(host);
        if !host.persists() {
            registry::remove_open(&id);
            host::on_host_window_closed(registry::host_window_count());
            run_placement_save(host, PlacementSaveEvent::Close, None);
            return;
        }
        let (latest_raw, pending_raw, is_settings, local_life) = {
            let win = host.window_cells_untracked();
            let save_state = win.placement_save.get();
            (save_state.latest(), save_state.pending(), win.is_settings, win.life)
        };
        let latest = latest_raw.map(|f| persistable_frame(host, f));
        let pending = pending_raw.map(|f| persistable_frame(host, f));
        if is_settings {
            registry::life(&id, life::LifeEvent::Closing { keep: true });
            registry::life(&id, life::LifeEvent::Closed);
            if let Some(frame) = frame.or(latest) {
                store_impl::save_frame(&id, frame);
            }
            run_placement_save(host, PlacementSaveEvent::Close, None);
            return;
        }
        // An unpromoted torn-tab preview window (`Life::Torn`) was never a standalone host
        // window: skip `keep_closed_window` (no bogus Undo toast / `rune.closedWindows` entry)
        // and `on_host_window_closed`, and unconditionally forget its rows so closing before
        // `on_created` never strands `opencode.window.<id>.dat` on disk.
        if registry::is_torn(&id, local_life) {
            registry::close_torn(&id, was_opening);
            run_placement_save(host, PlacementSaveEvent::Close, None);
            return;
        }
        let last = !registry::has_other_saved(&id);
        let keep = rune::quitting() || last;
        // A window closed while others stay is kept, to open again (`reopen`).
        if !keep {
            // Where it was: as it closed, or (closed minimized) as it last settled.
            reopen_impl::keep_closed_window(host, frame.or(latest));
        }
        let registered = registry::contains_open(&id);
        let effect = if registered {
            let effect = registry::life(&id, life::LifeEvent::Closing { keep });
            registry::life(&id, life::LifeEvent::Closed);
            effect
        } else {
            let was_pending_kept =
                registry::step_pre_reg_id(&id, PreRegEvent::ClearPending) == PreRegEffect::ClearedPendingKept;
            if was_opening || was_pending_kept {
                if keep {
                    registry::step_pre_reg_id(&id, PreRegEvent::Keep);
                    life::LifeEffect::Keep
                } else {
                    store_impl::save_ids(&registry::saved_ids());
                    store_impl::forget(&id);
                    life::LifeEffect::None
                }
            } else {
                life::LifeEffect::None
            }
        };
        if last {
            registry::close_settings_window();
        }
        host::on_host_window_closed(registry::host_window_count());
        if effect == life::LifeEffect::Keep
            && let Some(frame) = frame.or(pending)
        {
            store_impl::save_frame(&id, frame);
        }
        run_placement_save(host, PlacementSaveEvent::Close, None);
    }

    /// The app starts to quit (`on_quit`, in every open window): the open windows' ids, this
    /// window's frame and everything it keeps go out now, so a quit, an update's restart or a
    /// Windows logoff opens every window again where it was.
    pub fn window_quitting(host: &mut dyn WindowsHost) {
        persist_poll_impl::flush_deferred(host, None);
        if !persists_window(host) {
            return;
        }
        let (id, is_settings, local_life, pending_raw) = {
            let win = host.window_cells_untracked();
            (win.id.to_owned(), win.is_settings, win.life, win.placement_save.get().pending())
        };
        // Programmatic quit runs `on_quit` without `on_close`: forget any unpromoted torn
        // preview's rows and cancel placement persistence (while leaving `OPEN` intact so
        // `quit_saved` still completes the quit flush) so next-launch orphan recovery never
        // archives a ghost window.
        if !is_settings && registry::is_torn(&id, local_life) {
            store_impl::forget(&id);
            run_placement_save(host, PlacementSaveEvent::Close, None);
            return;
        }
        if !is_settings {
            let mut ids = registry::saved_ids();
            reopen_impl::include_pending_for_quit(&mut ids);
            store_impl::save_ids(&ids);
        }
        let pending = pending_raw.map(|f| persistable_frame(host, f));
        if let Some(frame) = window_frame(host).or(pending) {
            run_placement_save(host, PlacementSaveEvent::RecordSaved(frame), None);
            store_impl::save_frame(&id, frame);
        }
    }

    /// Saves the restored window list (including any pending reopen) when `.on_quit` runs
    /// after `.on_close` already completed quit teardown for this window.
    pub fn save_quit_window_ids(host: &dyn WindowsHost) {
        if !persists_window(host) {
            return;
        }
        let win = host.window_cells_untracked();
        if win.is_settings || registry::is_torn(win.id, win.life) {
            return;
        }
        let mut ids = registry::saved_ids();
        reopen_impl::include_pending_for_quit(&mut ids);
        store_impl::save_ids(&ids);
    }
}

#[cfg(target_os = "linux")]
pub use native::on_window_geometry;
#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::poll_placement_save;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    flush_pending_placement, on_window_placement, quit_saved, save_quit_window_ids, window_closed,
    window_quitting,
};
