//! Session exports and byte-preserving file downloads saved to the Downloads folder.

use std::borrow::Cow;
use std::fmt;

use serde_json::Value;

use crate::wire_error::WireError;

/// Maximum size of a user-initiated file download (`2 GiB` native, streamed directly to disk;
/// `64 MiB` `wasm32`, buffered in browser memory for `Blob` creation).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_DOWNLOAD_BYTES: u64 = 2 << 30;
/// Maximum size of a user-initiated file download (`64 MiB` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub const MAX_DOWNLOAD_BYTES: u64 = 64 << 20;

/// Failure saving a downloaded file: either an HTTP/server error or a local filesystem error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadError {
    Wire(WireError),
    Local(String),
}

impl From<String> for DownloadError {
    fn from(message: String) -> Self {
        Self::Local(message)
    }
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wire(err) => err.fmt(f),
            Self::Local(msg) => f.write_str(msg),
        }
    }
}

/// `sessionExportFilename`: the title (or slug, or id) lowercased, runs of anything but
/// letters, digits, `_` and `-` as one `-`, trimmed of `-`, plus `.json`.
pub fn export_filename(info: &Value, id: &str) -> String {
    export_filename_with_ext(info, id, "json")
}

/// [`export_filename`] with `ext` as its extension instead of `json`.
pub fn export_filename_with_ext(info: &Value, id: &str, ext: &str) -> String {
    let name = ["title", "slug"]
        .iter()
        .filter_map(|k| info[*k].as_str())
        .find(|s| !s.is_empty())
        .unwrap_or(id);
    // ASCII titles skip the Unicode lowercase copy: `to_ascii_lowercase` per char is identical for
    // them, and a no-op on `to_lowercase`'s output otherwise.
    let lower = if name.is_ascii() {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(name.to_lowercase())
    };
    let mut clean = String::with_capacity(lower.len().min(250));
    let mut replacing = false;
    for c in lower.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            clean.push(c);
            replacing = false;
        } else if !replacing {
            clean.push('-');
            replacing = true;
        }
        if clean.len() == 250 {
            break;
        }
    }
    let clean = clean.trim_matches('-');
    [if clean.is_empty() { id } else { clean }, ".", ext].concat()
}

#[cfg(not(target_arch = "wasm32"))]
static DOWNLOADS: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();

/// Where ordinary file downloads go, set once at startup. Session export uses a save dialog.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_download_dir(dir: Option<std::path::PathBuf>) {
    DOWNLOADS.set(dir).ok();
}
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn set_download_dir(_dir: Option<std::path::PathBuf>) {}

