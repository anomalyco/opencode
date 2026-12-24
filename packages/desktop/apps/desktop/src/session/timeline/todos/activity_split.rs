//! Lazy WebAssembly code-splitting boundary (`#[rune::split("activity_rows")]`) for
//! `session_view`'s timeline activity event rows (`activity/event_row.rs` rendering bodies and
//! `activity/shell_event.rs`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tx, WakeKey, Waker};
use session_view::activity::event_row::ActivityRowsLoadState;
use session_view::diagram::DetailsSplitBridge;

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"act_rowp"`, LSB `0`).
const ACTIVITY_ROWS_WAKE_KEY: WakeKey = WakeKey::new(0x6163_745f_726f_7770);
const SURFACE_NAME: &str = "activity rows";

static ACTIVITY_ROWS_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &ACTIVITY_ROWS_SPLIT,
    local: &LOCAL,
    wake_key: ACTIVITY_ROWS_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || {
        DetailsSplitBridge::activity_rows_register_host::<App>(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME));
    },
    has_request: DetailsSplitBridge::activity_rows_has_request,
    take_requests: DetailsSplitBridge::activity_rows_take_requests,
    set_loading: || DetailsSplitBridge::activity_rows_set_state(ActivityRowsLoadState::Loading),
    set_failed: |stale| DetailsSplitBridge::activity_rows_set_state(ActivityRowsLoadState::Failed { stale }),
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: None,
        on_retry_pending: None,
    },
};

fn install_hooks(_: &mut App, tx: &mut Tx) {
    let deferred = DetailsSplitBridge::activity_rows_install::<App>();
    DetailsSplitBridge::activity_rows_set_state(ActivityRowsLoadState::Ready);
    if deferred { tx.invalidate_memos_by_prefix(""); }
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("activity_rows")]
    pub(super) async fn load_activity_rows_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_activity_rows_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
