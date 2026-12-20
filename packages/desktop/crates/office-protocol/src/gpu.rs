//! Opt-in versioned GPU frame lane metadata, bounds, and session-scoped handle validation shared
//! between `opencode-feature-office` and `opencode-office-engine`.
//!
//! Backward compatibility:
//! - `PROTOCOL_VERSION` stays `1`.
//! - `Response::Hello` carries an optional `gpu_lane` capability record (`#[serde(default)]`,
//!   omitted when `None`). Older engines omit it; newer hosts stay in byte-only RGBA8 mode and
//!   never send GPU lane requests to them. Older hosts ignore unknown fields on `Hello` and never
//!   send `ConfigureGpuLane`, so newer engines stay in byte-only RGBA8 mode for them too.
//! - Per-page and per-sheet `ticket` semantics are preserved on every GPU frame response; there is
//!   no single sidecar-wide latest-wins mailbox that could drop distinct requested pages.

#[cfg(any(feature = "host", feature = "engine"))]
use serde::{Deserialize, Serialize};

/// Version of the optional cross-process GPU frame lane contract.
pub const GPU_LANE_VERSION: u32 = 1;

/// Upper bound on concurrent shared texture pool slots per engine epoch.
/// Kept well below Rune's 16-entry Windows shared-texture handle cache (`OPENED = 16`).
pub const MAX_GPU_POOL_SLOTS: u32 = 6;

/// Default bounded concurrent `IOSurface` pool slot count advertised on macOS (`<= 4` surfaces,
/// strictly within [`MAX_GPU_POOL_SLOTS`]).
pub const MACOS_GPU_POOL_SLOTS: u32 = 4;

const _: () = assert!(MACOS_GPU_POOL_SLOTS >= 1 && MACOS_GPU_POOL_SLOTS <= MAX_GPU_POOL_SLOTS);

/// Upper bound on combined shared GPU pool texture bytes across all live slots (`96 MiB`).
/// Holds up to six 1920x1080 BGRA8 slots (~47.4 MiB) or one 4096x4096 ceiling slot (64 MiB) plus
/// a 1080p slot without unbounded VRAM growth.
pub const MAX_GPU_POOL_BYTES: u64 = 96 * 1024 * 1024;

/// Maximum edge dimension (pixels) accepted for a shared GPU frame, matching the rasterizer cap.
pub const MAX_GPU_FRAME_DIM: u32 = 4096;

/// Maximum total pixels accepted for a shared GPU frame (`4096 * 4096`).
pub const MAX_GPU_FRAME_PIXELS: u64 = 4096 * 4096;

/// Maximum length in bytes of a session-scoped Windows shared NT object name.
pub const MAX_SHARED_HANDLE_NAME_LEN: usize = 128;

/// Mach message ID (`'OFF1'`) tagging out-of-band macOS `IOSurface` slot registration messages.
pub const MACOS_MACH_MSG_ID: i32 = 0x4F46_4631;

/// Required length in lowercase ASCII hex characters of the host-issued 128-bit session nonce.
pub const SESSION_NONCE_HEX_LEN: usize = 32;

/// Adapter identifier carried in [`GpuLaneOffer`] and [`GpuLaneStatus::Active`].
///
/// On Windows, exact DXGI adapter LUID (`HighPart`, `LowPart`) equality is required for
/// same-adapter shared-handle interop; vendor name alone never establishes interop across hybrid
/// iGPU/dGPU systems. On macOS, `IOSurface` is kernel-managed across same-host Metal devices and
/// uses [`AdapterLuid::MACOS_ANY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(any(feature = "host", feature = "engine"), derive(Serialize, Deserialize))]
pub struct AdapterLuid {
    pub high: i32,
    pub low: u32,
}

impl AdapterLuid {
    /// Sentinel identifier used on macOS where `IOSurface` sharing is kernel-managed across
    /// same-host Metal devices.
    pub const MACOS_ANY: Self = Self { high: 0, low: 0 };
}

/// Supported cross-process GPU frame transport mechanisms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(any(feature = "host", feature = "engine"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "host", feature = "engine"), serde(rename_all = "snake_case"))]
pub enum GpuTransportKind {
    /// Windows same-adapter D3D12 named shared texture with a per-slot named `ID3D12Fence`
    /// consumer release fence, imported via `rune::NativeSurface`.
    WindowsD3d12SharedFence,
    /// macOS `IOSurface` transferred as an owned Mach send right
    /// (`IOSurfaceCreateMachPort` / `IOSurfaceLookupFromMachPort`) over a session-scoped Mach
    /// bootstrap service, sampled zero-copy in place via `rune::NativeSurface` and recycled via
    /// `PixelBuffer::on_release`.
    MacosIoSurfaceMach,
}