/// Validates that `name` is a single safe filename with no directory separators, traversal,
/// drive letters, controls/bidi, or Windows reserved device stems.
fn safe_download_filename(name: &str) -> Result<&str, String> {
    if name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':', '\0', '<', '>', '"', '|', '?', '*'])
        || name.ends_with(['.', ' '])
        || name.chars().any(|c| {
            let n = c as u32;
            c.is_control()
                || matches!(
                    n,
                    0x7f..=0x9f
                        | 0x061c
                        | 0x200b..=0x200f
                        | 0x202a..=0x202e
                        | 0x2060
                        | 0x2066..=0x2069
                        | 0xfeff
                )
        })
    {
        return Err("Refusing unsafe download filename".to_owned());
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "COM\u{00b9}"
            | "COM\u{00b2}"
            | "COM\u{00b3}"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "LPT\u{00b9}"
            | "LPT\u{00b2}"
            | "LPT\u{00b3}"
    ) {
        return Err("Refusing reserved device filename".to_owned());
    }
    Ok(name)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%XX` byte escapes into Latin-1 code points solely to inspect ASCII control/separator
/// characters (`\0`, `/`, `\`, `.`) without colliding with non-ASCII UTF-8 bytes (`>= 0x80`).
fn decode_percent_ascii(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push(char::from((hi << 4) | lo));
            i += 3;
        } else {
            out.push(char::from(bytes[i]));
            i += 1;
        }
    }
    out
}

fn has_unsafe_segments(decoded: &str) -> bool {
    decoded.contains('\0')
        || decoded
            .split(['/', '\\'])
            .any(|seg| seg == "." || seg == "..")
}

/// Rejects non-relative routes, protocol-relative URLs, NULs, raw backslashes, and unresolved
/// `.` or `..` segments (including percent-encoded forms) in the route path and machine `path=`.
fn is_safe_download_route(route: &str) -> bool {
    if !route.starts_with('/') || route.starts_with("//") || route.contains(['\0', '\\']) {
        return false;
    }
    let (path_part, query) = route
        .split_once('?')
        .map_or((route.split('#').next().unwrap_or(route), ""), |(p, q)| {
            (p, q.split('#').next().unwrap_or(q))
        });
    if has_unsafe_segments(&decode_percent_ascii(path_part)) {
        return false;
    }
    if path_part == "/api/experimental/machine/file/read" {
        for pair in query.split('&') {
            if let Some(val) = pair.strip_prefix("path=")
                && has_unsafe_segments(&decode_percent_ascii(val))
            {
                return false;
            }
        }
    }
    true
}

pub(super) fn unexpected_download_status(status: u16) -> String {
    match status {
        204 => "an empty response (204)".to_owned(),
        206 => "unexpected partial content".to_owned(),
        200..=299 => format!("an unexpected status ({status})"),
        _ => "an informational answer".to_owned(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
const DOWNLOAD_STREAM_CHUNK_BYTES: usize = 64 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_DOWNLOAD_COLLISIONS: u32 = 10_000;

#[cfg(not(target_arch = "wasm32"))]
struct PartFile(Option<std::path::PathBuf>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PartFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            std::fs::remove_file(path).ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_download_target(name: &str) -> Result<(&'static std::path::Path, &str), String> {
    let safe_name = safe_download_filename(name)?;
    let dir = DOWNLOADS
        .get()
        .and_then(Option::as_deref)
        .ok_or("No Downloads folder")?;
    let mut comps = std::path::Path::new(safe_name).components();
    if !matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        return Err("Refusing unsafe download filename".to_owned());
    }
    Ok((dir, safe_name))
}

#[cfg(not(target_arch = "wasm32"))]
fn create_part_file(dir: &std::path::Path) -> std::io::Result<(PartFile, std::fs::File)> {
    let mut opts = std::fs::OpenOptions::new();
    // Open read+write so the atomic `create_new` copy fallback can seek and copy from the same
    // handle without reopening the staging file by pathname.
    opts.read(true).write(true).create_new(true);
    for _ in 0..64 {
        let token = super::media::random_hex_128()?;
        let path = dir.join(format!(".opencode-download-{token}.part"));
        match opts.open(&path) {
            Ok(file) => return Ok((PartFile(Some(path)), file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "failed to allocate unique download file",
    ))
}

#[cfg(not(target_arch = "wasm32"))]
fn floor_utf8(s: &str, max_bytes: usize) -> &str {
    let mut keep = s.len().min(max_bytes);
    while keep > 0 && !s.is_char_boundary(keep) {
        keep -= 1;
    }
    &s[..keep]
}

#[cfg(not(target_arch = "wasm32"))]
fn numbered_filename(safe_name: &str, n: u32) -> String {
    if n == 0 {
        return safe_name.to_owned();
    }
    let suffix = format!(" ({n})");
    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (safe_name, None),
    };
    let ext_len = ext.map_or(0, |e| e.len() + 1);
    if suffix.len() + ext_len >= 255 {
        let prefix = floor_utf8(safe_name, 255usize.saturating_sub(suffix.len()));
        return format!("{prefix}{suffix}");
    }
    let prefix = floor_utf8(stem, 255 - suffix.len() - ext_len);
    match ext {
        Some(e) => format!("{prefix}{suffix}.{e}"),
        None => format!("{prefix}{suffix}"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn publish_part_file(
    dir: &std::path::Path,
    part: PartFile,
    mut part_file: std::fs::File,
    safe_name: &str,
) -> Result<String, String> {
    let Some(tmp) = part.0.clone() else {
        drop(part_file);
        return Err("Missing staged download".to_owned());
    };
    let mut copy_only = false;
    for n in 0..MAX_DOWNLOAD_COLLISIONS {
        let dest = dir.join(numbered_filename(safe_name, n));
        if !copy_only {
            match std::fs::hard_link(&tmp, &dest) {
                Ok(()) => {
                    // Close `part_file` before `part` drops and unlinks `tmp` on Windows.
                    drop(part_file);
                    drop(part);
                    return Ok(dest.display().to_string());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => copy_only = true,
            }
        }
        // Atomic no-replace fallback for filesystems without hard-link support (for example
        // FAT/exFAT/FUSE or cross-device mounts): create the destination exclusively and copy
        // from the already-open `.part` handle.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
        {
            Ok(dest_file) => {
                let mut dest_guard = PartFile(Some(dest.clone()));
                let copy_res = (|| -> std::io::Result<()> {
                    use std::io::{Seek as _, Write as _};
                    let mut dest_file = dest_file;
                    part_file.seek(std::io::SeekFrom::Start(0))?;
                    std::io::copy(&mut part_file, &mut dest_file)?;
                    dest_file.flush()
                })();
                drop(part_file);
                drop(part);
                match copy_res {
                    Ok(()) => {
                        dest_guard.0 = None;
                        return Ok(dest.display().to_string());
                    }
                    Err(e) => {
                        drop(dest_guard);
                        return Err(format!("{}: {e}", dest.display()));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                drop(part_file);
                drop(part);
                return Err(format!("{}: {e}", dest.display()));
            }
        }
    }
    drop(part_file);
    drop(part);
    Err(format!("Too many existing copies of {safe_name}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn write_download_atomic<E: From<String>>(
    dir: &std::path::Path,
    safe_name: &str,
    write: impl FnOnce(&mut std::fs::File) -> Result<(), E>,
) -> Result<String, E> {
    std::fs::create_dir_all(dir).map_err(|e| E::from(e.to_string()))?;
    let (part, mut file) = create_part_file(dir).map_err(|e| E::from(e.to_string()))?;
    let res = (|| -> Result<(), E> {
        write(&mut file)?;
        std::io::Write::flush(&mut file).map_err(|e| E::from(e.to_string()))
    })();
    if let Err(e) = res {
        drop(file);
        drop(part);
        return Err(e);
    }
    publish_part_file(dir, part, file, safe_name).map_err(E::from)
}

#[cfg(not(target_arch = "wasm32"))]
enum CopyError {
    TooLarge,
    Read(std::io::Error),
    Write(std::io::Error),
}

#[cfg(not(target_arch = "wasm32"))]
fn copy_limited(
    reader: &mut impl std::io::Read,
    writer: &mut impl std::io::Write,
    limit: u64,
) -> Result<u64, CopyError> {
    let mut buf = vec![0u8; DOWNLOAD_STREAM_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => {
                total = total.saturating_add(n as u64);
                if total > limit {
                    return Err(CopyError::TooLarge);
                }
                writer.write_all(&buf[..n]).map_err(CopyError::Write)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CopyError::Read(e)),
        }
    }
}

/// Writes exact `bytes` as `name` in the Downloads folder [`set_download_dir`] named, staging
/// through a `.part` file and adding a ` (1)` suffix when a file of the same name exists.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_download_bytes(name: &str, bytes: &[u8]) -> Result<String, String> {
    use std::io::Write as _;
    let (dir, safe_name) = resolve_download_target(name)?;
    write_download_atomic(dir, safe_name, |file| {
        file.write_all(bytes).map_err(|e| e.to_string())
    })
}

/// Writes `json` as `name` in the Downloads folder [`set_download_dir`] named, appending a ` (1)`
/// suffix instead of overwriting when a file of the same name already exists.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_download(name: &str, json: &str) -> Result<String, String> {
    save_download_bytes(name, json.as_bytes())
}

/// Writes `text` as `name` in the Downloads folder; the MIME type applies on `wasm32`.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_download_text(name: &str, text: &str, _mime: &str) -> Result<String, String> {
    save_download_bytes(name, text.as_bytes())
}

/// Streams an already-opened, confinement-verified regular `input` file (up to `limit` bytes) into
/// the Downloads folder as `name` without reopening by pathname, buffering in memory, or
/// overwriting existing copies.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_download_file(
    mut input: std::fs::File,
    label: &str,
    name: &str,
    limit: u64,
) -> Result<String, DownloadError> {
    use crate::wire_error::WireKind;

    let (dir, safe_name) = resolve_download_target(name).map_err(DownloadError::Local)?;
    let meta = input
        .metadata()
        .map_err(|e| DownloadError::Local(format!("{label}: {e}")))?;
    if !meta.is_file() {
        return Err(DownloadError::Local(format!("{label}: not a regular file")));
    }
    if meta.len() > limit {
        return Err(DownloadError::Wire(WireError::new(
            "GET",
            label,
            WireKind::TooLarge {
                limit,
                length: Some(meta.len()),
            },
        )));
    }
    write_download_atomic(dir, safe_name, |file| {
        copy_limited(&mut input, file, limit)
            .map(|_| ())
            .map_err(|e| match e {
                CopyError::TooLarge => DownloadError::Wire(WireError::new(
                    "GET",
                    label,
                    WireKind::TooLarge {
                        limit,
                        length: None,
                    },
                )),
                CopyError::Read(err) => DownloadError::Local(format!("{label}: {err}")),
                CopyError::Write(err) => DownloadError::Local(err.to_string()),
            })
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn finish_download_stream(
    path: &str,
    resp: &mut ureq::http::Response<ureq::Body>,
    declared_len: Option<u64>,
    limit: u64,
    writer: &mut impl std::io::Write,
) -> Result<(), DownloadError> {
    use crate::wire_error::{WireKind, read_failure};

    let fail = |kind| DownloadError::Wire(WireError::new("GET", path, kind));
    let mut reader = resp.body_mut().as_reader();
    let total = copy_limited(&mut reader, writer, limit).map_err(|e| match e {
        CopyError::TooLarge => fail(WireKind::TooLarge {
            limit,
            length: declared_len,
        }),
        CopyError::Read(err) => fail(read_failure(err)),
        CopyError::Write(err) => DownloadError::Local(err.to_string()),
    })?;
    if let Some(len) = declared_len
        && total != len
    {
        return Err(fail(WireKind::Dropped(format!(
            "download ended early ({total} of {len} bytes)"
        ))));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
impl super::Server {
    fn send_download_get(
        &self,
        path: &str,
        limit: u64,
    ) -> Result<(ureq::http::Response<ureq::Body>, Option<u64>), DownloadError> {
        use std::io::Read as _;
        use std::time::Duration;

        use crate::wire_error::{WireKind, explanation, transport};

        if !is_safe_download_route(path) {
            return Err(DownloadError::Local(
                "Refusing unsafe download path".to_owned(),
            ));
        }
        let fail = |kind| DownloadError::Wire(WireError::new("GET", path, kind));
        let agent = self.agent();
        let url = self.endpoint_url(path);
        let mut resp = super::http::call_idempotent(None, || {
            let mut req = agent
                .get(&url)
                .config()
                .timeout_resolve(Some(Duration::from_secs(10)))
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_recv_response(Some(Duration::from_secs(30)))
                .timeout_per_read(Some(Duration::from_secs(60)))
                .build()
                .header("Accept-Encoding", "identity");
            if let Some(auth) = &self.auth {
                req = req.header("Authorization", auth);
            }
            req
        })
        .map_err(|e| fail(transport(e)))?;

        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        if (300..=399).contains(&status) {
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            return Err(fail(WireKind::Redirected { status, location }));
        }
        if status >= 400 {
            let mut err_body = Vec::new();
            resp.body_mut()
                .as_reader()
                .take(64 << 10)
                .read_to_end(&mut err_body)
                .ok();
            let (tag, message, _) = explanation(&content_type, &err_body);
            return Err(fail(WireKind::Status {
                status,
                tag,
                message,
            }));
        }
        if status != 200 {
            return Err(fail(WireKind::NotOpenCode {
                status,
                what: unexpected_download_status(status),
            }));
        }
        // `ureq` is compiled without automatic gzip/brotli decompression, so saving any
        // non-`identity` `Content-Encoding` verbatim would corrupt the downloaded file.
        for value in resp.headers().get_all("content-encoding").iter() {
            let Ok(raw) = value.to_str() else {
                return Err(fail(WireKind::NotOpenCode {
                    status,
                    what: "an unsupported content-encoding header".to_owned(),
                }));
            };
            let enc = raw.trim();
            if !enc.is_empty() && !enc.eq_ignore_ascii_case("identity") {
                return Err(fail(WireKind::NotOpenCode {
                    status,
                    what: format!("an unsupported content-encoding ({enc})"),
                }));
            }
        }
        let declared_len = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let mime = content_type.split(';').next().unwrap_or("").trim();
        if mime.is_empty() || mime.eq_ignore_ascii_case("text/html") {
            return Err(fail(WireKind::NotOpenCode {
                status,
                what: super::http::kind_of(&content_type, declared_len == Some(0)),
            }));
        }
        if let Some(len) = declared_len
            && len > limit
        {
            return Err(fail(WireKind::TooLarge {
                limit,
                length: Some(len),
            }));
        }

        Ok((resp, declared_len))
    }

    /// Streams raw bytes from `path` directly into the Downloads folder as `name` (up to `limit`
    /// bytes), sending credentials strictly via `Authorization` and refusing redirects, partial
    /// content, non-`identity` `Content-Encoding`, and `text/html` answers. Stages through a
    /// `.part` file so a failed or truncated response never leaves a partial file or overwrites an
    /// existing download.
    pub fn download_file(
        &self,
        path: &str,
        name: &str,
        limit: u64,
    ) -> Result<String, DownloadError> {
        let (dir, safe_name) = resolve_download_target(name).map_err(DownloadError::Local)?;
        let (mut resp, declared_len) = self.send_download_get(path, limit)?;
        write_download_atomic(dir, safe_name, |file| {
            finish_download_stream(path, &mut resp, declared_len, limit, file)
        })
    }

    /// Fetches complete raw bytes from `path` (up to `limit` bytes), sending `Accept-Encoding:
    /// identity`, requiring exact HTTP `200`, rejecting non-`identity` `Content-Encoding`, and
    /// verifying `Content-Length` truncation.
    pub async fn download_bytes(&self, path: &str, limit: u64) -> Result<Vec<u8>, DownloadError> {
        let (mut resp, declared_len) = self.send_download_get(path, limit)?;
        let cap = declared_len.map_or(0, |n| usize::try_from(n.min(limit)).unwrap_or(0));
        let mut out = Vec::with_capacity(cap);
        finish_download_stream(path, &mut resp, declared_len, limit, &mut out)?;
        Ok(out)
    }
}

