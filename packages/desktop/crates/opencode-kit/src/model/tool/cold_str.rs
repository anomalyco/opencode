//! Compact on-demand zstd/deflate string storage for settled [`super::ToolPayload`], [`crate::model::ReasoningText`], and [`crate::model::ProseText`] fields.
//!
//! Settled strings (`>= 512 B` by default, or caller threshold via `from_str_min_len`) that shrink below `7/8` of their raw length are compressed once
//! (`zstd --fast=1` / level `-1` on native via thread-local contexts, `rune-deflate` fast deflate on `wasm32`, matching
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
    static ZSTD_STREAM_DECODER: std::cell::RefCell<Option<zstd::stream::raw::Decoder<'static>>> =
        const { std::cell::RefCell::new(None) };
    static ZSTD_OUT_SCRATCH: std::cell::RefCell<Vec<u8>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static ZSTD_DECOMPRESS_SCRATCH: std::cell::RefCell<Vec<u8>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static PREVIEW_RAW_SCRATCH: std::cell::RefCell<Vec<u8>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(not(target_arch = "wasm32"))]
type TlsBufKey = std::thread::LocalKey<std::cell::RefCell<Vec<u8>>>;

/// Returns a borrowed TLS scratch buffer when dropped, clearing its contents and freeing any
/// one-off allocation above `ColdStr::MAX_RETAINED_TLS_SCRATCH_CAP` (or after a panic unwind).
#[cfg(not(target_arch = "wasm32"))]
struct ScratchGuard { key: &'static TlsBufKey, buf: Vec<u8>, from_tls: bool }
#[cfg(not(target_arch = "wasm32"))]
impl Drop for ScratchGuard {
    fn drop(&mut self) { return_tls_scratch(self.key, std::mem::take(&mut self.buf), self.from_tls); }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn take_tls_buf(key: &'static TlsBufKey) -> (Vec<u8>, bool) {
    let (mut buf, from_tls) = key
        .try_with(|c| c.try_borrow_mut().ok().map(|mut s| (std::mem::take(&mut *s), true)))
        .ok().flatten().unwrap_or_default();
    buf.clear();
    (buf, from_tls)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn return_tls_scratch(key: &'static TlsBufKey, mut buf: Vec<u8>, from_tls: bool) {
    buf.clear();
    if !from_tls || std::thread::panicking() || buf.capacity() == 0 || buf.capacity() > ColdStr::MAX_RETAINED_TLS_SCRATCH_CAP { return; }
    key.try_with(|c| { if let Ok(mut s) = c.try_borrow_mut() { *s = buf; } }).ok();
}

/// Takes a scratch `Vec<u8>` out of `key` for the duration of `f` so no `RefCell` borrow stays
/// held across `f` (preventing re-entrant borrow panics), then returns it via `ScratchGuard`.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn with_tls_scratch<R>(key: &'static TlsBufKey, f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
    let (buf, from_tls) = take_tls_buf(key);
    let mut guard = ScratchGuard { key, buf, from_tls };
    f(&mut guard.buf)
}

enum DecodedStr<'a> {
    Borrowed(&'a str),
    Scratch { text: String, #[cfg(not(target_arch = "wasm32"))] from_tls: bool },
}
#[cfg(not(target_arch = "wasm32"))]
impl Drop for DecodedStr<'_> {
    fn drop(&mut self) {
        if let Self::Scratch { text, from_tls } = self {
            return_tls_scratch(&ZSTD_DECOMPRESS_SCRATCH, std::mem::take(text).into_bytes(), *from_tls);
        }
    }
}
impl DecodedStr<'_> {
    #[inline]
    fn as_str(&self) -> &str { match self { Self::Borrowed(s) => s, Self::Scratch { text, .. } => text } }
}

#[cfg(not(target_arch = "wasm32"))]
fn release_tls_buf(key: &'static std::thread::LocalKey<std::cell::RefCell<Vec<u8>>>) {
    key.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = Vec::new();
        }
    })
    .ok();
}

