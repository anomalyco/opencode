//! Generation-fenced coordination between `connect_screen`'s software QR scanner fallback and the
//! lazy `connect` Wasm chunk (`rqrr`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rune::Tx;

use super::split::{self, CONNECT_SPLIT};
use crate::App;

static QR_FAILED_GEN: AtomicU64 = AtomicU64::new(0);
static QR_FAILED_STALE: AtomicBool = AtomicBool::new(false);

/// Status of the lazy `rqrr` software QR decoder hosted inside the `connect` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QrDecoderState {
    Loading,
    Ready,
    Failed { stale: bool },
}

pub(super) fn record_failed(scan_gen: u64, stale: bool) {
    QR_FAILED_STALE.store(stale, Ordering::Release);
    QR_FAILED_GEN.fetch_max(scan_gen, Ordering::AcqRel);
}

/// Starts loading (or retries after failure) the `connect` chunk so the pure-Rust `rqrr` QR
/// decoder fallback becomes ready when the browser lacks native `BarcodeDetector` support.
pub(crate) fn request_qr_decoder(s: &mut App, scan_gen: u64, tx: &mut Tx) {
    if scan_gen == 0 || split::ready_or_loaded(s).is_some() {
        return;
    }
    if scan_gen <= QR_FAILED_GEN.load(Ordering::Acquire) {
        return;
    }
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        if st.qr_scan_gen.is_some_and(|cur| scan_gen <= cur) {
            return;
        }
        st.qr_scan_gen = Some(scan_gen);
    }
    split::start_or_enqueue(s, None, Some(tx));
}

/// Clears the active software-QR waiter when a scanner stops or closes.
pub(crate) fn cancel_qr_scan(s: &mut App, scan_gen: u64) {
    let direct_open = split::any_direct_open_untracked(s);
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
    if st.qr_scan_gen == Some(scan_gen) {
        st.qr_scan_gen = None;
        if st.maybe_reset_requested(direct_open) {
            s.kernel.slots.touch(&CONNECT_SPLIT);
        }
    }
}

/// Returns whether the software QR decoder for `scan_gen` is loading, ready, or terminally failed.
pub(crate) fn qr_decoder_state(scan_gen: u64) -> QrDecoderState {
    if split::loaded_module().is_some() {
        return QrDecoderState::Ready;
    }
    if scan_gen > 0 && QR_FAILED_GEN.load(Ordering::Acquire) >= scan_gen {
        return QrDecoderState::Failed { stale: QR_FAILED_STALE.load(Ordering::Acquire) };
    }
    QrDecoderState::Loading
}

pub(crate) fn decode_qr_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    (split::loaded_module()?.decode_qr_rgba)(width, height, rgba)
}
