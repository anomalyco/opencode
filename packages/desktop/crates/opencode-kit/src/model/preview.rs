//! A session's first screen in a compact binary form: the messages the timeline draws when the
//! session opens, as the app parsed them, with what its user messages keep beside them (files,
//! path cards, comments, mentions, when each was sent). The app's database keeps one per open
//! session and hands the shown one to the first frame, so a restored session paints its
//! messages before any server answers, with no `serde_json::Value` trees built on boot.
//!
//! The layout is private to this module and versioned ([`MIN_VERSION`]..=[`VERSION`]): older
//! compatible versions decode cleanly while writes emit [`VERSION`] (`[8, count, codec, payload]`,
//! `codec`: `0` raw, `1` `zstd -1` native, `2` raw deflate `wasm32`); unknown versions decode as
//! none, and the session waits for the server as it would without a preview.

use std::sync::Arc;

use super::cold_chunks::{read_assistant_core, read_compaction, read_notice_core, write_assistant_core, write_compaction, write_notice_core};
use super::{Attachment, Message, ModelRef, Outcome, ProseText, Tokens, ToolPayload, intern_model};
use crate::mention::{MentionKind, UserMention};
use crate::prompt::PathAttachment;
use crate::quote::PromptComment;
mod search;
pub use search::for_each_search_body;

/// Oldest layout [`decode`] still reads (`2`/`4`/`5` pre-`ToolPayload`, `3` `context_tokens`, `6` raw `ToolPayload`, `7` `codec`).
pub const MIN_VERSION: u8 = 2;
/// First layout version that writes the 1-byte compression codec tag after `count`.
const FIRST_CODEC_VERSION: u8 = 7;
/// Current layout version written by [`encode`].
pub const VERSION: u8 = 8;
const HEADER_FIXED: usize = 2; // version byte + codec byte (excludes count varint)
const CODEC_RAW: u8 = 0;
#[cfg(not(target_arch = "wasm32"))]
const CODEC_ZSTD: u8 = 1;
#[cfg(target_arch = "wasm32")]
const CODEC_DEFLATE: u8 = 2;
/// Skip compression below 512 B (negligible savings; avoids frame header overhead).
const COMPRESS_MIN_BYTES: usize = 512;
/// Hard ceiling on decompressed body bytes (8 MiB); larger single messages stay raw for round-trip.
const MAX_DECOMPRESSED_BYTES: usize = 8 << 20;
/// Caps libzstd's internal sliding window to `2^23 = 8 MiB` matching [`MAX_DECOMPRESSED_BYTES`].
#[cfg(not(target_arch = "wasm32"))]
const ZSTD_WINDOW_LOG_MAX: u32 = 23;
/// Inline files larger than this keep only name and kind (the server fills bytes) so previews stay small.
pub(super) const INLINE_MAX: usize = 4 * 1024;

fn varint_len(mut v: usize) -> usize {
    let mut n = 1;
    while v >= 0x80 { v >>= 7; n += 1; }
    n
}

fn encode_varint(mut v: u64, out: &mut [u8; 10]) -> &[u8] {
    let mut i = 0;
    while v >= 0x80 {
        out[i] = (v & 0x7f) as u8 | 0x80;
        v >>= 7;
        i += 1;
    }
    out[i] = v as u8;
    &out[..=i]
}

fn is_supported_codec(codec: u8) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { matches!(codec, CODEC_RAW | CODEC_ZSTD) }
    #[cfg(target_arch = "wasm32")]
    { matches!(codec, CODEC_RAW | CODEC_DEFLATE) }
}

pub(super) fn compress_smaller(body: &[u8]) -> Option<(u8, Vec<u8>)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::tool::ColdStr::with_zstd_compressed_tls(body, |c| {
            (c.len() < body.len()).then(|| (CODEC_ZSTD, c.to_vec()))
        })?
    }
    #[cfg(target_arch = "wasm32")]
    {
        let c = rune_deflate::compress_raw(body, 1);
        (c.len() < body.len()).then_some((CODEC_DEFLATE, c))
    }
}

