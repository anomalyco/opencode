//! Cross-process GPU frame producer lanes for `opencode-office-engine`:
//! - Windows: same-adapter D3D12 shared texture + per-slot `ID3D12Fence` (`win.rs`, `dx12.rs`).
//! - macOS: Metal `IOSurface` transferred via Mach port rights (`mac.rs`, `iosurface.rs`).
//! - Linux / other targets: zero-unsafe fallback stub keeping the RGBA8 stdio byte pipe.
//!
//! Pixel semantics:
//! - Vello renders straight-alpha sRGB `Rgba8Unorm` into an internal texture (`fine.wgsl`).
//! - `rune::NativeSurface` expects packed `Bgra8Unorm` (`DXGI_FORMAT_B8G8R8A8_UNORM` on Windows,
//!   `kCVPixelFormatType_32BGRA` / `MTLPixelFormatBGRA8Unorm` on macOS).
//! - Both native lanes share `swizzle::BgraSwizzle`, a lossless fullscreen-triangle render pass
//!   reading `textureLoad(src_rgba, xy, 0)` into the shared `Bgra8Unorm` texture so channel
//!   swizzling is explicit and partial alpha stays bit-exact across `0..=255`.

use std::collections::VecDeque;
#[cfg(not(any(windows, target_os = "macos")))]
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
#[cfg(any(windows, target_os = "macos"))]
use std::time::Duration;

#[cfg(target_os = "macos")]
use office_protocol::AdapterLuid;
#[cfg(not(any(windows, target_os = "macos")))]
use office_protocol::Response;
use office_protocol::gpu::is_valid_session_nonce;
use office_protocol::{
    GPU_LANE_VERSION, GpuAlphaMode, GpuColorSpace, GpuFrame, GpuLaneCapabilities, GpuLaneOffer,
    GpuPixelFormat, GpuSlotRelease, GpuTransportKind, MAX_GPU_POOL_BYTES, MAX_GPU_POOL_SLOTS,
};
#[cfg(not(any(windows, target_os = "macos")))]
use vello::wgpu;

/// Bounds queued host release messages against unbounded memory growth.
const MAX_PENDING_RELEASES: usize = 64;

/// One host-to-engine slot release notification arriving from stdin.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub struct SlotReleaseMsg {
    pub epoch: u64,
    pub slot_id: u32,
    pub generation: u64,
    pub release: GpuSlotRelease,
}

#[derive(Default)]
struct CreditState {
    epoch: u64,
    disabled_epoch: u64,
    pending: VecDeque<SlotReleaseMsg>,
    #[cfg(windows)]
    fence_ready: bool,
}

/// Cross-thread credit mailbox shared between the stdin reader (`main.rs`), Windows release-fence
/// wait callbacks, and `office-raster`. Contains pure Rust data only (zero OS handles or `unsafe`).
#[derive(Default)]
pub struct SlotCredits {
    inner: Mutex<CreditState>,
    wake: Condvar,
}

impl SlotCredits {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn reset_epoch(&self, epoch: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if epoch > guard.epoch {
            guard.epoch = epoch;
            guard.pending.clear();
            #[cfg(windows)]
            {
                guard.fence_ready = false;
            }
            self.wake.notify_all();
        }
    }

    pub fn disable_epoch(&self, epoch: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if epoch >= guard.epoch {
            guard.disabled_epoch = guard.disabled_epoch.max(epoch);
            guard.pending.clear();
            #[cfg(windows)]
            {
                guard.fence_ready = false;
            }
            self.wake.notify_all();
        }
    }

    pub fn push_release(&self, msg: SlotReleaseMsg) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if msg.epoch != guard.epoch || guard.disabled_epoch >= msg.epoch {
            return;
        }
        if guard.pending.len() >= MAX_PENDING_RELEASES {
            guard.pending.pop_front();
        }
        guard.pending.push_back(msg);
        self.wake.notify_all();
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn is_epoch_disabled(&self, epoch: u64) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.epoch != epoch || guard.disabled_epoch >= epoch
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn drain_releases(&self, epoch: u64, out: &mut Vec<SlotReleaseMsg>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(msg) = guard.pending.pop_front() {
            if msg.epoch == epoch {
                out.push(msg);
            }
        }
    }

    /// Clears any latched Windows fence-completion wakeup before inspecting and arming fences.
    #[cfg(windows)]
    pub fn clear_fence_ready(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.fence_ready = false;
    }

