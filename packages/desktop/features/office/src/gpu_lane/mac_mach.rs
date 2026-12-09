//! Isolated macOS Mach-port `IOSurface` receiver for `opencode-feature-office`.
//!
//! Reuses the exact Mach-port security boundary as `crates/browser-pane/src/mach_pipe.rs`
//! (`IOSurfaceCreateMachPort` / `IOSurfaceLookupFromMachPort` over a per-user launchd bootstrap
//! service via `bootstrap_register2`), hardened with:
//! - Kernel-stamped `MACH_RCV_TRAILER_AUDIT` sender PID verification against the spawned
//!   `opencode-office-engine` child PID as the primary authorization gate (fails closed if missing
//!   or `0`).
//! - Session-scoped 128-bit CSPRNG bootstrap service name
//!   (`co.anomaly.opencode.office.<nonce>.e<epoch>`) plus an inline constant-time 128-bit nonce
//!   match inside each 88-byte `SlotSendMsg` as an epoch/session binding sanity check (not an
//!   independent secret beyond the service name).
//! - Pixel format (`kCVPixelFormatType_32BGRA`), exact dimension, and byte-budget validation on
//!   every received `IOSurfaceRef`.
//! - RAII guards for every Mach send right, Mach receive right, and `IOSurfaceRef` (`CFRelease`).
//! - Blocking `mach_msg` woken explicitly via `WAKE_MSG_ID` on `Drop` (zero periodic idle wakeups).
//! - Fixed-size `[SlotEntry; MAX_GPU_POOL_SLOTS]` table with per-slot `retired_gen` watermarks so
//!   late Mach rights for retired generations are released immediately.

use std::ffi::{CString, c_char, c_void};
use std::mem::{offset_of, size_of};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use office_protocol::MAX_GPU_POOL_SLOTS;
use office_protocol::gpu::{
    MACOS_MACH_MSG_ID, frame_byte_size, is_valid_dimensions, mach_service_name,
    parse_session_nonce_bytes,
};
use rune::native_surface::ColorInfo;
use rune::native_surface::macos::PixelBuffer;

type MachPort = u32;
type KernReturn = i32;

const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSG_TYPE_PORT_SEND: u8 = 17;
const MACH_MSG_TYPE_COPY_SEND: u8 = 19;
const MACH_MSG_TYPE_MAKE_SEND: u32 = 20;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_PORT_DEAD: MachPort = u32::MAX;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
const MACH_SEND_MSG: i32 = 0x0000_0001;
const MACH_SEND_TIMEOUT: i32 = 0x0000_0010;
const MACH_SEND_TIMED_OUT: KernReturn = 0x1000_0004;
const MACH_RCV_MSG: i32 = 0x0000_0002;
/// `MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT)` (`3 << 24`) with `MACH_MSG_TRAILER_FORMAT_0`.
const MACH_RCV_TRAILER_AUDIT_OPT: i32 = 3 << 24;
const MACH_MSG_TRAILER_FORMAT_0: u32 = 0;
const MACH_RCV_TIMED_OUT: KernReturn = 0x1000_4003;
const MACH_RCV_TOO_LARGE: KernReturn = 0x1000_4004;
const MACH_RCV_INTERRUPTED: KernReturn = 0x1000_4005;
const TASK_BOOTSTRAP_PORT: i32 = 4;
/// Simple non-complex wake message sent by `MachReceiver::drop` to unblock `mach_msg`.
const WAKE_MSG_ID: i32 = 0x4F46_574B;
/// CoreVideo `kCVPixelFormatType_32BGRA` (`'BGRA'`).
const BGRA_PIXEL_FORMAT: u32 = 0x4247_5241;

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

#[allow(unsafe_code)]
#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLookupFromMachPort(port: MachPort) -> *mut c_void;
    fn IOSurfaceGetWidth(buffer: *const c_void) -> usize;
    fn IOSurfaceGetHeight(buffer: *const c_void) -> usize;
    fn IOSurfaceGetPixelFormat(buffer: *const c_void) -> u32;
    fn IOSurfaceGetAllocSize(buffer: *const c_void) -> usize;
}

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

/// Wire layout matching `apps/office-engine/src/d3d_lane/iosurface.rs` (88 bytes, zero padding).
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

