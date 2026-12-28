//! Lazy WebAssembly code-splitting boundary (`#[rune::split("disclosure_motion")]`) for
//! `session_view::disclosure::ops` transitions, spring sweeps, tail anchoring, and timer polling.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tx, WakeKey, Waker};
use session_view::diagram::DetailsSplitBridge;

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
};

/// Unique even ASCII `WakeKey` (`b"disc_mt0"`, LSB `0`).
const DISCLOSURE_MOTION_WAKE_KEY: WakeKey = WakeKey::new(0x6469_7363_5f6d_7430);
const SURFACE_NAME: &str = "timeline disclosures";

static DISCLOSURE_MOTION_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &DISCLOSURE_MOTION_SPLIT,
    local: &LOCAL,
    wake_key: DISCLOSURE_MOTION_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || DetailsSplitBridge::disclosure_motion_register_wake(|| SPEC.wake()),
    has_request: DetailsSplitBridge::disclosure_motion_has_request,
    take_requests: DetailsSplitBridge::disclosure_motion_take_requests,
    set_loading: DetailsSplitBridge::disclosure_motion_set_loading,
    set_failed: DetailsSplitBridge::disclosure_motion_set_failed,
    on_close_discard: Some(DetailsSplitBridge::disclosure_motion_reset_on_close),
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: None,
        on_retry_pending: None,
    },
};

fn install_hooks(s: &mut App, tx: &mut Tx) {
    let replayed = DetailsSplitBridge::disclosure_motion_install::<App>(s, tx);
    tx.invalidate_memos_by_prefix("");
    if !replayed {
        tx.instant();
    }
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("disclosure_motion")]
    pub(super) async fn load_disclosure_motion_module() -> HookModule {
        HookModule(install_hooks)
    }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_disclosure_motion_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    DetailsSplitBridge::disclosure_motion_open();
    SPEC.setup_waker(s, waker);
}

/// Clears buffered disclosure presses and disarms split timers on window close.
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
