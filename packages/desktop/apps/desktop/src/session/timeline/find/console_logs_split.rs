//! Lazy WebAssembly code-splitting boundary (`#[rune::split("console_logs")]`) for `session_view`'s
//! virtualized console log chunker, expanded/large console cards (`tools/console/open_card.rs`),
//! background-shell `event_open` / `shell_console` view, and folded shell-command slot metrics.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::diagram::DetailsSplitBridge;

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    invalidate_instant, reload_or_toast,
};

/// Unique even ASCII `WakeKey` (`b"con_logp"`, LSB `0`).
const CONSOLE_LOGS_WAKE_KEY: WakeKey = WakeKey::new(0x636f_6e5f_6c6f_6770);
const SURFACE_NAME: &str = "console logs";

static CONSOLE_LOGS_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &CONSOLE_LOGS_SPLIT,
    local: &LOCAL,
    wake_key: CONSOLE_LOGS_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || {
        DetailsSplitBridge::console_logs_register_host::<App>(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME));
    },
    has_request: DetailsSplitBridge::console_logs_has_request,
    take_requests: DetailsSplitBridge::console_logs_take_requests,
    set_loading: DetailsSplitBridge::console_logs_set_loading,
    set_failed: DetailsSplitBridge::console_logs_set_failed,
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::OnFlag(DetailsSplitBridge::console_logs_take_stale_toast),
        on_failed: Some(|_, tx, changed| {
            if changed && DetailsSplitBridge::console_logs_has_deferred() { invalidate_instant(tx); }
        }),
        on_retry_pending: None,
    },
};

fn install_hooks(s: &mut App, tx: &mut Tx) {
    DetailsSplitBridge::console_logs_install_shell_notice::<App>();
    DetailsSplitBridge::console_logs_install_slot();
    DetailsSplitBridge::console_logs_install_open_card::<App>();
    let (deferred, deferred_event_open) = DetailsSplitBridge::console_logs_install_log::<App>();
    DetailsSplitBridge::console_logs_set_ready();
    if deferred_event_open { Tracked::touch(&s.timeline_fx.expanded); }
    if deferred { tx.invalidate_memos_by_prefix(""); }
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("console_logs")]
    pub(super) async fn load_console_logs_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_console_logs_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
