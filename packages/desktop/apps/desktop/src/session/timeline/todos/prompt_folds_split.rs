//! Lazy WebAssembly code-splitting boundary (`#[rune::split("prompt_folds")]`) for
//! `session_view`'s long-prompt fold chrome/caches and inline user quote renderers.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tx, WakeKey, Waker};
use session_view::fold::{
    PromptFoldsLoadState, has_deferred, has_request, install_split_hooks, register_host,
    set_load_state, take_deferred, take_requests,
};

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    invalidate_instant, reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"prompt_p"`, LSB `0`).
const PROMPT_FOLDS_WAKE_KEY: WakeKey = WakeKey::new(0x7072_6f6d_7074_5f70);
const SURFACE_NAME: &str = "prompt folds and quotes";

static PROMPT_FOLDS_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &PROMPT_FOLDS_SPLIT,
    local: &LOCAL,
    wake_key: PROMPT_FOLDS_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME)),
    has_request,
    take_requests,
    set_loading: || set_load_state(PromptFoldsLoadState::Loading),
    set_failed: |stale| set_load_state(PromptFoldsLoadState::Failed { stale }),
    on_close_discard: Some(|| { let _discarded = take_deferred(); }),
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: Some(|_, tx, changed| { if changed && has_deferred() { invalidate_instant(tx); } }),
        on_retry_pending: None,
    },
};

fn install_hooks(_: &mut App, tx: &mut Tx) {
    install_split_hooks::<App>();
    set_load_state(PromptFoldsLoadState::Ready);
    if take_deferred() { tx.invalidate_memos_by_prefix(""); }
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("prompt_folds")]
    pub(super) async fn load_prompt_folds_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_prompt_folds_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
