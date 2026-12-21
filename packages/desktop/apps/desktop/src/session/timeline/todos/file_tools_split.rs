//! Lazy WebAssembly code-splitting boundary (`#[rune::split("file_tools")]`) for `session_view`'s
//! file, fallback, and script tool-card renderers.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tx, WakeKey, Waker};
use session_view::diagram::DetailsSplitBridge;

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    invalidate_instant, reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"file_top"`, LSB `0`).
const FILE_TOOLS_WAKE_KEY: WakeKey = WakeKey::new(0x6669_6c65_5f74_6f70);
const SURFACE_NAME: &str = "file changes";

static FILE_TOOLS_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &FILE_TOOLS_SPLIT,
    local: &LOCAL,
    wake_key: FILE_TOOLS_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || {
        DetailsSplitBridge::register_file_tools_host::<App>(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME));
    },
    has_request: DetailsSplitBridge::has_file_tools_request,
    take_requests: DetailsSplitBridge::take_file_tools_requests,
    set_loading: DetailsSplitBridge::set_file_tools_loading,
    set_failed: DetailsSplitBridge::set_file_tools_failed,
    on_close_discard: Some(|| { let _discarded = DetailsSplitBridge::take_file_tools_deferred(); }),
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: Some(|_, tx, changed| {
            if changed && DetailsSplitBridge::has_file_tools_deferred() { invalidate_instant(tx); }
        }),
        on_retry_pending: None,
    },
};

fn install_hooks(_: &mut App, tx: &mut Tx) {
    let deferred = DetailsSplitBridge::install_file_tools_hooks::<App>();
    DetailsSplitBridge::set_file_tools_ready();
    if deferred { tx.invalidate_memos_by_prefix(""); }
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("file_tools")]
    pub(super) async fn load_file_tools_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_file_tools_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
