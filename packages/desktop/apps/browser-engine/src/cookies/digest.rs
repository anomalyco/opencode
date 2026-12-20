//! Zero-allocation order-independent cookie-jar digest visitor and raw UTF-16 host/probe filters.
//!
//! Lets periodic and wake cookie-mirror passes skip materializing `WireCookie` strings and
//! building diff maps when neither jar changed. Uses two process-seeded SipHash-1-3 (`RandomState`)
//! hashers over every `reconcile_cookie`-visible field of each non-probe, non-loopback cookie.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cef::rc::Rc as _;
use cef::{
    Cookie, CookieManager, CookieSameSite, CookieVisitor, ImplCookieManager, ImplCookieVisitor,
    WrapCookieVisitor, wrap_cookie_visitor,
};

use crate::wire::WireCookie;

use super::{PROBE_COOKIE_HOST, PROBE_COOKIE_NAME, from_cef_cookie};

const EMPTY_PATH: &[u16] = &[b'/' as u16];
const DOT_LOCALHOST: &[u8] = b".localhost";
const MAX_IP_LITERAL_LEN: usize = 64;

type DigestCallback = Box<dyn FnOnce(Result<CookieDigest, &'static str>) + Send>;
type VisitCallback =
    Box<dyn FnOnce(Result<(Vec<WireCookie>, CookieDigest), &'static str>) + Send>;

/// Order-independent 128-bit digest plus entry count over a jar's mirror-visible cookies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CookieDigest {
    count: u64,
    xor_lo: u64,
    sum_hi: u64,
}

impl CookieDigest {
    /// Folds one already-filtered (non-probe, non-loopback) CEF cookie into this digest.
    fn update(&mut self, c: &Cookie, domain: &[u16], name: &[u16]) {
        let (lo, hi) = hash_cookie(c, domain, name);
        self.count = self.count.wrapping_add(1);
        self.xor_lo ^= lo;
        self.sum_hi = self.sum_hi.wrapping_add(hi);
    }
}

fn hash_seeds() -> &'static (RandomState, RandomState) {
    static SEEDS: OnceLock<(RandomState, RandomState)> = OnceLock::new();
    SEEDS.get_or_init(|| (RandomState::new(), RandomState::new()))
}

fn write_utf16<H: Hasher>(h: &mut H, units: &[u16]) {
    h.write_u64(units.len() as u64);
    Hash::hash_slice(units, h);
}

fn write_cookie<H: Hasher>(
    h: &mut H,
    domain: &[u16],
    path: &[u16],
    name: &[u16],
    value: &[u16],
    c: &Cookie,
) {
    write_utf16(h, domain);
    write_utf16(h, path);
    write_utf16(h, name);
    write_utf16(h, value);
    h.write_u8(u8::from(c.secure != 0));
    h.write_u8(u8::from(c.httponly != 0));
    let has_expires = c.has_expires != 0 && c.expires.val > 0;
    h.write_u8(u8::from(has_expires));
    h.write_i64(if has_expires { c.expires.val } else { 0 });
    let same_site = if c.same_site == CookieSameSite::NO_RESTRICTION {
        1u8
    } else if c.same_site == CookieSameSite::LAX_MODE {
        2
    } else if c.same_site == CookieSameSite::STRICT_MODE {
        3
    } else {
        0
    };
    h.write_u8(same_site);
}

fn hash_cookie(c: &Cookie, domain: &[u16], name: &[u16]) -> (u64, u64) {
    let path = c.path.as_slice().unwrap_or(EMPTY_PATH);
    let value = c.value.as_slice().unwrap_or_default();
    let (seed_lo, seed_hi) = hash_seeds();
    let mut h_lo = seed_lo.build_hasher();
    write_cookie(&mut h_lo, domain, path, name, value, c);
    let mut h_hi = seed_hi.build_hasher();
    write_cookie(&mut h_hi, domain, path, name, value, c);
    (h_lo.finish(), h_hi.finish())
}

fn trim_start_u16(mut s: &[u16], ch: u16) -> &[u16] {
    while let Some(rest) = s.strip_prefix(&[ch]) {
        s = rest;
    }
    s
}

