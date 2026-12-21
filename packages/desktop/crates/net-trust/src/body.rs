//! Post-decompression response-body readers and transparent `rune-deflate` gzip middleware for
//! `ureq` (native) and `ureq-web` (`wasm32`).
//!
//! Native `ureq` agents built from `crate::agent_config*` disable `ureq`'s `gzip` feature and
//! instead install `GzipMiddleware`, which requests `Accept-Encoding: gzip` on non-`HEAD`,
//! non-`Range` requests whose initial request URI is non-loopback (when the caller did not specify
//! `Accept-Encoding`; `ureq` runs middleware outside its redirect loop and `ureq-proto` retains
//! `Accept-Encoding`, so it is not re-evaluated per redirect hop), and wraps `gzip`/`x-gzip`
//! responses (including on redirected hops) in `rune_deflate::Decoder` *before* handing the `Body`
//! back to callers (stripping `Content-Encoding` and `Content-Length`, matching `ureq`'s `gzip`
//! feature).
//! Wrapping `Body::with_config().limit(u64::MAX).reader()` with
//! `std::io::Read::take(limit.saturating_add(1))` bounds the decompressed stream so gzip bombs
//! cannot exhaust memory and valid payloads near `limit` with gzip framing overhead are not
//! rejected.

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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use gzip::GzipMiddleware;

#[cfg(not(target_arch = "wasm32"))]
mod gzip {
    use std::io::{self, Read};
    use std::net::IpAddr;

    use rune_deflate::{Decoder, Format};
    use ureq::http::header::{
        ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, HeaderMap, HeaderValue, RANGE,
    };
    use ureq::http::{Method, Request, Response};
    use ureq::middleware::{Middleware, MiddlewareNext};
    use ureq::{Body, Error, SendBody};

    /// Transparent `rune-deflate` gzip middleware replacing `ureq`'s `gzip` feature.
    ///
    /// Adds `Accept-Encoding: gzip` on non-`HEAD`, non-`Range` requests whose initial request URI
    /// is non-loopback when no `Accept-Encoding` header was supplied (`ureq` runs middleware
    /// outside its redirect loop and `ureq-proto` retains `Accept-Encoding`, so this is not
    /// re-evaluated per redirect hop), and wraps single-coding `gzip`/`x-gzip` responses (including
    /// on redirected hops) in a streaming `GzipBodyReader` while stripping `Content-Encoding` and
    /// `Content-Length`.
    pub(crate) struct GzipMiddleware;

    impl Middleware for GzipMiddleware {
        fn handle(
            &self,
            mut request: Request<SendBody<'_>>,
            next: MiddlewareNext<'_>,
        ) -> Result<Response<Body>, Error> {
            let is_head = request.method() == Method::HEAD;
            let headers = request.headers();
            let has_accept_encoding = headers.contains_key(ACCEPT_ENCODING);
            let has_range = headers.contains_key(RANGE);
            // Evaluated against the initial request URI only; `ureq` runs middleware outside its
            // redirect loop and `ureq-proto` retains `Accept-Encoding` across redirect hops.
            let is_loopback = request.uri().host().is_some_and(is_loopback_host);
            if !is_head && !has_accept_encoding && !has_range && !is_loopback {
                request
                    .headers_mut()
                    .insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
            }

            let response = next.handle(request)?;
            let status = response.status();
            if is_head
                || status.is_informational()
                || matches!(status.as_u16(), 204 | 304)
                || !is_gzip_content_encoding(response.headers())
            {
                return Ok(response);
            }

            let (mut parts, body) = response.into_parts();
            let mime_type = body.mime_type().map(str::to_owned);
            let charset = body.charset().map(str::to_owned);
            parts.headers.remove(CONTENT_ENCODING);
            parts.headers.remove(CONTENT_LENGTH);

            let raw = body.into_with_config().limit(u64::MAX).reader();
            let mut builder = Body::builder();
            if let Some(mime) = mime_type {
                builder = builder.mime_type(mime);
            }
            if let Some(charset) = charset {
                builder = builder.charset(charset);
            }
            Ok(Response::from_parts(parts, builder.reader(GzipBodyReader::new(raw))))
        }
    }