#[cfg(target_arch = "wasm32")]
impl super::Server {
    /// Fetches complete raw bytes from `path` (up to `limit` bytes), requiring exact HTTP `200`
    /// (rejecting `204`, `206`, and other non-`200` `2xx` responses) and missing or `text/html`
    /// content types.
    pub async fn download_bytes(&self, path: &str, limit: u64) -> Result<Vec<u8>, DownloadError> {
        use std::time::Duration;

        use crate::wire_error::WireKind;

        if !is_safe_download_route(path) {
            return Err(DownloadError::Local(
                "Refusing unsafe download path".to_owned(),
            ));
        }
        let answer = self
            .exchange_with_limit("GET", path, None, Some(Duration::from_secs(60)), &[], limit)
            .await
            .map_err(DownloadError::Wire)?;
        // `Answer::bytes` enforces exact HTTP `200` (rejecting `204`, `206`, and other `2xx`).
        let bytes = answer.bytes("GET", path).map_err(DownloadError::Wire)?;
        if bytes.len() as u64 > limit {
            return Err(DownloadError::Wire(WireError::new(
                "GET",
                path,
                WireKind::TooLarge {
                    limit,
                    length: Some(bytes.len() as u64),
                },
            )));
        }
        Ok(bytes)
    }
}

#[cfg(target_arch = "wasm32")]
mod web_revoke {
    use wasm_bindgen::prelude::wasm_bindgen;

