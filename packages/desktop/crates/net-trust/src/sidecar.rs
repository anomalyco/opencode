//! Shared release-source, trust-policy, URL resolution, staging/trash cleanup, and stall-watched
//! HTTP download helpers for on-demand sidecar engines (`browser-pane` and `opencode-feature-office`).

use std::ffi::OsString;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::Duration;

/// How long a sidecar download may send no bytes before the connection counts as gone silent.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(25);
/// Longest wall-clock time one HTTP connection may carry a sidecar archive body.
pub const BODY_LIMIT: Duration = Duration::from_secs(60 * 60);
/// Maximum sidecar release-index manifest size read into memory (1 MiB).
pub const MAX_INDEX_BYTES: u64 = 1 << 20;

static TRASH_SEQ: AtomicU64 = AtomicU64::new(1);

/// How a sidecar archive earns its install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarTrust {
    Local,
    Sha256(Vec<String>),
    Publisher(String),
}

impl SidecarTrust {
    /// Parses a `local`, `sha256:<hex>[,<hex>...]`, or `publisher:<name>` trust rule.
    pub fn parse(rule: &str) -> Option<Self> {
        let rule = rule.trim();
        if rule == "local" {
            return Some(Self::Local);
        }
        if let Some(hashes) = rule.strip_prefix("sha256:") {
            let list: Vec<String> = hashes.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| h.len() == 64).collect();
            return (!list.is_empty()).then_some(Self::Sha256(list));
        }
        rule.strip_prefix("publisher:").map(str::trim).filter(|p| !p.is_empty()).map(|p| Self::Publisher(p.to_owned()))
    }

    /// Formats the on-disk `trust` marker written into an installed version directory.
    pub fn marker(&self, sha256: &str) -> String {
        match self {
            Self::Local => "local".to_owned(),
            Self::Sha256(_) => format!("sha256:{sha256}"),
            Self::Publisher(name) => format!("publisher:{name}"),
        }
    }

    /// Whether an on-disk `trust` marker satisfies this build's trust rule.
    pub fn accepts_marker(&self, marker: Option<&str>) -> bool {
        match (marker.map(str::trim), self) {
            (_, Self::Local) => true,
            (None, _) => false,
            (Some(m), Self::Sha256(allowed)) => m.strip_prefix("sha256:").is_some_and(|h| allowed.iter().any(|a| a == h)),
            (Some(m), Self::Publisher(name)) => {
                m.strip_prefix("publisher:").is_some_and(|actual| publisher_marker_matches(actual, name.as_str()))
            }
        }
    }

    /// Whether the trust marker file `marker_name` inside `dir` satisfies this build's trust rule.
    pub fn accepts_dir(&self, dir: &Path, marker_name: &str) -> bool {
        let marker = std::fs::read_to_string(dir.join(marker_name)).ok();
        self.accepts_marker(marker.as_deref())
    }

    /// Normalizes `raw_sha256` to lowercase and verifies 64 ASCII hex digits plus trust rules.
    pub fn validate_sha256(&self, raw_sha256: &str) -> Option<String> {
        let sha256 = raw_sha256.to_ascii_lowercase();
        let valid = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        let allowed = !matches!(self, Self::Sha256(list) if !list.contains(&sha256));
        (valid && allowed).then_some(sha256)
    }

    /// Whether `url` is permitted (`local`: loopback/`file:` only; pinned hash/publisher: `https://` or local).
    pub fn allows_url(&self, url: &str) -> bool {
        match self {
            Self::Local => is_local_source(url),
            Self::Sha256(_) | Self::Publisher(_) => url.starts_with("https://") || is_local_source(url),
        }
    }
}

/// Matches an on-disk Windows publisher marker against the configured rule, accepting both Anomaly
/// Innovations publisher CNs (kept in sync with `crates/authenticode/src/lib.rs::publisher_matches`)
/// so certificate rotation never invalidates an already-verified engine on disk.
#[cfg(windows)]
fn publisher_marker_matches(actual: &str, expected: &str) -> bool {
    const ACCEPTED: &[&str] = &[
        "Anomaly Innovations, Inc https://anoma.ly/",
        "Anomaly Innovations, Inc",
    ];
    actual == expected || (ACCEPTED.contains(&expected) && ACCEPTED.contains(&actual))
}

