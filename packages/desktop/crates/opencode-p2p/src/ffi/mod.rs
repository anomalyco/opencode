//! Thin FFI symbol table and safe slice wrappers for `libblood_p2p` (`BP_VERSION = 0x0001_0200`).
//!
//! All `unsafe` code in `opencode-p2p` is strictly isolated inside `crate::ffi`.

mod loader;
mod pair;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock};

pub(crate) use loader::Polled;
use loader::{DynHandle, candidate_paths};

use crate::error::{BP_VERSION, P2pError};

pub(crate) const BP_NO_DEADLINE: u64 = u64::MAX;
pub(crate) const BP_OK: i32 = 0;
pub(crate) const BP_ERR_BUF_TOO_SMALL: i32 = -2;
pub(crate) const BP_ERR_FULL: i32 = -4;
pub(crate) const BP_ERR_WOULD_BLOCK: i32 = -5;
pub(crate) const BP_ERR_CLOSED: i32 = -6;

pub(crate) const BP_CAND_HOST: u8 = 0;
pub(crate) const BP_CAND_SRFLX: u8 = 1;

type FnBpVersion = unsafe extern "C" fn() -> u32;
type FnBloodThreadEnter = unsafe extern "C" fn() -> i32;
type FnBloodThreadLeave = unsafe extern "C" fn() -> i32;
type FnEngineNew = unsafe extern "C" fn(u32) -> u64;
type FnEngineFree = unsafe extern "C" fn(u64) -> i32;
type FnConnNewEx = unsafe extern "C" fn(
    u64, u32, u32, *const u8, u64, *const u8, u64, *const u8, u64, u64, u64,
) -> u64;
type FnConnFree = unsafe extern "C" fn(u64, u64) -> i32;
type FnConnAddCandidateEx = unsafe extern "C" fn(
    u64, u64, *const u8, u64, u16, u8, *const u8, u64, u16, u64,
) -> i32;
type FnConnCreateOffer = unsafe extern "C" fn(u64, u64, u64, *mut u8, u64) -> i32;
type FnConnOnOffer = unsafe extern "C" fn(u64, u64, *const u8, u64, u64, *mut u8, u64) -> i32;
type FnConnOnAnswer = unsafe extern "C" fn(u64, u64, *const u8, u64, u64) -> i32;
type FnConnOnRemoteCandidate = unsafe extern "C" fn(u64, u64, *const u8, u64, u64) -> i32;
type FnConnOnNetworkChange = unsafe extern "C" fn(
    u64, u64, *const u8, u64, *const u8, u64, u64, u64, *mut u8, u64,
) -> i32;
type FnConnSetRelayReady = unsafe extern "C" fn(u64, u64, u32, u64) -> i32;
type FnConnOnUdpV4 =
    unsafe extern "C" fn(u64, u64, u32, u16, u32, u16, *const u8, u64, u64) -> i32;
type FnConnOnUdpV6 = unsafe extern "C" fn(
    u64, u64, *const u8, u64, u16, *const u8, u64, u16, *const u8, u64, u64,
) -> i32;
type FnConnOnRelay = unsafe extern "C" fn(u64, u64, *const u8, u64, u64) -> i32;
type FnConnOpenStream = unsafe extern "C" fn(u64, u64) -> i32;
type FnConnCloseStream = unsafe extern "C" fn(u64, u64, u16, u64) -> i32;
type FnConnResetStream = unsafe extern "C" fn(u64, u64, u16, u16, u64) -> i32;
type FnConnStreamRxConsumed = unsafe extern "C" fn(u64, u64, u16, u64, u64) -> i32;
type FnConnSend = unsafe extern "C" fn(u64, u64, u16, *const u8, u64, u64) -> i32;
type FnConnPollBatch = unsafe extern "C" fn(u64, u64, *mut u8, u64) -> i32;
type FnConnOnTimer = unsafe extern "C" fn(u64, u64, u64) -> i32;
type FnConnNextDeadlineNs = unsafe extern "C" fn(u64, u64) -> u64;
type FnConnClose = unsafe extern "C" fn(u64, u64, u64) -> i32;
type FnConnAbort = unsafe extern "C" fn(u64, u64, u8) -> i32;
type FnConnDescribe = unsafe extern "C" fn(u64, u64, *mut u8, u64) -> i32;

