//! Compact two-state storage for [`super::Part::Text`] and [`super::Message::User`] bodies.
//!
//! While streaming or unsettled (and for short `< 512 B` bodies), text stays an inline
//! [`String`] (`Live`) so delta appends, `TextAppendProof` lineage, and incremental Markdown
//! streaming borrow `&str` directly with zero extra heap indirection. On settle
//! (`Parts::shrink_settled`, wire-loaded completed turns, or settled user turns), bodies
//! `>= 512 B` transition to `Settled`: precomputing `(flags, content_hash)` and compressing via
//! [`super::tool::ColdStr`] (`zstd --fast=1` on native, fast deflate on `wasm32`, `Incompressible` on
//! misses). Unmounted scans, `transcript_refs_stamp`, structural hashes, and memory breakdowns
//! read precomputed length/flags/hash in O(1) with zero bytes decompressed.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::hash::{Hash, Hasher};

pub mod md_scan;

use super::shrink_string_slack;
use super::tool::{COLD_STR_MIN_BYTES, ColdStr};

/// Minimum UTF-8 byte length before boxing/compressing a settled prose body.
const PROSE_COMPRESS_MIN_BYTES: usize = COLD_STR_MIN_BYTES;

const FLAG_BLANK: u16 = 1 << 0;
const FLAG_HAS_FENCE: u16 = 1 << 1;
const FLAG_HAS_TICK: u16 = 1 << 2;
const FLAG_MAY_HAVE_MERMAID: u16 = 1 << 3;
const FLAG_MAY_HAVE_MATH: u16 = 1 << 4;
const FLAG_MAY_HAVE_SESSION_ID: u16 = 1 << 5;
const FLAG_HAS_IMAGE: u16 = 1 << 6;
const FLAG_HAS_URL: u16 = 1 << 7;
const FLAG_HAS_WWW: u16 = 1 << 8;
const FLAG_MAY_HAVE_VIDEO_LINK: u16 = 1 << 9;
const FLAG_MAY_HAVE_INLINE_MEDIA: u16 = 1 << 10;
const FLAG_HAS_PIPE: u16 = 1 << 11;

/// Fast, per-process-seeded 64-bit XXH3 content hash shared by [`ProseText`], [`super::ReasoningText`],
/// and in-memory UI caches/stamps (never persisted across runs).
#[inline]
pub fn content_hash_bytes(bytes: &[u8]) -> u64 {
    super::parse::lenient::hash64_bytes(bytes)
}

#[inline]
fn has_fence_marker(s: &str) -> bool {
    let bytes = s.as_bytes();
    memchr::memmem::find(bytes, b"```").is_some() || memchr::memmem::find(bytes, b"~~~").is_some()
}

#[inline]
fn has_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let Some(&first) = needle_lower.first() else {
        return true;
    };
    let upper = first.to_ascii_uppercase();
    let mut pos = 0;
    while let Some(off) = memchr::memchr2(first, upper, &haystack[pos..]) {
        let i = pos + off;
        if haystack.get(i..i + needle_lower.len()).is_some_and(|w| w.eq_ignore_ascii_case(needle_lower)) {
            return true;
        }
        pos = i + 1;
    }
    false
}

#[inline]
fn has_math_backslash(bytes: &[u8]) -> bool {
    let mut pos = 0;
    while let Some(off) = memchr::memchr(b'\\', &bytes[pos..]) {
        let i = pos + off;
        if bytes.get(i + 1).is_some_and(|&b| b == b'(' || b == b'[') {
            return true;
        }
        pos = i + 1;
    }
    false
}

fn scan_fence_info_kind(bytes: &[u8], start: usize, marker: &[u8; 3], flags: &mut u16) {
    const ALL: u16 = FLAG_HAS_FENCE | FLAG_MAY_HAVE_MERMAID | FLAG_MAY_HAVE_MATH;
    let mut pos = start;
    while (*flags & ALL) != ALL && pos < bytes.len() {
        let Some(off) = memchr::memmem::find(&bytes[pos..], marker) else {
            break;
        };
        *flags |= FLAG_HAS_FENCE;
        let info_start = pos + off + 3;
        let line_end = memchr::memchr(b'\n', &bytes[info_start..])
            .map_or(bytes.len(), |nl| info_start + nl);
        let info = &bytes[info_start..line_end];
        let has_escape = memchr::memchr2(b'&', b'\\', info).is_some();
        if (*flags & FLAG_MAY_HAVE_MERMAID) == 0 && (has_escape || has_ascii_ci(info, b"mermaid")) {
            *flags |= FLAG_MAY_HAVE_MERMAID;
        }
        if (*flags & FLAG_MAY_HAVE_MATH) == 0
            && (has_escape || has_ascii_ci(info, b"math") || has_ascii_ci(info, b"latex"))
        {
            *flags |= FLAG_MAY_HAVE_MATH;
        }
        pos = line_end.saturating_add(1);
    }
}

