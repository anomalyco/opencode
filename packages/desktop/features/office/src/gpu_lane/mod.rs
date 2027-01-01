//! Process-global controller and RAII slot-lease manager for the optional cross-process GPU frame
//! lane between `opencode-feature-office` and `opencode-office-engine`.
//!
//! - Windows: D3D12 named shared textures + per-slot `ID3D12Fence` release fences via Rune's safe
//!   `rune::native_surface::windows` API (zero `unsafe`).
//! - macOS: `IOSurface` Mach port rights received in the isolated `mac_mach` module and imported
//!   zero-copy in place via `rune::native_surface::macos::PixelBuffer` with `on_release` credits.
//! - Linux / wasm32: always remains in [`GpuLaneState::FallbackBytes`].

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod lease;
#[cfg(target_os = "macos")]
pub(crate) mod mac_mach;
mod machine;

use std::collections::VecDeque;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "windows")]
use office_protocol::MAX_GPU_POOL_SLOTS;
use office_protocol::{
    AdapterLuid, GpuFrame, GpuLaneCapabilities, GpuLaneStatus, GpuPoolSlot, GpuSlotRelease, Request,
};

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub use lease::GpuFrameLease;
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) use lease::acquire_frame_lease;
pub use machine::{
    ActiveLane, FallbackLane, GpuLaneState, NegotiatingLane, PendingOffer, RegisteredSlot,
    SlotWatermark,
};
use machine::{GpuLaneEffect, GpuLaneEvent, select_transport, step};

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
/// Active CPU Office consumers requiring byte-backed `BitmapPixels::Rgba` frames.
#[cfg(any(target_os = "windows", target_os = "macos"))]
static CPU_OFFICE_CONSUMERS: AtomicU32 = AtomicU32::new(0);
/// Latched on `CPU_OFFICE_CONSUMERS` `1 -> 0` so a delayed `FallbackBytes` reply calling
/// `mirror_state()` cannot clear `NEEDS_DEVICE_BIND` and suppress macOS `MACOS_ANY` (`(0, 0)`)
/// renegotiation before the next GPU `sync_host_device`.
#[cfg(any(target_os = "windows", target_os = "macos"))]
static PENDING_CPU_RELEASE_REBIND: AtomicBool = AtomicBool::new(false);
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
        GpuLaneState::Active(a) => a.epoch,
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
            GpuLaneState::Active(a) => a.max_slots,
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

/// Registers or releases a CPU Office consumer requiring byte-backed `BitmapPixels::Rgba` frames.
///
/// While at least one consumer is active, `host_adapter_luid()` returns `None` so neither Windows
/// shared-fence nor macOS `IOSurface` negotiation runs. Transitioning `0 -> 1` disables any active
/// or pending GPU lane and returns `true` when pending GPU frames should be invalidated.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn set_cpu_consumer(active: bool) -> bool {
    if active {
        if CPU_OFFICE_CONSUMERS.fetch_add(1, Ordering::AcqRel) != 0 {
            return false;
        }
        PENDING_CPU_RELEASE_REBIND.store(false, Ordering::Release);
        LAST_OBSERVED_LUID.store(0, Ordering::Release);
        dispatch(|_| GpuLaneEvent::DisableForCpuConsumer)
    } else {
        let prev = CPU_OFFICE_CONSUMERS.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(prev > 0, "CPU Office consumer count underflow");
        if prev == 1 {
            PENDING_CPU_RELEASE_REBIND.store(true, Ordering::Release);
        }
        false
    }
}

/// Returns `true` when the Windows DXGI adapter identified by `(high, low)` is a software
/// rasterizer (such as WARP / Microsoft Basic Render Driver) or cannot be verified via DXGI.
///
/// Uses Rune's zero-device DXGI enumeration (`Dx12Instance::enumerate_adapters`, no
/// `D3D12CreateDevice` call) on cold misses and caches the latest hardware and software LUIDs in
/// two tear-free `AtomicU64`s (`0` is the empty sentinel) so per-frame `sync_host_device` stays
/// lock-free.
#[cfg(target_os = "windows")]
fn is_software_adapter_luid(high: i32, low: u32) -> bool {
    static LAST_HW_LUID: AtomicU64 = AtomicU64::new(0);
    static LAST_SOFT_LUID: AtomicU64 = AtomicU64::new(0);
    let packed = pack_luid(Some(AdapterLuid { high, low }));
    if packed == 0 {
        return true;
    }
    if LAST_HW_LUID.load(Ordering::Relaxed) == packed {
        return false;
    }
    if LAST_SOFT_LUID.load(Ordering::Relaxed) == packed {
        return true;
    }
    let software = match rune::wgpu::dx12::Dx12Instance::new(rune::wgpu::InstanceFlags::empty()) {
        Ok(instance) => instance
            .enumerate_adapters()
            .into_iter()
            .find_map(|adapter| {
                let luid = adapter.luid();
                (luid.HighPart == high && luid.LowPart == low).then(|| {
                    adapter.is_software() || rune::wgpu::pick::is_software_info(adapter.info())
                })
            })
            .unwrap_or(true),
        Err(_) => true,
    };
    if software {
        LAST_SOFT_LUID.store(packed, Ordering::Relaxed);
    } else {
        LAST_HW_LUID.store(packed, Ordering::Relaxed);
    }
    software
}

