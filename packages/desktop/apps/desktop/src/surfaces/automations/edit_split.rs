//! Lazy WebAssembly code-splitting boundary (`#[rune::split("automations_edit")]`) for
//! `opencode-feature-automations`' edit dialog, schedule picker, and form/save state machine.
//!
//! `opencode-feature-automations` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `edit::split_bridge` compiles under `target_arch = "wasm32"`. Unsplit `wasm32` builds install
//! hooks synchronously via [`install_eager`] before Frame 0 (called from `split::init_eager`);
//! split `wasm32` builds wire [`setup_waker`] once the `automations` chunk initializes and drive
//! on-demand loads through `HookSplitSpec` (`HookMode::Retryable`, `StaleToast::Once`).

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
    opencode_feature_automations::edit::split_bridge::install_core_for::<crate::App>();
    opencode_feature_automations::edit::split_bridge::install_for::<crate::App>();
    opencode_feature_automations::edit::split_bridge::install_picker_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{cancel_for_server, on_close, poll_if_requested, setup_waker};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::any::Any;

    use opencode_feature_automations::edit::split_bridge::{self, LoadState};
    use opencode_kernel::Slot;
    use opencode_kit::servers::ServerKey;
    use rune::{Tracked, Tx, WakeKey, Waker};

    use crate::surfaces::automations::adapter::AUTOMATIONS;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        reload_or_toast,
    };
    use crate::{App, Route};

    /// Unique even ASCII `WakeKey` (`b"auto_edt"`, LSB `0`, disjoint from all other split keys).
    const AUTOMATIONS_EDIT_WAKE_KEY: WakeKey = WakeKey::new(0x6175_746f_5f65_6474);
    const SURFACE_NAME: &str = "the edit dialog";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: AUTOMATIONS_EDIT_WAKE_KEY,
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
                if changed && split_bridge::is_pending_open() {
                    touch_automations(s, tx);
                }
            }),
            on_retry_pending: Some(|s, tx| {
                if split_bridge::is_pending_open() {
                    touch_automations(s, tx);
                }
            }),
        },
    };

    fn touch_automations(s: &App, tx: &mut Tx) {
        if s.kernel.slots.try_untracked(&AUTOMATIONS).is_some() {
            s.kernel.slots.touch(&AUTOMATIONS);
        }
        tx.instant();
    }

    fn reset_unsettled_driver(
        s: &mut App,
        slot: &'static Slot<HookSplitDriver>,
        state: LoadState,
    ) {
        if matches!(state, LoadState::Ready | LoadState::Failed { stale: true }) {
            return;
        }
        if let Some(driver) = s.kernel.slots.try_get_mut_untracked(slot) {
            driver.disarm();
            *driver = HookSplitDriver::default();
        }
    }

    fn finish_cancel_wake(
        s: &mut App,
        tx: Option<&mut Tx>,
        wake_key: WakeKey,
        state: fn() -> LoadState,
        touch: bool,
        animate: bool,
    ) {
        if touch && s.kernel.slots.try_untracked(&AUTOMATIONS).is_some() {
            s.kernel.slots.touch(&AUTOMATIONS);
        }
        if let Some(tx) = tx {
            tx.cancel_wake(wake_key);
            if animate {
                tx.animated();
            }
            return;
        }
        s.later(Box::new(move |_, tx| {
            if state() != LoadState::Loading {
                tx.cancel_wake(wake_key);
            }
            if animate {
                tx.animated();
            }
        }));
    }

    fn cancel_from_host(host: &mut dyn Any, tx: &mut Tx) {
        if let Some(s) = host.downcast_mut::<App>() {
            on_close(s, Some(tx));
        }
    }

    fn automations_visible(s: &App) -> bool {
        *Tracked::untracked(&s.route) == Route::Automations && !s.settings_open()
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_for::<App>();
        split_bridge::install_picker_for::<App>();
        if automations_visible(s) && s.kernel.slots.try_untracked(&AUTOMATIONS).is_some() {
            split_bridge::replay_pending_host(s);
        } else {
            split_bridge::clear_pending();
        }
        touch_automations(s, tx);
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("automations_edit")]
        pub(super) async fn load_automations_edit_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_automations_edit_module())
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s, &DRIVER, split_bridge::load_state());
        }
        if !split_bridge::is_pending_open() {
            on_close(s, Some(tx));
            reset_unsettled_driver(s, &DRIVER, split_bridge::load_state());
            tx.cancel_wake(AUTOMATIONS_EDIT_WAKE_KEY);
            return false;
        }
        if !automations_visible(s) {
            on_close(s, Some(tx));
            return true;
        }
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker once the `automations` chunk is ready.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    /// Drives a queued load request and cancels any pending edit open (loading or failed) once
    /// Automations is no longer visible (for example after browser Back or opening Settings).
    pub(in super::super) fn poll_if_requested(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        if split_bridge::is_pending_open() && !automations_visible(s) {
            on_close(s, Some(tx));
            return true;
        }
        if split_bridge::has_request() {
            return drive_poll(s, tx);
        }
        false
    }

    /// Cancels a pending edit open for `server` when that server is forgotten or disconnected.
    pub(in super::super) fn cancel_for_server(s: &mut App, server: &ServerKey) {
        if split_bridge::is_ready() {
            return;
        }
        let matched = split_bridge::cancel_matching_server(|cur| {
            crate::servers::runtime::same_peer_key(cur, server)
        });
        if matched {
            reset_after_cancel(s, None, true);
        }
    }

    /// Cancels any pending edit load and resets an unsettled `HookSplitDriver` so a subsequent
    /// open starts with a fresh 15 s `SplitSlot` deadline (preserving `Ready` and stale-build state).
    pub(in super::super) fn on_close(s: &mut App, tx: Option<&mut Tx>) {
        if split_bridge::is_ready() {
            return;
        }
        let had_pending = split_bridge::cancel_pending();
        reset_after_cancel(s, tx, had_pending);
    }

    fn reset_after_cancel(s: &mut App, tx: Option<&mut Tx>, had_pending: bool) {
        let needs_reset = split_bridge::take_driver_reset();
        if needs_reset {
            reset_unsettled_driver(s, &DRIVER, split_bridge::load_state());
        }
        if had_pending || needs_reset {
            finish_cancel_wake(
                s,
                tx,
                AUTOMATIONS_EDIT_WAKE_KEY,
                split_bridge::load_state,
                had_pending,
                had_pending,
            );
        }
    }
}