fn decompress_body(codec: u8, src: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    if src.is_empty() { return None; }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if codec != CODEC_ZSTD { return None; }
        if let Ok(Some(raw_len)) = zstd::zstd_safe::get_frame_content_size(src)
            && raw_len <= max_bytes as u64
            && let Ok(len) = usize::try_from(raw_len)
            && zstd::zstd_safe::find_frame_compressed_size(src) == Ok(src.len())
            && let Some(out) = super::tool::ColdStr::decompress_frame_exact(src, len)
        { return Some(out); }
    }
    let mut out = Vec::with_capacity(src.len().saturating_mul(4).min(max_bytes).min(64 * 1024));
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Read as _;
        let mut dec = zstd::stream::read::Decoder::with_buffer(src).ok()?.single_frame();
        dec.window_log_max(ZSTD_WINDOW_LOG_MAX).ok()?;
        dec.by_ref().take((max_bytes as u64).saturating_add(1)).read_to_end(&mut out).ok()?;
        (out.len() <= max_bytes && dec.finish().is_empty()).then_some(out)
    }
    #[cfg(target_arch = "wasm32")]
    {
        if codec != CODEC_DEFLATE { return None; }
        let consumed = rune_deflate::decompress_raw_into(src, &mut out, max_bytes).ok()?;
        (consumed == src.len()).then_some(out)
    }
}

/// Uncompressed wire-format preview (`[VERSION, count_varint, CODEC_RAW, body...]`) serialized
/// directly from borrowed `&[Message]` slices without deep-cloning message trees, ready for
/// off-UI compression (`zstd --fast=1` native, fast deflate on `wasm32`) via [`RawEncoded::finish`].
#[must_use]
pub struct RawEncoded {
    raw: Vec<u8>,
    header_len: usize,
    count: usize,
}

impl RawEncoded {
    /// Number of messages serialized into this payload.
    pub fn count(&self) -> usize { self.count }

    /// Compresses the body when `>= 512 B` and smaller, matching [`encode_suffix_within`] / [`encode_prefix_within`].
    pub fn finish(self) -> Vec<u8> { finish_packed(self.raw, self.header_len) }

    /// Returns the uncompressed versioned wire payload (`[VERSION, count_varint, CODEC_RAW, body...]`)
    /// without running compression, remaining 100% backwards-compatible with [`decode`] and [`count`].
    pub fn into_raw(self) -> Vec<u8> { self.raw }

    /// Finalizes into valid `v7` wire bytes within `max_bytes`: returns `CODEC_RAW` when already
    /// in budget, otherwise compresses (returning `[VERSION, 0, CODEC_RAW]` if still oversized).
    pub fn finish_raw_or_compress_within(self, max_bytes: usize) -> Vec<u8> {
        if self.raw.len() <= max_bytes {
            return self.raw;
        }
        let packed = finish_packed(self.raw, self.header_len);
        if packed.len() <= max_bytes {
            packed
        } else {
            vec![VERSION, 0, CODEC_RAW]
        }
    }
}

fn write_raw_header(dst: &mut [u8], mut count: usize) {
    dst[0] = VERSION;
    let mut i = 1;
    loop {
        let byte = (count & 0x7f) as u8;
        count >>= 7;
        if count == 0 {
            dst[i] = byte;
            dst[i + 1] = CODEC_RAW;
            return;
        }
        dst[i] = byte | 0x80;
        i += 1;
    }
}

fn write_packed_frame(header_prefix: &[u8], codec: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(header_prefix.len() + 1 + payload.len());
    out.extend_from_slice(header_prefix);
    out.push(codec);
    out.extend_from_slice(payload);
    out
}

fn try_pack_raw(raw: &[u8], header_len: usize) -> Option<Vec<u8>> {
    let body = &raw[header_len..];
    if !(COMPRESS_MIN_BYTES..=MAX_DECOMPRESSED_BYTES).contains(&body.len()) { return None; }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::tool::ColdStr::with_zstd_compressed_tls(body, |c| {
            (c.len() < body.len()).then(|| write_packed_frame(&raw[..header_len - 1], CODEC_ZSTD, c))
        })?
    }
    #[cfg(target_arch = "wasm32")]
    {
        let (codec, c) = compress_smaller(body)?;
        Some(write_packed_frame(&raw[..header_len - 1], codec, &c))
    }
}

fn finish_packed(raw: Vec<u8>, header_len: usize) -> Vec<u8> {
    try_pack_raw(&raw, header_len).unwrap_or(raw)
}

#[cfg(not(target_arch = "wasm32"))]
fn finish_scratch(scratch: &mut Vec<u8>, header_len: usize) -> Vec<u8> {
    try_pack_raw(scratch, header_len).unwrap_or_else(|| {
        if scratch.capacity() > super::tool::ColdStr::MAX_RETAINED_TLS_SCRATCH_CAP { std::mem::take(scratch) } else { scratch.to_vec() }
    })
}

