//! Zero-copy cross-process `IOSurface` pipe over macOS Mach ports (`IOSurfaceCreateMachPort` /
//! `IOSurfaceLookupFromMachPort`).

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};

use crate::frame::TabSurface;
use crate::machine::{EngineProbe, SharedEngine};
use crate::protocol::HostMsg;
use rune::native_surface::ColorInfo;

pub type MachPort = u32;
type KernReturn = i32;

const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSG_TYPE_PORT_SEND: u8 = 17;
const MACH_MSG_TYPE_MAKE_SEND: u32 = 20;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_PORT_NULL: MachPort = 0;
const MACH_PORT_DEAD: MachPort = u32::MAX;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
const MACH_RCV_MSG: i32 = 0x0000_0002;
const MACH_RCV_TIMEOUT: i32 = 0x0000_0100;
const TASK_BOOTSTRAP_PORT: i32 = 4;
/// Mach message ID (`'CEF3'`) matching `opencode-browser-engine`'s `mach_tx::FRAME_MSG_ID`.
const FRAME_MSG_ID: i32 = 0x4345_4633;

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
    pool: u64,
}

const _: () = assert!(std::mem::size_of::<FrameSendMsg>() == 72);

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

/// RAII guard for a single owned `IOSurfaceRef` returned by `IOSurfaceLookupFromMachPort`.
struct OwnedIoSurface(*mut c_void);

impl Drop for OwnedIoSurface {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `OwnedIoSurface` owns one CoreFoundation retain on `self.0` returned by
            // `IOSurfaceLookupFromMachPort` and releases it exactly once.
            unsafe { CFRelease(self.0.cast_const()) };
            self.0 = std::ptr::null_mut();
        }
    }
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

/// Weak, generation-checked sender that releases one pooled `IOSurface` frame slot back to the
/// exact engine connection that emitted it without keeping `SharedEngine` or its outbox alive
/// after [`MachReceiver`] drops.
struct AckTarget {
    shared: Weak<Mutex<SharedEngine>>,
    generation: u64,
}

impl AckTarget {
    fn release(&self, tab_id: u64, pool: u64, frame_id: u64) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.generation == self.generation
            && let Some(tx) = guard.outbox()
        {
            tx.send(HostMsg::FrameRead { tab_id, pool, frame_id, accepted: false }).ok();
        }
    }
}

/// Ensures every received pooled frame (`pool != 0`) sends a release notification once — either
/// via `PixelBuffer::on_release` after disarming, or immediately on drop if rejected early.
struct PoolReleaseGuard {
    target: Option<AckTarget>,
    tab_id: u64,
    pool: u64,
    frame_id: u64,
}

impl PoolReleaseGuard {
    fn new(target: Option<AckTarget>, tab_id: u64, pool: u64, frame_id: u64) -> Self {
        Self { target, tab_id, pool, frame_id }
    }

    fn disarm(&mut self) -> Option<AckTarget> {
        self.target.take()
    }
}

impl Drop for PoolReleaseGuard {
    fn drop(&mut self) {
        if let Some(target) = self.target.take() {
            target.release(self.tab_id, self.pool, self.frame_id);
        }
    }
}

