//! Lazy WebAssembly code-splitting boundary (`#[rune::split("psychoscript", symbol = "plugin_split_pane")]`) for
//! `ui.splitPane` (`SplitLive` drag handles, `SplitDragState` transitions, pointer drag / keyboard
//! resize handlers, and the repo's sole call to `rune_kit::headless::split_drag::step_key`).
//!
//! Under `all(target_arch = "wasm32", rune_wasm_split)`, `node_impl`, `dep_version_inner`,
//! `clear_plugin_impl`, `SplitPaneRuntime` interaction methods, and `split_drag::step_key` live in
//! the `psychoscript` chunk driven by the shared `HookSplitDriver` (`HookMode::Retryable`,
//! `StaleToast::Once`), requesting the `plugin_split_pane` entrypoint only when a plugin renders
//! `ui.splitPane`. Otherwise, `dep_version_impl` returns `0`, and `clear_plugin` is a no-op with zero
//! static edges into `node_impl`, `dep_version_inner`, `clear_plugin_impl`, or `step_key`.
//!
//! The first unloaded `ui.splitPane` render queues a single `App::later` pass (with reactive
//! tracking paused via `rune::tracked::Paused`) to drive `HookSplitSpec::poll` after `tick::setup`
//! has populated `App::waker`, so `ensure_waker` lazily attaches its coalesced `App::deliverer()`
//! waker with no scheduled poll system or edits to `plugin_host/feature.rs` or `engine.rs`
//! (matching `ui/canvas/split.rs` and `ui/widgets/split.rs`). When the `plugin_split_pane` entrypoint finishes
//! loading or transitions failure state after a placeholder rendered, `invalidate_surfaces` bumps
//! all plugin surface scopes, touches `App::plugins`, and invalidates cached memos so the real
//! split pane (or retry/reload card) paints immediately. If all plugins stop or the engine is torn
//! down before settling, `cancel_unsettled` clears pending flags, disarms and resets
//! `HookSplitDriver` (preserving `Ready` and terminal `Failed { stale: true }`), and cancels
//! `WAKE_KEY`. On native desktop and unsplit `wasm32`, every entrypoint dispatches synchronously
//! in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
mod imp {
    use rune::El;
    use rune_psychoscript::NodeArgs;

    use super::super::{clear_plugin_impl, dep_version_inner, node_impl};
    use crate::App;

    #[inline]
    pub(in super::super) fn node(a: &mut NodeArgs) -> Result<El, String> { node_impl(a) }
    #[inline]
    pub(in super::super) fn dep_version(app: &App, full_key: &str) -> u64 { dep_version_inner(app, full_key) }
    #[inline]
    pub(in super::super) fn clear_plugin(app: &mut App, plugin: &str) { clear_plugin_impl(app, plugin); }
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

    use super::super::{clear_plugin_impl, dep_version_inner, node_impl};
    use crate::App;
    use crate::palette::{kit, pal};
    use crate::plugin_host::cx;
    use crate::plugin_host::runtime::engine;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"plg_spl0"`, LSB `0`, disjoint from all other split keys).
    const WAKE_KEY: WakeKey = WakeKey::new(0x706c_675f_7370_6c30);
    const SURFACE_NAME: &str = "the split pane";

    type NodeFn = fn(&mut NodeArgs) -> Result<El, String>;
    type DepVersionFn = fn(&App, &str) -> u64;
    type ClearPluginFn = fn(&mut App, &str);

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();

    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static MODULE: Cell<Option<SplitPaneModule>> = const { Cell::new(None) };
        static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
        static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BridgeState { Idle, Loading, Failed { stale: bool }, Ready }

    /// `Copy` vtable of plain function pointers installed when the `plugin_split_pane` entrypoint loads.
    #[derive(Clone, Copy)]
    struct SplitPaneModule {
        node: NodeFn,
        dep_version: DepVersionFn,
        clear_plugin: ClearPluginFn,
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
        on_close_discard: None,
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
        MODULE.set(Some(SplitPaneModule {
            node: node_impl,
            dep_version: dep_version_inner,
            clear_plugin: clear_plugin_impl,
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

        #[rune::split("psychoscript", symbol = "plugin_split_pane")]
        pub(super) async fn load_plugin_split_pane_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_plugin_split_pane_module()) }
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

    fn cancel_unsettled(s: &mut App, tx: &mut Tx) {
        clear_requests();
        DEFERRED_RENDERED.set(false);
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            STATE.set(BridgeState::Idle);
            if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER) {
                driver.disarm();
                *driver = HookSplitDriver::default();
            }
        }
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
                        .key("plugin-split-pane-reload")
                } else {
                    widgets::button(t!("common.retry"), ButtonVariant::Neutral)
                        .on_press(request_retry)
                        .build(&k)
                        .key("plugin-split-pane-retry")
                };
                base.child(
                    text(t!("common.requestFailed"))
                        .key("plugin-split-pane-status")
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
                    .key("plugin-split-pane-status")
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

    pub(in super::super) fn dep_version(app: &App, full_key: &str) -> u64 {
        MODULE.get().map_or(0, |m| (m.dep_version)(app, full_key))
    }

    pub(in super::super) fn clear_plugin(app: &mut App, plugin: &str) {
        if let Some(m) = MODULE.get() {
            (m.clear_plugin)(app, plugin);
        }
    }
}

pub(super) use imp::{clear_plugin, dep_version, node};
