//! Lazy WebAssembly code-splitting boundary (`#[rune::split("genui")]`) for
//! `session_view::genui` (outline splitting, Find indexing, reply rendering, standalone
//! `ui.genUi` rendering, and `genui::inline`) together with `crates/rune-parts`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::genui::{
    GenuiLoadState, has_deferred, has_request, install_split_hooks, register_host, set_load_state,
    take_deferred, take_deferred_find, take_requests,
};

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    invalidate_instant, reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"genui_\0\0"`, LSB `0`).
const GENUI_WAKE_KEY: WakeKey = WakeKey::new(0x6765_6e75_695f_0000);
const SURFACE_NAME: &str = "interactive outlines";

static GENUI_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &GENUI_SPLIT,
    local: &LOCAL,
    wake_key: GENUI_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME)),
    has_request,
    take_requests,
    set_loading: || set_load_state(GenuiLoadState::Loading),
    set_failed: |stale| set_load_state(GenuiLoadState::Failed { stale }),
    on_close_discard: Some(|| { let _discarded = take_deferred_find(); }),
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: Some(|_, tx, changed| { if changed && has_deferred() { invalidate_instant(tx); } }),
        on_retry_pending: None,
    },
};

/// Forces Find's `sync_session` to cancel workers, retire cached results, and rescan once
/// `genui` hooks are installed, without calling into or loading the `find` split chunk.
fn invalidate_deferred_find(s: &mut App, tx: &mut Tx) {
    if !take_deferred_find() { return; }
    let stale_id = Tracked::id(&s.transcripts).wrapping_sub(1);
    let has_open_query = s.kernel.slots.try_untracked(&crate::find::FIND).is_some_and(|f| {
        matches!(f.state, crate::find::State::Open(_)) && !f.input.text.trim().is_empty()
    });
    if !has_open_query { return; }
    if let Some(f) = s.kernel.slots.try_get_mut(&crate::find::FIND)
        && let crate::find::State::Open(open) = &mut f.state
    {
        open.source_id = stale_id;
    }
    tx.request_poll();
}

fn install_hooks(s: &mut App, tx: &mut Tx) {
    install_split_hooks::<App>();
    set_load_state(GenuiLoadState::Ready);
    if take_deferred() { tx.invalidate_memos_by_prefix(""); }
    invalidate_deferred_find(s, tx);
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("genui")]
    pub(super) async fn load_genui_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_genui_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(crate) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(crate) fn on_close(s: &mut App) { SPEC.on_close(s); }
