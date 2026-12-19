//! A plain web GET for pictures a reply shows from the web (a markdown image's URL, a link's
//! favicon), as Desktop's renderer loads an `<img>`: no credentials, a short timeout, at most
//! 8 MB, strictly globally routable public destinations (blocking loopback, RFC 1918 LAN,
//! CGNAT, link-local/cloud IMDS `169.254.169.254`, ULA, private DNS suffixes, redirects to
//! private addresses, and DNS rebinding), and only a successful reply counts.
//!
//! As the browser's cache does for Desktop, a picture read once is kept for the process (up to
//! 256 of them and 32 MB on native; trimmed to a warm 64-entry / 4 MiB ceiling on idle rest and
//! periodic maintenance while evicting oversized `> 512 KiB` payloads so small favicons stay
//! cached without retaining large transient images, and cleared on `wasm32` rest), so the
//! timeline's sources chip and the Sources panel, each with its own image store, read a favicon
//! off the network once; a second reader of a URL still being read waits for that read rather
//! than starting its own. One agent serves every read, so its TLS setup and connections are
//! shared.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

#[cfg(target_arch = "wasm32")]
use ureq_web as ureq;

#[cfg(not(target_arch = "wasm32"))]
const MAX_ENTRIES: usize = 256;
#[cfg(target_arch = "wasm32")]
const MAX_ENTRIES: usize = 64;
#[cfg(not(target_arch = "wasm32"))]
const MAX_BYTES: usize = 32 << 20;
#[cfg(not(target_arch = "wasm32"))]
const REST_MAX_ENTRIES: usize = 64;
#[cfg(not(target_arch = "wasm32"))]
const REST_MAX_BYTES: usize = 4 << 20;
#[cfg(not(target_arch = "wasm32"))]
const REST_MAX_ITEM_BYTES: usize = 512 << 10;
#[cfg(target_arch = "wasm32")]
const MAX_BYTES: usize = 4 << 20;
const MAX_REDIRECTS: usize = 5;

struct ReadingSlot {
    done: AtomicBool,
    waiters: Mutex<Vec<Waker>>,
}

impl ReadingSlot {
    fn new() -> Self {
        Self { done: AtomicBool::new(false), waiters: Mutex::new(Vec::new()) }
    }

    fn finish(&self) {
        let waiters = {
            let mut guard = self.waiters.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.done.store(true, Ordering::Release);
            std::mem::take(&mut *guard)
        };
        for waker in waiters {
            waker.wake();
        }
    }
}

struct WaitReading(Arc<ReadingSlot>);

impl Future for WaitReading {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0.done.load(Ordering::Acquire) {
            return Poll::Ready(());
        }
        let mut waiters = self.0.waiters.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.0.done.load(Ordering::Acquire) {
            return Poll::Ready(());
        }
        if !waiters.iter().any(|w| w.will_wake(cx.waker())) {
            waiters.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

#[derive(Default)]
struct Cache {
    done: HashMap<String, Arc<[u8]>>,
    /// Oldest first, for eviction.
    order: VecDeque<String>,
    bytes: usize,
    /// URLs being read now, mapped to their async wakeup slot.
    reading: HashMap<String, Arc<ReadingSlot>>,
}

static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

/// Clears `url` from `Cache::reading` and wakes waiting tasks if `fetch` is cancelled or unwinds.
struct ReadingGuard<'a> {
    lock: &'a Mutex<Cache>,
    entry: Option<(&'a str, Arc<ReadingSlot>)>,
}

impl ReadingGuard<'_> {
    fn disarm(&mut self) {
        self.entry = None;
    }
}

impl Drop for ReadingGuard<'_> {
    fn drop(&mut self) {
        let Some((url, slot)) = self.entry.take() else { return };
        let mut cache = self.lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.reading.remove(url);
        drop(cache);
        slot.finish();
    }
}

/// Drops cached fetched payloads and releases excess map/deque capacity on rest without
/// disturbing in-flight reads (`Cache::reading`).
pub fn clear() {
    let Some(lock) = CACHE.get() else { return };
    let mut cache = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let shrink_reading = cache.reading.is_empty() && cache.reading.capacity() > 0;
    if cache.done.is_empty()
        && cache.done.capacity() == 0
        && cache.order.capacity() == 0
        && !shrink_reading
    {
        return;
    }
    let dropped_done = std::mem::take(&mut cache.done);
    let dropped_order = std::mem::take(&mut cache.order);
    if shrink_reading {
        cache.reading.shrink_to_fit();
    }
    cache.bytes = 0;
    drop(cache);
    drop(dropped_done);
    drop(dropped_order);
}