#[cfg(not(windows))]
fn publisher_marker_matches(actual: &str, expected: &str) -> bool {
    actual == expected
}

/// Reads a non-empty environment override in debug builds only so release builds never bypass trust.
pub fn debug_env_os(name: &str) -> Option<OsString> {
    cfg!(debug_assertions).then(|| std::env::var_os(name)).flatten().filter(|v| !v.is_empty())
}

/// Reads a UTF-8 environment override (including empty string) in debug builds only.
pub fn debug_env_string(name: &str) -> Option<String> {
    cfg!(debug_assertions).then(|| std::env::var_os(name)).flatten().and_then(|v| v.into_string().ok())
}

/// Parses a three-part dotted version string (`X.Y.Z`).
pub fn parse_three_part_version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.trim().split('.').map(|p| p.parse::<u32>().ok());
    let ver = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(ver)
}

/// Whether `url` is a `file:` URL or plain `http://` targeting loopback.
pub fn is_local_source(url: &str) -> bool {
    if url.starts_with("file:") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    let host = host.rsplit_once(':').filter(|(h, port)| !h.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// Whether `url` targets a `file:` path or a loopback/unspecified host (`localhost`, `*.localhost`,
/// `127.0.0.0/8`, `0.0.0.0`, `[::1]`, `[::]`) over either `http://` or `https://`.
pub fn is_loopback_or_local_url(url: &str) -> bool {
    if url.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
        return true;
    }
    let rest = if url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        &url[7..]
    } else if url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        &url[8..]
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.find(']').map_or(host_port, |end| &host_port[..=end + 1])
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    let h = host.trim_end_matches('.');
    h.eq_ignore_ascii_case("localhost")
        || (h.len() > 10 && h.as_bytes()[h.len() - 10..].eq_ignore_ascii_case(b".localhost"))
        || h.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
        || h.strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.parse::<std::net::Ipv6Addr>().ok())
            .is_some_and(|ip| {
                ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
            })
}

/// True when `s` begins with a valid RFC 3986 scheme (`ALPHA *(ALPHA / DIGIT / "+" / "-" / ".") ":"`).
fn has_rfc3986_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else { return false };
    let mut b = scheme.bytes();
    b.next().is_some_and(|c| c.is_ascii_alphabetic())
        && b.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
}

/// Normalizes `.` and `..` path segments per RFC 3986 §5.2.4.
fn remove_dot_segments(mut input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    while !input.is_empty() {
        if let Some(rest) = input.strip_prefix("../").or_else(|| input.strip_prefix("./")) {
            input = rest;
        } else if input.starts_with("/./") {
            input = &input[2..];
        } else if input == "/." {
            input = "/";
        } else if input.starts_with("/../") || input == "/.." {
            input = if input == "/.." { "/" } else { &input[3..] };
            out.truncate(out.rfind('/').unwrap_or(0));
        } else if input == "." || input == ".." {
            input = "";
        } else {
            let start = usize::from(input.starts_with('/'));
            let end = input[start..].find('/').map_or(input.len(), |i| start + i);
            out.push_str(&input[..end]);
            input = &input[end..];
        }
    }
    out
}

/// Resolves a manifest entry or redirect `Location` (`url`) against `index` per RFC 3986
/// (strict scheme check, protocol-relative `//`, root-relative `/`, query-only `?`,
/// fragment-only `#`, directory-relative paths, and `.`/`..` segment normalization).
pub fn resolve_relative_url(index: &str, url: &str) -> String {
    if has_rfc3986_scheme(url) {
        return url.to_owned();
    }
    let no_frag = index.split('#').next().unwrap_or(index);
    if url.is_empty() {
        return no_frag.to_owned();
    }
    if url.starts_with('#') {
        return [no_frag, url].concat();
    }
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    if url.starts_with('?') {
        return [no_query, url].concat();
    }
    if let Some(rest) = url.strip_prefix("//") {
        let Some((scheme, _)) = no_query.split_once("://") else { return url.to_owned() };
        let (auth_path, suffix) = rest.split_at(rest.find(['?', '#']).unwrap_or(rest.len()));
        if let Some(slash) = auth_path.find('/') {
            let (auth, path) = auth_path.split_at(slash);
            return [scheme, "://", auth, &remove_dot_segments(path), suffix].concat();
        }
        return [scheme, "://", rest].concat();
    }
    let (rel_path, suffix) = url.split_at(url.find(['?', '#']).unwrap_or(url.len()));
    let origin_end = no_query.find("://").map_or(0, |i| i + 3);
    let (origin, base_path) = no_query[origin_end..]
        .find('/')
        .map_or((no_query, ""), |slash| no_query.split_at(origin_end + slash));
    let merged = if rel_path.starts_with('/') {
        rel_path.to_owned()
    } else if let Some(slash) = base_path.rfind('/') {
        [&base_path[..=slash], rel_path].concat()
    } else {
        ["/", rel_path].concat()
    };
    [origin, &remove_dot_segments(&merged), suffix].concat()
}