    fn is_loopback_host(host: &str) -> bool {
        let host = host.trim_end_matches('.');
        if host.eq_ignore_ascii_case("localhost")
            || (host.len() > 10 && host.as_bytes()[host.len() - 10..].eq_ignore_ascii_case(b".localhost"))
        {
            return true;
        }
        let bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
        bare.parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
    }

    fn is_gzip_content_encoding(headers: &HeaderMap) -> bool {
        let mut found_gzip = false;
        for value in headers.get_all(CONTENT_ENCODING) {
            let Ok(text) = value.to_str() else {
                return false;
            };
            for token in text.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                if token.eq_ignore_ascii_case("gzip") || token.eq_ignore_ascii_case("x-gzip") {
                    if found_gzip {
                        return false;
                    }
                    found_gzip = true;
                } else if !token.eq_ignore_ascii_case("identity") {
                    return false;
                }
            }
        }
        found_gzip
    }

    struct OneBytePrefix<R> {
        first: Option<u8>,
        rest: R,
    }

    impl<R: Read> Read for OneBytePrefix<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if let Some(byte) = self.first.take() {
                buf[0] = byte;
                return Ok(1);
            }
            self.rest.read(buf)
        }
    }

    enum GzipReaderState<R> {
        Pending(R),
        Decoding(Box<Decoder<OneBytePrefix<R>>>),
        Done,
        Failed(io::ErrorKind),
    }

    /// Defers constructing `rune_deflate::Decoder` until the first wire byte arrives so empty
    /// 0-byte `Content-Encoding: gzip` bodies return `Ok(0)` (for statuses other than
    /// `HEAD`/`1xx`/`204`/`304`, which `GzipMiddleware` skips — an intentional behavior change
    /// from `flate2 1.1.10`, which returned `UnexpectedEof`) and unread or finished responses retain
    /// no decoder buffers.
    struct GzipBodyReader<R> {
        state: GzipReaderState<R>,
    }

    impl<R> GzipBodyReader<R> {
        fn new(reader: R) -> Self {
            Self { state: GzipReaderState::Pending(reader) }
        }
    }

    fn latched_error(kind: io::ErrorKind) -> io::Error {
        io::Error::new(kind, "gzip decoder failed after prior I/O error")
    }

    impl<R: Read> Read for GzipBodyReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return match self.state {
                    GzipReaderState::Failed(kind) => Err(latched_error(kind)),
                    _ => Ok(0),
                };
            }
            loop {
                match std::mem::replace(&mut self.state, GzipReaderState::Done) {
                    GzipReaderState::Pending(mut reader) => {
                        let mut first = [0u8; 1];
                        match reader.read(&mut first) {
                            Ok(0) => return Ok(0),
                            Ok(_) => {
                                let prefixed =
                                    OneBytePrefix { first: Some(first[0]), rest: reader };
                                self.state = GzipReaderState::Decoding(Box::new(Decoder::new(
                                    prefixed,
                                    Format::Gzip,
                                )));
                            }
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                                self.state = GzipReaderState::Pending(reader);
                            }
                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                self.state = GzipReaderState::Pending(reader);
                                return Err(err);
                            }
                            Err(err) => {
                                self.state = GzipReaderState::Failed(err.kind());
                                return Err(err);
                            }
                        }
                    }
                    GzipReaderState::Decoding(mut decoder) => match decoder.read(buf) {
                        Ok(0) => return Ok(0),
                        Ok(n) => {
                            self.state = GzipReaderState::Decoding(decoder);
                            return Ok(n);
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            self.state = GzipReaderState::Decoding(decoder);
                            return Err(err);
                        }
                        Err(err) => {
                            self.state = GzipReaderState::Failed(err.kind());
                            return Err(err);
                        }
                    },
                    GzipReaderState::Done => return Ok(0),
                    GzipReaderState::Failed(kind) => {
                        self.state = GzipReaderState::Failed(kind);
                        return Err(latched_error(kind));
                    }
                }
            }
        }
    }
}