const _: () = assert!(size_of::<MachMsgHeader>() == 24);
const _: () = assert!(size_of::<MachMsgBody>() == 4);
const _: () = assert!(size_of::<MachMsgPortDescriptor>() == 12);
const _: () = assert!(size_of::<SlotSendMsg>() == 88);
const _: () = assert!(size_of::<MachMsgAuditTrailer>() == 52);
const _: () = assert!(offset_of!(SlotRecvMsg, trailer) == 88);

/// RAII owner for one Mach send right.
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

/// RAII owner for a Mach receive right plus its optional matching send right.
struct OwnedMachReceivePort {
    port: MachPort,
    has_send_right: bool,
}

impl OwnedMachReceivePort {
    fn raw(&self) -> MachPort {
        self.port
    }
}

impl Drop for OwnedMachReceivePort {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: callers join the receiver thread before dropping this port, so no thread uses
        // `self.port`; releases only the send right (if inserted) and the receive right created in
        // `MachReceiver::start`.
        unsafe {
            let task = mach_task_self();
            if self.has_send_right {
                let _ = mach_port_deallocate(task, self.port);
            }
            let _ = mach_port_mod_refs(task, self.port, MACH_PORT_RIGHT_RECEIVE, -1);
        }
    }
}

/// Owned, validated `kCVPixelFormatType_32BGRA` `IOSurfaceRef` received via Mach IPC.
pub(crate) struct OwnedIoSurface {
    ptr: NonNull<c_void>,
    width: u32,
    height: u32,
    alloc_bytes: usize,
}

// SAFETY: `IOSurfaceRef` CoreFoundation retain/release (`CFRetain`/`CFRelease`) is atomic and
// thread-safe per Apple documentation; pixels are only read by Metal while leased and immutable.
#[allow(unsafe_code)]
unsafe impl Send for OwnedIoSurface {}

// SAFETY: `OwnedIoSurface` performs no interior mutation through shared references.
#[allow(unsafe_code)]
unsafe impl Sync for OwnedIoSurface {}

impl OwnedIoSurface {
    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }
}

impl Drop for OwnedIoSurface {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is a non-null owned `IOSurfaceRef` returned by
        // `IOSurfaceLookupFromMachPort` and released exactly once here.
        unsafe {
            CFRelease(self.ptr.as_ptr());
        }
    }
}

/// Wraps a leased, producer-completed `OwnedIoSurface` in a fresh Rune `PixelBuffer` with a
/// one-shot `on_release` callback that fires after every host handle, `CVMetalTexture`, and Metal
/// GPU command buffer reading the surface finishes.
#[allow(unsafe_code)]
pub(crate) fn wrap_iosurface_for_frame(
    surface: &OwnedIoSurface,
    on_release: impl FnOnce() + Send + 'static,
) -> Result<PixelBuffer, String> {
    // SAFETY: `surface.ptr` is a live validated `kCVPixelFormatType_32BGRA` `IOSurfaceRef`. The
    // producer waits for its Metal swizzle pass to complete before sending `PageGpu`/`FrameGpu`
    // and keeps the slot in `LeasedToHost` (immutable) until `on_release` returns the credit.
    // `PixelBuffer::from_iosurface` retains its own CoreVideo reference to the `IOSurface`.
    let pb = unsafe { PixelBuffer::from_iosurface(surface.ptr.as_ptr(), ColorInfo::default()) }?;
    Ok(pb.on_release(on_release))
}

/// Result of checking the active `MachReceiver` table for a slot's `IOSurface`.
pub(crate) enum SlotLookup {
    Ready(Arc<OwnedIoSurface>),
    Pending,
    Failed(String),
    Missing,
}

struct SlotEntry {
    current: Option<(u64, Arc<OwnedIoSurface>)>,
    retired_gen: u64,
}

impl SlotEntry {
    const fn empty() -> Self {
        Self { current: None, retired_gen: 0 }
    }
}

struct SlotTable {
    slots: [SlotEntry; MAX_GPU_POOL_SLOTS as usize],
    failed: Option<String>,
}

impl SlotTable {
    fn new() -> Self {
        Self {
            slots: [const { SlotEntry::empty() }; MAX_GPU_POOL_SLOTS as usize],
            failed: None,
        }
    }
}

struct MachReceiver {
    epoch: u64,
    stop: Arc<AtomicBool>,
    table: Arc<Mutex<SlotTable>>,
    handle: Option<JoinHandle<()>>,
    recv: OwnedMachReceivePort,
}