/// Trims cached web-fetch payloads and releases slack backing capacity on idle rest or periodic
/// maintenance without disturbing in-flight reads (`Cache::reading`).
///
/// On native targets, keeps up to `REST_MAX_ENTRIES` (`64`) / `REST_MAX_BYTES` (`4 MiB`) of
/// small payloads (`<= 512 KiB`, such as favicons) warm while evicting oversized images and
/// shrinking excess map/deque capacity; on `wasm32`, clears all completed entries.
pub fn trim_expired_or_rest() {
    #[cfg(target_arch = "wasm32")]
    {
        clear();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(lock) = CACHE.get() else { return };
        let mut cache = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut dropped: Vec<Arc<[u8]>> = Vec::new();
        {
            let Cache { done, order, bytes, reading } = &mut *cache;
            if !done.is_empty() {
                let mut removed_any = false;
                order.retain(|url| {
                    let drop_large = done
                        .get(url)
                        .is_some_and(|b| b.len() > REST_MAX_ITEM_BYTES);
                    if drop_large {
                        if let Some(prev) = done.remove(url) {
                            *bytes = bytes.saturating_sub(prev.len());
                            dropped.push(prev);
                            removed_any = true;
                        }
                        return false;
                    }
                    true
                });
                while done.len() > REST_MAX_ENTRIES || *bytes > REST_MAX_BYTES {
                    let Some(old) = order.pop_front() else { break };
                    if let Some(prev) = done.remove(&old) {
                        *bytes = bytes.saturating_sub(prev.len());
                        dropped.push(prev);
                        removed_any = true;
                    }
                }
                if removed_any || done.capacity() > done.len().saturating_mul(2).saturating_add(8) {
                    done.shrink_to_fit();
                }
                if removed_any || order.capacity() > order.len().saturating_mul(2).saturating_add(8) {
                    order.shrink_to_fit();
                }
            } else {
                if done.capacity() > 0 {
                    done.shrink_to_fit();
                }
                if order.capacity() > 0 {
                    order.shrink_to_fit();
                }
            }
            if reading.is_empty() && reading.capacity() > 0 {
                reading.shrink_to_fit();
            }
        }
        drop(cache);
        drop(dropped);
    }
}

/// Non-blocking approximate heap bytes retained by the process-wide web-fetch cache.
pub fn estimated_bytes() -> usize {
    let Some(lock) = CACHE.get() else { return 0 };
    let Ok(cache) = lock.try_lock() else { return 0 };
    let done_table = hashbrown_table_bytes::<String, Arc<[u8]>>(cache.done.capacity());
    let done_keys = cache.done.keys().fold(0usize, |acc, k| acc.saturating_add(k.capacity()));
    let order_bytes = cache
        .order
        .iter()
        .fold(cache.order.capacity().saturating_mul(size_of::<String>()), |acc, k| {
            acc.saturating_add(k.capacity())
        });
    let reading_bytes = hashbrown_table_bytes::<String, Arc<ReadingSlot>>(cache.reading.capacity())
        .saturating_add(cache.reading.keys().fold(0usize, |acc, k| acc.saturating_add(k.capacity())));
    done_table
        .saturating_add(done_keys)
        .saturating_add(cache.bytes)
        .saturating_add(order_bytes)
        .saturating_add(reading_bytes)
}

#[inline]
fn hashbrown_table_bytes<K, V>(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
    let buckets = raw.checked_next_power_of_two().unwrap_or(raw);
    buckets
        .saturating_mul(size_of::<(K, V)>().saturating_add(1))
        .saturating_add(16)
}

pub async fn get(url: &str) -> Result<Vec<u8>, String> {
    if !browser_policy::is_public_http_url(url) {
        return Err(format!("GET {url}: refused non-public destination"));
    }
    let lock = CACHE.get_or_init(Default::default);
    let slot = loop {
        let step = {
            let mut cache = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(bytes) = cache.done.get(url) {
                return Ok(bytes.to_vec());
            }
            if let Some(existing) = cache.reading.get(url) {
                Err(Arc::clone(existing))
            } else {
                let slot = Arc::new(ReadingSlot::new());
                cache.reading.reserve(1);
                cache.reading.insert(url.to_owned(), Arc::clone(&slot));
                Ok(slot)
            }
        };
        match step {
            Ok(slot) => break slot,
            Err(existing) => WaitReading(existing).await,
        }
    };
    let mut guard = ReadingGuard { lock, entry: Some((url, Arc::clone(&slot))) };
    let read = fetch(url).await;
    let prepared = match &read {
        Ok(bytes) if bytes.len() <= MAX_BYTES => {
            Some((url.to_owned(), url.to_owned(), Arc::<[u8]>::from(bytes.as_slice())))
        }
        _ => None,
    };
    {
        let mut cache = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((key_done, key_order, val)) = prepared {
            keep(&mut cache, key_done, key_order, val);
        }
        cache.reading.remove(url);
    }
    guard.disarm();
    slot.finish();
    read
}

