//! Process-global controller and RAII slot-lease manager for the optional cross-process GPU frame
//! lane between `opencode-feature-office` and `opencode-office-engine`.
//!
//! - Windows: D3D12 named shared textures + per-slot `ID3D12Fence` release fences via Rune's safe
//!   `rune::native_surface::windows` API (zero `unsafe`).
//! - macOS: `IOSurface` Mach port rights received in the isolated `mac_mach` module and imported
//!   zero-copy in place via `rune::native_surface::macos::PixelBuffer` with `on_release` credits.
//! - Linux / wasm32: always remains in [`GpuLaneState::FallbackBytes`].

#[cfg(target_os = "macos")]
pub(crate) mod mac_mach;
mod machine;

use std::collections::VecDeque;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::sync::atomic::AtomicBool;
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "windows")]
use office_protocol::MAX_GPU_POOL_SLOTS;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use office_protocol::{GpuAlphaMode, GpuColorSpace, GpuPixelFormat};
use office_protocol::{
    AdapterLuid, GpuFrame, GpuLaneCapabilities, GpuLaneStatus, GpuPoolSlot, GpuSlotRelease, Request,
};

pub use machine::{GpuLaneState, PendingOffer, RegisteredSlot, SlotWatermark};
use machine::{GpuLaneEffect, GpuLaneEvent, select_transport, step};

/// Explicit lifecycle state machine for one accepted [`GpuFrameLease`].
#[cfg(any(target_os = "windows", target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaseState {
    Pending,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Armed,
    Released,
    Abandoned,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
#[derive(Clone, Copy, Debug)]
enum LeaseEvent {
    #[cfg(target_os = "windows")]
    FenceSignaled,
    #[cfg(target_os = "macos")]
    ArmCompleted,
    #[cfg(target_os = "macos")]
    Completed,
    Abandoned,
    Dropped,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
#[derive(Clone, Copy, Debug)]
enum LeaseEffect {
    None,
    ClearOnly,
    Release(GpuSlotRelease),
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn step_lease(state: &mut LeaseState, event: LeaseEvent, release_fence_value: u64) -> LeaseEffect {
    match (*state, event) {
        #[cfg(target_os = "windows")]
        (LeaseState::Pending, LeaseEvent::FenceSignaled) => {
            *state = LeaseState::Released;
            LeaseEffect::Release(GpuSlotRelease::FenceSignaled { fence_value: release_fence_value })
        }
        #[cfg(target_os = "macos")]
        (LeaseState::Pending, LeaseEvent::ArmCompleted) => {
            *state = LeaseState::Armed;
            LeaseEffect::None
        }
        #[cfg(target_os = "macos")]
        (LeaseState::Armed, LeaseEvent::Completed) => {
            *state = LeaseState::Released;
            LeaseEffect::Release(GpuSlotRelease::Completed { sequence: release_fence_value })
        }
        #[cfg(target_os = "macos")]
        (LeaseState::Pending, LeaseEvent::Completed) => LeaseEffect::None,
        (LeaseState::Pending | LeaseState::Armed, LeaseEvent::Abandoned) => {
            *state = LeaseState::Abandoned;
            LeaseEffect::ClearOnly
        }
        (LeaseState::Pending | LeaseState::Armed, LeaseEvent::Dropped) => {
            *state = LeaseState::Released;
            LeaseEffect::Release(GpuSlotRelease::Discarded)
        }
        (LeaseState::Released | LeaseState::Abandoned, _) => LeaseEffect::None,
        #[cfg(target_os = "windows")]
        (LeaseState::Armed, LeaseEvent::FenceSignaled) => LeaseEffect::None,
        #[cfg(target_os = "macos")]
        (LeaseState::Armed, LeaseEvent::ArmCompleted) => LeaseEffect::None,
    }
}

/// RAII lease for one accepted cross-process GPU frame.
///
/// Guarantees a slot credit is ALWAYS returned to `opencode-office-engine` even if the page is
/// scrolled off, evicted, superseded by a newer ticket, or its document is closed before
/// `OfficeCompositor::prepare` imports it. On macOS, where `IOSurface` is sampled in place,
/// `mark_completed` fires from `PixelBuffer::on_release` strictly after every host handle and
/// Metal GPU command buffer finishes reading the surface.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub struct GpuFrameLease {
    pub epoch: u64,
    pub slot_id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    #[cfg(target_os = "windows")]
    pub texture_name: String,
    #[cfg(target_os = "windows")]
    pub release_fence_name: String,
    pub release_fence_value: u64,
    #[cfg(target_os = "macos")]
    pub created_at: rune::time::Instant,
    state: Mutex<LeaseState>,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl GpuFrameLease {
    fn apply(&self, event: LeaseEvent) {
        let effect = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            step_lease(&mut state, event, self.release_fence_value)
        };
        match effect {
            LeaseEffect::None => {}
            LeaseEffect::ClearOnly => {
                #[cfg(target_os = "macos")]
                IN_FLIGHT_SLOTS.fetch_sub(1, Ordering::AcqRel);
                clear_slot_in_flight(self.epoch, self.slot_id, self.generation);
            }
            LeaseEffect::Release(release) => {
                #[cfg(target_os = "macos")]
                IN_FLIGHT_SLOTS.fetch_sub(1, Ordering::AcqRel);
                clear_slot_in_flight(self.epoch, self.slot_id, self.generation);
                if is_epoch_active(self.epoch) {
                    crate::engine::send(
                        Request::ReleaseGpuSlot {
                            epoch: self.epoch,
                            slot_id: self.slot_id,
                            generation: self.generation,
                            release,
                        },
                        None,
                    );
                }
            }
        }
    }

