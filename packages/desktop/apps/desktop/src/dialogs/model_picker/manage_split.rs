//! Lazy WebAssembly code-splitting boundary (`#[rune::split("picker_manage")]`) for the Manage
//! models modal (`opencode_pickers::manage::layer` and `manage_ui`).
//!
//! `opencode-pickers` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `manage::split_bridge` compiles strictly under `target_arch = "wasm32"`. Unsplit `wasm32`
//! builds install both `ManageCoreOps` and the modal hooks synchronously via `install_eager` before
//! Frame 0; split `wasm32` builds install `ManageCoreOps` from a secondary `pickers_overlay` split
//! entrypoint once `pickers_overlay` is loaded (keeping `<App as PickerHost>` and
//! `pickers_overlay`-only helpers out of `shared.wasm`) and drive `picker_manage` through
//! `HookSplitSpec` (`HookMode::Retryable`, `StaleToast::Once`) with `0` new `App` fields.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_pickers::manage::split_bridge::install_core_for::<crate::App>();
    opencode_pickers::manage::split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{on_close, poll_if_pending, setup_waker};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::any::Any;
    use std::cell::{Cell, RefCell};

    use opencode_kernel::Slot;
    use opencode_kit::async_task::try_block_on_ready;
    use opencode_pickers::manage::split_bridge::{self, LoadState};
    use rune::tracked::Paused;
    use rune::{Tx, WakeKey, Waker};

    use super::super::split;
    use crate::App;
    use crate::settings::SETTINGS_SCREEN;
    use crate::surfaces::split::ActionOrigin;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"pkr_mng0"`, LSB `0`, disjoint from all other split keys).
    const PICKER_MANAGE_WAKE_KEY: WakeKey = WakeKey::new(0x706b_725f_6d6e_6730);
    const SURFACE_NAME: &str = "Manage models";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static HAS_ORIGIN: Cell<bool> = const { Cell::new(false) };
        static ORIGIN: RefCell<Option<ActionOrigin>> = const { RefCell::new(None) };
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: PICKER_MANAGE_WAKE_KEY,
        load: load_boxed,
        poll_fn: drive_poll,
        register_host: || {
            split_bridge::register_host(
                || SPEC.wake(),
                |host| reload_or_toast(host, SURFACE_NAME),
                cancel_from_host,
                host_visible,
                capture_origin,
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
                if changed && split_bridge::has_deferred() {
                    touch_and_invalidate(s, tx);
                }
            }),
            on_retry_pending: Some(|s, tx| {
                if split_bridge::has_deferred() {
                    touch_and_invalidate(s, tx);
                }
            }),
        },
    };

    fn touch_and_invalidate(s: &App, tx: &mut Tx) {
        if s.kernel.slots.try_untracked(&split::PICKERS_SPLIT).is_some() {
            s.kernel.slots.touch(&split::PICKERS_SPLIT);
        }
        tx.instant();
    }

    fn settings_open_untracked(s: &App) -> bool {
        s.kernel
            .slots
            .try_untracked(&SETTINGS_SCREEN)
            .is_some_and(|st| st.is_open())
    }

    fn manage_open_untracked(s: &App) -> bool {
        let _paused = Paused::new();
        s.composer_ext.pickers.open().is_none() && s.composer_ext.pickers.manage.is_some()
    }

    fn clear_origin() {
        if HAS_ORIGIN.get() {
            HAS_ORIGIN.set(false);
            ORIGIN.with(|c| *c.borrow_mut() = None);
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
        ORIGIN.with(|c| *c.borrow_mut() = Some(origin));
        HAS_ORIGIN.set(true);
    }

    fn origin_matches_foreground(s: &App) -> bool {
        if !HAS_ORIGIN.get() {
            return true;
        }
        let origin = ORIGIN.with(|c| c.borrow().clone());
        match origin {
            Some(origin) => {
                let _paused = Paused::new();
                origin.matches_foreground(s)
            }
            None => true,
        }
    }

    fn origin_still_valid(s: &App) -> bool {
        !settings_open_untracked(s)
            && (split_bridge::needs_origin_reset() || origin_matches_foreground(s))
    }

    fn capture_origin(host: &dyn Any, replace: bool) {
        let Some(s) = host.downcast_ref::<App>() else {
            return;
        };
        if replace {
            clear_origin();
        }
        if !settings_open_untracked(s) {
            ensure_origin(s);
        }
    }

    fn host_visible(host: &dyn Any) -> bool {
        host.downcast_ref::<App>().is_some_and(origin_still_valid)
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

    fn cancel_if_unsettled(s: &mut App, tx: &mut Tx) -> bool {
        clear_origin();
        let _ = split_bridge::take_origin_reset();
        if split_bridge::is_ready() {
            return false;
        }
        let _ = split_bridge::cancel_pending();
        let closed = if manage_open_untracked(s) {
            s.composer_ext.pickers.close_manage();
            true
        } else {
            false
        };
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
            tx.cancel_wake(PICKER_MANAGE_WAKE_KEY);
        }
        closed
    }

    fn cancel_from_host(host: &mut dyn Any, tx: &mut Tx) {
        if let Some(s) = host.downcast_mut::<App>() {
            let _ = cancel_if_unsettled(s, tx);
        }
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_for::<App>();
        let deferred = split_bridge::take_deferred();
        let valid = origin_still_valid(s);
        clear_origin();
        let _ = split_bridge::take_origin_reset();
        if manage_open_untracked(s) && !valid {
            s.composer_ext.pickers.close_manage();
            touch_and_invalidate(s, tx);
        } else if deferred || manage_open_untracked(s) {
            touch_and_invalidate(s, tx);
        } else {
            tx.instant();
        }
    }

    #[allow(unused_braces)]
    mod core_ops_loader {
        use opencode_pickers::manage::split_bridge::{self, ManageCoreOps};

        use crate::App;

        #[rune::split("pickers_overlay", symbol = "picker_manage_core_ops")]
        pub(super) async fn load_picker_manage_core_ops() -> ManageCoreOps {
            split_bridge::build_core_ops::<App>()
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("picker_manage")]
        pub(super) async fn load_picker_manage_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_picker_manage_module())
    }

    fn drain_resets(s: &mut App, tx: &mut Tx) {
        if split_bridge::take_origin_reset() {
            clear_origin();
        }
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
            tx.cancel_wake(PICKER_MANAGE_WAKE_KEY);
        }
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        drain_resets(s, tx);
        if !manage_open_untracked(s) || !origin_still_valid(s) {
            return cancel_if_unsettled(s, tx);
        }
        ensure_origin(s);
        if !split_bridge::has_core_ops() {
            if !rune::split::is_chunk_loaded("pickers_overlay") {
                return split::poll(s, tx);
            }
            if let Some(Ok(ops)) = try_block_on_ready(core_ops_loader::load_picker_manage_core_ops()) {
                split_bridge::install_core_ops(ops);
            }
            if !split_bridge::has_core_ops() {
                return false;
            }
        }
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no chunk fetch.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    /// Cancels any unsettled load once Manage models closes, routes away, or Settings opens, and
    /// drives queued requests while visible.
    pub(in super::super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        drain_resets(s, tx);
        let open = manage_open_untracked(s);
        if !split_bridge::has_pending_view() && !open {
            clear_origin();
            return false;
        }
        if !open || !origin_still_valid(s) {
            return cancel_if_unsettled(s, tx);
        }
        ensure_origin(s);
        if split_bridge::has_request() {
            return drive_poll(s, tx);
        }
        false
    }

    /// Discards pending requests and resets unsettled driver state on window close.
    pub(in super::super) fn on_close(s: &mut App) {
        clear_origin();
        let _ = split_bridge::take_origin_reset();
        SPEC.on_close(s);
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
    }
}
