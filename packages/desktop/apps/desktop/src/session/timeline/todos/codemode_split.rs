//! Lazy WebAssembly code-splitting boundary (`#[rune::split("codemode_tools")]`) for
//! `session_view::tools::{codemode, execute}` (including `execute/{plan,viewable}`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::tools::codemode::{
    CodemodeLoadState, has_request, install_split_hooks, register_host, set_load_state,
    take_requests,
};

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"codemod0"`, LSB `0`).
const CODEMODE_TOOLS_WAKE_KEY: WakeKey = WakeKey::new(0x636f_6465_6d6f_6430);
const SURFACE_NAME: &str = "Code Mode tools";

static CODEMODE_TOOLS_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &CODEMODE_TOOLS_SPLIT,
    local: &LOCAL,
    wake_key: CODEMODE_TOOLS_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME)),
    has_request,
    take_requests,
    set_loading: || set_load_state(CodemodeLoadState::Loading),
    set_failed: |stale| set_load_state(CodemodeLoadState::Failed { stale }),
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: None,
        on_retry_pending: None,
    },
};

fn install_hooks(s: &mut App, tx: &mut Tx) {
    let details_missed = install_split_hooks::<App>();
    set_load_state(CodemodeLoadState::Ready);
    if details_missed && session_view::tools::details_open(s) {
        Tracked::touch(&s.timeline_fx.expanded);
    }
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("codemode_tools")]
    pub(super) async fn load_codemode_tools_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_codemode_tools_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
