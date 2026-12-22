//! Lazy WebAssembly code-splitting boundary (`#[rune::split("attachment_media")]`) for
//! `session_view`'s attachment `MediaStore` thumbnail decoding, `media:` ref fetching, bento
//! multi-image layout, cross-store pixel-budget LRU eviction, inline Markdown image store,
//! `markdown_pictures`, and image context-menu actions.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kernel::Slot;
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::diagram::DetailsSplitBridge;
use session_view::images::AttachmentMediaLoadState;
use session_view::images::markdown::MdImagesLoadState;

use crate::App;
use crate::shell::menus::popup::context::{clear_pending_image_menu, refresh_pending_image_menu};
use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
};
use crate::surfaces::split::reload_browser_page;

/// Unique even ASCII `WakeKey` (`b"att_medp"`, LSB `0`).
const ATTACHMENT_MEDIA_WAKE_KEY: WakeKey = WakeKey::new(0x6174_745f_6d65_6470);
const SURFACE_NAME: &str = "attachment media";

static ATTACHMENT_MEDIA_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &ATTACHMENT_MEDIA_SPLIT,
    local: &LOCAL,
    wake_key: ATTACHMENT_MEDIA_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host,
    has_request,
    take_requests,
    set_loading,
    set_failed,
    on_close_discard: Some(clear_pending_image_menu),
    mode: HookMode::Retryable {
        surface: SURFACE_NAME,
        stale_toast: StaleToast::OnRetry,
        on_failed: Some(|s, tx, changed| {
            if changed { invalidate_deferred(s, tx); }
            refresh_pending_image_menu(s, tx);
        }),
        on_retry_pending: Some(|s, tx| invalidate_deferred(s, tx)),
    },
};

fn register_host() {
    DetailsSplitBridge::attachment_media_register_wake(|| SPEC.wake());
    DetailsSplitBridge::attachment_media_register_reload(|| { let _reloaded = reload_browser_page(); });
    DetailsSplitBridge::md_images_register_wake(|| SPEC.wake());
}

fn has_request() -> bool {
    DetailsSplitBridge::attachment_media_has_request() || DetailsSplitBridge::md_images_has_request()
}

fn take_requests() -> (bool, bool) {
    let (att_load, att_retry) = DetailsSplitBridge::attachment_media_take_requests();
    let (md_load, md_retry) = DetailsSplitBridge::md_images_take_requests();
    (att_load || md_load, att_retry || md_retry)
}

fn set_loading() {
    DetailsSplitBridge::attachment_media_set_state(AttachmentMediaLoadState::Loading);
    DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Loading);
}

fn set_failed(stale: bool) {
    DetailsSplitBridge::attachment_media_set_state(AttachmentMediaLoadState::Failed { stale });
    DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Failed { stale });
}

fn invalidate_deferred(s: &App, tx: &mut Tx) {
    if DetailsSplitBridge::attachment_media_has_deferred() {
        Tracked::touch(&s.composer_ext.attach.store);
        tx.invalidate_memos_by_prefix("");
    }
}

fn install_hooks(s: &mut App, tx: &mut Tx) {
    let att_deferred = DetailsSplitBridge::attachment_media_install::<App>();
    DetailsSplitBridge::attachment_media_set_state(AttachmentMediaLoadState::Ready);
    if att_deferred {
        DetailsSplitBridge::attachment_media_bump_version();
    }
    let md_deferred = DetailsSplitBridge::md_images_install::<App>();
    DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Ready);
    if md_deferred {
        DetailsSplitBridge::md_images_bump_version();
    }
    if att_deferred || md_deferred {
        Tracked::touch(&s.composer_ext.attach.store);
        tx.invalidate_memos_by_prefix("");
    }
    refresh_pending_image_menu(s, tx);
    tx.instant();
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("attachment_media")]
    pub(super) async fn load_attachment_media_module() -> HookModule { HookModule(install_hooks) }
}

fn load_boxed() -> HookFuture { Box::pin(loader::load_attachment_media_module()) }
fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
