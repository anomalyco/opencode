//! The `office-mach-rx` receive loop: validates each Mach message (header, audit trailer sender
//! PID, session nonce, descriptor and `IOSurface` shape) before publishing it to the slot table.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use office_protocol::gpu::{MACOS_MACH_MSG_ID, frame_byte_size, is_valid_dimensions};
use office_protocol::mach::{
    BGRA_PIXEL_FORMAT, KernReturn, MACH_MSGH_BITS_COMPLEX, MACH_MSG_PORT_DESCRIPTOR, MACH_PORT_DEAD,
    MachPort, OwnedMachSendPort, SlotSendMsg, mach_msg, mach_msg_destroy,
};

use super::{OwnedIoSurface, SlotTable};

const MACH_MSG_TYPE_PORT_SEND: u8 = 17;
const MACH_RCV_MSG: i32 = 0x0000_0002;
/// `MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT)` (`3 << 24`) with `MACH_MSG_TRAILER_FORMAT_0`.
const MACH_RCV_TRAILER_AUDIT_OPT: i32 = 3 << 24;
const MACH_MSG_TRAILER_FORMAT_0: u32 = 0;
const MACH_RCV_TIMED_OUT: KernReturn = 0x1000_4003;
const MACH_RCV_TOO_LARGE: KernReturn = 0x1000_4004;
const MACH_RCV_INTERRUPTED: KernReturn = 0x1000_4005;
/// Simple non-complex wake message sent by `MachReceiver::drop` to unblock `mach_msg`.
pub(super) const WAKE_MSG_ID: i32 = 0x4F46_574B;

#[allow(unsafe_code)]
#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLookupFromMachPort(port: MachPort) -> *mut c_void;
    fn IOSurfaceGetWidth(buffer: *const c_void) -> usize;
    fn IOSurfaceGetHeight(buffer: *const c_void) -> usize;
    fn IOSurfaceGetPixelFormat(buffer: *const c_void) -> u32;
    fn IOSurfaceGetAllocSize(buffer: *const c_void) -> usize;
}