fn keep(cache: &mut Cache, key_done: String, key_order: String, val: Arc<[u8]>) {
    cache.done.reserve(1);
    cache.order.reserve(1);
    while cache.done.len() >= MAX_ENTRIES || cache.bytes + val.len() > MAX_BYTES {
        let Some(old) = cache.order.pop_front() else { break };
        cache.bytes -= cache.done.remove(&old).map_or(0, |b| b.len());
    }
    cache.bytes += val.len();
    if let Some(prev) = cache.done.insert(key_done, val) {
        cache.bytes -= prev.len();
    } else {
        cache.order.push_back(key_order);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct PublicOnlyResolver(ureq::unversioned::resolver::DefaultResolver);

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::resolver::Resolver for PublicOnlyResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.0.resolve(uri, config, timeout)?;
        // A proxy's own address is the one lookup allowed to land anywhere: proxies live on
        // loopback and inside networks, and for a proxied request it is the only address resolved
        // at all (the destination's host name goes to the proxy). The destination is still checked
        // as a URL by `is_public_http_url` on every hop.
        let public_only = !config.proxy().is_some_and(|proxy| proxy.uri() == uri);
        if addrs.is_empty()
            || (public_only && addrs.iter().any(|a| !browser_policy::is_public_ip(a.ip())))
        {
            return Err(ureq::Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refused non-public IP resolution",
            )));
        }
        Ok(addrs)
    }
}

fn resolve_redirect(current: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.is_empty() || loc.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if loc.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        || loc.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        return Some(loc.to_owned());
    }
    // Reject non-HTTP(S) schemes (e.g. `file:`, `ftp:`, `javascript:`, `gopher:`) rather than
    // concatenating them onto `current` as a relative path.
    if let Some(colon) = loc.find(':')
        && loc[..colon].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        && loc.as_bytes()[0].is_ascii_alphabetic()
        && !loc[..colon].contains(['/', '?', '#'])
    {
        return None;
    }
    let origin = browser_policy::destination_origin(current)?;
    let (scheme, _) = origin.split_once("://")?;
    if loc.starts_with("//") {
        return Some([scheme, ":", loc].concat());
    }
    if loc.starts_with('/') {
        return Some([origin.as_str(), loc].concat());
    }
    let without_qf = current.split(['?', '#']).next().unwrap_or(current);
    let base_dir = match without_qf.rfind('/') {
        Some(idx) if idx >= origin.len() => &without_qf[..=idx],
        _ => return Some([origin.as_str(), "/", loc].concat()),
    };
    Some([base_dir, loc].concat())
}

async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| {
        let config = net_trust::with_external_buffers(net_trust::agent_config())
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .proxy(None);
        // Native inspects every redirect hop (`Location` + `PublicOnlyResolver`) to block SSRF.
        // On `wasm32`, `RequestRedirect::Manual` returns `opaqueredirect` with no `Location`
        // header, breaking redirected external images/favicons; the browser's CORS and
        // mixed-content sandboxing already governs cross-origin redirects.
        #[cfg(not(target_arch = "wasm32"))]
        let config = config.max_redirects(0);
        #[cfg(target_arch = "wasm32")]
        let config = config.omit_credentials();
        let config = config.build();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let connector = net_trust::connector_for(&config);
            ureq::Agent::with_parts(
                config,
                connector,
                PublicOnlyResolver(ureq::unversioned::resolver::DefaultResolver::default()),
            )
        }
        #[cfg(target_arch = "wasm32")]
        {
            config.into()
        }
    });

    let mut current = url.to_owned();
    for hop in 0..=MAX_REDIRECTS {
        if !browser_policy::is_public_http_url(&current) {
            return Err(format!("GET {current}: refused non-public destination"));
        }
        let req = agent.get(&current);
        #[cfg(target_arch = "wasm32")]
        let sent = req.call_async().await;
        #[cfg(not(target_arch = "wasm32"))]
        let sent = req.call();
        let mut resp = sent.map_err(|e| format!("GET {current}: {e}"))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECTS {
                return Err(format!("GET {current}: too many redirects"));
            }
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return Err(format!("GET {current}: redirect missing Location"));
            };
            let Some(next) = resolve_redirect(&current, loc) else {
                return Err(format!("GET {current}: invalid redirect Location"));
            };
            current = next;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(format!("GET {current}: http status: {status}"));
        }
        return net_trust::read_body_bytes_limited(resp.body_mut(), 8 << 20)
            .map_err(|e| format!("GET {current}: {e}"));
    }
    Err(format!("GET {url}: too many redirects"))
}