#[inline]
fn scan_fence_info_flags(bytes: &[u8], first_tick: Option<usize>) -> u16 {
    let mut flags = 0u16;
    if let Some(ft) = first_tick {
        scan_fence_info_kind(bytes, ft, b"```", &mut flags);
    }
    if (flags & (FLAG_HAS_FENCE | FLAG_MAY_HAVE_MERMAID | FLAG_MAY_HAVE_MATH))
        != (FLAG_HAS_FENCE | FLAG_MAY_HAVE_MERMAID | FLAG_MAY_HAVE_MATH)
    {
        scan_fence_info_kind(bytes, 0, b"~~~", &mut flags);
    }
    flags
}

#[inline]
fn has_video_link_marker(bytes: &[u8], first_lbracket: usize) -> bool {
    let tail = &bytes[first_lbracket..];
    memchr::memmem::find(tail, b"](").is_some()
        || memchr::memmem::find(tail, b"]:").is_some()
        || memchr::memchr(b'<', bytes).is_some_and(|lt| {
            let after = &bytes[lt + 1..];
            memchr::memchr(b':', after).is_some() && memchr::memchr(b'>', after).is_some()
        })
}

#[inline]
fn may_have_mermaid_str(s: &str) -> bool {
    let bytes = s.as_bytes();
    (scan_fence_info_flags(bytes, memchr::memchr(b'`', bytes)) & FLAG_MAY_HAVE_MERMAID) != 0
}

#[inline]
fn may_have_math_str(s: &str) -> bool {
    let bytes = s.as_bytes();
    memchr::memchr(b'$', bytes).is_some()
        || has_math_backslash(bytes)
        || (scan_fence_info_flags(bytes, memchr::memchr(b'`', bytes)) & FLAG_MAY_HAVE_MATH) != 0
}

#[inline]
fn may_have_video_link_str(s: &str) -> bool {
    let bytes = s.as_bytes();
    memchr::memchr(b'[', bytes).is_some_and(|lb| {
        has_video_link_marker(bytes, lb) && crate::path::mentions_video(s)
    })
}

fn compute_flags(s: &str) -> u16 {
    let bytes = s.as_bytes();
    let mut flags = 0u16;
    if s.trim().is_empty() {
        flags |= FLAG_BLANK;
    }
    let first_tick = memchr::memchr(b'`', bytes);
    flags |= scan_fence_info_flags(bytes, first_tick);
    if let Some(ft) = first_tick {
        flags |= FLAG_HAS_TICK;
        if crate::path::mentions_inline_media(&s[ft..]) {
            flags |= FLAG_MAY_HAVE_INLINE_MEDIA;
        }
    }
    if (flags & FLAG_MAY_HAVE_MATH) == 0
        && (memchr::memchr(b'$', bytes).is_some() || has_math_backslash(bytes))
    {
        flags |= FLAG_MAY_HAVE_MATH;
    }
    if memchr::memmem::find(bytes, b"ses_").is_some() {
        flags |= FLAG_MAY_HAVE_SESSION_ID;
    }
    if let Some(lb) = memchr::memchr(b'[', bytes) {
        if (lb > 0 && bytes[lb - 1] == b'!') || memchr::memmem::find(&bytes[lb..], b"![").is_some() {
            flags |= FLAG_HAS_IMAGE;
        }
        if has_video_link_marker(bytes, lb) && crate::path::mentions_video(s) {
            flags |= FLAG_MAY_HAVE_VIDEO_LINK;
        }
    }
    if memchr::memmem::find(bytes, b"://").is_some() {
        flags |= FLAG_HAS_URL;
    }
    if memchr::memmem::find(bytes, b"www.").is_some() {
        flags |= FLAG_HAS_WWW;
    }
    if memchr::memchr(b'|', bytes).is_some() {
        flags |= FLAG_HAS_PIPE;
    }
    flags
}

