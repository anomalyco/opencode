//! Lazy WebAssembly code-splitting boundary (`#[rune::split("psychoscript", symbol = "plugin_dnd")]`) for active plugin
//! drag-and-drop pointer/key handling and the `PLUGIN_TOP` ghost overlay.
//!
//! Under `all(target_arch = "wasm32", rune_wasm_split)`, `ghost::overlay`, drop-zone picking,
//! pointer/key dispatch, and effect execution live in the `psychoscript` chunk (requesting the
//! `plugin_dnd` entrypoint only when a drag starts), driven by
//! `HookSplitDriver` (`HookMode::Retryable`, `StaleToast::Once`). Because `on_drag` receives
//! `&mut App` and `&mut Tx` after `tick::setup` populates `App::waker`, the first `Phase::Down`
//! drives `HookSplitSpec::poll` directly, lazily attaching its coalesced `App::deliverer()` waker
//! via `ensure_waker` with no scheduled poll system or `setup` hook. Because `HookSplitDriver`'s
//! inner `SplitSlot` is private, `drive_poll` gates `HookSplitSpec::poll` on a live pending drag
//! so cancelled drags never trigger automatic retry fetches or failure toasts, and resets an
//! active `DRIVER` back to `HookSplitDriver::default()` (preserving `Failed` / `stale` state) so
//! a later `Phase::Down` gets a fresh 15 s `SplitSlot` deadline without hitting a stale timeout
//! (while Rune's `SplitLoader` deduplicates already-completed or in-flight chunk fetches).
//! On native desktop and unsplit `wasm32`, every entrypoint dispatches synchronously.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
mod imp {
    use rune::{El, Tx};

    use super::super::{
        DragInput, DragItem, clear_plugin_drag_impl, ghost, handle_drag_impl, on_key_drag_impl,
    };
    use crate::App;
    use crate::palette::Pal;

    #[inline]
    pub(in super::super) fn overlay(app: &App, p: &Pal) -> Vec<El> { ghost::overlay(app, p) }
    #[inline]
    pub(in super::super) fn on_drag(app: &mut App, item: &DragItem, input: DragInput, tx: &mut Tx) { handle_drag_impl(app, item, input, tx); }
    #[inline]
    pub(in super::super) fn on_key(app: &mut App, tx: &mut Tx) -> bool { on_key_drag_impl(app, tx) }
    #[inline]
    pub(in super::super) fn clear_plugin(app: &mut App, plugin: &str) { clear_plugin_drag_impl(app, plugin); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::Cell;

    use opencode_kernel::Slot;
    use rune::{El, Phase, Tracked, Tx, WakeKey};

    use super::super::{
        DragInput, DragItem, clear_plugin_drag_impl, ghost, handle_drag_impl, on_key_drag_impl,
    };
    use crate::App;
    use crate::palette::Pal;
    use crate::plugin_host::runtime::engine;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    };

    /// Unique even ASCII `WakeKey` (`b"plg_dnd0"`, LSB `0`, disjoint from all other split keys).
    const WAKE_KEY: WakeKey = WakeKey::new(0x706c_675f_646e_6430);
    const SURFACE_NAME: &str = "drag and drop";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    static PENDING: Slot<Option<PendingDrag>> = Slot::new_untracked_mut();