    /// Windows: marks the frame as imported on Rune's D3D12 queue (which already queued a signal
    /// on `release_fence_name` for `release_fence_value`) and returns `FenceSignaled`.
    #[cfg(target_os = "windows")]
    pub fn mark_fence_signaled(&self) {
        self.apply(LeaseEvent::FenceSignaled);
    }

    /// macOS: arms `mark_completed` once `Frame::surface_texture` has succeeded and returned a
    /// live `ImportedSurface` retaining the `PixelBuffer` and its `on_release` callback.
    #[cfg(target_os = "macos")]
    pub fn arm_completed(&self) {
        self.apply(LeaseEvent::ArmCompleted);
    }

    /// macOS: invoked from `PixelBuffer::on_release` once every host reference, `CVMetalTexture`,
    /// and Metal command buffer sampling this `IOSurface` has retired.
    #[cfg(target_os = "macos")]
    pub fn mark_completed(&self) {
        self.apply(LeaseEvent::Completed);
    }

    /// Suppresses individual slot release after `DisableGpuLane` already tore down `self.epoch`.
    pub fn mark_abandoned(&self) {
        self.apply(LeaseEvent::Abandoned);
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl Drop for GpuFrameLease {
    fn drop(&mut self) {
        self.apply(LeaseEvent::Dropped);
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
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
    #[cfg(target_os = "macos")]
    child_pid: Option<u32>,
}

static CONTROLLER: OnceLock<Mutex<Controller>> = OnceLock::new();
/// Lock-free mirror of the currently active GPU lane epoch (`0` when not `Active`).
static ACTIVE_EPOCH: AtomicU64 = AtomicU64::new(0);
#[cfg(any(target_os = "windows", target_os = "macos"))]
static HAS_CAPS: AtomicBool = AtomicBool::new(false);
#[cfg(any(target_os = "windows", target_os = "macos"))]
static NEEDS_DEVICE_BIND: AtomicBool = AtomicBool::new(false);
#[cfg(any(target_os = "windows", target_os = "macos"))]
static LAST_OBSERVED_LUID: AtomicU64 = AtomicU64::new(0);
/// Lock-free mirror of active negotiated `max_slots` and live un-released macOS `GpuFrameLease`s.
#[cfg(target_os = "macos")]
static ACTIVE_MAX_SLOTS: AtomicU32 = AtomicU32::new(0);
#[cfg(target_os = "macos")]
static IN_FLIGHT_SLOTS: AtomicU32 = AtomicU32::new(0);

/// Per-slot monotonic retire counters so every window compositor independently drops cached
/// `NativeSurface` entries immediately after `Response::GpuSlotRetired` (Windows).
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
    CONTROLLER.get_or_init(|| {
        Mutex::new(Controller {
            state: GpuLaneState::default(),
            next_epoch: 0,
            #[cfg(target_os = "macos")]
            child_pid: None,
        })
    })
}

fn mirror_state(state: &GpuLaneState) {
    let ep = match state {
        GpuLaneState::Active { epoch, .. } => *epoch,
        _ => 0,
    };
    ACTIVE_EPOCH.store(ep, Ordering::Release);
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        HAS_CAPS.store(state.has_caps(), Ordering::Release);
        NEEDS_DEVICE_BIND.store(state.needs_device_bind(), Ordering::Release);
    }
    #[cfg(target_os = "macos")]
    {
        let max_slots = match state {
            GpuLaneState::Active { max_slots, .. } => *max_slots,
            _ => 0,
        };
        ACTIVE_MAX_SLOTS.store(max_slots, Ordering::Release);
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

/// Negotiated macOS `IOSurface` pool slot count while active (defaults to `MACOS_GPU_POOL_SLOTS`).
#[cfg(target_os = "macos")]
pub(crate) fn active_max_slots() -> u32 {
    let slots = ACTIVE_MAX_SLOTS.load(Ordering::Acquire);
    if slots > 0 { slots } else { office_protocol::MACOS_GPU_POOL_SLOTS }
}

/// Number of currently un-released macOS `GpuFrameLease`s (pending, imported, or awaiting Metal
/// command buffer retirement).
#[cfg(target_os = "macos")]
pub(crate) fn in_flight_slot_count() -> u32 {
    IN_FLIGHT_SLOTS.load(Ordering::Acquire)
}

/// Returns total aligned `IOSurface` bytes currently retained in the macOS host Mach receiver
/// slot table (`0` outside macOS or while inactive).
pub fn host_shared_surface_bytes() -> usize {
    #[cfg(target_os = "macos")]
    {
        mac_mach::resident_bytes()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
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

/// Returns the presenting window's adapter identifier (Windows DXGI LUID via Rune's safe
/// `NativeSurface` API, or `AdapterLuid::MACOS_ANY` on macOS where `IOSurface` sharing is
/// kernel-managed across same-host Metal devices).
pub(crate) fn host_adapter_luid() -> Option<AdapterLuid> {
    #[cfg(target_os = "windows")]
    {
        rune::native_surface::windows::adapter_luid().map(|(high, low)| AdapterLuid { high, low })
    }
    #[cfg(target_os = "macos")]
    {
        Some(AdapterLuid::MACOS_ANY)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
#[allow(clippy::disallowed_methods)]
fn gpu_lane_enabled() -> bool {
    !std::env::var("OPENCODE_OFFICE_GPU_LANE")
        .is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false"))
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn gpu_lane_enabled() -> bool {
    false
}

/// Generates a 128-bit unpredictable lowercase ASCII hex session token using the OS CSPRNG
/// (`getrandom::fill`). Fails closed (`None`) if OS randomness is unavailable.
#[cfg(any(target_os = "windows", target_os = "macos"))]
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

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn generate_session_nonce() -> Option<String> {
    None
}

fn step_locked(guard: &mut Controller, event: GpuLaneEvent) -> (Vec<GpuLaneEffect>, bool, Option<u32>) {
    let effects = step(&mut guard.state, event);
    mirror_state(&guard.state);
    let keep_mach = matches!(
        guard.state,
        GpuLaneState::Negotiating { pending: Some(_), .. } | GpuLaneState::Active { .. }
    );
    #[cfg(target_os = "macos")]
    let pid = guard.child_pid;
    #[cfg(not(target_os = "macos"))]
    let pid: Option<u32> = None;
    (effects, !keep_mach, pid)
}

fn dispatch(build: impl FnOnce(&mut Controller) -> GpuLaneEvent) -> bool {
    let initial = {
        let mut guard = controller().lock().unwrap_or_else(|e| e.into_inner());
        let event = build(&mut guard);
        step_locked(&mut guard, event)
    };
    dispatch_effects(initial)
}

fn dispatch_event(event: GpuLaneEvent) -> bool {
    let initial = {
        let mut guard = controller().lock().unwrap_or_else(|e| e.into_inner());
        step_locked(&mut guard, event)
    };
    dispatch_effects(initial)
}

/// Runs state-machine effects iteratively using a non-generic event queue so follow-up events
/// (such as macOS Mach receiver startup failure -> `NegotiationFailed`) never recurse through
/// generic closure monomorphization.
fn dispatch_effects(initial: (Vec<GpuLaneEffect>, bool, Option<u32>)) -> bool {
    let mut invalidate = false;
    let mut queue: VecDeque<GpuLaneEvent> = VecDeque::new();
    let mut pending = Some(initial);

    while let Some((effects, stop_mach, child_pid)) = pending.take().or_else(|| {
        queue.pop_front().map(|event| {
            let mut guard = controller().lock().unwrap_or_else(|e| e.into_inner());
            step_locked(&mut guard, event)
        })
    }) {
        #[cfg(not(target_os = "macos"))]
        let _ = (stop_mach, child_pid);

        for effect in effects {
            match effect {
                GpuLaneEffect::SendConfigure(offer) => {
                    #[cfg(target_os = "macos")]
                    if offer.transport == office_protocol::GpuTransportKind::MacosIoSurfaceMach {
                        let start_res = match child_pid {
                            Some(pid) if pid != 0 => mac_mach::start_receiver(
                                &offer.session_nonce,
                                offer.epoch,
                                pid,
                                offer.max_slots,
                                offer.max_pool_bytes,
                            ),
                            _ => Err("macOS GPU lane requires a valid office-engine child PID".to_owned()),
                        };
                        if let Err(reason) = start_res {
                            queue.push_back(GpuLaneEvent::NegotiationFailed {
                                epoch: offer.epoch,
                                reason,
                            });
                            continue;
                        }
                    }
                    crate::engine::send(Request::ConfigureGpuLane { offer }, None);
                }
                GpuLaneEffect::SendDisable { epoch, reason } => {
                    #[cfg(target_os = "macos")]
                    mac_mach::stop_receiver_for_epoch(epoch);
                    crate::engine::send(Request::DisableGpuLane { epoch, reason }, None);
                }
                GpuLaneEffect::InvalidatePending => {
                    invalidate = true;
                }
                GpuLaneEffect::RetireSurfaceSlot { epoch, slot_id, generation } => {
                    #[cfg(target_os = "windows")]
                    {
                        let _ = (epoch, generation);
                        if let Some(counter) = SLOT_RETIRE_GEN.get(slot_id as usize) {
                            counter.fetch_add(1, Ordering::Release);
                        }
                    }
                    #[cfg(target_os = "macos")]
                    mac_mach::retire_slot(epoch, slot_id, generation);
                    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                    let _ = (epoch, slot_id, generation);
                }
                GpuLaneEffect::LogWarning(msg) => {
                    eprintln!("{msg}");
                }
            }
        }
        #[cfg(target_os = "macos")]
        if stop_mach {
            mac_mach::stop_receiver();
        }
    }
    invalidate
}

/// Processes optional GPU frame lane capabilities from `Response::Hello`.
/// Avoids reading environment flags or generating a CSPRNG nonce when the engine is byte-only.
pub(crate) fn on_engine_hello(caps: Option<GpuLaneCapabilities>, child_pid: Option<u32>) -> bool {
    let compatible = caps.as_ref().and_then(select_transport).is_some();
    let enabled = if cfg!(any(target_os = "windows", target_os = "macos")) {
        !compatible || gpu_lane_enabled()
    } else {
        false
    };
    let host_luid = if compatible && enabled { host_adapter_luid() } else { None };
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    LAST_OBSERVED_LUID.store(pack_luid(host_luid), Ordering::Relaxed);
    #[cfg(not(target_os = "macos"))]
    let _ = child_pid;
    dispatch(|c| {
        #[cfg(target_os = "macos")]
        {
            c.child_pid = child_pid;
        }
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

/// Fast per-frame device & adapter check called by `OfficeCompositor::prepare`.
/// Does a single atomic load when no Office sidecar with GPU capabilities is active, skipping env
/// reads, CSPRNG generation, and mutex locks when Office is unused.
#[cfg(any(target_os = "windows", target_os = "macos"))]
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

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn pack_luid(luid: Option<AdapterLuid>) -> u64 {
    match luid {
        Some(l) => (u64::from(l.high as u32) << 32) | u64::from(l.low),
        None => 0,
    }
}

pub(crate) fn on_engine_status(status: GpuLaneStatus) -> bool {
    dispatch_event(GpuLaneEvent::EngineStatus(status))
}

pub(crate) fn on_slot_registered(slot: GpuPoolSlot) -> bool {
    dispatch_event(GpuLaneEvent::RegisterSlot(slot))
}

pub(crate) fn on_slot_retired(epoch: u64, slot_id: u32, generation: u64) -> bool {
    dispatch_event(GpuLaneEvent::RetireSlot { epoch, slot_id, generation })
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn report_import_failed(epoch: u64, reason: String) -> bool {
    dispatch_event(GpuLaneEvent::ImportFailed { epoch, reason })
}

pub(crate) fn on_engine_stopped() -> bool {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    LAST_OBSERVED_LUID.store(0, Ordering::Relaxed);
    dispatch(|c| {
        #[cfg(target_os = "macos")]
        {
            c.child_pid = None;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = c;
        GpuLaneEvent::EngineStopped
    })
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
/// dimensions, single-lease exclusivity, and per-slot monotonic release sequence, returning an
/// RAII [`GpuFrameLease`].
#[cfg(any(target_os = "windows", target_os = "macos"))]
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
        #[cfg(target_os = "macos")]
        IN_FLIGHT_SLOTS.fetch_add(1, Ordering::AcqRel);
        Ok(GpuFrameLease {
            epoch: frame.epoch,
            slot_id: frame.slot_id,
            generation: frame.generation,
            width: frame.width,
            height: frame.height,
            #[cfg(target_os = "windows")]
            texture_name: slot.texture_name.clone(),
            #[cfg(target_os = "windows")]
            release_fence_name: slot.release_fence_name.clone(),
            release_fence_value: frame.release_fence_value,
            #[cfg(target_os = "macos")]
            created_at: rune::time::Instant::now(),
            state: Mutex::new(LeaseState::Pending),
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

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) enum FrameReject {
    /// Frame belonged to an older or inactive epoch; lane state unchanged, caller re-requests.
    StaleEpoch,
    /// Frame violated the active epoch's contract; lane fell back to bytes, caller re-requests.
    InvalidatedLane,
}
