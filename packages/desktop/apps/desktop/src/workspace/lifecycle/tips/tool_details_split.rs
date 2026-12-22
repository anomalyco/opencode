//! Lazy WebAssembly code-splitting boundary (`#[rune::split("tool_details")]`) for
//! `session_view::tools::details`'s Execute View code sheet (`overlay_inner`,
//! `resolve_prepared`, `build_details`, `DETAILS_CACHE`, and `calls`, `chrome`, `lines`, `tree`,
//! and `zone`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds call `tools::details::overlay_inner` directly with zero hook indirection.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

pub(super) use imp::{on_close, setup_waker};

mod imp {
    use opencode_kernel::Slot;
    use rune::{Tracked, Tx, WakeKey, Waker};
    use session_view::diagram::DetailsSplitBridge;

    use crate::App;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"tl_dtls0"`, LSB `0`).
    const TOOL_DETAILS_WAKE_KEY: WakeKey = WakeKey::new(0x746c_5f64_746c_7330);
    const SURFACE_NAME: &str = "tool details";

    static TOOL_DETAILS_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &TOOL_DETAILS_SPLIT,
        local: &LOCAL,
        wake_key: TOOL_DETAILS_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || {
            DetailsSplitBridge::tool_details_register_host(
                || SPEC.wake(),
                |h| reload_or_toast(h, SURFACE_NAME),
            );
        },
        has_request: DetailsSplitBridge::tool_details_has_request,
        take_requests: DetailsSplitBridge::tool_details_take_requests,
        set_loading: DetailsSplitBridge::tool_details_set_loading,
        set_failed: DetailsSplitBridge::tool_details_set_failed,
        on_close_discard: Some(DetailsSplitBridge::tool_details_reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                if changed && DetailsSplitBridge::tool_details_has_deferred() {
                    Tracked::touch(&s.timeline_fx.expanded);
                    tx.instant();
                }
            }),
            on_retry_pending: Some(|s, tx| {
                if DetailsSplitBridge::tool_details_has_deferred() {
                    Tracked::touch(&s.timeline_fx.expanded);
                    tx.instant();
                }
            }),
        },
    };

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        DetailsSplitBridge::install_for::<App>();
        if DetailsSplitBridge::tool_details_take_deferred()
            || session_view::tools::details_open(s)
        {
            Tracked::touch(&s.timeline_fx.expanded);
        }
        tx.instant();
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("tool_details")]
        pub(super) async fn load_tool_details_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_tool_details_module())
    }

    fn reset_driver(s: &mut App) {
        if DetailsSplitBridge::tool_details_should_reset_driver()
            && let Some(driver) = s.kernel.slots.try_get_mut_untracked(&TOOL_DETAILS_SPLIT)
        {
            *driver = HookSplitDriver::default();
        }
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        if DetailsSplitBridge::tool_details_is_ready()
            || DetailsSplitBridge::tool_details_is_closed()
        {
            return SPEC.poll(s, tx);
        }
        if !session_view::tools::details_open(s) {
            DetailsSplitBridge::tool_details_cancel_pending();
            reset_driver(s);
            tx.cancel_wake(TOOL_DETAILS_WAKE_KEY);
            return false;
        }
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        DetailsSplitBridge::tool_details_open();
        SPEC.setup_waker(s, waker);
    }

    /// Clears pending tool-details load requests and resets in-flight driver state on window close.
    pub(in super::super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
        reset_driver(s);
    }
}