/// Extracts the local filesystem path from a `file:` URL, decoding `%XX` sequences.
pub fn local_file_url_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file:")?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let rest = if cfg!(windows) { rest.strip_prefix('/').filter(|r| r.as_bytes().get(1) == Some(&b':')).unwrap_or(rest) } else { rest };
    Some(PathBuf::from(percent_decode(rest)))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Host (and optional port) component of `url`, used in user-facing fault reports.
pub fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default().to_owned()
}

/// True when `path` itself is a symlink or (on Windows) any reparse point such as a junction.
pub fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    false
}

/// True when any path in `paths` is a symlink or Windows reparse point.
pub fn any_reparse_or_symlink(paths: &[&Path]) -> bool {
    paths.iter().any(|p| is_reparse_or_symlink(p))
}

/// True when `path` is a regular file and not a symlink or Windows reparse point.
pub fn is_plain_file(path: &Path) -> bool {
    !is_reparse_or_symlink(path) && path.is_file()
}

/// Whether an I/O write error indicates a full disk or exceeded quota.
pub fn is_storage_full(err: &std::io::Error) -> bool {
    // ERROR_HANDLE_DISK_FULL (39), ERROR_DISK_FULL (112); ENOSPC (28), EDQUOT (69 macOS / 122 Linux).
    #[cfg(windows)]
    let full = matches!(err.raw_os_error(), Some(39 | 112));
    #[cfg(target_os = "macos")]
    let full = matches!(err.raw_os_error(), Some(28 | 69));
    #[cfg(target_os = "linux")]
    let full = matches!(err.raw_os_error(), Some(28 | 122));
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let full = false;
    full || err.kind() == ErrorKind::StorageFull
}

/// Lists direct child entries in `root` whose UTF-8 file name parses via `parse`.
pub fn scan_dir_versions<T>(root: &Path, parse: impl Fn(&str) -> Option<T>) -> Vec<T> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    entries.flatten().filter_map(|e| e.file_name().to_str().and_then(&parse)).collect()
}

/// Versions in `versions` eligible for removal while retaining `keep`, anything newer than `keep`,
/// and the newest installed version of every other revision.
pub fn removable_versions<V: Copy + Ord>(versions: &[V], keep: V, rev: impl Fn(V) -> u32) -> Vec<V> {
    let keep_rev = rev(keep);
    versions
        .iter()
        .copied()
        .filter(|&v| {
            let r = rev(v);
            v < keep && (r == keep_rev || versions.iter().copied().filter(|&o| rev(o) == r).max() != Some(v))
        })
        .collect()
}

/// Moves `dir` aside to `root/.<name>.old-<pid>-<seq>` and deletes it. Windows refuses the rename
/// while files inside are open, leaving any running sidecar intact.
pub fn move_dir_to_trash(root: &Path, dir: &Path, name: &str) {
    let seq = TRASH_SEQ.fetch_add(1, Ordering::Relaxed);
    let trash = root.join(format!(".{name}.old-{}-{seq}", std::process::id()));
    if std::fs::rename(dir, &trash).is_ok() {
        std::fs::remove_dir_all(&trash).ok();
    }
}

/// Removes `root/<name>` safely without following symlinks or Windows junctions.
pub fn discard_dir_to_trash(root: &Path, name: &str) {
    let dir = root.join(name);
    let Ok(meta) = std::fs::symlink_metadata(&dir) else { return };
    if is_reparse_or_symlink(&dir) {
        return;
    }
    if !meta.is_dir() {
        std::fs::remove_file(&dir).ok();
        return;
    }
    move_dir_to_trash(root, &dir, name);
}

