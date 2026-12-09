//! Isolated macOS `IOSurface`, Metal, and Mach-port IPC helpers for `opencode-office-engine`.
//!
//! Every macOS `unsafe` block in `opencode-office-engine` lives in this single private module.
//! Transfers owned `IOSurface` Mach send rights (`IOSurfaceCreateMachPort`) via `mach_msg` over
//! the host's session-scoped bootstrap service (`co.anomaly.opencode.office.<nonce>.e<epoch>`);
//! never uses global guessable `IOSurfaceID`s (`IOSurfaceLookup`).

use std::ffi::{CString, c_char, c_void};
use std::mem::size_of;

use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString};
use objc2_io_surface::{
    IOSurfaceRef, kIOSurfaceAllocSize, kIOSurfaceBytesPerElement, kIOSurfaceBytesPerRow,
    kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
};
use objc2_metal::{
    MTLDevice, MTLGPUFamily, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType,
    MTLTextureUsage,
};
use office_protocol::gpu::MACOS_MACH_MSG_ID;
use vello::wgpu;
use vello::wgpu::hal::api::Metal;

type MachPort = u32;
type KernReturn = i32;

const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSG_TYPE_COPY_SEND: u8 = 19;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_PORT_DEAD: MachPort = u32::MAX;
const MACH_SEND_MSG: i32 = 0x0000_0001;
const MACH_SEND_TIMEOUT: i32 = 0x0000_0010;
const MACH_SEND_TIMEOUT_MS: u32 = 1000;
const TASK_BOOTSTRAP_PORT: i32 = 4;
/// CoreVideo `kCVPixelFormatType_32BGRA` (`'BGRA'`).
const BGRA_PIXEL_FORMAT: i32 = 0x4247_5241;
/// Minimum row alignment in bytes required by Metal for `IOSurface`-backed 2D textures.
const MIN_METAL_ROW_ALIGN: usize = 16;

#[allow(unsafe_code)]
unsafe extern "C" {
    fn mach_task_self() -> MachPort;
    fn task_get_special_port(task: MachPort, which: i32, port: *mut MachPort) -> KernReturn;
    fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
    fn bootstrap_look_up(bp: MachPort, service_name: *const c_char, sp: *mut MachPort) -> KernReturn;
    fn mach_msg(
        msg: *mut MachMsgHeader,
        option: i32,
        send_size: u32,
        rcv_size: u32,
        rcv_name: MachPort,
        timeout: u32,
        notify: MachPort,
    ) -> KernReturn;
    fn mach_msg_destroy(msg: *mut MachMsgHeader);
}

