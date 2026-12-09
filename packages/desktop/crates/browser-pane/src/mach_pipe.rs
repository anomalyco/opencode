//! Zero-copy cross-process `IOSurface` pipe over macOS Mach ports (`IOSurfaceCreateMachPort` /
//! `IOSurfaceLookupFromMachPort`).

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use crate::frame::TabSurface;
use rune::native_surface::ColorInfo;

pub type MachPort = u32;
type KernReturn = i32;

const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSG_TYPE_PORT_SEND: u8 = 17;
const MACH_MSG_TYPE_COPY_SEND: u8 = 19;
const MACH_MSG_TYPE_MAKE_SEND: u32 = 20;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_PORT_NULL: MachPort = 0;
const MACH_PORT_DEAD: MachPort = u32::MAX;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
const MACH_SEND_MSG: i32 = 0x0000_0001;
const MACH_RCV_MSG: i32 = 0x0000_0002;
const MACH_RCV_TIMEOUT: i32 = 0x0000_0100;
const TASK_BOOTSTRAP_PORT: i32 = 4;

// Mach IPC C FFI bindings.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn mach_task_self() -> MachPort;
    fn task_get_special_port(task: MachPort, which: i32, port: *mut MachPort) -> KernReturn;
    fn mach_port_allocate(task: MachPort, right: u32, name: *mut MachPort) -> KernReturn;
    fn mach_port_insert_right(
        task: MachPort,
        name: MachPort,
        poly: MachPort,
        poly_poly: u32,
    ) -> KernReturn;
    fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
    fn mach_port_mod_refs(task: MachPort, name: MachPort, right: u32, delta: i32) -> KernReturn;
    fn bootstrap_register2(
        bp: MachPort,
        service_name: *const c_char,
        sp: MachPort,
        flags: u64,
    ) -> KernReturn;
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

// IOSurface framework C FFI bindings.
#[allow(unsafe_code)]
#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreateMachPort(buffer: *const c_void) -> MachPort;
    fn IOSurfaceLookupFromMachPort(port: MachPort) -> *mut c_void;
}

// CoreFoundation C FFI bindings.
#[allow(unsafe_code)]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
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
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct FrameRecvMsg {
    msg: FrameSendMsg,
    trailer_a: [u8; 32],
    trailer_b: [u8; 32],
}

#[inline]
fn is_valid_port(port: MachPort) -> bool {
    port != MACH_PORT_NULL && port != MACH_PORT_DEAD
}

/// RAII guard for a single owned Mach `MACH_PORT_RIGHT_SEND` right.
struct OwnedSendPort(MachPort);

impl OwnedSendPort {
    /// Wraps a newly acquired Mach send right if it is neither `MACH_PORT_NULL` nor `MACH_PORT_DEAD`.
    fn new(port: MachPort) -> Option<Self> {
        is_valid_port(port).then_some(Self(port))
    }

    fn raw(&self) -> MachPort {
        self.0
    }
}

impl Drop for OwnedSendPort {
    // Releases an owned Mach send right via FFI.
    #[allow(unsafe_code)]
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

/// RAII guard for an owned Mach `MACH_PORT_RIGHT_RECEIVE` right and an optional paired
/// `MACH_PORT_RIGHT_SEND` right inserted on the same port name.
struct OwnedRecvPort {
    port: MachPort,
    has_send_right: bool,
}

impl OwnedRecvPort {
    // Allocates a Mach receive port via FFI.
    #[allow(unsafe_code)]
    fn allocate() -> Result<Self, String> {
        let mut port: MachPort = MACH_PORT_NULL;
        // SAFETY: `mach_task_self()` returns this task's port and `&mut port` is a valid writable
        // `MachPort`.
        let kr = unsafe { mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &mut port) };
        if kr != 0 {
            return Err(format!("mach_port_allocate failed: {kr}"));
        }
        if !is_valid_port(port) {
            return Err(format!("mach_port_allocate returned invalid port: {port}"));
        }
        Ok(Self { port, has_send_right: false })
    }

    // Inserts a send right on this receive port via FFI.
    #[allow(unsafe_code)]
    fn insert_send_right(&mut self) -> Result<(), String> {
        debug_assert!(!self.has_send_right);
        // SAFETY: `self.port` is a valid `MACH_PORT_RIGHT_RECEIVE` owned by this task, so
        // `MACH_MSG_TYPE_MAKE_SEND` inserts one `MACH_PORT_RIGHT_SEND` on the same port name.
        let kr = unsafe {
            mach_port_insert_right(
                mach_task_self(),
                self.port,
                self.port,
                MACH_MSG_TYPE_MAKE_SEND,
            )
        };
        if kr != 0 {
            return Err(format!("mach_port_insert_right failed: {kr}"));
        }
        self.has_send_right = true;
        Ok(())
    }

