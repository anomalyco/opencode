//! macOS Mach `IOSurface` frame sender with RAII send-right cleanup.

use std::ffi::{CString, c_char, c_void};

type MachPort = u32;
type KernReturn = i32;

const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSG_TYPE_COPY_SEND: u8 = 19;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_PORT_NULL: MachPort = 0;
const MACH_PORT_DEAD: MachPort = u32::MAX;
const MACH_SEND_MSG: i32 = 0x0000_0001;
const TASK_BOOTSTRAP_PORT: i32 = 4;
/// Mach message ID (`'CEF3'`) for `FrameSendMsg` carrying a `pool` identifier.
const FRAME_MSG_ID: i32 = 0x4345_4633;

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

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct FrameSendMsg {
    header: MachMsgHeader,
    body: MachMsgBody,
    port_desc: MachMsgPortDescriptor,
    tab_id: u64,
    frame_id: u64,
    width: u32,
    height: u32,
    /// Non-zero when the surface belongs to a reusable per-tab popup ring pool whose slot
    /// is released via `HostMsg::FrameRead { tab_id, pool, frame_id, accepted: false }`.
    pool: u64,
}

const _: () = assert!(std::mem::size_of::<FrameSendMsg>() == 72);

#[inline]
fn is_valid_port(port: MachPort) -> bool {
    port != MACH_PORT_NULL && port != MACH_PORT_DEAD
}

/// RAII guard for a single owned Mach `MACH_PORT_RIGHT_SEND` right.
struct OwnedSendPort(MachPort);

impl OwnedSendPort {
    fn new(port: MachPort) -> Option<Self> {
        is_valid_port(port).then_some(Self(port))
    }

    fn raw(&self) -> MachPort {
        self.0
    }
}

impl Drop for OwnedSendPort {
    fn drop(&mut self) {
        if is_valid_port(self.0) {
            // SAFETY: `OwnedSendPort` owns one `MACH_PORT_RIGHT_SEND` reference on `self.0`
            // (guarded against `MACH_PORT_NULL` and `MACH_PORT_DEAD`) and deallocates it once.
            unsafe {
                let _ = mach_port_deallocate(mach_task_self(), self.0);
            }
            self.0 = MACH_PORT_NULL;
        }
    }
}

pub fn lookup(name: &str) -> u32 {
    let Ok(c_name) = CString::new(name) else { return MACH_PORT_NULL };
    let mut bp: MachPort = MACH_PORT_NULL;
    // SAFETY: `mach_task_self()` returns this task's port and `&mut bp` is a valid writable
    // `MachPort`.
    if unsafe { task_get_special_port(mach_task_self(), TASK_BOOTSTRAP_PORT, &mut bp) } != 0 {
        return MACH_PORT_NULL;
    }
    let Some(bp) = OwnedSendPort::new(bp) else {
        return MACH_PORT_NULL;
    };
    let mut port: MachPort = MACH_PORT_NULL;
    // SAFETY: `bp.raw()` is this task's live bootstrap port send right, `c_name` is a live
    // NUL-terminated C string, and `&mut port` is a valid writable `MachPort`.
    let kr = unsafe { bootstrap_look_up(bp.raw(), c_name.as_ptr(), &mut port) };
    drop(bp);
    if kr == 0 && is_valid_port(port) {
        port
    } else {
        MACH_PORT_NULL
    }
}

pub unsafe fn send_surface(
    remote_port: u32,
    tab_id: u64,
    frame_id: u64,
    width: u32,
    height: u32,
    raw: *const c_void,
) -> bool {
    // SAFETY: caller upholds `send_pooled_surface`'s `raw` validity contract.
    unsafe { send_pooled_surface(remote_port, tab_id, 0, frame_id, (width, height), raw) }
}

pub unsafe fn send_pooled_surface(
    remote_port: u32,
    tab_id: u64,
    pool: u64,
    frame_id: u64,
    size: (u32, u32),
    raw: *const c_void,
) -> bool {
    if !is_valid_port(remote_port) || raw.is_null() {
        return false;
    }
    // SAFETY: the caller guarantees `raw` is a valid `IOSurfaceRef`, checked non-null above.
    let raw_surface_port = unsafe { IOSurfaceCreateMachPort(raw) };
    let Some(surface_port) = OwnedSendPort::new(raw_surface_port) else {
        return false;
    };
    let mut msg = FrameSendMsg {
        header: MachMsgHeader {
            msgh_bits: MACH_MSGH_BITS_COMPLEX | u32::from(MACH_MSG_TYPE_COPY_SEND),
            msgh_size: std::mem::size_of::<FrameSendMsg>() as u32,
            msgh_remote_port: remote_port,
            msgh_local_port: MACH_PORT_NULL,
            msgh_voucher_port: MACH_PORT_NULL,
            msgh_id: FRAME_MSG_ID,
        },
        body: MachMsgBody { msgh_descriptor_count: 1 },
        port_desc: MachMsgPortDescriptor {
            name: surface_port.raw(),
            pad1: 0,
            pad2: 0,
            disposition: MACH_MSG_TYPE_COPY_SEND,
            type_: MACH_MSG_PORT_DESCRIPTOR,
        },
        tab_id,
        frame_id,
        width: size.0,
        height: size.1,
        pool,
    };
    let send_size = msg.header.msgh_size;
    let msg_ptr = std::ptr::from_mut(&mut msg).cast::<MachMsgHeader>();
    // SAFETY: `FrameSendMsg` is `#[repr(C)]` starting with `header`, `msg_ptr` is derived from
    // the complete `FrameSendMsg` allocation, `send_size` matches its exact size, and
    // `surface_port` is a valid Mach send right copied by the kernel.
    let kr = unsafe {
        mach_msg(
            msg_ptr,
            MACH_SEND_MSG,
            send_size,
            0,
            MACH_PORT_NULL,
            0,
            MACH_PORT_NULL,
        )
    };
    if kr != 0 {
        // SAFETY: `msg_ptr` is derived from the live `FrameSendMsg` whose pseudo-receive send
        // failed. `mach_msg_destroy` releases any rights `mach_msg` left attached to `msg` without
        // double-deallocating rights already consumed.
        unsafe {
            mach_msg_destroy(msg_ptr);
        }
    }
    // `surface_port` drops here and deallocates this task's single send right once; because
    // `port_desc` used `MACH_MSG_TYPE_COPY_SEND`, `mach_msg` never consumed it.
    drop(surface_port);
    kr == 0
}
