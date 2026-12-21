//! Lazy WebAssembly code-splitting boundary (`#[rune::split("theme_catalog")]`) for
//! `opencode_ui::themes`'s non-default catalog (`BUNDLED_HEADERS`, `themes.json` fetch/parser,
//! `serde_json` token overlaying, `contrast`, and `default_oc2::{base_value, oc2_json}`) and
//! `opencode_plugin_runtime::theme`'s custom/plugin variant resolver (`resolve`, `v1`, `color`,
//! `tokens`).
//!
//! Hosted in `SettingsFeature::register` via `#[path = "theme_split.rs"]` from `feature.rs` and
//! compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds execute the catalog eagerly with zero hook indirection. Reuses the shared
//! [`HookSplitDriver`] (`HookMode::Retryable`, `StaleToast::Once`) with `0` new `App` fields and
//! no per-frame poll system; default `oc-2` Frame-0 startup never requests or allocates this slot.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use opencode_ui::themes::split_bridge;
use rune::{Tx, WakeKey, Waker};

use crate::App;
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
};

/// Unique even ASCII `WakeKey` (`b"thm_cat0"`, LSB `0`, disjoint from all other split wake keys).
const THEME_CATALOG_WAKE_KEY: WakeKey = WakeKey::new(0x7468_6d5f_6361_7430);
const SURFACE_NAME: &str = "themes";

static THEME_CATALOG_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &THEME_CATALOG_SPLIT,
    local: &LOCAL,
    wake_key: THEME_CATALOG_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || split_bridge::register_host(|| SPEC.wake()),
    has_request: split_bridge::has_request,
    take_requests: split_bridge::take_requests,
    set_loading: split_bridge::set_loading,
    set_failed: split_bridge::set_failed,
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: None,
        on_retry_pending: None,
    },
};

/// Installs `opencode_plugin_runtime::theme` and `opencode_ui::themes`'s hook tables, replays any
/// plugin themes deferred before `theme_catalog` loaded so queued active-theme selection sees them,
/// and replays queued catalog mutations without clearing unrelated app-wide memos (callers key
/// directly on `themes::active()` and `themes::generation()`).
fn install_hooks(app: &mut App, tx: &mut Tx) {
    opencode_plugin_runtime::theme::install_resolve_hook();
    crate::plugin_host::contrib::flush_deferred_themes(app);
    if split_bridge::install_hooks() {
        tx.instant();
    }
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("theme_catalog")]
    pub(super) async fn load_theme_catalog_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_theme_catalog_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