/// Removes dead `.<ver>.staging-<pid>-<seq>` and `.<ver>.old-<pid>[-<seq>]` folders under `root`
/// whose owning process has exited. Never follows symlinks or Windows junctions.
pub fn sweep_dead_staging_dirs(root: &Path, valid_ver: impl Fn(&str) -> bool, pid_alive: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let pid = name.strip_prefix('.').and_then(|name| {
            let (ver, pid) = if let Some((ver, rest)) = name.split_once(".staging-") {
                let (pid, seq) = rest.split_once('-')?;
                seq.parse::<u64>().ok()?;
                (ver, pid)
            } else {
                let (ver, rest) = name.split_once(".old-")?;
                let pid = match rest.split_once('-') {
                    Some((pid, seq)) => {
                        seq.parse::<u64>().ok()?;
                        pid
                    }
                    None => rest,
                };
                (ver, pid)
            };
            valid_ver(ver).then_some(())?;
            pid.parse::<u32>().ok()
        });
        if pid.is_some_and(|pid| pid != std::process::id() && !pid_alive(pid)) {
            let path = entry.path();
            if !is_reparse_or_symlink(&path) {
                std::fs::remove_dir_all(path).ok();
            }
        }
    }
}

/// Removes stale partial downloads (`.<ver>-<16 hex>.part`) older than `max_age` under `root`.
/// Holds an exclusive file lock while unlinking so active downloads in other processes stay safe,
/// and never follows symlinks or Windows junctions.
pub fn sweep_stale_part_files(root: &Path, max_age: Duration, valid_ver: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .and_then(|name| name.strip_prefix('.')?.strip_suffix(".part")?.rsplit_once('-'))
            .is_some_and(|(ver, hash)| {
                valid_ver(ver) && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
            });
        let path = entry.path();
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= max_age));
        if !ours || !stale || is_reparse_or_symlink(&path) {
            continue;
        }
        let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(&path) else { continue };
        // Removed while the lock is held, so no download starts on it in between.
        if file.try_lock().is_ok() {
            std::fs::remove_file(&path).ok();
        }
    }
}

/// HTTP statuses that mean a proxy, filter, or server refused the download.
pub fn blocked_http_status(code: u16) -> bool {
    matches!(code, 401 | 403 | 407 | 451)
}

/// Builds a shared-TLS `ureq::Agent` with external buffers for streaming sidecar archives.
pub fn sidecar_body_agent(timeout: Duration, body_limit: Duration) -> ureq::Agent {
    crate::build_agent(
        crate::with_external_buffers(crate::agent_config())
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_recv_body(Some(body_limit))
            .build(),
    )
}

/// Builds a shared-TLS `ureq::Agent` for streaming sidecar archives with manual redirect
/// validation (`max_redirects(0)`, `http_status_as_error(false)`).
pub fn sidecar_checked_body_agent(timeout: Duration, body_limit: Duration) -> ureq::Agent {
    crate::build_agent(
        crate::with_external_buffers(crate::agent_config())
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_recv_body(Some(body_limit))
            .build(),
    )
}

/// Builds a shared-TLS `ureq::Agent` for small sidecar release manifests with a whole-request
/// `timeout_global` ceiling so connect + headers + body stay strictly within `timeout`.
pub fn sidecar_index_agent(timeout: Duration) -> ureq::Agent {
    crate::build_agent(
        crate::with_external_buffers(crate::agent_config())
            .timeout_global(Some(timeout))
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_recv_body(Some(timeout))
            .build(),
    )
}

/// Why a sidecar host could not be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetReason { NotFound, Refused, TimedOut, Secure, Proxy, Other }

/// Thin-boxed classified HTTP or transport failure from a sidecar request (`8 B` on 64-bit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestError(Box<RequestErrorKind>);

/// Classification payload carried inside [`RequestError`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestErrorKind {
    Blocked { host: String, status: u16 },
    Server { host: String, status: u16 },
    Unreachable { host: String, why: NetReason },
}

impl RequestError {
    #[cold]
    #[inline(never)]
    pub fn blocked(host: String, status: u16) -> Self {
        Self(Box::new(RequestErrorKind::Blocked { host, status }))
    }

    #[cold]
    #[inline(never)]
    pub fn server(host: String, status: u16) -> Self {
        Self(Box::new(RequestErrorKind::Server { host, status }))
    }

    #[cold]
    #[inline(never)]
    pub fn unreachable(host: String, why: NetReason) -> Self {
        Self(Box::new(RequestErrorKind::Unreachable { host, why }))
    }

