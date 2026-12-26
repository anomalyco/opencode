//! Lazy WebAssembly code-splitting boundary (`#[rune::split("psychoscript", symbol = "plugin_prompt")]`) for host
//! `Dialog:{Confirm,Alert,Prompt,Select}Async` modal dialogs.
//!
//! Under `all(target_arch = "wasm32", rune_wasm_split)`, the modal state machine, option filter,
//! and view renderer live in the `psychoscript` chunk via `HookSplitDriver` (`HookMode::Retryable`,
//! `StaleToast::Once`), requesting the `plugin_prompt` entrypoint only on open and keeping
//! `app_bg.wasm` free of static edges into the dialog body. Pre-load requests buffer in FIFO
//! order inside a lazy per-window slot and resolve to their exact cancelled defaults on plugin
//! stop, dismiss, `Escape`, load failure, or slot drop. On native desktop and unsplit `wasm32`,
//! every entrypoint dispatches synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
mod imp {
    use std::rc::Rc;

    use opencode_ui::palette::Pal;
    use rune::{Cx, El, KeyEvent, Tx, Waker};

    use super::super::{
        PromptDialogRequest, cancel_plugin_impl, dismiss_impl, is_open_untracked, key_impl,
        open_impl, render,
    };
    use crate::App;
    use crate::plugin_host::runtime::engine;