/// Encodes `messages`, oldest first.
pub fn encode(messages: &[Message]) -> Vec<u8> {
    if messages.is_empty() { return vec![VERSION, 0, CODEC_RAW]; }
    let header_len = HEADER_FIXED + varint_len(messages.len());
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::tool::ColdStr::with_preview_raw_scratch(|scratch| {
            super::tool::ColdStr::reserve_tls_scratch(scratch, header_len);
            let (raw, header_len, _) = write_suffix_within(std::mem::take(scratch), messages, 0, usize::MAX);
            *scratch = raw;
            finish_scratch(scratch, header_len)
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let (raw, header_len, _) = write_suffix_within(Vec::with_capacity(header_len.max(4096)), messages, 0, usize::MAX);
        finish_packed(raw, header_len)
    }
}

/// Returns `(start, header_len, body_len)` for the longest suffix of non-empty `messages` whose
/// uncompressed serialized length fits in `max_bytes`, always keeping at least the last message.
fn plan_suffix(messages: &[Message], max_bytes: usize) -> (usize, usize, usize) {
    let (mut count, mut body_len) = (0usize, 0usize);
    for m in messages.iter().rev() {
        let next_count = count + 1;
        let next_header = HEADER_FIXED.saturating_add(varint_len(next_count));
        if count > 0 && next_header.saturating_add(body_len) >= max_bytes { break; }
        let mut counter = W::counter();
        message(&mut counter, m);
        let next_body = body_len.saturating_add(counter.len());
        if count > 0 && next_header.saturating_add(next_body) > max_bytes { break; }
        count = next_count;
        body_len = next_body;
    }
    (messages.len() - count, HEADER_FIXED + varint_len(count), body_len)
}

/// Serializes `messages[start..]` into `buf`, shrinking from the front if concurrent `user_extras`
/// store growth pushed the written frame past `max_bytes` while `count > 1`.
fn write_suffix_within(mut buf: Vec<u8>, messages: &[Message], mut start: usize, max_bytes: usize) -> (Vec<u8>, usize, usize) {
    loop {
        let slice = &messages[start..];
        let header_len = HEADER_FIXED + varint_len(slice.len());
        buf.clear();
        buf.resize(header_len, 0);
        let mut w = W::from_vec(buf);
        for m in slice { message(&mut w, m); }
        buf = w.into_inner();
        if slice.len() == 1 || buf.len() <= max_bytes {
            write_raw_header(&mut buf[..header_len], slice.len());
            return (buf, header_len, slice.len());
        }
        start += 1;
        start += plan_suffix(&messages[start..], max_bytes).0;
    }
}

/// Serializes the longest suffix of `messages` whose uncompressed length fits in `max_bytes`
/// into an uncompressed [`RawEncoded`] buffer (always keeping at least the last message when
/// `messages` is non-empty, skipping `> 4 KiB` inline blobs immediately). Call
/// [`RawEncoded::finish`] to compress.
pub fn encode_suffix_raw_within(messages: &[Message], max_bytes: usize) -> RawEncoded {
    if messages.is_empty() {
        return RawEncoded { raw: vec![VERSION, 0, CODEC_RAW], header_len: HEADER_FIXED + 1, count: 0 };
    }
    let (start, header_len, body_len) = plan_suffix(messages, max_bytes);
    let (raw, header_len, count) =
        write_suffix_within(Vec::with_capacity(header_len.saturating_add(body_len)), messages, start, max_bytes);
    RawEncoded { raw, header_len, count }
}

/// Encodes the longest suffix of `messages` whose uncompressed serialized length fits in
/// `max_bytes` (then compresses the body when `>= 512 B` and strictly smaller), always keeping
/// at least the last message when `messages` is non-empty (O(max_bytes) instead of O(N²)).
pub fn encode_suffix_within(messages: &[Message], max_bytes: usize) -> Vec<u8> {
    if messages.is_empty() { return vec![VERSION, 0, CODEC_RAW]; }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (start, header_len, body_len) = plan_suffix(messages, max_bytes);
        super::tool::ColdStr::with_preview_raw_scratch(|scratch| {
            super::tool::ColdStr::reserve_tls_scratch(scratch, header_len.saturating_add(body_len));
            let (raw, header_len, _) = write_suffix_within(std::mem::take(scratch), messages, start, max_bytes);
            *scratch = raw;
            finish_scratch(scratch, header_len)
        })
    }
    #[cfg(target_arch = "wasm32")]
    { encode_suffix_raw_within(messages, max_bytes).finish() }
}