fn trim_end_u16(mut s: &[u16], ch: u16) -> &[u16] {
    while let Some(rest) = s.strip_suffix(&[ch]) {
        s = rest;
    }
    s
}

fn eq_ascii_utf16(units: &[u16], ascii: &[u8]) -> bool {
    units.len() == ascii.len()
        && units
            .iter()
            .zip(ascii)
            .all(|(&u, &b)| u == u16::from(b))
}

fn eq_ascii_ignore_case_utf16(units: &[u16], ascii: &[u8]) -> bool {
    units.len() == ascii.len()
        && units
            .iter()
            .zip(ascii)
            .all(|(&u, b)| u8::try_from(u).is_ok_and(|c| c.eq_ignore_ascii_case(b)))
}

/// Zero-allocation equivalent of `is_probe_cookie` over raw UTF-16 `CefString` slices.
fn is_probe_cookie_utf16(domain: &[u16], name: &[u16]) -> bool {
    eq_ascii_ignore_case_utf16(
        trim_start_u16(domain, u16::from(b'.')),
        PROBE_COOKIE_HOST.as_bytes(),
    ) && eq_ascii_utf16(name, PROBE_COOKIE_NAME.as_bytes())
}

/// A cookie for this machine's own loopback (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`):
/// on a remote server's partition it belongs to that other machine, so it never crosses the mirror
/// either way (stricter than official's `link.ts`, which mirrors every key).
fn is_loopback_host_utf16(host: &[u16]) -> bool {
    // `.localhost.` and `[::ffff:127.0.0.1]` are the same hosts as `localhost` and `127.0.0.1`.
    let h = trim_start_u16(host, u16::from(b'.'));
    let h = trim_end_u16(h, u16::from(b'.'));
    let h = trim_start_u16(h, u16::from(b'['));
    let h = trim_end_u16(h, u16::from(b']'));
    if eq_ascii_ignore_case_utf16(h, b"localhost")
        || (h.len() >= DOT_LOCALHOST.len()
            && eq_ascii_ignore_case_utf16(&h[h.len() - DOT_LOCALHOST.len()..], DOT_LOCALHOST))
    {
        return true;
    }
    if h.is_empty() || h.len() > MAX_IP_LITERAL_LEN {
        return false;
    }
    let mut buf = [0u8; MAX_IP_LITERAL_LEN];
    for (dst, &u) in buf.iter_mut().zip(h) {
        let Ok(b) = u8::try_from(u) else {
            return false;
        };
        if !b.is_ascii() {
            return false;
        }
        *dst = b.to_ascii_lowercase();
    }
    let Ok(ascii) = std::str::from_utf8(&buf[..h.len()]) else {
        return false;
    };
    match ascii.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Ok(ip) => ip.is_loopback(),
        Err(_) => false,
    }
}

struct DigestState {
    count: AtomicU64,
    xor_lo: AtomicU64,
    sum_hi: AtomicU64,
    failed: AtomicBool,
    on_done: Mutex<Option<DigestCallback>>,
}

impl Drop for DigestState {
    fn drop(&mut self) {
        // CEF skips `visit` entirely and drops the visitor immediately when a jar has 0 cookies,
        // so firing `on_done` in `Drop` guarantees completion for empty jars as well as errors.
        if let Some(cb) = self.on_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
            if self.failed.load(Ordering::Acquire) {
                cb(Err("visit_all_cookies_rejected"));
            } else {
                cb(Ok(CookieDigest {
                    count: self.count.load(Ordering::Acquire),
                    xor_lo: self.xor_lo.load(Ordering::Acquire),
                    sum_hi: self.sum_hi.load(Ordering::Acquire),
                }));
            }
        }
    }
}

wrap_cookie_visitor! {
    struct DigestCookieVisitor {
        state: Arc<DigestState>,
    }

    impl CookieVisitor {
        fn visit(
            &self,
            cookie: Option<&Cookie>,
            _count: std::os::raw::c_int,
            _total: std::os::raw::c_int,
            _delete_cookie: Option<&mut std::os::raw::c_int>,
        ) -> std::os::raw::c_int {
            if let Some(c) = cookie {
                let domain = c.domain.as_slice().unwrap_or_default();
                let name = c.name.as_slice().unwrap_or_default();
                if !is_probe_cookie_utf16(domain, name) && !is_loopback_host_utf16(domain) {
                    let (lo, hi) = hash_cookie(c, domain, name);
                    self.state.count.fetch_add(1, Ordering::Relaxed);
                    self.state.xor_lo.fetch_xor(lo, Ordering::Relaxed);
                    self.state.sum_hi.fetch_add(hi, Ordering::Relaxed);
                }
            }
            1
        }
    }
}

