//! Lazy WebAssembly code-splitting boundary (`#[rune::split("search_unicode")]`) for
//! `opencode-search`'s `icu_normalizer` NFKC/NFD tables and `rune-unicode` grapheme visitor hook
//! (`opencode_search::default_unicode_ops`).
//!
//! Native desktop builds compile this module out because `opencode-search` binds ICU directly off
//! `wasm32`. Unsplit `wasm32` builds call `install_eager` synchronously from
//! `SettingsFeature::register` before Frame 0 (and `request_unicode_ops` delegates to the same
//! idempotent `OnceLock` installer). Split `wasm32` builds keep the sole static reference to
//! `opencode_search::default_unicode_ops` inside the `search_unicode` chunk and drive its load via
//! the shared `HookSplitDriver` (`HookMode::SilentSettle`, matching `table_split.rs` and
//! `reveal_split.rs`) with `0` new `App` fields and no per-frame poll system.
//!
//! While `search_unicode` is still downloading (or if it settles failed after `SplitSlot`'s
//! built-in retries), `opencode-search` keeps using its existing ASCII fast path and non-ASCII
//! `char::to_lowercase` / alphanumeric fallback without panicking or showing a toast.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

/// Adapts `rune-unicode`'s UAX #29 extended grapheme iterator (already linked in `app_bg.wasm`)
/// to `opencode-search`'s plain `GraphemeVisitor` hook without adding a `rune-*` dependency.
#[cfg(target_arch = "wasm32")]
fn for_each_grapheme(s: &str, visit: &mut dyn FnMut(usize, &str) -> bool) {
    for (at, cluster) in rune::text::segmenter::grapheme_indices(s) {
        if !visit(at, cluster) {
            break;
        }
    }
}

/// Synchronously installs `opencode-search`'s Unicode hook table before Frame 0 on unsplit web.
#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(crate) fn install_eager() {
    opencode_search::install_unicode_ops(opencode_search::default_unicode_ops(for_each_grapheme));
}

/// Ensures `opencode-search`'s Unicode hook table is installed on unsplit web (idempotent).
#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(crate) fn request_unicode_ops() {
    install_eager();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) use imp::{
    on_close, request_unicode_ops, request_when_chunk_loaded, setup_waker, wait_settled,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::{Cell, RefCell};

    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};

    use crate::App;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, invalidate_instant,
    };
    use crate::surfaces::split::wake_app;

    /// Unique even ASCII `WakeKey` (`b"src_uni0"`, LSB `0`, disjoint from all other split keys).
    const SEARCH_UNICODE_WAKE_KEY: WakeKey = WakeKey::new(0x7372_635f_756e_6930);

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();

    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static WAITERS: RefCell<Vec<fn(&App)>> = const { RefCell::new(Vec::new()) };
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum LoadState {
        #[default]
        Idle,
        Loading,
        Failed,
        Ready,
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER,
        local: &LOCAL,
        wake_key: SEARCH_UNICODE_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || {},
        has_request,
        take_requests,
        set_loading,
        set_failed,
        on_close_discard: Some(reset_on_close),
        mode: HookMode::SilentSettle,
    };

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        opencode_search::install_unicode_ops(opencode_search::default_unicode_ops(
            super::for_each_grapheme,
        ));
        LOAD_REQ.set(false);
        STATE.set(LoadState::Ready);
        // Bump `SessionSearch` generation so any `Built` arena or cached answer built before
        // `search_unicode` landed rebuilds with full Unicode folding on the next poll or query.
        s.session_search.invalidate();
        invalidate_instant(tx);
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("search_unicode")]
        pub(super) async fn load_search_unicode_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_search_unicode_module())
    }

    fn drain_waiters(s: &App) {
        let waiters = WAITERS.with_borrow_mut(std::mem::take);
        for wake in waiters {
            wake(s);
        }
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let was_settled = is_settled();
        let changed = SPEC.poll(s, tx);
        // `HookMode::SilentSettle` does not wake the app on `Ready` or `Failed`; notify any
        // gated split loaders and wake the window on both transitions so none wait forever.
        if !was_settled && is_settled() {
            drain_waiters(s);
            wake_app(s);
            return true;
        }
        changed
    }

    fn has_request() -> bool {
        LOAD_REQ.get()
    }

    fn take_requests() -> (bool, bool) {
        (LOAD_REQ.replace(false), false)
    }

    fn set_loading() {
        if STATE.get() == LoadState::Idle {
            STATE.set(LoadState::Loading);
        }
    }

    fn set_failed(_stale: bool) {
        LOAD_REQ.set(false);
        if STATE.get() != LoadState::Ready {
            STATE.set(LoadState::Failed);
        }
    }

    /// Returns `true` once `search_unicode` has either installed `UnicodeOps` (`Ready`) or
    /// settled failed after `SplitSlot`'s retries (`Failed`), so gated callers never hang.
    #[inline]
    fn is_settled() -> bool {
        matches!(STATE.get(), LoadState::Ready | LoadState::Failed)
    }

    /// Returns `true` once `search_unicode` has settled (`Ready` or `Failed`). Otherwise ensures
    /// a fetch is requested and registers `wake` (deduplicated) to run once on settlement.
    pub(crate) fn wait_settled(wake: fn(&App)) -> bool {
        if is_settled() {
            return true;
        }
        if opencode_search::has_unicode_ops() {
            STATE.set(LoadState::Ready);
            LOAD_REQ.set(false);
            return true;
        }
        WAITERS.with_borrow_mut(|list| {
            if !list.iter().any(|&f| std::ptr::fn_addr_eq(f, wake)) {
                list.push(wake);
            }
        });
        request_unicode_ops();
        false
    }

    fn reset_on_close() {
        LOAD_REQ.set(false);
        WAITERS.with_borrow_mut(Vec::clear);
        if !is_settled() {
            STATE.set(LoadState::Idle);
        }
    }

    /// Schedules a one-time lazy fetch of `search_unicode` on the next `jobs.poll` wake.
    pub(crate) fn request_unicode_ops() {
        if STATE.get() != LoadState::Idle || LOAD_REQ.get() {
            return;
        }
        if opencode_search::has_unicode_ops() {
            STATE.set(LoadState::Ready);
            return;
        }
        LOAD_REQ.set(true);
        SPEC.wake();
    }

    /// Requests `search_unicode` only once `chunk` is already loaded (no-op on Frame 0).
    #[inline]
    pub(crate) fn request_when_chunk_loaded(chunk: &str) {
        if STATE.get() != LoadState::Idle || LOAD_REQ.get() {
            return;
        }
        if rune::split::is_chunk_loaded(chunk) {
            request_unicode_ops();
        }
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
    pub(crate) fn setup_waker(s: &mut App, waker: Waker) {
        if opencode_search::has_unicode_ops() {
            STATE.set(LoadState::Ready);
            LOAD_REQ.set(false);
        }
        if is_settled() {
            drain_waiters(s);
            return;
        }
        SPEC.setup_waker(s, waker);
    }

    /// Discards any pending request and disarms/resets an unsettled driver on window close.
    pub(crate) fn on_close(s: &mut App) {
        SPEC.on_close(s);
        if !is_settled()
            && let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER)
        {
            driver.disarm();
            *driver = HookSplitDriver::default();
        }
    }
}