/// XNU `mach_msg_audit_trailer_t` appended immediately after `round_msg(header.msgh_size)`.
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct MachMsgAuditTrailer {
    msgh_trailer_type: u32,
    msgh_trailer_size: u32,
    msgh_seqno: u32,
    msgh_sender: [u32; 2],
    /// `audit_token_t.val`; index 5 is the kernel-authenticated sender PID (`audit_token_to_pid`).
    msgh_audit: [u32; 8],
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct SlotRecvMsg {
    msg: SlotSendMsg,
    trailer: MachMsgAuditTrailer,
    _slack: [u8; 32],
}

const _: () = assert!(size_of::<MachMsgAuditTrailer>() == 52);
const _: () = assert!(offset_of!(SlotRecvMsg, trailer) == 88);

#[allow(unsafe_code)]
#[allow(clippy::too_many_arguments)]
pub(super) fn recv_loop(
    recv_port: MachPort,
    epoch: u64,
    expected_nonce: [u8; 16],
    expected_pid: u32,
    max_slots: u32,
    max_pool_bytes: u64,
    stop: &AtomicBool,
    table: &Mutex<SlotTable>,
) {
    while !stop.load(Ordering::Acquire) {
        let mut rmsg = SlotRecvMsg::default();
        // SAFETY: `SlotRecvMsg` is `#[repr(C)]` starting with `msg.header` and contains only
        // integer/byte fields; `recv_port` stays live until `MachReceiver::drop` joins us.
        let kr = unsafe {
            mach_msg(
                &mut rmsg.msg.header,
                MACH_RCV_MSG | MACH_RCV_TRAILER_AUDIT_OPT,
                0,
                size_of::<SlotRecvMsg>() as u32,
                recv_port,
                0,
                0,
            )
        };
        if kr != 0 {
            if matches!(kr, MACH_RCV_INTERRUPTED | MACH_RCV_TOO_LARGE | MACH_RCV_TIMED_OUT) {
                continue;
            }
            if !stop.load(Ordering::Acquire) {
                table.lock().unwrap_or_else(|e| e.into_inner()).failed =
                    Some(format!("mach_msg receive failed: {kr}"));
                crate::registry::redraw();
            }
            break;
        }
        if stop.load(Ordering::Acquire) {
            // SAFETY: `mach_msg` returned `KERN_SUCCESS`, so `rmsg.msg.header` begins a valid
            // kernel-delivered message; `mach_msg_destroy` releases any attached port rights.
            unsafe {
                mach_msg_destroy(&mut rmsg.msg.header);
            }
            break;
        }
        let is_wake = rmsg.msg.header.msgh_id == WAKE_MSG_ID
            && (rmsg.msg.header.msgh_bits & MACH_MSGH_BITS_COMPLEX) == 0;
        if is_wake {
            // SAFETY: releases any unexpected reply/voucher right on a wake-tagged message.
            unsafe {
                mach_msg_destroy(&mut rmsg.msg.header);
            }
            continue;
        }
        // Short-circuit header -> audit trailer -> body so trailer/body offsets are only read
        // after `msgh_size == size_of::<SlotSendMsg>()` and descriptor checks pass.
        let msg_ok = (rmsg.msg.header.msgh_bits & MACH_MSGH_BITS_COMPLEX) != 0
            && rmsg.msg.header.msgh_size == size_of::<SlotSendMsg>() as u32
            && rmsg.msg.header.msgh_id == MACOS_MACH_MSG_ID
            && rmsg.msg.header.msgh_remote_port == 0
            && rmsg.msg.header.msgh_voucher_port == 0
            && rmsg.msg.body.msgh_descriptor_count == 1
            && rmsg.msg.port_desc.type_ == MACH_MSG_PORT_DESCRIPTOR
            && rmsg.msg.port_desc.disposition == MACH_MSG_TYPE_PORT_SEND
            && rmsg.msg.port_desc.name != 0
            && rmsg.msg.port_desc.name != MACH_PORT_DEAD
            && rmsg.trailer.msgh_trailer_type == MACH_MSG_TRAILER_FORMAT_0
            && rmsg.trailer.msgh_trailer_size >= size_of::<MachMsgAuditTrailer>() as u32
            && rmsg.trailer.msgh_audit[5] == expected_pid
            && constant_time_eq_16(&rmsg.msg.nonce, &expected_nonce)
            && rmsg.msg.epoch == epoch
            && rmsg.msg.slot_id < max_slots
            && rmsg.msg.generation > 0
            && is_valid_dimensions(rmsg.msg.width, rmsg.msg.height);
        if !msg_ok {
            // SAFETY: `mach_msg` returned `KERN_SUCCESS`; destroy releases any attached rights in
            // the rejected message without affecting `recv_port`.
            unsafe {
                mach_msg_destroy(&mut rmsg.msg.header);
            }
            continue;
        }

        let Ok(port_guard) = OwnedMachSendPort::new(rmsg.msg.port_desc.name, "mach_msg port") else {
            continue;
        };
        // SAFETY: `port_guard` holds a validated `MACH_MSG_TYPE_PORT_SEND` right from the verified
        // message descriptor; `IOSurfaceLookupFromMachPort` returns an owned `IOSurfaceRef` or null.
        let raw_surface = unsafe { IOSurfaceLookupFromMachPort(port_guard.raw()) };
        drop(port_guard);
        let Some(ptr) = NonNull::new(raw_surface) else {
            continue;
        };
        // SAFETY: `ptr` is a live owned `IOSurfaceRef` returned by `IOSurfaceLookupFromMachPort`.
        let (fmt, w, h, alloc_bytes) = unsafe {
            (
                IOSurfaceGetPixelFormat(ptr.as_ptr()),
                IOSurfaceGetWidth(ptr.as_ptr()),
                IOSurfaceGetHeight(ptr.as_ptr()),
                IOSurfaceGetAllocSize(ptr.as_ptr()),
            )
        };
        let owned = OwnedIoSurface {
            ptr,
            width: rmsg.msg.width,
            height: rmsg.msg.height,
            alloc_bytes,
        };
        let min_bytes = frame_byte_size(rmsg.msg.width, rmsg.msg.height).unwrap_or(u64::MAX);
        if fmt != BGRA_PIXEL_FORMAT
            || w != rmsg.msg.width as usize
            || h != rmsg.msg.height as usize
            || (alloc_bytes as u64) < min_bytes
            || (alloc_bytes as u64) > max_pool_bytes
        {
            drop(owned);
            continue;
        }

        let (inserted, rejected, replaced) = {
            let mut guard = table.lock().unwrap_or_else(|e| e.into_inner());
            let slot_idx = rmsg.msg.slot_id as usize;
            let other_alloc_bytes: u64 = guard
                .slots
                .iter()
                .enumerate()
                .filter(|&(idx, _)| idx != slot_idx)
                .filter_map(|(_, e)| e.current.as_ref().map(|(_, s)| s.alloc_bytes as u64))
                .fold(0u64, u64::saturating_add);
            let within_pool = other_alloc_bytes.saturating_add(alloc_bytes as u64) <= max_pool_bytes;
            if within_pool
                && let Some(entry) = guard.slots.get_mut(slot_idx)
                && rmsg.msg.generation > entry.retired_gen
                && entry.current.as_ref().is_none_or(|(g, _)| rmsg.msg.generation > *g)
            {
                let prev = entry.current.replace((rmsg.msg.generation, Arc::new(owned)));
                (true, None, prev)
            } else {
                (false, Some(owned), None)
            }
        };
        drop(rejected);
        drop(replaced);
        if inserted {
            crate::registry::redraw();
        }
    }
}

fn constant_time_eq_16(a: &[u8; 16], b: &[u8; 16]) -> bool {
    let mut diff = 0u8;
    for i in 0..16 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}
