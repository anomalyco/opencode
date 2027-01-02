//! Thin FFI symbol table and safe slice wrappers for `libblood_p2p` (`BP_VERSION = 0x0003_0100`).
//!
//! All `unsafe` code in `opencode-p2p` is strictly isolated inside `crate::ffi`.

mod loader;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock};

pub(crate) use loader::Polled;
use loader::{DynHandle, candidate_paths};

use crate::crypto::Identity;
use crate::error::{BP_VERSION, P2pError};

pub(crate) const BP_NO_DEADLINE: u64 = u64::MAX;
pub(crate) const BP_OK: i32 = 0;
pub(crate) const BP_EP_ALREADY_CONNECTED: i32 = 1;
pub(crate) const BP_ERR_BUF_TOO_SMALL: i32 = -2;
pub(crate) const BP_ERR_FULL: i32 = -4;
pub(crate) const BP_ERR_WOULD_BLOCK: i32 = -5;
pub(crate) const BP_ERR_CLOSED: i32 = -6;
pub(crate) const BP_ERR_INVALID_FORMAT: i32 = -8;
pub(crate) const BP_ERR_INTERNAL: i32 = -10;

const BP_VERSION_MINOR_MASK: u32 = 0xffff_ff00;

type FnBpVersion = unsafe extern "C" fn() -> u32;
type FnBloodThreadEnter = unsafe extern "C" fn() -> i32;
type FnBloodThreadLeave = unsafe extern "C" fn();
type FnBloodLastTrapCode = unsafe extern "C" fn() -> i32;

type FnEpNew =
    unsafe extern "C" fn(*const u8, usize, *const u8, usize, *const u8, usize, u64, u64) -> u64;
type FnEpFree = unsafe extern "C" fn(u64) -> i32;
type FnEpIdentity = unsafe extern "C" fn(u64, *mut u8, usize) -> i32;
type FnEpSetRelays = unsafe extern "C" fn(u64, *const u8, usize, u64) -> i32;
type FnEpSetLocalAddrs =
    unsafe extern "C" fn(u64, *const u8, usize, *const u8, usize, u64) -> i32;
type FnEpOnUdp = unsafe extern "C" fn(u64, *const u8, usize, *const u8, usize, u64) -> i32;
type FnEpOnWsOpen = unsafe extern "C" fn(u64, u32, u64) -> i32;
type FnEpOnWsText = unsafe extern "C" fn(u64, u32, *const u8, usize, u64) -> i32;
type FnEpOnWsBin = unsafe extern "C" fn(u64, u32, *const u8, usize, u64) -> i32;
type FnEpOnWsClosed = unsafe extern "C" fn(u64, u32, u16, *const u8, usize, u64) -> i32;
type FnEpConnect = unsafe extern "C" fn(
    u64,
    *const u8,
    usize,
    *const u8,
    usize,
    *const u8,
    usize,
    *const u8,
    usize,
    u64,
    u64,
    u64,
    *mut u8,
    usize,
) -> i32;
type FnEpDisconnect = unsafe extern "C" fn(u64, u64, u8, u32, u64) -> i32;
type FnEpConnDescribe = unsafe extern "C" fn(u64, u64, *mut u8, usize) -> i32;
type FnEpStreamOpen = unsafe extern "C" fn(u64, u64) -> i32;
type FnEpStreamSend = unsafe extern "C" fn(u64, u64, u16, *const u8, usize, u64) -> i32;
type FnEpStreamClose = unsafe extern "C" fn(u64, u64, u16, u64) -> i32;
type FnEpStreamReset = unsafe extern "C" fn(u64, u64, u16, u16, u64) -> i32;
type FnEpStreamCredit = unsafe extern "C" fn(u64, u64, u16, u64, u64) -> i32;
type FnEpPairStart = unsafe extern "C" fn(
    u64,
    *const u8,
    usize,
    *const u8,
    usize,
    *const u8,
    usize,
    *const u8,
    usize,
    u64,
    u64,
    u64,
    *mut u8,
    usize,
) -> i32;
type FnEpPairCancel = unsafe extern "C" fn(u64, u64, u64) -> i32;
type FnEpTick = unsafe extern "C" fn(u64, u64) -> i32;
type FnEpPoll = unsafe extern "C" fn(u64, *mut u8, usize) -> i32;
type FnEpNextDeadlineNs = unsafe extern "C" fn(u64) -> u64;
type FnPairTokenParse = unsafe extern "C" fn(*const u8, usize, *mut u8, usize) -> i32;