/// Serializes at least `min_count` messages from the start of `messages`, then appends further
/// messages while the uncompressed total stays within `grow_limit`, into a single uncompressed
/// [`RawEncoded`] buffer. Returns `None` if the uncompressed result exceeds `hard_limit`.
pub fn encode_prefix_raw_within(messages: &[Message], min_count: usize, grow_limit: usize, hard_limit: usize) -> Option<RawEncoded> {
    let min_count = min_count.min(messages.len());
    let max_header = HEADER_FIXED + varint_len(messages.len());
    let mut buf = Vec::with_capacity(4096.min(hard_limit).max(max_header));
    buf.resize(max_header, 0);
    let mut w = W::from_vec(buf);
    for m in &messages[..min_count] {
        message(&mut w, m);
        if HEADER_FIXED.saturating_add(varint_len(min_count)).saturating_add(w.len() - max_header) > hard_limit { return None; }
    }
    let mut count = min_count;
    for m in &messages[min_count..] {
        if HEADER_FIXED.saturating_add(varint_len(count + 1)).saturating_add(w.len() - max_header) >= grow_limit { break; }
        let prev = w.len();
        message(&mut w, m);
        if HEADER_FIXED.saturating_add(varint_len(count + 1)).saturating_add(w.len() - max_header) > grow_limit {
            w.truncate(prev);
            break;
        }
        count += 1;
    }
    let mut raw = w.into_inner();
    let body_len = raw.len() - max_header;
    let header_len = HEADER_FIXED + varint_len(count);
    if header_len.saturating_add(body_len) > hard_limit { return None; }
    if header_len < max_header {
        raw.copy_within(max_header.., header_len);
        raw.truncate(header_len + body_len);
    }
    write_raw_header(&mut raw[..header_len], count);
    Some(RawEncoded { raw, header_len, count })
}

/// Encodes at least `min_count` messages from the start of `messages`, then appends further
/// messages while the uncompressed total stays within `grow_limit` (then compresses when `>= 512 B`
/// and strictly smaller). Returns `None` if the uncompressed result exceeds `hard_limit`.
pub fn encode_prefix_within(messages: &[Message], min_count: usize, grow_limit: usize, hard_limit: usize) -> Option<Vec<u8>> {
    encode_prefix_raw_within(messages, min_count, grow_limit, hard_limit).map(RawEncoded::finish)
}

/// Decodes what [`encode`] wrote, putting each user message's files, path cards, comments,
/// mentions and send time back where the timeline reads them. None for other bytes.
pub fn decode(bytes: &[u8]) -> Option<Vec<Message>> { read(bytes, Extras::Restore) }

/// Reads message bodies for an offline index. Unlike restoring a timeline, this never
/// populates global attachment, path or comment stores for sessions nobody opened and skips
/// compressing settled tool/reasoning fields that the caller immediately discards.
pub fn decode_for_search(bytes: &[u8]) -> Option<Vec<Message>> { read(bytes, Extras::Skip) }

fn supported(version: u8) -> bool { (MIN_VERSION..=VERSION).contains(&version) }

/// How many messages [`encode`]'s bytes hold, read from their uncompressed head in O(1).
pub fn count(bytes: &[u8]) -> Option<usize> {
    let mut r = R::new(bytes);
    let version = r.u8()?;
    if !supported(version) { return None; }
    let n = r.n()?;
    (version < FIRST_CODEC_VERSION || is_supported_codec(r.u8()?)).then_some(n)
}

#[derive(Clone, Copy)]
enum Extras { Restore, Skip }

fn read(bytes: &[u8], extras: Extras) -> Option<Vec<Message>> {
    let mut r = R::new(bytes);
    let version = r.u8()?;
    if !supported(version) { return None; }
    let n = r.n()?;
    if version < FIRST_CODEC_VERSION {
        return read_messages(&mut r, n, version, extras);
    }
    let codec = r.u8()?;
    let payload = &bytes[r.at..];
    if codec == CODEC_RAW {
        let mut body = R::new(payload);
        return read_messages(&mut body, n, version, extras);
    }
    let raw = decompress_body(codec, payload, MAX_DECOMPRESSED_BYTES)?;
    let mut body = R::new(&raw);
    read_messages(&mut body, n, version, extras)
}

