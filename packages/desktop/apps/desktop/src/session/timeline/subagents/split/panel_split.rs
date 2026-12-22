//! Lazy WebAssembly code-splitting boundary (`#[rune::split("subagents", symbol = "subagents_panel")]`) for
//! `opencode-feature-subagents`' activity popover list (`panel/mod.rs`). Unsplit `wasm32` calls
//! [`install_eager`] before Frame 0; split `wasm32` drives loads via `HookSplitSpec`
//! (`HookMode::Retryable`, `StaleToast::Once`, `0` new `App` fields, `0` new scheduled systems,
//! sharing `App::deliverer()` and piggybacking on `split::lazy::poll` while pending).

#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_feature_subagents::panel::split_bridge::install_core_for::<crate::App>();
    opencode_feature_subagents::panel::split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{
    cancel_for_server, cancel_pending, dismiss_for_shells, dismiss_open, is_origin_invalid, is_ready, is_stale,
    note_origin, on_activity_open_changed, on_close, poll_if_pending, render_pending_overlay,
    request_open, setup_waker,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::{Cell, RefCell};

    use opencode_feature_subagents::panel::split_bridge::{self, LoadState};
    use opencode_feature_subagents::shells;
    use opencode_kernel::Slot;
    use opencode_kit::servers::ServerKey;
    use rune::tracked::Paused;
    use rune::{Cx, El, Tx, WakeKey, Waker};

    use super::super::lazy::{ModalOrigin, failed_body, has_pending_open, pending_popover, skeleton};
    use super::super::super::SHELLS;
    use crate::servers::runtime::same_peer_key;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    };
    use crate::{App, Route};

    /// Unique even ASCII `WakeKey` (`b"sub_pnl0"`, LSB `0`, disjoint from all other split keys).
    const SUBAGENTS_PANEL_WAKE_KEY: WakeKey = WakeKey::new(0x7375_625f_706e_6c30);
    const SURFACE_NAME: &str = "background activity";

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static CLOSED: Cell<bool> = const { Cell::new(false) };
        static PENDING_ORIGIN: RefCell<Option<ModalOrigin>> = const { RefCell::new(None) };
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: SUBAGENTS_PANEL_WAKE_KEY,
        load: load_boxed,
        poll_fn: drive_poll,
        register_host: || split_bridge::register_host(|| SPEC.wake()),
        has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests,
        set_loading: || split_bridge::set_state(LoadState::Loading),
        set_failed: |stale| split_bridge::set_state(LoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                if panel_wanted(s) {
                    if changed {
                        touch_shells(s);
                        if super::super::ready_module(s).is_none() {
                            s.kernel.slots.touch(&super::super::SUBAGENTS_SPLIT);
                        }
                        tx.instant();
                    }
                } else if split_bridge::take_driver_reset() {
                    reset_unsettled_driver(s);
                }
            }),
            on_retry_pending: Some(|s, tx| {
                if panel_wanted(s) {
                    touch_shells(s);
                    tx.instant();
                }
            }),
        },
    };

    fn touch_shells(s: &App) {
        if s.kernel.slots.contains(&SHELLS) { s.kernel.slots.touch(&SHELLS); }
    }

    fn list_open_untracked(s: &App) -> bool {
        s.kernel.slots.try_untracked(&SHELLS)
            .is_some_and(|sh| sh.activity.is_open() && !sh.activity.is_detail())
    }

    fn panel_wanted(s: &App) -> bool {
        has_pending_open(s) || shells::split_bridge::has_pending_ui() || list_open_untracked(s)
    }

    fn origin_invalid(s: &App, tracked: bool) -> bool {
        PENDING_ORIGIN.with(|c| c.borrow().as_ref().is_some_and(|o| !o.origin_valid(s, tracked)))
    }

    fn capture_origin(s: &mut App, focus: Option<String>) {
        if CLOSED.get() || split_bridge::is_ready() { return; }
        let prev = PENDING_ORIGIN.with(|c| c.borrow_mut().take()).filter(|c| c.origin_valid(s, false));
        let ctx = ModalOrigin::capture(s, focus, prev);
        PENDING_ORIGIN.with(|c| *c.borrow_mut() = Some(ctx));
    }

    fn dismiss_invalid(s: &mut App, tx: Option<&mut Tx>) {
        clear_pending_inner(s, false, tx);
        if let Some(m) = super::super::ready_module(s) && list_open_untracked(s) {
            (m.shells_set_open)(s, false);
        }
    }

    fn reset_unsettled_driver(s: &mut App) {
        if matches!(split_bridge::load_state(), LoadState::Ready | LoadState::Failed { stale: true }) {
            return;
        }
        if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER) {
            driver.disarm();
            *driver = HookSplitDriver::default();
        }
    }

    fn cancel_reset(s: &mut App, tx: Option<&mut Tx>) {
        if !split_bridge::take_driver_reset() { return; }
        reset_unsettled_driver(s);
        if let Some(tx) = tx {
            tx.cancel_wake(SUBAGENTS_PANEL_WAKE_KEY);
            return;
        }
        let _paused = Paused::new();
        s.later(Box::new(|_, tx| {
            if split_bridge::load_state() != LoadState::Loading {
                tx.cancel_wake(SUBAGENTS_PANEL_WAKE_KEY);
            }
        }));
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_for::<App>();
        PENDING_ORIGIN.with(|c| *c.borrow_mut() = None);
        if list_open_untracked(s) {
            touch_shells(s);
            tx.instant();
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("subagents", symbol = "subagents_panel")]
        pub(super) async fn load_subagents_panel_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_subagents_panel_module()) }

    fn sync_pending(s: &mut App, tx: &mut Tx) -> bool {
        cancel_reset(s, Some(tx));
        if origin_invalid(s, false) {
            dismiss_invalid(s, Some(tx));
            return false;
        }
        if !panel_wanted(s) {
            clear_pending_inner(s, false, Some(tx));
            return false;
        }
        true
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if CLOSED.get() || split_bridge::is_ready() { return false; }
        sync_pending(s, tx) && SPEC.poll(s, tx)
    }

    fn retry_load(s: &mut App, tx: &mut Tx) {
        if CLOSED.get() || origin_invalid(s, false) || !list_open_untracked(s) {
            dismiss_invalid(s, Some(tx));
            return;
        }
        split_bridge::request_retry();
        touch_shells(s);
        let _polled = drive_poll(s, tx);
    }

    fn clear_pending_inner(s: &mut App, restore: bool, mut tx: Option<&mut Tx>) {
        let _cleared = split_bridge::clear_pending();
        cancel_reset(s, tx.as_deref_mut());
        let origin = PENDING_ORIGIN.with(|c| c.borrow_mut().take());
        if let Some(ctx) = origin && restore {
            ctx.restore(s, tx);
        }
    }

    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        CLOSED.set(false);
        SPEC.setup_waker(s, waker);
    }
    pub(in super::super) fn is_ready() -> bool { split_bridge::is_ready() }
    pub(in super::super) fn is_stale() -> bool { split_bridge::load_state() == LoadState::Failed { stale: true } }

    pub(in super::super) fn is_origin_invalid(s: &App, tracked: bool) -> bool {
        if CLOSED.get() || split_bridge::is_ready() { return false; }
        let invalid = origin_invalid(s, tracked);
        if tracked && invalid { SPEC.wake(); }
        invalid
    }

    pub(in super::super) fn note_origin(origin: ModalOrigin) {
        if !CLOSED.get() && !split_bridge::is_ready() {
            PENDING_ORIGIN.with(|c| *c.borrow_mut() = Some(origin));
        }
    }

    pub(in super::super) fn on_activity_open_changed(s: &mut App, open: bool) {
        if CLOSED.get() || split_bridge::is_ready() { return; }
        if !open {
            clear_pending_inner(s, false, None);
            return;
        }
        if s.kernel.slots.try_untracked(&SHELLS).is_some_and(|sh| sh.activity.is_detail()) {
            let _discarded = split_bridge::take_pending_focus();
            return;
        }
        capture_origin(s, split_bridge::take_pending_focus());
    }

    pub(in super::super) fn dismiss_for_shells(s: &mut App, restore: bool, mut tx: Option<&mut Tx>) -> bool {
        if CLOSED.get() || split_bridge::is_ready() { return false; }
        let origin = PENDING_ORIGIN.with(|c| c.borrow_mut().take()).filter(|c| c.origin_valid(s, false));
        let _cleared = split_bridge::clear_pending();
        cancel_reset(s, tx.as_deref_mut());
        if restore && let Some(ctx) = origin && ctx.has_restore_target() {
            ctx.restore(s, tx);
            return true;
        }
        false
    }

    pub(in super::super) fn dismiss_open(s: &mut App, set_open: fn(&mut App, bool), restore: bool, tx: &mut Tx) {
        let origin = if split_bridge::is_ready() { None } else { PENDING_ORIGIN.with(|c| c.borrow_mut().take()) };
        cancel_pending(s, false, Some(tx));
        set_open(s, false);
        if restore && let Some(ctx) = origin {
            ctx.restore(s, Some(tx));
        }
    }

    pub(in super::super) fn request_open(s: &mut App, tx: Option<&mut Tx>) {
        if CLOSED.get() || split_bridge::is_ready() || is_stale() { return; }
        split_bridge::request_load_or_retry();
        if let Some(tx) = tx {
            let _polled = drive_poll(s, tx);
        }
    }

    pub(in super::super) fn cancel_pending(s: &mut App, restore: bool, tx: Option<&mut Tx>) {
        if CLOSED.get() || split_bridge::is_ready() { return; }
        clear_pending_inner(s, restore, tx);
    }

    pub(in super::super) fn cancel_for_server(s: &mut App, key: &ServerKey) {
        if CLOSED.get() || split_bridge::is_ready() { return; }
        let matches_origin = PENDING_ORIGIN.with(|c| c.borrow().as_ref().is_some_and(|o| o.origin.belongs_to_server(key)));
        let matches_active = same_peer_key(s.checkout.active_untracked(), key);
        if matches_origin || (matches_active && !panel_wanted(s)) {
            if matches_active { dismiss_invalid(s, None); } else { clear_pending_inner(s, false, None); }
        }
    }

    pub(in super::super) fn on_close(s: &mut App) {
        CLOSED.set(true);
        PENDING_ORIGIN.with(|c| *c.borrow_mut() = None);
        SPEC.on_close(s);
        if split_bridge::take_driver_reset() {
            reset_unsettled_driver(s);
        }
    }

    pub(in super::super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool {
        if CLOSED.get() || split_bridge::is_ready() { return false; }
        if origin_invalid(s, false) {
            dismiss_invalid(s, Some(tx));
            return true;
        }
        let pending_cold = has_pending_open(s);
        let list_open = list_open_untracked(s);
        let want_open = pending_cold || list_open;
        let keep_alive = want_open || shells::split_bridge::has_pending_ui();
        if !keep_alive {
            if split_bridge::needs_poll() || PENDING_ORIGIN.with(|c| c.borrow().is_some()) {
                clear_pending_inner(s, false, Some(tx));
            }
            return false;
        }
        if list_open && !pending_cold && PENDING_ORIGIN.with(|c| c.borrow().is_none()) {
            capture_origin(s, tx.focused().map(str::to_owned));
        }
        if want_open && split_bridge::load_state() == LoadState::Idle {
            split_bridge::request_load_if_idle();
        }
        if !split_bridge::needs_poll() { return false; }
        drive_poll(s, tx)
    }

    pub(in super::super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
        let sh = s.kernel.slots.get(&SHELLS);
        if CLOSED.get() || !sh.activity.is_open() || sh.activity.is_detail() || split_bridge::is_ready() {
            return Vec::new();
        }
        if origin_invalid(s, true) { SPEC.wake(); return Vec::new(); }
        let Route::Session { id, server } = &*s.route else { SPEC.wake(); return Vec::new(); };
        if !same_peer_key(server, crate::servers::runtime::active(s))
            || s.settings.background_activity == crate::settings::BackgroundActivity::Off
            || crate::location_missing::replaces_composer(s)
        {
            SPEC.wake();
            return Vec::new();
        }
        let p = &crate::palette::pal(s.dark(cx));
        let body = match split_bridge::load_state() {
            LoadState::Failed { stale } => failed_body(p, stale, false, retry_load),
            LoadState::Idle => { split_bridge::request_load_if_idle(); skeleton(p) }
            LoadState::Loading | LoadState::Ready => skeleton(p),
        };
        pending_popover(s, p, id, body)
    }
}