struct BloodThreadGuard(Option<FnBloodThreadLeave>);

impl Drop for BloodThreadGuard {
    fn drop(&mut self) {
        if let Some(leave) = self.0 {
            // SAFETY: `leave` is `blood_thread_leave` from the process-lifetime loaded library,
            // paired with a successful `blood_thread_enter` on this same OS thread.
            #[allow(unsafe_code)]
            unsafe {
                leave();
            }
        }
    }
}

thread_local! {
    static BLOOD_THREAD_ENTERED: Cell<bool> = const { Cell::new(false) };
    static BLOOD_THREAD_GUARD: RefCell<Option<BloodThreadGuard>> = const { RefCell::new(None) };
}

pub(crate) struct BloodP2pLib {
    _handle: DynHandle,
    blood_thread_enter: FnBloodThreadEnter,
    blood_thread_leave: Option<FnBloodThreadLeave>,
    blood_last_trap_code: FnBloodLastTrapCode,
    bp_ep_new: FnEpNew,
    bp_ep_free: FnEpFree,
    bp_ep_identity: FnEpIdentity,
    bp_ep_set_relays: FnEpSetRelays,
    bp_ep_set_local_addrs: FnEpSetLocalAddrs,
    bp_ep_on_udp: FnEpOnUdp,
    bp_ep_on_ws_open: FnEpOnWsOpen,
    bp_ep_on_ws_text: FnEpOnWsText,
    bp_ep_on_ws_bin: FnEpOnWsBin,
    bp_ep_on_ws_closed: FnEpOnWsClosed,
    bp_ep_connect: FnEpConnect,
    bp_ep_disconnect: FnEpDisconnect,
    bp_ep_conn_describe: FnEpConnDescribe,
    bp_ep_stream_open: FnEpStreamOpen,
    bp_ep_stream_send: FnEpStreamSend,
    bp_ep_stream_close: FnEpStreamClose,
    bp_ep_stream_reset: FnEpStreamReset,
    bp_ep_stream_credit: FnEpStreamCredit,
    bp_ep_pair_start: FnEpPairStart,
    bp_ep_pair_cancel: FnEpPairCancel,
    bp_ep_tick: FnEpTick,
    bp_ep_poll: FnEpPoll,
    bp_ep_next_deadline_ns: FnEpNextDeadlineNs,
    bp_pair_token_parse: FnPairTokenParse,
}

