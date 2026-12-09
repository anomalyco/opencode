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
}

/// Cross-thread credit mailbox shared between the stdin reader (`main.rs`) and `office-raster`.
/// Contains pure Rust data only (zero OS handles or `unsafe`).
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
            self.wake.notify_all();
        }
    }

    pub fn disable_epoch(&self, epoch: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if epoch >= guard.epoch {
            guard.disabled_epoch = guard.disabled_epoch.max(epoch);
            guard.pending.clear();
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

    #[cfg(any(windows, target_os = "macos"))]
    pub fn wait_release(&self, epoch: u64, timeout: Duration, out: &mut Vec<SlotReleaseMsg>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.pending.is_empty() || guard.epoch != epoch || guard.disabled_epoch >= epoch {
            while let Some(msg) = guard.pending.pop_front() {
                if msg.epoch == epoch {
                    out.push(msg);
                }
            }
            return;
        }
        let (mut guard, _) = self.wake.wait_timeout(guard, timeout).unwrap_or_else(|e| e.into_inner());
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
    /// Texture was swizzled to shared BGRA8, waited to GPU completion on the producer queue, and
    /// leased to the host for the current epoch.
    Published(GpuFrame),
    /// Pool is temporarily saturated or the single frame exceeds the pool byte cap; emit this
    /// frame over the standard RGBA8 byte pipe without dropping the ticket or killing the lane.
    FallbackOnce,
    /// Lane was disabled, lost its GPU device, or saw a protocol violation; abandon pool.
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
