//! Lazy WebAssembly code-splitting boundary (`#[rune::split("psychoscript", symbol = "plugin_inspector")]`) for the
//! developer-only Plugin Inspector modal.
//!
//! Under `all(target_arch = "wasm32", rune_wasm_split)`, the modal UI, REPL evaluation, and effect
//! runner live in the `psychoscript` chunk driven by the shared `HookSplitDriver`
//! (`HookMode::Retryable`, `StaleToast::Once`), requesting the `plugin_inspector` entrypoint only
//! on open and keeping `app_bg.wasm` free of static edges into the inspector body. On native
//! desktop and unsplit `wasm32`, every entrypoint dispatches synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
mod imp {
    use opencode_ui::palette::Pal;
    use rune::{Cx, El, KeyEvent, Tx, Waker};

    use super::super::{is_open_untracked, key_impl, on_setup_impl, open_impl, poll_impl, view_impl};
    use crate::App;

    #[inline]
    pub(in super::super) fn setup_waker(_app: &mut App, _waker: Waker) {}
    #[inline]
    pub(in super::super) fn open(app: &mut App, plugin_id: String, tx: &mut Tx) { open_impl(app, plugin_id, tx); }
    #[inline]
    pub(in super::super) fn cancel_pending(_app: &mut App) -> bool { false }
    #[inline]
    pub(in super::super) fn on_setup(app: &mut App) { on_setup_impl(app); }
    #[inline]
    pub(in super::super) fn poll(app: &mut App, now: f64, tx: &mut Tx) -> bool { is_open_untracked(app) && poll_impl(app, now, tx) }
    #[inline]
    pub(in super::super) fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool { key_impl(app, ev, tx) }
    #[inline]
    pub(in super::super) fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> { view_impl(s, p, cx) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::Cell;

    use opencode_kernel::Slot;
    use opencode_ui::palette::Pal;
    use rune::{Cx, El, Key, KeyEvent, Tx, WakeKey, Waker};

    use super::super::{
        OVERLAY_ID, dismiss_unloaded, is_open_untracked, key_impl, on_setup_impl, open_impl,
        poll_impl, view_impl,
    };
    use crate::App;
    use crate::plugin_host::runtime::engine;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    };

    /// Unique even ASCII `WakeKey` (`b"plg_ins0"`, LSB `0`, disjoint from all other split wake keys).
    const WAKE_KEY: WakeKey = WakeKey::new(0x706c_675f_696e_7330);
    const SURFACE_NAME: &str = "the plugin inspector";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    static PENDING: Slot<Option<String>> = Slot::new_untracked_mut();

    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static MODULE: Cell<Option<InspectorModule>> = const { Cell::new(None) };
        static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum BridgeState { #[default] Idle, Requested { retry: bool }, Loading, Failed { stale: bool }, Ready }

    /// `Copy` vtable of plain function pointers installed when the `plugin_inspector` entrypoint loads.
    #[derive(Clone, Copy)]
    struct InspectorModule {
        open: fn(&mut App, String, &mut Tx),
        on_setup: fn(&mut App),
        view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
        poll: fn(&mut App, f64, &mut Tx) -> bool,
        key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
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
            on_failed: Some(|s, tx, _| {
                if take_pending(s).is_some() { tx.instant(); }
            }),
            on_retry_pending: None,
        },
    };

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        let module = InspectorModule {
            open: open_impl, on_setup: on_setup_impl, view: view_impl, poll: poll_impl, key: key_impl,
        };
        MODULE.set(Some(module));
        STATE.set(BridgeState::Ready);
        if let Some(plugin_id) = take_pending(s) && s.settings_open() && engine::ready(s).is_some() {
            (module.open)(s, plugin_id, tx);
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("psychoscript", symbol = "plugin_inspector")]
        pub(super) async fn load_plugin_inspector_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_plugin_inspector_module()) }

    fn cancel_if_settings_closed(app: &mut App, tx: &mut Tx) {
        if has_pending(app) && !app.settings_open() && cancel_pending(app) {
            tx.instant();
        }
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        cancel_if_settings_closed(s, tx);
        matches!(STATE.get(), BridgeState::Requested { .. } | BridgeState::Loading) && SPEC.poll(s, tx)
    }
    fn has_pending(s: &App) -> bool { s.kernel.slots.try_untracked(&PENDING).is_some_and(Option::is_some) }
    fn take_pending(s: &mut App) -> Option<String> { s.kernel.slots.try_get_mut_untracked(&PENDING).and_then(Option::take) }
    fn has_request() -> bool { matches!(STATE.get(), BridgeState::Requested { .. }) }

    fn take_requests() -> (bool, bool) {
        match STATE.get() {
            BridgeState::Requested { retry } => { STATE.set(BridgeState::Loading); (true, retry) }
            BridgeState::Idle | BridgeState::Loading | BridgeState::Failed { .. } | BridgeState::Ready => (false, false),
        }
    }

    fn set_loading() {
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true } | BridgeState::Requested { .. }) {
            STATE.set(BridgeState::Loading);
        }
    }

    fn set_failed(stale: bool) {
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            STATE.set(BridgeState::Failed { stale });
        }
    }

    pub(in super::super) fn setup_waker(app: &mut App, waker: Waker) { SPEC.setup_waker(app, waker); }

    pub(in super::super) fn open(app: &mut App, plugin_id: String, tx: &mut Tx) {
        if let Some(m) = MODULE.get() { (m.open)(app, plugin_id, tx); return; }
        let next = match STATE.get() {
            BridgeState::Failed { stale: true } | BridgeState::Ready => return,
            BridgeState::Idle => Some(BridgeState::Requested { retry: false }),
            BridgeState::Failed { stale: false } => Some(BridgeState::Requested { retry: true }),
            BridgeState::Requested { .. } | BridgeState::Loading => None,
        };
        *app.kernel.slots.get_or_default_mut_untracked(&PENDING) = Some(plugin_id);
        if let Some(state) = next {
            STATE.set(state);
            SPEC.wake();
        }
        tx.instant();
    }

    pub(in super::super) fn cancel_pending(app: &mut App) -> bool {
        let cleared = take_pending(app).is_some();
        if cleared && let BridgeState::Requested { retry } = STATE.get() {
            STATE.set(if retry { BridgeState::Failed { stale: false } } else { BridgeState::Idle });
        }
        cleared
    }

    pub(in super::super) fn on_setup(app: &mut App) {
        if let Some(m) = MODULE.get() { (m.on_setup)(app); }
    }

    pub(in super::super) fn poll(app: &mut App, now: f64, tx: &mut Tx) -> bool {
        if let Some(m) = MODULE.get() {
            return is_open_untracked(app) && (m.poll)(app, now, tx);
        }
        drive_poll(app, tx)
    }

    pub(in super::super) fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(m) = MODULE.get() { return (m.key)(app, ev, tx); }
        if ev.key == Key::Escape && !app.kernel.overlays.top().is_some_and(|top| top.id != OVERLAY_ID) {
            dismiss_unloaded(app, tx);
            return true;
        }
        false
    }

    pub(in super::super) fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
        MODULE.get().map_or_else(Vec::new, |m| (m.view)(s, p, cx))
    }
}

pub(super) use imp::{cancel_pending, key, on_setup, open, poll, setup_waker, view};