/// Volatile-zeroes `buf` so the compiler cannot elide clearing secret material.
pub(crate) fn wipe_bytes(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid, uniquely borrowed, aligned `u8` reference.
        #[allow(unsafe_code)]
        unsafe {
            ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

#[inline]
fn in_ptr(slice: &[u8]) -> (*const u8, usize) {
    if slice.is_empty() { (ptr::null(), 0) } else { (slice.as_ptr(), slice.len()) }
}

#[inline]
fn out_ptr(slice: &mut [u8]) -> (*mut u8, usize) {
    if slice.is_empty() { (ptr::null_mut(), 0) } else { (slice.as_mut_ptr(), slice.len()) }
}

macro_rules! load_sym {
    ($handle:expr, $name:literal, $ty:ty) => {{
        let raw = $handle.symbol($name)?;
        // SAFETY: Symbol `$name` was verified against `BP_VERSION` (`0x0003_01xx`) and matches
        // the exported C11 ABI signature in `blood_p2p.h`.
        #[allow(unsafe_code)]
        let f: $ty = unsafe { std::mem::transmute(raw) };
        f
    }};
}

enum LoadFailure {
    Unavailable(Vec<String>),
    AbiMismatch { expected: u32, got: u32 },
}

static LOADED_LIB: OnceLock<Result<Arc<BloodP2pLib>, LoadFailure>> = OnceLock::new();

/// Returns whether a compatible `libblood_p2p` can be dynamically loaded on this machine.
pub fn is_library_available() -> bool {
    load_lib().is_ok()
}

/// Loads (and caches for the process lifetime) `libblood_p2p`.
pub(crate) fn load_lib() -> Result<Arc<BloodP2pLib>, P2pError> {
    let cached = LOADED_LIB.get_or_init(|| match load_lib_uncached() {
        Ok(lib) => Ok(Arc::new(lib)),
        Err(P2pError::AbiMismatch { expected, got }) => {
            Err(LoadFailure::AbiMismatch { expected, got })
        }
        Err(P2pError::LibraryUnavailable { tried }) => Err(LoadFailure::Unavailable(tried)),
        Err(other) => Err(LoadFailure::Unavailable(vec![other.to_string()])),
    });
    match cached {
        Ok(lib) => Ok(Arc::clone(lib)),
        Err(LoadFailure::AbiMismatch { expected, got }) => {
            Err(P2pError::AbiMismatch { expected: *expected, got: *got })
        }
        Err(LoadFailure::Unavailable(tried)) => {
            Err(P2pError::LibraryUnavailable { tried: tried.clone() })
        }
    }
}

fn load_lib_uncached() -> Result<BloodP2pLib, P2pError> {
    let mut tried = Vec::new();
    let mut seen = Vec::new();
    for path in candidate_paths() {
        if seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());
        if !path.is_file() {
            tried.push(format!("{} (missing)", path.display()));
            continue;
        }
        match DynHandle::open(&path) {
            Ok(handle) => return bind_symbols(handle),
            Err(err) => tried.push(format!("{} ({err})", path.display())),
        }
    }
    Err(P2pError::LibraryUnavailable { tried })
}

fn bind_symbols(handle: DynHandle) -> Result<BloodP2pLib, P2pError> {
    let bp_version = load_sym!(handle, "bp_version", FnBpVersion);
    let blood_thread_enter = load_sym!(handle, "blood_thread_enter", FnBloodThreadEnter);
    let blood_last_trap_code = load_sym!(handle, "blood_last_trap_code", FnBloodLastTrapCode);
    let blood_thread_leave = handle.symbol("blood_thread_leave").ok().map(|raw| {
        // SAFETY: `blood_thread_leave` is `extern "C" fn()` (`void`) in `blood_p2p.h`.
        #[allow(unsafe_code)]
        unsafe { std::mem::transmute::<*mut c_void, FnBloodThreadLeave>(raw) }
    });

    ensure_thread_entered_with(blood_thread_enter, blood_thread_leave)?;

    // SAFETY: `bp_version` and `blood_last_trap_code` take no arguments and return scalars.
    #[allow(unsafe_code)]
    let (ver, trap) = unsafe { (bp_version(), blood_last_trap_code()) };
    if trap != 0 {
        return Err(P2pError::ConnectFailed(format!("blood-p2p trap in bp_version (code {trap})")));
    }
    if (ver & BP_VERSION_MINOR_MASK) != (BP_VERSION & BP_VERSION_MINOR_MASK) {
        return Err(P2pError::AbiMismatch { expected: BP_VERSION, got: ver });
    }

    Ok(BloodP2pLib {
        bp_ep_new: load_sym!(handle, "bp_ep_new", FnEpNew),
        bp_ep_free: load_sym!(handle, "bp_ep_free", FnEpFree),
        bp_ep_identity: load_sym!(handle, "bp_ep_identity", FnEpIdentity),
        bp_ep_set_relays: load_sym!(handle, "bp_ep_set_relays", FnEpSetRelays),
        bp_ep_set_local_addrs: load_sym!(handle, "bp_ep_set_local_addrs", FnEpSetLocalAddrs),
        bp_ep_on_udp: load_sym!(handle, "bp_ep_on_udp", FnEpOnUdp),
        bp_ep_on_ws_open: load_sym!(handle, "bp_ep_on_ws_open", FnEpOnWsOpen),
        bp_ep_on_ws_text: load_sym!(handle, "bp_ep_on_ws_text", FnEpOnWsText),
        bp_ep_on_ws_bin: load_sym!(handle, "bp_ep_on_ws_bin", FnEpOnWsBin),
        bp_ep_on_ws_closed: load_sym!(handle, "bp_ep_on_ws_closed", FnEpOnWsClosed),
        bp_ep_connect: load_sym!(handle, "bp_ep_connect", FnEpConnect),
        bp_ep_disconnect: load_sym!(handle, "bp_ep_disconnect", FnEpDisconnect),
        bp_ep_conn_describe: load_sym!(handle, "bp_ep_conn_describe", FnEpConnDescribe),
        bp_ep_stream_open: load_sym!(handle, "bp_ep_stream_open", FnEpStreamOpen),
        bp_ep_stream_send: load_sym!(handle, "bp_ep_stream_send", FnEpStreamSend),
        bp_ep_stream_close: load_sym!(handle, "bp_ep_stream_close", FnEpStreamClose),
        bp_ep_stream_reset: load_sym!(handle, "bp_ep_stream_reset", FnEpStreamReset),
        bp_ep_stream_credit: load_sym!(handle, "bp_ep_stream_credit", FnEpStreamCredit),
        bp_ep_pair_start: load_sym!(handle, "bp_ep_pair_start", FnEpPairStart),
        bp_ep_pair_cancel: load_sym!(handle, "bp_ep_pair_cancel", FnEpPairCancel),
        bp_ep_tick: load_sym!(handle, "bp_ep_tick", FnEpTick),
        bp_ep_poll: load_sym!(handle, "bp_ep_poll", FnEpPoll),
        bp_ep_next_deadline_ns: load_sym!(handle, "bp_ep_next_deadline_ns", FnEpNextDeadlineNs),
        bp_pair_token_parse: load_sym!(handle, "bp_pair_token_parse", FnPairTokenParse),
        blood_thread_enter,
        blood_thread_leave,
        blood_last_trap_code,
        _handle: handle,
    })
}

fn ensure_thread_entered_with(
    enter: FnBloodThreadEnter,
    leave: Option<FnBloodThreadLeave>,
) -> Result<(), P2pError> {
    BLOOD_THREAD_ENTERED.with(|entered| {
        if entered.get() {
            return Ok(());
        }
        // SAFETY: Registers the calling OS thread with the Blood cdylib runtime once; the
        // paired TLS guard invokes `blood_thread_leave` on thread exit only when `rc == 0`.
        #[allow(unsafe_code)]
        let rc = unsafe { enter() };
        if rc != 0 {
            return Err(P2pError::ConnectFailed(format!("blood_thread_enter failed (code {rc})")));
        }
        entered.set(true);
        BLOOD_THREAD_GUARD.with(|cell| {
            *cell.borrow_mut() = Some(BloodThreadGuard(leave));
        });
        Ok(())
    })
}

impl BloodP2pLib {
    #[inline]
    fn enter(&self) -> Result<(), P2pError> {
        ensure_thread_entered_with(self.blood_thread_enter, self.blood_thread_leave)
    }

    #[inline]
    fn last_trap(&self) -> i32 {
        // SAFETY: Reads the calling thread's trap code set by the Blood cdylib entry wrapper.
        #[allow(unsafe_code)]
        unsafe { (self.blood_last_trap_code)() }
    }

    /// Native Blood cdylib exports return `0` on a runtime trap, which collides with `BP_OK` (`0`)
    /// and valid zero results (e.g. `stream_id = 0` or empty `bp_ep_poll`).
    #[inline]
    fn check_rc(&self, rc: i32) -> i32 {
        if rc == 0 && self.last_trap() != 0 { BP_ERR_INTERNAL } else { rc }
    }

    pub(crate) fn ep_new(
        &self,
        ed25519_seed: &[u8; 32],
        rand_seed: &[u8; 32],
        cfg_tlv: &[u8],
        now_secs: u64,
        now_ns: u64,
    ) -> Result<u64, P2pError> {
        self.enter()?;
        let (sp, sl) = in_ptr(ed25519_seed);
        let (rp, rl) = in_ptr(rand_seed);
        let (cp, cl) = in_ptr(cfg_tlv);
        // SAFETY: All slices are valid read-only buffers for the duration of the call.
        #[allow(unsafe_code)]
        let h = unsafe { (self.bp_ep_new)(sp, sl, rp, rl, cp, cl, now_secs, now_ns) };
        if h == 0 {
            let trap = self.last_trap();
            return Err(P2pError::ConnectFailed(if trap != 0 {
                format!("blood-p2p trap in bp_ep_new (code {trap})")
            } else {
                "bp_ep_new failed".into()
            }));
        }
        Ok(h)
    }

    pub(crate) fn ep_free(&self, ep: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: `ep` is an opaque generation-stamped handle validated by `libblood_p2p`.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_free)(ep) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_identity(&self, ep: u64) -> Result<Identity, P2pError> {
        self.enter()?;
        let mut buf = [0u8; 64];
        let (op, ol) = out_ptr(&mut buf);
        // SAFETY: `buf` is exclusively borrowed and 64 bytes long.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_identity)(ep, op, ol) };
        let rc = self.check_rc(rc);
        if rc != 64 {
            return Err(P2pError::ConnectFailed(format!("bp_ep_identity failed (code {rc})")));
        }
        let mut public_key = [0u8; 32];
        let mut peer_id = [0u8; 32];
        public_key.copy_from_slice(&buf[..32]);
        peer_id.copy_from_slice(&buf[32..64]);
        Ok(Identity { public_key, peer_id })
    }

    pub(crate) fn ep_set_relays(&self, ep: u64, urls: &[u8], now_ns: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (up, ul) = in_ptr(urls);
        // SAFETY: `urls` is a valid read-only slice for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_set_relays)(ep, up, ul, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_set_local_addrs(
        &self,
        ep: u64,
        addrs: &[u8],
        stun_addr: &[u8],
        now_ns: u64,
    ) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (ap, al) = in_ptr(addrs);
        let (sp, sl) = in_ptr(stun_addr);
        // SAFETY: `addrs` and `stun_addr` are valid read-only slices for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_set_local_addrs)(ep, ap, al, sp, sl, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_on_udp(&self, ep: u64, from_addr: &[u8], data: &[u8], now_ns: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (fp, fl) = in_ptr(from_addr);
        let (dp, dl) = in_ptr(data);
        // SAFETY: `from_addr` and `data` are valid read-only slices for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_on_udp)(ep, fp, fl, dp, dl, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_on_ws_open(&self, ep: u64, relay_idx: u32, now_ns: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: Scalar arguments only.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_on_ws_open)(ep, relay_idx, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_on_ws_text(&self, ep: u64, relay_idx: u32, text: &[u8], now_ns: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (tp, tl) = in_ptr(text);
        // SAFETY: `text` is a valid read-only slice for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_on_ws_text)(ep, relay_idx, tp, tl, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_on_ws_bin(&self, ep: u64, relay_idx: u32, data: &[u8], now_ns: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (dp, dl) = in_ptr(data);
        // SAFETY: `data` is a valid read-only slice for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_on_ws_bin)(ep, relay_idx, dp, dl, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_on_ws_closed(
        &self,
        ep: u64,
        relay_idx: u32,
        code: u16,
        reason: &[u8],
        now_ns: u64,
    ) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (rp, rl) = in_ptr(reason);
        // SAFETY: `reason` is a valid read-only slice for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_on_ws_closed)(ep, relay_idx, code, rp, rl, now_ns) };
        self.check_rc(rc)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ep_connect(
        &self,
        ep: u64,
        peer_id: &[u8; 32],
        protocol: &[u8],
        cfg_tlv: &[u8],
        timeout_ms: u64,
        now_secs: u64,
        now_ns: u64,
    ) -> (i32, u64) {
        if self.enter().is_err() {
            return (BP_ERR_INTERNAL, 0);
        }
        let mut out = [0u8; 8];
        let (pp, pl) = in_ptr(peer_id);
        let (prp, prl) = in_ptr(protocol);
        let (cp, cl) = in_ptr(cfg_tlv);
        let (op, ol) = out_ptr(&mut out);
        // SAFETY: Input slices are read-only and disjoint from exclusively borrowed `out`.
        #[allow(unsafe_code)]
        let rc = unsafe {
            (self.bp_ep_connect)(
                ep,
                pp,
                pl,
                prp,
                prl,
                ptr::null(),
                0,
                cp,
                cl,
                timeout_ms,
                now_secs,
                now_ns,
                op,
                ol,
            )
        };
        let rc = self.check_rc(rc);
        (rc, u64::from_le_bytes(out))
    }

    pub(crate) fn ep_disconnect(
        &self,
        ep: u64,
        conn_id: u64,
        reason_code: u8,
        abort: bool,
        now_ns: u64,
    ) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: Scalar arguments only.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_disconnect)(ep, conn_id, reason_code, u32::from(abort), now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_conn_describe(&self, ep: u64, conn_id: u64, out: &mut [u8]) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (op, ol) = out_ptr(out);
        // SAFETY: `out` is exclusively borrowed for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_conn_describe)(ep, conn_id, op, ol) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_stream_open(&self, ep: u64, conn_id: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: Scalar arguments only.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_stream_open)(ep, conn_id) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_stream_send(
        &self,
        ep: u64,
        conn_id: u64,
        stream_id: u16,
        data: &[u8],
        now_ns: u64,
    ) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (dp, dl) = in_ptr(data);
        // SAFETY: `data` is a valid read-only slice for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_stream_send)(ep, conn_id, stream_id, dp, dl, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_stream_close(&self, ep: u64, conn_id: u64, stream_id: u16, now_ns: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: Scalar arguments only.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_stream_close)(ep, conn_id, stream_id, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_stream_reset(
        &self,
        ep: u64,
        conn_id: u64,
        stream_id: u16,
        code: u16,
        now_ns: u64,
    ) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: Scalar arguments only.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_stream_reset)(ep, conn_id, stream_id, code, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_stream_credit(
        &self,
        ep: u64,
        conn_id: u64,
        stream_id: u16,
        bytes: u64,
        now_ns: u64,
    ) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: Scalar arguments only.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_stream_credit)(ep, conn_id, stream_id, bytes, now_ns) };
        self.check_rc(rc)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ep_pair_start(
        &self,
        ep: u64,
        token: &[u8],
        role: &[u8],
        name: &[u8],
        platform: &[u8],
        timeout_ms: u64,
        now_secs: u64,
        now_ns: u64,
    ) -> (i32, u64) {
        if self.enter().is_err() {
            return (BP_ERR_INTERNAL, 0);
        }
        let mut out = [0u8; 8];
        let (tp, tl) = in_ptr(token);
        let (rp, rl) = in_ptr(role);
        let (np, nl) = in_ptr(name);
        let (pp, pl) = in_ptr(platform);
        let (op, ol) = out_ptr(&mut out);
        // SAFETY: Input slices are read-only and disjoint from exclusively borrowed `out`.
        #[allow(unsafe_code)]
        let rc = unsafe {
            (self.bp_ep_pair_start)(
                ep, tp, tl, rp, rl, np, nl, pp, pl, timeout_ms, now_secs, now_ns, op, ol,
            )
        };
        let rc = self.check_rc(rc);
        (rc, u64::from_le_bytes(out))
    }

    pub(crate) fn ep_pair_cancel(&self, ep: u64, op_id: u64, now_ns: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: Scalar arguments only.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_pair_cancel)(ep, op_id, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_tick(&self, ep: u64, now_ns: u64) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        // SAFETY: Scalar arguments only.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_tick)(ep, now_ns) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_poll(&self, ep: u64, out: &mut [u8]) -> i32 {
        if self.enter().is_err() {
            return BP_ERR_INTERNAL;
        }
        let (op, ol) = out_ptr(out);
        // SAFETY: `out` is exclusively borrowed for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_ep_poll)(ep, op, ol) };
        self.check_rc(rc)
    }

    pub(crate) fn ep_next_deadline_ns(&self, ep: u64) -> u64 {
        if self.enter().is_err() {
            return BP_NO_DEADLINE;
        }
        // SAFETY: Scalar argument only.
        #[allow(unsafe_code)]
        let dl = unsafe { (self.bp_ep_next_deadline_ns)(ep) };
        if dl == 0 && self.last_trap() != 0 { BP_NO_DEADLINE } else { dl }
    }

    pub(crate) fn pair_token_parse(&self, input: &[u8]) -> Result<[u8; 16], P2pError> {
        self.enter()?;
        let mut out = [0u8; 16];
        let (ip, il) = in_ptr(input);
        let (op, ol) = out_ptr(&mut out);
        // SAFETY: `input` is read-only and disjoint from exclusively borrowed `out`.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.bp_pair_token_parse)(ip, il, op, ol) };
        let rc = self.check_rc(rc);
        if rc == 16 {
            return Ok(out);
        }
        wipe_bytes(&mut out);
        if rc == BP_ERR_INVALID_FORMAT {
            return Err(P2pError::InvalidCode("expected canonical 22-character pairing token".into()));
        }
        Err(P2pError::InvalidCode(format!("bp_pair_token_parse failed (code {rc})")))
    }
}