    fn raw(&self) -> MachPort {
        self.port
    }
}

impl Drop for OwnedRecvPort {
    // Releases owned Mach send/receive port rights via FFI.
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if is_valid_port(self.port) {
            // SAFETY: `self.port` is a valid Mach port owned by this guard (guarded against
            // `MACH_PORT_NULL` and `MACH_PORT_DEAD`). Releasing the optional
            // `MACH_PORT_RIGHT_SEND` before decrementing `MACH_PORT_RIGHT_RECEIVE` matches the
            // exact rights acquired in `allocate` and `insert_send_right` without leaving a
            // transient dead-name right.
            unsafe {
                let task = mach_task_self();
                if self.has_send_right {
                    let _ = mach_port_deallocate(task, self.port);
                }
                let _ = mach_port_mod_refs(task, self.port, MACH_PORT_RIGHT_RECEIVE, -1);
            }
            self.port = MACH_PORT_NULL;
            self.has_send_right = false;
        }
    }
}

// Calls Mach task_get_special_port FFI.
#[allow(unsafe_code)]
fn bootstrap_port() -> Result<OwnedSendPort, String> {
    let mut bp: MachPort = MACH_PORT_NULL;
    // SAFETY: `mach_task_self()` returns this task's port and `&mut bp` is a valid writable `MachPort`.
    let kr = unsafe { task_get_special_port(mach_task_self(), TASK_BOOTSTRAP_PORT, &mut bp) };
    if kr != 0 {
        return Err(format!("task_get_special_port failed: {kr}"));
    }
    OwnedSendPort::new(bp).ok_or_else(|| format!("task_get_special_port returned invalid port: {bp}"))
}

pub struct MachReceiver {
    pub service_name: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    // Dropped only after `MachReceiver::drop` joins `handle`, so the worker thread never observes
    // a destroyed receive port.
    _recv_port: OwnedRecvPort,
}

impl MachReceiver {
    // Allocates a Mach receive port and receives IOSurface frames via FFI.
    #[allow(unsafe_code)]
    pub fn start(
        surfaces: Arc<Mutex<HashMap<u64, TabSurface>>>,
        unique_tag: u64,
    ) -> Result<Self, String> {
        let service_name = format!(
            "co.anomaly.opencode.browser.{}.{}",
            std::process::id(),
            unique_tag
        );
        let c_name = CString::new(service_name.as_str()).map_err(|e| e.to_string())?;
        let bp = bootstrap_port()?;
        let mut recv_port = OwnedRecvPort::allocate()?;
        recv_port.insert_send_right()?;
        // SAFETY: `bp.raw()` is this task's live bootstrap port send right, `c_name` is a live
        // NUL-terminated C string, and `recv_port.raw()` holds a live send right on this task's
        // receive port.
        let kr = unsafe { bootstrap_register2(bp.raw(), c_name.as_ptr(), recv_port.raw(), 0) };
        if kr != 0 {
            return Err(format!("bootstrap_register2({service_name}) failed: {kr}"));
        }
        drop(bp);

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let raw_recv_port = recv_port.raw();

        let handle = thread::Builder::new()
            .name("rune-browser-mach".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    let mut rmsg = FrameRecvMsg::default();
                    // SAFETY: `FrameRecvMsg` is `#[repr(C)]` starting with `msg.header` and
                    // consists only of integer/byte fields, so `&mut rmsg.msg.header` points to a
                    // writable `size_of::<FrameRecvMsg>()`-byte buffer; `raw_recv_port` stays live
                    // until `MachReceiver::drop` joins this thread before `_recv_port` drops.
                    let kr = unsafe {
                        mach_msg(
                            &mut rmsg.msg.header,
                            MACH_RCV_MSG | MACH_RCV_TIMEOUT,
                            0,
                            std::mem::size_of::<FrameRecvMsg>() as u32,
                            raw_recv_port,
                            100,
                            MACH_PORT_NULL,
                        )
                    };
                    if kr != 0 {
                        continue;
                    }
                    let is_frame = (rmsg.msg.header.msgh_bits & MACH_MSGH_BITS_COMPLEX) != 0
                        && rmsg.msg.header.msgh_size >= std::mem::size_of::<FrameSendMsg>() as u32
                        && rmsg.msg.body.msgh_descriptor_count == 1
                        && rmsg.msg.port_desc.type_ == MACH_MSG_PORT_DESCRIPTOR
                        && rmsg.msg.port_desc.disposition == MACH_MSG_TYPE_PORT_SEND
                        && is_valid_port(rmsg.msg.port_desc.name);
                    if !is_frame {
                        // SAFETY: `mach_msg` returned `KERN_SUCCESS`, so `rmsg.msg.header` starts a
                        // complete kernel-delivered Mach message inside `rmsg`; `mach_msg_destroy`
                        // releases any port rights or OOL descriptors in the rejected message.
                        unsafe {
                            mach_msg_destroy(&mut rmsg.msg.header);
                        }
                        continue;
                    }
                    let Some(port) = OwnedSendPort::new(rmsg.msg.port_desc.name) else {
                        continue;
                    };
                    // SAFETY: the received message was verified above to be complex with one port
                    // descriptor carrying a `MACH_MSG_TYPE_PORT_SEND` right, and `port` is neither
                    // `MACH_PORT_NULL` nor `MACH_PORT_DEAD`; `IOSurfaceLookupFromMachPort` accepts
                    // any valid Mach send right and returns an owned `IOSurfaceRef` or null.
                    let io_surface = unsafe { IOSurfaceLookupFromMachPort(port.raw()) };
                    drop(port);
                    if io_surface.is_null() {
                        continue;
                    }
                    // SAFETY: `io_surface` is a non-null owned `IOSurfaceRef` returned by
                    // `IOSurfaceLookupFromMachPort` above.
                    let pb_res = unsafe {
                        rune::native_surface::macos::PixelBuffer::from_iosurface(
                            io_surface,
                            ColorInfo::default(),
                        )
                    };
                    // SAFETY: `io_surface` is a non-null owned `IOSurfaceRef` returned by
                    // `IOSurfaceLookupFromMachPort`, and `from_iosurface` retained its own reference.
                    unsafe {
                        CFRelease(io_surface);
                    }
                    if let Ok(pb) = pb_res {
                        let surface = surfaces
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .get(&rmsg.msg.tab_id)
                            .cloned();
                        if let Some(surface) = surface {
                            surface.push(pb, rmsg.msg.frame_id).ok();
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self { service_name, stop, handle: Some(handle), _recv_port: recv_port })
    }
}

impl Drop for MachReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            h.join().ok();
        }
    }
}

