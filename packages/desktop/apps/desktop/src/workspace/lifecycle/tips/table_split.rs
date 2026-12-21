//! Lazy WebAssembly code-splitting boundary (`#[rune::split("table_fmt")]`) for `session-view`'s
//! GFM pipe-table formatter (`table_fmt.rs`, `active_stream.rs`, `open_table.rs`, and the 4-slot
//! streaming cache in `stream_cache.rs`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::{KernelBuilder, Slot};
use rune::{Tx, WakeKey};
use session_view::diagram::DetailsSplitBridge;

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec,
    invalidate_instant,
};
use crate::surfaces::split::wake_app;

/// Even static wake key (`"tablefmt"`; `cold_pack.rs` reserves odd keys via `hash | 1`).
const TABLE_FMT_WAKE_KEY: WakeKey = WakeKey::new(0x7461_626c_6566_6d74);

static TABLE_FMT_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &TABLE_FMT_SPLIT,
    local: &LOCAL,
    wake_key: TABLE_FMT_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || DetailsSplitBridge::register_table_fmt_wake(|| SPEC.wake()),
    has_request: DetailsSplitBridge::has_table_fmt_request,
    take_requests: || (DetailsSplitBridge::take_table_fmt_request(), false),
    set_loading: DetailsSplitBridge::mark_table_fmt_loading,
    set_failed: |_| DetailsSplitBridge::mark_table_fmt_failed(),
    on_close_discard: None,
    mode: HookMode::SilentSettle,
};

fn install_hooks(s: &mut App, tx: &mut Tx) {
    DetailsSplitBridge::install_table_fmt_hooks();
    if DetailsSplitBridge::take_table_fmt_deferred() {
        invalidate_instant(tx);
        wake_app(s);
    }
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("table_fmt")]
    pub(super) async fn load_table_fmt_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_table_fmt_module()) }

/// Registers the one-time window setup hook that wires `session-view`'s `table_fmt` request wake
/// onto `App::deliverer()`.
pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.add_setup("table_fmt.split_waker", |s, w| SPEC.setup_waker(s, w));
}

/// Advances the lazy `table_fmt` split load, returning `true` only when the hooks just finished
/// installing so Rune rebuilds any tables rendered via the borrowed fallback.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }
