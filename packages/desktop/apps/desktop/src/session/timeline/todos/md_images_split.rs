//! Lazy WebAssembly code-splitting boundary (`#[rune::split("attachment_media", symbol = "md_images")]`) for
//! `session_view`'s inline Markdown image store, `markdown_pictures`, and image context-menu actions.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::diagram::DetailsSplitBridge;
use session_view::images::markdown::MdImagesLoadState;

use crate::App;
use crate::shell::menus::popup::context::{clear_pending_image_menu, refresh_pending_image_menu};
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
};

/// Unique even ASCII `WakeKey` (`b"md_img_p"`, LSB `0`).
const MD_IMAGES_WAKE_KEY: WakeKey = WakeKey::new(0x6d64_5f69_6d67_5f70);
const SURFACE_NAME: &str = "Markdown images";

static MD_IMAGES_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &MD_IMAGES_SPLIT,
    local: &LOCAL,
    wake_key: MD_IMAGES_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || DetailsSplitBridge::md_images_register_wake(|| SPEC.wake()),
    has_request: DetailsSplitBridge::md_images_has_request,
    take_requests: DetailsSplitBridge::md_images_take_requests,
    set_loading: || DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Loading),
    set_failed: |stale| DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Failed { stale }),
    on_close_discard: Some(clear_pending_image_menu),
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::Once,
        on_failed: Some(|s, tx, _| refresh_pending_image_menu(s, tx)),
        on_retry_pending: None,
    },
};

fn install_hooks(s: &mut App, tx: &mut Tx) {
    let deferred = DetailsSplitBridge::md_images_install::<App>();
    DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Ready);
    if deferred {
        DetailsSplitBridge::md_images_bump_version();
        Tracked::touch(&s.composer_ext.attach.store);
        tx.invalidate_memos_by_prefix("");
    }
    refresh_pending_image_menu(s, tx);
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("attachment_media", symbol = "md_images")]
    pub(super) async fn load_md_images_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_md_images_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
