//! Lazy WebAssembly code-splitting boundary (`#[rune::split("attachment_media")]`) for
//! `session_view`'s attachment `MediaStore` thumbnail decoding, `media:` ref fetching, bento
//! multi-image layout, cross-store pixel-budget LRU eviction, inline Markdown image store,
//! `markdown_pictures`, and image context-menu actions.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::Cell;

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

const ATTACH: u8 = 1 << 0;
const MD: u8 = 1 << 1;

const FAIL_NONE: u8 = 0;
const FAIL_TRANSIENT: u8 = 1;
const FAIL_STALE: u8 = 2;

static ATTACHMENT_MEDIA_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! {
    static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
    /// Consumers (`ATTACH` / `MD`) participating in the active attempt.
    static IN_FLIGHT: Cell<u8> = const { Cell::new(0) };
    /// Consumers whose attempt already failed (`FAIL_TRANSIENT` or `FAIL_STALE`).
    static ATTEMPTED: Cell<u8> = const { Cell::new(0) };
    /// Last recorded failure class while unsettled (`FAIL_NONE`, `FAIL_TRANSIENT`, or `FAIL_STALE`).
    static FAILURE: Cell<u8> = const { Cell::new(FAIL_NONE) };
    /// Consumers whose bridge transitioned to `Failed` in the most recent `set_failed` call.
    static LAST_FAILED: Cell<u8> = const { Cell::new(0) };
    /// Unattempted consumers that hit an already-recorded terminal stale-build failure in `poll`.
    static STALE_NOTIFY: Cell<u8> = const { Cell::new(0) };
    /// Mirrors `HookSplitLocal`'s closed state so `discard_closed` never mutates attempt tracking.
    static CLOSED: Cell<bool> = const { Cell::new(false) };
}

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
            let failed = LAST_FAILED.replace(0);
            if changed && failed & ATTACH != 0 { invalidate_deferred(s, tx); }
            if failed & MD != 0 { refresh_pending_image_menu(s, tx); }
        }),
        on_retry_pending: Some(|s, tx| {
            if IN_FLIGHT.get() & ATTACH != 0 { invalidate_deferred(s, tx); }
        }),
    },
};

fn consumer_mask(att: bool, md: bool) -> u8 {
    (if att { ATTACH } else { 0 }) | (if md { MD } else { 0 })
}

fn clear_demand() {
    IN_FLIGHT.set(0);
    ATTEMPTED.set(0);
    FAILURE.set(FAIL_NONE);
    LAST_FAILED.set(0);
    STALE_NOTIFY.set(0);
}

fn apply_loading(mask: u8) {
    if mask & ATTACH != 0 {
        DetailsSplitBridge::attachment_media_set_state(AttachmentMediaLoadState::Loading);
    }
    if mask & MD != 0 {
        DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Loading);
    }
}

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
    if CLOSED.get() {
        return (false, false);
    }
    let load_mask = consumer_mask(att_load, md_load);
    let retry_mask = consumer_mask(att_retry, md_retry);
    if (load_mask | retry_mask) == 0 {
        return (false, false);
    }
    let attempted = ATTEMPTED.get();
    let failure = FAILURE.get();
    if failure == FAIL_STALE {
        let fresh = load_mask & !attempted;
        if fresh != 0 {
            ATTEMPTED.set(attempted | fresh);
            STALE_NOTIFY.set(STALE_NOTIFY.get() | fresh);
            if fresh & ATTACH != 0 {
                DetailsSplitBridge::attachment_media_set_state(AttachmentMediaLoadState::Failed { stale: true });
            }
            if fresh & MD != 0 {
                DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Failed { stale: true });
            }
        }
        return (false, att_retry);
    }
    let demanding = (load_mask & !attempted) | retry_mask;
    if demanding == 0 {
        return (false, false);
    }
    if failure == FAIL_TRANSIENT {
        // First demand from the other consumer gets one retry without disturbing the already-failed
        // consumer; repeated passive demands stay gated until an explicit retry arrives.
        IN_FLIGHT.set(demanding);
        ATTEMPTED.set(attempted & !retry_mask);
        return (true, true);
    }
    let prev_flight = IN_FLIGHT.get();
    if prev_flight == 0 && load_mask == 0 {
        return (false, false);
    }
    IN_FLIGHT.set(prev_flight | demanding);
    ATTEMPTED.set(attempted & !retry_mask);
    if prev_flight != 0 {
        apply_loading(demanding & !prev_flight);
    }
    (att_load || md_load, att_retry || md_retry)
}

fn set_loading() {
    FAILURE.set(FAIL_NONE);
    LAST_FAILED.set(0);
    apply_loading(IN_FLIGHT.get());
}

fn set_failed(stale: bool) {
    let active = IN_FLIGHT.replace(0);
    let failed = ATTEMPTED.get() | active;
    ATTEMPTED.set(failed);
    FAILURE.set(if stale { FAIL_STALE } else { FAIL_TRANSIENT });
    // Keep untouched consumers `Idle` so their first demand still triggers an attempt; when a later
    // attempt observes a terminal stale build, upgrade any earlier transient-failed consumer too.
    let notify = if stale { failed } else { active };
    LAST_FAILED.set(notify);
    if notify & ATTACH != 0 {
        DetailsSplitBridge::attachment_media_set_state(AttachmentMediaLoadState::Failed { stale });
    }
    if notify & MD != 0 {
        DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Failed { stale });
    }
}

fn invalidate_deferred(s: &App, tx: &mut Tx) {
    if DetailsSplitBridge::attachment_media_has_deferred() {
        Tracked::touch(&s.composer_ext.attach.store);
        tx.invalidate_memos_by_prefix("");
    }
}

fn install_hooks(s: &mut App, tx: &mut Tx) {
    clear_demand();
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

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = SPEC.poll(s, tx);
    let notified = STALE_NOTIFY.replace(0);
    if notified != 0 {
        if notified & ATTACH != 0 { invalidate_deferred(s, tx); }
        if notified & MD != 0 { refresh_pending_image_menu(s, tx); }
        changed = true;
    }
    changed
}

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    CLOSED.set(false);
    SPEC.setup_waker(s, waker);
}

pub(super) fn on_close(s: &mut App) {
    CLOSED.set(true);
    SPEC.on_close(s);
    if DetailsSplitBridge::md_images_is_ready() {
        return;
    }
    LAST_FAILED.set(0);
    STALE_NOTIFY.set(0);
    if FAILURE.get() == FAIL_STALE {
        IN_FLIGHT.set(0);
        return;
    }
    let active = IN_FLIGHT.replace(0) | ATTEMPTED.replace(0);
    FAILURE.set(FAIL_NONE);
    if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&ATTACHMENT_MEDIA_SPLIT) {
        driver.disarm();
        *driver = HookSplitDriver::default();
    }
    if active & ATTACH != 0 {
        DetailsSplitBridge::attachment_media_set_state(AttachmentMediaLoadState::Idle);
    }
    if active & MD != 0 {
        DetailsSplitBridge::md_images_set_state(MdImagesLoadState::Idle);
    }
}
