//! Generation-fenced coordination and lazy WebAssembly code-splitting boundary
//! (`#[rune::split("connect_qr")]`) between `connect_screen`'s software QR scanner fallback and
//! `rqrr`.
//!
//! Only compiled under `target_arch = "wasm32"` (declared in [`super`]). On split web builds
//! (`rune_wasm_split`), `decode_qr_rgba_impl` and `rqrr` live strictly in `connect_qr` and download
//! only when a user opens the camera QR scanner on a browser without native `BarcodeDetector`. On
//! unsplit `-Dev` web builds, [`SplitSlot::load`] resolves synchronously in zero frames, matching
//! [`super::split`] while preserving the `on_qr_decoder_failed` and [`QrDecoderState`] contract.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rune::lazy::{LazyError, LazyState};
use rune::split::{SplitError, SplitSlot, slot};
use rune::{Tx, Waker};

use super::split::CONNECT_SPLIT;
use crate::App;

/// Process-wide loaded vtable and terminal failure high-water mark for `camera.rs` JS frame
/// callbacks (invoked without `&App`).
static LOADED_QR: OnceLock<QrDecoderModule> = OnceLock::new();
static QR_FAILED_GEN: AtomicU64 = AtomicU64::new(0);
static QR_FAILED_STALE: AtomicBool = AtomicBool::new(false);

/// `Copy` vtable of plain function pointers returned across `#[rune::split("connect_qr")]`.
#[derive(Clone, Copy)]
pub(crate) struct QrDecoderModule {
    decode_qr_rgba: fn(u32, u32, &[u8]) -> Option<String>,
}

/// Explicit waiter phase for the `connect_qr` split slot, pairing every active request with its
/// non-zero scan generation so a request without a generation is unrepresentable.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum QrPhase {
    #[default]
    Idle,
    /// A scan requested loading or retrying `connect_qr`; the slot has not yet become active.
    PendingStart(u64),
    /// A scan is waiting on an active load or retry in [`QrSplit::slot`].
    Waiting(u64),
}

impl QrPhase {
    const fn scan_gen(self) -> Option<u64> {
        match self {
            Self::Idle => None,
            Self::PendingStart(scan_gen) | Self::Waiting(scan_gen) => Some(scan_gen),
        }
    }
}

/// Per-window loader slot and active generation waiter stored in [`CONNECT_SPLIT`].
pub(super) struct QrSplit {
    slot: SplitSlot<QrDecoderModule>,
    phase: QrPhase,
}

impl Default for QrSplit {
    fn default() -> Self {
        Self { slot: slot(load_qr_decoder_module), phase: QrPhase::Idle }
    }
}

impl QrSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        self.slot.set_waker(waker);
    }

    fn is_active(&self) -> bool {
        self.slot.is_loading() || self.slot.is_waiting_retry()
    }

    fn needs_poll(&self) -> bool {
        self.is_active() || self.phase != QrPhase::Idle
    }

    fn kick(&mut self, scan_gen: u64, tx: &mut Tx) -> bool {
        let started = if self.slot.is_idle() {
            self.slot.load(tx)
        } else if self.slot.is_failed() {
            self.slot.retry(tx)
        } else {
            false
        };
        self.phase = if started || self.is_active() {
            QrPhase::Waiting(scan_gen)
        } else {
            QrPhase::PendingStart(scan_gen)
        };
        started
    }
}

#[rune::split("connect_qr")]
pub(crate) async fn load_qr_decoder_module() -> QrDecoderModule {
    QrDecoderModule { decode_qr_rgba: crate::servers::connect_screen::decode_qr_rgba_impl }
}

/// Status of the lazy `rqrr` software QR decoder hosted inside the `connect_qr` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QrDecoderState {
    Loading,
    Ready,
    Failed { stale: bool },
}

enum PollOutcome {
    Pending,
    Ready(QrDecoderModule),
    Failed { stale: bool, scan_gen: u64 },
}

#[inline]
fn ready_module(s: &App) -> Option<QrDecoderModule> {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT)?.qr.slot.value().copied()
}

#[inline]
fn cache_module(module: QrDecoderModule) -> bool {
    LOADED_QR.set(module).is_ok()
}

