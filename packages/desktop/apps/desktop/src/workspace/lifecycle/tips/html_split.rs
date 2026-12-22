//! Lazy WebAssembly code-splitting boundary (`#[rune::split("workspace_code", symbol = "workspace_html")]`)
//! for `opencode-feature-files`' static inert HTML preview (`html::dom_lite`, `entities`, `parse`,
//! `style`, rendering, Find slab scanning/reveal, and `estimated_bytes`).
//!
//! `opencode-feature-files` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `html::split_bridge` compiles under `target_arch = "wasm32"`. Unsplit `wasm32` builds install
//! `HtmlCoreOps` and hooks synchronously via [`install_eager`] before Frame 0. Split `wasm32`
//! builds load the `workspace_html` entrypoint from `workspace_code` on demand through
//! `HookSplitSpec` (`HookMode::Retryable`, `StaleToast::Once`) and install `HtmlCoreOps` (when
//! absent) right before `WorkspaceHtmlHooks` inside `install_hooks`, keeping HTML preview code and
//! `FilesHost` / `FilesPane` re-parse helpers out of `app_bg.wasm` and `shared.wasm`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_feature_files::html::split_bridge::install_core_for::<crate::App>();
    opencode_feature_files::html::split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{on_close, setup_waker};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use opencode_feature_files::html::split_bridge::{self, LoadState};
    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};

    use crate::App;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant,
    };

    /// Unique even ASCII `WakeKey` (`b"ws_ht_sp"`, LSB `0`, disjoint from all other split keys).
    const WORKSPACE_HTML_WAKE_KEY: WakeKey = WakeKey::new(0x7773_5f68_745f_7370);
    const SURFACE_NAME: &str = "HTML preview";

    static WORKSPACE_HTML_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &WORKSPACE_HTML_SPLIT,
        local: &LOCAL,
        wake_key: WORKSPACE_HTML_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || split_bridge::register_host(|| SPEC.wake()),
        has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests,
        set_loading: || split_bridge::set_state(LoadState::Loading),
        set_failed: |stale| split_bridge::set_state(LoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|_, tx, changed| {
                if changed && split_bridge::has_deferred() {
                    invalidate_instant(tx);
                }
            }),
            on_retry_pending: Some(|_, tx| {
                if split_bridge::has_deferred() {
                    invalidate_instant(tx);
                }
            }),
        },
    };

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        if !split_bridge::has_core_ops() {
            split_bridge::install_core_ops(split_bridge::build_core_ops::<App>());
        }
        split_bridge::install_for::<App>();
        let deferred = split_bridge::take_deferred();
        let has_files = s.kernel.slots.try_untracked(&crate::files::FILES).is_some();
        let reparsed = has_files && split_bridge::reparse_pending_host(s, tx);
        if deferred || reparsed {
            if has_files && !reparsed {
                s.kernel.slots.touch(&crate::files::FILES);
            }
            crate::plugin_host::bump();
            tx.invalidate_memos_by_prefix("");
        }
        tx.instant();
    }

    #[allow(unused_braces)]
    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("workspace_code", symbol = "workspace_html")]
        pub(super) async fn load_workspace_html_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_workspace_html_module())
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    /// Disarms the driver, clears its waker, discards deferred HTML requests, and schedules
    /// wake-key cancellation on window close (matching `prose_split`'s `SPEC.on_close`; any
    /// already-started browser fetch is not aborted when the waiter is dropped with `App`).
    pub(in super::super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
    }
}