/// Pixel channel layout stored in a shared GPU texture.
///
/// `rune::NativeSurface` accepts BGRA8 (not packed RGBA8), so `opencode-office-engine` runs an
/// explicit lossless producer-side RGBA8 -> BGRA8 render pass instead of reinterpreting channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(any(feature = "host", feature = "engine"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "host", feature = "engine"), serde(rename_all = "snake_case"))]
pub enum GpuPixelFormat {
    Bgra8Unorm,
}

/// Transfer / color-space encoding of RGB channels inside a shared GPU texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(any(feature = "host", feature = "engine"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "host", feature = "engine"), serde(rename_all = "snake_case"))]
pub enum GpuColorSpace {
    /// sRGB-encoded values stored in a UNORM texture, decoded in `features/office/src/blit.wgsl`
    /// when compositing into a linear-light pass.
    Srgb,
}

/// Alpha premultiplication convention matching Vello's unpremultiplied output and `blit.wgsl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(any(feature = "host", feature = "engine"), derive(Serialize, Deserialize))]
#[cfg_attr(any(feature = "host", feature = "engine"), serde(rename_all = "snake_case"))]
pub enum GpuAlphaMode {
    /// Straight (unpremultiplied) alpha in `[0, 1]`; consumer multiplies `rgb * (a * clip_cover)`.
    Straight,
}

/// Opt-in GPU frame lane capabilities advertised by `opencode-office-engine` in `Response::Hello`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "host", derive(Deserialize))]
pub struct GpuLaneCapabilities {
    pub version: u32,
    #[cfg_attr(feature = "host", serde(default))]
    pub transports: Vec<GpuTransportKind>,
    #[cfg_attr(feature = "host", serde(default))]
    pub formats: Vec<GpuPixelFormat>,
    pub max_slots: u32,
    pub max_pool_bytes: u64,
}

impl GpuLaneCapabilities {
    /// Default capability record advertised by Windows `opencode-office-engine` builds.
    pub fn windows_d3d12_default() -> Self {
        Self {
            version: GPU_LANE_VERSION,
            transports: vec![GpuTransportKind::WindowsD3d12SharedFence],
            formats: vec![GpuPixelFormat::Bgra8Unorm],
            max_slots: MAX_GPU_POOL_SLOTS,
            max_pool_bytes: MAX_GPU_POOL_BYTES,
        }
    }

    /// Returns true when the advertised capability set supports the Windows D3D12 lane.
    pub fn supports_windows_d3d12(&self) -> bool {
        self.version == GPU_LANE_VERSION
            && self.transports.contains(&GpuTransportKind::WindowsD3d12SharedFence)
            && self.formats.contains(&GpuPixelFormat::Bgra8Unorm)
            && self.max_slots >= 1
            && self.max_pool_bytes >= 4
    }

    /// Default capability record advertised by macOS `opencode-office-engine` builds.
    pub fn macos_iosurface_default() -> Self {
        Self {
            version: GPU_LANE_VERSION,
            transports: vec![GpuTransportKind::MacosIoSurfaceMach],
            formats: vec![GpuPixelFormat::Bgra8Unorm],
            max_slots: MACOS_GPU_POOL_SLOTS,
            max_pool_bytes: MAX_GPU_POOL_BYTES,
        }
    }

    /// Returns true when the advertised capability set supports the macOS `IOSurface` Mach lane.
    pub fn supports_macos_iosurface(&self) -> bool {
        self.version == GPU_LANE_VERSION
            && self.transports.contains(&GpuTransportKind::MacosIoSurfaceMach)
            && self.formats.contains(&GpuPixelFormat::Bgra8Unorm)
            && self.max_slots >= 1
            && self.max_pool_bytes >= 4
    }
}

/// Host-proposed GPU frame lane configuration sent only after `Hello` advertises compatibility.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "host", derive(Serialize))]
#[cfg_attr(feature = "engine", derive(Deserialize))]
pub struct GpuLaneOffer {
    /// Monotonic host-assigned connection/device epoch scoping all slots, frames, and releases.
    pub epoch: u64,
    pub version: u32,
    pub transport: GpuTransportKind,
    pub adapter_luid: AdapterLuid,
    pub format: GpuPixelFormat,
    pub color_space: GpuColorSpace,
    pub alpha: GpuAlphaMode,
    /// Unpredictable 128-bit lowercase-hex token generated by the host to bind session-scoped
    /// Windows NT handle names to this verified sidecar session.
    pub session_nonce: String,
    pub max_slots: u32,
    pub max_pool_bytes: u64,
}