    #[inline]
    pub fn kind(&self) -> &RequestErrorKind {
        &self.0
    }

    #[inline]
    pub fn into_kind(self) -> RequestErrorKind {
        *self.0
    }
}

/// Classifies a `ureq::Error` into a blocked status, server error status, or network reason.
#[cold]
pub fn classify_request_error(url: &str, err: ureq::Error) -> RequestError {
    let host = url_host(url);
    let why = match err {
        ureq::Error::StatusCode(status) if blocked_http_status(status) => return RequestError::blocked(host, status),
        ureq::Error::StatusCode(status) => return RequestError::server(host, status),
        ureq::Error::Io(e) => return classify_io_error(url, &e),
        ureq::Error::HostNotFound => NetReason::NotFound,
        ureq::Error::ConnectionFailed => NetReason::Refused,
        ureq::Error::Timeout(_) => NetReason::TimedOut,
        ureq::Error::Tls(_) | ureq::Error::Pem(_) | ureq::Error::Rustls(_) | ureq::Error::BadUri(_) => NetReason::Secure,
        ureq::Error::ConnectProxyFailed(_) | ureq::Error::InvalidProxyUrl => NetReason::Proxy,
        _ => NetReason::Other,
    };
    RequestError::unreachable(host, why)
}

/// Classifies a socket/transport `std::io::Error` into an unreachable `RequestError`.
#[cold]
pub fn classify_io_error(url: &str, err: &std::io::Error) -> RequestError {
    // WSAHOST_NOT_FOUND, WSATRY_AGAIN, WSANO_DATA: the name didn't resolve.
    if cfg!(windows) && matches!(err.raw_os_error(), Some(11001 | 11002 | 11004)) {
        return RequestError::unreachable(url_host(url), NetReason::NotFound);
    }
    let why = match err.kind() {
        ErrorKind::ConnectionRefused => NetReason::Refused,
        ErrorKind::TimedOut => NetReason::TimedOut,
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable | ErrorKind::NetworkDown => NetReason::NotFound,
        _ => NetReason::Other,
    };
    RequestError::unreachable(url_host(url), why)
}

/// Failure from [`fetch_small`], with cold transport payloads boxed (`16 B` on 64-bit).
pub enum SmallFetchError {
    FileNotFound,
    Request(Box<ureq::Error>),
    Io(Box<std::io::Error>),
}

impl SmallFetchError {
    #[cold]
    #[inline(never)]
    fn request(err: ureq::Error) -> Self {
        Self::Request(Box::new(err))
    }

    #[cold]
    #[inline(never)]
    fn io(err: std::io::Error) -> Self {
        Self::Io(Box::new(err))
    }
}

/// Maximum number of HTTP redirects followed when fetching a sidecar release manifest.
pub const MAX_INDEX_REDIRECTS: usize = 5;

/// Failure from [`fetch_small_checked`], with cold transport payloads boxed (`16 B` on 64-bit).
pub enum CheckedFetchError {
    FileNotFound,
    Untrusted,
    Request(Box<ureq::Error>),
    Io(Box<std::io::Error>),
}

impl CheckedFetchError {
    #[cold]
    #[inline(never)]
    fn request(err: ureq::Error) -> Self {
        Self::Request(Box::new(err))
    }

    #[cold]
    #[inline(never)]
    fn io(err: std::io::Error) -> Self {
        Self::Io(Box::new(err))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<RequestError>() == 8);
    assert!(std::mem::size_of::<SmallFetchError>() == 16);
    assert!(std::mem::size_of::<CheckedFetchError>() == 16);
};

/// Reads a small manifest (`<= MAX_INDEX_BYTES`) from a `file:` URL or over HTTP via `make_agent`.
pub fn fetch_small(url: &str, make_agent: impl FnOnce() -> ureq::Agent) -> Result<Vec<u8>, SmallFetchError> {
    let mut body = Vec::new();
    if let Some(path) = local_file_url_path(url) {
        std::fs::File::open(path).and_then(|f| f.take(MAX_INDEX_BYTES).read_to_end(&mut body)).map_err(|_| SmallFetchError::FileNotFound)?;
        return Ok(body);
    }
    let mut resp = make_agent().get(url).call().map_err(SmallFetchError::request)?;
    resp.body_mut().as_reader().take(MAX_INDEX_BYTES).read_to_end(&mut body).map_err(SmallFetchError::io)?;
    Ok(body)
}

