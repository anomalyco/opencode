//! Lazy WebAssembly code-splitting boundary (`#[rune::split("settings", symbol = "settings_about")]`) for
//! `opencode-feature-settings`' About page (`pages::about` view, credits, `legal.svg.body`,
//! web brush SVG fetch/sanitizer, wordmark scramble poll, and third-party notices dialog).
//!
//! `opencode-feature-settings` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `pages::about::split_bridge` compiles under `target_arch = "wasm32"`. Unsplit `wasm32`
//! builds install both `AboutCoreOps` and hooks synchronously via [`install_eager`] before
//! Frame 0; split `wasm32` builds wire [`setup_waker`] and [`on_close`] through `HookSplitSpec`
//! (`HookMode::Retryable`, `StaleToast::Once`) with `0` new `App` fields, wait until `settings` is
//! loaded, and install `AboutCoreOps` and hooks together from `settings` once the user visits
//! Settings › About. `WRITERS_COUNT`, `FALLBACK_OTHERS`, `Wordmark`, and `NoticesState` stay
//! eager.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(target_arch = "wasm32")]
#[path = "providers_split.rs"]
mod providers_split;

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    use opencode_feature_settings::pages::about::split_bridge;

    split_bridge::install_core_ops(split_bridge::build_core_ops::<crate::App>());
    split_bridge::install_for::<crate::App>();
    providers_split::install_eager();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{on_close, on_settings_closed, poll_if_pending, setup_waker};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use opencode_feature_settings::pages::Page;
    use opencode_feature_settings::pages::about::split_bridge::{self, LoadState};
    use opencode_kernel::{AppEnv, Slot};
    use rune::tracked::Paused;
    use rune::{Tx, WakeKey, Waker};

    use crate::App;
    use crate::dialogs::settings::{SETTINGS_PAGES, SETTINGS_SCREEN};
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"set_abt0"`, LSB `0`, disjoint from all other split keys).
    const SETTINGS_ABOUT_WAKE_KEY: WakeKey = WakeKey::new(0x7365_745f_6162_7430);
    const SURFACE_NAME: &str = "About";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: SETTINGS_ABOUT_WAKE_KEY,
        load: load_boxed,
        poll_fn: drive_poll,
        register_host: || {
            split_bridge::register_host(|| SPEC.wake(), |host| reload_or_toast(host, SURFACE_NAME));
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
        if s.kernel.slots.try_untracked(&SETTINGS_PAGES).is_some() {
            s.kernel.slots.touch(&SETTINGS_PAGES);
        }
        invalidate_instant(tx);
    }

    fn about_visible(s: &App) -> bool {
        s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open())
            && s.kernel.slots.try_untracked(&SETTINGS_PAGES).is_some_and(|p| p.page == Page::About)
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

    fn cancel_if_unsettled(s: &mut App, tx: Option<&mut Tx>) {
        if split_bridge::is_ready() {
            return;
        }
        split_bridge::cancel_pending();
        if !split_bridge::take_driver_reset() {
            return;
        }
        reset_unsettled_driver(s);
        if let Some(tx) = tx {
            tx.cancel_wake(SETTINGS_ABOUT_WAKE_KEY);
        } else {
            let _paused = Paused::new();
            s.later(Box::new(|_, tx| {
                if split_bridge::load_state() != LoadState::Loading {
                    tx.cancel_wake(SETTINGS_ABOUT_WAKE_KEY);
                }
            }));
        }
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        if !split_bridge::has_core_ops() {
            split_bridge::install_core_ops(split_bridge::build_core_ops::<App>());
        }
        split_bridge::install_for::<App>();
        let deferred = split_bridge::take_deferred();
        let visible = about_visible(s);
        if visible {
            let waker = {
                let _paused = Paused::new();
                AppEnv::waker(s)
            };
            split_bridge::request_brush_on_open(waker);
        }
        if deferred || visible {
            touch_and_invalidate(s, tx);
        } else {
            tx.instant();
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("settings", symbol = "settings_about")]
        pub(super) async fn load_settings_about_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_settings_about_module())
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
        if !about_visible(s) {
            cancel_if_unsettled(s, Some(tx));
            return false;
        }
        if !rune::split::is_chunk_loaded("settings") {
            return false;
        }
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` wakers before Frame 0 with no chunk fetch.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker.clone());
        super::providers_split::setup_waker(s, waker);
    }

    fn poll_self_if_pending(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() || !split_bridge::has_pending_view() {
            return false;
        }
        if !about_visible(s) {
            cancel_if_unsettled(s, Some(tx));
            return false;
        }
        if split_bridge::has_request() {
            return drive_poll(s, tx);
        }
        false
    }

    /// Cancels any unsettled load once the user leaves About or Providers and drives queued
    /// requests while visible.
    pub(in super::super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool {
        poll_self_if_pending(s, tx) | super::providers_split::poll_if_pending(s, tx)
    }

    /// Cancels any unsettled load when Settings closes so the next visit starts with a fresh deadline.
    pub(in super::super) fn on_settings_closed(s: &mut App) {
        if !split_bridge::is_ready() && split_bridge::has_pending_view() {
            cancel_if_unsettled(s, None);
        }
        super::providers_split::on_settings_closed(s);
    }

    /// Discards pending requests and resets unsettled driver state on window close.
    pub(in super::super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
        super::providers_split::on_close(s);
    }
}
