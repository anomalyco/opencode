//! Private owner-only temporary storage for authenticated remote media downloaded via
//! `Authorization` HTTP headers (matching official `anomalyco/opencode`
//! `packages/app/src/runtime/server/api.ts:45-56` & `packages/app/src/workspaces/files/model.tsx:228-241`:
//! credentials never go in a URL query parameter like `auth_token`).

#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock};

use super::{Server, WireError};
use std::time::Duration;

/// Maximum authenticated media payload size (`512 MiB` native; `64 MiB` wasm32).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_MEDIA_BYTES: u64 = 512 << 20;
#[cfg(target_arch = "wasm32")]
pub const MAX_MEDIA_BYTES: u64 = 64 << 20;

#[cfg(not(target_arch = "wasm32"))]
const MEDIA_RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_arch = "wasm32"))]
const MEDIA_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(not(target_arch = "wasm32"))]
const MEDIA_HEADER_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(not(target_arch = "wasm32"))]
const MEDIA_PER_READ_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(not(target_arch = "wasm32"))]
const MEDIA_STREAM_CHUNK_BYTES: usize = 64 * 1024;

impl Server {
    /// Matches official `anomalyco/opencode` (`packages/app/src/runtime/server/api.ts:45-56`,
    /// `fileStreamUrl`): returns the ranged-read URL for media elements ONLY when the server has
    /// no password (`self.auth.is_none()`). Credentials never go in a URL query parameter
    /// (`auth_token`); password-protected servers download media through the authenticated API
    /// (`Authorization` header) instead.
    pub fn stream_url(&self, path: &str) -> Option<String> {
        if self.auth.is_some() {
            return None;
        }
        Some(format!("{}{path}", self.base))
    }

    /// Whether this server sends an `Authorization` header on API requests.
    pub fn has_auth(&self) -> bool {
        self.auth.is_some()
    }

    /// Authenticated media bytes from `path` (up to [`MAX_MEDIA_BYTES`]), sending credentials
    /// strictly via the `Authorization` HTTP header (never query parameters) with zero redirects.
    pub async fn get_media_bytes(&self, path: &str) -> Result<Vec<u8>, WireError> {
        #[cfg(not(target_arch = "wasm32"))]
        let timeout = Duration::from_secs(300);
        #[cfg(target_arch = "wasm32")]
        let timeout = Duration::from_secs(60);
        self.exchange_with_limit("GET", path, None, Some(timeout), &[], MAX_MEDIA_BYTES).await?
            .bytes("GET", path)
    }
}

#[cfg(not(target_arch = "wasm32"))]
const ALLOWED_VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "mov", "webm", "mkv", "ogv", "ogg", "avi", "wmv", "ts", "m2ts",
];

#[cfg(not(target_arch = "wasm32"))]
const ALLOWED_AUDIO_EXTS: &[&str] = &[
    "mp3", "wav", "m4a", "aac", "flac", "opus", "aiff", "weba", "webm", "ogg",
];