fn read_messages(r: &mut R<'_>, n: usize, version: u8, extras: Extras) -> Option<Vec<Message>> {
    let mut out = Vec::with_capacity(n.min(4096));
    for _ in 0..n { out.push(read_message(r, version, extras)?); }
    r.is_eof().then_some(out)
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Stack-allocated streaming 64-bit word-chunked FNV-1a hasher and logical wire-byte counter
/// (`0 B` heap allocation, `0` decompressions). Cold/settled string slots hash their in-memory
/// representation tag and payload/digest via `write_repr` while keeping `len` equal to wire size.
struct ChunkHasher {
    hash: u64,
    len: usize,
    tail: [u8; 8],
    tail_len: usize,
}

impl ChunkHasher {
    const fn new() -> Self { Self { hash: FNV_OFFSET, len: 0, tail: [0; 8], tail_len: 0 } }

    #[inline]
    fn write_byte(&mut self, b: u8) { self.len += 1; self.feed_byte(b); }

    #[inline]
    fn feed_byte(&mut self, b: u8) {
        self.tail[self.tail_len] = b;
        self.tail_len += 1;
        if self.tail_len == 8 {
            let w = u64::from_le_bytes(self.tail);
            self.hash = (self.hash ^ w).wrapping_mul(FNV_PRIME);
            self.tail_len = 0;
        }
    }

    #[inline]
    fn write_slice(&mut self, bytes: &[u8]) { self.len += bytes.len(); self.feed_slice(bytes); }

    #[inline]
    fn feed_slice(&mut self, mut bytes: &[u8]) {
        if bytes.is_empty() { return; }
        if self.tail_len > 0 {
            let need = 8 - self.tail_len;
            if bytes.len() < need {
                self.tail[self.tail_len..self.tail_len + bytes.len()].copy_from_slice(bytes);
                self.tail_len += bytes.len();
                return;
            }
            self.tail[self.tail_len..8].copy_from_slice(&bytes[..need]);
            let w = u64::from_le_bytes(self.tail);
            self.hash = (self.hash ^ w).wrapping_mul(FNV_PRIME);
            self.tail_len = 0;
            bytes = &bytes[need..];
        }
        let chunks = bytes.chunks_exact(8);
        let rem = chunks.remainder();
        for c in chunks {
            let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            self.hash = (self.hash ^ w).wrapping_mul(FNV_PRIME);
        }
        if !rem.is_empty() {
            self.tail[..rem.len()].copy_from_slice(rem);
            self.tail_len = rem.len();
        }
    }

    #[inline]
    fn write_repr(&mut self, tag: u8, raw_len: usize, bytes: &[u8]) {
        self.len = self.len.saturating_add(varint_len(raw_len)).saturating_add(raw_len);
        self.feed_byte(tag);
        self.feed_slice(&(raw_len as u64).to_le_bytes());
        self.feed_slice(&(bytes.len() as u64).to_le_bytes());
        self.feed_slice(bytes);
    }

    #[inline]
    fn finish(self) -> (usize, u64) {
        let mut h = self.hash;
        for &b in &self.tail[..self.tail_len] { h = (h ^ u64::from(b)).wrapping_mul(FNV_PRIME); }
        (self.len, h ^ (self.len as u64).rotate_left(17))
    }
}

enum WireSink {
    Buf(Vec<u8>),
    Hash(ChunkHasher),
    Count(usize),
}

pub(super) struct W(WireSink);

impl W {
    fn from_vec(v: Vec<u8>) -> Self { Self(WireSink::Buf(v)) }
    pub(super) fn counter() -> Self { Self(WireSink::Count(0)) }
    pub(super) fn with_capacity(cap: usize) -> Self { Self(WireSink::Buf(Vec::with_capacity(cap))) }
    pub(super) fn hasher() -> Self { Self(WireSink::Hash(ChunkHasher::new())) }
    pub(super) fn into_inner(self) -> Vec<u8> {
        match self.0 { WireSink::Buf(v) => v, WireSink::Hash(_) | WireSink::Count(_) => Vec::new() }
    }
    pub(super) fn finish_hash(self) -> (usize, u64) {
        match self.0 { WireSink::Hash(h) => h.finish(), WireSink::Buf(v) => (v.len(), 0), WireSink::Count(n) => (n, 0) }
    }
    pub(super) fn len(&self) -> usize {
        match &self.0 { WireSink::Buf(v) => v.len(), WireSink::Hash(h) => h.len, WireSink::Count(n) => *n }
    }
    pub(super) fn truncate(&mut self, len: usize) {
        if let WireSink::Buf(v) = &mut self.0 { v.truncate(len); }
    }
    #[inline]
    pub(super) fn push(&mut self, b: u8) {
        match &mut self.0 {
            WireSink::Buf(v) => v.push(b),
            WireSink::Hash(h) => h.write_byte(b),
            WireSink::Count(n) => *n = n.saturating_add(1),
        }
    }
    #[inline]
    fn extend_slice(&mut self, bytes: &[u8]) {
        match &mut self.0 {
            WireSink::Buf(v) => v.extend_from_slice(bytes),
            WireSink::Hash(h) => h.write_slice(bytes),
            WireSink::Count(n) => *n = n.saturating_add(bytes.len()),
        }
    }

    pub(super) fn u64(&mut self, v: u64) {
        let mut hdr = [0u8; 10];
        self.extend_slice(encode_varint(v, &mut hdr));
    }
    pub(super) fn n(&mut self, v: usize) { self.u64(v as u64); }
    pub(super) fn i(&mut self, v: i64) { self.u64(((v << 1) ^ (v >> 63)) as u64); }
    pub(super) fn b(&mut self, v: bool) { self.push(u8::from(v)); }
    pub(super) fn f(&mut self, v: f64) { self.extend_slice(&v.to_le_bytes()); }
    pub(super) fn s(&mut self, v: &str) { self.bytes(v.as_bytes()); }
    /// Writes a cold/settled field for `Buf` or `Count`; callers handle `Hash` via `write_repr`.
    fn write_cold(&mut self, expected: usize, write: impl FnOnce(&mut Vec<u8>) -> bool) {
        match &mut self.0 {
            WireSink::Buf(v) => {
                let mut hdr = [0u8; 10];
                let prefix_pos = v.len();
                v.extend_from_slice(encode_varint(expected as u64, &mut hdr));
                let data_start = v.len();
                if write(v) {
                    debug_assert_eq!(v.len() - data_start, expected);
                } else {
                    // Corrupt compressed payload degrades to `""` identically to `ColdStr::as_cow()`.
                    v.truncate(prefix_pos);
                    v.push(0);
                }
            }
            WireSink::Count(n) => { *n = n.saturating_add(varint_len(expected)).saturating_add(expected); }
            WireSink::Hash(_) => {}
        }
    }
    pub(super) fn cold_str(&mut self, s: &super::tool::ColdStr) {
        if let WireSink::Hash(h) = &mut self.0 { let (t, n, b) = s.raw_hash_parts(); h.write_repr(t, n, b); }
        else if let Some(p) = s.as_plain_str() { self.s(p); }
        else { self.write_cold(s.raw_len(), |v| s.write_into_vec(v)); }
    }
    pub(super) fn prose(&mut self, s: &ProseText) {
        if let WireSink::Hash(h) = &mut self.0 {
            if let Some(p) = s.as_live_str() { h.write_repr(u8::from(s.is_settled()), p.len(), p.as_bytes()); }
            else { h.write_repr(2, s.len(), &s.content_hash().to_le_bytes()); }
        } else if let Some(p) = s.as_live_str() { self.s(p); }
        else { self.write_cold(s.len(), |v| s.write_into_vec(v)); }
    }
    pub(super) fn reasoning(&mut self, s: &super::ReasoningText) {
        if let WireSink::Hash(h) = &mut self.0 {
            if let Some(p) = s.as_live_str() { h.write_repr(0, p.len(), p.as_bytes()); }
            else { h.write_repr(1, s.len(), &s.content_hash().to_le_bytes()); }
        } else if let Some(p) = s.as_live_str() { self.s(p); }
        else { self.write_cold(s.len(), |v| s.write_into_vec(v)); }
    }
    pub(super) fn opt_cold_str(&mut self, v: Option<&super::tool::ColdStr>) {
        self.b(v.is_some());
        if let Some(v) = v { self.cold_str(v); }
    }
    pub(super) fn bytes(&mut self, v: &[u8]) { self.n(v.len()); self.extend_slice(v); }
    pub(super) fn os(&mut self, v: Option<&str>) { self.b(v.is_some()); if let Some(v) = v { self.s(v); } }
    pub(super) fn oi(&mut self, v: Option<i64>) { self.b(v.is_some()); if let Some(v) = v { self.i(v); } }
}

pub(super) struct R<'a> { b: &'a [u8], at: usize, scratch: Vec<u8> }