/// First-line Markdown classification for top half-leading trim (`rhythm::prose_top_inset`),
/// cached inside [`SettledProse`] padding so settled prose rhythm runs in O(1) without
/// decompression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ProseTopKind {
    Fence = 0,
    Body = 1,
    H1 = 2,
    H2 = 3,
    H3 = 4,
    H4 = 5,
}

fn classify_top(s: &str) -> ProseTopKind {
    let first = s.trim().lines().next().unwrap_or("");
    if first.starts_with("```") || first.starts_with("~~~") {
        return ProseTopKind::Fence;
    }
    let hashes = first.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &first[hashes..];
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            return match hashes {
                1 => ProseTopKind::H1,
                2 => ProseTopKind::H2,
                3 => ProseTopKind::H3,
                _ => ProseTopKind::H4,
            };
        }
    }
    ProseTopKind::Body
}

#[derive(Clone, Debug)]
struct SettledProse {
    body: ColdStr,
    hash: u64,
    flags: u16,
    md_wrap_lines: u16,
    md_nowrap_lines: u16,
    md_est_kind: u8,
    top_kind: ProseTopKind,
}

#[derive(Clone, Debug, Default)]
enum ProseStorage {
    #[default]
    Empty,
    Live(String),
    Settled(Box<SettledProse>),
}

/// Prose text with explicit `Empty` / `Live` / `Settled` storage (`32 B` inline on 64-bit,
/// matching `Part::Reasoning` so `Part` stays `<= 40 B` with zero extra `Box<String>` indirection
/// for live or short `< 512 B` bodies).
#[derive(Clone, Debug, Default)]
pub struct ProseText(ProseStorage);

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ProseText>() <= 32);
    assert!(size_of::<SettledProse>() <= 40);
};

impl ProseText {
    /// Minimum UTF-8 byte length before boxing/compressing a settled prose body.
    pub const COMPRESS_MIN_BYTES: usize = PROSE_COMPRESS_MIN_BYTES;

    /// Creates an unsettled/live prose slot (`Empty` when empty, inline `String` otherwise).
    #[inline]
    pub fn live(text: String) -> Self {
        if text.is_empty() {
            Self(ProseStorage::Empty)
        } else {
            Self(ProseStorage::Live(text))
        }
    }

    /// Creates a settled prose slot directly from `&str`: short bodies (`< 512 B`) stay an
    /// exact-fit `Live(String)` with zero box/Arc overhead, while `>= 512 B` bodies precompute
    /// flags/hash and compress into [`ColdStr`].
    pub fn settled(text: &str) -> Self {
        if text.is_empty() {
            return Self(ProseStorage::Empty);
        }
        if text.len() < PROSE_COMPRESS_MIN_BYTES {
            return Self(ProseStorage::Live(text.to_owned()));
        }
        let flags = compute_flags(text);
        let top_kind = classify_top(text);
        let md_est = md_scan::compute_canonical(text);
        let hash = content_hash_bytes(text.as_bytes());
        let body = ColdStr::compress_str(text);
        Self(ProseStorage::Settled(Box::new(SettledProse {
            body,
            hash,
            flags,
            md_wrap_lines: md_est.wrap_lines,
            md_nowrap_lines: md_est.nowrap_lines,
            md_est_kind: md_est.kind,
            top_kind,
        })))
    }

    /// Transitions a `Live` slot to settled storage in place: empty becomes `Empty`, `< 512 B`
    /// trims excess doubling slack, and `>= 512 B` compresses into `Settled(ColdStr)`.
    /// Idempotent on `Empty` and `Settled`.
    pub fn settle(&mut self) {
        match &mut self.0 {
            ProseStorage::Live(s) => {
                if s.is_empty() {
                    self.0 = ProseStorage::Empty;
                    return;
                }
                if s.len() < PROSE_COMPRESS_MIN_BYTES {
                    shrink_string_slack(s);
                    return;
                }
            }
            ProseStorage::Empty | ProseStorage::Settled(_) => return,
        }
        if let ProseStorage::Live(s) = std::mem::take(&mut self.0) {
            *self = Self::settled(&s);
        }
    }

    /// Trims excess doubling slack on a `Live` buffer without compressing (used at
    /// `session.text.ended` while the enclosing assistant step may still be open).
    pub fn shrink_live_slack(&mut self) {
        if let ProseStorage::Live(s) = &mut self.0 {
            if s.is_empty() {
                self.0 = ProseStorage::Empty;
            } else {
                shrink_string_slack(s);
            }
        }
    }