/// Result of `Request::ConfigureGpuLane` (or an asynchronous device-loss fallback notification).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "engine", serde(tag = "status", rename_all = "snake_case"))]
pub enum GpuLaneStatus {
    /// Engine matched `adapter_luid` exactly and enabled shared GPU frame publication for `epoch`.
    Active {
        epoch: u64,
        transport: GpuTransportKind,
        adapter_luid: AdapterLuid,
        format: GpuPixelFormat,
        color_space: GpuColorSpace,
        alpha: GpuAlphaMode,
        max_slots: u32,
        max_pool_bytes: u64,
    },
    /// Engine declined or abandoned GPU transport for `epoch` and will emit standard RGBA8 frames.
    FallbackBytes {
        epoch: u64,
        reason: String,
    },
}

#[cfg(feature = "host")]
impl<'de> Deserialize<'de> for GpuLaneStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(variant_identifier, rename_all = "snake_case")]
        enum Tag {
            Active,
            FallbackBytes,
        }
        #[derive(Deserialize)]
        struct Raw {
            status: Tag,
            epoch: Option<u64>,
            transport: Option<GpuTransportKind>,
            adapter_luid: Option<AdapterLuid>,
            format: Option<GpuPixelFormat>,
            color_space: Option<GpuColorSpace>,
            alpha: Option<GpuAlphaMode>,
            max_slots: Option<u32>,
            max_pool_bytes: Option<u64>,
            reason: Option<String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw.status {
            Tag::Active => Ok(Self::Active {
                epoch: raw.epoch.ok_or_else(|| serde::de::Error::missing_field("epoch"))?,
                transport: raw.transport.ok_or_else(|| serde::de::Error::missing_field("transport"))?,
                adapter_luid: raw
                    .adapter_luid
                    .ok_or_else(|| serde::de::Error::missing_field("adapter_luid"))?,
                format: raw.format.ok_or_else(|| serde::de::Error::missing_field("format"))?,
                color_space: raw
                    .color_space
                    .ok_or_else(|| serde::de::Error::missing_field("color_space"))?,
                alpha: raw.alpha.ok_or_else(|| serde::de::Error::missing_field("alpha"))?,
                max_slots: raw.max_slots.ok_or_else(|| serde::de::Error::missing_field("max_slots"))?,
                max_pool_bytes: raw
                    .max_pool_bytes
                    .ok_or_else(|| serde::de::Error::missing_field("max_pool_bytes"))?,
            }),
            Tag::FallbackBytes => Ok(Self::FallbackBytes {
                epoch: raw.epoch.ok_or_else(|| serde::de::Error::missing_field("epoch"))?,
                reason: raw.reason.ok_or_else(|| serde::de::Error::missing_field("reason"))?,
            }),
        }
    }
}

/// Registration record for one bounded shared texture slot in the active pool.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "host", derive(Deserialize))]
pub struct GpuPoolSlot {
    pub epoch: u64,
    pub slot_id: u32,
    /// Strictly increasing per-slot allocation generation, bumped on resize or recreation.
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub format: GpuPixelFormat,
    pub color_space: GpuColorSpace,
    pub alpha: GpuAlphaMode,
    /// Session-scoped NT object name (`Local\opencode-office-<nonce>-e<epoch>-s<slot>-g<gen>`).
    pub texture_name: String,
    /// Session-scoped per-slot release fence name (`Local\opencode-office-<nonce>-e<epoch>-f<slot>`).
    pub release_fence_name: String,
}

/// Metadata attached to a GPU-backed page or spreadsheet frame referencing a registered slot.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "host", derive(Deserialize))]
pub struct GpuFrame {
    pub epoch: u64,
    pub slot_id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub format: GpuPixelFormat,
    pub color_space: GpuColorSpace,
    pub alpha: GpuAlphaMode,
    /// Producer-private ready fence value waited to completion on the engine's D3D12 queue before
    /// publishing this frame (distinct from `release_fence_value`).
    pub producer_fence_value: u64,
    /// Per-slot consumer release fence value signaled on the host's D3D12 queue after copying the
    /// shared texture into a host-owned target. Strictly increasing per `(epoch, slot_id)`.
    pub release_fence_value: u64,
}

/// How the host retired a published GPU slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "host", derive(Serialize))]
#[cfg_attr(feature = "host", serde(tag = "kind", rename_all = "snake_case"))]
pub enum GpuSlotRelease {
    /// Windows D3D12: host submitted a GPU read and queued a release-fence signal to
    /// `fence_value`. Producer must observe `release_fence.GetCompletedValue() >= fence_value`
    /// before reusing the slot.
    FenceSignaled { fence_value: u64 },
    /// macOS `IOSurface`: every host handle and Metal GPU command buffer sampling the in-place
    /// surface for `sequence` (matching `GpuFrame::release_fence_value`) has completed and dropped
    /// via `PixelBuffer::on_release`. Producer may recycle the slot immediately.
    Completed { sequence: u64 },
    /// Host rejected, superseded, or dropped the frame without scheduling a GPU read. Producer may
    /// recycle the slot immediately without waiting on the release fence.
    Discarded,
}

