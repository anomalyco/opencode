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
//!   match inside each 88-byte `SlotSendMsg` as an epoch/session binding sanity check.
//! - Pixel format (`kCVPixelFormatType_32BGRA`), exact dimension, and byte-budget validation on
//!   every received `IOSurfaceRef`.
//! - RAII guards for every Mach send right, Mach receive right, and `IOSurfaceRef` (`CFRelease`).
//! - Blocking `mach_msg` woken explicitly via `WAKE_MSG_ID` on `Drop` (zero periodic idle wakeups).
//! - Fixed-size `[SlotEntry; MAX_GPU_POOL_SLOTS]` table with per-slot `retired_gen` watermarks so
//!   late Mach rights for retired generations are released immediately.

use std::ffi::{CString, c_char};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use office_protocol::MAX_GPU_POOL_SLOTS;
use office_protocol::gpu::{mach_service_name, parse_session_nonce_bytes};
use office_protocol::mach::{
    KernReturn, MACH_PORT_DEAD, MachPort, mach_port_deallocate, mach_task_self, send_empty_msg,
    task_bootstrap_port,
};

mod recv;
mod surface;

use recv::{WAKE_MSG_ID, recv_loop};
pub(crate) use surface::{OwnedIoSurface, wrap_iosurface_for_frame};

const MACH_MSG_TYPE_MAKE_SEND: u32 = 20;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
const MACH_SEND_TIMED_OUT: KernReturn = 0x1000_0004;

#[allow(unsafe_code)]
unsafe extern "C" {
    fn mach_port_allocate(task: MachPort, right: u32, name: *mut MachPort) -> KernReturn;
    fn mach_port_insert_right(
        task: MachPort,
        name: MachPort,
        poly: MachPort,
        poly_poly: u32,
    ) -> KernReturn;
    fn mach_port_mod_refs(task: MachPort, name: MachPort, right: u32, delta: i32) -> KernReturn;
    fn bootstrap_register2(
        bp: MachPort,
        service_name: *const c_char,
        sp: MachPort,
        flags: u64,
    ) -> KernReturn;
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

        let bp = task_bootstrap_port()?;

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
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for _ in 0..8 {
            if send_empty_msg(self.recv.raw(), WAKE_MSG_ID, 50) != MACH_SEND_TIMED_OUT {
                break;
            }
            thread::yield_now();
        }
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }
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