impl MachReceiver {
    #[allow(unsafe_code)]
    fn start(
        nonce: &str,
        epoch: u64,
        expected_pid: u32,
        max_slots: u32,
        max_pool_bytes: u64,
    ) -> Result<Self, String> {
        if expected_pid == 0 {
            return Err("invalid office-engine child PID 0".to_owned());
        }
        let expected_nonce = parse_session_nonce_bytes(nonce)
            .ok_or_else(|| "invalid GPU lane session nonce".to_owned())?;
        let bounded_slots = max_slots.min(MAX_GPU_POOL_SLOTS);
        let service_name = mach_service_name(nonce, epoch);
        let c_name = CString::new(service_name.as_str())
            .map_err(|e| format!("invalid Mach service name: {e}"))?;

        let mut raw_bp: MachPort = 0;
        // SAFETY: `mach_task_self()` returns this task's port and `&mut raw_bp` is a writable
        // aligned `MachPort` out-pointer.
        let kr = unsafe { task_get_special_port(mach_task_self(), TASK_BOOTSTRAP_PORT, &mut raw_bp) };
        if kr != 0 {
            return Err(format!("task_get_special_port failed: {kr}"));
        }
        let bp = OwnedMachSendPort::new(raw_bp, "task_get_special_port")?;

        let mut raw_recv: MachPort = 0;
        // SAFETY: `&mut raw_recv` is a writable `MachPort` out-pointer for this task.
        let kr = unsafe { mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &mut raw_recv) };
        if kr != 0 || raw_recv == 0 || raw_recv == MACH_PORT_DEAD {
            return Err(format!("mach_port_allocate failed: {kr}"));
        }
        let mut recv = OwnedMachReceivePort { port: raw_recv, has_send_right: false };

        // SAFETY: `recv.raw()` is a live receive right owned by this task.
        let kr = unsafe {
            mach_port_insert_right(mach_task_self(), recv.raw(), recv.raw(), MACH_MSG_TYPE_MAKE_SEND)
        };
        if kr != 0 {
            return Err(format!("mach_port_insert_right failed: {kr}"));
        }
        recv.has_send_right = true;

        // SAFETY: `bp` is this task's bootstrap port send right, `c_name` is a live NUL-terminated
        // C string, and `recv.raw()` carries a live send+receive right.
        let kr = unsafe { bootstrap_register2(bp.raw(), c_name.as_ptr(), recv.raw(), 0) };
        if kr != 0 {
            return Err(format!("bootstrap_register2 failed: {kr}"));
        }

        let stop = Arc::new(AtomicBool::new(false));
        let table = Arc::new(Mutex::new(SlotTable::new()));
        let recv_port = recv.raw();
        let stop_flag = Arc::clone(&stop);
        let table_ref = Arc::clone(&table);

        let handle = thread::Builder::new()
            .name("office-mach-rx".into())
            .spawn(move || {
                recv_loop(
                    recv_port,
                    epoch,
                    expected_nonce,
                    expected_pid,
                    bounded_slots,
                    max_pool_bytes,
                    &stop_flag,
                    &table_ref,
                );
            })
            .map_err(|e| format!("could not spawn office-mach-rx thread: {e}"))?;

        Ok(Self { epoch, stop, table, handle: Some(handle), recv })
    }

    fn lookup(&self, epoch: u64, slot_id: u32, generation: u64) -> SlotLookup {
        if self.epoch != epoch {
            return SlotLookup::Missing;
        }
        let guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.slots.get(slot_id as usize) else {
            return SlotLookup::Missing;
        };
        if let Some((cur_gen, surface)) = &entry.current
            && *cur_gen == generation
        {
            return SlotLookup::Ready(Arc::clone(surface));
        }
        if generation <= entry.retired_gen {
            return SlotLookup::Missing;
        }
        if let Some(reason) = &guard.failed {
            return SlotLookup::Failed(reason.clone());
        }
        SlotLookup::Pending
    }

    fn retire_slot(&self, epoch: u64, slot_id: u32, generation: u64) {
        if self.epoch != epoch {
            return;
        }
        let dropped = {
            let mut guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = guard.slots.get_mut(slot_id as usize) else {
                return;
            };
            entry.retired_gen = entry.retired_gen.max(generation);
            if entry.current.as_ref().is_some_and(|(g, _)| *g <= generation) {
                entry.current.take()
            } else {
                None
            }
        };
        drop(dropped);
    }

    fn resident_bytes(&self) -> usize {
        let guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .slots
            .iter()
            .filter_map(|e| e.current.as_ref().map(|(_, s)| s.alloc_bytes))
            .fold(0usize, usize::saturating_add)
    }
}