/// Drops this thread's cached libzstd compression, bulk decompression, and optional streaming
/// prefix decoder contexts (`ZSTD_COMPRESSOR`, `ZSTD_DECOMPRESSOR`, and `ZSTD_STREAM_DECODER`,
/// each reset to `None` / `0 B` on rest; `~670 KiB+` C `malloc` per thread when active) and
/// bounded preview/zstd TLS scratch buffers so idle UI and background worker threads release them
/// back to the OS; subsequent operations recreate them lazily on demand.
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
        ZSTD_STREAM_DECODER
            .try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = None;
                }
            })
            .ok();
        release_tls_buf(&ZSTD_OUT_SCRATCH);
        release_tls_buf(&ZSTD_DECOMPRESS_SCRATCH);
        release_tls_buf(&PREVIEW_RAW_SCRATCH);
    }
}

fn compress_arc_if_smaller_min(bytes: &[u8], min_bytes: usize) -> Option<Arc<[u8]>> {
    if bytes.len() < min_bytes {
        return None;
    }
    let max_compressed = ((bytes.len() as u64) * 7 / 8) as usize;
    #[cfg(not(target_arch = "wasm32"))]
    {
        ColdStr::with_zstd_compressed_tls(bytes, |c| {
            (c.len() < max_compressed).then(|| Arc::<[u8]>::from(c))
        })?
    }
    #[cfg(target_arch = "wasm32")]
    {
        let compressed = rune_deflate::compress_raw(bytes, 1);
        (compressed.len() < max_compressed).then(|| Arc::<[u8]>::from(compressed))
    }
}