#[cfg(not(target_arch = "wasm32"))]
fn random_hex_128() -> std::io::Result<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut out = String::with_capacity(32);
    for b in raw {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct OwnedTempDir {
    path: PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl OwnedTempDir {
    fn create(prefix: &str) -> std::io::Result<Self> {
        let mut base = std::env::temp_dir();
        if base.is_relative()
            && let Ok(cwd) = std::env::current_dir()
        {
            base = cwd.join(base);
        }
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        for _ in 0..64 {
            let suffix = random_hex_128()?;
            let path = base.join(format!("{prefix}{suffix}"));
            match builder.create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "failed to allocate unique media cache directory",
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for OwnedTempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.path).ok();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct OwnedTempPath {
    path: PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl OwnedTempPath {
    fn create_file_in(
        dir: &Path,
        prefix: &str,
        suffix: &str,
    ) -> std::io::Result<(Self, std::fs::File)> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        for _ in 0..64 {
            let token = random_hex_128()?;
            let path = dir.join(format!("{prefix}{token}{suffix}"));
            match opts.open(&path) {
                Ok(file) => return Ok((Self { path }, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "failed to allocate unique media cache file",
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for OwnedTempPath {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}

/// A downloaded remote media file stored in a private per-process directory with `0o600`
/// permissions (on Unix). The OS file handle is closed before returning so native players
/// (including Windows Media Foundation's `FILE_SHARE_READ`) can open it immediately; dropping the
/// last clone removes the file from disk automatically.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct TempMediaFile(Arc<OwnedTempPath>);

#[cfg(not(target_arch = "wasm32"))]
impl TempMediaFile {
    pub fn path(&self) -> &Path {
        self.0.path()
    }

    pub fn path_str(&self) -> Option<&str> {
        self.0.path().to_str()
    }

    /// Writes in-memory audio bytes (up to [`MAX_MEDIA_BYTES`]) into a private owner-only
    /// temporary file with an allow-listed audio extension (`wav`, `mp3`, `ogg`, `m4a`, `aac`,
    /// `flac`, `opus`, `aiff`, `weba`). Dropping the returned handle deletes the file automatically.
    pub fn from_audio_bytes(bytes: &[u8], ext: &str) -> Result<Self, String> {
        const MAX_AUDIO_BYTES: usize = MAX_MEDIA_BYTES as usize;
        if bytes.is_empty() || bytes.len() > MAX_AUDIO_BYTES {
            return Err("audio bytes empty or exceed 512 MiB limit".to_owned());
        }
        let safe_ext = find_allowed_ext(ext, ALLOWED_AUDIO_EXTS)
            .ok_or_else(|| "unsupported audio extension".to_owned())?;
        Self::write(bytes, safe_ext)
    }

    pub(crate) fn write(bytes: &[u8], safe_ext: &str) -> Result<Self, String> {
        let dir = private_media_dir()?;
        // Bind `temp_path` before `file` so an early error drops (closes) `file` before
        // `temp_path` unlinks it, avoiding Windows `ERROR_SHARING_VIOLATION`.
        let (temp_path, mut file) =
            OwnedTempPath::create_file_in(&dir, "opencode-media-", &format!(".{safe_ext}"))
                .map_err(|e| format!("media cache temp file: {e}"))?;
        file.write_all(bytes)
            .and_then(|()| file.flush())
            .map_err(|e| format!("media cache write: {e}"))?;
        // Close the write handle immediately so Windows Media Foundation can open the file with
        // `FILE_SHARE_READ` without `ERROR_SHARING_VIOLATION`.
        drop(file);
        Ok(Self(Arc::new(temp_path)))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn private_media_dir() -> Result<PathBuf, String> {
    static DIR: OnceLock<Mutex<Option<OwnedTempDir>>> = OnceLock::new();
    let lock = DIR.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(d) = guard.as_ref()
        && d.path().is_dir()
    {
        return Ok(d.path().to_path_buf());
    }
    let dir = OwnedTempDir::create("opencode-media-cache-")
        .map_err(|e| format!("media cache dir: {e}"))?;
    let path = dir.path().to_path_buf();
    *guard = Some(dir);
    Ok(path)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_extensionless_media_path(path: &str) -> bool {
    let path_only = path.split(['?', '#']).next().unwrap_or(path);
    path_only.starts_with("/api/experimental/media/")
        || (path_only.starts_with("/api/experimental/blob/") && path_only.ends_with("/content"))
}

#[cfg(not(target_arch = "wasm32"))]
fn find_allowed_ext(ext: &str, allowlist: &[&'static str]) -> Option<&'static str> {
    let trimmed = ext.trim_start_matches('.');
    allowlist.iter().copied().find(|&e| e.eq_ignore_ascii_case(trimmed))
}

#[cfg(not(target_arch = "wasm32"))]
const VIDEO_MIME_EXTS: &[(&str, &str)] = &[
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/quicktime", "mov"),
    ("video/x-m4v", "m4v"),
    ("video/x-matroska", "mkv"),
    ("video/ogg", "ogv"),
    ("video/x-msvideo", "avi"),
    ("video/x-ms-wmv", "wmv"),
    ("video/mp2t", "ts"),
];

#[cfg(not(target_arch = "wasm32"))]
fn video_ext_from_content_type(content_type: &str) -> Option<&'static str> {
    let mime = content_type.split(';').next().unwrap_or("").trim();
    VIDEO_MIME_EXTS.iter().find_map(|&(m, ext)| m.eq_ignore_ascii_case(mime).then_some(ext))
}

#[cfg(not(target_arch = "wasm32"))]
const AUDIO_MIME_EXTS: &[(&str, &str)] = &[
    ("audio/mpeg", "mp3"),
    ("audio/mp3", "mp3"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/wave", "wav"),
    ("audio/ogg", "ogg"),
    ("application/ogg", "ogg"),
    ("audio/mp4", "m4a"),
    ("audio/m4a", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/flac", "flac"),
    ("audio/x-flac", "flac"),
    ("audio/webm", "webm"),
    ("audio/aac", "aac"),
    ("audio/opus", "opus"),
    ("audio/aiff", "aiff"),
    ("audio/x-aiff", "aiff"),
];

#[cfg(not(target_arch = "wasm32"))]
fn audio_ext_from_content_type(content_type: &str) -> Option<&'static str> {
    let mime = content_type.split(';').next().unwrap_or("").trim();
    AUDIO_MIME_EXTS.iter().find_map(|&(m, ext)| m.eq_ignore_ascii_case(mime).then_some(ext))
}

#[cfg(not(target_arch = "wasm32"))]
impl Server {
    fn media_stream_agent(&self) -> ureq::Agent {
        let cfg = net_trust::agent_config_for(&self.base)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_idle_connections(0)
            .timeout_resolve(Some(MEDIA_RESOLVE_TIMEOUT))
            .timeout_connect(Some(MEDIA_CONNECT_TIMEOUT))
            .timeout_recv_response(Some(MEDIA_HEADER_TIMEOUT))
            .timeout_per_read(Some(MEDIA_PER_READ_TIMEOUT));
        let built = if super::http::loopback(&self.base) {
            cfg.proxy(None).build()
        } else {
            cfg.build()
        };
        net_trust::build_agent(built)
    }

    /// Streams authenticated media chunks directly into a private owner-only [`TempMediaFile`]
    /// up to [`MAX_MEDIA_BYTES`] without buffering the full payload in RAM, using per-read stall
    /// timeouts instead of a short global deadline.
    fn stream_media_temp(
        &self,
        path: &str,
        explicit_ext: Option<&'static str>,
        ext_from_mime: fn(&str) -> Option<&'static str>,
        unsupported_err: &'static str,
    ) -> Result<TempMediaFile, String> {
        use std::io::Read as _;

        let agent = self.media_stream_agent();
        let url = format!("{}{path}", self.base);
        let mut req = agent.get(&url).header("Accept-Encoding", "identity");
        if let Some(auth) = &self.auth {
            req = req.header("Authorization", auth);
        }
        let mut resp = req
            .call()
            .map_err(|e| WireError::new("GET", path, crate::wire_error::transport(e)).to_string())?;
        let status = resp.status().as_u16();
        if status == 206 {
            return Err(format!("GET {path}: unexpected partial content (http status: 206)"));
        }
        if status != 200 {
            return Err(format!("GET {path}: http status: {status}"));
        }
        let declared_len = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        if let Some(len) = declared_len
            && len > MAX_MEDIA_BYTES
        {
            return Err(WireError::new(
                "GET",
                path,
                crate::wire_error::WireKind::TooLarge { limit: MAX_MEDIA_BYTES, length: Some(len) },
            )
            .to_string());
        }
        let safe_ext = {
            let content_type = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let mime = content_type.split(';').next().unwrap_or("").trim();
            if mime.is_empty() || mime.eq_ignore_ascii_case("text/html") {
                return Err(format!("GET {path}: unexpected content type ({mime})"));
            }
            match explicit_ext {
                Some(ext) => ext,
                None => ext_from_mime(content_type).ok_or_else(|| unsupported_err.to_owned())?,
            }
        };
        let dir = private_media_dir()?;
        // Bind `temp_path` before `file` so an early error drops (closes) `file` before
        // `temp_path` unlinks it, avoiding Windows `ERROR_SHARING_VIOLATION`.
        let (temp_path, mut file) =
            OwnedTempPath::create_file_in(&dir, "opencode-media-", &format!(".{safe_ext}"))
                .map_err(|e| format!("media cache temp file: {e}"))?;
        let mut reader = resp.body_mut().as_reader();
        let mut buf = vec![0u8; MEDIA_STREAM_CHUNK_BYTES];
        let mut total = 0u64;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    total = total.saturating_add(n as u64);
                    if total > MAX_MEDIA_BYTES {
                        return Err(WireError::new(
                            "GET",
                            path,
                            crate::wire_error::WireKind::TooLarge {
                                limit: MAX_MEDIA_BYTES,
                                length: declared_len,
                            },
                        )
                        .to_string());
                    }
                    file.write_all(&buf[..n])
                        .map_err(|e| format!("media cache write: {e}"))?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(
                        WireError::new("GET", path, crate::wire_error::read_failure(e)).to_string(),
                    );
                }
            }
        }
        if let Some(len) = declared_len
            && total != len
        {
            return Err(format!("GET {path}: truncated media response ({total} of {len} bytes)"));
        }
        file.flush().map_err(|e| format!("media cache write: {e}"))?;
        // Close the write handle immediately so Windows Media Foundation can open the file with
        // `FILE_SHARE_READ` without `ERROR_SHARING_VIOLATION`.
        drop(file);
        Ok(TempMediaFile(Arc::new(temp_path)))
    }

    /// Streams authenticated video from `path` via `Authorization` header (never `auth_token`
    /// query parameters) directly to disk into a private owner-only [`TempMediaFile`] (up to
    /// [`MAX_MEDIA_BYTES`]) with an allow-listed video extension (`ext`, or derived from the HTTP
    /// `Content-Type` header for extensionless server media endpoints such as
    /// `/api/experimental/blob/:id/content` and `/api/experimental/media/:hash`).
    pub fn download_media_temp(&self, path: &str, ext: &str) -> Result<TempMediaFile, String> {
        let explicit_ext = if !is_extensionless_media_path(path) && !ext.is_empty() {
            Some(
                find_allowed_ext(ext, ALLOWED_VIDEO_EXTS)
                    .ok_or_else(|| "unsupported video extension".to_owned())?,
            )
        } else {
            None
        };
        self.stream_media_temp(
            path,
            explicit_ext,
            |ct| video_ext_from_content_type(ct).and_then(|e| find_allowed_ext(e, ALLOWED_VIDEO_EXTS)),
            "unsupported video extension",
        )
    }

    /// Streams authenticated audio from `path` via `Authorization` header (never `auth_token`
    /// query parameters) directly to disk into a private owner-only [`TempMediaFile`] (up to
    /// [`MAX_MEDIA_BYTES`]) with an allow-listed audio extension (`ext`, or derived from the HTTP
    /// `Content-Type` header for extensionless server media endpoints such as
    /// `/api/experimental/blob/:id/content` and `/api/experimental/media/:hash`).
    pub fn download_audio_temp(&self, path: &str, ext: &str) -> Result<TempMediaFile, String> {
        let explicit_ext = if !is_extensionless_media_path(path) && !ext.is_empty() {
            Some(
                find_allowed_ext(ext, ALLOWED_AUDIO_EXTS)
                    .ok_or_else(|| "unsupported audio extension".to_owned())?,
            )
        } else {
            None
        };
        self.stream_media_temp(
            path,
            explicit_ext,
            |ct| audio_ext_from_content_type(ct).and_then(|e| find_allowed_ext(e, ALLOWED_AUDIO_EXTS)),
            "unsupported audio extension",
        )
    }
}