    /// Restores a `Settled` slot back to `Live` when a text part stays open across a page merge,
    /// keeping streaming appends and `TextAppendProof` on uncompressed `String`.
    pub fn ensure_live(&mut self) {
        if !matches!(self.0, ProseStorage::Settled(_)) {
            return;
        }
        if let ProseStorage::Settled(sp) = std::mem::take(&mut self.0) {
            let s = sp.body.as_cow().into_owned();
            self.0 = if s.is_empty() {
                ProseStorage::Empty
            } else {
                ProseStorage::Live(s)
            };
        }
    }

    /// Whether this slot is settled (`Empty` or `Settled`).
    #[inline]
    pub fn is_settled(&self) -> bool {
        matches!(self.0, ProseStorage::Empty | ProseStorage::Settled(_))
    }

    /// Replaces this slot with settled text (compressing `>= 512 B`).
    pub fn set_settled(&mut self, text: &str) {
        *self = Self::settled(text);
    }

    /// Replaces this slot with unsettled/live text.
    pub fn replace_live(&mut self, text: String) {
        *self = Self::live(text);
    }

    /// Clears this slot to `Empty`.
    #[inline]
    pub fn clear(&mut self) {
        self.0 = ProseStorage::Empty;
    }

    /// Appends a streaming delta, transitioning from `Empty` or `Settled` into `Live` if needed.
    pub fn push_str(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        match &mut self.0 {
            ProseStorage::Empty => {
                self.0 = ProseStorage::Live(delta.to_owned());
            }
            ProseStorage::Live(s) => s.push_str(delta),
            ProseStorage::Settled(sp) => {
                let mut s = String::with_capacity(sp.body.raw_len().saturating_add(delta.len()));
                s.push_str(&sp.body.as_cow());
                s.push_str(delta);
                self.0 = ProseStorage::Live(s);
            }
        }
    }