impl<'a> R<'a> {
    pub(super) fn new(b: &'a [u8]) -> Self { Self { b, at: 0, scratch: Vec::new() } }
    pub(super) fn is_eof(&self) -> bool { self.at == self.b.len() }
    pub(super) fn u8(&mut self) -> Option<u8> { let v = *self.b.get(self.at)?; self.at += 1; Some(v) }
    pub(super) fn u64(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.u8()?;
            if shift == 63 && byte > 1 { return None; }
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 { return Some(v); }
        }
        None
    }
    pub(super) fn n(&mut self) -> Option<usize> { usize::try_from(self.u64()?).ok() }
    pub(super) fn i(&mut self) -> Option<i64> { let v = self.u64()?; Some(((v >> 1) as i64) ^ -((v & 1) as i64)) }
    pub(super) fn b(&mut self) -> Option<bool> { Some(self.u8()? != 0) }
    pub(super) fn f(&mut self) -> Option<f64> {
        let end = self.at.checked_add(8)?;
        let v = self.b.get(self.at..end)?;
        self.at = end;
        Some(f64::from_le_bytes(v.try_into().ok()?))
    }
    pub(super) fn raw(&mut self) -> Option<&'a [u8]> {
        let n = self.n()?;
        let v = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(v)
    }
    pub(super) fn str_slice(&mut self) -> Option<&'a str> { std::str::from_utf8(self.raw()?).ok() }
    pub(super) fn s(&mut self) -> Option<String> { self.str_slice().map(str::to_owned) }
    pub(super) fn os(&mut self) -> Option<Option<String>> { if self.b()? { self.s().map(Some) } else { Some(None) } }
    pub(super) fn oi(&mut self) -> Option<Option<i64>> { if self.b()? { self.i().map(Some) } else { Some(None) } }
}

