//! Process-global controller and RAII slot-lease manager for the optional shared-fence GPU frame
//! lane between `opencode-feature-office` and `opencode-office-engine`.
//!
//! Zero `unsafe` code lives here: Windows D3D12 shared handle opening, copying into a pooled
//! `Bgra8Unorm` texture, and per-slot `ID3D12Fence` release signaling all go through Rune's safe
//! `rune::native_surface::windows` API inside `compositor.rs`.
//!
//! Non-Windows targets (macOS, Linux, wasm32) always remain in [`GpuLaneState::FallbackBytes`].

mod machine;

#[cfg(target_os = "windows")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "windows")]
use office_protocol::{GpuAlphaMode, GpuColorSpace, GpuPixelFormat, MAX_GPU_POOL_SLOTS};
use office_protocol::{
    AdapterLuid, GpuFrame, GpuLaneCapabilities, GpuLaneStatus, GpuPoolSlot, GpuSlotRelease, Request,
};

pub use machine::{GpuLaneState, PendingOffer, RegisteredSlot, SlotWatermark};
use machine::{GpuLaneEffect, GpuLaneEvent, step};

/// RAII lease for one accepted, not-yet-imported Windows shared GPU frame.
///
/// Guarantees a slot credit is ALWAYS returned to `opencode-office-engine` even if the page is
/// scrolled off, evicted, superseded by a newer ticket, or its document is closed before
/// `OfficeCompositor::prepare` imports it.
#[cfg(target_os = "windows")]
pub struct GpuFrameLease {
    pub epoch: u64,
    pub slot_id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub texture_name: String,
    pub release_fence_name: String,
    pub release_fence_value: u64,
    released: AtomicBool,
}