    /// Uncompressed UTF-8 byte length (`O(1)`, zero decompression).
    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            ProseStorage::Empty => 0,
            ProseStorage::Live(s) => s.len(),
            ProseStorage::Settled(sp) => sp.body.raw_len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the prose text is empty or whitespace-only (`O(1)` when settled, zero decompression).
    #[inline]
    pub fn is_blank(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => true,
            ProseStorage::Live(s) => s.trim().is_empty(),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_BLANK) != 0,
        }
    }

    /// Whether the text may contain a fenced code block (`O(1)` when settled, zero decompression).
    #[inline]
    pub fn may_have_fence(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => has_fence_marker(s),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_HAS_FENCE) != 0,
        }
    }

    /// Whether the text contains a backtick `` ` `` (`O(1)` when settled, zero decompression).
    #[inline]
    pub fn may_have_tick(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => s.contains('`'),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_HAS_TICK) != 0,
        }
    }

    /// Whether the text may contain a Mermaid fenced code block (`O(1)` when settled).
    #[inline]
    pub fn may_have_mermaid(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => may_have_mermaid_str(s),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_MAY_HAVE_MERMAID) != 0,
        }
    }

    /// Whether the text may contain inline or display math (`O(1)` when settled).
    #[inline]
    pub fn may_have_math(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => may_have_math_str(s),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_MAY_HAVE_MATH) != 0,
        }
    }

    /// Whether the text may mention a `ses_*` session ID (`O(1)` when settled).
    #[inline]
    pub fn may_have_session_id(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => s.contains("ses_"),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_MAY_HAVE_SESSION_ID) != 0,
        }
    }

    /// Whether the text may contain a Markdown image `![` (`O(1)` when settled).
    #[inline]
    pub fn may_have_image(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => s.contains("!["),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_HAS_IMAGE) != 0,
        }
    }

    /// Whether the text may contain a `://` URL (`O(1)` when settled).
    #[inline]
    pub fn may_have_url(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => s.contains("://"),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_HAS_URL) != 0,
        }
    }

    /// Whether the text contains `www.` (`O(1)` when settled, zero decompression).
    #[inline]
    pub fn may_have_www(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => s.contains("www."),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_HAS_WWW) != 0,
        }
    }

    /// Whether the text may contain a Markdown link to a video file (`O(1)` when settled, zero
    /// decompression).
    #[inline]
    pub fn may_have_video_link(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => may_have_video_link_str(s),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_MAY_HAVE_VIDEO_LINK) != 0,
        }
    }

    /// Whether the text may contain an inline-code media mention (`O(1)` when settled, zero
    /// decompression).
    #[inline]
    pub fn may_have_inline_media(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => crate::path::mentions_inline_media(s),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_MAY_HAVE_INLINE_MEDIA) != 0,
        }
    }

    /// Whether the text contains `|` (`O(1)` when settled, zero decompression).
    #[inline]
    pub fn may_have_pipe(&self) -> bool {
        match &self.0 {
            ProseStorage::Empty => false,
            ProseStorage::Live(s) => s.contains('|'),
            ProseStorage::Settled(sp) => (sp.flags & FLAG_HAS_PIPE) != 0,
        }
    }

    /// Returns the precomputed canonical-width lower-bound Markdown line count (`Some(None)` on
    /// bailout, `None` when unsettled or outside the cached width range) in O(1) without
    /// decompressing the body.
    #[inline]
    pub fn canonical_md_lines(&self, col_w_tenths: usize, wrap_code: bool) -> Option<Option<u16>> {
        match &self.0 {
            ProseStorage::Settled(sp) => md_scan::lookup_canonical(
                sp.md_wrap_lines,
                sp.md_nowrap_lines,
                sp.md_est_kind,
                col_w_tenths,
                wrap_code,
            ),
            ProseStorage::Empty | ProseStorage::Live(_) => None,
        }
    }

    /// Precomputed first-line Markdown kind (`O(1)` when settled, zero decompression).
    #[inline]
    pub fn top_kind(&self) -> ProseTopKind {
        match &self.0 {
            ProseStorage::Empty => ProseTopKind::Body,
            ProseStorage::Live(s) => classify_top(s),
            ProseStorage::Settled(sp) => sp.top_kind,
        }
    }

    /// Per-process-seeded XXH3-64 hash of the uncompressed UTF-8 bytes (`O(1)` when settled).
    #[inline]
    pub fn content_hash(&self) -> u64 {
        match &self.0 {
            ProseStorage::Empty => content_hash_bytes(&[]),
            ProseStorage::Live(s) => content_hash_bytes(s.as_bytes()),
            ProseStorage::Settled(sp) => sp.hash,
        }
    }

    /// Borrows the underlying text directly when uncompressed (`Empty`, `Live`, or plain `Settled`).
    #[inline]
    pub fn as_live_str(&self) -> Option<&str> {
        match &self.0 {
            ProseStorage::Empty => Some(""),
            ProseStorage::Live(s) => Some(s.as_str()),
            ProseStorage::Settled(sp) => sp.body.as_plain_str(),
        }
    }

    /// Returns the full prose text, decompressing on demand only for compressed settled slots.
    #[inline]
    pub fn as_cow(&self) -> Cow<'_, str> {
        match &self.0 {
            ProseStorage::Empty => Cow::Borrowed(""),
            ProseStorage::Live(s) => Cow::Borrowed(s.as_str()),
            ProseStorage::Settled(sp) => sp.body.as_cow(),
        }
    }

    /// Appends the uncompressed UTF-8 bytes of `self` directly into `dst`, delegating settled
    /// bodies to [`ColdStr::write_into_vec`] so native zstd payloads skip an intermediate `String`
    /// allocation. Returns `false` (leaving `dst` unchanged) when decompression or UTF-8 validation
    /// fails, matching [`Self::as_cow`]'s `""` fallback.
    #[inline]
    pub(crate) fn write_into_vec(&self, dst: &mut Vec<u8>) -> bool {
        match &self.0 {
            ProseStorage::Empty => true,
            ProseStorage::Live(s) => {
                dst.extend_from_slice(s.as_bytes());
                true
            }
            ProseStorage::Settled(sp) => sp.body.write_into_vec(dst),
        }
    }

    /// Calls `f` with the uncompressed `&str`, borrowing directly when live/plain and
    /// decompressing into thread-local scratch on native when compressed.
    #[inline]
    pub fn with_str<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        match &self.0 {
            ProseStorage::Empty => f(""),
            ProseStorage::Live(s) => f(s.as_str()),
            ProseStorage::Settled(sp) => sp.body.with_str(f),
        }
    }

    /// Calls `f` with a bounded UTF-8 prefix (`<= max_bytes`), borrowing directly when live/plain
    /// and streaming only the leading bytes into thread-local scratch on native when compressed.
    #[inline]
    pub fn with_prefix_str<R>(&self, max_bytes: usize, f: impl FnOnce(&str) -> R) -> R {
        if max_bytes == 0 {
            return f("");
        }
        match &self.0 {
            ProseStorage::Empty => f(""),
            ProseStorage::Live(s) => f(&s[..s.floor_char_boundary(s.len().min(max_bytes))]),
            ProseStorage::Settled(sp) => sp.body.with_prefix_str(max_bytes, f),
        }
    }

    /// Returns a bounded UTF-8 prefix (`<= max_bytes`), streaming only leading bytes when compressed.
    pub fn prefix(&self, max_bytes: usize) -> Cow<'_, str> {
        if max_bytes == 0 {
            return Cow::Borrowed("");
        }
        match &self.0 {
            ProseStorage::Empty => Cow::Borrowed(""),
            ProseStorage::Live(s) => {
                Cow::Borrowed(&s[..s.floor_char_boundary(s.len().min(max_bytes))])
            }
            ProseStorage::Settled(sp) => sp.body.prefix(max_bytes),
        }
    }

    /// Exact equality against `&str` without allocating when live/plain or on length mismatch.
    #[inline]
    pub fn eq_str(&self, other: &str) -> bool {
        if self.len() != other.len() {
            return false;
        }
        match &self.0 {
            ProseStorage::Empty => other.is_empty(),
            ProseStorage::Live(s) => s.as_str() == other,
            ProseStorage::Settled(sp) => match sp.body.as_plain_str() {
                Some(s) => s == other,
                None => *sp.body.as_cow() == *other,
            },
        }
    }

    /// Whether `self` starts with `prefix` without decompressing on empty prefixes or equal lengths.
    pub fn starts_with_prose(&self, prefix: &Self) -> bool {
        if prefix.is_empty() {
            return true;
        }
        if self.len() < prefix.len() {
            return false;
        }
        if self.len() == prefix.len() {
            return self == prefix;
        }
        self.as_cow().starts_with(prefix.as_cow().as_ref())
    }

    /// Resident heap bytes held by this prose slot (accurate compressed size when `ColdStr::Compressed`).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match &self.0 {
            ProseStorage::Empty => 0,
            ProseStorage::Live(s) => s.capacity(),
            ProseStorage::Settled(sp) => {
                size_of::<SettledProse>().saturating_add(sp.body.resident_bytes())
            }
        }
    }

    /// Alias of [`Self::heap_bytes`] matching [`super::ReasoningText::retained_bytes`].
    #[inline]
    pub fn retained_bytes(&self) -> usize {
        self.heap_bytes()
    }

    /// Deduplicated resident heap bytes for memory-breakdown attribution across shared `ColdStr` `Arc`s.
    #[inline]
    pub fn resident_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        match &self.0 {
            ProseStorage::Empty => 0,
            ProseStorage::Live(s) => s.capacity(),
            ProseStorage::Settled(sp) => {
                size_of::<SettledProse>().saturating_add(sp.body.resident_bytes_dedup(seen))
            }
        }
    }

    /// Whether this slot's backing body is currently zstd/deflate compressed.
    #[inline]
    pub fn is_compressed(&self) -> bool {
        matches!(&self.0, ProseStorage::Settled(sp) if sp.body.is_compressed())
    }
}