#[cfg(feature = "engine")]
impl<'de> Deserialize<'de> for GpuSlotRelease {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(variant_identifier, rename_all = "snake_case")]
        enum Tag {
            FenceSignaled,
            Completed,
            Discarded,
        }
        #[derive(Deserialize)]
        struct Raw {
            kind: Tag,
            fence_value: Option<u64>,
            sequence: Option<u64>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw.kind {
            Tag::FenceSignaled => Ok(Self::FenceSignaled {
                fence_value: raw
                    .fence_value
                    .ok_or_else(|| serde::de::Error::missing_field("fence_value"))?,
            }),
            Tag::Completed => Ok(Self::Completed {
                sequence: raw.sequence.ok_or_else(|| serde::de::Error::missing_field("sequence"))?,
            }),
            Tag::Discarded => Ok(Self::Discarded),
        }
    }
}

/// Returns true if `nonce` is a valid 128-bit lowercase ASCII hex session token.
pub fn is_valid_session_nonce(nonce: &str) -> bool {
    nonce.len() == SESSION_NONCE_HEX_LEN
        && nonce.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Decodes a validated 32-character lowercase ASCII hex session nonce into 16 raw bytes.
pub fn parse_session_nonce_bytes(nonce: &str) -> Option<[u8; 16]> {
    if !is_valid_session_nonce(nonce) {
        return None;
    }
    let hex = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let bytes = nonce.as_bytes();
    let mut out = [0u8; 16];
    for (i, dst) in out.iter_mut().enumerate() {
        *dst = (hex(bytes[i * 2])? << 4) | hex(bytes[i * 2 + 1])?;
    }
    Some(out)
}

/// Canonical session-scoped macOS Mach bootstrap service name binding out-of-band `IOSurface`
/// port-right transfer to `(nonce, epoch)`. Never serializes a raw Mach port or global surface ID.
pub fn mach_service_name(nonce: &str, epoch: u64) -> String {
    format!("co.anomaly.opencode.office.{nonce}.e{epoch}")
}

/// Session-scoped Windows NT object namespace prefix binding shared handles to `nonce`.
pub fn handle_name_prefix(nonce: &str) -> String {
    format!("Local\\opencode-office-{nonce}-")
}

/// Canonical shared texture NT handle name for `(nonce, epoch, slot_id, generation)`.
pub fn texture_handle_name(nonce: &str, epoch: u64, slot_id: u32, generation: u64) -> String {
    format!("Local\\opencode-office-{nonce}-e{epoch}-s{slot_id}-g{generation}")
}

/// Canonical per-slot shared `ID3D12Fence` release handle name for `(nonce, epoch, slot_id)`.
pub fn fence_handle_name(nonce: &str, epoch: u64, slot_id: u32) -> String {
    format!("Local\\opencode-office-{nonce}-e{epoch}-f{slot_id}")
}

/// Verifies that `name` stays strictly within `nonce`'s `Local\` prefix with no path separators,
/// traversal characters, NUL bytes, or excessive length.
pub fn is_valid_handle_name(name: &str, nonce: &str) -> bool {
    if !is_valid_session_nonce(nonce) || name.len() > MAX_SHARED_HANDLE_NAME_LEN {
        return false;
    }
    let prefix = handle_name_prefix(nonce);
    let Some(suffix) = name.strip_prefix(&prefix) else {
        return false;
    };
    !suffix.is_empty()
        && suffix.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z' | b'-'))
}

/// Checks that `width` x `height` fits inside the non-zero Office frame dimension and pixel caps.
pub fn is_valid_dimensions(width: u32, height: u32) -> bool {
    if width == 0 || height == 0 || width > MAX_GPU_FRAME_DIM || height > MAX_GPU_FRAME_DIM {
        return false;
    }
    u64::from(width).saturating_mul(u64::from(height)) <= MAX_GPU_FRAME_PIXELS
}

/// Returns the byte footprint (`width * height * 4`) of a validated BGRA8 frame, or `None` if invalid.
pub fn frame_byte_size(width: u32, height: u32) -> Option<u64> {
    if !is_valid_dimensions(width, height) {
        return None;
    }
    u64::from(width).checked_mul(u64::from(height))?.checked_mul(4)
}
