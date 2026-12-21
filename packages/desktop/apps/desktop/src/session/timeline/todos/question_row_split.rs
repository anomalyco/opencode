//! Lazy WebAssembly code-splitting boundary (`#[rune::split("question_row")]`) for
//! `session_view`'s `question_row` renderer.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tx, WakeKey, Waker};
use session_view::question_row::{
    QuestionRowLoadState, has_deferred, has_request, install_split_hooks, register_host,
    set_load_state, take_deferred, take_requests,
};

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    invalidate_instant, reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"questrop"`, LSB `0`).
const QUESTION_ROW_WAKE_KEY: WakeKey = WakeKey::new(0x7175_6573_7472_6f70);
const SURFACE_NAME: &str = "question rows";

static QUESTION_ROW_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &QUESTION_ROW_SPLIT,
    local: &LOCAL,
    wake_key: QUESTION_ROW_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME)),
    has_request,
    take_requests,
    set_loading: || set_load_state(QuestionRowLoadState::Loading),
    set_failed: |stale| set_load_state(QuestionRowLoadState::Failed { stale }),
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: Some(|_, tx, changed| { if changed && has_deferred() { invalidate_instant(tx); } }),
        on_retry_pending: Some(|_, tx| { if has_deferred() { invalidate_instant(tx); } }),
    },
};

fn install_hooks(_: &mut App, tx: &mut Tx) {
    install_split_hooks::<App>();
    set_load_state(QuestionRowLoadState::Ready);
    if take_deferred() { invalidate_instant(tx); }
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("question_row")]
    pub(super) async fn load_question_row_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_question_row_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `App::deliverer()` waker before Frame 0 with no per-frame poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
