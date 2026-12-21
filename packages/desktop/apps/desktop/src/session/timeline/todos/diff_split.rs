//! Lazy WebAssembly code-splitting boundary (`#[rune::split("diff_render")]`) for
//! `session_view`'s inline diff renderer, diff preparation cache, and turn-diff card view.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tx, WakeKey, Waker};
use session_view::diagram::DetailsSplitBridge;
use session_view::turn_diff::DiffRenderLoadState;

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"diff_rnd"`, LSB `0`).
const DIFF_RENDER_WAKE_KEY: WakeKey = WakeKey::new(0x6469_6666_5f72_6e64);
const SURFACE_NAME: &str = "Diff view";

static DIFF_RENDER_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &DIFF_RENDER_SPLIT,
    local: &LOCAL,
    wake_key: DIFF_RENDER_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || {
        DetailsSplitBridge::register_diff_render_host::<App>(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME));
    },
    has_request: DetailsSplitBridge::has_diff_render_request,
    take_requests: DetailsSplitBridge::take_diff_render_requests,
    set_loading: || DetailsSplitBridge::set_diff_render_state(DiffRenderLoadState::Loading),
    set_failed: |stale| DetailsSplitBridge::set_diff_render_state(DiffRenderLoadState::Failed { stale }),
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: None,
        on_retry_pending: None,
    },
};

fn install_hooks(_: &mut App, tx: &mut Tx) {
    DetailsSplitBridge::install_diff_cache_hooks();
    DetailsSplitBridge::install_diff_render_hooks();
    let deferred = DetailsSplitBridge::install_turn_diff_hooks::<App>();
    DetailsSplitBridge::set_diff_render_state(DiffRenderLoadState::Ready);
    if deferred { tx.invalidate_memos_by_prefix(""); }
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("diff_render")]
    pub(super) async fn load_diff_render_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_diff_render_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
