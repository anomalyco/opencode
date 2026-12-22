//! Lazy WebAssembly code-splitting boundary (`#[rune::split("terminal_surface", symbol = "terminal_overlays")]`) for
//! `opencode-feature-terminal-surface`'s find bar, context menus, paste/OSC 8 confirmation
//! modals, OSC 8 display sanitization (`browser_policy::osc8_display`), mobile narrow view and
//! extra-key touch bar, selection quote toolbar/origin, and link follow (inline tab rename stays
//! direct in `terminal_surface`).
//!
//! `opencode-feature-terminal-surface` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `split_bridge` compiles strictly under `target_arch = "wasm32"`. Unsplit `wasm32` builds
//! install both `TerminalCoreOps` and overlay hooks synchronously via [`install_eager`] before
//! Frame 0 (called from `split::init_eager`); split `wasm32` builds install `TerminalCoreOps`
//! inside `terminal_surface`'s `register_global_hooks` before wiring [`setup_waker`], wait until
//! `terminal_surface` is loaded, and drive the `terminal_overlays` entrypoint from
//! `terminal_surface` on demand through `HookSplitSpec` (`HookMode::Retryable`, `StaleToast::Once`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_feature_terminal_surface::split_bridge::install_core_for::<crate::App>();
    opencode_feature_terminal_surface::split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{
    cancel_ephemeral, cancel_for_server, cancel_on_escape, needs_poll, on_close_if_idle,
    poll_if_requested, setup_waker,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::any::Any;

    use opencode_feature_terminal_surface::split_bridge::{self, LoadState};
    use opencode_kernel::Slot;
    use opencode_kit::servers::ServerKey;
    use rune::{Tracked, Tx, WakeKey, Waker};

    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        reload_or_toast,
    };
    use crate::surfaces::terminal::TERMINAL;
    use crate::{App, Route};

    /// Unique even ASCII `WakeKey` (`b"trm_ovl0"`, LSB `0`, disjoint from all other split keys).
    const TERMINAL_OVERLAYS_WAKE_KEY: WakeKey = WakeKey::new(0x7472_6d5f_6f76_6c30);
    const SURFACE_NAME: &str = "terminal overlays";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: TERMINAL_OVERLAYS_WAKE_KEY,
        load: load_boxed,
        poll_fn: drive_poll,
        register_host: || {
            split_bridge::register_host(
                || SPEC.wake(),
                |host| reload_or_toast(host, SURFACE_NAME),
                cancel_from_host,
            );
        },
        has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests,
        set_loading: || split_bridge::set_state(LoadState::Loading),
        set_failed: |stale| split_bridge::set_state(LoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                split_bridge::clear_non_visual_pending();
                if changed && has_active_demand(s) {
                    touch_terminal(s, tx);
                }
            }),
            on_retry_pending: Some(|s, tx| {
                if has_active_demand(s) {
                    touch_terminal(s, tx);
                }
            }),
        },
    };

    fn touch_terminal(s: &App, tx: &mut Tx) {
        if s.kernel.slots.try_untracked(&TERMINAL).is_some() {
            s.kernel.slots.touch(&TERMINAL);
        }
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        tx.instant();
    }

    fn has_active_modal(s: &App) -> bool {
        s.kernel
            .slots
            .try_untracked(&TERMINAL)
            .is_some_and(|t| t.pending_paste.is_some() || t.pending_osc8.is_some())
    }

    fn narrow_terminal_shown(s: &App) -> bool {
        let narrow = &Tracked::untracked(&s.layout).narrow;
        if !narrow.is_narrow() {
            return false;
        }
        let sid = match Tracked::untracked(&s.route) {
            Route::Session { server, id }
                if crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)) =>
            {
                Some(id.as_str())
            }
            _ => None,
        };
        narrow.view.shown(sid).starts_with("terminal:")
    }

    fn has_active_demand(s: &App) -> bool {
        if split_bridge::has_pending_action() || has_active_modal(s) {
            return true;
        }
        if split_bridge::wants_narrow() && narrow_terminal_shown(s) {
            return true;
        }
        if split_bridge::wants_quote()
            && s.kernel.slots.try_untracked(&TERMINAL).is_some_and(|t| {
                t.workspaces
                    .values()
                    .any(|ws| ws.tabs.iter().any(|tab| tab.session.selected_text().is_some()))
            })
        {
            return true;
        }
        if split_bridge::wants_find()
            && s.kernel.slots.try_untracked(&TERMINAL).is_some_and(|t| {
                t.workspaces
                    .values()
                    .any(|ws| ws.tabs.iter().any(|tab| tab.find.is_some()))
            })
        {
            return true;
        }
        false
    }

    fn reset_unsettled_driver(s: &mut App) {
        if matches!(split_bridge::load_state(), LoadState::Ready | LoadState::Failed { stale: true }) {
            return;
        }
        if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER) {
            driver.disarm();
            *driver = HookSplitDriver::default();
        }
    }

    fn cancel_from_host(host: &mut dyn Any, tx: &mut Tx) {
        if let Some(s) = host.downcast_mut::<App>() {
            on_close_if_idle(s, Some(tx));
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        }
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_for::<App>();
        if s.kernel.slots.try_untracked(&TERMINAL).is_some() {
            let narrow_layout =
                Tracked::untracked(&s.layout).narrow.is_narrow() && s.fixture_run.stage.is_none();
            split_bridge::replay_pending_host(s, narrow_layout, tx);
        } else {
            let _had = split_bridge::clear_ephemeral();
        }
        touch_terminal(s, tx);
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("terminal_surface", symbol = "terminal_overlays")]
        pub(super) async fn load_terminal_overlays_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_terminal_overlays_module())
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        let synced = split_bridge::take_sync();
        if synced {
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        }
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
        if !has_active_demand(s) {
            let _had = split_bridge::clear_ephemeral();
            split_bridge::reset_unsettled_load();
            let _cleared = split_bridge::take_driver_reset();
            reset_unsettled_driver(s);
            tx.cancel_wake(TERMINAL_OVERLAYS_WAKE_KEY);
            return synced;
        }
        if !rune::split::is_chunk_loaded("terminal_surface") {
            return synced;
        }
        let changed = SPEC.poll(s, tx);
        if changed && !synced && !split_bridge::is_ready() {
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        }
        changed || synced
    }

    /// Wires the `App::deliverer()`-backed poll waker once `terminal_surface` finishes loading.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    /// Returns `true` only while an unloaded load/retry request or cancel sync is queued.
    #[inline]
    pub(in super::super) fn needs_poll() -> bool {
        !split_bridge::is_ready() && (split_bridge::has_request() || split_bridge::needs_sync())
    }

    /// Drives queued overlay load requests and resets unsettled loads once no demand remains.
    pub(in super::super) fn poll_if_requested(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        if split_bridge::has_request() || split_bridge::needs_sync() {
            return drive_poll(s, tx);
        }
        if matches!(split_bridge::load_state(), LoadState::Loading | LoadState::Failed { stale: false })
            && !has_active_demand(s)
        {
            on_close_if_idle(s, Some(tx));
            return true;
        }
        false
    }

    /// Resets any unsettled load when no modal or ephemeral overlay demand remains active.
    pub(in super::super) fn on_close_if_idle(s: &mut App, tx: Option<&mut Tx>) {
        if split_bridge::is_ready() || has_active_demand(s) {
            return;
        }
        split_bridge::reset_unsettled_load();
        reset_after_cancel(s, tx, false);
    }

    fn cancel_ephemeral_inner(s: &mut App, tx: Option<&mut Tx>) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        let had_action = split_bridge::clear_ephemeral();
        if !has_active_demand(s) {
            split_bridge::reset_unsettled_load();
        }
        reset_after_cancel(s, tx, had_action);
        had_action
    }

    /// Clears pending ephemeral overlay actions (leaving active Paste/OSC 8 confirmation modals
    /// untouched) when switching tabs, hiding the terminal panel, navigating away, or switching servers.
    pub(in super::super) fn cancel_ephemeral(s: &mut App, tx: Option<&mut Tx>) {
        let _had = cancel_ephemeral_inner(s, tx);
    }

    /// Cancels a pending ephemeral overlay action on Escape (preserving narrow/quote render
    /// demand), returning `true` when consumed.
    pub(in super::super) fn cancel_on_escape(s: &mut App) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        let had_action = split_bridge::clear_pending_only();
        if !has_active_demand(s) {
            split_bridge::reset_unsettled_load();
        }
        reset_after_cancel(s, None, had_action);
        had_action
    }

    /// Cancels pending ephemeral overlay actions tied to a removed or replaced server.
    pub(in super::super) fn cancel_for_server(s: &mut App, server: &ServerKey) {
        if split_bridge::is_ready() {
            return;
        }
        if crate::servers::runtime::same_peer_key(crate::servers::runtime::active(s), server) {
            cancel_ephemeral(s, None);
            return;
        }
        let live_base = s.live_server_ref().map_or("fixture", |srv| srv.base.as_str());
        let had = split_bridge::cancel_if_server_differs(live_base);
        if had && !has_active_demand(s) {
            split_bridge::reset_unsettled_load();
        }
        reset_after_cancel(s, None, had);
    }

    fn reset_after_cancel(s: &mut App, tx: Option<&mut Tx>, had_action: bool) {
        let needs_reset = split_bridge::take_driver_reset();
        if needs_reset {
            reset_unsettled_driver(s);
        }
        if had_action {
            if s.kernel.slots.try_untracked(&TERMINAL).is_some() {
                s.kernel.slots.touch(&TERMINAL);
            }
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        }
        if had_action || needs_reset {
            if let Some(tx) = tx {
                tx.cancel_wake(TERMINAL_OVERLAYS_WAKE_KEY);
                if had_action {
                    tx.instant();
                }
            } else {
                s.later(Box::new(move |_, tx| {
                    tx.cancel_wake(TERMINAL_OVERLAYS_WAKE_KEY);
                    if had_action {
                        tx.instant();
                    }
                }));
            }
        }
    }
}