    /// Latches a Windows D3D12 release-fence completion and wakes `office-raster` without polling.
    ///
    /// Acquires the mailbox lock around the flag update so a callback firing between arming a wait
    /// and entering [`Self::wait_release`] cannot be lost.
    #[cfg(windows)]
    pub fn notify_fence_ready(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.fence_ready = true;
        drop(guard);
        self.wake.notify_all();
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn wait_release(&self, epoch: u64, timeout: Duration, out: &mut Vec<SlotReleaseMsg>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(windows)]
        let ready = std::mem::take(&mut guard.fence_ready)
            || !guard.pending.is_empty()
            || guard.epoch != epoch
            || guard.disabled_epoch >= epoch;
        #[cfg(not(windows))]
        let ready = !guard.pending.is_empty() || guard.epoch != epoch || guard.disabled_epoch >= epoch;
        if ready {
            while let Some(msg) = guard.pending.pop_front() {
                if msg.epoch == epoch {
                    out.push(msg);
                }
            }
            return;
        }
        let (mut guard, _) = self.wake.wait_timeout(guard, timeout).unwrap_or_else(|e| e.into_inner());
        #[cfg(windows)]
        {
            guard.fence_ready = false;
        }
        while let Some(msg) = guard.pending.pop_front() {
            if msg.epoch == epoch {
                out.push(msg);
            }
        }
    }
}

/// Result of attempting to export one rendered Vello `Rgba8Unorm` texture over the GPU lane.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub enum ExportOutcome {
    Published(GpuFrame),
    FallbackOnce,
    LaneLost { epoch: u64, reason: String, device_lost: bool },
}

