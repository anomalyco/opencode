//! Lazy WebAssembly code-splitting boundary (`#[rune::split("settings_models")]`) for
//! `opencode-feature-settings`' Models page (`pages::models::{view, poll_impl}` and the
//! `pages::models::view` rendering/drag-paint builders).
//!
//! `opencode-feature-settings` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `pages::models::split_bridge` compiles under `target_arch = "wasm32"`. Unsplit `wasm32` builds
//! install both `ModelsCoreOps` and hooks synchronously via [`install_eager`] before Frame 0; split
//! `wasm32` builds fetch `ModelsCoreOps` synchronously from `settings` once loaded (via
//! `#[rune::split("settings", symbol = "settings_models_core_ops")]`) so `settings_models` keeps no
//! direct call edge into `settings`-owned helpers or `<App as SettingsHost>` / `<App as PopupHost>`
//! vtables, wire [`setup_waker`] and [`on_close`] through `HookSplitSpec` (`HookMode::Retryable`,
//! `StaleToast::Once`) with `0` new `App` fields, and only fetch `settings_models` when the user
//! visits Settings › Models (including the `Page::Roles` fallback while Model roles is disabled).
//! `POPULAR`, `Folds`, `Reveal`, `ConsoleGroup`, `cancel_reveal`, `open_for_provider`,
//! `console_group`, and `group_models` stay in `settings`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    use opencode_feature_settings::pages::models::split_bridge;

    split_bridge::install_core_ops(split_bridge::build_core_ops::<crate::App>());
    split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{
    install_core_when_loaded, on_close, on_settings_closed, poll_if_requested, setup_waker,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use opencode_feature_settings::pages::Page;
    use opencode_feature_settings::pages::models::split_bridge::{self, LoadState};
    use opencode_kernel::Slot;
    use rune::tracked::Paused;
    use rune::{Tracked, Tx, WakeKey, Waker};

    use crate::App;
    use crate::dialogs::settings::{SETTINGS_PAGES, SETTINGS_SCREEN};
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"set_mdl0"`, LSB `0`, disjoint from all other split keys).
    const SETTINGS_MODELS_WAKE_KEY: WakeKey = WakeKey::new(0x7365_745f_6d64_6c30);
    const SURFACE_NAME: &str = "Models";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    #[allow(unused_braces)]
    mod core_loader {
        use opencode_feature_settings::pages::models::split_bridge::{self, ModelsCoreOps};

        use crate::App;

        #[rune::split("settings", symbol = "settings_models_core_ops")]
        pub(super) async fn load_settings_models_core_ops() -> ModelsCoreOps {
            split_bridge::build_core_ops::<App>()
        }
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: SETTINGS_MODELS_WAKE_KEY,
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

    fn models_visible(s: &App) -> bool {
        let roles_enabled = Tracked::untracked(&s.settings).model_roles();
        s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open())
            && s.kernel.slots.try_untracked(&SETTINGS_PAGES).is_some_and(|p| {
                p.page == Page::Models || (!roles_enabled && p.page == Page::Roles)
            })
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
            tx.cancel_wake(SETTINGS_MODELS_WAKE_KEY);
        } else {
            let _paused = Paused::new();
            s.later(Box::new(|_, tx| {
                if split_bridge::load_state() != LoadState::Loading {
                    tx.cancel_wake(SETTINGS_MODELS_WAKE_KEY);
                }
            }));
        }
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_for::<App>();
        let deferred = split_bridge::take_deferred();
        if deferred || models_visible(s) {
            touch_and_invalidate(s, tx);
        } else {
            tx.instant();
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("settings_models")]
        pub(super) async fn load_settings_models_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_settings_models_module())
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
        if !models_visible(s) {
            cancel_if_unsettled(s, Some(tx));
            return false;
        }
        install_core_when_loaded();
        SPEC.poll(s, tx)
    }

    /// Installs `settings`-owned `ModelsCoreOps` synchronously once `settings` is already loaded.
    pub(in super::super) fn install_core_when_loaded() {
        if !split_bridge::has_core_ops()
            && rune::split::is_chunk_loaded("settings")
            && let Some(Ok(ops)) = opencode_kit::async_task::try_block_on_ready(
                core_loader::load_settings_models_core_ops(),
            )
        {
            split_bridge::install_core_ops(ops);
        }
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no chunk fetch.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    /// Cancels any unsettled load once the user leaves Models and drives queued requests while visible.
    pub(in super::super) fn poll_if_requested(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() || !split_bridge::has_pending_view() {
            return false;
        }
        if !models_visible(s) {
            cancel_if_unsettled(s, Some(tx));
            return false;
        }
        if split_bridge::has_request() {
            return drive_poll(s, tx);
        }
        false
    }

    /// Cancels any unsettled load when Settings closes so the next visit starts with a fresh deadline.
    pub(in super::super) fn on_settings_closed(s: &mut App) {
        if split_bridge::is_ready() || !split_bridge::has_pending_view() {
            return;
        }
        cancel_if_unsettled(s, None);
    }

    /// Discards pending requests and resets unsettled driver state on window close.
    pub(in super::super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
    }
}
