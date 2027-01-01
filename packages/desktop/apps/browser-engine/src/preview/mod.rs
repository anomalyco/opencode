//! Preview grant registry, CSPRNG origin minting, display URL translation, bounded initiator
//! cache, off-IO-thread local worker pool, and async remote/artifact proxy coordination for
//! `oc-preview://` tabs.

pub mod context;
pub mod handle_path;
pub mod handler;
pub mod io_pool;
mod proxy;
pub mod scheme;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use browser_policy::preview::{
    MAX_ARTIFACT_BYTES, MAX_PREVIEW_FILE_BYTES, artifact_resource, encode_rel_path,
    is_preview_scheme, is_valid_artifact_id, local_display_url, parse_preview_url, preview_allowed,
    preview_path_valid, preview_url, root_is_windows,
};

use crate::output::Output;
use crate::wire::{ContextKind, EngineMsg, PreviewKindTag, PreviewSpec};
use handle_path::RootPin;
use io_pool::PreviewIoPool;

pub use proxy::PendingProxy;

/// Maximum pending initiator entries remembered per grant (strictly bounded in both map and queue).
const MAX_INITIATOR_CACHE: usize = 4096;
/// Maximum concurrent in-flight remote/artifact proxy requests per preview tab.
const MAX_PROXIES_PER_TAB: usize = 16;
/// Maximum concurrent in-flight remote/artifact proxy requests engine-wide.
const MAX_PROXIES_GLOBAL: usize = 64;

#[derive(Clone, Debug)]
pub enum PreviewKind {
    Local { root: String, pin: RootPin, document: String, home: Option<String> },
    Remote { root: String, session_prefix: String, document: String },
    Artifact { artifact_id: String },
}

impl PreviewKind {
    pub fn tag(&self) -> PreviewKindTag {
        match self {
            Self::Local { .. } => PreviewKindTag::Local,
            Self::Remote { .. } => PreviewKindTag::Remote,
            Self::Artifact { .. } => PreviewKindTag::Artifact,
        }
    }

    pub fn max_bytes(&self) -> u64 {
        match self {
            Self::Artifact { .. } => MAX_ARTIFACT_BYTES,
            Self::Local { .. } | Self::Remote { .. } => MAX_PREVIEW_FILE_BYTES,
        }
    }
}

/// One live preview tab's isolated grant. Revoked synchronously when the tab closes or navigates
/// away; every local open and async remote/artifact response re-checks `is_revoked()`.
pub struct PreviewGrant {
    pub tab_id: u64,
    pub grant_host: String,
    pub kind: PreviewKind,
    revoked: AtomicBool,
    /// Becomes `true` ONLY after `on_request_context_initialized` has applied & verified lockdown prefs.
    ready: AtomicBool,
    entry_taken: AtomicBool,
    notified_denied: AtomicBool,
    /// Count of in-flight + queued `PreviewIoPool` tasks owned by this grant (capped at `MAX_GRANT_IO_JOBS`).
    in_flight_io: AtomicUsize,
    last_display: Mutex<String>,
    /// Strictly bounded request-id -> initiator map (populated only for allowed same-grant requests).
    initiators: Mutex<InitiatorCache>,
}

#[derive(Default)]
struct InitiatorCache {
    map: HashMap<u64, (u64, InitiatorRecord)>,
    order: VecDeque<(u64, u64)>,
    next_seq: u64,
}

impl InitiatorCache {
    fn prune_front(&mut self) {
        while let Some(&(seq, req_id)) = self.order.front() {
            if self.map.get(&req_id).is_some_and(|(cur, _)| *cur == seq) {
                break;
            }
            self.order.pop_front();
        }
    }

    fn insert(&mut self, req_id: u64, rec: InitiatorRecord) {
        self.prune_front();
        while self.map.len() >= MAX_INITIATOR_CACHE {
            self.prune_front();
            let Some((seq, oldest)) = self.order.pop_front() else {
                self.map.clear();
                break;
            };
            if self.map.get(&oldest).is_some_and(|(cur, _)| *cur == seq) {
                self.map.remove(&oldest);
            }
        }
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        self.map.insert(req_id, (seq, rec));
        self.order.push_back((seq, req_id));
        if self.order.len() > MAX_INITIATOR_CACHE * 2 {
            let map = &self.map;
            self.order.retain(|&(s, id)| map.get(&id).is_some_and(|(cur, _)| *cur == s));
        }
    }