    #[inline]
    pub(in super::super) fn setup_waker(_app: &mut App, _waker: Waker) {}
    #[inline]
    pub(in super::super) fn needs_poll() -> bool { false }
    #[inline]
    pub(in super::super) fn poll(_app: &mut App, _tx: &mut Tx) -> bool { false }
    #[inline]
    pub(in super::super) fn open(app: &mut App, req: PromptDialogRequest, tx: &mut Tx) { open_impl(app, req, tx); }
    #[inline]
    pub(in super::super) fn dismiss(app: &mut App, tx: &mut Tx) {
        if engine::ready(app).is_some() { dismiss_impl(app, tx); }
    }
    #[inline]
    pub(in super::super) fn cancel_plugin(app: &mut App, plugin: &Rc<str>, tx: Option<&mut Tx>) {
        cancel_plugin_impl(app, plugin, tx);
    }
    #[inline]
    pub(in super::super) fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        engine::ready(app).is_some() && is_open_untracked(app) && key_impl(app, ev, tx)
    }
    #[inline]
    pub(in super::super) fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> { render::view(s, p, cx) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use opencode_kernel::Slot;
    use opencode_ui::palette::Pal;
    use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, WakeKey, Waker};

    use super::super::{
        PromptDialogRequest, cancel_plugin_impl, dismiss_impl, is_open_untracked, key_impl,
        open_impl, render,
    };
    use crate::App;
    use crate::plugin_host::runtime::engine;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    };

    /// Unique even ASCII `WakeKey` (`b"plg_prm0"`, LSB `0`, disjoint from all other split wake keys).
    const WAKE_KEY: WakeKey = WakeKey::new(0x706c_675f_7072_6d30);
    const SURFACE_NAME: &str = "the prompt dialog";

    /// FIFO buffer of pre-load prompt requests; resolves `Confirm` to `false` (not `null`) on drop.
    #[derive(Default)]
    struct PendingPrompts(VecDeque<PromptDialogRequest>);

    impl Drop for PendingPrompts {
        fn drop(&mut self) {
            while let Some(req) = self.0.pop_front() { req.cancel(); }
        }
    }

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    static PENDING: Slot<PendingPrompts> = Slot::new_untracked_mut();

    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static MODULE: Cell<Option<PromptModule>> = const { Cell::new(None) };
        static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
        static WAKER_WIRED: Cell<bool> = const { Cell::new(false) };
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum BridgeState { #[default] Idle, Requested { retry: bool }, Loading, Failed { stale: bool }, Ready }

    /// `Copy` vtable of plain function pointers installed when the `plugin_prompt` entrypoint loads.
    #[derive(Clone, Copy)]
    struct PromptModule {
        open: fn(&mut App, PromptDialogRequest, &mut Tx),
        dismiss: fn(&mut App, &mut Tx),
        cancel_plugin: fn(&mut App, &Rc<str>, Option<&mut Tx>),
        key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
        view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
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
                if cancel_all_pending(s) {
                    crate::plugin_host::bump();
                    tx.instant();
                }
            }),
            on_retry_pending: None,
        },
    };

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        let module = PromptModule {
            open: open_impl, dismiss: dismiss_impl, cancel_plugin: cancel_plugin_impl,
            key: key_impl, view: render::view,
        };
        MODULE.set(Some(module));
        STATE.set(BridgeState::Ready);
        let mut cancelled = false;
        while let Some(req) = pop_pending(s) {
            if engine::ready(s).is_some() && req.meta.done.is_live() {
                (module.open)(s, req, tx);
            } else {
                req.cancel();
                cancelled = true;
            }
        }
        if cancelled {
            crate::plugin_host::bump();
            tx.instant();
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("psychoscript", symbol = "plugin_prompt")]
        pub(super) async fn load_plugin_prompt_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_plugin_prompt_module()) }
    fn is_active_load() -> bool { matches!(STATE.get(), BridgeState::Requested { .. } | BridgeState::Loading) }
    fn has_pending(s: &App) -> bool { s.kernel.slots.try_untracked(&PENDING).is_some_and(|p| !p.0.is_empty()) }
    fn pop_pending(s: &mut App) -> Option<PromptDialogRequest> { s.kernel.slots.try_get_mut_untracked(&PENDING)?.0.pop_front() }
    fn has_request() -> bool { matches!(STATE.get(), BridgeState::Requested { .. }) }

    fn rollback_requested() {
        if let BridgeState::Requested { retry } = STATE.get() {
            STATE.set(if retry { BridgeState::Failed { stale: false } } else { BridgeState::Idle });
        }
    }

    fn cancel_matching_pending(s: &mut App, should_cancel: impl Fn(&PromptDialogRequest) -> bool) -> bool {
        let Some(pending) = s.kernel.slots.try_get_mut_untracked(&PENDING) else { return false };
        if pending.0.is_empty() || !pending.0.iter().any(&should_cancel) { return false; }
        let mut kept = VecDeque::new();
        let mut cancelled = Vec::new();
        for req in std::mem::take(&mut pending.0) {
            if should_cancel(&req) { cancelled.push(req); } else { kept.push_back(req); }
        }
        let empty = kept.is_empty();
        pending.0 = kept;
        if empty { rollback_requested(); }
        for req in cancelled { req.cancel(); }
        true
    }

    fn cancel_all_pending(s: &mut App) -> bool {
        let removed = cancel_matching_pending(s, |_| true);
        if !removed && !has_pending(s) { rollback_requested(); }
        removed
    }

    fn prune_dead_pending(s: &mut App) -> bool {
        let ready = engine::ready(s).is_some();
        let removed = cancel_matching_pending(s, |req| !ready || !req.meta.done.is_live());
        if !has_pending(s) && has_request() {
            rollback_requested();
            return true;
        }
        removed
    }

    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
        if !is_active_load() { return false; }
        if prune_dead_pending(s) {
            crate::plugin_host::bump();
            tx.instant();
        }
        is_active_load() && SPEC.poll(s, tx)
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

    pub(in super::super) fn setup_waker(app: &mut App, waker: Waker) {
        WAKER_WIRED.set(true);
        SPEC.setup_waker(app, waker);
    }

    pub(in super::super) fn needs_poll() -> bool { is_active_load() }
    pub(in super::super) fn poll(app: &mut App, tx: &mut Tx) -> bool { MODULE.get().is_none() && drive_poll(app, tx) }

    pub(in super::super) fn open(app: &mut App, req: PromptDialogRequest, tx: &mut Tx) {
        if let Some(m) = MODULE.get() { (m.open)(app, req, tx); return; }
        if engine::ready(app).is_none() || !req.meta.done.is_live() { req.cancel(); return; }
        let next = match STATE.get() {
            BridgeState::Failed { stale: true } | BridgeState::Ready => {
                req.cancel();
                crate::plugin_host::bump();
                tx.instant();
                return;
            }
            BridgeState::Idle => Some(BridgeState::Requested { retry: false }),
            BridgeState::Failed { stale: false } => Some(BridgeState::Requested { retry: true }),
            BridgeState::Requested { .. } | BridgeState::Loading => None,
        };
        if !WAKER_WIRED.get() && let Some(waker) = Tracked::untracked(&app.waker).clone() {
            setup_waker(app, waker);
        }
        app.kernel.slots.get_or_default_mut_untracked(&PENDING).0.push_back(req);
        if let Some(state) = next {
            STATE.set(state);
            SPEC.wake();
        }
        tx.instant();
    }

    pub(in super::super) fn dismiss(app: &mut App, tx: &mut Tx) {
        if let Some(m) = MODULE.get() {
            if engine::ready(app).is_some() { (m.dismiss)(app, tx); }
            return;
        }
        if cancel_all_pending(app) {
            crate::plugin_host::bump();
            tx.instant();
        }
    }

    pub(in super::super) fn cancel_plugin(app: &mut App, plugin: &Rc<str>, mut tx: Option<&mut Tx>) {
        if cancel_matching_pending(app, |req| req.meta.plugin == *plugin) {
            crate::plugin_host::bump();
            if let Some(t) = tx.as_deref_mut() { t.instant(); }
        }
        if let Some(m) = MODULE.get() { (m.cancel_plugin)(app, plugin, tx); }
    }

    pub(in super::super) fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(m) = MODULE.get() {
            return engine::ready(app).is_some() && is_open_untracked(app) && (m.key)(app, ev, tx);
        }
        if ev.key == Key::Escape && cancel_all_pending(app) {
            crate::plugin_host::bump();
            tx.instant();
            return true;
        }
        false
    }

    pub(in super::super) fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
        MODULE.get().map_or_else(Vec::new, |m| (m.view)(s, p, cx))
    }
}

pub(super) use imp::{cancel_plugin, dismiss, key, needs_poll, open, poll, setup_waker, view};