const SIDECAR_USER_AGENT: &str = "OpenCode";

/// Resolves redirect `location` against `current` and validates it against `trust`, rejecting
/// `file:` targets, any consecutive remote→local hop, or disallowed schemes.
fn validate_redirect_target(current: &str, location: &str, trust: &SidecarTrust) -> Option<String> {
    let next = resolve_relative_url(current, location);
    if next.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"))
        || (!is_loopback_or_local_url(current) && is_loopback_or_local_url(&next))
        || !trust.allows_url(&next)
    {
        return None;
    }
    Some(next)
}

fn get_checked_hops(
    agent: &ureq::Agent, url: &str, from: u64, deadline: Option<std::time::Instant>, trust: &SidecarTrust,
) -> Result<(String, ureq::http::Response<ureq::Body>), CheckedFetchError> {
    if !trust.allows_url(url) { return Err(CheckedFetchError::Untrusted); }
    let mut current = url.to_owned();
    for hop in 0..=MAX_INDEX_REDIRECTS {
        let mut req = agent.get(&current).header("User-Agent", SIDECAR_USER_AGENT);
        if from > 0 { req = req.header("Range", format!("bytes={from}-")); }
        if let Some(limit) = deadline {
            let Some(rem) = limit.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero()) else {
                return Err(CheckedFetchError::io(std::io::Error::new(ErrorKind::TimedOut, "sidecar manifest fetch timed out")));
            };
            req = req.config().timeout_global(Some(rem)).build();
        }
        let resp = req.call().map_err(CheckedFetchError::request)?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = (hop < MAX_INDEX_REDIRECTS)
                .then(|| resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty()))
                .flatten();
            let Some(loc) = loc else { return Err(CheckedFetchError::request(ureq::Error::StatusCode(status))); };
            let Some(next) = validate_redirect_target(&current, loc, trust) else { return Err(CheckedFetchError::Untrusted); };
            current = next;
            continue;
        }
        if !(200..300).contains(&status) { return Err(CheckedFetchError::request(ureq::Error::StatusCode(status))); }
        return Ok((current, resp));
    }
    Err(CheckedFetchError::Untrusted)
}

/// Reads a small manifest (`<= MAX_INDEX_BYTES`) under one shared `timeout` ceiling with manual
/// redirect handling (`max_redirects(0)`, up to [`MAX_INDEX_REDIRECTS`] hops), validating every
/// consecutive redirect hop against `trust` and returning `(final_url, bytes)`.
pub fn fetch_small_checked(url: &str, timeout: Duration, trust: &SidecarTrust) -> Result<(String, Vec<u8>), CheckedFetchError> {
    if !trust.allows_url(url) { return Err(CheckedFetchError::Untrusted); }
    let mut body = Vec::new();
    if let Some(path) = local_file_url_path(url) {
        std::fs::File::open(path).and_then(|f| f.take(MAX_INDEX_BYTES).read_to_end(&mut body)).map_err(|_| CheckedFetchError::FileNotFound)?;
        return Ok((url.to_owned(), body));
    }
    let agent = crate::build_agent(
        crate::with_external_buffers(crate::agent_config())
            .max_redirects(0).http_status_as_error(false)
            .timeout_global(Some(timeout)).timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout)).timeout_recv_body(Some(timeout))
            .build(),
    );
    let (final_url, mut resp) = get_checked_hops(&agent, url, 0, Some(std::time::Instant::now() + timeout), trust)?;
    resp.body_mut().as_reader().take(MAX_INDEX_BYTES).read_to_end(&mut body).map_err(CheckedFetchError::io)?;
    Ok((final_url, body))
}

/// Issues a `GET` for `url`, attaching `Range: bytes={from}-` when `from > 0`.
pub fn get_from(agent: &ureq::Agent, url: &str, from: u64) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let mut req = agent.get(url);
    if from > 0 { req = req.header("Range", format!("bytes={from}-")); }
    req.call()
}