fn record_failed(scan_gen: u64, stale: bool) {
    QR_FAILED_STALE.store(stale, Ordering::Release);
    QR_FAILED_GEN.fetch_max(scan_gen, Ordering::AcqRel);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn wake_for_poll(s: &App) {
    super::split::wake_app(s);
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn wake_for_poll(_s: &App) {}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn finish_request(s: &mut App, changed: bool, tx: &mut Tx) {
    if ready_module(s).is_some() {
        poll(s, tx);
    } else if changed {
        wake_for_poll(s);
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn finish_request(s: &mut App, _changed: bool, tx: &mut Tx) {
    poll(s, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn notify_failed(s: &mut App, scan_gen: u64, stale: bool, tx: &mut Tx) -> bool {
    super::split::notify_qr_decoder_failed(s, scan_gen, stale, tx)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn notify_failed(s: &mut App, scan_gen: u64, stale: bool, tx: &mut Tx) -> bool {
    crate::servers::connect_screen::on_qr_decoder_failed(s, scan_gen, stale, tx);
    true
}

pub(super) fn needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&CONNECT_SPLIT).is_some_and(|st| st.qr.needs_poll())
}

/// Polls the `connect_qr` split slot, publishes the loaded vtable to [`LOADED_QR`], and notifies
/// `connect_screen` when an active scan generation settles in failure.
///
/// If a scan was cancelled while loading or awaiting retry backoff (`QrPhase::Idle`),
/// resets the active slot with the real `tx` before calling `slot.poll(tx)` so no automatic retry
/// fires and any armed wake timer is cancelled (preserving the attached `app_waker` and leaving
/// `Idle`, `Ready`, and `Failed` slots untouched).
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if !needs_poll(s) {
        return false;
    }
    let (touched, outcome) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else {
            return false;
        };
        let (scan_gen, mut changed) = match st.qr.phase {
            QrPhase::Idle => {
                if st.qr.is_active() {
                    st.qr.slot.reset(tx);
                }
                return false;
            }
            QrPhase::PendingStart(scan_gen) => (scan_gen, st.qr.kick(scan_gen, tx)),
            QrPhase::Waiting(scan_gen) => (scan_gen, false),
        };
        changed |= st.qr.slot.poll(tx);
        let outcome = match st.qr.slot.state() {
            LazyState::Ready(m) => {
                let module = *m;
                st.qr.phase = QrPhase::Idle;
                changed = true;
                PollOutcome::Ready(module)
            }
            LazyState::Failed(err) => {
                let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
                st.qr.phase = QrPhase::Idle;
                record_failed(scan_gen, stale);
                changed = true;
                PollOutcome::Failed { stale, scan_gen }
            }
            LazyState::Idle | LazyState::Loading => PollOutcome::Pending,
        };
        (changed, outcome)
    };
    match outcome {
        PollOutcome::Pending => touched,
        PollOutcome::Ready(module) => {
            let installed = cache_module(module);
            touched || installed
        }
        PollOutcome::Failed { stale, scan_gen } => {
            let notified = notify_failed(s, scan_gen, stale, tx);
            touched || notified
        }
    }
}

/// Starts loading (or retries after failure) the `connect_qr` chunk so the pure-Rust `rqrr` QR
/// decoder fallback becomes ready when the browser lacks native `BarcodeDetector` support.
pub(crate) fn request_qr_decoder(s: &mut App, scan_gen: u64, tx: &mut Tx) {
    if scan_gen == 0 || LOADED_QR.get().is_some() {
        return;
    }
    if let Some(module) = ready_module(s) {
        cache_module(module);
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) {
            st.qr.phase = QrPhase::Idle;
        }
        return;
    }
    if scan_gen <= QR_FAILED_GEN.load(Ordering::Acquire) {
        return;
    }
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT);
        if st.qr.phase.scan_gen().is_some_and(|cur| scan_gen <= cur) {
            return;
        }
        let was_idle = st.qr.phase == QrPhase::Idle;
        let started = st.qr.kick(scan_gen, tx);
        started || was_idle
    };
    finish_request(s, changed, tx);
}

/// Clears the active software-QR waiter when a scanner stops or closes so a cancelled scan neither
/// starts a deferred `connect_qr` fetch in [`poll`] nor surfaces a failure callback. Wakes [`poll`]
/// if a load or retry backoff is currently active so [`SplitSlot::reset`] runs promptly with `tx`.
pub(crate) fn cancel_qr_scan(s: &mut App, scan_gen: u64) {
    let active = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&CONNECT_SPLIT) else { return };
        if st.qr.phase.scan_gen() != Some(scan_gen) {
            return;
        }
        st.qr.phase = QrPhase::Idle;
        st.qr.is_active()
    };
    if active {
        wake_for_poll(s);
    }
}

/// Returns whether the software QR decoder for `scan_gen` is loading, ready, or terminally failed.
pub(crate) fn qr_decoder_state(scan_gen: u64) -> QrDecoderState {
    if LOADED_QR.get().is_some() {
        return QrDecoderState::Ready;
    }
    if scan_gen > 0 && QR_FAILED_GEN.load(Ordering::Acquire) >= scan_gen {
        return QrDecoderState::Failed { stale: QR_FAILED_STALE.load(Ordering::Acquire) };
    }
    QrDecoderState::Loading
}

pub(crate) fn decode_qr_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    (LOADED_QR.get()?.decode_qr_rgba)(width, height, rgba)
}
