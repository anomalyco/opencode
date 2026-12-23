//! Shared macOS Mach-port IPC wire layout, constants, and RAII send-right guard for the
//! out-of-band `IOSurface` GPU frame lane (`opencode-feature-office` <-> `opencode-office-engine`).

use std::mem::size_of;

use crate::gpu::MACOS_MACH_MSG_ID;

pub type MachPort = u32;
pub type KernReturn = i32;

pub const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
pub const MACH_MSG_TYPE_COPY_SEND: u8 = 19;
pub const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
pub const MACH_PORT_DEAD: MachPort = u32::MAX;
pub const MACH_SEND_MSG: i32 = 0x0000_0001;
pub const MACH_SEND_TIMEOUT: i32 = 0x0000_0010;
pub const TASK_BOOTSTRAP_PORT: i32 = 4;
/// CoreVideo `kCVPixelFormatType_32BGRA` (`'BGRA'`).
pub const BGRA_PIXEL_FORMAT: u32 = 0x4247_5241;

#[allow(unsafe_code)]
unsafe extern "C" {
    pub fn mach_task_self() -> MachPort;
    pub fn task_get_special_port(task: MachPort, which: i32, port: *mut MachPort) -> KernReturn;
    pub fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
    pub fn mach_msg(
        msg: *mut MachMsgHeader,
        option: i32,
        send_size: u32,
        rcv_size: u32,
        rcv_name: MachPort,
        timeout: u32,
        notify: MachPort,
    ) -> KernReturn;
    pub fn mach_msg_destroy(msg: *mut MachMsgHeader);
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MachMsgHeader {
    pub msgh_bits: u32,
    pub msgh_size: u32,
    pub msgh_remote_port: MachPort,
    pub msgh_local_port: MachPort,
    pub msgh_voucher_port: MachPort,
    pub msgh_id: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MachMsgBody {
    pub msgh_descriptor_count: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MachMsgPortDescriptor {
    pub name: MachPort,
    pub pad1: u32,
    pub pad2: u16,
    pub disposition: u8,
    pub type_: u8,
}

/// 88-byte out-of-band Mach message carrying one `IOSurface` send right (zero padding gaps).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct SlotSendMsg {
    pub header: MachMsgHeader,
    pub body: MachMsgBody,
    pub port_desc: MachMsgPortDescriptor,
    pub nonce: [u8; 16],
    pub epoch: u64,
    pub generation: u64,
    pub slot_id: u32,
    pub width: u32,
    pub height: u32,
    pub reserved: u32,
}

const _: () = assert!(size_of::<MachMsgHeader>() == 24);
const _: () = assert!(size_of::<MachMsgBody>() == 4);
const _: () = assert!(size_of::<MachMsgPortDescriptor>() == 12);
const _: () = assert!(size_of::<SlotSendMsg>() == 88);

impl SlotSendMsg {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        remote_port: MachPort,
        surface_port: MachPort,
        nonce: [u8; 16],
        epoch: u64,
        slot_id: u32,
        generation: u64,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            header: MachMsgHeader {
                msgh_bits: MACH_MSGH_BITS_COMPLEX | u32::from(MACH_MSG_TYPE_COPY_SEND),
                msgh_size: size_of::<Self>() as u32,
                msgh_remote_port: remote_port,
                msgh_local_port: 0,
                msgh_voucher_port: 0,
                msgh_id: MACOS_MACH_MSG_ID,
            },
            body: MachMsgBody { msgh_descriptor_count: 1 },
            port_desc: MachMsgPortDescriptor {
                name: surface_port,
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
        }
    }

    /// Sends this complex 88-byte `SlotSendMsg` with `MACH_MSG_TYPE_COPY_SEND` rights and destroys
    /// any pseudo-received copyin rights on send failure.
    #[allow(unsafe_code)]
    pub fn send(&mut self, timeout_ms: u32) -> Result<(), KernReturn> {
        let size = size_of::<Self>() as u32;
        self.header.msgh_size = size;
        let ptr = std::ptr::from_mut(self).cast::<MachMsgHeader>();
        // SAFETY: `SlotSendMsg` is `#[repr(C)]` starting with `header`, `size` is pinned to its
        // exact 88-byte `size_of::<Self>()`, and `COPY_SEND` leaves caller-owned send rights intact.
        let kr = unsafe { mach_msg(ptr, MACH_SEND_MSG | MACH_SEND_TIMEOUT, size, 0, 0, timeout_ms, 0) };
        if kr != 0 {
            // SAFETY: releases any pseudo-received copyin rights on send failure while leaving the
            // caller's original `COPY_SEND` rights intact for `OwnedMachSendPort::drop`.
            unsafe { mach_msg_destroy(ptr) };
            return Err(kr);
        }
        Ok(())
    }
}

/// Sends a plain 24-byte non-complex `MachMsgHeader` with `COPY_SEND`, destroying any
/// pseudo-received right on send failure.
#[allow(unsafe_code)]
pub fn send_empty_msg(remote_port: MachPort, msg_id: i32, timeout_ms: u32) -> KernReturn {
    let mut hdr = MachMsgHeader {
        msgh_bits: u32::from(MACH_MSG_TYPE_COPY_SEND),
        msgh_size: size_of::<MachMsgHeader>() as u32,
        msgh_remote_port: remote_port,
        msgh_local_port: 0,
        msgh_voucher_port: 0,
        msgh_id: msg_id,
    };
    // SAFETY: `hdr` is a plain 24-byte non-complex `MachMsgHeader` sent with `COPY_SEND`.
    let kr = unsafe {
        mach_msg(&mut hdr, MACH_SEND_MSG | MACH_SEND_TIMEOUT, hdr.msgh_size, 0, 0, timeout_ms, 0)
    };
    if kr != 0 {
        // SAFETY: releases any pseudo-received copyin right on `MACH_SEND_TIMED_OUT` / send failure.
        unsafe { mach_msg_destroy(&mut hdr) };
    }
    kr
}

/// RAII owner for one Mach send right, guaranteeing `mach_port_deallocate` on every exit path.
pub struct OwnedMachSendPort(MachPort);

impl OwnedMachSendPort {
    pub fn new(port: MachPort, label: &str) -> Result<Self, String> {
        if port == 0 || port == MACH_PORT_DEAD {
            return Err(format!("{label} returned null or dead Mach port"));
        }
        Ok(Self(port))
    }

    pub fn raw(&self) -> MachPort {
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

/// Acquires this task's launchd bootstrap port send right wrapped in an [`OwnedMachSendPort`].
#[allow(unsafe_code)]
pub fn task_bootstrap_port() -> Result<OwnedMachSendPort, String> {
    let mut raw_bp: MachPort = 0;
    // SAFETY: `mach_task_self()` returns this task's port and `&mut raw_bp` is a writable
    // aligned `MachPort` out-pointer.
    let kr = unsafe { task_get_special_port(mach_task_self(), TASK_BOOTSTRAP_PORT, &mut raw_bp) };
    if kr != 0 {
        return Err(format!("task_get_special_port failed: {kr}"));
    }
    OwnedMachSendPort::new(raw_bp, "task_get_special_port")
}