fn message(w: &mut W, m: &Message) {
    match m {
        Message::User { id, text } => { w.push(0); w.s(id); w.prose(text); user_extras(w, id); }
        Message::Assistant(a) => { w.push(1); write_assistant_core(w, a, false); }
        Message::Note { id, text, failed, step } => { w.push(2); w.s(id); w.s(text); w.b(*failed); write_assistant_core(w, step, false); }
        Message::Compaction(c) => { w.push(3); write_compaction(w, c); }
        Message::Notice(n) => { w.push(4); write_notice_core(w, n, false); }
    }
}

fn read_message(r: &mut R<'_>, version: u8, extras: Extras) -> Option<Message> {
    Some(match r.u8()? {
        0 => {
            let id = r.s()?;
            let raw = r.str_slice()?;
            let text = match extras {
                Extras::Restore => ProseText::settled(raw),
                Extras::Skip => ProseText::live(raw.to_owned()),
            };
            match extras { Extras::Restore => read_user_extras(r, &id, version)?, Extras::Skip => skip_extras(r, version)? }
            Message::User { id, text }
        }
        1 => Message::Assistant(read_assistant_core(r, Some(version), matches!(extras, Extras::Restore))?),
        2 => Message::Note { id: r.s()?, text: r.s()?, failed: r.b()?, step: Box::new(read_assistant_core(r, Some(version), matches!(extras, Extras::Restore))?) },
        3 => Message::Compaction(read_compaction(r, false)?),
        4 => Message::Notice(read_notice_core(r, false)?),
        _ => return None,
    })
}

/// What a user message keeps beside its text, from the stores the timeline reads.
fn user_extras(w: &mut W, id: &str) {
    write_files(w, &super::user_files(id), Some(INLINE_MAX));
    let paths = crate::mention::user_path_attachments(id);
    w.n(paths.len());
    for p in paths.iter() {
        w.s(&p.name);
        w.s(&p.mime);
        w.s(&p.path);
    }
    let comments = crate::quote::user_comments(id);
    w.s(&if comments.is_empty() { String::new() } else { serde_json::to_string(&*comments).unwrap_or_default() });
    let mentions = crate::mention::user_mentions(id);
    w.n(mentions.len());
    for m in mentions.iter() {
        w.n(m.range.start);
        w.n(m.range.end);
        w.push(match m.kind {
            MentionKind::Agent => 0,
            MentionKind::Skill => 1,
            MentionKind::File => 2,
            MentionKind::Directory => 3,
            MentionKind::Session => 4,
            MentionKind::Image => 5,
        });
    }
    w.oi(super::user_created(id));
    w.s(super::user_agent(id).as_deref().unwrap_or(""));
}

fn skip_extras(r: &mut R<'_>, version: u8) -> Option<()> {
    for _ in 0..r.n()? { r.raw()?; r.raw()?; r.raw()?; if r.b()? { r.raw()?; } }
    for _ in 0..r.n()? { r.raw()?; r.raw()?; r.raw()?; }
    r.raw()?;
    for _ in 0..r.n()? { r.n()?; r.n()?; r.u8()?; }
    r.oi()?;
    if version >= 8 { r.raw()?; }
    Some(())
}

fn read_user_extras(r: &mut R<'_>, id: &str, version: u8) -> Option<()> {
    let files = read_files(r)?;
    if !files.is_empty() { super::attachment::restore_user_files(id, files); }
    let paths = (0..r.n()?).map(|_| Some(PathAttachment { name: r.s()?, mime: r.s()?, path: r.s()?, mentions: Vec::new() })).collect::<Option<Vec<_>>>()?;
    if !paths.is_empty() { crate::mention::restore_user_path_attachments(id, paths); }
    // Comments are few and rare: their own small JSON.
    let comments = r.s()?;
    if !comments.is_empty() {
        crate::quote::restore_user_comments(id, serde_json::from_str::<Vec<PromptComment>>(&comments).unwrap_or_default());
    }
    let mentions = (0..r.n()?)
        .map(|_| {
            let range = r.n()?..r.n()?;
            let kind = match r.u8()? {
                0 => MentionKind::Agent,
                1 => MentionKind::Skill,
                2 => MentionKind::File,
                3 => MentionKind::Directory,
                4 => MentionKind::Session,
                5 => MentionKind::Image,
                _ => MentionKind::File,
            };
            Some(UserMention { range, kind })
        })
        .collect::<Option<Vec<_>>>()?;
    if !mentions.is_empty() { crate::mention::restore_user_mentions(id, mentions); }
    if let Some(at) = r.oi()? {
        super::restore_user_created(id, at);
    }
    if version >= 8 {
        let agent = r.s()?;
        if !agent.is_empty() { super::set_user_agent(id, &agent); }
    }
    Some(())
}

