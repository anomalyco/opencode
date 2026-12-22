//! Desktop host adapter for `opencode-code-view` (`crates/opencode-code-view`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

pub use opencode_code_view::*;
pub use opencode_code_view::diff::{find as diff_find, state as diff_state, view as diff_view};
pub use opencode_code_view::file::{state as file_state, view as file_view};

use rune::{KeyEvent, Tx};

use crate::keymap::Bind;

/// Desktop keybinding adapter for `opencode_code_view::KeyMatch`.
#[derive(Clone, Copy, Default)]
pub struct DesktopKeys;

impl KeyMatch for DesktopKeys {
    fn is_find(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        !crate::keys::is_bare_escape(ev, tx) && Bind::Find.matches_tx(ev, tx)
    }

    fn is_copy_selection(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        !crate::keys::is_bare_escape(ev, tx) && Bind::CopySelection.matches_tx(ev, tx)
    }
}

/// Synchronously installs `opencode-code-view`'s core, diff, overview, and file hook tables before Frame 0 on unsplit web.
#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_code_view::core_ops::install_core_ops();
    opencode_code_view::diff::split_bridge::install_eager::<crate::App>();
    opencode_code_view::diff::overview::split_bridge::install_eager::<crate::App>();
    opencode_code_view::file::split_bridge::install_eager::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{on_close, setup_waker};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use file_imp::{on_file_close, setup_file_waker};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod workspace_code_core_ops {
    #[allow(unused_braces)]
    mod loader {
        #[rune::split("workspace_code", symbol = "code_view_core_ops")]
        pub(in super::super) async fn load_workspace_code_core_ops() {
            opencode_code_view::core_ops::install_core_ops();
        }
    }

    pub(super) use loader::load_workspace_code_core_ops;
}

/// Installs `opencode-code-view`'s `workspace_code`-owned core hook table synchronously once
/// `workspace_code` is already loaded (without starting a fetch). On the `false -> true`
/// transition, wakes both the diff and file split drivers if either has a pending request so a
/// deferred sibling never loses its wake regardless of which entrypoint installs first.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn install_workspace_code_core_ops_when_loaded() -> bool {
    if opencode_code_view::core_ops::has_core_ops() {
        return true;
    }
    if rune::split::is_chunk_loaded("workspace_code")
        && let Some(Ok(())) = opencode_kit::async_task::try_block_on_ready(
            workspace_code_core_ops::load_workspace_code_core_ops(),
        )
        && opencode_code_view::core_ops::has_core_ops()
    {
        imp::wake_if_requested();
        overview_imp::wake_if_requested();
        file_imp::wake_if_requested();
        return true;
    }
    false
}

