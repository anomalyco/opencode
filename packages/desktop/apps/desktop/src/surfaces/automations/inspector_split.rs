//! Lazy WebAssembly code-splitting boundary (`#[rune::split("automations_inspector")]`) for
//! `opencode-feature-automations`' selected-entry inspector (`detail`), delete confirmation modal
//! (`delete_dialog`), and server mutations (`source::mutate`).
//!
//! `opencode-feature-automations` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `inspector_bridge` compiles strictly under `target_arch = "wasm32"`. Unsplit `wasm32` builds
//! install both `InspectorCoreOps` and live hooks synchronously via [`install_eager`] before
//! Frame 0 (called from `split::init_eager`); split `wasm32` builds install `InspectorCoreOps`
//! synchronously from the already-loaded `automations` chunk (`automations_inspector_core_ops`),
//! wire [`setup_waker`] once `automations` initializes, and drive on-demand loads through
//! `HookSplitSpec` (`HookMode::Retryable`, `StaleToast::Once`), fetching the chunk only when an
//! entry is selected, the delete modal opens, or a mutation is queued.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    use opencode_feature_automations::inspector_bridge;

    inspector_bridge::install_core_ops(inspector_bridge::build_core_ops::<crate::App>());
    inspector_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{
    cancel_for_server, on_close, poll_if_requested, reset_if_needed, setup_waker,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::any::Any;
    use std::cell::{Cell, RefCell};

    use opencode_feature_automations::inspector_bridge::{self, LoadState};
    use opencode_kernel::Slot;
    use opencode_kit::async_task::try_block_on_ready;
    use opencode_kit::servers::ServerKey;
    use rune::tracked::Paused;
    use rune::{Tx, WakeKey, Waker};

    use super::super::edit_split::{
        automations_visible, finish_cancel_wake, reset_unsettled_driver, touch_automations,
    };
    use crate::App;
    use crate::surfaces::automations::adapter::AUTOMATIONS;
    use crate::surfaces::split::ActionOrigin;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"aut_ins0"`, LSB `0`, disjoint from all other split keys).
    const AUTOMATIONS_INSPECTOR_WAKE_KEY: WakeKey = WakeKey::new(0x6175_745f_696e_7330);
    const SURFACE_NAME: &str = "automation details";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static HAS_ORIGIN: Cell<bool> = const { Cell::new(false) };
        static ORIGIN: RefCell<Option<ActionOrigin>> = const { RefCell::new(None) };
    }

    #[allow(unused_braces)]
    mod core_loader {
        use opencode_feature_automations::inspector_bridge::{self, InspectorCoreOps};

        use crate::App;

        #[rune::split("automations", symbol = "automations_inspector_core_ops")]
        pub(super) async fn load_automations_inspector_core_ops() -> InspectorCoreOps {
            inspector_bridge::build_core_ops::<App>()
        }
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: AUTOMATIONS_INSPECTOR_WAKE_KEY,
        load: load_boxed,
        poll_fn: drive_poll,
        register_host: || {
            inspector_bridge::register_host(
                || SPEC.wake(),
                |host| reload_or_toast(host, SURFACE_NAME),
                cancel_delete_from_host,
                capture_origin_from_host,
            );
        },
        has_request: inspector_bridge::has_request,
        take_requests: inspector_bridge::take_requests,
        set_loading: || inspector_bridge::set_state(LoadState::Loading),
        set_failed: |stale| inspector_bridge::set_state(LoadState::Failed { stale }),
        on_close_discard: Some(inspector_bridge::reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                // Drop queued mutations on failure so a later Retry to view the inspector never
                // replays a stale Pause/Resume/Run/Delete unexpectedly.
                let had_mutate = inspector_bridge::clear_pending_mutate();
                if (changed || had_mutate) && inspector_bridge::has_demand() {
                    touch_automations(s, tx);
                }
            }),
            on_retry_pending: Some(|s, tx| {
                if inspector_bridge::has_demand() {
                    touch_automations(s, tx);
                }
            }),
        },
    };

    fn clear_origin() {
        if HAS_ORIGIN.replace(false) {
            ORIGIN.with(|cell| *cell.borrow_mut() = None);
        }
    }

    fn ensure_origin(s: &App) {
        if HAS_ORIGIN.get() {
            return;
        }
        let origin = {
            let _paused = Paused::new();
            ActionOrigin::capture(s)
        };
        ORIGIN.with(|cell| *cell.borrow_mut() = Some(origin));
        HAS_ORIGIN.set(true);
    }

    fn origin_matches_server(s: &App) -> bool {
        if !HAS_ORIGIN.get() {
            return true;
        }
        let origin = ORIGIN.with(|cell| cell.borrow().clone());
        match origin {
            Some(origin) => {
                let _paused = Paused::new();
                origin.matches_server(s)
            }
            None => true,
        }
    }

    fn capture_origin_from_host(host: &dyn Any) {
        if let Some(s) = host.downcast_ref::<App>() {
            ensure_origin(s);
        }
    }

    fn cancel_delete_from_host(host: &mut dyn Any, tx: &mut Tx) {
        if let Some(s) = host.downcast_mut::<App>() {
            reset_if_needed(s, Some(tx));
        }
    }

    fn install_core_when_loaded() -> bool {
        if inspector_bridge::has_core_ops() {
            return true;
        }
        if rune::split::is_chunk_loaded("automations")
            && let Some(Ok(ops)) =
                try_block_on_ready(core_loader::load_automations_inspector_core_ops())
        {
            inspector_bridge::install_core_ops(ops);
            return inspector_bridge::has_core_ops();
        }
        false
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        inspector_bridge::install_for::<App>();
        let origin_ok = origin_matches_server(s);
        clear_origin();
        if automations_visible(s)
            && origin_ok
            && s.kernel.slots.try_untracked(&AUTOMATIONS).is_some()
        {
            inspector_bridge::replay_pending_host(s, tx);
        } else {
            inspector_bridge::clear_pending_mutate();
        }
        touch_automations(s, tx);
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("automations_inspector")]
        pub(super) async fn load_automations_inspector_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_automations_inspector_module())
    }

    fn abort_pending(s: &mut App, tx: &mut Tx) {
        on_close(s, Some(tx));
        reset_unsettled_driver(s, &DRIVER, inspector_bridge::load_state());
        tx.cancel_wake(AUTOMATIONS_INSPECTOR_WAKE_KEY);
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if inspector_bridge::is_ready() {
            return false;
        }
        if inspector_bridge::take_driver_reset() {
            reset_unsettled_driver(s, &DRIVER, inspector_bridge::load_state());
            if !inspector_bridge::has_demand() {
                clear_origin();
            }
        }
        if !inspector_bridge::has_demand() || !automations_visible(s) {
            let had = inspector_bridge::has_demand();
            abort_pending(s, tx);
            return had;
        }
        if !origin_matches_server(s) {
            let had_mutate = inspector_bridge::clear_pending_mutate();
            clear_origin();
            if had_mutate && !inspector_bridge::has_demand() {
                abort_pending(s, tx);
                return true;
            }
        }
        ensure_origin(s);
        if !install_core_when_loaded() {
            return false;
        }
        SPEC.poll(s, tx)
    }

    /// Wires `InspectorCoreOps` (once `automations` is loaded) and the `App::deliverer()` waker.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        install_core_when_loaded();
        SPEC.setup_waker(s, waker);
    }

    /// Drives queued inspector loads and cancels unsettled loads once Automations is not visible.
    pub(in super::super) fn poll_if_requested(s: &mut App, tx: &mut Tx) -> bool {
        if !inspector_bridge::needs_poll() {
            return false;
        }
        if !automations_visible(s) {
            on_close(s, Some(tx));
            return true;
        }
        if inspector_bridge::has_request() || inspector_bridge::needs_reset() {
            return drive_poll(s, tx);
        }
        false
    }

    /// Disarms and resets an unsettled `HookSplitDriver` when demand drained (for example after
    /// dismissing the delete dialog with no selected inspector entry).
    pub(in super::super) fn reset_if_needed(s: &mut App, tx: Option<&mut Tx>) {
        if inspector_bridge::is_ready() || !inspector_bridge::take_driver_reset() {
            return;
        }
        if !inspector_bridge::has_demand() {
            clear_origin();
        }
        reset_unsettled_driver(s, &DRIVER, inspector_bridge::load_state());
        finish_cancel_wake(
            s,
            tx,
            AUTOMATIONS_INSPECTOR_WAKE_KEY,
            inspector_bridge::load_state,
            false,
            false,
        );
    }

    /// Cancels any buffered mutation or captured origin targeting `server` on removal/replacement.
    pub(in super::super) fn cancel_for_server(s: &mut App, server: &ServerKey) {
        if inspector_bridge::is_ready() {
            return;
        }
        let matched_mutate = inspector_bridge::cancel_mutate_for_server(|cur| {
            crate::servers::runtime::same_peer_key(cur, server)
        });
        let matched_origin = HAS_ORIGIN.get()
            && ORIGIN.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .is_some_and(|origin| origin.belongs_to_server(server))
            });
        if matched_origin {
            clear_origin();
        }
        if matched_mutate {
            reset_if_needed(s, None);
        }
    }

    /// Cancels pending inspector demand and resets an unsettled `HookSplitDriver` so the next open
    /// starts with a fresh 15 s `SplitSlot` deadline (preserving `Ready` and stale-build state).
    pub(in super::super) fn on_close(s: &mut App, tx: Option<&mut Tx>) {
        clear_origin();
        if inspector_bridge::is_ready() {
            return;
        }
        let had_pending = inspector_bridge::cancel_pending();
        let needs_reset = inspector_bridge::take_driver_reset();
        if needs_reset {
            reset_unsettled_driver(s, &DRIVER, inspector_bridge::load_state());
        }
        if had_pending || needs_reset {
            finish_cancel_wake(
                s,
                tx,
                AUTOMATIONS_INSPECTOR_WAKE_KEY,
                inspector_bridge::load_state,
                had_pending,
                false,
            );
        }
    }
}
