//! Lazy WebAssembly code-splitting boundary (`#[rune::split("timeline_jump")]`) for
//! `session_view::jump::{controls, glide, styles}` overlays and active `session_view::copied`
//! tick transitions.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::TimelineHost;
use session_view::diagram::DetailsSplitBridge;

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"tl_jumpp"`, LSB `0`).
const TIMELINE_JUMP_WAKE_KEY: WakeKey = WakeKey::new(0x746c_5f6a_756d_7070);
const SURFACE_NAME: &str = "Jump to latest";

static TIMELINE_JUMP_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &TIMELINE_JUMP_SPLIT,
    local: &LOCAL,
    wake_key: TIMELINE_JUMP_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || {
        DetailsSplitBridge::timeline_jump_register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME));
    },
    has_request: DetailsSplitBridge::timeline_jump_has_request,
    take_requests: DetailsSplitBridge::timeline_jump_take_requests,
    set_loading: DetailsSplitBridge::timeline_jump_set_loading,
    set_failed: DetailsSplitBridge::timeline_jump_set_failed,
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: Some(|s, tx, changed| {
            if changed && DetailsSplitBridge::timeline_jump_has_deferred() {
                refresh_jump_regions(s, tx);
                if !Tracked::untracked(&s.timeline_fx.ends).has_gliding() { tx.instant(); }
            }
        }),
        on_retry_pending: None,
    },
};

fn refresh_jump_regions(s: &App, tx: &mut Tx) {
    tx.invalidate_memos_by_prefix("");
    if let Some(shown) = TimelineHost::displayed_session_id(s) {
        let _refreshed = crate::view::invalidate_session_jump_controls_for(s, shown);
    }
}

fn install_hooks(s: &mut App, tx: &mut Tx) {
    let (needs_repaint, started_glide) = DetailsSplitBridge::timeline_jump_install::<App>(s, tx);
    DetailsSplitBridge::timeline_jump_set_ready();
    if needs_repaint { refresh_jump_regions(s, tx); }
    if !started_glide && !Tracked::untracked(&s.timeline_fx.ends).has_gliding() { tx.instant(); }
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("timeline_jump")]
    pub(super) async fn load_timeline_jump_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_timeline_jump_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
