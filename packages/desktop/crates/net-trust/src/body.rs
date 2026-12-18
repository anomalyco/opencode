//! Post-decompression response-body readers for `ureq` (native) and `ureq-web` (`wasm32`).
//!
//! In `ureq` 3.5, `BodyWithConfig::limit` places `LimitReader` *inside* `ContentDecoder`, capping
//! compressed wire bytes rather than decoded output bytes. Wrapping the reader returned by
//! `Body::with_config().limit(u64::MAX)` with `std::io::Read::take(limit.saturating_add(1))`
//! bounds the decompressed stream so gzip bombs cannot exhaust memory and valid payloads near
//! `limit` with gzip framing overhead are not rejected.

use std::fmt;

/// Default decoded response-body limit (10 MiB), matching `ureq`'s `MAX_BODY_SIZE`.
pub const DEFAULT_BODY_LIMIT: u64 = 10 << 20;

/// Failure reading a bounded HTTP response body after transparent decompression.
#[derive(Debug)]
pub enum BodyReadError {
    /// Decoded response body exceeded the configured byte limit.
    TooLarge(u64),
    /// Underlying transport, decompression, or UTF-8 decoding failure.
    Io(std::io::Error),
}

impl fmt::Display for BodyReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge(limit) => write!(f, "body exceeds {limit} bytes"),
            Self::Io(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for BodyReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TooLarge(_) => None,
            Self::Io(err) => Some(err),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_reader_limited(reader: impl std::io::Read, limit: u64) -> Result<Vec<u8>, BodyReadError> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(BodyReadError::Io)?;
    if bytes.len() as u64 > limit {
        return Err(BodyReadError::TooLarge(limit));
    }
    Ok(bytes)
}

#[cfg(not(target_arch = "wasm32"))]
fn bytes_to_utf8(bytes: Vec<u8>) -> Result<String, BodyReadError> {
    String::from_utf8(bytes).map_err(|err| {
        BodyReadError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    })
}

/// Reads a response body up to `limit` decoded bytes after transparent decompression.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_body_bytes_limited(
    body: &mut ureq::Body,
    limit: u64,
) -> Result<Vec<u8>, BodyReadError> {
    read_reader_limited(body.with_config().limit(u64::MAX).reader(), limit)
}

/// Reads a response body as strict UTF-8 up to `limit` decoded bytes, matching
/// `BodyWithConfig::read_to_string()`.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_body_string_limited(
    body: &mut ureq::Body,
    limit: u64,
) -> Result<String, BodyReadError> {
    bytes_to_utf8(read_body_bytes_limited(body, limit)?)
}

/// Reads a response body as UTF-8 up to `limit` decoded bytes, matching `ureq`'s default
/// `Body::read_to_string()` behavior (lossy `?` replacement on `text/*` responses).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_body_string_lossy_limited(
    body: &mut ureq::Body,
    limit: u64,
) -> Result<String, BodyReadError> {
    let reader = body.with_config().limit(u64::MAX).lossy_utf8(true).reader();
    bytes_to_utf8(read_reader_limited(reader, limit)?)
}

#[cfg(target_arch = "wasm32")]
fn map_web_error(err: ureq_web::Error) -> BodyReadError {
    match err {
        ureq_web::Error::BodyExceedsLimit(limit) => BodyReadError::TooLarge(limit),
        other => BodyReadError::Io(std::io::Error::other(other.to_string())),
    }
}

/// Reads a response body up to `limit` decoded bytes via `ureq-web`.
#[cfg(target_arch = "wasm32")]
pub fn read_body_bytes_limited(
    body: &mut ureq_web::Body,
    limit: u64,
) -> Result<Vec<u8>, BodyReadError> {
    body.with_config().limit(limit).read_to_vec().map_err(map_web_error)
}

/// Reads a response body as strict UTF-8 up to `limit` decoded bytes via `ureq-web`.
#[cfg(target_arch = "wasm32")]
pub fn read_body_string_limited(
    body: &mut ureq_web::Body,
    limit: u64,
) -> Result<String, BodyReadError> {
    body.with_config().limit(limit).read_to_string().map_err(map_web_error)
}

/// Reads a response body as UTF-8 up to `limit` decoded bytes via `ureq-web`, matching
/// `ureq_web::Body::read_to_string()`.
#[cfg(target_arch = "wasm32")]
pub fn read_body_string_lossy_limited(
    body: &mut ureq_web::Body,
    limit: u64,
) -> Result<String, BodyReadError> {
    read_body_string_limited(body, limit)
}
