//! Lazy WebAssembly code-splitting boundary (`#[rune::split("settings_projects")]`) for
//! `opencode-feature-settings`' Projects list (`pages::projects`), Project General editor
//! (`pages::project`, `pages::project::avatar` including `FileHandle` icon reading, and
//! `pages::project::menu`), and Roles (`pages::roles` view, fallback Title generation model card
//! embedded in Settings › Models while Model roles is off, and global agent-model config parsing).
//!
//! `opencode-feature-settings` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `pages::project::split_bridge` compiles under `target_arch = "wasm32"`. Unsplit `wasm32`
//! builds install both `ProjectsCoreOps` and hooks synchronously via [`install_eager`] before
//! Frame 0; split `wasm32` builds install `ProjectsCoreOps` synchronously from the
//! already-loaded `settings` chunk (`settings_projects_core_ops`), wire [`setup_waker`] and
//! [`on_close`] through `HookSplitSpec` (`HookMode::Retryable`, `StaleToast::Once`) with `0` new
//! `App` fields, and only fetch the chunk when the user visits Settings › Projects, a project's
//! General tab, Settings › Roles, or Settings › Models while Model roles is off.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    use opencode_feature_settings::pages::project::split_bridge;

    split_bridge::install_core_ops(split_bridge::build_core_ops::<crate::App>());
    split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{on_close, on_settings_closed, poll_if_pending, setup_waker};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use opencode_feature_settings::pages::Page;
    use opencode_feature_settings::pages::project::Tab;
    use opencode_feature_settings::pages::project::split_bridge::{self, LoadState};
    use opencode_kernel::Slot;
    use rune::tracked::Paused;
    use rune::{Tracked, Tx, WakeKey, Waker};

    use crate::App;
    use crate::dialogs::settings::{SETTINGS_PAGES, SETTINGS_SCREEN};
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"set_prj0"`, LSB `0`, disjoint from all other split keys).
    const SETTINGS_PROJECTS_WAKE_KEY: WakeKey = WakeKey::new(0x7365_745f_7072_6a30);
    const SURFACE_NAME: &str = "Projects";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    mod core_ops_split {
        use super::split_bridge;

        #[allow(unused_braces)]
        mod loader {
            use opencode_feature_settings::pages::project::split_bridge::{
                ProjectsCoreOps, build_core_ops,
            };

            use crate::App;

            #[rune::split("settings", symbol = "settings_projects_core_ops")]
            pub(super) async fn load_settings_projects_core_ops() -> ProjectsCoreOps {
                build_core_ops::<App>()
            }
        }

        /// Installs `settings`-resident project and role helpers synchronously once `settings` is loaded.
        pub(super) fn install_when_loaded() {
            if !split_bridge::has_core_ops()
                && rune::split::is_chunk_loaded("settings")
                && let Some(Ok(ops)) = opencode_kit::async_task::try_block_on_ready(
                    loader::load_settings_projects_core_ops(),
                )
            {
                split_bridge::install_core_ops(ops);
            }
        }
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: SETTINGS_PROJECTS_WAKE_KEY,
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

    fn roles_visible(s: &App) -> bool {
        let roles_enabled = Tracked::untracked(&s.settings).model_roles();
        s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open())
            && s.kernel.slots.try_untracked(&SETTINGS_PAGES).is_some_and(|p| {
                p.page == Page::Roles || (!roles_enabled && p.page == Page::Models)
            })
    }

    fn projects_visible(s: &App) -> bool {
        let roles_enabled = Tracked::untracked(&s.settings).model_roles();
        s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open())
            && s.kernel.slots.try_untracked(&SETTINGS_PAGES).is_some_and(|p| {
                matches!(p.page, Page::Projects | Page::Project(_, Tab::General) | Page::Roles)
                    || (!roles_enabled && p.page == Page::Models)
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
            tx.cancel_wake(SETTINGS_PROJECTS_WAKE_KEY);
        } else {
            let _paused = Paused::new();
            s.later(Box::new(|_, tx| {
                if split_bridge::load_state() != LoadState::Loading {
                    tx.cancel_wake(SETTINGS_PROJECTS_WAKE_KEY);
                }
            }));
        }
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_for::<App>();
        let deferred = split_bridge::take_deferred();
        let visible_roles = roles_visible(s);
        let finished = split_bridge::finish_install(s, tx, visible_roles);
        if deferred || finished || projects_visible(s) {
            touch_and_invalidate(s, tx);
        } else {
            tx.instant();
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("settings_projects")]
        pub(super) async fn load_settings_projects_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_settings_projects_module())
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
        if !projects_visible(s) {
            cancel_if_unsettled(s, Some(tx));
            return false;
        }
        core_ops_split::install_when_loaded();
        if !split_bridge::has_core_ops() {
            return false;
        }
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no chunk fetch.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    /// Drops any unsettled waiter/driver once the user leaves Projects/Roles (or Models without
    /// Model roles) and drives queued requests while visible (pinned Rune does not abort an
    /// already-started browser fetch).
    pub(in super::super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::is_ready() {
            return false;
        }
        if !split_bridge::has_pending_view() {
            if split_bridge::has_stashed_agent_models() && !roles_visible(s) {
                split_bridge::clear_stashed_agent_models();
            }
            return false;
        }
        if !projects_visible(s) {
            cancel_if_unsettled(s, Some(tx));
            return false;
        }
        if split_bridge::has_request() {
            return drive_poll(s, tx);
        }
        false
    }

    /// Drops any unsettled waiter/driver and stashed config bytes when Settings closes so the next
    /// visit starts with a fresh deadline (pinned Rune does not abort an in-flight browser fetch).
    pub(in super::super) fn on_settings_closed(s: &mut App) {
        split_bridge::on_settings_closed_agent_models();
        if split_bridge::is_ready() {
            return;
        }
        split_bridge::clear_stashed_agent_models();
        if !split_bridge::has_pending_view() {
            return;
        }
        cancel_if_unsettled(s, None);
    }

    /// Discards pending requests and resets unsettled driver state on window close.
    pub(in super::super) fn on_close(s: &mut App) {
        split_bridge::clear_role_edit_gens();
        split_bridge::clear_stashed_agent_models();
        SPEC.on_close(s);
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
    }
}
