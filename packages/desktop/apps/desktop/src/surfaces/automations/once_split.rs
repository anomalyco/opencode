//! Lazy WebAssembly code-splitting boundary (`#[rune::split("automations_edit", symbol = "automations_once")]`) for
//! `opencode-feature-automations`' `DateTimeField` (one-time schedule `Once` and optional `Ends`
//! expiry, with calendar popover) and `TimeField` (`Daily` run time) controls.
//!
//! `opencode-feature-automations` has no `build.rs` check-cfg for `rune_wasm_split`, so
//! `edit::split_bridge` compiles under `target_arch = "wasm32"`. Unsplit `wasm32` builds install
//! picker hooks synchronously via [`install_eager`] before Frame 0 (called from `split::init_eager`);
//! split `wasm32` builds wire [`setup_waker`] once the `automations` chunk initializes and drive
//! on-demand loads through `HookSplitSpec` (`HookMode::Retryable`, `StaleToast::Once`), requesting
//! `automations_edit` only when the edit dialog actually renders `Once`, `Daily`, or `ends_on`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

impl opencode_feature_automations::edit::split_bridge::AutomationsStateMut for crate::App {
    #[inline]
    fn automations_state_mut(&mut self) -> &mut opencode_feature_automations::State {
        self.kernel
            .slots
            .get_mut(&crate::surfaces::automations::adapter::AUTOMATIONS)
    }
}

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_feature_automations::edit::split_bridge::install_picker_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{on_close, poll_if_requested, setup_waker};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use opencode_feature_automations::edit::split_bridge::{self, LoadState};
    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};

    use super::super::edit_split::{
        automations_visible, finish_cancel_wake, reset_unsettled_driver, touch_automations,
    };
    use crate::App;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"aut_pkr0"`, LSB `0`, disjoint from all other split keys).
    const AUTO_PICKER_WAKE_KEY: WakeKey = WakeKey::new(0x6175_745f_706b_7230);
    const SURFACE_NAME: &str = "the date and time picker";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: AUTO_PICKER_WAKE_KEY,
        load: load_boxed,
        poll_fn: drive_poll,
        register_host: || {
            split_bridge::register_picker_host(
                || SPEC.wake(),
                |host| reload_or_toast(host, SURFACE_NAME),
            );
        },
        has_request: split_bridge::has_picker_request,
        take_requests: split_bridge::take_picker_requests,
        set_loading: || split_bridge::set_picker_state(LoadState::Loading),
        set_failed: |stale| split_bridge::set_picker_state(LoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::reset_picker_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                if changed && split_bridge::has_picker_demand() {
                    touch_automations(s, tx);
                }
            }),
            on_retry_pending: Some(|s, tx| {
                if split_bridge::has_picker_demand() {
                    touch_automations(s, tx);
                }
            }),
        },
    };

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_picker_for::<App>();
        touch_automations(s, tx);
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("automations_edit", symbol = "automations_once")]
        pub(super) async fn load_automations_once_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_automations_once_module())
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_picker_ready() {
            return false;
        }
        if split_bridge::take_picker_driver_reset() {
            reset_unsettled_driver(s, &DRIVER, split_bridge::picker_load_state());
        }
        let edit_open = super::super::edit_modal_open(s);
        if !split_bridge::has_picker_demand() || !automations_visible(s) || !edit_open {
            let had = split_bridge::has_picker_demand();
            on_close(s, Some(tx));
            reset_unsettled_driver(s, &DRIVER, split_bridge::picker_load_state());
            tx.cancel_wake(AUTO_PICKER_WAKE_KEY);
            return had;
        }
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker once the `automations` chunk is ready.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    /// Drives queued picker loads and cancels unsettled loads once Automations or the edit dialog
    /// closes (for example after Save, Cancel, opening Settings, or browser Back).
    pub(in super::super) fn poll_if_requested(s: &mut App, tx: &mut Tx, edit_open: bool) -> bool {
        if !split_bridge::picker_needs_poll() {
            return false;
        }
        if !automations_visible(s) || !edit_open {
            on_close(s, Some(tx));
            return true;
        }
        if split_bridge::has_picker_request() || split_bridge::picker_needs_reset() {
            return drive_poll(s, tx);
        }
        false
    }

    /// Cancels any pending picker load and resets an unsettled `HookSplitDriver` so the next open
    /// starts with a fresh 15 s `SplitSlot` deadline (preserving `Ready` and stale-build state).
    pub(in super::super) fn on_close(s: &mut App, tx: Option<&mut Tx>) {
        if split_bridge::is_picker_ready() {
            return;
        }
        let had_pending = split_bridge::cancel_picker_pending();
        let needs_reset = split_bridge::take_picker_driver_reset();
        if needs_reset {
            reset_unsettled_driver(s, &DRIVER, split_bridge::picker_load_state());
        }
        if had_pending || needs_reset {
            finish_cancel_wake(
                s,
                tx,
                AUTO_PICKER_WAKE_KEY,
                split_bridge::picker_load_state,
                had_pending,
                false,
            );
        }
    }
}
