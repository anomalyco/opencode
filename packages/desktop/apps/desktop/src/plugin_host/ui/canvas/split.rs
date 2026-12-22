//! Lazy WebAssembly code-splitting boundary (`#[rune::split("psychoscript", symbol = "plugin_canvas")]`) for `ui.canvas`
//! vector shape building, SVG path caching, and pointer/wheel event wiring.
//!
//! Under `all(target_arch = "wasm32", rune_wasm_split)`, `node_impl`, `trim_cache_impl`,
//! `estimated_bytes_impl` (under `perf-monitor`), `PATH_CACHE`, and `canvas`-exclusive
//! `rune::shape` builders live in the `psychoscript` chunk driven by the shared
//! `HookSplitDriver` (`HookMode::Retryable`, `StaleToast::Once`), requesting the `plugin_canvas`
//! entrypoint only when a plugin renders a `ui.canvas` node and keeping `app_bg.wasm` free of
//! static edges into `*_impl` or `PATH_CACHE`. Until installed, `trim_cache` returns `false`
//! and `estimated_bytes` returns `0`.
//!
//! The first unloaded `ui.canvas` render queues a single `App::later` pass (with reactive tracking
//! paused via `rune::tracked::Paused`) to drive `HookSplitSpec::poll` after `tick::setup` has
//! populated `App::waker`, so `ensure_waker` lazily attaches its coalesced `App::deliverer()`
//! waker with no scheduled poll system or edits to `plugin_host/feature.rs` or `engine.rs`
//! (matching `ui/dnd/split.rs`). When the `plugin_canvas` entrypoint finishes loading or transitions failure
//! state after a placeholder rendered, `invalidate_surfaces` bumps all plugin surface scopes,
//! touches `App::plugins`, and invalidates cached memos so the real canvas (or retry/reload card)
//! paints immediately. If all plugins stop or the engine is torn down before settling,
//! `cancel_unsettled` clears pending flags, disarms and resets `HookSplitDriver` (preserving
//! `Ready` and terminal `Failed { stale: true }`), and cancels `WAKE_KEY`. On native desktop and
//! unsplit `wasm32`, every entrypoint dispatches synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
mod imp {
    use rune::El;
    use rune_psychoscript::NodeArgs;

    #[cfg(feature = "perf-monitor")]
    use super::super::estimated_bytes_impl;
    use super::super::{node_impl, trim_cache_impl};

    #[inline]
    pub(in super::super) fn node(a: &mut NodeArgs) -> Result<El, String> { node_impl(a) }
    #[inline]
    pub(in super::super) fn trim_cache(clear_all: bool) -> bool { trim_cache_impl(clear_all) }
    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub(in super::super) fn estimated_bytes() -> usize { estimated_bytes_impl() }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::Cell;

    use opencode_i18n::t;
    use opencode_kernel::Slot;
    use opencode_ui::style::UI_SMALL;
    use opencode_ui::widgets;
    use rune::tracked::Paused;
    use rune::{El, Tracked, Tx, WakeKey, row, text};
    use rune_kit::ButtonVariant;
    use rune_psychoscript::NodeArgs;