/// Computes an order-independent digest of all mirror-visible cookies in `mgr` with zero
/// per-cookie heap allocations and zero per-cookie mutex locks.
pub(super) fn visit_digest<F>(mgr: &CookieManager, on_done: F)
where
    F: FnOnce(Result<CookieDigest, &'static str>) + Send + 'static,
{
    let state = Arc::new(DigestState {
        count: AtomicU64::new(0),
        xor_lo: AtomicU64::new(0),
        sum_hi: AtomicU64::new(0),
        failed: AtomicBool::new(false),
        on_done: Mutex::new(Some(Box::new(on_done))),
    });
    let mut visitor = DigestCookieVisitor::new(state.clone());
    if mgr.visit_all_cookies(Some(&mut visitor)) == 0 {
        state.failed.store(true, Ordering::Release);
        // `visitor` and `state` drop immediately and trigger `DigestState::drop` with `Err`.
    }
}

struct VisitDone {
    collected: Mutex<(Vec<WireCookie>, CookieDigest)>,
    include_probe: bool,
    exclude_loopback: bool,
    failed: AtomicBool,
    on_done: Mutex<Option<VisitCallback>>,
}

impl Drop for VisitDone {
    fn drop(&mut self) {
        if let Some(cb) = self.on_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
            if self.failed.load(Ordering::Acquire) {
                cb(Err("visit_all_cookies_rejected"));
            } else {
                let collected = std::mem::take(&mut *self.collected.lock().unwrap_or_else(|e| e.into_inner()));
                cb(Ok(collected));
            }
        }
    }
}

wrap_cookie_visitor! {
    struct CollectCookiesVisitor {
        state: Arc<VisitDone>,
    }

    impl CookieVisitor {
        fn visit(
            &self,
            cookie: Option<&Cookie>,
            _count: std::os::raw::c_int,
            _total: std::os::raw::c_int,
            _delete_cookie: Option<&mut std::os::raw::c_int>,
        ) -> std::os::raw::c_int {
            if let Some(c) = cookie {
                let domain = c.domain.as_slice().unwrap_or_default();
                let name = c.name.as_slice().unwrap_or_default();
                if (!self.state.include_probe && is_probe_cookie_utf16(domain, name))
                    || (self.state.exclude_loopback && is_loopback_host_utf16(domain))
                {
                    return 1;
                }
                let wire = from_cef_cookie(c);
                let mut collected = self.state.collected.lock().unwrap_or_else(|e| e.into_inner());
                if self.state.exclude_loopback {
                    collected.1.update(c, domain, name);
                }
                collected.0.push(wire);
            }
            1
        }
    }
}

/// Collects matching cookies from `mgr`, filtering probe and (when `exclude_loopback` is set)
/// loopback entries on raw UTF-16 slices before allocating `WireCookie` values. When
/// `exclude_loopback` is set, folds the exact mirror-visible digest inline during the same visit.
pub(super) fn visit_all_filtered<F>(
    mgr: &CookieManager,
    include_probe: bool,
    exclude_loopback: bool,
    on_done: F,
) where
    F: FnOnce(Result<(Vec<WireCookie>, CookieDigest), &'static str>) + Send + 'static,
{
    let state = Arc::new(VisitDone {
        collected: Mutex::new((Vec::new(), CookieDigest::default())),
        include_probe,
        exclude_loopback,
        failed: AtomicBool::new(false),
        on_done: Mutex::new(Some(Box::new(on_done))),
    });
    let mut visitor = CollectCookiesVisitor::new(state.clone());
    if mgr.visit_all_cookies(Some(&mut visitor)) == 0 {
        state.failed.store(true, Ordering::Release);
        // `visitor` and `state` drop immediately and trigger `VisitDone::drop` with `Err`.
    }
}