/// Issues a `GET` for `url` (forwarding `Range: bytes={from}-` when `from > 0` and `User-Agent`
/// across hops) using a `max_redirects(0)` + `http_status_as_error(false)` `agent`, validating
/// up to [`MAX_INDEX_REDIRECTS`] consecutive redirect hops against `trust`.
pub fn get_from_checked(agent: &ureq::Agent, url: &str, from: u64, trust: &SidecarTrust) -> Result<ureq::http::Response<ureq::Body>, CheckedFetchError> {
    get_checked_hops(agent, url, from, None, trust).map(|(_, resp)| resp)
}

/// Parses `<start>` from a `Content-Range: bytes <start>-<end>/<total>` response header.
pub fn content_range_start(resp: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    resp.headers().get("content-range").and_then(|v| v.to_str().ok()).and_then(|r| r.strip_prefix("bytes ")?.split('-').next()?.parse().ok())
}

/// One chunk outcome from [`WatchedReader::next_chunk`].
pub enum ReadChunk { Bytes(Vec<u8>), Eof, Timeout, Error(Option<std::io::Error>) }

/// One slice outcome from [`WatchedReader::read_slice`].
pub enum ReadSlice { Bytes(usize), Silent(Duration), Failed }

/// Explicit reader stream state: active channel with buffered slice or EOF-terminated.
enum ReaderState {
    Open { chunks: Receiver<std::io::Result<Vec<u8>>>, held: Vec<u8>, at: usize, silent: Duration },
    Ended,
}

/// Reads an HTTP body on a dedicated thread over a bounded 4-slot queue for per-read stall checks.
pub struct WatchedReader {
    state: ReaderState,
}

impl WatchedReader {
    /// Spawns a reader thread named `thread_name`, invoking `on_before_read` before each 64 KiB read.
    pub fn spawn(thread_name: &str, mut reader: Box<dyn Read + Send>, mut on_before_read: impl FnMut() + Send + 'static) -> std::io::Result<Self> {
        let (tx, chunks) = sync_channel(4);
        std::thread::Builder::new().name(thread_name.into()).spawn(move || loop {
            on_before_read();
            let mut chunk = vec![0u8; 64 * 1024];
            match reader.read(&mut chunk) {
                Ok(n) => {
                    chunk.truncate(n);
                    if tx.send(Ok(chunk)).is_err() || n == 0 { break; }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(err) => { tx.send(Err(err)).ok(); break; }
            }
        })?;
        Ok(Self { state: ReaderState::Open { chunks, held: Vec::new(), at: 0, silent: Duration::ZERO } })
    }

    /// Waits up to `wait` for the next whole chunk from the reader thread.
    pub fn next_chunk(&mut self, wait: Duration) -> ReadChunk {
        let ReaderState::Open { chunks, silent, .. } = &mut self.state else {
            return ReadChunk::Eof;
        };
        match chunks.recv_timeout(wait) {
            Ok(Ok(chunk)) if chunk.is_empty() => { self.state = ReaderState::Ended; ReadChunk::Eof }
            Ok(Ok(chunk)) => { *silent = Duration::ZERO; ReadChunk::Bytes(chunk) }
            Ok(Err(e)) => ReadChunk::Error(Some(e)),
            Err(RecvTimeoutError::Disconnected) => ReadChunk::Error(None),
            Err(RecvTimeoutError::Timeout) => { *silent += wait; ReadChunk::Timeout }
        }
    }

    /// Fills `buf` from buffered or newly arrived bytes, waiting at most `wait`.
    pub fn read_slice(&mut self, buf: &mut [u8], wait: Duration) -> ReadSlice {
        if let ReaderState::Open { held, at, .. } = &self.state
            && *at == held.len()
        {
            match self.next_chunk(wait) {
                ReadChunk::Bytes(chunk) => {
                    if let ReaderState::Open { held, at, .. } = &mut self.state {
                        *held = chunk;
                        *at = 0;
                    }
                }
                ReadChunk::Eof => return ReadSlice::Bytes(0),
                ReadChunk::Timeout => {
                    let silent = match &self.state { ReaderState::Open { silent, .. } => *silent, ReaderState::Ended => Duration::ZERO };
                    return ReadSlice::Silent(silent);
                }
                ReadChunk::Error(_) => return ReadSlice::Failed,
            }
        }
        let ReaderState::Open { held, at, .. } = &mut self.state else { return ReadSlice::Bytes(0) };
        let n = buf.len().min(held.len() - *at);
        buf[..n].copy_from_slice(&held[*at..*at + n]);
        *at += n;
        ReadSlice::Bytes(n)
    }
}
