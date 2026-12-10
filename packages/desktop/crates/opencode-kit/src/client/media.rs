//! Private owner-only temporary storage for authenticated remote media downloaded via
//! `Authorization` HTTP headers (matching official `anomalyco/opencode`
//! `packages/app/src/runtime/server/api.ts:45-56` & `packages/app/src/workspaces/files/model.tsx:228-241`:
//! credentials never go in a URL query parameter like `auth_token`).

#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock};

use super::{Server, WireError};
use std::time::Duration;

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

    /// Authenticated media bytes from `path` (up to `64 MiB`), sending credentials strictly via
    /// the `Authorization` HTTP header (never query parameters) with zero redirects.
    pub fn get_media_bytes(&self, path: &str) -> Result<Vec<u8>, WireError> {
        self.exchange_with_limit("GET", path, None, Some(Duration::from_secs(60)), &[], 64 << 20)?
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

/// A downloaded remote media file stored in a private per-process directory with `0o600`
/// permissions (on Unix). The OS file handle is closed before returning so native players
/// (including Windows Media Foundation's `FILE_SHARE_READ`) can open it immediately; dropping the
/// last clone removes the file from disk automatically.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct TempMediaFile(Arc<tempfile::TempPath>);

#[cfg(not(target_arch = "wasm32"))]
impl TempMediaFile {
    pub fn path(&self) -> &Path {
        self.0.as_ref()
    }

    pub fn path_str(&self) -> Option<&str> {
        self.0.as_ref().to_str()
    }

    /// Writes in-memory audio bytes (up to 32 MiB) into a private owner-only temporary file
    /// with an allow-listed audio extension (`wav`, `mp3`, `ogg`, `m4a`, `aac`, `flac`,
    /// `opus`, `aiff`, `weba`). Dropping the returned handle deletes the file automatically.
    pub fn from_audio_bytes(bytes: &[u8], ext: &str) -> Result<Self, String> {
        const MAX_AUDIO_BYTES: usize = 32 * 1024 * 1024;
        if bytes.is_empty() || bytes.len() > MAX_AUDIO_BYTES {
            return Err("audio bytes empty or exceed 32 MiB limit".to_owned());
        }
        let safe_ext = find_allowed_ext(ext, ALLOWED_AUDIO_EXTS)
            .ok_or_else(|| "unsupported audio extension".to_owned())?;
        Self::write(bytes, safe_ext)
    }

    pub(crate) fn write(bytes: &[u8], safe_ext: &str) -> Result<Self, String> {
        let dir = private_media_dir()?;
        let mut file = tempfile::Builder::new()
            .prefix("opencode-media-")
            .suffix(&format!(".{safe_ext}"))
            .tempfile_in(&dir)
            .map_err(|e| format!("media cache temp file: {e}"))?;
        file.write_all(bytes)
            .and_then(|()| file.flush())
            .map_err(|e| format!("media cache write: {e}"))?;
        // Close the write handle immediately (`into_temp_path`) so Windows Media Foundation can
        // open the file with `FILE_SHARE_READ` without `ERROR_SHARING_VIOLATION`.
        Ok(Self(Arc::new(file.into_temp_path())))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn private_media_dir() -> Result<std::path::PathBuf, String> {
    static DIR: OnceLock<Mutex<Option<tempfile::TempDir>>> = OnceLock::new();
    let lock = DIR.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(d) = guard.as_ref()
        && d.path().is_dir()
    {
        return Ok(d.path().to_path_buf());
    }
    let dir = tempfile::Builder::new()
        .prefix("opencode-media-cache-")
        .tempdir()
        .map_err(|e| format!("media cache dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("media cache chmod: {e}"))?;
    }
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
    /// Authenticated media bytes and response `Content-Type` from `path` (up to `64 MiB`),
    /// sending credentials strictly via `Authorization` with zero redirects.
    fn get_media_with_type(&self, path: &str) -> Result<(Vec<u8>, String), WireError> {
        let answer = self.exchange_with_limit("GET", path, None, Some(Duration::from_secs(60)), &[], 64 << 20)?;
        let content_type = answer.content_type.clone();
        let bytes = answer.bytes("GET", path)?;
        Ok((bytes, content_type))
    }

    /// Downloads authenticated media from `path` via `Authorization` header (never `auth_token`
    /// query parameters) into a private owner-only [`TempMediaFile`] with an allow-listed video
    /// extension (`ext`, or derived from the HTTP `Content-Type` header for extensionless server
    /// media endpoints such as `/api/experimental/blob/:id/content` and `/api/experimental/media/:hash`).
    pub fn download_media_temp(&self, path: &str, ext: &str) -> Result<TempMediaFile, String> {
        if !is_extensionless_media_path(path) && !ext.is_empty() {
            let safe_ext = find_allowed_ext(ext, ALLOWED_VIDEO_EXTS)
                .ok_or_else(|| "unsupported video extension".to_owned())?;
            let bytes = self.get_media_bytes(path).map_err(|e| e.to_string())?;
            return TempMediaFile::write(&bytes, safe_ext);
        }
        let (bytes, content_type) = self.get_media_with_type(path).map_err(|e| e.to_string())?;
        let safe_ext = video_ext_from_content_type(&content_type)
            .and_then(|e| find_allowed_ext(e, ALLOWED_VIDEO_EXTS))
            .ok_or_else(|| "unsupported video extension".to_owned())?;
        TempMediaFile::write(&bytes, safe_ext)
    }

    /// Downloads authenticated audio from `path` via `Authorization` header (never `auth_token`
    /// query parameters) into a private owner-only [`TempMediaFile`] with an allow-listed audio
    /// extension (`ext`, or derived from the HTTP `Content-Type` header for extensionless server
    /// media endpoints such as `/api/experimental/blob/:id/content` and `/api/experimental/media/:hash`).
    pub fn download_audio_temp(&self, path: &str, ext: &str) -> Result<TempMediaFile, String> {
        if !is_extensionless_media_path(path) && !ext.is_empty() {
            let safe_ext = find_allowed_ext(ext, ALLOWED_AUDIO_EXTS)
                .ok_or_else(|| "unsupported audio extension".to_owned())?;
            let bytes = self.get_media_bytes(path).map_err(|e| e.to_string())?;
            return TempMediaFile::write(&bytes, safe_ext);
        }
        let (bytes, content_type) = self.get_media_with_type(path).map_err(|e| e.to_string())?;
        let safe_ext = audio_ext_from_content_type(&content_type)
            .and_then(|e| find_allowed_ext(e, ALLOWED_AUDIO_EXTS))
            .ok_or_else(|| "unsupported audio extension".to_owned())?;
        TempMediaFile::write(&bytes, safe_ext)
    }
}