    fn take(&mut self, req_id: u64) -> Option<InitiatorRecord> {
        let rec = self.map.remove(&req_id).map(|(_, r)| r);
        self.prune_front();
        rec
    }
}

#[derive(Clone, Copy, Debug)]
pub struct InitiatorRecord {
    pub browser_initiated: bool,
    pub allowed: bool,
}

fn starts_with_ascii_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

impl PreviewGrant {
    fn new(tab_id: u64, grant_host: String, kind: PreviewKind, display: String) -> Arc<Self> {
        Arc::new(Self {
            tab_id,
            grant_host,
            kind,
            revoked: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            entry_taken: AtomicBool::new(false),
            notified_denied: AtomicBool::new(false),
            in_flight_io: AtomicUsize::new(0),
            last_display: Mutex::new(display),
            initiators: Mutex::new(InitiatorCache::default()),
        })
    }

    pub fn is_revoked(&self) -> bool { self.revoked.load(Ordering::Acquire) }
    pub fn is_ready(&self) -> bool { self.ready.load(Ordering::Acquire) && !self.is_revoked() }
    pub fn mark_ready(&self) { self.ready.store(true, Ordering::Release); }
    pub fn revoke(&self) { self.revoked.store(true, Ordering::Release); }
    pub fn release_io_slot(&self) { self.in_flight_io.fetch_sub(1, Ordering::AcqRel); }
    pub fn is_artifact(&self) -> bool { matches!(self.kind, PreviewKind::Artifact { .. }) }
    pub fn last_display_url(&self) -> String { self.last_display.lock().unwrap().clone() }