    struct PendingDrag { item: DragItem, origin: [f32; 2], last_move: Option<[f32; 2]> }

    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static MODULE: Cell<Option<DndModule>> = const { Cell::new(None) };
        static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum BridgeState { #[default] Idle, Requested { retry: bool }, Loading, Failed { stale: bool }, Ready }

    /// `Copy` vtable of plain function pointers installed when the `plugin_dnd` entrypoint loads.
    #[derive(Clone, Copy)]
    struct DndModule {
        overlay: fn(&App, &Pal) -> Vec<El>,
        on_drag: fn(&mut App, &DragItem, DragInput, &mut Tx),
        on_key: fn(&mut App, &mut Tx) -> bool,
        clear_plugin: fn(&mut App, &str),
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
            on_failed: Some(|s, _, _| { drop(take_pending(s)); }),
            on_retry_pending: None,
        },
    };

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        let module = DndModule {
            overlay: ghost::overlay, on_drag: handle_drag_impl,
            on_key: on_key_drag_impl, clear_plugin: clear_plugin_drag_impl,
        };
        MODULE.set(Some(module));
        STATE.set(BridgeState::Ready);
        let Some(pending) = take_pending(s) else { return };
        if engine::ready(s).is_none() || Tracked::untracked(&s.plugins).find(pending.item.plugin.as_ref()).is_none() {
            return;
        }
        (module.on_drag)(s, &pending.item, DragInput { phase: Phase::Down, pointer: pending.origin, cancelled: false }, tx);
        if let Some(pointer) = pending.last_move {
            tx.chain_step(|tx| {
                (module.on_drag)(s, &pending.item, DragInput { phase: Phase::Move, pointer, cancelled: false }, tx);
            });
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("psychoscript", symbol = "plugin_dnd")]
        pub(super) async fn load_plugin_dnd_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_plugin_dnd_module()) }
    fn take_pending(s: &mut App) -> Option<PendingDrag> { s.kernel.slots.try_get_mut_untracked(&PENDING).and_then(Option::take) }
    fn has_request() -> bool { matches!(STATE.get(), BridgeState::Requested { .. }) }

    fn reset_active_load(s: &mut App) {
        match STATE.get() {
            BridgeState::Requested { retry: true } => STATE.set(BridgeState::Failed { stale: false }),
            BridgeState::Requested { retry: false } | BridgeState::Loading => {
                if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER) {
                    *driver = HookSplitDriver::default();
                }
                STATE.set(BridgeState::Idle);
            }
            BridgeState::Idle | BridgeState::Failed { .. } | BridgeState::Ready => {}
        }
    }

    fn cancel_pending(s: &mut App, tx: &mut Tx) -> bool {
        let cleared = take_pending(s).is_some();
        if cleared {
            reset_active_load(s);
            tx.cancel_wake(WAKE_KEY);
        }
        cleared
    }

    fn has_live_pending(s: &mut App) -> bool {
        let Some(pending) = s.kernel.slots.try_untracked(&PENDING).and_then(Option::as_ref) else {
            reset_active_load(s);
            return false;
        };
        if engine::ready(s).is_some() && Tracked::untracked(&s.plugins).find(pending.item.plugin.as_ref()).is_some() {
            return true;
        }
        drop(take_pending(s));
        reset_active_load(s);
        false
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if MODULE.get().is_some() {
            tx.live_only();
            return false;
        }
        if !has_live_pending(s) {
            tx.cancel_wake(WAKE_KEY);
            tx.live_only();
            return false;
        }
        SPEC.poll(s, tx)
    }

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

    pub(in super::super) fn overlay(app: &App, p: &Pal) -> Vec<El> {
        MODULE.get().map_or_else(Vec::new, |m| (m.overlay)(app, p))
    }

    pub(in super::super) fn on_drag(app: &mut App, item: &DragItem, input: DragInput, tx: &mut Tx) {
        if let Some(m) = MODULE.get() { (m.on_drag)(app, item, input, tx); return; }
        match input.phase {
            Phase::Down => {
                let next = match STATE.get() {
                    BridgeState::Failed { stale: true } | BridgeState::Ready => { tx.live_only(); return; }
                    BridgeState::Idle => Some(BridgeState::Requested { retry: false }),
                    BridgeState::Failed { stale: false } => Some(BridgeState::Requested { retry: true }),
                    BridgeState::Requested { .. } | BridgeState::Loading => None,
                };
                *app.kernel.slots.get_or_default_mut_untracked(&PENDING) = Some(PendingDrag {
                    item: item.clone(), origin: input.pointer, last_move: None,
                });
                if let Some(state) = next { STATE.set(state); }
                if !SPEC.poll(app, tx) { tx.live_only(); }
            }
            Phase::Move => {
                if let Some(Some(pending)) = app.kernel.slots.try_get_mut_untracked(&PENDING) {
                    pending.last_move = Some(input.pointer);
                }
                tx.live_only();
            }
            Phase::Up => {
                cancel_pending(app, tx);
                tx.live_only();
            }
        }
    }

    pub(in super::super) fn on_key(app: &mut App, tx: &mut Tx) -> bool {
        if let Some(m) = MODULE.get() { return (m.on_key)(app, tx); }
        if cancel_pending(app, tx) { tx.cancel_pointer(); }
        false
    }

    pub(in super::super) fn clear_plugin(app: &mut App, plugin: &str) {
        if let Some(m) = MODULE.get() { (m.clear_plugin)(app, plugin); return; }
        let matched = app.kernel.slots.try_get_mut_untracked(&PENDING).is_some_and(|slot| {
            let same = slot.as_ref().is_some_and(|p| p.item.plugin.as_ref() == plugin);
            if same { *slot = None; }
            same
        });
        if matched { reset_active_load(app); }
    }
}

pub(super) use imp::{clear_plugin, on_drag, on_key, overlay};
