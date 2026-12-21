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

/// Synchronously installs `opencode-code-view`'s diff hook table before Frame 0 on unsplit web.
#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_code_view::diff::split_bridge::install_eager::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{on_close, setup_waker};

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
        let (mut review_refound, mut custom_refound) = (false, false);
        if split_bridge::take_deferred_find() {
            if let Some(review) = s.kernel.slots.try_get_mut_untracked(&REVIEW) {
                review_refound |= split_bridge::flush_deferred_find(&mut review.empty_diffs);
                for sr in review.sessions.values_mut() {
                    review_refound |= split_bridge::flush_deferred_find(&mut sr.diffs);
                }
            }
            if review_refound {
                s.kernel.slots.touch(&REVIEW);
            }
            if let Some(store) = s.kernel.slots.try_get_mut_untracked(&CUSTOM_DIFFS) {
                custom_refound |= split_bridge::flush_deferred_find(&mut store.empty);
                for entry in store.entries.values_mut() {
                    custom_refound |= split_bridge::flush_deferred_find(&mut entry.diffs);
                }
                for entry in store.pending.borrow_mut().iter_mut() {
                    custom_refound |= split_bridge::flush_deferred_find(&mut entry.diffs);
                }
            }
            if custom_refound {
                s.kernel.slots.touch(&CUSTOM_DIFFS);
            }
        }
        split_bridge::set_load_state(WorkspaceDiffLoadState::Ready);
        if deferred || review_refound || custom_refound {
            crate::plugin_host::bump();
            tx.invalidate_memos_by_prefix("");
        }
        tx.instant();
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("workspace_diff")]
        pub(super) async fn load_workspace_diff_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_workspace_diff_module())
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    pub(in super::super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
    }
}
