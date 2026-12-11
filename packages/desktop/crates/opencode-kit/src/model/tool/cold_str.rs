//! Compact on-demand zstd/deflate string storage for settled [`super::ToolPayload`], [`crate::model::ReasoningText`], [`crate::model::ProseText`], and [`crate::model::SessionMetadata`] fields.
//!
//! Settled strings (`>= 512 B` by default, or caller threshold via `from_str_min_len`) that shrink below `7/8` of their raw length are compressed once
//! (`zstd -1` on native via thread-local contexts, `flate2` fast deflate on `wasm32`, matching
//! [`crate::model::cold_chunks`]) while keeping O(1) `raw_len` reads without decompression.
//! Unsettled/streaming calls stay `Plain`, so `session.tool.progress` never recompresses per
//! delta; strings that miss the `7/8` ratio are marked `Incompressible` so subsequent
//! `shrink_settled` passes never retry them.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use super::codemode::{is_shared_raw_json, shared_raw_json};

/// Minimum uncompressed byte length before attempting compression.
pub(crate) const COLD_STR_MIN_BYTES: usize = 512;

/// Compact string slot: `Empty`, zero-copy `Plain`/`Incompressible`, or zstd/deflate `Compressed`.
#[derive(Clone, Debug)]
pub(crate) enum ColdStr {
    Empty,
    Plain(Arc<str>),
    /// Settled string meeting the compression threshold that did not shrink below `7/8`; kept plain and never retried.
    Incompressible(Arc<str>),
    Compressed { raw_len: u32, data: Arc<[u8]> },
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ColdStr>() <= 24);

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static ZSTD_COMPRESSOR: std::cell::RefCell<Option<zstd::bulk::Compressor<'static>>> =
        const { std::cell::RefCell::new(None) };
    static ZSTD_DECOMPRESSOR: std::cell::RefCell<Option<zstd::bulk::Decompressor<'static>>> =
        const { std::cell::RefCell::new(None) };
}

/// Drops this thread's cached libzstd compression and decompression contexts (`~670 KiB+` C
/// `malloc` per thread) so idle UI and background worker threads release them back to the OS;
/// subsequent `ColdStr` operations recreate them lazily on demand.
pub fn release_tls_zstd_contexts() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        ZSTD_COMPRESSOR
            .try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = None;
                }
            })
            .ok();
        ZSTD_DECOMPRESSOR
            .try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = None;
                }
            })
            .ok();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn compress_raw(bytes: &[u8]) -> Option<Vec<u8>> {
    ZSTD_COMPRESSOR
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if slot.is_none() {
                    *slot = Some(zstd::bulk::Compressor::new(1).ok()?);
                }
                return slot.as_mut()?.compress(bytes).ok();
            }
            zstd::bulk::compress(bytes, 1).ok()
        })
        .unwrap_or_else(|_| zstd::bulk::compress(bytes, 1).ok())
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress_raw(data: &[u8], raw_len: usize) -> Option<Vec<u8>> {
    ZSTD_DECOMPRESSOR
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if slot.is_none() {
                    *slot = Some(zstd::bulk::Decompressor::new().ok()?);
                }
                return slot.as_mut()?.decompress(data, raw_len).ok();
            }
            zstd::bulk::decompress(data, raw_len).ok()
        })
        .unwrap_or_else(|_| zstd::bulk::decompress(data, raw_len).ok())
}

fn compress_if_smaller_min(bytes: &[u8], min_bytes: usize) -> Option<Vec<u8>> {
    if bytes.len() < min_bytes {
        return None;
    }
    let max_compressed = ((bytes.len() as u64) * 7 / 8) as usize;
    #[cfg(not(target_arch = "wasm32"))]
    {
        let compressed = compress_raw(bytes)?;
        (compressed.len() < max_compressed).then_some(compressed)
    }
    #[cfg(target_arch = "wasm32")]
    {
        use std::io::Write as _;
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(bytes).ok()?;
        let compressed = enc.finish().ok()?;
        (compressed.len() < max_compressed).then_some(compressed)
    }
}