pub(super) type FnPairCodeParse = unsafe extern "C" fn(*const u8, u64, *mut u8, u64) -> i32;
pub(super) type FnPairLookupBuckets = unsafe extern "C" fn(u64, u64, *mut u8, u64) -> i32;
pub(super) type FnPairDeriveLookupKey =
    unsafe extern "C" fn(*const u8, u64, u64, u32, u32, u32, *mut u8, u64) -> i32;
pub(super) type FnPairJoinerStart = unsafe extern "C" fn(
    *const u8, u64, *const u8, u64, *const u8, u64, *const u8, u64,
    *const u8, u64, *const u8, u64, *mut u8, u64,
) -> i32;
pub(super) type FnPairJoinerRecvHello =
    unsafe extern "C" fn(u64, *const u8, u64, *const u8, u64, *mut u8, u64) -> i32;
pub(super) type FnPairJoinerRecvConfirm =
    unsafe extern "C" fn(u64, *const u8, u64, *const u8, u64) -> i32;
pub(super) type FnPairJoinerSendEnroll = unsafe extern "C" fn(u64, *const u8, u64, *mut u8, u64) -> i32;
pub(super) type FnPairJoinerRecvEnrollResp =
    unsafe extern "C" fn(u64, *const u8, u64, *const u8, u64, *mut u8, u64) -> i32;
pub(super) type FnPairJoinerFree = unsafe extern "C" fn(u64) -> i32;

struct BloodThreadGuard(Option<FnBloodThreadLeave>);