#[allow(unsafe_code)]
#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreateMachPort(buffer: *const c_void) -> MachPort;
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct MachMsgHeader {
    msgh_bits: u32,
    msgh_size: u32,
    msgh_remote_port: MachPort,
    msgh_local_port: MachPort,
    msgh_voucher_port: MachPort,
    msgh_id: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct MachMsgBody {
    msgh_descriptor_count: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct MachMsgPortDescriptor {
    name: MachPort,
    pad1: u32,
    pad2: u16,
    disposition: u8,
    type_: u8,
}

/// Wire layout matching `features/office/src/gpu_lane/mac_mach.rs` (88 bytes, zero padding gaps).
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct SlotSendMsg {
    header: MachMsgHeader,
    body: MachMsgBody,
    port_desc: MachMsgPortDescriptor,
    nonce: [u8; 16],
    epoch: u64,
    generation: u64,
    slot_id: u32,
    width: u32,
    height: u32,
    reserved: u32,
}

const _: () = assert!(size_of::<MachMsgHeader>() == 24);
const _: () = assert!(size_of::<MachMsgBody>() == 4);
const _: () = assert!(size_of::<MachMsgPortDescriptor>() == 12);
const _: () = assert!(size_of::<SlotSendMsg>() == 88);

/// RAII owner for one Mach send right, guaranteeing `mach_port_deallocate` on every exit path.
struct OwnedMachSendPort(MachPort);

impl OwnedMachSendPort {
    fn new(port: MachPort, label: &str) -> Result<Self, String> {
        if port == 0 || port == MACH_PORT_DEAD {
            return Err(format!("{label} returned null or dead Mach port"));
        }
        Ok(Self(port))
    }

    fn raw(&self) -> MachPort {
        self.0
    }
}

impl Drop for OwnedMachSendPort {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.0` is a validated, uniquely owned Mach send right in this task.
        unsafe {
            let _ = mach_port_deallocate(mach_task_self(), self.0);
        }
    }
}

/// Keeps the producer's `IOSurfaceRef` retained inside `wgpu`'s Metal texture drop callback until
/// every submitted command buffer referencing the texture has retired.
struct RetainedIoSurface {
    _surface: CFRetained<IOSurfaceRef>,
}

// SAFETY: CoreFoundation retain/release (`CFRetain`/`CFRelease`) on `IOSurfaceRef` is atomic and
// thread-safe per Apple documentation; `Drop` only releases this owned reference.
#[allow(unsafe_code)]
unsafe impl Send for RetainedIoSurface {}

// SAFETY: `RetainedIoSurface` exposes no shared mutable access to the `IOSurface` pixels; it only
// holds an owned CoreFoundation reference until dropped (`wgpu_hal::DropCallback` requires `Sync`).
#[allow(unsafe_code)]
unsafe impl Sync for RetainedIoSurface {}

/// Connected Mach send port to the host's per-epoch `IOSurface` receiver.
pub(super) struct MachSender {
    remote: OwnedMachSendPort,
}

impl MachSender {
    #[allow(unsafe_code)]
    pub(super) fn connect(service_name: &str) -> Result<Self, String> {
        let c_name = CString::new(service_name).map_err(|e| format!("invalid Mach service name: {e}"))?;
        let mut raw_bp: MachPort = 0;
        // SAFETY: `mach_task_self()` returns this task's port and `&mut raw_bp` is a writable
        // aligned `MachPort` out-pointer.
        let kr = unsafe { task_get_special_port(mach_task_self(), TASK_BOOTSTRAP_PORT, &mut raw_bp) };
        if kr != 0 {
            return Err(format!("task_get_special_port failed: {kr}"));
        }
        let bp = OwnedMachSendPort::new(raw_bp, "task_get_special_port")?;
        let mut raw_remote: MachPort = 0;
        // SAFETY: `bp` is this task's live bootstrap port send right, `c_name` is a valid
        // NUL-terminated C string, and `&mut raw_remote` is a writable `MachPort` out-pointer.
        let kr = unsafe { bootstrap_look_up(bp.raw(), c_name.as_ptr(), &mut raw_remote) };
        if kr != 0 {
            return Err(format!("bootstrap_look_up failed: {kr}"));
        }
        let remote = OwnedMachSendPort::new(raw_remote, "bootstrap_look_up")?;
        Ok(Self { remote })
    }

    #[allow(unsafe_code)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn send_slot(
        &self,
        nonce: [u8; 16],
        epoch: u64,
        slot_id: u32,
        generation: u64,
        width: u32,
        height: u32,
        surface: &IOSurfaceRef,
    ) -> Result<(), String> {
        // SAFETY: `surface` is a live retained `IOSurfaceRef`; `IOSurfaceCreateMachPort` returns a
        // fresh Mach send right owned by this task (or `0` on failure).
        let raw_surface_port = unsafe { IOSurfaceCreateMachPort(std::ptr::from_ref(surface).cast::<c_void>()) };
        let surface_port = OwnedMachSendPort::new(raw_surface_port, "IOSurfaceCreateMachPort")?;
        let mut msg = SlotSendMsg {
            header: MachMsgHeader {
                msgh_bits: MACH_MSGH_BITS_COMPLEX | u32::from(MACH_MSG_TYPE_COPY_SEND),
                msgh_size: size_of::<SlotSendMsg>() as u32,
                msgh_remote_port: self.remote.raw(),
                msgh_local_port: 0,
                msgh_voucher_port: 0,
                msgh_id: MACOS_MACH_MSG_ID,
            },
            body: MachMsgBody { msgh_descriptor_count: 1 },
            port_desc: MachMsgPortDescriptor {
                name: surface_port.raw(),
                pad1: 0,
                pad2: 0,
                disposition: MACH_MSG_TYPE_COPY_SEND,
                type_: MACH_MSG_PORT_DESCRIPTOR,
            },
            nonce,
            epoch,
            generation,
            slot_id,
            width,
            height,
            reserved: 0,
        };
        // SAFETY: `SlotSendMsg` is `#[repr(C)]` starting with `header`, `msgh_size` equals its
        // exact 88-byte size, and both `remote` and `surface_port` are live send rights copied via
        // `MACH_MSG_TYPE_COPY_SEND` (leaving our owned send rights intact regardless of outcome).
        let kr = unsafe {
            mach_msg(
                &mut msg.header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                msg.header.msgh_size,
                0,
                0,
                MACH_SEND_TIMEOUT_MS,
                0,
            )
        };
        if kr != 0 {
            // SAFETY: if `mach_msg` pseudo-received `msg` after copying out port rights during
            // send failure, `mach_msg_destroy` releases those extra rights; if it failed earlier,
            // `MACH_MSG_TYPE_COPY_SEND` rights are left intact for `OwnedMachSendPort::drop`.
            unsafe {
                mach_msg_destroy(&mut msg.header);
            }
            return Err(format!("mach_msg send IOSurface slot {slot_id} failed: {kr}"));
        }
        Ok(())
    }
}

/// Allocated `IOSurface`-backed `MTLPixelFormatBGRA8Unorm` texture wrapped for `wgpu` rendering.
pub(super) struct SharedAllocation {
    pub width: u32,
    pub height: u32,
    /// Actual aligned `IOSurface` allocation size in bytes (`>= width * height * 4`).
    pub alloc_bytes: u64,
    _texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub surface: CFRetained<IOSurfaceRef>,
}

pub(super) enum AllocResult {
    Created(SharedAllocation),
    ExceedsBudget,
}

/// Returns true when `device` is backed by `wgpu`'s Metal HAL backend.
#[allow(unsafe_code)]
pub fn is_metal_device(device: &wgpu::Device) -> bool {
    // SAFETY: briefly borrows the underlying Metal HAL handle without mutating HAL state.
    unsafe { device.as_hal::<Metal>() }.is_some()
}

/// Verifies `device` is backed by `wgpu`'s Metal HAL on a unified-memory GPU. Discrete dual-GPU
/// Macs fail closed to `FallbackBytes` because `AdapterLuid::MACOS_ANY` does not pin host and
/// engine to the same discrete VRAM GPU.
#[allow(unsafe_code)]
pub(super) fn verify_unified_metal_device(device: &wgpu::Device) -> Result<(), String> {
    // SAFETY: briefly borrows the underlying Metal HAL handle without mutating HAL state.
    let hal = unsafe { device.as_hal::<Metal>() }
        .ok_or_else(|| "macOS GPU lane requires wgpu's Metal backend".to_owned())?;
    if !hal.raw_device().hasUnifiedMemory() {
        return Err("macOS IOSurface GPU lane requires a unified-memory Metal GPU".to_owned());
    }
    Ok(())
}

/// Computes the aligned `IOSurface` byte footprint (`>= width * height * 4`) and allocates a
/// `kCVPixelFormatType_32BGRA` `IOSurface` wrapped as a `wgpu::TextureFormat::Bgra8Unorm` render
/// target on `device`.
#[allow(unsafe_code)]
pub(super) fn create_shared_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    unpadded_bytes: u64,
    max_pool_bytes: u64,
) -> Result<AllocResult, String> {
    // SAFETY: `kIOSurface*` statics are immutable `CFString` constants from `IOSurface.framework`.
    let (key_w, key_h, key_bpe, key_bpr, key_alloc, key_fmt) = unsafe {
        (
            kIOSurfaceWidth,
            kIOSurfaceHeight,
            kIOSurfaceBytesPerElement,
            kIOSurfaceBytesPerRow,
            kIOSurfaceAllocSize,
            kIOSurfacePixelFormat,
        )
    };
    let max_w = IOSurfaceRef::property_maximum(key_w);
    let max_h = IOSurfaceRef::property_maximum(key_h);
    if (max_w > 0 && width as usize > max_w) || (max_h > 0 && height as usize > max_h) {
        return Ok(AllocResult::ExceedsBudget);
    }

    let unpadded_row = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "IOSurface row stride overflow".to_owned())?;
    let min_bpr = unpadded_row
        .checked_next_multiple_of(MIN_METAL_ROW_ALIGN)
        .ok_or_else(|| "IOSurface aligned row overflow".to_owned())?;
    let bytes_per_row = IOSurfaceRef::align_property(key_bpr, min_bpr).max(min_bpr);
    let raw_alloc = bytes_per_row
        .checked_mul(height as usize)
        .ok_or_else(|| "IOSurface allocation size overflow".to_owned())?;
    let aligned_alloc = IOSurfaceRef::align_property(key_alloc, raw_alloc).max(raw_alloc);
    if (aligned_alloc as u64).max(unpadded_bytes) > max_pool_bytes {
        return Ok(AllocResult::ExceedsBudget);
    }

    let w_i32 = i32::try_from(width).map_err(|_| "IOSurface width out of range".to_owned())?;
    let h_i32 = i32::try_from(height).map_err(|_| "IOSurface height out of range".to_owned())?;
    let bpr_i32 = i32::try_from(bytes_per_row).map_err(|_| "IOSurface stride out of range".to_owned())?;
    let alloc_i32 = i32::try_from(aligned_alloc).map_err(|_| "IOSurface size out of range".to_owned())?;

    let w_num = CFNumber::new_i32(w_i32);
    let h_num = CFNumber::new_i32(h_i32);
    let bpe_num = CFNumber::new_i32(4);
    let bpr_num = CFNumber::new_i32(bpr_i32);
    let alloc_num = CFNumber::new_i32(alloc_i32);
    let fmt_num = CFNumber::new_i32(BGRA_PIXEL_FORMAT);

    let keys: [&CFString; 6] = [key_w, key_h, key_bpe, key_bpr, key_alloc, key_fmt];
    let values: [&CFNumber; 6] = [&w_num, &h_num, &bpe_num, &bpr_num, &alloc_num, &fmt_num];
    let props = CFDictionary::<CFString, CFNumber>::from_slices(&keys, &values);

    // SAFETY: `props` maps valid `kIOSurface*` `CFString` keys to integer `CFNumber` values;
    // `IOSurfaceRef::new` returns an owned `CFRetained<IOSurfaceRef>` or `None`.
    let surface = unsafe { IOSurfaceRef::new(props.as_opaque()) }
        .ok_or_else(|| format!("IOSurfaceCreate({width}x{height}) returned null"))?;

    let actual_bytes = (surface.alloc_size() as u64).max(unpadded_bytes);
    if actual_bytes > max_pool_bytes {
        return Ok(AllocResult::ExceedsBudget);
    }

    // Drain any autoreleased Objective-C objects created on the `office-raster` worker thread.
    let mtl_tex = autoreleasepool(|_| {
        // SAFETY: borrows the underlying Metal `MTLDevice` without mutating HAL state.
        let hal = unsafe { device.as_hal::<Metal>() }
            .ok_or_else(|| "wgpu device is no longer backed by Metal".to_owned())?;
        let raw_device = hal.raw_device();
        if !raw_device.hasUnifiedMemory() {
            return Err("macOS IOSurface GPU lane requires a unified-memory Metal GPU".to_owned());
        }
        // SAFETY: `width` and `height` are validated non-zero dimensions `<= MAX_GPU_FRAME_DIM`,
        // and `BGRA8Unorm` is a valid 2D Metal pixel format.
        let mtl_desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                width as usize,
                height as usize,
                false,
            )
        };
        mtl_desc.setUsage(MTLTextureUsage::RenderTarget);
        // Set explicit `Shared` only on Apple GPU families; leave `MTLTextureDescriptor`'s default
        // `storageMode` intact on unified Intel iGPUs so macOS 13 Metal validation accepts it.
        if raw_device.supportsFamily(MTLGPUFamily::Apple1) {
            mtl_desc.setStorageMode(MTLStorageMode::Shared);
        }
        raw_device
            .newTextureWithDescriptor_iosurface_plane(&mtl_desc, &surface, 0)
            .ok_or_else(|| format!("newTextureWithDescriptor:iosurface:plane({width}x{height}) failed"))
    })?;

    let desc = wgpu::TextureDescriptor {
        label: Some("office-iosurface-bgra"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    };
    let keep = RetainedIoSurface { _surface: surface.clone() };
    // SAFETY: `mtl_tex` is a 2D single-mip single-sample `BGRA8Unorm` texture on `device` backed
    // by `surface`, and `keep` retains `surface` until `wgpu` drops the HAL texture after GPU use.
    let hal_tex = unsafe {
        wgpu::hal::metal::Device::texture_from_raw(
            mtl_tex,
            desc.format,
            MTLTextureType::Type2D,
            1,
            1,
            wgpu::hal::CopyExtent { width, height, depth: 1 },
            Some(Box::new(move || drop(keep))),
        )
    };
    // SAFETY: `hal_tex` belongs to `device` and matches `desc` in format, dimensions, and usage.
    let texture = unsafe {
        device.create_texture_from_hal::<Metal>(hal_tex, &desc, wgpu::TextureUses::COLOR_TARGET)
    };
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    Ok(AllocResult::Created(SharedAllocation {
        width,
        height,
        alloc_bytes: actual_bytes,
        _texture: texture,
        view,
        surface,
    }))
}