impl From<String> for ProseText {
    #[inline]
    fn from(text: String) -> Self {
        Self::live(text)
    }
}

impl From<&str> for ProseText {
    #[inline]
    fn from(text: &str) -> Self {
        if text.is_empty() {
            Self(ProseStorage::Empty)
        } else {
            Self(ProseStorage::Live(text.to_owned()))
        }
    }
}

impl fmt::Display for ProseText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_cow())
    }
}

impl PartialEq for ProseText {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (ProseStorage::Empty, ProseStorage::Empty) => true,
            (ProseStorage::Live(a), ProseStorage::Live(b)) => a == b,
            (ProseStorage::Settled(a), ProseStorage::Settled(b)) => {
                a.hash == b.hash && a.body == b.body
            }
            _ => {
                self.len() == other.len()
                    && self.content_hash() == other.content_hash()
                    && *self.as_cow() == *other.as_cow()
            }
        }
    }
}

impl Eq for ProseText {}

impl PartialEq<str> for ProseText {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.eq_str(other)
    }
}

impl PartialEq<&str> for ProseText {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.eq_str(other)
    }
}

impl PartialEq<String> for ProseText {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.eq_str(other.as_str())
    }
}

impl Hash for ProseText {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.len(), self.content_hash()).hash(state);
    }
}