fn compress_if_smaller(bytes: &[u8]) -> Option<Vec<u8>> {
    compress_if_smaller_min(bytes, COLD_STR_MIN_BYTES)
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress_to_string(data: &[u8], raw_len: usize) -> Option<String> {
    let out = decompress_raw(data, raw_len)?;
    if out.len() != raw_len {
        return None;
    }
    String::from_utf8(out).ok()
}

#[cfg(target_arch = "wasm32")]
fn decompress_to_string(data: &[u8], raw_len: usize) -> Option<String> {
    use std::io::Read as _;
    let mut out = Vec::with_capacity(raw_len);
    flate2::read::DeflateDecoder::new(data)
        .take((raw_len as u64).saturating_add(1))
        .read_to_end(&mut out)
        .ok()?;
    if out.len() != raw_len {
        return None;
    }
    String::from_utf8(out).ok()
}

fn utf8_prefix(out: Vec<u8>) -> Option<String> {
    match String::from_utf8(out) {
        Ok(s) => Some(s),
        Err(e) => {
            // Trailing partial UTF-8 codepoint (1..=3 B) is expected when stopping at `max_bytes`;
            // any interior invalid byte indicates stream corruption.
            debug_assert!(e.utf8_error().error_len().is_none(), "ColdStr prefix UTF-8 corruption");
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).ok()
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress_prefix(data: &[u8], max_bytes: usize) -> Option<String> {
    use std::io::Read as _;
    let mut out = Vec::with_capacity(max_bytes.min(8192));
    let dec = zstd::stream::read::Decoder::with_buffer(data).ok()?;
    dec.take(max_bytes as u64).read_to_end(&mut out).ok()?;
    utf8_prefix(out)
}

#[cfg(target_arch = "wasm32")]
fn decompress_prefix(data: &[u8], max_bytes: usize) -> Option<String> {
    use std::io::Read as _;
    let mut out = Vec::with_capacity(max_bytes.min(8192));
    flate2::read::DeflateDecoder::new(data)
        .take(max_bytes as u64)
        .read_to_end(&mut out)
        .ok()?;
    utf8_prefix(out)
}

impl ColdStr {
    #[inline]
    pub(crate) fn from_arc(arc: Arc<str>) -> Self {
        if arc.is_empty() { Self::Empty } else { Self::Plain(arc) }
    }

    #[inline]
    pub(crate) fn from_raw_json_plain(s: &str) -> Self {
        if s.is_empty() { Self::Empty } else { Self::Plain(shared_raw_json(s)) }
    }

    #[inline]
    pub(crate) fn from_str_plain(s: &str) -> Self {
        if s.is_empty() { Self::Empty } else { Self::Plain(Arc::from(s)) }
    }

    /// Compresses `s` once when `s.len() >= min_bytes` and compression shrinks below `7/8`,
    /// keeping shorter strings `Plain` and incompressible strings `Incompressible`.
    pub(crate) fn from_str_min_len(s: &str, min_bytes: usize) -> Self {
        if s.is_empty() {
            return Self::Empty;
        }
        if s.len() < min_bytes {
            return Self::Plain(Arc::from(s));
        }
        if let Ok(raw_len) = u32::try_from(s.len())
            && let Some(c) = compress_if_smaller_min(s.as_bytes(), min_bytes)
        {
            return Self::Compressed { raw_len, data: Arc::from(c) };
        }
        Self::Incompressible(Arc::from(s))
    }

    pub(crate) fn compress_str(s: &str) -> Self {
        Self::from_str_min_len(s, COLD_STR_MIN_BYTES)
    }

    pub(crate) fn compress_raw_json(s: &str) -> Self {
        if s.is_empty() {
            return Self::Empty;
        }
        if s.len() < COLD_STR_MIN_BYTES {
            return Self::Plain(shared_raw_json(s));
        }
        if let Ok(raw_len) = u32::try_from(s.len())
            && let Some(c) = compress_if_smaller(s.as_bytes())
        {
            return Self::Compressed { raw_len, data: Arc::from(c) };
        }
        Self::Incompressible(shared_raw_json(s))
    }

    #[inline]
    pub(crate) fn can_compress(&self) -> bool {
        matches!(self, Self::Plain(s) if s.len() >= COLD_STR_MIN_BYTES && !is_shared_raw_json(s))
    }

    /// Attempts to compress a `Plain` field `>= 512 B`, marking misses `Incompressible` so future
    /// `shrink_settled` passes never retry. Returns `true` only when compressed bytes shrunk.
    pub(crate) fn compress_in_place(&mut self) -> bool {
        let Self::Plain(s) = self else {
            return false;
        };
        if s.len() < COLD_STR_MIN_BYTES || is_shared_raw_json(s) {
            return false;
        }
        if let Ok(raw_len) = u32::try_from(s.len())
            && let Some(c) = compress_if_smaller(s.as_bytes())
        {
            *self = Self::Compressed { raw_len, data: Arc::from(c) };
            return true;
        }
        let arc = match std::mem::replace(self, Self::Empty) {
            Self::Plain(arc) => arc,
            other => {
                *self = other;
                return false;
            }
        };
        *self = Self::Incompressible(arc);
        false
    }

    /// Restores a `Compressed` field back to `Plain` when transitioning into an unsettled/running
    /// state so streaming mutations keep all fields uncompressed.
    pub(crate) fn ensure_plain(&mut self) {
        if let Self::Compressed { raw_len, data } = self {
            let decoded = decompress_to_string(data, *raw_len as usize);
            debug_assert!(decoded.is_some(), "ColdStr decompression failed");
            let s = decoded.unwrap_or_default();
            *self = if s.is_empty() { Self::Empty } else { Self::Plain(Arc::from(s)) };
        }
    }

    #[inline]
    pub(crate) fn as_plain_str(&self) -> Option<&str> {
        match self {
            Self::Empty => Some(""),
            Self::Plain(s) | Self::Incompressible(s) => Some(s),
            Self::Compressed { .. } => None,
        }
    }

    #[inline]
    pub(crate) fn as_cow(&self) -> Cow<'_, str> {
        match self {
            Self::Empty => Cow::Borrowed(""),
            Self::Plain(s) | Self::Incompressible(s) => Cow::Borrowed(s),
            Self::Compressed { raw_len, data } => {
                let decoded = decompress_to_string(data, *raw_len as usize);
                debug_assert!(decoded.is_some(), "ColdStr decompression failed");
                Cow::Owned(decoded.unwrap_or_default())
            }
        }
    }

    /// Bounded UTF-8 prefix (`<= max_bytes`), streaming only the leading bytes when compressed.
    pub(crate) fn prefix(&self, max_bytes: usize) -> Cow<'_, str> {
        if max_bytes == 0 {
            return Cow::Borrowed("");
        }
        match self {
            Self::Empty => Cow::Borrowed(""),
            Self::Plain(s) | Self::Incompressible(s) => {
                Cow::Borrowed(&s[..s.floor_char_boundary(s.len().min(max_bytes))])
            }
            Self::Compressed { raw_len, data } => {
                if max_bytes >= *raw_len as usize {
                    return self.as_cow();
                }
                let decoded = decompress_prefix(data, max_bytes);
                debug_assert!(decoded.is_some(), "ColdStr prefix decompression failed");
                Cow::Owned(decoded.unwrap_or_default())
            }
        }
    }

    #[inline]
    pub(crate) fn raw_len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Plain(s) | Self::Incompressible(s) => s.len(),
            Self::Compressed { raw_len, .. } => *raw_len as usize,
        }
    }

    #[inline]
    pub(crate) fn resident_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Plain(s) | Self::Incompressible(s) => {
                if is_shared_raw_json(s) { 0 } else { s.len() }
            }
            Self::Compressed { data, .. } => data.len(),
        }
    }

    /// Returns deduplicated `(resident_bytes, raw_bytes)` for this `ColdStr`, tracking the backing
    /// `Arc` allocation identity in `seen` so unique resident and raw totals match apples-to-apples.
    #[inline]
    pub(crate) fn resident_and_raw_bytes_dedup(&self, seen: &mut HashSet<usize>) -> (usize, usize) {
        match self {
            Self::Empty => (0, 0),
            Self::Plain(s) | Self::Incompressible(s) => {
                if s.is_empty() || is_shared_raw_json(s) {
                    (0, 0)
                } else if seen.insert(Arc::as_ptr(s).cast::<()>() as usize) {
                    (s.len(), s.len())
                } else {
                    (0, 0)
                }
            }
            Self::Compressed { raw_len, data } => {
                if data.is_empty() {
                    (0, 0)
                } else if seen.insert(Arc::as_ptr(data).cast::<()>() as usize) {
                    (data.len(), *raw_len as usize)
                } else {
                    (0, 0)
                }
            }
        }
    }

    #[inline]
    pub(crate) fn resident_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        self.resident_and_raw_bytes_dedup(seen).0
    }

    #[inline]
    pub(crate) fn is_compressed(&self) -> bool {
        matches!(self, Self::Compressed { .. })
    }

    /// Lock-safe equality comparing identical representations without decompressing.
    #[inline]
    pub(crate) fn eq_encoded(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Empty, Self::Empty) => true,
            (
                Self::Plain(a) | Self::Incompressible(a),
                Self::Plain(b) | Self::Incompressible(b),
            ) => Arc::ptr_eq(a, b) || a == b,
            (
                Self::Compressed { raw_len: la, data: da },
                Self::Compressed { raw_len: lb, data: db },
            ) => la == lb && (Arc::ptr_eq(da, db) || da == db),
            _ => false,
        }
    }
}

impl PartialEq for ColdStr {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Empty, Self::Empty) => true,
            (
                Self::Plain(a) | Self::Incompressible(a),
                Self::Plain(b) | Self::Incompressible(b),
            ) => Arc::ptr_eq(a, b) || a == b,
            (
                Self::Compressed { raw_len: la, data: da },
                Self::Compressed { raw_len: lb, data: db },
            ) => {
                la == lb
                    && (Arc::ptr_eq(da, db) || da == db || *self.as_cow() == *other.as_cow())
            }
            _ => self.raw_len() == other.raw_len() && *self.as_cow() == *other.as_cow(),
        }
    }
}

impl Eq for ColdStr {}