#[cfg(target_os = "windows")]
impl GpuFrameLease {
    /// Marks the frame as imported on Rune's D3D12 queue (which already queued a signal on
    /// `release_fence_name` for `release_fence_value`) and returns the `FenceSignaled` credit.
    pub fn mark_fence_signaled(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            clear_slot_in_flight(self.epoch, self.slot_id, self.generation);
            if is_epoch_active(self.epoch) {
                crate::engine::send(
                    Request::ReleaseGpuSlot {
                        epoch: self.epoch,
                        slot_id: self.slot_id,
                        generation: self.generation,
                        release: GpuSlotRelease::FenceSignaled { fence_value: self.release_fence_value },
                    },
                    None,
                );
            }
        }
    }

    /// Suppresses individual slot release after `DisableGpuLane` already tore down `self.epoch`.
    pub fn mark_abandoned(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            clear_slot_in_flight(self.epoch, self.slot_id, self.generation);
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for GpuFrameLease {
    fn drop(&mut self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            clear_slot_in_flight(self.epoch, self.slot_id, self.generation);
            if is_epoch_active(self.epoch) {
                crate::engine::send(
                    Request::ReleaseGpuSlot {
                        epoch: self.epoch,
                        slot_id: self.slot_id,
                        generation: self.generation,
                        release: GpuSlotRelease::Discarded,
                    },
                    None,
                );
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn clear_slot_in_flight(epoch: u64, slot_id: u32, generation: u64) {
    if !is_epoch_active(epoch) {
        return;
    }
    let mut guard = controller().lock().unwrap_or_else(|e| e.into_inner());
    if let GpuLaneState::Active { epoch: cur, slots, .. } = &mut guard.state
        && *cur == epoch
        && let Some(slot) = slots.get_mut(&slot_id)
        && slot.generation == generation
    {
        slot.in_flight = false;
    }
}

struct Controller {
    state: GpuLaneState,
    next_epoch: u64,
}

static CONTROLLER: OnceLock<Mutex<Controller>> = OnceLock::new();
/// Lock-free mirror of the currently active GPU lane epoch (`0` when not `Active`).
static ACTIVE_EPOCH: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "windows")]
static HAS_CAPS: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static NEEDS_DEVICE_BIND: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static LAST_OBSERVED_LUID: AtomicU64 = AtomicU64::new(0);
/// Per-slot monotonic retire counters so every window compositor independently drops cached
/// `NativeSurface` entries immediately after `Response::GpuSlotRetired`.
#[cfg(target_os = "windows")]
const _: () = assert!(MAX_GPU_POOL_SLOTS == 6);
#[cfg(target_os = "windows")]
static SLOT_RETIRE_GEN: [AtomicU64; MAX_GPU_POOL_SLOTS as usize] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

fn controller() -> &'static Mutex<Controller> {
    CONTROLLER.get_or_init(|| Mutex::new(Controller { state: GpuLaneState::default(), next_epoch: 0 }))
}

fn mirror_state(state: &GpuLaneState) {
    let ep = match state {
        GpuLaneState::Active { epoch, .. } => *epoch,
        _ => 0,
    };
    ACTIVE_EPOCH.store(ep, Ordering::Release);
    #[cfg(target_os = "windows")]
    {
        HAS_CAPS.store(state.has_caps(), Ordering::Release);
        NEEDS_DEVICE_BIND.store(state.needs_device_bind(), Ordering::Release);
    }
}

/// Fast lock-free check whether `epoch` is the currently active GPU lane epoch.
pub(crate) fn is_epoch_active(epoch: u64) -> bool {
    epoch != 0 && ACTIVE_EPOCH.load(Ordering::Acquire) == epoch
}

/// Fast lock-free check whether any shared GPU lane epoch is currently active.
pub(crate) fn is_any_epoch_active() -> bool {
    ACTIVE_EPOCH.load(Ordering::Acquire) != 0
}

/// Currently active GPU lane epoch, or `None` when running in byte-pipe mode.
#[cfg(target_os = "windows")]
pub(crate) fn active_epoch() -> Option<u64> {
    let ep = ACTIVE_EPOCH.load(Ordering::Acquire);
    (ep != 0).then_some(ep)
}

/// Current monotonic retirement generation for `slot_id` (Windows).
#[cfg(target_os = "windows")]
pub(crate) fn slot_retire_gen(slot_id: u32) -> u64 {
    SLOT_RETIRE_GEN
        .get(slot_id as usize)
        .map_or(0, |c| c.load(Ordering::Acquire))
}

/// Returns a snapshot of the host GPU lane state machine (useful for diagnostics).
pub fn state_snapshot() -> GpuLaneState {
    controller().lock().unwrap_or_else(|e| e.into_inner()).state.clone()
}

/// Returns the presenting window's Windows DXGI adapter LUID via Rune's safe `NativeSurface` API.
#[cfg(target_os = "windows")]
pub(crate) fn host_adapter_luid() -> Option<AdapterLuid> {
    rune::native_surface::windows::adapter_luid().map(|(high, low)| AdapterLuid { high, low })
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn host_adapter_luid() -> Option<AdapterLuid> {
    None
}

#[cfg(target_os = "windows")]
#[allow(clippy::disallowed_methods)]
fn gpu_lane_enabled() -> bool {
    !std::env::var("OPENCODE_OFFICE_GPU_LANE")
        .is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false"))
}

#[cfg(not(target_os = "windows"))]
fn gpu_lane_enabled() -> bool {
    false
}

/// Generates a 128-bit unpredictable lowercase ASCII hex session token using the OS CSPRNG
/// (`getrandom::fill`). Fails closed (`None`) if OS randomness is unavailable.
#[cfg(target_os = "windows")]
fn generate_session_nonce() -> Option<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    let mut out = String::with_capacity(office_protocol::gpu::SESSION_NONCE_HEX_LEN);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Some(out)
}

#[cfg(not(target_os = "windows"))]
fn generate_session_nonce() -> Option<String> {
    None
}

fn dispatch(build: impl FnOnce(&mut Controller) -> GpuLaneEvent) -> bool {
    let effects = {
        let mut guard = controller().lock().unwrap_or_else(|e| e.into_inner());
        let event = build(&mut guard);
        let effects = step(&mut guard.state, event);
        mirror_state(&guard.state);
        effects
    };
    let mut invalidate = false;
    for effect in effects {
        match effect {
            GpuLaneEffect::SendConfigure(offer) => {
                crate::engine::send(Request::ConfigureGpuLane { offer }, None);
            }
            GpuLaneEffect::SendDisable { epoch, reason } => {
                crate::engine::send(Request::DisableGpuLane { epoch, reason }, None);
            }
            GpuLaneEffect::InvalidatePending => {
                invalidate = true;
            }
            GpuLaneEffect::RetireSurfaceSlot(slot_id) => {
                #[cfg(target_os = "windows")]
                if let Some(counter) = SLOT_RETIRE_GEN.get(slot_id as usize) {
                    counter.fetch_add(1, Ordering::Release);
                }
                #[cfg(not(target_os = "windows"))]
                let _ = slot_id;
            }
            GpuLaneEffect::LogWarning(msg) => {
                eprintln!("{msg}");
            }
        }
    }
    invalidate
}

/// Processes optional GPU frame lane capabilities from `Response::Hello`.
/// Avoids reading environment flags or generating a CSPRNG nonce when the engine is byte-only.
pub(crate) fn on_engine_hello(caps: Option<GpuLaneCapabilities>) -> bool {
    let compatible = caps.as_ref().is_some_and(GpuLaneCapabilities::supports_windows_d3d12);
    let enabled = if cfg!(target_os = "windows") {
        !compatible || gpu_lane_enabled()
    } else {
        false
    };
    let host_luid = if compatible && enabled { host_adapter_luid() } else { None };
    #[cfg(target_os = "windows")]
    LAST_OBSERVED_LUID.store(pack_luid(host_luid), Ordering::Relaxed);
    dispatch(|c| {
        c.next_epoch = c.next_epoch.saturating_add(1);
        let epoch = c.next_epoch;
        let nonce = if enabled && host_luid.is_some() {
            generate_session_nonce()
        } else {
            None
        };
        GpuLaneEvent::EngineHello { caps, host_luid, epoch, nonce, enabled }
    })
}

/// Fast per-frame device & adapter LUID check called by `OfficeCompositor::prepare` on Windows.
/// Does a single relaxed atomic load when no Office sidecar with GPU capabilities is active,
/// skipping env reads, CSPRNG generation, and mutex locks when Office is unused.
#[cfg(target_os = "windows")]
pub(crate) fn sync_host_device(device: rune::compose::DeviceKey, device_reset: bool) -> bool {
    if !HAS_CAPS.load(Ordering::Acquire) {
        return false;
    }
    let luid = host_adapter_luid();
    let packed = pack_luid(luid);
    if !device_reset
        && !NEEDS_DEVICE_BIND.load(Ordering::Acquire)
        && LAST_OBSERVED_LUID.load(Ordering::Relaxed) == packed
    {
        return false;
    }
    LAST_OBSERVED_LUID.store(packed, Ordering::Relaxed);
    dispatch(|c| {
        let enabled = gpu_lane_enabled();
        let needs_offer = enabled && c.state.needs_offer(device, luid, device_reset);
        let (epoch, nonce) = if needs_offer {
            c.next_epoch = c.next_epoch.saturating_add(1);
            (c.next_epoch, generate_session_nonce())
        } else {
            (c.next_epoch, None)
        };
        GpuLaneEvent::HostAdapterChanged { device, luid, device_reset, epoch, nonce, enabled }
    })
}

#[cfg(target_os = "windows")]
fn pack_luid(luid: Option<AdapterLuid>) -> u64 {
    match luid {
        Some(l) => (u64::from(l.high as u32) << 32) | u64::from(l.low),
        None => 0,
    }
}

pub(crate) fn on_engine_status(status: GpuLaneStatus) -> bool {
    dispatch(|_| GpuLaneEvent::EngineStatus(status))
}

pub(crate) fn on_slot_registered(slot: GpuPoolSlot) -> bool {
    dispatch(|_| GpuLaneEvent::RegisterSlot(slot))
}

pub(crate) fn on_slot_retired(epoch: u64, slot_id: u32, generation: u64) -> bool {
    dispatch(|_| GpuLaneEvent::RetireSlot { epoch, slot_id, generation })
}

#[cfg(target_os = "windows")]
pub(crate) fn report_import_failed(epoch: u64, reason: String) -> bool {
    dispatch(|_| GpuLaneEvent::ImportFailed { epoch, reason })
}

pub(crate) fn on_engine_stopped() -> bool {
    #[cfg(target_os = "windows")]
    LAST_OBSERVED_LUID.store(0, Ordering::Relaxed);
    dispatch(|_| GpuLaneEvent::EngineStopped)
}

/// Immediately returns a `Discarded` release credit for a stale/rejected GPU frame when its epoch
/// is still active so shared pool slots never leak.
pub(crate) fn discard_unaccepted_frame(frame: &GpuFrame) {
    if is_epoch_active(frame.epoch) {
        crate::engine::send(
            Request::ReleaseGpuSlot {
                epoch: frame.epoch,
                slot_id: frame.slot_id,
                generation: frame.generation,
                release: GpuSlotRelease::Discarded,
            },
            None,
        );
    }
}

/// Validates an incoming GPU frame against the active pool slot, format/color/alpha contract,
/// dimensions, single-lease exclusivity, and per-slot monotonic release fence, returning an RAII
/// [`GpuFrameLease`].
#[cfg(target_os = "windows")]
pub(crate) fn acquire_frame_lease(frame: &GpuFrame) -> Result<GpuFrameLease, FrameReject> {
    let mut guard = controller().lock().unwrap_or_else(|e| e.into_inner());
    let GpuLaneState::Active { epoch, slots, watermarks, .. } = &mut guard.state else {
        return Err(FrameReject::StaleEpoch);
    };
    if frame.epoch != *epoch {
        return Err(FrameReject::StaleEpoch);
    }
    let check = (|| -> Result<GpuFrameLease, String> {
        if frame.format != GpuPixelFormat::Bgra8Unorm {
            return Err("GPU frame pixel format must be bgra8_unorm".to_owned());
        }
        if frame.color_space != GpuColorSpace::Srgb {
            return Err("GPU frame color space must be srgb".to_owned());
        }
        if frame.alpha != GpuAlphaMode::Straight {
            return Err("GPU frame alpha mode must be straight".to_owned());
        }
        if frame.producer_fence_value == 0 || frame.release_fence_value == 0 {
            return Err("GPU frame fence values must be non-zero".to_owned());
        }
        let slot = slots
            .get_mut(&frame.slot_id)
            .ok_or_else(|| format!("GPU frame referenced unregistered slot {}", frame.slot_id))?;
        if slot.in_flight {
            return Err(format!(
                "concurrent GPU frame published on already-leased slot {}",
                frame.slot_id
            ));
        }
        if slot.generation != frame.generation {
            return Err(format!(
                "GPU frame generation {} did not match registered slot {} generation {}",
                frame.generation, frame.slot_id, slot.generation
            ));
        }
        if slot.width != frame.width || slot.height != frame.height {
            return Err(format!(
                "GPU frame size {}x{} did not match registered slot size {}x{}",
                frame.width, frame.height, slot.width, slot.height
            ));
        }
        let wm = watermarks.entry(frame.slot_id).or_default();
        if frame.release_fence_value <= wm.last_release_fence_value {
            return Err(format!(
                "GPU frame release fence {} did not advance past {} on slot {}",
                frame.release_fence_value, wm.last_release_fence_value, frame.slot_id
            ));
        }
        wm.last_release_fence_value = frame.release_fence_value;
        slot.in_flight = true;
        Ok(GpuFrameLease {
            epoch: frame.epoch,
            slot_id: frame.slot_id,
            generation: frame.generation,
            width: frame.width,
            height: frame.height,
            texture_name: slot.texture_name.clone(),
            release_fence_name: slot.release_fence_name.clone(),
            release_fence_value: frame.release_fence_value,
            released: AtomicBool::new(false),
        })
    })();
    match check {
        Ok(lease) => Ok(lease),
        Err(reason) => {
            let bad_epoch = frame.epoch;
            drop(guard);
            discard_unaccepted_frame(frame);
            let _ = report_import_failed(bad_epoch, reason);
            Err(FrameReject::InvalidatedLane)
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) enum FrameReject {
    /// Frame belonged to an older or inactive epoch; lane state unchanged, caller re-requests.
    StaleEpoch,
    /// Frame violated the active epoch's contract; lane fell back to bytes, caller re-requests.
    InvalidatedLane,
}