    pub fn try_acquire_io_slot(&self, cap: usize) -> bool {
        self.in_flight_io
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| (cur < cap).then_some(cur + 1))
            .is_ok()
    }

    /// Canonical `ContextPool` scope key matching WS-1 `#288` (`Preview { workspace, grant }`,
    /// `Artifact { artifact_id }`). Every tab gets a disjoint context keyed with its unique grant.
    pub fn context_kind(&self) -> ContextKind {
        match &self.kind {
            PreviewKind::Local { pin, .. } => {
                ContextKind::Preview { workspace: pin.canonical_path.clone(), grant: self.grant_host.clone() }
            }
            PreviewKind::Remote { root, .. } => {
                ContextKind::Preview { workspace: root.clone(), grant: self.grant_host.clone() }
            }
            PreviewKind::Artifact { artifact_id } => {
                ContextKind::Artifact { artifact_id: format!("{artifact_id}:{}", self.grant_host) }
            }
        }
    }

    /// Consumes the one-shot entry token allowing `.well-known/index.html` to load itself once
    /// without opening sibling dotfiles (`workspace-pages.ts:61-66`).
    pub fn take_entry(&self) -> bool {
        !self.entry_taken.swap(true, Ordering::AcqRel)
    }

    pub fn mark_denied(&self, out_tx: &Output) {
        if !self.is_revoked() && !self.notified_denied.swap(true, Ordering::AcqRel) {
            let _ = out_tx.send(EngineMsg::PreviewDenied { tab_id: self.tab_id });
        }
    }

    pub fn record_initiator(&self, req_id: u64, browser_initiated: bool, allowed: bool) {
        if req_id != 0 {
            self.initiators.lock().unwrap().insert(req_id, InitiatorRecord { browser_initiated, allowed });
        }
    }

    pub fn take_initiator(&self, req_id: u64) -> Option<InitiatorRecord> {
        (req_id != 0).then(|| self.initiators.lock().unwrap().take(req_id)).flatten()
    }

    /// Pure read-only translation of an internal `oc-preview://<grant_host>/...` URL into its
    /// clean display URL, or `None` if it fails scope/grant validation.
    pub fn compute_display_url(&self, raw_url: &str) -> Option<String> {
        if self.is_revoked() {
            return None;
        }
        let out = match &self.kind {
            PreviewKind::Local { root, document, home, .. } => {
                let (rel, suffix) = parse_preview_url(raw_url, &self.grant_host, cfg!(windows))?;
                if !preview_allowed(root, document, &rel, rel == *document, home.as_deref()) {
                    return None;
                }
                local_display_url(root, &rel, &suffix)
            }
            PreviewKind::Remote { root, session_prefix, document } => {
                let (rel, suffix) = parse_preview_url(raw_url, &self.grant_host, root_is_windows(root))?;
                if !preview_allowed(root, document, &rel, rel == *document, None) {
                    return None;
                }
                format!("{session_prefix}{}{suffix}", encode_rel_path(&rel))
            }
            PreviewKind::Artifact { artifact_id } => {
                artifact_resource(raw_url, &self.grant_host, artifact_id)?.0
            }
        };
        Some(out)
    }

    /// Translates an internal `oc-preview://<grant_host>/...` URL into its clean display URL
    /// (`file:///...`, `workspace://...`, or `artifact://...`) and caches it as `last_display`.
    /// Never returns `oc-preview://`.
    pub fn display_url(&self, raw_url: &str) -> Option<String> {
        let out = self.compute_display_url(raw_url)?;
        *self.last_display.lock().unwrap() = out.clone();
        Some(out)
    }

    /// Resolves `spec` to an internal `oc-preview://<grant_host>/...` URL when it stays strictly
    /// within this live grant's root and anchor document scope (preserving tab history without
    /// widening access or reusing the one-shot hidden-entry token).
    pub fn same_grant_url(&self, spec: &PreviewSpec) -> Option<String> {
        if self.is_revoked() {
            return None;
        }
        let same_root = |a: &str, b: &str| {
            let na = a.replace('\\', "/");
            let nb = b.replace('\\', "/");
            let ta = na.trim_end_matches('/');
            let tb = nb.trim_end_matches('/');
            if root_is_windows(a) { ta.eq_ignore_ascii_case(tb) } else { ta == tb }
        };
        match (&self.kind, spec) {
            (
                PreviewKind::Local { root, document, home, .. },
                PreviewSpec::Local { root: next_root, document: next_doc },
            ) if same_root(root, next_root) => {
                let doc = next_doc.replace('\\', "/").trim_start_matches('/').to_owned();
                if !preview_path_valid(&doc, cfg!(windows))
                    || !preview_allowed(root, document, &doc, false, home.as_deref())
                {
                    return None;
                }
                Some(preview_url(&self.grant_host, &doc, ""))
            }
            (
                PreviewKind::Remote { root, session_prefix, document },
                PreviewSpec::Remote { root: next_root, session_prefix: next_prefix, document: next_doc },
            ) if same_root(root, next_root) && session_prefix.eq_ignore_ascii_case(next_prefix) => {
                let doc = next_doc.replace('\\', "/").trim_start_matches('/').to_owned();
                if !preview_path_valid(&doc, root_is_windows(root))
                    || !preview_allowed(root, document, &doc, false, None)
                {
                    return None;
                }
                Some(preview_url(&self.grant_host, &doc, ""))
            }
            (
                PreviewKind::Artifact { artifact_id },
                PreviewSpec::Artifact { artifact_id: next_id, path },
            ) if artifact_id == next_id => {
                let clean = path.trim_start_matches('/');
                let encoded = if clean.is_empty() {
                    String::new()
                } else {
                    if !preview_path_valid(clean, true) {
                        return None;
                    }
                    encode_rel_path(clean)
                };
                Some(format!("{}://{}/{encoded}", scheme::PREVIEW_SCHEME, self.grant_host))
            }
            _ => None,
        }
    }

    /// Whether a main-frame navigation to `raw_url` is allowed to stay inside this preview tab.
    pub fn allows_main_navigation(&self, raw_url: &str) -> bool {
        !self.is_revoked()
            && (raw_url.trim().eq_ignore_ascii_case("about:blank")
                || self.compute_display_url(raw_url).is_some())
    }

    /// Whether a subframe inside this preview tab may navigate to `raw_url`.
    /// Artifacts allow only `about:blank` or same-grant `oc-preview://` (no `data:`/`blob:`);
    /// workspace previews allow `about:blank`, `about:srcdoc`, same-origin `blob:`, and same-grant
    /// `oc-preview://` (never `data:` subframes).
    pub fn allows_subframe_navigation(&self, raw_url: &str) -> bool {
        if self.is_revoked() {
            return false;
        }
        let t = raw_url.trim();
        if t.eq_ignore_ascii_case("about:blank") {
            return true;
        }
        if self.is_artifact() {
            return self.compute_display_url(t).is_some();
        }
        if t.eq_ignore_ascii_case("about:srcdoc")
            || starts_with_ascii_ci(t, &format!("blob:{}://{}/", scheme::PREVIEW_SCHEME, self.grant_host))
        {
            return true;
        }
        self.compute_display_url(t).is_some()
    }

    /// Sanitizes any URL reported by CEF (`on_address_change`, `on_load_error`, context menu, JS
    /// dialogs) so the internal random `oc-preview://<uuid>` origin (and the pre-init deferred
    /// `about:blank` placeholder) never escapes into `TabSnapshot` or overwrites the display URL.
    pub fn sanitize_reported_url(&self, raw_url: &str) -> String {
        if let Some(display) = self.display_url(raw_url) {
            return display;
        }
        let trimmed = raw_url.trim();
        let own = format!("{}://{}/", scheme::PREVIEW_SCHEME, self.grant_host);
        if trimmed.eq_ignore_ascii_case("about:blank") || starts_with_ascii_ci(trimmed, &own) {
            let last = self.last_display_url();
            if !last.is_empty() {
                return last;
            }
        }
        if is_preview_scheme(raw_url) || browser_policy::is_file_scheme(raw_url) {
            return "about:blank".into();
        }
        raw_url.to_owned()
    }
}

