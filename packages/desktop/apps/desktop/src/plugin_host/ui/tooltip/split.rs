//! Lazy WebAssembly code-splitting boundary (`#[rune::split("psychoscript", symbol = "plugin_tooltip")]`) for rich
//! `ui.tooltip(props, { trigger, content })` host nodes, the [`super::step`] visibility machine,
//! and the floating `PLUGIN_TOP` tooltip card overlay.
//!
//! Under `all(target_arch = "wasm32", rune_wasm_split)`, `node_impl`, `overlay_body`,
//! `on_key_body`, `poll_body`, `clear_plugin_impl`, `dep_version_impl`, `slot_version_any_impl`,
//! `step`, and `build_card` live in the `psychoscript` chunk, driven by the shared
//! `HookSplitDriver` (`HookMode::Retryable`, `StaleToast::Once`), requesting the
//! `plugin_tooltip` entrypoint only when an enabled `ui.tooltip` with content renders; otherwise
//! `overlay_impl` returns empty,
//! `on_key_impl` and `poll_impl` return `false`, `clear_plugin` is a no-op, and `dep_version` /
//! `slot_version_any` return `0` with zero static edges into the split implementation.
//!
//! While unloaded, `node` consumes tooltip-owned props so Rune's trailing prop pass does not apply
//! them onto the bare trigger, renders `trigger` directly (never replacing it with a loading box),
//! and queues a single `App::later` pass (with reactive tracking paused via
//! `rune::tracked::Paused`) to drive `HookSplitSpec::poll` after `tick::setup` populates
//! `App::waker`. `ensure_waker` lazily attaches its coalesced `App::deliverer()` waker with no
//! scheduled poll system or edits to `plugin_host/feature.rs` or `engine.rs` (matching
//! `ui/widgets/split.rs` and `ui/canvas/split.rs`). When the `plugin_tooltip` entrypoint finishes loading after a
//! deferred render, `install_hooks` touches `TOOLTIP` and invalidates plugin surfaces so the live
//! tooltip anchor and overlay activate immediately. Enabled unloaded tooltips with content
//! chain a passive zero-capture `BoolHandler` observer directly onto `trigger` across all
//! unloaded states (no `el().child(...)` wrapper, preserving layout and any existing hover
//! handler) so transient load failures keep rendering `trigger` cleanly without spinning
//! retries under a stationary pointer and retry only after a genuine new pointer enter;
//! stale-build failures remain terminal (`StaleToast::Once`). If all plugins stop or the engine is torn down
//! before settling, `cancel_unsettled` clears pending flags, disarms and resets `HookSplitDriver`
//! (preserving `Ready` and terminal `Failed { stale: true }`), and cancels `WAKE_KEY`. On native
//! desktop and unsplit `wasm32`, every entrypoint dispatches synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
mod imp {
    use rune::{El, KeyEvent, Tx};
    use rune_psychoscript::NodeArgs;

    use super::super::{
        clear_plugin_impl, dep_version_impl, node_impl, on_key_body, overlay_body, poll_body,
        slot_version_any_impl,
    };
    use crate::App;
    use crate::palette::Pal;