impl Drop for BloodThreadGuard {
    fn drop(&mut self) {
        if let Some(leave) = self.0 {
            // SAFETY: `leave` is `blood_thread_leave` from the process-lifetime loaded library,
            // paired with `blood_thread_enter` called on this same OS thread.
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
    bp_engine_new: FnEngineNew,
    bp_engine_free: FnEngineFree,
    bp_conn_new_ex: FnConnNewEx,
    bp_conn_free: FnConnFree,
    bp_conn_add_candidate_ex: FnConnAddCandidateEx,
    bp_conn_create_offer: FnConnCreateOffer,
    bp_conn_on_offer: FnConnOnOffer,
    bp_conn_on_answer: FnConnOnAnswer,
    bp_conn_on_remote_candidate: FnConnOnRemoteCandidate,
    bp_conn_on_network_change: FnConnOnNetworkChange,
    bp_conn_set_relay_ready: FnConnSetRelayReady,
    bp_conn_on_udp_v4: FnConnOnUdpV4,
    bp_conn_on_udp_v6: FnConnOnUdpV6,
    bp_conn_on_relay: FnConnOnRelay,
    bp_conn_open_stream: FnConnOpenStream,
    bp_conn_close_stream: FnConnCloseStream,
    bp_conn_reset_stream: FnConnResetStream,
    bp_conn_stream_rx_consumed: FnConnStreamRxConsumed,
    bp_conn_send: FnConnSend,
    bp_conn_poll_batch: FnConnPollBatch,
    bp_conn_on_timer: FnConnOnTimer,
    bp_conn_next_deadline_ns: FnConnNextDeadlineNs,
    bp_conn_close: FnConnClose,
    bp_conn_abort: FnConnAbort,
    bp_conn_describe: FnConnDescribe,
    pub(super) bp_pair_code_parse: FnPairCodeParse,
    pub(super) bp_pair_lookup_buckets: FnPairLookupBuckets,
    pub(super) bp_pair_derive_lookup_key: FnPairDeriveLookupKey,
    pub(super) bp_pair_joiner_start: FnPairJoinerStart,
    pub(super) bp_pair_joiner_recv_hello: FnPairJoinerRecvHello,
    pub(super) bp_pair_joiner_recv_confirm: FnPairJoinerRecvConfirm,
    pub(super) bp_pair_joiner_send_enroll: FnPairJoinerSendEnroll,
    pub(super) bp_pair_joiner_recv_enroll_resp: FnPairJoinerRecvEnrollResp,
    pub(super) bp_pair_joiner_free: FnPairJoinerFree,
}

#[inline]
pub(super) fn in_ptr(slice: &[u8]) -> (*const u8, u64) {
    if slice.is_empty() { (ptr::null(), 0) } else { (slice.as_ptr(), slice.len() as u64) }
}

#[inline]
pub(super) fn out_ptr(slice: &mut [u8]) -> (*mut u8, u64) {
    if slice.is_empty() { (ptr::null_mut(), 0) } else { (slice.as_mut_ptr(), slice.len() as u64) }
}

macro_rules! load_sym {
    ($handle:expr, $name:literal, $ty:ty) => {{
        let raw = $handle.symbol($name)?;
        // SAFETY: Symbol `$name` was verified against `BP_VERSION` (`0x0001_0200`) and matches
        // the exported C ABI signature in `p2p_ffi`.
        #[allow(unsafe_code)]
        let f: $ty = unsafe { std::mem::transmute(raw) };
        f
    }};
}

static LOADED_LIB: OnceLock<Result<Arc<BloodP2pLib>, Vec<String>>> = OnceLock::new();

/// Returns whether `libblood_p2p` can be dynamically loaded on this machine.
pub fn is_library_available() -> bool {
    load_lib().is_ok()
}

/// Loads (and caches for the process lifetime) `libblood_p2p`.
pub(crate) fn load_lib() -> Result<Arc<BloodP2pLib>, P2pError> {
    let cached = LOADED_LIB.get_or_init(|| match load_lib_uncached() {
        Ok(lib) => Ok(Arc::new(lib)),
        Err(P2pError::LibraryUnavailable { tried }) => Err(tried),
        Err(other) => Err(vec![other.to_string()]),
    });
    match cached {
        Ok(lib) => Ok(Arc::clone(lib)),
        Err(tried) => Err(P2pError::LibraryUnavailable { tried: tried.clone() }),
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
    let blood_thread_leave = handle.symbol("blood_thread_leave").ok().map(|raw| {
        // SAFETY: `blood_thread_leave` is `extern "C" fn() -> i32` in the Blood runtime cdylib.
        #[allow(unsafe_code)]
        unsafe { std::mem::transmute::<*mut c_void, FnBloodThreadLeave>(raw) }
    });

    ensure_thread_entered_with(blood_thread_enter, blood_thread_leave);

    // SAFETY: `bp_version` takes no arguments and returns the ABI version u32.
    #[allow(unsafe_code)]
    let ver = unsafe { bp_version() };
    if ver != BP_VERSION {
        return Err(P2pError::AbiMismatch { expected: BP_VERSION, got: ver });
    }

    Ok(BloodP2pLib {
        bp_engine_new: load_sym!(handle, "bp_engine_new", FnEngineNew),
        bp_engine_free: load_sym!(handle, "bp_engine_free", FnEngineFree),
        bp_conn_new_ex: load_sym!(handle, "bp_conn_new_ex", FnConnNewEx),
        bp_conn_free: load_sym!(handle, "bp_conn_free", FnConnFree),
        bp_conn_add_candidate_ex: load_sym!(handle, "bp_conn_add_candidate_ex", FnConnAddCandidateEx),
        bp_conn_create_offer: load_sym!(handle, "bp_conn_create_offer", FnConnCreateOffer),
        bp_conn_on_offer: load_sym!(handle, "bp_conn_on_offer", FnConnOnOffer),
        bp_conn_on_answer: load_sym!(handle, "bp_conn_on_answer", FnConnOnAnswer),
        bp_conn_on_remote_candidate: load_sym!(handle, "bp_conn_on_remote_candidate", FnConnOnRemoteCandidate),
        bp_conn_on_network_change: load_sym!(handle, "bp_conn_on_network_change", FnConnOnNetworkChange),
        bp_conn_set_relay_ready: load_sym!(handle, "bp_conn_set_relay_ready", FnConnSetRelayReady),
        bp_conn_on_udp_v4: load_sym!(handle, "bp_conn_on_udp_v4", FnConnOnUdpV4),
        bp_conn_on_udp_v6: load_sym!(handle, "bp_conn_on_udp_v6", FnConnOnUdpV6),
        bp_conn_on_relay: load_sym!(handle, "bp_conn_on_relay", FnConnOnRelay),
        bp_conn_open_stream: load_sym!(handle, "bp_conn_open_stream", FnConnOpenStream),
        bp_conn_close_stream: load_sym!(handle, "bp_conn_close_stream", FnConnCloseStream),
        bp_conn_reset_stream: load_sym!(handle, "bp_conn_reset_stream", FnConnResetStream),
        bp_conn_stream_rx_consumed: load_sym!(handle, "bp_conn_stream_rx_consumed", FnConnStreamRxConsumed),
        bp_conn_send: load_sym!(handle, "bp_conn_send", FnConnSend),
        bp_conn_poll_batch: load_sym!(handle, "bp_conn_poll_batch", FnConnPollBatch),
        bp_conn_on_timer: load_sym!(handle, "bp_conn_on_timer", FnConnOnTimer),
        bp_conn_next_deadline_ns: load_sym!(handle, "bp_conn_next_deadline_ns", FnConnNextDeadlineNs),
        bp_conn_close: load_sym!(handle, "bp_conn_close", FnConnClose),
        bp_conn_abort: load_sym!(handle, "bp_conn_abort", FnConnAbort),
        bp_conn_describe: load_sym!(handle, "bp_conn_describe", FnConnDescribe),
        bp_pair_code_parse: load_sym!(handle, "bp_pair_code_parse", FnPairCodeParse),
        bp_pair_lookup_buckets: load_sym!(handle, "bp_pair_lookup_buckets", FnPairLookupBuckets),
        bp_pair_derive_lookup_key: load_sym!(handle, "bp_pair_derive_lookup_key", FnPairDeriveLookupKey),
        bp_pair_joiner_start: load_sym!(handle, "bp_pair_joiner_start", FnPairJoinerStart),
        bp_pair_joiner_recv_hello: load_sym!(handle, "bp_pair_joiner_recv_hello", FnPairJoinerRecvHello),
        bp_pair_joiner_recv_confirm: load_sym!(handle, "bp_pair_joiner_recv_confirm", FnPairJoinerRecvConfirm),
        bp_pair_joiner_send_enroll: load_sym!(handle, "bp_pair_joiner_send_enroll", FnPairJoinerSendEnroll),
        bp_pair_joiner_recv_enroll_resp: load_sym!(handle, "bp_pair_joiner_recv_enroll_resp", FnPairJoinerRecvEnrollResp),
        bp_pair_joiner_free: load_sym!(handle, "bp_pair_joiner_free", FnPairJoinerFree),
        blood_thread_enter,
        blood_thread_leave,
        _handle: handle,
    })
}

fn ensure_thread_entered_with(enter: FnBloodThreadEnter, leave: Option<FnBloodThreadLeave>) {
    BLOOD_THREAD_ENTERED.with(|entered| {
        if !entered.get() {
            // SAFETY: Registers the calling OS thread with the Blood cdylib runtime once; the
            // paired TLS guard invokes `blood_thread_leave` on thread exit.
            #[allow(unsafe_code)]
            unsafe { enter(); }
            entered.set(true);
            BLOOD_THREAD_GUARD.with(|cell| {
                *cell.borrow_mut() = Some(BloodThreadGuard(leave));
            });
        }
    });
}

impl BloodP2pLib {
    #[inline]
    pub(super) fn enter(&self) {
        ensure_thread_entered_with(self.blood_thread_enter, self.blood_thread_leave);
    }

    pub(crate) fn engine_new(&self, max_conns: u32) -> u64 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking a scalar capacity.
        #[allow(unsafe_code)]
        unsafe { (self.bp_engine_new)(max_conns) }
    }

    pub(crate) fn engine_free(&self, engine: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking an opaque engine handle.
        #[allow(unsafe_code)]
        unsafe { (self.bp_engine_free)(engine) }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn conn_new_ex(
        &self,
        engine: u64,
        is_initiator: bool,
        raw_dc: bool,
        seed: &[u8],
        expected_peer_key: &[u8],
        cfg_tlv: &[u8],
        now_secs: u64,
        now_ns: u64,
    ) -> u64 {
        self.enter();
        let (sp, sl) = in_ptr(seed);
        let (kp, kl) = in_ptr(expected_peer_key);
        let (cp, cl) = in_ptr(cfg_tlv);
        // SAFETY: All slice pointers and lengths come from live borrowed slices.
        #[allow(unsafe_code)]
        unsafe {
            (self.bp_conn_new_ex)(
                engine, u32::from(is_initiator), u32::from(raw_dc),
                sp, sl, kp, kl, cp, cl, now_secs, now_ns,
            )
        }
    }

    pub(crate) fn conn_free(&self, engine: u64, conn: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking opaque handles.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_free)(engine, conn) }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn conn_add_candidate_ex(
        &self,
        engine: u64,
        conn: u64,
        ip: &[u8],
        port: u16,
        kind: u8,
        rel_ip: &[u8],
        rel_port: u16,
        now_ns: u64,
    ) -> i32 {
        self.enter();
        let (ip_p, ip_l) = in_ptr(ip);
        let (rp, rl) = in_ptr(rel_ip);
        // SAFETY: Slice pointers remain valid for the duration of the FFI call.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_add_candidate_ex)(engine, conn, ip_p, ip_l, port, kind, rp, rl, rel_port, now_ns) }
    }

    pub(crate) fn conn_create_offer(&self, engine: u64, conn: u64, now_ns: u64, out: &mut [u8]) -> i32 {
        self.enter();
        let (op, ol) = out_ptr(out);
        // SAFETY: `out` is a uniquely borrowed writable buffer of length `ol`.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_create_offer)(engine, conn, now_ns, op, ol) }
    }

    pub(crate) fn conn_on_offer(&self, engine: u64, conn: u64, sdp: &[u8], now_ns: u64, out: &mut [u8]) -> i32 {
        self.enter();
        let (sp, sl) = in_ptr(sdp);
        let (op, ol) = out_ptr(out);
        // SAFETY: Input and output buffers are valid and non-overlapping.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_on_offer)(engine, conn, sp, sl, now_ns, op, ol) }
    }

    pub(crate) fn conn_on_answer(&self, engine: u64, conn: u64, sdp: &[u8], now_ns: u64) -> i32 {
        self.enter();
        let (sp, sl) = in_ptr(sdp);
        // SAFETY: `sdp` slice pointer is valid for `sl` bytes.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_on_answer)(engine, conn, sp, sl, now_ns) }
    }

    pub(crate) fn conn_on_remote_candidate(&self, engine: u64, conn: u64, cand: &[u8], now_ns: u64) -> i32 {
        self.enter();
        let (cp, cl) = in_ptr(cand);
        // SAFETY: `cand` slice pointer is valid for `cl` bytes.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_on_remote_candidate)(engine, conn, cp, cl, now_ns) }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn conn_on_network_change(
        &self,
        engine: u64,
        conn: u64,
        ufrag: &[u8],
        pwd: &[u8],
        tie: u64,
        now_ns: u64,
        out: &mut [u8],
    ) -> i32 {
        self.enter();
        let (up, ul) = in_ptr(ufrag);
        let (pp, pl) = in_ptr(pwd);
        let (op, ol) = out_ptr(out);
        // SAFETY: Input and output slices are valid and disjoint.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_on_network_change)(engine, conn, up, ul, pp, pl, tie, now_ns, op, ol) }
    }

    pub(crate) fn conn_set_relay_ready(&self, engine: u64, conn: u64, ready: bool, now_ns: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking scalar arguments.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_set_relay_ready)(engine, conn, u32::from(ready), now_ns) }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn conn_on_udp_v4(
        &self,
        engine: u64,
        conn: u64,
        local_ip_be: u32,
        local_port: u16,
        remote_ip_be: u32,
        remote_port: u16,
        data: &[u8],
        now_ns: u64,
    ) -> i32 {
        self.enter();
        let (dp, dl) = in_ptr(data);
        // SAFETY: `data` slice pointer is valid for `dl` bytes.
        #[allow(unsafe_code)]
        unsafe {
            (self.bp_conn_on_udp_v4)(
                engine, conn, local_ip_be, local_port, remote_ip_be, remote_port, dp, dl, now_ns,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn conn_on_udp_v6(
        &self,
        engine: u64,
        conn: u64,
        local_ip: &[u8; 16],
        local_port: u16,
        remote_ip: &[u8; 16],
        remote_port: u16,
        data: &[u8],
        now_ns: u64,
    ) -> i32 {
        self.enter();
        let (dp, dl) = in_ptr(data);
        // SAFETY: `local_ip`, `remote_ip`, and `data` pointers are valid for their given lengths.
        #[allow(unsafe_code)]
        unsafe {
            (self.bp_conn_on_udp_v6)(
                engine, conn, local_ip.as_ptr(), 16, local_port, remote_ip.as_ptr(), 16,
                remote_port, dp, dl, now_ns,
            )
        }
    }

    pub(crate) fn conn_on_relay(&self, engine: u64, conn: u64, data: &[u8], now_ns: u64) -> i32 {
        self.enter();
        let (dp, dl) = in_ptr(data);
        // SAFETY: `data` slice pointer is valid for `dl` bytes.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_on_relay)(engine, conn, dp, dl, now_ns) }
    }

    pub(crate) fn conn_open_stream(&self, engine: u64, conn: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking opaque handles.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_open_stream)(engine, conn) }
    }

    pub(crate) fn conn_close_stream(&self, engine: u64, conn: u64, stream_id: u16, now_ns: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking scalar arguments.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_close_stream)(engine, conn, stream_id, now_ns) }
    }