/// Engine-wide preview grant, bounded local I/O pool, & async proxy fetch registry.
pub struct PreviewRegistry {
    next_req_id: AtomicU64,
    proxies: Mutex<HashMap<u64, Arc<PendingProxy>>>,
    io: PreviewIoPool,
}

impl PreviewRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            next_req_id: AtomicU64::new(1),
            proxies: Mutex::new(HashMap::new()),
            io: PreviewIoPool::new(),
        })
    }

    pub fn io(&self) -> &PreviewIoPool {
        &self.io
    }

    /// Creates a new isolated grant from `spec`, pinning the local workspace root immediately.
    /// Returns `(grant, internal_oc_preview_url, initial_display_url)`.
    pub fn create_grant(
        &self,
        tab_id: u64,
        spec: PreviewSpec,
        home: Option<&str>,
    ) -> Result<(Arc<PreviewGrant>, String, String), &'static str> {
        let grant_host = random_grant_host()?;
        let (kind, internal, display) = match spec {
            PreviewSpec::Local { root, document } => {
                let doc = document.replace('\\', "/").trim_start_matches('/').to_owned();
                if !preview_path_valid(&doc, cfg!(windows)) || !preview_allowed(&root, &doc, &doc, true, home) {
                    return Err("browser.address.workspace");
                }
                let pin = handle_path::pin_root(&root, home).ok_or("browser.address.workspace")?;
                let internal = preview_url(&grant_host, &doc, "");
                let display = local_display_url(&root, &doc, "");
                (PreviewKind::Local { root, pin, document: doc, home: home.map(str::to_owned) }, internal, display)
            }
            PreviewSpec::Remote { root, session_prefix, document } => {
                let doc = document.replace('\\', "/").trim_start_matches('/').to_owned();
                let prefix = session_prefix.to_ascii_lowercase();
                if !prefix.starts_with("workspace://")
                    || !prefix.ends_with('/')
                    || !preview_path_valid(&doc, root_is_windows(&root))
                    || !preview_allowed(&root, &doc, &doc, true, None)
                {
                    return Err("browser.address.workspace");
                }
                let internal = preview_url(&grant_host, &doc, "");
                let display = format!("{prefix}{}", encode_rel_path(&doc));
                (PreviewKind::Remote { root, session_prefix: prefix, document: doc }, internal, display)
            }
            PreviewSpec::Artifact { artifact_id, path } => {
                if !is_valid_artifact_id(&artifact_id) {
                    return Err("browser.address.web");
                }
                let clean = path.trim_start_matches('/');
                let encoded = if clean.is_empty() {
                    String::new()
                } else {
                    if !preview_path_valid(clean, true) {
                        return Err("browser.address.web");
                    }
                    encode_rel_path(clean)
                };
                let internal = format!("{}://{grant_host}/{encoded}", scheme::PREVIEW_SCHEME);
                let display = format!("artifact://{artifact_id}/{encoded}");
                (PreviewKind::Artifact { artifact_id }, internal, display)
            }
        };
        Ok((PreviewGrant::new(tab_id, grant_host, kind, display.clone()), internal, display))
    }

    pub fn register_proxy(
        &self,
        tab_id: u64,
        grant: Arc<PreviewGrant>,
        out_tx: Output,
        head_only: bool,
        remote_rel: Option<String>,
        requested_range: Option<String>,
    ) -> Option<(u64, Arc<PendingProxy>)> {
        let mut map = self.proxies.lock().unwrap();
        if map.len() >= MAX_PROXIES_GLOBAL
            || map.values().filter(|p| p.tab_id == tab_id).count() >= MAX_PROXIES_PER_TAB
        {
            return None;
        }
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let proxy =
            PendingProxy::new(req_id, tab_id, grant, out_tx, head_only, remote_rel, requested_range);
        map.insert(req_id, proxy.clone());
        Some((req_id, proxy))
    }

    pub fn remove_proxy(&self, req_id: u64) {
        self.proxies.lock().unwrap().remove(&req_id);
    }

    pub fn cancel_tab_proxies(&self, tab_id: u64) {
        let victims: Vec<Arc<PendingProxy>> = {
            let mut map = self.proxies.lock().unwrap();
            let ids: Vec<u64> =
                map.iter().filter_map(|(&id, p)| (p.tab_id == tab_id).then_some(id)).collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        };
        for p in victims { p.cancel(); }
    }

    pub fn cancel_all_proxies(&self) {
        let victims: Vec<Arc<PendingProxy>> = {
            let mut map = self.proxies.lock().unwrap();
            map.drain().map(|(_, p)| p).collect()
        };
        for p in victims { p.cancel(); }
    }

    pub fn deliver_head(
        &self,
        req_id: u64,
        ok: bool,
        status: u16,
        mime: &str,
        content_length: Option<u64>,
        content_range: Option<String>,
    ) {
        let proxy = self.proxies.lock().unwrap().get(&req_id).cloned();
        if let Some(p) = proxy
            && p.deliver_head(ok, status, mime, content_length, content_range)
        {
            self.remove_proxy(req_id);
        }
    }

    pub fn deliver_chunk(&self, req_id: u64, data_b64: &str) {
        use base64::Engine as _;
        let proxy = self.proxies.lock().unwrap().get(&req_id).cloned();
        if let Some(p) = proxy {
            match base64::engine::general_purpose::STANDARD.decode(data_b64) {
                Ok(bytes) => {
                    if p.deliver_chunk(bytes) {
                        self.remove_proxy(req_id);
                    }
                }
                Err(_) => {
                    p.cancel();
                    self.remove_proxy(req_id);
                }
            }
        }
    }

    pub fn deliver_end(&self, req_id: u64, ok: bool) {
        let proxy = self.proxies.lock().unwrap().remove(&req_id);
        if let Some(p) = proxy {
            p.deliver_end(ok);
        }
    }
}

/// Generates a CSPRNG UUIDv4 grant hostname (122 random bits). Fails closed if OS CSPRNG fails.
fn random_grant_host() -> Result<String, &'static str> {
    let mut b = [0u8; 16];
    fill_os_random(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14],
        b[15],
    ))
}

#[cfg(windows)]
fn fill_os_random(out: &mut [u8]) -> Result<(), &'static str> {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    unsafe { BCryptGenRandom(None, out, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|_| "browser.context.unavailable")
}

#[cfg(unix)]
fn fill_os_random(out: &mut [u8]) -> Result<(), &'static str> {
    use std::io::Read as _;
    let mut f = std::fs::File::open("/dev/urandom").map_err(|_| "browser.context.unavailable")?;
    f.read_exact(out).map_err(|_| "browser.context.unavailable")
}