impl Drop for MachReceiver {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for _ in 0..8 {
            let mut wake = MachMsgHeader {
                msgh_bits: u32::from(MACH_MSG_TYPE_COPY_SEND),
                msgh_size: size_of::<MachMsgHeader>() as u32,
                msgh_remote_port: self.recv.raw(),
                msgh_local_port: 0,
                msgh_voucher_port: 0,
                msgh_id: WAKE_MSG_ID,
            };
            // SAFETY: `wake` is initialized fresh as a plain non-complex `MachMsgHeader` sent with
            // `COPY_SEND` to `self.recv`, whose send right remains valid until `self.recv` drops
            // after join.
            let kr = unsafe {
                mach_msg(
                    &mut wake,
                    MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                    wake.msgh_size,
                    0,
                    0,
                    50,
                    0,
                )
            };
            if kr != 0 {
                // SAFETY: if `mach_msg` pseudo-received `wake` after copyin (rewriting `COPY_SEND`
                // to `PORT_SEND` with a `+1` uref on `MACH_SEND_TIMED_OUT` or similar send
                // failure), `mach_msg_destroy` releases that extra right; if it failed earlier,
                // `COPY_SEND` leaves `self.recv`'s own rights untouched.
                unsafe {
                    mach_msg_destroy(&mut wake);
                }
            }
            if kr != MACH_SEND_TIMED_OUT {
                break;
            }
            thread::yield_now();
        }
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }
}

#[allow(unsafe_code)]
#[allow(clippy::too_many_arguments)]
fn recv_loop(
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
                let mut guard = table.lock().unwrap_or_else(|e| e.into_inner());
                guard.failed = Some(format!("mach_msg receive failed: {kr}"));
                drop(guard);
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

        let port_guard = match OwnedMachSendPort::new(rmsg.msg.port_desc.name, "mach_msg port") {
            Ok(p) => p,
            Err(_) => continue,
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

static ACTIVE_RECEIVER: OnceLock<Mutex<Option<MachReceiver>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<MachReceiver>> {
    ACTIVE_RECEIVER.get_or_init(|| Mutex::new(None))
}

/// Replaces any prior epoch's `MachReceiver` (joining and closing it outside the lock) and starts
/// a fresh bootstrap service bound to `(nonce, epoch)`.
pub(crate) fn start_receiver(
    nonce: &str,
    epoch: u64,
    expected_pid: u32,
    max_slots: u32,
    max_pool_bytes: u64,
) -> Result<(), String> {
    stop_receiver();
    let receiver = MachReceiver::start(nonce, epoch, expected_pid, max_slots, max_pool_bytes)?;
    let prev = slot().lock().unwrap_or_else(|e| e.into_inner()).replace(receiver);
    drop(prev);
    Ok(())
}

/// Stops the active `MachReceiver` (if any) outside the lock, releasing its Mach port rights and
/// all cached `OwnedIoSurface` references.
pub(crate) fn stop_receiver() {
    let prev = slot().lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(prev);
}

/// Stops the active `MachReceiver` only if it matches `epoch`.
pub(crate) fn stop_receiver_for_epoch(epoch: u64) {
    let prev = {
        let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|r| r.epoch == epoch) {
            guard.take()
        } else {
            None
        }
    };
    drop(prev);
}

/// Looks up the validated `OwnedIoSurface` for `(epoch, slot_id, generation)`.
pub(crate) fn lookup_slot_surface(epoch: u64, slot_id: u32, generation: u64) -> SlotLookup {
    let guard = slot().lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(receiver) => receiver.lookup(epoch, slot_id, generation),
        None => SlotLookup::Missing,
    }
}

/// Immediately releases any cached `OwnedIoSurface` for `(epoch, slot_id, <= generation)` and
/// raises the slot's `retired_gen` watermark to reject late Mach port deliveries.
pub(crate) fn retire_slot(epoch: u64, slot_id: u32, generation: u64) {
    let guard = slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(receiver) = guard.as_ref() {
        receiver.retire_slot(epoch, slot_id, generation);
    }
}

/// Returns total aligned `IOSurface` bytes currently retained in the host receiver slot table.
pub(crate) fn resident_bytes() -> usize {
    let guard = slot().lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map_or(0, MachReceiver::resident_bytes)
}
