//! Desktop host facade for `opencode-feature-plugin-boot` (`features/plugin-boot`).
//!
//! Plugin discovery, staged startup (first screen before first frame, dormant records, and
//! one-per-turn deferred loading), plugin folder scanning, on-demand adoption, and watcher state
//! transitions live in `opencode-feature-plugin-boot` behind
//! [`opencode_feature_plugin_boot::host::PluginBootHost`]; this facade and [`adapter`] keep
//! `PLUGIN_ROOT_WATCHER` slot ownership, deferred window-thread delivery callbacks, and every
//! external `plugin_host::runtime::boot::*` path and signature unchanged.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod adapter;

#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_plugin_boot::watch_core;
use opencode_feature_plugin_boot::{core, later};
use opencode_plugin_runtime::dormant::{Record, Wait};
use opencode_plugin_runtime::sources::Found;
use rune::{KeyEvent, Tx, Waker};

pub(crate) use adapter::PLUGIN_ROOT_WATCHER;
#[cfg(target_os = "macos")]
pub(super) use adapter::start_deferred_app_half;
pub(super) use adapter::{background, save_record};
#[cfg(target_arch = "wasm32")]
pub(crate) use opencode_feature_plugin_boot::page_later::PageLater;
pub(crate) use opencode_plugin_runtime::boot::Boot;

use super::engine::ErasedCompiled;
use crate::App;

/// Compatibility shim preserving `boot::watch::estimated_bytes` for `shell/perf/breakdown`
/// (also attributing queued split-load requests on split `wasm32` while unloaded).
#[cfg(feature = "perf-monitor")]
pub(crate) mod watch {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) use super::adapter::watch_estimated_bytes as estimated_bytes;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) fn estimated_bytes(app: &super::App) -> usize {
        super::adapter::watch_estimated_bytes(app).saturating_add(super::later::split_pending_estimated_bytes())
    }
}

/// Starts a single built-in plugin synchronously on `app` when not yet running (used by
/// standalone storybook stages, which construct a fresh `App` without booting every plugin).
pub fn boot_builtin(app: &mut App, id: &str) {
    core::boot_builtin(app, id);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::ensure_waker(app);
}

/// Discovers and starts the plugins once the window's waker exists (`--no-plugins` skips it).
pub fn setup(app: &mut App, waker: Waker) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let split_waker = waker.clone();
    core::setup(app, waker);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::setup_waker(app, split_waker);
}

/// Puts queued built-ins with a matching record to sleep after the first frame (or on first key).
pub fn doze_owed(app: &mut App) {
    core::doze_owed(app);
}

/// Starts deferred built-ins and the off-thread plugin folder scan once the first frame is up.
pub fn first_frame(app: &mut App) -> bool {
    core::first_frame(app)
}

/// Ensures plugin `id` is running now when it is an eligible dormant or deferred plugin.
pub fn ensure_plugin_running(app: &mut App, id: &str) -> bool {
    later::ensure_plugin_running(app, id)
}

/// Whether any listed or non-disabled deferred plugin offers a More-drawer narrow view.
pub fn has_more_mobile_views(app: &App) -> bool {
    later::has_more_mobile_views(app)
}

/// Wakes only the top-bar narrow tab owner and any active narrow panel owner on `Route::Session`.
pub fn wake_narrow_tab_panels(app: &mut App) {
    later::wake_narrow_tab_panels(app);
}

pub(in crate::plugin_host) fn adopt_later_for_command(app: &mut App, id: &str) {
    later::adopt_later_for_command(app, id);
}

pub(in crate::plugin_host) fn adopt_later_for_key(app: &mut App, ev: &KeyEvent, tx: &Tx) {
    later::adopt_later_for_key(app, ev, tx);
}

pub(in crate::plugin_host) fn adopt_later_for_panel_key(app: &mut App, ev: &KeyEvent, tx: &Tx) {
    later::adopt_later_for_panel_key(app, ev, tx);
}

pub(in crate::plugin_host) fn adopt_later_for_mcp(app: &mut App, tool_name: &str) {
    later::adopt_later_for_mcp(app, tool_name);
}

pub(in crate::plugin_host) fn adopt_later_for_menu(app: &mut App, key: &str) {
    later::adopt_later_for_menu(app, key);
}

pub(in crate::plugin_host) fn adopt_later_id(app: &mut App, id: &str) -> bool {
    later::adopt_later_id(app, id)
}

pub(in crate::plugin_host) fn adopt_later_kinds(app: &mut App, kinds: &[&str]) -> bool {
    later::adopt_later_kinds(app, kinds)
}

pub(in crate::plugin_host) fn adopt_later_mobile_panels(app: &mut App) -> bool {
    later::adopt_later_mobile_panels(app)
}

pub(in crate::plugin_host) fn adopt_later_signal(app: &mut App, signal: &str) -> bool {
    later::adopt_later_signal(app, signal)
}

pub(super) fn adopt_asked_later(app: &mut App, asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool {
    later::adopt_asked_later(app, asked, tx)
}

pub(super) fn adopt_later_for_session(app: &mut App, session: &str) {
    later::adopt_later_for_session(app, session);
}

pub(super) fn has_ready_asked(app: &App) -> bool {
    later::has_ready_asked(app)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn merge_fresh_dormant_records(app: &mut App) {
    later::merge_fresh_dormant_records(app);
}

#[cfg(target_arch = "wasm32")]
pub(super) fn resume_page_later(app: &App) {
    core::resume_page_later(app);
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll_root_watcher(app: &mut App) -> bool {
    watch_core::poll_root_watcher(app)
}

pub(super) fn adopt_one(
    app: &mut App,
    found: Found,
    record: Option<Record>,
    precompiled: Option<ErasedCompiled>,
) {
    core::adopt_one(app, found, record, precompiled);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy {
    use std::cell::Cell;
    use opencode_kernel::Slot;
    use rune::{Tracked, Tx, WakeKey, Waker};
    use super::later;
    use crate::App;
    use crate::surfaces::split::hook_driver::{HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec};
    use crate::surfaces::split::wake_app;

    /// Unique even ASCII `WakeKey` (`b"plg_boot"`, LSB `0`, disjoint from all other split wake keys).
    const PLUGIN_BOOT_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x706c_675f_626f_6f74);
    static PLUGIN_BOOT_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static HOST_REGISTERED: Cell<bool> = const { Cell::new(false) };
    }
    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &PLUGIN_BOOT_SPLIT,
        local: &LOCAL,
        wake_key: PLUGIN_BOOT_SPLIT_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || { HOST_REGISTERED.with(|cell| cell.set(true)); later::register_split_wake(|| SPEC.wake()); },
        has_request: later::has_split_request,
        take_requests: || (later::take_split_request(), false),
        set_loading: || {},
        set_failed: |_| later::mark_split_failed(),
        on_close_discard: None,
        mode: HookMode::SilentSettle,
    };

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        if later::install_split_hooks(s, tx) { tx.instant(); wake_app(s); }
    }
    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;
        #[rune::split("plugin_boot")]
        pub(super) async fn load_plugin_boot_module() -> HookModule { HookModule(install_hooks) }
    }
    fn load_boxed() -> HookFuture { Box::pin(loader::load_plugin_boot_module()) }
    fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }
    pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
    pub(super) fn ensure_waker(s: &mut App) {
        if later::is_split_settled() || !later::has_split_request() || HOST_REGISTERED.with(Cell::get) { return; }
        let waker = Tracked::untracked(&s.waker).clone();
        if let Some(waker) = waker { SPEC.setup_waker(s, waker); }
    }
}