/// Looks up a registered `MachReceiver` service name in the user's bootstrap namespace.
#[allow(unsafe_code)] // Calls Mach bootstrap_look_up FFI.
pub fn lookup_service(service_name: &str) -> Result<MachPort, String> {
    let c_name = CString::new(service_name).map_err(|e| e.to_string())?;
    let bp = bootstrap_port()?;
    let mut port: MachPort = MACH_PORT_NULL;
    // SAFETY: `bp.raw()` is this task's live bootstrap port send right, `c_name` is a live
    // NUL-terminated C string, and `&mut port` is a valid writable `MachPort`.
    let kr = unsafe { bootstrap_look_up(bp.raw(), c_name.as_ptr(), &mut port) };
    drop(bp);
    if kr == 0 && is_valid_port(port) {
        Ok(port)
    } else {
        Err(format!("bootstrap_look_up({service_name}) failed: {kr}"))
    }
}

/// Sends an `IOSurfaceRef` to a `MachReceiver` port without copying pixels.
///
/// # Safety
/// `io_surface` must be a valid `IOSurfaceRef`.
#[allow(unsafe_code)] // Creates and sends a Mach IOSurface port right via FFI.
pub unsafe fn send_iosurface_frame(
    remote_port: MachPort,
    tab_id: u64,
    frame_id: u64,
    width: u32,
    height: u32,
    io_surface: *const c_void,
) -> bool {
    if !is_valid_port(remote_port) || io_surface.is_null() {
        return false;
    }
    // SAFETY: the caller guarantees `io_surface` is a valid `IOSurfaceRef`, checked non-null above.
    let raw_surface_port = unsafe { IOSurfaceCreateMachPort(io_surface) };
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
            msgh_id: 0x4345_4632,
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
        width,
        height,
    };
    // SAFETY: `FrameSendMsg` is `#[repr(C)]` starting with `header`, `msgh_size` equals its byte
    // size, and `surface_port` is a valid send right created above; `MACH_MSG_TYPE_COPY_SEND`
    // leaves this task's own send right intact regardless of whether or where `mach_msg` fails.
    let kr = unsafe {
        mach_msg(
            &mut msg.header,
            MACH_SEND_MSG,
            msg.header.msgh_size,
            0,
            MACH_PORT_NULL,
            0,
            MACH_PORT_NULL,
        )
    };
    if kr != 0 {
        // SAFETY: if `mach_msg` failed during `ipc_kmsg_send` and pseudo-received the message back
        // into `msg`, `mach_msg_destroy` releases the extra copied-out send rights; if `mach_msg`
        // failed earlier, `msg` still carries `MACH_MSG_TYPE_COPY_SEND`, which `mach_msg_destroy`
        // leaves untouched.
        unsafe {
            mach_msg_destroy(&mut msg.header);
        }
    }
    // `surface_port` drops here and deallocates this task's single send right once; because
    // `port_desc` used `MACH_MSG_TYPE_COPY_SEND`, `mach_msg` never consumed it.
    drop(surface_port);
    kr == 0
}