    #[cfg(feature = "perf-monitor")]
    use super::super::estimated_bytes_impl;
    use super::super::{node_impl, trim_cache_impl};
    use crate::App;
    use crate::palette::{kit, pal};
    use crate::plugin_host::cx;
    use crate::plugin_host::runtime::engine;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"plg_cnv0"`, LSB `0`, disjoint from all other split keys).
    const WAKE_KEY: WakeKey = WakeKey::new(0x706c_675f_636e_7630);
    const SURFACE_NAME: &str = "the canvas";

    type NodeFn = fn(&mut NodeArgs) -> Result<El, String>;
    type TrimCacheFn = fn(bool) -> bool;
    #[cfg(feature = "perf-monitor")]
    type EstimatedBytesFn = fn() -> usize;

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();

    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static MODULE: Cell<Option<CanvasModule>> = const { Cell::new(None) };
        static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
        static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum BridgeState { #[default] Idle, Loading, Failed { stale: bool }, Ready }

    /// `Copy` vtable of plain function pointers installed when the `plugin_canvas` entrypoint loads.
    #[derive(Clone, Copy)]
    struct CanvasModule {
        node: NodeFn,
        trim_cache: TrimCacheFn,
        #[cfg(feature = "perf-monitor")]
        estimated_bytes: EstimatedBytesFn,
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: WAKE_KEY,
        load: load_boxed,
        poll_fn: drive_poll,
        register_host: || {},
        has_request,
        take_requests,
        set_loading,
        set_failed,
        on_close_discard: Some(reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                if changed && DEFERRED_RENDERED.get() { invalidate_surfaces(s, tx); }
            }),
            on_retry_pending: None,
        },
    };

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        MODULE.set(Some(CanvasModule {
            node: node_impl,
            trim_cache: trim_cache_impl,
            #[cfg(feature = "perf-monitor")]
            estimated_bytes: estimated_bytes_impl,
        }));
        clear_requests();
        STATE.set(BridgeState::Ready);
        if DEFERRED_RENDERED.replace(false) {
            invalidate_surfaces(s, tx);
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("psychoscript", symbol = "plugin_canvas")]
        pub(super) async fn load_plugin_canvas_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_plugin_canvas_module()) }
    fn clear_requests() { LOAD_REQ.set(false); RETRY_REQ.set(false); }
    fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }

    fn take_requests() -> (bool, bool) {
        let load = LOAD_REQ.replace(false);
        let retry = RETRY_REQ.replace(false);
        (load, retry)
    }

    fn set_loading() {
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            STATE.set(BridgeState::Loading);
        }
    }

    fn set_failed(stale: bool) {
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            STATE.set(BridgeState::Failed { stale });
        }
    }

    fn reset_on_close() {
        clear_requests();
        DEFERRED_RENDERED.set(false);
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            STATE.set(BridgeState::Idle);
        }
    }

    fn reset_unsettled_driver(s: &mut App) {
        if matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            return;
        }
        if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER) {
            driver.disarm();
            *driver = HookSplitDriver::default();
        }
    }

    fn cancel_unsettled(s: &mut App, tx: &mut Tx) {
        reset_on_close();
        reset_unsettled_driver(s);
        tx.cancel_wake(WAKE_KEY);
    }

    fn invalidate_surfaces(s: &App, tx: &mut Tx) {
        crate::plugin_host::bump_all_scopes();
        Tracked::touch(&s.plugins);
        invalidate_instant(tx);
    }

    fn has_running_plugin(s: &App) -> bool {
        engine::ready(s).is_some() && Tracked::untracked(&s.plugins).running().next().is_some()
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if MODULE.get().is_some() {
            tx.live_only();
            return false;
        }
        if !has_running_plugin(s) {
            cancel_unsettled(s, tx);
            tx.live_only();
            return false;
        }
        if !has_request() && STATE.get() != BridgeState::Loading {
            tx.live_only();
            return false;
        }
        SPEC.poll(s, tx)
    }

    fn request_load() {
        if STATE.get() != BridgeState::Idle || has_request() {
            return;
        }
        if cx::with_app(|app| {
            let _paused = Paused::new();
            app.later(Box::new(|s: &mut App, tx: &mut Tx| {
                if !drive_poll(s, tx) { tx.live_only(); }
            }));
        })
        .is_some()
        {
            LOAD_REQ.set(true);
        }
    }

    fn request_retry(s: &mut App, tx: &mut Tx) {
        if MODULE.get().is_some()
            || matches!(
                STATE.get(),
                BridgeState::Ready | BridgeState::Failed { stale: true } | BridgeState::Loading
            )
            || has_request()
        {
            tx.live_only();
            return;
        }
        if !has_running_plugin(s) {
            cancel_unsettled(s, tx);
            invalidate_surfaces(s, tx);
            return;
        }
        // Set both flags so `HookSplitSpec::poll` enters `load` if `DRIVER` was reset to `Idle`
        // or `retry` if `DRIVER` is in `Failed { stale: false }`; both clear unconditionally in
        // `take_requests`.
        LOAD_REQ.set(true);
        RETRY_REQ.set(true);
        STATE.set(BridgeState::Loading);
        DEFERRED_RENDERED.set(true);
        invalidate_surfaces(s, tx);
        let _polled = drive_poll(s, tx);
    }

    fn unloaded_card(dark: bool, state: BridgeState) -> El {
        let p = pal(dark);
        let base = row()
            .role("status")
            .w_full()
            .min_h(32.0)
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center()
            .radius(6.0)
            .fill(p.layer1)
            .border(0.5, p.border_muted)
            .border_layout();
        match state {
            BridgeState::Failed { stale } => {
                let k = kit(&p);
                let action = if stale {
                    widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                        .on_press(|s: &mut App, tx: &mut Tx| {
                            tx.instant();
                            reload_or_toast(s, SURFACE_NAME);
                        })
                        .build(&k)
                        .key("plugin-canvas-reload")
                } else {
                    widgets::button(t!("common.retry"), ButtonVariant::Neutral)
                        .on_press(request_retry)
                        .build(&k)
                        .key("plugin-canvas-retry")
                };
                base.child(
                    text(t!("common.requestFailed"))
                        .key("plugin-canvas-status")
                        .font(UI_SMALL)
                        .color(p.muted)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .child(action)
            }
            BridgeState::Idle | BridgeState::Loading | BridgeState::Ready => base.child(
                text(t!("common.loading"))
                    .key("plugin-canvas-status")
                    .font(UI_SMALL)
                    .color(p.faint)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            ),
        }
    }

    pub(in super::super) fn node(a: &mut NodeArgs) -> Result<El, String> {
        if let Some(m) = MODULE.get() {
            return (m.node)(a);
        }
        DEFERRED_RENDERED.set(true);
        request_load();
        Ok(unloaded_card(a.dark(), STATE.get()))
    }

    pub(in super::super) fn trim_cache(clear_all: bool) -> bool {
        MODULE.get().is_some_and(|m| (m.trim_cache)(clear_all))
    }

    #[cfg(feature = "perf-monitor")]
    pub(in super::super) fn estimated_bytes() -> usize {
        MODULE.get().map_or(0, |m| (m.estimated_bytes)())
    }
}

#[cfg(feature = "perf-monitor")]
pub(super) use imp::estimated_bytes;
pub(super) use imp::{node, trim_cache};