pub(super) fn write_files(w: &mut W, files: &[Attachment], cap: Option<usize>) {
    w.n(files.len());
    for Attachment { mime, name, bytes, media } in files {
        w.s(mime);
        w.s(name);
        w.bytes(if cap.is_none_or(|max| bytes.len() <= max) { bytes } else { &[] });
        w.os(media.as_deref());
    }
}

pub(super) fn read_files(r: &mut R<'_>) -> Option<Vec<Attachment>> {
    (0..r.n()?).map(|_| Some(Attachment { mime: r.s()?, name: r.s()?, bytes: Arc::from(r.raw()?), media: r.os()? })).collect()
}

pub(super) fn write_tokens(w: &mut W, t: Option<&Tokens>) {
    w.b(t.is_some());
    if let Some(&Tokens { input, output, cache_read, cache_write, reasoning }) = t {
        for v in [input, output, cache_read, cache_write, reasoning] { w.u64(v); }
    }
}

pub(super) fn read_tokens(r: &mut R<'_>) -> Option<Option<Tokens>> {
    if !r.b()? { return Some(None); }
    Some(Some(Tokens { input: r.u64()?, output: r.u64()?, cache_read: r.u64()?, cache_write: r.u64()?, reasoning: r.u64()? }))
}

pub(super) fn write_model(w: &mut W, m: Option<&ModelRef>) {
    w.b(m.is_some());
    if let Some(ModelRef { id, provider, variant }) = m { w.s(id); w.s(provider); w.s(variant); }
}

pub(super) fn read_model(r: &mut R<'_>) -> Option<Option<Arc<ModelRef>>> {
    if !r.b()? { return Some(None); }
    Some(Some(intern_model(ModelRef { id: r.s()?, provider: r.s()?, variant: r.s()? })))
}

pub(super) fn outcome_byte(o: Outcome) -> u8 {
    match o { Outcome::Completed => 0, Outcome::Error => 1, Outcome::Cancelled => 2 }
}

pub(super) fn read_outcome(r: &mut R<'_>, strict: bool) -> Option<Outcome> {
    Some(match r.u8()? {
        0 => Outcome::Completed,
        1 => Outcome::Error,
        2 => Outcome::Cancelled,
        _ if !strict => Outcome::Cancelled,
        _ => return None,
    })
}

pub(super) fn read_legacy_tool_payload(r: &mut R<'_>, name: &str) -> Option<(Vec<Attachment>, ToolPayload)> {
    let mut buf = std::mem::take(&mut r.scratch);
    buf.clear();
    read_legacy_json(r, &mut buf, 0)?;
    let split = buf.len();
    let files = read_files(r)?;
    read_legacy_json(r, &mut buf, 0)?;
    let in_raw = std::str::from_utf8(&buf[..split]).ok()?;
    let meta_raw = std::str::from_utf8(&buf[split..]).ok()?;
    let payload = ToolPayload::from_preview(name, in_raw, meta_raw, None, None, None, None);
    r.scratch = buf;
    Some((files, payload))
}

fn read_legacy_json(r: &mut R<'_>, buf: &mut Vec<u8>, depth: usize) -> Option<()> {
    if depth > 128 { return None; }
    match r.u8()? {
        0 => buf.extend_from_slice(b"null"),
        1 => buf.extend_from_slice(b"false"),
        2 => buf.extend_from_slice(b"true"),
        3 => crate::json::to_writer_dyn(&mut *buf, &r.i()?).ok()?,
        4 => match serde_json::Number::from_f64(r.f()?) {
            Some(n) => crate::json::to_writer_dyn(&mut *buf, &n).ok()?,
            None => buf.extend_from_slice(b"null"),
        },
        5 => crate::json::to_writer_dyn(&mut *buf, r.str_slice()?).ok()?,
        6 => {
            let n = r.n()?;
            buf.push(b'[');
            for i in 0..n {
                if i > 0 { buf.push(b','); }
                read_legacy_json(r, buf, depth + 1)?;
            }
            buf.push(b']');
        }
        7 => {
            let n = r.n()?;
            buf.push(b'{');
            for i in 0..n {
                if i > 0 { buf.push(b','); }
                crate::json::to_writer_dyn(&mut *buf, r.str_slice()?).ok()?;
                buf.push(b':');
                read_legacy_json(r, buf, depth + 1)?;
            }
            buf.push(b'}');
        }
        _ => return None,
    }
    Some(())
}