    // Defer revocation so Safari/WebKit finishes initiating the download before the blob URL dies
    // (matches `crates/session-view/src/images/menu.rs`).
    #[wasm_bindgen(
        inline_js = "export function revokeObjectUrlLater(url) {\n  setTimeout(() => URL.revokeObjectURL(url), 60000);\n}\n"
    )]
    extern "C" {
        #[wasm_bindgen(js_name = revokeObjectUrlLater)]
        pub fn revoke_object_url_later(url: &str);
    }
}

#[cfg(target_arch = "wasm32")]
fn save_download_with_mime(name: &str, bytes: &[u8], mime: &str) -> Result<String, String> {
    use wasm_bindgen::{JsCast, JsValue};

    let safe_name = safe_download_filename(name)?;
    let failed = |_| "The browser refused the download".to_owned();
    let chunk: JsValue = js_sys::Uint8Array::from(bytes).into();
    let parts = js_sys::Array::of1(&chunk);
    let options = web_sys::BlobPropertyBag::new();
    options.set_type(mime);
    let blob =
        web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options).map_err(failed)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(failed)?;
    let link_res = web_sys::window()
        .and_then(|w| w.document())
        .ok_or_else(|| "No page".to_owned())
        .and_then(|doc| doc.create_element("a").map_err(failed));
    let link: web_sys::HtmlAnchorElement = match link_res {
        Ok(el) => el.unchecked_into(),
        Err(e) => {
            web_sys::Url::revoke_object_url(&url).ok();
            return Err(e);
        }
    };
    link.set_href(&url);
    link.set_download(safe_name);
    link.click();
    web_revoke::revoke_object_url_later(&url);
    Ok(safe_name.to_owned())
}

/// [`save_download_bytes`] in a browser: downloads exact raw bytes as `application/octet-stream`.
#[cfg(target_arch = "wasm32")]
pub fn save_download_bytes(name: &str, bytes: &[u8]) -> Result<String, String> {
    save_download_with_mime(name, bytes, "application/octet-stream")
}

/// [`save_download`] in a browser: the page downloads it, where the browser puts downloads.
#[cfg(target_arch = "wasm32")]
pub fn save_download(name: &str, json: &str) -> Result<String, String> {
    save_download_with_mime(name, json.as_bytes(), "application/json")
}

/// [`save_download_text`] in a browser: downloads `text` with `mime`.
#[cfg(target_arch = "wasm32")]
pub fn save_download_text(name: &str, text: &str, mime: &str) -> Result<String, String> {
    save_download_with_mime(name, text.as_bytes(), mime)
}