    #[inline]
    pub(in super::super) fn node(a: &mut NodeArgs) -> Result<El, String> { node_impl(a) }
    #[inline]
    pub(in super::super) fn overlay(app: &App, p: &Pal) -> Vec<El> { overlay_body(app, p) }
    #[inline]
    pub(in super::super) fn on_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        on_key_body(app, ev, tx)
    }
    #[inline]
    pub(in super::super) fn poll(app: &mut App, tx: &mut Tx) -> bool { poll_body(app, tx) }
    #[inline]
    pub(in super::super) fn clear_plugin(app: &mut App, id: &str) { clear_plugin_impl(app, id); }
    #[inline]
    pub(in super::super) fn dep_version(app: &App, key: &str) -> u64 { dep_version_impl(app, key) }
    #[inline]
    pub(in super::super) fn slot_version_any(app: &App, prefixes: &[&str]) -> u64 {
        slot_version_any_impl(app, prefixes)
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::Cell;

    use opencode_kernel::Slot;
    use rune::tracked::Paused;
    use rune::{BoolHandler, El, KeyEvent, Tracked, Tx, WakeKey, el};
    use rune_psychoscript::NodeArgs;

    use super::super::{
        TOOLTIP, clear_plugin_impl, dep_version_impl, node_impl, on_key_body, overlay_body,
        poll_body, slot_version_any_impl,
    };
    use crate::App;
    use crate::palette::Pal;
    use crate::plugin_host::cx;
    use crate::plugin_host::runtime::engine;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant,
    };

    /// Unique even ASCII `WakeKey` (`b"plg_ttp0"`, LSB `0`, disjoint from all other split keys).
    const WAKE_KEY: WakeKey = WakeKey::new(0x706c_675f_7474_7030);
    const SURFACE_NAME: &str = "the tooltip";

    type NodeFn = fn(&mut NodeArgs) -> Result<El, String>;
    type OverlayFn = fn(&App, &Pal) -> Vec<El>;
    type OnKeyFn = fn(&mut App, &KeyEvent, &mut Tx) -> bool;
    type PollFn = fn(&mut App, &mut Tx) -> bool;
    type ClearPluginFn = fn(&mut App, &str);
    type DepVersionFn = fn(&App, &str) -> u64;
    type SlotVersionAnyFn = fn(&App, &[&str]) -> u64;

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();

    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static MODULE: Cell<Option<TooltipModule>> = const { Cell::new(None) };
        static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
        static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
        static HOVERED: Cell<bool> = const { Cell::new(false) };
        static RETRY_NEEDS_LEAVE: Cell<bool> = const { Cell::new(false) };
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum BridgeState { #[default] Idle, Loading, Failed { stale: bool }, Ready }

    /// `Copy` vtable of plain function pointers installed when the `plugin_tooltip` entrypoint loads.
    #[derive(Clone, Copy)]
    struct TooltipModule {
        node: NodeFn,
        overlay: OverlayFn,
        on_key: OnKeyFn,
        poll: PollFn,
        clear_plugin: ClearPluginFn,
        dep_version: DepVersionFn,
        slot_version_any: SlotVersionAnyFn,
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
            on_failed: None,
            on_retry_pending: None,
        },
    };

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        MODULE.set(Some(TooltipModule {
            node: node_impl,
            overlay: overlay_body,
            on_key: on_key_body,
            poll: poll_body,
            clear_plugin: clear_plugin_impl,
            dep_version: dep_version_impl,
            slot_version_any: slot_version_any_impl,
        }));
        clear_requests();
        HOVERED.set(false);
        RETRY_NEEDS_LEAVE.set(false);
        STATE.set(BridgeState::Ready);
        if DEFERRED_RENDERED.replace(false) {
            let _touched = s.kernel.slots.try_get_mut(&TOOLTIP);
            invalidate_surfaces(s, tx);
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("psychoscript", symbol = "plugin_tooltip")]
        pub(super) async fn load_plugin_tooltip_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_plugin_tooltip_module()) }
    fn clear_requests() { LOAD_REQ.set(false); RETRY_REQ.set(false); }
    fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }

    fn take_requests() -> (bool, bool) {
        let load = LOAD_REQ.replace(false);
        let retry = RETRY_REQ.replace(false);
        (load, retry)
    }

    fn set_loading() {
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            RETRY_NEEDS_LEAVE.set(false);
            STATE.set(BridgeState::Loading);
        }
    }

    fn set_failed(stale: bool) {
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            RETRY_NEEDS_LEAVE.set(!stale && HOVERED.get());
            STATE.set(BridgeState::Failed { stale });
        }
    }

    fn reset_on_close() {
        clear_requests();
        DEFERRED_RENDERED.set(false);
        HOVERED.set(false);
        RETRY_NEEDS_LEAVE.set(false);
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
        RETRY_NEEDS_LEAVE.set(false);
        STATE.set(BridgeState::Loading);
        DEFERRED_RENDERED.set(true);
        if !drive_poll(s, tx) {
            tx.live_only();
        }
    }

    fn on_retry_hover(s: &mut App, inside: bool, tx: &mut Tx) {
        if MODULE.get().is_some() {
            tx.live_only();
            return;
        }
        HOVERED.set(inside);
        if !inside {
            RETRY_NEEDS_LEAVE.set(false);
            tx.live_only();
            return;
        }
        if !matches!(STATE.get(), BridgeState::Failed { stale: false }) || RETRY_NEEDS_LEAVE.get() {
            tx.live_only();
            return;
        }
        request_retry(s, tx);
    }

    fn consume_tooltip_props(a: &NodeArgs) {
        // Consume tooltip-owned props while unloaded so Rune's trailing prop pass does not apply
        // `helpSide`, `helpOpen`, `align`, `gap`, or `disabled` directly onto the bare trigger.
        for name in ["side", "helpSide", "align", "gap", "open", "helpOpen"] {
            let _used = a.get(name);
        }
    }

    pub(in super::super) fn node(a: &mut NodeArgs) -> Result<El, String> {
        if let Some(m) = MODULE.get() {
            return (m.node)(a);
        }
        consume_tooltip_props(a);
        let disabled = a.flag("disabled");
        let user_key = a.string("key").map(str::to_owned);
        let mut children = std::mem::take(&mut a.children).into_iter();
        let Some(mut trigger) = children.next() else {
            return Ok(el());
        };
        if children.next().is_some() && !disabled {
            DEFERRED_RENDERED.set(true);
            request_load();
            trigger = trigger.chain_on_hover_change_handler(BoolHandler::new(on_retry_hover));
        }
        Ok(match user_key {
            Some(k) => trigger.key(k),
            None => trigger,
        })
    }

    pub(in super::super) fn overlay(app: &App, p: &Pal) -> Vec<El> {
        MODULE.get().map_or_else(Vec::new, |m| (m.overlay)(app, p))
    }

    pub(in super::super) fn on_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        MODULE.get().is_some_and(|m| (m.on_key)(app, ev, tx))
    }

    pub(in super::super) fn poll(app: &mut App, tx: &mut Tx) -> bool {
        MODULE.get().is_some_and(|m| (m.poll)(app, tx))
    }

    pub(in super::super) fn clear_plugin(app: &mut App, id: &str) {
        if let Some(m) = MODULE.get() {
            (m.clear_plugin)(app, id);
            return;
        }
        if (STATE.get() != BridgeState::Idle || has_request()) && !has_running_plugin(app) {
            reset_on_close();
            reset_unsettled_driver(app);
        }
    }

    pub(in super::super) fn dep_version(app: &App, key: &str) -> u64 {
        MODULE.get().map_or(0, |m| (m.dep_version)(app, key))
    }

    pub(in super::super) fn slot_version_any(app: &App, prefixes: &[&str]) -> u64 {
        MODULE.get().map_or(0, |m| (m.slot_version_any)(app, prefixes))
    }
}

pub(super) use imp::{clear_plugin, dep_version, node, on_key, overlay, poll, slot_version_any};