/// Requests the lazy `search_unicode` chunk once `workspace_code` is already loaded and installs
/// `opencode-code-view`'s core hook table synchronously (without starting a `workspace_code` fetch
/// or editing `surfaces/files/split.rs`).
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn install_workspace_code_unicode_when_loaded() {
    crate::workspace::search::unicode_split::request_when_chunk_loaded("workspace_code");
    let _ready = install_workspace_code_core_ops_when_loaded();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use opencode_code_view::diff::split_bridge::{self, WorkspaceDiffLoadState};
    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};

    use crate::App;
    use crate::plugin_host::native::custom_diff::CUSTOM_DIFFS;
    use crate::review::REVIEW;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"ws_df_sp"`, LSB `0`, disjoint from all other split wake keys).
    const WORKSPACE_DIFF_WAKE_KEY: WakeKey = WakeKey::new(0x7773_5f64_665f_7370);
    const SURFACE_NAME: &str = "Diff view";

    static WORKSPACE_DIFF_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &WORKSPACE_DIFF_SPLIT,
        local: &LOCAL,
        wake_key: WORKSPACE_DIFF_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || {
            split_bridge::register_host::<App>(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME));
        },
        has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests,
        set_loading: || split_bridge::set_load_state(WorkspaceDiffLoadState::Loading),
        set_failed: |stale| split_bridge::set_load_state(WorkspaceDiffLoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::discard_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|_, tx, changed| {
                if changed && split_bridge::has_deferred_rendered() {
                    crate::plugin_host::bump();
                    invalidate_instant(tx);
                }
            }),
            on_retry_pending: Some(|_, tx| {
                crate::plugin_host::bump();
                invalidate_instant(tx);
            }),
        },
    };

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        let deferred = split_bridge::install_hooks::<App>();
        let deferred_narrow = split_bridge::take_deferred_narrow();
        let mut refound = false;
        if split_bridge::take_deferred_find() {
            if let Some(review) = s.kernel.slots.try_get_mut(&REVIEW) {
                refound |= split_bridge::flush_deferred_find(&mut review.empty_diffs);
                for sr in review.sessions.values_mut() {
                    refound |= split_bridge::flush_deferred_find(&mut sr.diffs);
                }
            }
            if let Some(store) = s.kernel.slots.try_get_mut(&CUSTOM_DIFFS) {
                refound |= split_bridge::flush_deferred_find(&mut store.empty);
                for entry in store.entries.values_mut() {
                    refound |= split_bridge::flush_deferred_find(&mut entry.diffs);
                }
                for entry in store.pending.borrow_mut().iter_mut() {
                    refound |= split_bridge::flush_deferred_find(&mut entry.diffs);
                }
            }
        }
        split_bridge::set_load_state(WorkspaceDiffLoadState::Ready);
        if deferred || refound || deferred_narrow {
            crate::plugin_host::bump();
            tx.invalidate_memos_by_prefix("");
        }
        tx.instant();
        super::overview_imp::wake_if_requested();
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("workspace_diff")]
        pub(super) async fn load_workspace_diff_module() -> HookModule {
            crate::workspace::search::unicode_split::request_unicode_ops();
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_workspace_diff_module())
    }

    fn wake_on_unicode(_: &App) {
        wake_if_requested();
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        if !super::install_workspace_code_core_ops_when_loaded() && split_bridge::has_request() {
            crate::workspace::search::unicode_split::request_unicode_ops();
            crate::files::split::ensure_loaded(s, tx);
            return false;
        }
        if split_bridge::has_request() && !crate::workspace::search::unicode_split::wait_settled(wake_on_unicode) {
            return false;
        }
        SPEC.poll(s, tx)
    }

    pub(super) fn wake_if_requested() {
        if split_bridge::has_request() {
            SPEC.wake();
        }
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker.clone());
        super::overview_imp::setup_waker(s, waker);
    }

    pub(in super::super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
        super::overview_imp::on_close(s);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod file_imp {
    use opencode_code_view::file::split_bridge::{self, WorkspaceFileLoadState};
    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};

    use crate::App;
    use crate::files::FILES;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"ws_fv_sp"`, LSB `0`, disjoint from all other split wake keys).
    const WORKSPACE_FILE_WAKE_KEY: WakeKey = WakeKey::new(0x7773_5f66_765f_7370);
    const SURFACE_NAME: &str = "File view";

    static WORKSPACE_FILE_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    fn repaint_deferred(s: &mut App, tx: &mut Tx) {
        if !split_bridge::has_deferred_rendered() {
            return;
        }
        if s.kernel.slots.try_untracked(&FILES).is_some() {
            s.kernel.slots.touch(&FILES);
        }
        crate::plugin_host::bump();
        invalidate_instant(tx);
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &WORKSPACE_FILE_SPLIT,
        local: &LOCAL,
        wake_key: WORKSPACE_FILE_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || {
            split_bridge::register_host::<App>(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME));
        },
        has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests,
        set_loading: || split_bridge::set_load_state(WorkspaceFileLoadState::Loading),
        set_failed: |stale| split_bridge::set_load_state(WorkspaceFileLoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::discard_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                if changed {
                    repaint_deferred(s, tx);
                }
            }),
            on_retry_pending: Some(repaint_deferred),
        },
    };

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        let deferred = split_bridge::install_hooks::<App>();
        let mut refound = false;
        let mut touched = false;
        if split_bridge::take_deferred_find()
            && let Some(files) = s.kernel.slots.try_get_mut(&FILES)
        {
            touched = true;
            refound |= split_bridge::flush_deferred_find(&mut files.empty_doc);
            for ws in files.sessions.values_mut() {
                for doc in ws.docs.values_mut() {
                    refound |= split_bridge::flush_deferred_find(doc);
                }
            }
        }
        if deferred && !touched && s.kernel.slots.try_untracked(&FILES).is_some() {
            s.kernel.slots.touch(&FILES);
        }
        split_bridge::set_load_state(WorkspaceFileLoadState::Ready);
        if deferred || refound {
            crate::plugin_host::bump();
            tx.invalidate_memos_by_prefix("");
        }
        tx.instant();
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("workspace_file")]
        pub(super) async fn load_workspace_file_module() -> HookModule {
            crate::workspace::search::unicode_split::request_unicode_ops();
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_workspace_file_module())
    }

    fn wake_on_unicode(_: &App) {
        wake_if_requested();
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        if !super::install_workspace_code_core_ops_when_loaded() && split_bridge::has_request() {
            crate::workspace::search::unicode_split::request_unicode_ops();
            crate::files::split::ensure_loaded(s, tx);
            return false;
        }
        if split_bridge::has_request() && !crate::workspace::search::unicode_split::wait_settled(wake_on_unicode) {
            return false;
        }
        SPEC.poll(s, tx)
    }

    pub(super) fn wake_if_requested() {
        if split_bridge::has_request() {
            SPEC.wake();
        }
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
    pub(in super::super) fn setup_file_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    pub(in super::super) fn on_file_close(s: &mut App) {
        SPEC.on_close(s);
        if split_bridge::load_state() == WorkspaceFileLoadState::Idle
            && let Some(driver) = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_FILE_SPLIT)
        {
            *driver = HookSplitDriver::default();
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod overview_imp {
    use opencode_code_view::diff::overview::split_bridge::{self, DiffOverviewLoadState};
    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};

    use crate::App;
    use crate::review::REVIEW;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant,
    };

    /// Unique even ASCII `WakeKey` (`b"ws_df_ov"`, LSB `0`, disjoint from all other split wake keys).
    const DIFF_OVERVIEW_WAKE_KEY: WakeKey = WakeKey::new(0x7773_5f64_665f_6f76);
    const SURFACE_NAME: &str = "Diff overview";

    static DIFF_OVERVIEW_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    fn invalidate_review(s: &App, tx: &mut Tx) {
        if s.kernel.slots.try_untracked(&REVIEW).is_some() {
            s.kernel.slots.touch(&REVIEW);
        }
        crate::plugin_host::bump();
        invalidate_instant(tx);
    }

    fn repaint_deferred(s: &mut App, tx: &mut Tx) {
        if split_bridge::has_deferred_rendered() {
            invalidate_review(s, tx);
        }
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DIFF_OVERVIEW_SPLIT,
        local: &LOCAL,
        wake_key: DIFF_OVERVIEW_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || split_bridge::register_host(|| SPEC.wake()),
        has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests,
        set_loading: || split_bridge::set_load_state(DiffOverviewLoadState::Loading),
        set_failed: |stale| split_bridge::set_load_state(DiffOverviewLoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                if changed {
                    repaint_deferred(s, tx);
                }
            }),
            on_retry_pending: Some(repaint_deferred),
        },
    };

    #[allow(unused_braces)]
    mod core_ops_loader {
        use opencode_code_view::diff::overview::split_bridge::{self, DiffOverviewCoreOps};

        #[rune::split("workspace_diff", symbol = "diff_overview_core_ops")]
        pub(super) async fn load_diff_overview_core_ops() -> DiffOverviewCoreOps {
            split_bridge::build_core_ops()
        }
    }

    fn install_core_ops_when_loaded() -> bool {
        if split_bridge::has_core_ops() {
            return true;
        }
        if rune::split::is_chunk_loaded("workspace_diff")
            && let Some(Ok(ops)) = opencode_kit::async_task::try_block_on_ready(
                core_ops_loader::load_diff_overview_core_ops(),
            )
        {
            split_bridge::install_core_ops(ops);
            return true;
        }
        false
    }

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        let deferred = split_bridge::install_hooks::<App>();
        split_bridge::set_load_state(DiffOverviewLoadState::Ready);
        if deferred {
            invalidate_review(s, tx);
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("diff_overview")]
        pub(super) async fn load_diff_overview_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(async {
            if !split_bridge::has_core_ops() {
                split_bridge::install_core_ops(
                    core_ops_loader::load_diff_overview_core_ops().await?,
                );
            }
            loader::load_diff_overview_module().await
        })
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        if split_bridge::has_request() {
            if !super::install_workspace_code_core_ops_when_loaded() {
                crate::files::split::ensure_loaded(s, tx);
                return false;
            }
            if !install_core_ops_when_loaded() && !rune::split::is_chunk_loaded("workspace_diff") {
                super::imp::wake_if_requested();
                return false;
            }
        }
        SPEC.poll(s, tx)
    }

    pub(super) fn wake_if_requested() {
        if split_bridge::has_request() {
            SPEC.wake();
        }
    }

    pub(super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    pub(super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
        if !matches!(
            split_bridge::load_state(),
            DiffOverviewLoadState::Ready | DiffOverviewLoadState::Failed { stale: true }
        ) && let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DIFF_OVERVIEW_SPLIT)
        {
            driver.disarm();
            *driver = HookSplitDriver::default();
        }
    }
}