#[allow(clippy::disallowed_methods)]
pub fn force_cpu_env() -> bool {
    std::env::var("OPENCODE_OFFICE_USE_CPU").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

#[allow(clippy::disallowed_methods)]
pub fn gpu_lane_disabled_env() -> bool {
    force_cpu_env()
        || std::env::var("OPENCODE_OFFICE_GPU_LANE")
            .is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false"))
}

/// Optional GPU frame lane capabilities advertised in `Response::Hello`.
pub fn advertised_capabilities() -> Option<GpuLaneCapabilities> {
    #[cfg(windows)]
    {
        (!gpu_lane_disabled_env()).then(GpuLaneCapabilities::windows_d3d12_default)
    }
    #[cfg(target_os = "macos")]
    {
        (!gpu_lane_disabled_env()).then(GpuLaneCapabilities::macos_iosurface_default)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

/// Validates a host-supplied `GpuLaneOffer` before attempting adapter selection or Mach lookup.
pub fn validate_offer(offer: &GpuLaneOffer) -> Result<(), String> {
    if offer.epoch == 0 {
        return Err("GPU lane epoch must be non-zero".to_owned());
    }
    if offer.version != GPU_LANE_VERSION {
        return Err(format!("unsupported GPU lane version {}", offer.version));
    }
    let transport_ok = match offer.transport {
        GpuTransportKind::WindowsD3d12SharedFence => cfg!(windows),
        GpuTransportKind::MacosIoSurfaceMach => cfg!(target_os = "macos"),
    };
    if !transport_ok {
        return Err("unsupported GPU transport kind for this platform".to_owned());
    }
    #[cfg(target_os = "macos")]
    if offer.adapter_luid != AdapterLuid::MACOS_ANY {
        return Err("macOS GPU lane expects AdapterLuid::MACOS_ANY".to_owned());
    }
    if offer.format != GpuPixelFormat::Bgra8Unorm {
        return Err("unsupported GPU pixel format (only bgra8_unorm is supported)".to_owned());
    }
    if offer.color_space != GpuColorSpace::Srgb {
        return Err("unsupported GPU color space (only srgb is supported)".to_owned());
    }
    if offer.alpha != GpuAlphaMode::Straight {
        return Err("unsupported GPU alpha mode (only straight alpha is supported)".to_owned());
    }
    if !is_valid_session_nonce(&offer.session_nonce) {
        return Err("invalid GPU lane session nonce".to_owned());
    }
    if offer.max_slots == 0 || offer.max_slots > MAX_GPU_POOL_SLOTS {
        return Err(format!("invalid GPU pool slot count {}", offer.max_slots));
    }
    if offer.max_pool_bytes < 4 || offer.max_pool_bytes > MAX_GPU_POOL_BYTES {
        return Err(format!("invalid GPU pool byte budget {}", offer.max_pool_bytes));
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
mod pool {
    use std::sync::Arc;
    use std::sync::mpsc::Sender;
    use std::time::{Duration, Instant};

    use office_protocol::gpu::frame_byte_size;
    use office_protocol::{
        GpuAlphaMode, GpuColorSpace, GpuFrame, GpuPixelFormat, GpuPoolSlot, GpuSlotRelease,
        Response,
    };

    use super::{ExportOutcome, SlotCredits, SlotReleaseMsg};

    /// Brief bounded wait when all shared slots are in flight before falling back to RGBA8 bytes
    /// for the current frame so requested page/sheet tickets never stall or drop.
    const SLOT_WAIT_TIMEOUT: Duration = Duration::from_millis(25);

    /// Explicit lifecycle state machine for one bounded cross-process GPU pool slot.
    #[derive(Clone, Copy)]
    pub(super) enum SlotState {
        Empty,
        Free { last_used: u64 },
        Leased { seq: u64 },
        #[cfg(windows)]
        WaitingGpuFence { seq: u64, since: Instant },
    }

    impl SlotState {
        fn free_stamp(self) -> Option<u64> {
            match self {
                Self::Free { last_used } => Some(last_used),
                _ => None,
            }
        }

        fn is_busy(self) -> bool {
            match self {
                Self::Leased { .. } => true,
                #[cfg(windows)]
                Self::WaitingGpuFence { .. } => true,
                Self::Empty | Self::Free { .. } => false,
            }
        }
    }

    pub(super) struct PoolSlot<A, E = ()> {
        pub slot_id: u32,
        pub generation: u64,
        pub next_seq: u64,
        pub width: u32,
        pub height: u32,
        pub bytes: u64,
        pub alloc: Option<A>,
        pub state: SlotState,
        #[cfg_attr(not(windows), allow(dead_code))]
        pub extra: E,
    }

    impl<A, E> PoolSlot<A, E> {
        fn allocated_bytes(&self) -> u64 {
            if self.alloc.is_some() { self.bytes } else { 0 }
        }
    }

    pub(super) enum SlotPick {
        Reuse(usize),
        Prepare(usize),
        Saturated,
    }

    pub(super) struct GpuSlotPool<A, E = ()> {
        pub epoch: u64,
        pub max_slots: u32,
        pub max_pool_bytes: u64,
        pub credits: Arc<SlotCredits>,
        pub use_seq: u64,
        pub slots: Vec<PoolSlot<A, E>>,
        release_scratch: Vec<SlotReleaseMsg>,
    }

    impl<A, E> GpuSlotPool<A, E> {
        pub fn new(epoch: u64, max_slots: u32, max_pool_bytes: u64, credits: Arc<SlotCredits>) -> Self {
            Self {
                epoch,
                max_slots,
                max_pool_bytes,
                credits,
                use_seq: 0,
                slots: Vec::new(),
                release_scratch: Vec::new(),
            }
        }

        pub fn has_allocated_slots(&self) -> bool {
            self.slots.iter().any(|s| s.alloc.is_some())
        }

        pub fn total_bytes(&self) -> u64 {
            self.slots.iter().map(PoolSlot::allocated_bytes).fold(0u64, u64::saturating_add)
        }

        pub fn preflight(
            &self,
            width: u32,
            height: u32,
            device_check: impl FnOnce() -> Result<(), String>,
        ) -> Result<u64, ExportOutcome> {
            if self.credits.is_epoch_disabled(self.epoch) {
                return Err(ExportOutcome::LaneLost {
                    epoch: self.epoch,
                    reason: "GPU frame lane disabled by host".to_owned(),
                    device_lost: false,
                });
            }
            if let Err(reason) = device_check() {
                return Err(ExportOutcome::LaneLost { epoch: self.epoch, reason, device_lost: true });
            }
            let Some(need_bytes) = frame_byte_size(width, height) else {
                return Err(ExportOutcome::FallbackOnce);
            };
            if need_bytes > self.max_pool_bytes {
                return Err(ExportOutcome::FallbackOnce);
            }
            Ok(need_bytes)
        }

        pub fn drain_releases(
            &mut self,
            apply: fn(&mut PoolSlot<A, E>, &mut u64, GpuSlotRelease) -> Result<(), String>,
        ) -> Result<(), (String, bool)> {
            self.release_scratch.clear();
            self.credits.drain_releases(self.epoch, &mut self.release_scratch);
            self.apply_pending(apply)
        }

        fn apply_pending(
            &mut self,
            apply: fn(&mut PoolSlot<A, E>, &mut u64, GpuSlotRelease) -> Result<(), String>,
        ) -> Result<(), (String, bool)> {
            let pending = std::mem::take(&mut self.release_scratch);
            let mut result = Ok(());
            for &msg in &pending {
                let Some(slot) = self.slots.get_mut(msg.slot_id as usize) else { continue };
                if slot.generation != msg.generation {
                    continue;
                }
                if let Err(reason) = apply(slot, &mut self.use_seq, msg.release) {
                    result = Err((reason, false));
                    break;
                }
            }
            self.release_scratch = pending;
            self.release_scratch.clear();
            result
        }

        pub fn acquire(
            &mut self,
            apply: fn(&mut PoolSlot<A, E>, &mut u64, GpuSlotRelease) -> Result<(), String>,
            mut post_drain: impl FnMut(&mut Self) -> Result<(), (String, bool)>,
            mut wait_slice: impl FnMut(&mut Self, Duration) -> Duration,
            mut prepare: impl FnMut(&mut Self) -> Result<Option<usize>, (String, bool)>,
        ) -> Result<Option<usize>, (String, bool)> {
            let deadline = Instant::now() + SLOT_WAIT_TIMEOUT;
            loop {
                if self.credits.is_epoch_disabled(self.epoch) {
                    return Err(("GPU frame lane disabled by host".to_owned(), false));
                }
                self.drain_releases(apply)?;
                post_drain(self)?;
                if let Some(idx) = prepare(self)? {
                    return Ok(Some(idx));
                }
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Ok(None);
                };
                if remaining.is_zero() {
                    return Ok(None);
                }
                let slice = wait_slice(self, remaining);
                if slice.is_zero() {
                    continue;
                }
                self.release_scratch.clear();
                self.credits.wait_release(self.epoch, slice, &mut self.release_scratch);
                self.apply_pending(apply)?;
            }
        }

        fn push_empty(
            &mut self,
            make_extra: impl FnOnce(u32) -> Result<E, (String, bool)>,
        ) -> Result<usize, (String, bool)> {
            let slot_id = self.slots.len() as u32;
            let extra = make_extra(slot_id)?;
            self.slots.push(PoolSlot {
                slot_id,
                generation: 0,
                next_seq: 0,
                width: 0,
                height: 0,
                bytes: 0,
                alloc: None,
                state: SlotState::Empty,
                extra,
            });
            Ok(self.slots.len() - 1)
        }

        pub fn retire_slot(&mut self, idx: usize, out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
            if self.slots[idx].alloc.take().is_some() {
                self.slots[idx].bytes = 0;
                self.slots[idx].state = SlotState::Empty;
                let resp = Response::GpuSlotRetired {
                    epoch: self.epoch,
                    slot_id: self.slots[idx].slot_id,
                    generation: self.slots[idx].generation,
                };
                if out.send((resp, Vec::new())).is_err() {
                    return Err(("stdout channel closed retiring GPU slot".to_owned(), false));
                }
            }
            Ok(())
        }

        pub fn retire_free(&mut self, out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
            for idx in 0..self.slots.len() {
                if self.slots[idx].state.free_stamp().is_some() {
                    self.retire_slot(idx, out)?;
                }
            }
            Ok(())
        }

        pub fn evict_until_fits(
            &mut self,
            exclude: usize,
            need_bytes: u64,
            out: &Sender<(Response, Vec<u8>)>,
        ) -> Result<bool, (String, bool)> {
            while self.total_bytes().saturating_add(need_bytes) > self.max_pool_bytes {
                let Some(victim) = self
                    .slots
                    .iter()
                    .enumerate()
                    .filter(|&(idx, s)| idx != exclude && s.alloc.is_some())
                    .filter_map(|(idx, s)| s.state.free_stamp().map(|lu| (idx, lu)))
                    .min_by_key(|&(_, lu)| lu)
                    .map(|(idx, _)| idx)
                else {
                    return Ok(false);
                };
                self.retire_slot(victim, out)?;
            }
            Ok(true)
        }

        pub fn pick_candidate(
            &mut self,
            width: u32,
            height: u32,
            need_bytes: u64,
            out: &Sender<(Response, Vec<u8>)>,
            make_extra: impl FnOnce(u32) -> Result<E, (String, bool)>,
        ) -> Result<SlotPick, (String, bool)> {
            if let Some(idx) = self.slots.iter().enumerate().find_map(|(idx, s)| {
                (s.state.free_stamp().is_some() && s.alloc.is_some() && s.width == width && s.height == height)
                    .then_some(idx)
            }) {
                return Ok(SlotPick::Reuse(idx));
            }

            let busy: u64 = self
                .slots
                .iter()
                .filter(|s| s.state.is_busy())
                .map(PoolSlot::allocated_bytes)
                .fold(0u64, u64::saturating_add);
            if busy.saturating_add(need_bytes) > self.max_pool_bytes {
                return Ok(SlotPick::Saturated);
            }

            let lru_free = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(idx, s)| s.state.free_stamp().map(|lu| (idx, lu)))
                .min_by_key(|&(_, lu)| lu)
                .map(|(idx, _)| idx);

            let candidate = if let Some(idx) = self.slots.iter().position(|s| matches!(s.state, SlotState::Empty)) {
                idx
            } else if (self.slots.len() as u32) < self.max_slots
                && self.total_bytes().saturating_add(need_bytes) <= self.max_pool_bytes
            {
                self.push_empty(make_extra)?
            } else if let Some(idx) = lru_free {
                idx
            } else if (self.slots.len() as u32) < self.max_slots {
                self.push_empty(make_extra)?
            } else {
                return Ok(SlotPick::Saturated);
            };

            self.retire_slot(candidate, out)?;
            if !self.evict_until_fits(candidate, need_bytes, out)? {
                return Ok(SlotPick::Saturated);
            }
            Ok(SlotPick::Prepare(candidate))
        }

        #[allow(clippy::too_many_arguments)]
        pub fn register_slot(
            &mut self,
            candidate: usize,
            next_gen: u64,
            width: u32,
            height: u32,
            bytes: u64,
            texture_name: String,
            release_fence_name: String,
            alloc: A,
            out: &Sender<(Response, Vec<u8>)>,
        ) -> Result<usize, (String, bool)> {
            let slot_id = self.slots[candidate].slot_id;
            let reg = Response::GpuSlotRegistered {
                slot: GpuPoolSlot {
                    epoch: self.epoch,
                    slot_id,
                    generation: next_gen,
                    width,
                    height,
                    format: GpuPixelFormat::Bgra8Unorm,
                    color_space: GpuColorSpace::Srgb,
                    alpha: GpuAlphaMode::Straight,
                    texture_name,
                    release_fence_name,
                },
            };
            if out.send((reg, Vec::new())).is_err() {
                return Err(("stdout channel closed registering GPU slot".to_owned(), false));
            }
            self.use_seq = self.use_seq.saturating_add(1);
            let slot = &mut self.slots[candidate];
            slot.generation = next_gen;
            slot.width = width;
            slot.height = height;
            slot.bytes = bytes;
            slot.alloc = Some(alloc);
            slot.state = SlotState::Free { last_used: self.use_seq };
            Ok(candidate)
        }

        pub fn publish(
            &mut self,
            slot_idx: usize,
            width: u32,
            height: u32,
            producer_fence_value: u64,
            release_fence_value: u64,
        ) -> ExportOutcome {
            if self.credits.is_epoch_disabled(self.epoch) {
                return ExportOutcome::LaneLost {
                    epoch: self.epoch,
                    reason: "GPU frame lane disabled during export".to_owned(),
                    device_lost: false,
                };
            }
            let slot = &mut self.slots[slot_idx];
            slot.next_seq = release_fence_value;
            slot.state = SlotState::Leased { seq: release_fence_value };
            ExportOutcome::Published(GpuFrame {
                epoch: self.epoch,
                slot_id: slot.slot_id,
                generation: slot.generation,
                width,
                height,
                format: GpuPixelFormat::Bgra8Unorm,
                color_space: GpuColorSpace::Srgb,
                alpha: GpuAlphaMode::Straight,
                producer_fence_value,
                release_fence_value,
            })
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod swizzle;

#[cfg(windows)]
mod dx12;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
mod iosurface;
#[cfg(target_os = "macos")]
mod mac;

#[cfg(windows)]
pub use dx12::{device_adapter_luid, find_dx12_adapter_by_luid};
#[cfg(windows)]
pub use win::D3dLane as GpuLane;

#[cfg(target_os = "macos")]
pub use iosurface::is_metal_device;
#[cfg(target_os = "macos")]
pub use mac::MacLane as GpuLane;

#[cfg(not(any(windows, target_os = "macos")))]
pub use stub::StubLane as GpuLane;

#[cfg(not(any(windows, target_os = "macos")))]
mod stub {
    use super::*;

    pub struct StubLane(std::convert::Infallible);

    impl StubLane {
        pub fn epoch(&self) -> u64 {
            match self.0 {}
        }

        pub fn has_allocated_slots(&self) -> bool {
            match self.0 {}
        }

        pub fn trim_idle_slots(&mut self, _out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
            match self.0 {}
        }

        pub fn export(
            &mut self,
            _device: &wgpu::Device,
            _queue: &wgpu::Queue,
            _src_view: &wgpu::TextureView,
            _width: u32,
            _height: u32,
            _out: &Sender<(Response, Vec<u8>)>,
        ) -> ExportOutcome {
            match self.0 {}
        }
    }
}
