//! Lazy WebAssembly code-splitting boundary (`#[rune::split("composer_guards", symbol = "turn_notices")]`) for
//! `session_view::{compaction, turn_errors}` cards and dividers.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tx, WakeKey, Waker};
use session_view::compaction::{
    TurnNoticesLoadState, has_request, install_split_hooks, register_host, set_load_state,
    take_any_rendered, take_requests,
};

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"turn_not"`, LSB `0`).
const TURN_NOTICES_WAKE_KEY: WakeKey = WakeKey::new(0x7475_726e_5f6e_6f74);
const SURFACE_NAME: &str = "turn notices";

static TURN_NOTICES_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &TURN_NOTICES_SPLIT,
    local: &LOCAL,
    wake_key: TURN_NOTICES_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME)),
    has_request,
    take_requests,
    set_loading: || set_load_state(TurnNoticesLoadState::Loading),
    set_failed: |stale| set_load_state(TurnNoticesLoadState::Failed { stale }),
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: None,
        on_retry_pending: None,
    },
};

fn install_hooks(_: &mut App, tx: &mut Tx) {
    install_split_hooks::<App>();
    set_load_state(TurnNoticesLoadState::Ready);
    if take_any_rendered() { tx.invalidate_memos_by_prefix(""); }
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("composer_guards", symbol = "turn_notices")]
    pub(super) async fn load_turn_notices_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_turn_notices_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