fn sync_ack_epoch(
    shared: &Arc<Mutex<SharedEngine>>,
    probe: &EngineProbe,
    last_status_seq: &mut u64,
    last_generation: &mut u64,
    acked_tabs: &mut HashMap<u64, u64>,
) {
    if probe.status_seq() != *last_status_seq {
        acked_tabs.clear();
        let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        *last_generation = guard.generation;
        *last_status_seq = guard.status_seq();
    }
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
    pub fn start(
        surfaces: Arc<Mutex<HashMap<u64, TabSurface>>>,
        unique_tag: u64,
    ) -> Result<Self, String> {
        Self::start_with_ack(surfaces, None, unique_tag)
    }

    // Allocates a Mach receive port and receives IOSurface frames via FFI, confirming host
    // receipt/import back to the engine via `HostMsg::FrameRead` when `ack_link` is present.
    #[allow(unsafe_code)]
    pub(crate) fn start_with_ack(
        surfaces: Arc<Mutex<HashMap<u64, TabSurface>>>,
        ack_link: Option<(Arc<Mutex<SharedEngine>>, EngineProbe)>,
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
                let mut last_status_seq = u64::MAX;
                let mut last_generation = 0u64;
                let mut acked_tabs: HashMap<u64, u64> = HashMap::new();
                while !stop_flag.load(Ordering::Relaxed) {
                    let mut rmsg = FrameRecvMsg::default();
                    let rmsg_ptr = std::ptr::from_mut(&mut rmsg).cast::<MachMsgHeader>();
                    // SAFETY: `FrameRecvMsg` is `#[repr(C)]` starting with `msg.header` and
                    // consists only of integer/byte fields, so `rmsg_ptr` (derived from the full
                    // `FrameRecvMsg` allocation) points to a writable `size_of::<FrameRecvMsg>()`-
                    // byte buffer; `raw_recv_port` stays live until `MachReceiver::drop` joins
                    // this thread before `_recv_port` drops.
                    let kr = unsafe {
                        mach_msg(
                            rmsg_ptr,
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
                        && rmsg.msg.header.msgh_id == FRAME_MSG_ID
                        && rmsg.msg.header.msgh_size >= std::mem::size_of::<FrameSendMsg>() as u32
                        && rmsg.msg.body.msgh_descriptor_count == 1
                        && rmsg.msg.port_desc.type_ == MACH_MSG_PORT_DESCRIPTOR
                        && rmsg.msg.port_desc.disposition == MACH_MSG_TYPE_PORT_SEND
                        && is_valid_port(rmsg.msg.port_desc.name);
                    if !is_frame {
                        let destroy_ptr = std::ptr::from_mut(&mut rmsg).cast::<MachMsgHeader>();
                        // SAFETY: `mach_msg` returned `KERN_SUCCESS`, so `destroy_ptr` (derived from
                        // the full `FrameRecvMsg` allocation) starts a complete kernel-delivered Mach
                        // message inside `rmsg`; `mach_msg_destroy` releases any port rights or OOL
                        // descriptors in the rejected message.
                        unsafe {
                            mach_msg_destroy(destroy_ptr);
                        }
                        continue;
                    }
                    let tab_id = rmsg.msg.tab_id;
                    let frame_id = rmsg.msg.frame_id;
                    let pool = rmsg.msg.pool;
                    let release_target = if pool != 0
                        && let Some((shared, probe)) = &ack_link
                    {
                        sync_ack_epoch(shared, probe, &mut last_status_seq, &mut last_generation, &mut acked_tabs);
                        Some(AckTarget {
                            shared: Arc::downgrade(shared),
                            generation: last_generation,
                        })
                    } else {
                        None
                    };
                    let mut pool_release = PoolReleaseGuard::new(release_target, tab_id, pool, frame_id);
                    let Some(port) = OwnedSendPort::new(rmsg.msg.port_desc.name) else {
                        continue;
                    };
                    let surface = surfaces
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get(&tab_id)
                        .cloned();
                    let Some(surface) = surface.filter(|s| s.allows_gpu_frame()) else {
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
                    let owned_surface = OwnedIoSurface(io_surface);
                    // SAFETY: `owned_surface.0` is a non-null owned `IOSurfaceRef` returned by
                    // `IOSurfaceLookupFromMachPort` above and kept alive by `owned_surface`.
                    let pb_res = unsafe {
                        rune::native_surface::macos::PixelBuffer::from_iosurface(
                            owned_surface.0,
                            ColorInfo::default(),
                        )
                    };
                    if let Ok(pb) = pb_res {
                        let pb = match pool_release.disarm() {
                            Some(target) => pb.on_release(move || target.release(tab_id, pool, frame_id)),
                            None => pb,
                        };
                        let pushed = surface
                            .push_gpu_frame(|ns| ns.push(pb, frame_id))
                            .unwrap_or(false);
                        if pushed && surface.luma().is_enabled() {
                            // SAFETY: `owned_surface.0` is a live, non-null owned `IOSurfaceRef`
                            // retained by `owned_surface` until dropped right below.
                            if unsafe { surface.luma().sample_iosurface(owned_surface.0) } {
                                surface.wake_if_set();
                            }
                        }
                        drop(owned_surface);
                        if pushed
                            && let Some((shared, probe)) = &ack_link
                        {
                            sync_ack_epoch(shared, probe, &mut last_status_seq, &mut last_generation, &mut acked_tabs);
                            let needs_ack = acked_tabs
                                .get(&tab_id)
                                .is_none_or(|&prev| frame_id <= prev);
                            if needs_ack {
                                let sent = shared
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .outbox()
                                    .is_some_and(|tx| {
                                        tx.send(HostMsg::FrameRead {
                                            tab_id,
                                            pool: 0,
                                            frame_id,
                                            accepted: true,
                                        })
                                        .is_ok()
                                    });
                                if sent {
                                    if acked_tabs.len() >= 512 {
                                        acked_tabs.clear();
                                    }
                                    acked_tabs.insert(tab_id, frame_id);
                                }
                            } else if let Some(prev) = acked_tabs.get_mut(&tab_id) {
                                *prev = frame_id;
                            }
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
