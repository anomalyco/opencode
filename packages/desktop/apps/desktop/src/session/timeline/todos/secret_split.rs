//! Lazy WebAssembly code-splitting boundary (`#[rune::split("secret_forms")]`) for
//! `session_view`'s `dock::secret`, `tools::secret`, and `question_row` renderers.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tx, WakeKey, Waker};
use session_view::dock::secret::{
    SecretFormsLoadState, has_deferred, has_request, install_split_hooks, register_host,
    set_load_state, take_deferred, take_requests,
};

use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
    invalidate_instant, reload_or_toast,
};
use crate::{App, question::QUESTION};

/// Unique even ASCII `WakeKey` (`b"secrfmsp"`, LSB `0`).
const SECRET_FORMS_WAKE_KEY: WakeKey = WakeKey::new(0x7365_6372_666d_7370);
const SURFACE_NAME: &str = "secret and question forms";

static SECRET_FORMS_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &SECRET_FORMS_SPLIT,
    local: &LOCAL,
    wake_key: SECRET_FORMS_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME)),
    has_request,
    take_requests,
    set_loading: || set_load_state(SecretFormsLoadState::Loading),
    set_failed: |stale| set_load_state(SecretFormsLoadState::Failed { stale }),
    on_close_discard: None,
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: Some(|s, tx, changed| { if changed { invalidate_deferred(s, tx, has_deferred()); } }),
        on_retry_pending: Some(|s, tx| invalidate_deferred(s, tx, has_deferred())),
    },
};

fn invalidate_deferred(s: &App, tx: &mut Tx, (deferred, deferred_dock): (bool, bool)) {
    if deferred_dock && let Some(dock) = s.kernel.slots.try_untracked(&QUESTION) {
        dock.clear_rendered();
        s.kernel.slots.touch(&QUESTION);
    }
    if deferred || deferred_dock { invalidate_instant(tx); }
}

fn install_hooks(s: &mut App, tx: &mut Tx) {
    install_split_hooks::<App>();
    set_load_state(SecretFormsLoadState::Ready);
    invalidate_deferred(s, tx, take_deferred());
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("secret_forms")]
    pub(super) async fn load_secret_forms_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_secret_forms_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `App::deliverer()` waker before Frame 0 with no per-frame poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