fn compress_arc_if_smaller(bytes: &[u8]) -> Option<Arc<[u8]>> {
    compress_arc_if_smaller_min(bytes, COLD_STR_MIN_BYTES)
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress_to_string(data: &[u8], raw_len: usize) -> Option<String> {
    String::from_utf8(ColdStr::decompress_frame_exact(data, raw_len)?).ok()
}

#[cfg(target_arch = "wasm32")]
fn decompress_to_string(data: &[u8], raw_len: usize) -> Option<String> {
    let out = rune_deflate::decompress_raw_limit(data, raw_len).ok()?;
    if out.len() != raw_len {
        return None;
    }
    String::from_utf8(out).ok()
}

fn utf8_prefix_or_buf(out: Vec<u8>) -> Result<String, Vec<u8>> {
    match String::from_utf8(out) {
        Ok(s) => Ok(s),
        Err(e) => {
            // Trailing partial UTF-8 codepoint (1..=3 B) is expected when stopping at `max_bytes`;
            // any interior invalid byte indicates stream corruption.
            let err = e.utf8_error();
            debug_assert!(err.error_len().is_none(), "ColdStr prefix UTF-8 corruption");
            let mut bytes = e.into_bytes();
            if err.error_len().is_some() { return Err(bytes); }
            bytes.truncate(err.valid_up_to());
            String::from_utf8(bytes).map_err(std::string::FromUtf8Error::into_bytes)
        }
    }
}

fn utf8_prefix(out: Vec<u8>) -> Option<String> { utf8_prefix_or_buf(out).ok() }

#[cfg(not(target_arch = "wasm32"))]
fn decompress_prefix_with_buf(
    dec: &mut zstd::stream::raw::Decoder<'_>,
    data: &[u8],
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> Option<usize> {
    use zstd::stream::raw::{InBuffer, Operation as _, OutBuffer};

    // Reset session state without freeing libzstd's context or internal buffers; this also clears
    // any unfinished prefix frame or prior decode error on the cached decoder.
    dec.reinit().ok()?;
    let mut input = InBuffer::around(data);
    let mut buf = [0u8; 4096];
    while out.len() < max_bytes {
        let want = (max_bytes - out.len()).min(buf.len());
        let before_in = input.pos();
        let (status, written) = {
            let mut output = OutBuffer::around(&mut buf[..want]);
            let status = dec.run(&mut input, &mut output).ok()?;
            (status, output.pos())
        };
        if written > 0 {
            out.extend_from_slice(&buf[..written]);
        }
        if status == 0 {
            break;
        }
        if input.pos() == before_in && written == 0 {
            return None;
        }
    }
    // Callers invoke this only when `max_bytes < raw_len`; a shorter frame indicates corruption.
    (out.len() == max_bytes).then_some(max_bytes)
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress_prefix_into_buf(data: &[u8], max_bytes: usize, out: &mut Vec<u8>) -> Option<usize> {
    let tls = ZSTD_STREAM_DECODER.try_with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return None };
        if slot.is_none() {
            let Ok(d) = zstd::stream::raw::Decoder::new() else { return Some(None) };
            *slot = Some(d);
        }
        let Some(dec) = slot.as_mut() else { return Some(None) };
        Some(decompress_prefix_with_buf(dec, data, max_bytes, out))
    });
    match tls {
        Ok(Some(res)) => res,
        Ok(None) | Err(_) => {
            let mut dec = zstd::stream::raw::Decoder::new().ok()?;
            decompress_prefix_with_buf(&mut dec, data, max_bytes, out)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress_prefix(data: &[u8], max_bytes: usize) -> Option<String> {
    let mut out = Vec::with_capacity(max_bytes.min(8192));
    decompress_prefix_into_buf(data, max_bytes, &mut out)?;
    utf8_prefix(out)
}

#[cfg(target_arch = "wasm32")]
fn decompress_prefix(data: &[u8], max_bytes: usize) -> Option<String> {
    // Stream only the leading raw RFC 1951 DEFLATE bytes without inflating multi-MB payloads or
    // enabling `rune-deflate/std`: feed a standard 32 KiB-window RFC 1950 header and stop once
    // `max_bytes` are written. Callers invoke this only when `max_bytes < raw_len`, before the
    // final-block Adler-32 trailer is reached.
    let mut inf = rune_deflate::ZlibInflater::new();
    inf.decompress(&[0x78, 0x01], &mut []).ok()?;
    let mut out = Vec::with_capacity(max_bytes.min(8192));
    let mut buf = [0u8; 4096];
    let mut pos = 0;
    while out.len() < max_bytes {
        let want = (max_bytes - out.len()).min(buf.len());
        let p = inf.decompress(&data[pos..], &mut buf[..want]).ok()?;
        pos += p.consumed;
        out.extend_from_slice(&buf[..p.written]);
        if p.done || (p.written == 0 && p.consumed == 0) {
            break;
        }
    }
    if out.len() < max_bytes {
        return None;
    }
    utf8_prefix(out)
}

/// Native zstd compression level (`--fast=1`): produces standard RFC 8878 frames while reducing
/// large-transcript `ColdStr` compression wall time at a small footprint tradeoff.
#[cfg(not(target_arch = "wasm32"))]
const COLD_STR_ZSTD_LEVEL: i32 = -1;
/// Caps the encoded zstd window to `2^18 = 256 KiB` (`<= preview.rs`'s `2^23`; smaller inputs clamp down).
#[cfg(not(target_arch = "wasm32"))]
const COLD_STR_ZSTD_WINDOW_LOG: u32 = 18;
/// Caps libzstd's decoder window limit to `2^23 = 8 MiB`, matching `preview.rs`.
#[cfg(not(target_arch = "wasm32"))]
const COLD_STR_ZSTD_DECODE_WINDOW_LOG_MAX: u32 = 23;

#[cfg(not(target_arch = "wasm32"))]
fn new_zstd_compressor() -> Option<zstd::bulk::Compressor<'static>> {
    let mut c = zstd::bulk::Compressor::new(COLD_STR_ZSTD_LEVEL).ok()?;
    c.set_parameter(zstd::zstd_safe::CParameter::WindowLog(COLD_STR_ZSTD_WINDOW_LOG)).ok()?;
    Some(c)
}

#[cfg(not(target_arch = "wasm32"))]
fn compress_into_scratch(bytes: &[u8], scratch: &mut Vec<u8>) -> Option<usize> {
    let bound = zstd::zstd_safe::compress_bound(bytes.len());
    scratch.clear();
    ColdStr::reserve_tls_scratch(scratch, bound);
    let tls = ZSTD_COMPRESSOR.try_with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return None };
        if slot.is_none() {
            let Some(c) = new_zstd_compressor() else { return Some(None) };
            *slot = Some(c);
        }
        let Some(compressor) = slot.as_mut() else { return Some(None) };
        Some(compressor.compress_to_buffer(bytes, &mut *scratch).ok())
    });
    match tls {
        Ok(Some(res)) => res,
        Ok(None) | Err(_) => new_zstd_compressor()?.compress_to_buffer(bytes, scratch).ok(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn new_zstd_decompressor() -> Option<zstd::bulk::Decompressor<'static>> {
    let mut d = zstd::bulk::Decompressor::new().ok()?;
    d.window_log_max(COLD_STR_ZSTD_DECODE_WINDOW_LOG_MAX).ok()?;
    Some(d)
}

#[cfg(not(target_arch = "wasm32"))]
fn with_zstd_decompressor<R>(
    f: impl FnOnce(&mut zstd::bulk::Decompressor<'static>) -> Option<R>,
) -> Option<R> {
    let mut f = Some(f);
    let tls = ZSTD_DECOMPRESSOR.try_with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return None };
        if slot.is_none() {
            let Some(d) = new_zstd_decompressor() else { return Some(None) };
            *slot = Some(d);
        }
        let Some(d) = slot.as_mut() else { return Some(None) };
        Some(f.take().and_then(|run| run(d)))
    });
    match tls {
        Ok(Some(res)) => res,
        Ok(None) | Err(_) => {
            let mut d = new_zstd_decompressor()?;
            f.and_then(|run| run(&mut d))
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress_into_scratch(data: &[u8], raw_len: usize, scratch: &mut Vec<u8>) -> Option<usize> {
    scratch.clear();
    ColdStr::reserve_tls_scratch(scratch, raw_len);
    with_zstd_decompressor(|d| d.decompress_to_buffer(data, scratch).ok())
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress_into_slice(data: &[u8], dst: &mut [u8]) -> Option<usize> {
    with_zstd_decompressor(|d| d.decompress_to_buffer(data, dst).ok())
}

impl ColdStr {
    /// Maximum capacity retained per thread-local preview/zstd staging buffer (`128 KiB`, covering
    /// typical settled `ColdStr`s and `48 KiB` boot previews; `<= 384 KiB` across all three slots).
    /// Larger spikes drop immediately on return; retained buffers are freed on idle by
    /// [`release_tls_zstd_contexts`].
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) const MAX_RETAINED_TLS_SCRATCH_CAP: usize = 128 << 10;

    /// Ensures `buf` can hold at least `needed` bytes, rounding up to powers of two (from `4 KiB`)
    /// only while `needed <= Self::MAX_RETAINED_TLS_SCRATCH_CAP`; larger one-off payloads reserve
    /// the exact `needed` length so spikes neither over-allocate nor stay pinned after drop.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn reserve_tls_scratch(buf: &mut Vec<u8>, needed: usize) {
        if buf.capacity() >= needed {
            return;
        }
        let cap = Self::MAX_RETAINED_TLS_SCRATCH_CAP;
        let target = if needed <= cap {
            needed.max(4096).checked_next_power_of_two().map_or(cap, |p| p.min(cap))
        } else {
            needed
        };
        buf.reserve_exact(target - buf.len());
    }

    /// Borrows this thread's bounded raw preview staging buffer for `f` and returns it on exit
    /// (freed on idle by [`release_tls_zstd_contexts`], or immediately if above
    /// [`Self::MAX_RETAINED_TLS_SCRATCH_CAP`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_preview_raw_scratch<R>(f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
        with_tls_scratch(&PREVIEW_RAW_SCRATCH, f)
    }

    /// Compresses `bytes` at `COLD_STR_ZSTD_LEVEL` (`--fast=1`, level `-1`) into this thread's bounded `ZSTD_OUT_SCRATCH` buffer
    /// using the cached `ZSTD_COMPRESSOR` context, then hands the exact compressed slice to `f`
    /// so callers never allocate an unshrunk `compress_bound` output `Vec`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_zstd_compressed_tls<R>(
        bytes: &[u8],
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        with_tls_scratch(&ZSTD_OUT_SCRATCH, |scratch| {
            let written = compress_into_scratch(bytes, scratch)?;
            Some(f(&scratch[..written]))
        })
    }

    /// Decompresses `bytes` (expecting exactly `raw_len` bytes) into this thread's bounded
    /// `ZSTD_DECOMPRESS_SCRATCH` buffer using the cached `ZSTD_DECOMPRESSOR` context, then hands
    /// the decoded slice to `f` without allocating a per-call decompressor or output `Vec`.
    /// Isolated from `ZSTD_OUT_SCRATCH` so nested `ColdStr::compress_str` calls inside `f`
    /// keep their own cached scratch buffer instead of contending and replacing it.
    /// Oversized buffers above [`Self::MAX_RETAINED_TLS_SCRATCH_CAP`] are freed when `f` returns, and
    /// re-entrant borrows fall back to a one-off decompressor/buffer.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_zstd_decompressed_tls<R>(
        bytes: &[u8],
        raw_len: usize,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        with_tls_scratch(&ZSTD_DECOMPRESS_SCRATCH, |scratch| {
            let written = decompress_into_scratch(bytes, raw_len, scratch)?;
            (written == raw_len).then(|| f(&scratch[..written]))
        })
    }

    /// Decompresses a known-size single zstd frame into one exact-capacity `Vec<u8>` via the cached
    /// `ZSTD_DECOMPRESSOR` (`0 B` streaming ring buffer, no pre-zero `memset`), falling back to a
    /// temporary decompressor on re-entrancy or TLS teardown. Returns `None` if `src` is empty,
    /// decoding fails, or the decoded length differs from `raw_len`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn decompress_frame_exact(src: &[u8], raw_len: usize) -> Option<Vec<u8>> {
        if src.is_empty() {
            return None;
        }
        if raw_len == 0 {
            let mut byte = [0u8; 1];
            let n = with_zstd_decompressor(|d| d.decompress_to_buffer(src, byte.as_mut_slice()).ok())?;
            return (n == 0).then(Vec::new);
        }
        let out = with_zstd_decompressor(|d| d.decompress(src, raw_len).ok())?;
        (out.len() == raw_len).then_some(out)
    }

    /// Decompresses raw DEFLATE `bytes` (expecting exactly `raw_len` bytes) via `rune_deflate`
    /// and hands the decoded slice to `f`, avoiding persistent TLS scratch retention in grow-only
    /// `wasm32` linear memory.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn with_zstd_decompressed_tls<R>(
        bytes: &[u8],
        raw_len: usize,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        let out = rune_deflate::decompress_raw_limit(bytes, raw_len).ok()?;
        (out.len() == raw_len).then(|| f(&out))
    }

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
            && let Some(data) = compress_arc_if_smaller_min(s.as_bytes(), min_bytes)
        {
            return Self::Compressed { raw_len, data };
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
            && let Some(data) = compress_arc_if_smaller(s.as_bytes())
        {
            return Self::Compressed { raw_len, data };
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
            && let Some(data) = compress_arc_if_smaller(s.as_bytes())
        {
            *self = Self::Compressed { raw_len, data };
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

    #[inline]
    pub(crate) fn as_plain_str(&self) -> Option<&str> {
        match self {
            Self::Empty => Some(""),
            Self::Plain(s) | Self::Incompressible(s) => Some(s),
            Self::Compressed { .. } => None,
        }
    }

    #[inline]
    pub(crate) fn as_arc(&self) -> Option<Arc<str>> {
        match self {
            Self::Plain(s) | Self::Incompressible(s) => Some(Arc::clone(s)),
            Self::Empty | Self::Compressed { .. } => None,
        }
    }

    /// Returns `(discriminant, raw_len, bytes)` of the in-memory representation for zero-allocation,
    /// zero-decompression hashing; any storage-state transition changes the discriminant.
    #[inline]
    pub(crate) fn raw_hash_parts(&self) -> (u8, usize, &[u8]) {
        match self {
            Self::Empty => (0, 0, &[]),
            Self::Plain(s) => (1, s.len(), s.as_bytes()),
            Self::Incompressible(s) => (2, s.len(), s.as_bytes()),
            Self::Compressed { raw_len, data } => (3, *raw_len as usize, &data[..]),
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

    #[inline(never)]
    fn decode_to_scratch(&self, max_bytes: usize) -> DecodedStr<'static> {
        let Self::Compressed { raw_len, data } = self else { return DecodedStr::Borrowed(""); };
        let (raw_len, full) = (*raw_len as usize, max_bytes >= *raw_len as usize);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (mut buf, from_tls) = take_tls_buf(&ZSTD_DECOMPRESS_SCRATCH);
            let written = if full {
                decompress_into_scratch(data, raw_len, &mut buf).filter(|&n| n == raw_len)
            } else {
                Self::reserve_tls_scratch(&mut buf, max_bytes.min(16_384));
                decompress_prefix_into_buf(data, max_bytes, &mut buf)
            };
            let res = match written {
                Some(n) => { buf.truncate(n); if full { String::from_utf8(buf).map_err(std::string::FromUtf8Error::into_bytes) } else { utf8_prefix_or_buf(buf) } }
                None => Err(buf),
            };
            debug_assert!(res.is_ok(), "{}", if full { "ColdStr decompression failed" } else { "ColdStr prefix decompression failed" });
            match res {
                Ok(text) => DecodedStr::Scratch { text, from_tls },
                Err(buf) => { return_tls_scratch(&ZSTD_DECOMPRESS_SCRATCH, buf, from_tls); DecodedStr::Borrowed("") }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let decoded = if full { decompress_to_string(data, raw_len) } else { decompress_prefix(data, max_bytes) };
            debug_assert!(decoded.is_some(), "{}", if full { "ColdStr decompression failed" } else { "ColdStr prefix decompression failed" });
            match decoded { Some(text) => DecodedStr::Scratch { text }, None => DecodedStr::Borrowed("") }
        }
    }

    /// Calls `f` with the uncompressed `&str`, reusing `ZSTD_DECOMPRESS_SCRATCH` on native so
    /// compressed reads skip a per-call `String` allocation while keeping `wasm32` scratch-free.
    #[inline]
    pub(crate) fn with_str<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        let s = match self.as_plain_str() { Some(s) => DecodedStr::Borrowed(s), None => self.decode_to_scratch(usize::MAX) };
        f(s.as_str())
    }

    /// Calls `f` with a bounded UTF-8 prefix (`<= max_bytes`), streaming only leading bytes into
    /// `ZSTD_DECOMPRESS_SCRATCH` on native when `max_bytes` is smaller than a compressed payload.
    #[inline]
    pub(crate) fn with_prefix_str<R>(&self, max_bytes: usize, f: impl FnOnce(&str) -> R) -> R {
        let s = match self.as_plain_str() {
            Some(s) => DecodedStr::Borrowed(&s[..s.floor_char_boundary(s.len().min(max_bytes))]),
            None if max_bytes == 0 => DecodedStr::Borrowed(""),
            None => self.decode_to_scratch(max_bytes),
        };
        f(s.as_str())
    }

    /// Appends the uncompressed UTF-8 bytes of `self` directly into `dst`, skipping intermediate
    /// `Vec<u8>` allocations on native zstd payloads. Returns `false` (leaving `dst` unchanged)
    /// when decompression or UTF-8 validation fails, matching [`Self::as_cow`]'s `""` fallback.
    pub(crate) fn write_into_vec(&self, dst: &mut Vec<u8>) -> bool {
        match self {
            Self::Empty => true,
            Self::Plain(s) | Self::Incompressible(s) => {
                dst.extend_from_slice(s.as_bytes());
                true
            }
            Self::Compressed { raw_len, data } => {
                let raw_len = *raw_len as usize;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let start = dst.len();
                    let Some(end) = start.checked_add(raw_len) else {
                        return false;
                    };
                    dst.resize(end, 0);
                    let ok = decompress_into_slice(data, &mut dst[start..end]).is_some_and(
                        |written| written == raw_len && std::str::from_utf8(&dst[start..end]).is_ok(),
                    );
                    debug_assert!(ok, "ColdStr decompression failed");
                    if !ok {
                        dst.truncate(start);
                    }
                    ok
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let decoded = decompress_to_string(data, raw_len);
                    debug_assert!(decoded.is_some(), "ColdStr decompression failed");
                    match decoded {
                        Some(s) => {
                            dst.extend_from_slice(s.as_bytes());
                            true
                        }
                        None => false,
                    }
                }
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