/// Returns the presenting window's hardware adapter identifier (Windows DXGI LUID via Rune's safe
/// `NativeSurface` API, excluding software/WARP adapters so sessions stay on `FallbackBytes`, or
/// `AdapterLuid::MACOS_ANY` on macOS where `IOSurface` sharing is kernel-managed across same-host
/// Metal devices). Returns `None` while any CPU Office consumer is active.
pub(crate) fn host_adapter_luid() -> Option<AdapterLuid> {
    #[cfg(target_os = "windows")]
    {
        if CPU_OFFICE_CONSUMERS.load(Ordering::Acquire) > 0 {
            return None;
        }
        let (high, low) = rune::native_surface::windows::adapter_luid()?;
        if is_software_adapter_luid(high, low) {
            return None;
        }
        Some(AdapterLuid { high, low })
    }
    #[cfg(target_os = "macos")]
    {
        if CPU_OFFICE_CONSUMERS.load(Ordering::Acquire) > 0 {
            return None;
        }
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
    let keep_mach = match &guard.state {
        GpuLaneState::Negotiating(n) => n.pending.is_some(),
        GpuLaneState::Active(_) => true,
        GpuLaneState::FallbackBytes(_) => false,
    };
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
                    opencode_kernel::diag_eprintln!("{msg}");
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
    LAST_OBSERVED_LUID.store(pack_luid(host_luid), Ordering::Release);
    #[cfg(not(target_os = "macos"))]
    let _ = child_pid;
    let invalidate = dispatch(|c| {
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
    });
    subscribe_adapter_luid(compatible && enabled);
    invalidate
}

#[cfg(target_os = "windows")]
fn notify_adapter_luid_change() {
    if !HAS_CAPS.load(Ordering::Acquire) {
        return;
    }
    let packed = pack_luid(host_adapter_luid());
    if LAST_OBSERVED_LUID.load(Ordering::Acquire) != packed {
        NEEDS_DEVICE_BIND.store(true, Ordering::Release);
        crate::registry::redraw();
    }
}

#[cfg(target_os = "windows")]
fn subscribe_adapter_luid(active: bool) {
    static HOOK: std::sync::Once = std::sync::Once::new();
    if !active {
        return;
    }
    let mut registered = false;
    HOOK.call_once(|| {
        registered = true;
        rune::native_surface::windows::on_adapter_luid(|_| notify_adapter_luid_change());
    });
    if !registered {
        notify_adapter_luid_change();
    }
}

#[cfg(not(target_os = "windows"))]
#[inline]
fn subscribe_adapter_luid(_active: bool) {}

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
    let rebind_after_cpu = CPU_OFFICE_CONSUMERS.load(Ordering::Acquire) == 0
        && luid.is_some()
        && PENDING_CPU_RELEASE_REBIND.load(Ordering::Acquire)
        && PENDING_CPU_RELEASE_REBIND.swap(false, Ordering::AcqRel);
    if !device_reset
        && !rebind_after_cpu
        && !NEEDS_DEVICE_BIND.load(Ordering::Acquire)
        && LAST_OBSERVED_LUID.load(Ordering::Acquire) == packed
    {
        return false;
    }
    LAST_OBSERVED_LUID.store(packed, Ordering::Release);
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
    dispatch(|_| GpuLaneEvent::EngineStatus(status))
}

pub(crate) fn on_slot_registered(slot: GpuPoolSlot) -> bool {
    dispatch(|_| GpuLaneEvent::RegisterSlot(slot))
}

pub(crate) fn on_slot_retired(epoch: u64, slot_id: u32, generation: u64) -> bool {
    dispatch(|_| GpuLaneEvent::RetireSlot { epoch, slot_id, generation })
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn report_import_failed(epoch: u64, reason: String) -> bool {
    dispatch(|_| GpuLaneEvent::ImportFailed { epoch, reason })
}

pub(crate) fn on_engine_stopped() -> bool {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        PENDING_CPU_RELEASE_REBIND.store(false, Ordering::Release);
        LAST_OBSERVED_LUID.store(0, Ordering::Release);
    }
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

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) enum FrameReject {
    /// Frame belonged to an older or inactive epoch; lane state unchanged, caller re-requests.
    StaleEpoch,
    /// Frame violated the active epoch's contract; lane fell back to bytes, caller re-requests.
    InvalidatedLane,
}