    pub(crate) fn conn_reset_stream(&self, engine: u64, conn: u64, stream_id: u16, code: u16, now_ns: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking scalar arguments.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_reset_stream)(engine, conn, stream_id, code, now_ns) }
    }

    pub(crate) fn conn_stream_rx_consumed(&self, engine: u64, conn: u64, stream_id: u16, bytes: u64, now_ns: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking scalar arguments.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_stream_rx_consumed)(engine, conn, stream_id, bytes, now_ns) }
    }

    pub(crate) fn conn_send(&self, engine: u64, conn: u64, stream_id: u16, data: &[u8], now_ns: u64) -> i32 {
        self.enter();
        let (dp, dl) = in_ptr(data);
        // SAFETY: `data` slice pointer is valid for `dl` bytes.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_send)(engine, conn, stream_id, dp, dl, now_ns) }
    }

    pub(crate) fn conn_poll_batch(&self, engine: u64, conn: u64, out: &mut [u8]) -> i32 {
        self.enter();
        let (op, ol) = out_ptr(out);
        // SAFETY: `out` is a uniquely borrowed writable buffer of length `ol`.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_poll_batch)(engine, conn, op, ol) }
    }

    pub(crate) fn conn_on_timer(&self, engine: u64, conn: u64, now_ns: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking scalar arguments.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_on_timer)(engine, conn, now_ns) }
    }

    pub(crate) fn conn_next_deadline_ns(&self, engine: u64, conn: u64) -> u64 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking opaque handles.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_next_deadline_ns)(engine, conn) }
    }

    pub(crate) fn conn_close(&self, engine: u64, conn: u64, now_ns: u64) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking scalar arguments.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_close)(engine, conn, now_ns) }
    }

    pub(crate) fn conn_abort(&self, engine: u64, conn: u64, reason: u8) -> i32 {
        self.enter();
        // SAFETY: Validated C ABI entrypoint taking scalar arguments.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_abort)(engine, conn, reason) }
    }

    pub(crate) fn conn_describe(&self, engine: u64, conn: u64, out: &mut [u8]) -> i32 {
        self.enter();
        let (op, ol) = out_ptr(out);
        // SAFETY: `out` is a uniquely borrowed writable buffer of length `ol`.
        #[allow(unsafe_code)]
        unsafe { (self.bp_conn_describe)(engine, conn, op, ol) }
    }
}