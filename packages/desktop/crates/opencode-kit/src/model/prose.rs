//! Compact two-state storage for [`super::Part::Text`] and [`super::Message::User`] bodies.
//!
//! While streaming or unsettled (and for short `< 512 B` bodies), text stays an inline
//! [`String`] (`Live`) with 3 bytes of incremental metadata packed into the enum tag's padding
//! (`32 B` on 64-bit, `16 B` on `wasm32`), so `is_blank`, `top_kind`, and `may_have_*` read in
//! O(1). On settle (`Parts::shrink_settled`, wire-loaded completed turns, or settled user turns),
//! bodies `>= 512 B` transition to `Settled`, reusing cached `(flags, top_kind)` and compressing via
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
use crate::path::{INLINE_AUDIO_EXTENSIONS, INLINE_IMAGE_EXTENSIONS, INLINE_VIDEO_EXTENSIONS, mentions_video};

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
const FLAGS_MASK: u16 = (1 << 12) - 1;
const FENCE_ALL: u16 = FLAG_HAS_FENCE | FLAG_MAY_HAVE_MERMAID | FLAG_MAY_HAVE_MATH;
const TOP_KIND_SHIFT: u32 = 12;
const META_TOP_LOCKED: u16 = 1 << 15;
const AUX_IN_FENCE_INFO: u8 = 1 << 0;
const AUX_MEDIA_CANDIDATE: u8 = 1 << 1;
const AUX_SAW_LBRACKET: u8 = 1 << 2;
const AUX_SAW_VIDEO_EXT: u8 = 1 << 3;
const AUX_SAW_LINK_MARKER: u8 = 1 << 4;
const AUX_SAW_LT: u8 = 1 << 5;
const AUX_SAW_COLON_AFTER_LT: u8 = 1 << 6;
const AUX_SAW_GT_AFTER_LT: u8 = 1 << 7;
const AUX_VIDEO_READY: u8 = AUX_SAW_LBRACKET | AUX_SAW_VIDEO_EXT | AUX_SAW_LINK_MARKER;
const AUX_LT_READY: u8 = AUX_SAW_COLON_AFTER_LT | AUX_SAW_GT_AFTER_LT;
const INLINE_MEDIA_GROUPS: [&[&str]; 3] =
    [&INLINE_IMAGE_EXTENSIONS, &INLINE_VIDEO_EXTENSIONS, &INLINE_AUDIO_EXTENSIONS];
/// Longest extension in `crate::path::{VIDEO_EXTENSIONS, INLINE_*_EXTENSIONS}` (e.g. `webm`, `jpeg`).
const MAX_MEDIA_EXT_LEN: usize = 4;
const _: () = {
    let mut g = 0;
    while g < INLINE_MEDIA_GROUPS.len() {
        let mut i = 0;
        while i < INLINE_MEDIA_GROUPS[g].len() {
            assert!(INLINE_MEDIA_GROUPS[g][i].len() <= MAX_MEDIA_EXT_LEN);
            i += 1;
        }
        g += 1;
    }
};

/// Fast, per-process-seeded 64-bit XXH3 content hash shared by [`ProseText`], [`super::ReasoningText`],
/// and in-memory UI caches/stamps (never persisted across runs).
#[inline]
pub fn content_hash_bytes(bytes: &[u8]) -> u64 {
    super::parse::lenient::hash64_bytes(bytes)
}

#[inline]
pub(super) fn has_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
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
pub(super) fn has_math_backslash(bytes: &[u8]) -> bool {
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

#[inline]
fn scan_fence_info(bytes: &[u8], start: usize, end: usize, flags: &mut u16) {
    if memchr::memchr2(b'&', b'\\', &bytes[start..end]).is_some() {
        *flags |= FLAG_MAY_HAVE_MERMAID | FLAG_MAY_HAVE_MATH;
        return;
    }
    // ASCII-letter keywords cannot cross `` ` `` or `~`, so `start - (len - 1)` stays past the marker.
    if (*flags & FLAG_MAY_HAVE_MERMAID) == 0 && has_ascii_ci(&bytes[start.saturating_sub(6)..end], b"mermaid") {
        *flags |= FLAG_MAY_HAVE_MERMAID;
    }
    if (*flags & FLAG_MAY_HAVE_MATH) == 0
        && (has_ascii_ci(&bytes[start.saturating_sub(3)..end], b"math")
            || has_ascii_ci(&bytes[start.saturating_sub(4)..end], b"latex"))
    {
        *flags |= FLAG_MAY_HAVE_MATH;
    }
}

fn update_fences(bytes: &[u8], prev_len: usize, check_tick: bool, flags: &mut u16, aux: &mut u8) {
    if (*flags & FENCE_ALL) == FENCE_ALL { return; }
    let mut pos = if (*aux & AUX_IN_FENCE_INFO) != 0 {
        let Some(nl) = memchr::memchr(b'\n', &bytes[prev_len..]) else {
            scan_fence_info(bytes, prev_len, bytes.len(), flags);
            return;
        };
        scan_fence_info(bytes, prev_len, prev_len + nl, flags);
        *aux &= !AUX_IN_FENCE_INFO;
        prev_len + nl + 1
    } else {
        prev_len.saturating_sub(2)
    };
    let end = bytes.len();
    // Cache each marker's next absolute offset (`Some(end)` once absent) so repeated fences stay O(N).
    let mut next_tick = (!check_tick).then_some(end);
    let mut next_tilde = memchr::memchr(b'~', &bytes[pos.max(prev_len)..]).is_none().then_some(end);
    while (*flags & FENCE_ALL) != FENCE_ALL && pos < end {
        let tick = *next_tick.get_or_insert_with(|| memchr::memmem::find(&bytes[pos..], b"```").map_or(end, |r| pos + r));
        let tilde = *next_tilde.get_or_insert_with(|| memchr::memmem::find(&bytes[pos..], b"~~~").map_or(end, |r| pos + r));
        let at = tick.min(tilde);
        if at == end { break; }
        *flags |= FLAG_HAS_FENCE;
        let info_start = at + 3;
        let nl = memchr::memchr(b'\n', &bytes[info_start..]);
        let line_end = nl.map_or(end, |r| info_start + r);
        scan_fence_info(bytes, info_start, line_end, flags);
        if nl.is_none() { *aux |= AUX_IN_FENCE_INFO; break; }
        pos = line_end + 1;
        if tick < pos { next_tick = None; }
        if tilde < pos { next_tilde = None; }
    }
}

/// First byte index right after a finalized inline-media `.ext` at or after `start`.
fn first_inline_media_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start.max(1);
    while pos < bytes.len() && let Some(off) = memchr::memchr(b'.', &bytes[pos..]) {
        let dot = pos + off;
        if bytes[dot - 1] != b'`' && !bytes[dot - 1].is_ascii_whitespace() {
            let tail = &bytes[dot + 1..];
            for ext in INLINE_MEDIA_GROUPS.into_iter().flatten().copied() {
                let eb = ext.as_bytes();
                if tail.len() > eb.len() && tail[..eb.len()].eq_ignore_ascii_case(eb) && !tail[eb.len()].is_ascii_alphanumeric() {
                    return Some(dot + 1 + eb.len());
                }
            }
        }
        pos = dot + 1;
    }
    None
}

/// Updates tick/inline-media flags; returns whether `delta` may still contain a ` ``` ` fence.
fn update_tick_and_inline_media(bytes: &[u8], prev_len: usize, flags: &mut u16, aux: &mut u8) -> bool {
    if (*flags & FLAG_MAY_HAVE_INLINE_MEDIA) != 0 { return true; }
    let (delta, had_tick) = (&bytes[prev_len..], (*flags & FLAG_HAS_TICK) != 0);
    let clamped = || {
        let win = prev_len.saturating_sub(MAX_MEDIA_EXT_LEN + 1);
        memchr::memrchr(b'`', &bytes[win..prev_len]).map_or(win, |r| win + r + 1)
    };
    let Some(last_rel) = memchr::memrchr(b'`', delta) else {
        if had_tick && (*aux & AUX_MEDIA_CANDIDATE) == 0 && first_inline_media_end(bytes, clamped()).is_some() {
            *aux |= AUX_MEDIA_CANDIDATE;
        }
        return false;
    };
    *flags |= FLAG_HAS_TICK;
    if had_tick && (*aux & AUX_MEDIA_CANDIDATE) != 0 { *flags |= FLAG_MAY_HAVE_INLINE_MEDIA; return true; }
    let (start, has_closing) = if had_tick {
        (clamped(), true)
    } else {
        let first_rel = memchr::memchr(b'`', &delta[..last_rel]).unwrap_or(last_rel);
        (prev_len + first_rel + 1, first_rel < last_rel)
    };
    if let Some(end) = first_inline_media_end(bytes, start) {
        *aux |= AUX_MEDIA_CANDIDATE;
        if has_closing && end <= prev_len + last_rel { *flags |= FLAG_MAY_HAVE_INLINE_MEDIA; }
    }
    true
}

fn update_video_link(s: &str, prev_len: usize, flags: &mut u16, aux: &mut u8) {
    if (*flags & FLAG_MAY_HAVE_VIDEO_LINK) != 0 { return; }
    let bytes = s.as_bytes();
    let delta = &bytes[prev_len..];
    let lb_tail = if (*aux & AUX_SAW_LBRACKET) != 0 {
        Some(&bytes[prev_len.saturating_sub(1)..])
    } else {
        memchr::memchr(b'[', delta).map(|r| { *aux |= AUX_SAW_LBRACKET; &delta[r + 1..] })
    };
    if (*aux & AUX_SAW_LINK_MARKER) == 0 {
        if lb_tail.is_some_and(|t| memchr::memmem::find(t, b"](").is_some() || memchr::memmem::find(t, b"]:").is_some()) {
            *aux |= AUX_SAW_LINK_MARKER;
        } else {
            let lt_after = if (*aux & AUX_SAW_LT) != 0 {
                Some(delta)
            } else {
                memchr::memchr(b'<', delta).map(|r| { *aux |= AUX_SAW_LT; &delta[r + 1..] })
            };
            if let Some(after) = lt_after {
                if (*aux & AUX_SAW_COLON_AFTER_LT) == 0 && memchr::memchr(b':', after).is_some() { *aux |= AUX_SAW_COLON_AFTER_LT; }
                if (*aux & AUX_SAW_GT_AFTER_LT) == 0 && memchr::memchr(b'>', after).is_some() { *aux |= AUX_SAW_GT_AFTER_LT; }
                if (*aux & AUX_LT_READY) == AUX_LT_READY { *aux |= AUX_SAW_LINK_MARKER; }
            }
        }
    }
    if (*aux & AUX_SAW_VIDEO_EXT) == 0
        && mentions_video(&s[s.ceil_char_boundary(prev_len.saturating_sub(MAX_MEDIA_EXT_LEN))..])
    {
        *aux |= AUX_SAW_VIDEO_EXT;
    }
    if (*aux & AUX_VIDEO_READY) == AUX_VIDEO_READY { *flags |= FLAG_MAY_HAVE_VIDEO_LINK; }
}

fn update_live_meta(s: &str, prev_len: usize, meta: &mut u16, aux: &mut u8) {
    let bytes = s.as_bytes();
    let delta = &bytes[prev_len..];
    let mut flags = *meta & FLAGS_MASK;
    let was_blank = (flags & FLAG_BLANK) != 0;
    let delta_blank = (was_blank || (*meta & META_TOP_LOCKED) == 0) && s[prev_len..].trim().is_empty();
    if was_blank && !delta_blank { flags &= !FLAG_BLANK; }
    let check_tick = update_tick_and_inline_media(bytes, prev_len, &mut flags, aux);
    update_fences(bytes, prev_len, check_tick, &mut flags, aux);
    let has = |p: &[u8]| memchr::memmem::find(&bytes[prev_len.saturating_sub(p.len() - 1)..], p).is_some();
    if (flags & FLAG_MAY_HAVE_MATH) == 0
        && (memchr::memchr(b'$', delta).is_some() || has_math_backslash(&bytes[prev_len.saturating_sub(1)..]))
    {
        flags |= FLAG_MAY_HAVE_MATH;
    }
    if (flags & FLAG_MAY_HAVE_SESSION_ID) == 0 && has(b"ses_") { flags |= FLAG_MAY_HAVE_SESSION_ID; }
    if (flags & FLAG_HAS_IMAGE) == 0 && has(b"![") { flags |= FLAG_HAS_IMAGE; }
    update_video_link(s, prev_len, &mut flags, aux);
    if (flags & FLAG_HAS_URL) == 0 && has(b"://") { flags |= FLAG_HAS_URL; }
    if (flags & FLAG_HAS_WWW) == 0 && has(b"www.") { flags |= FLAG_HAS_WWW; }
    if (flags & FLAG_HAS_PIPE) == 0 && memchr::memchr(b'|', delta).is_some() { flags |= FLAG_HAS_PIPE; }
    *meta = (*meta & !FLAGS_MASK) | flags;
    update_top_kind(s, prev_len, delta_blank, was_blank, meta);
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

#[inline]
fn decode_top_kind(meta: u16) -> ProseTopKind {
    match (meta >> TOP_KIND_SHIFT) & 0b111 {
        0 => ProseTopKind::Fence, 2 => ProseTopKind::H1, 3 => ProseTopKind::H2,
        4 => ProseTopKind::H3, 5 => ProseTopKind::H4, _ => ProseTopKind::Body,
    }
}

#[inline]
fn set_top_kind(meta: &mut u16, kind: ProseTopKind, locked: bool) {
    *meta = (*meta & FLAGS_MASK) | ((kind as u16) << TOP_KIND_SHIFT) | if locked { META_TOP_LOCKED } else { 0 };
}

fn classify_top_locked(s: &str) -> (ProseTopKind, bool) {
    let t = s.trim_start();
    let Some(&first) = t.as_bytes().first() else { return (ProseTopKind::Body, false) };
    if first == b'`' || first == b'~' {
        let run = t.bytes().take_while(|&b| b == first).count();
        return if run >= 3 { (ProseTopKind::Fence, true) } else { (ProseTopKind::Body, t.len() > run) };
    }
    if first == b'#' {
        let hashes = t.bytes().take_while(|&b| b == b'#').count();
        if hashes <= 6 {
            let kind = match hashes { 1 => ProseTopKind::H1, 2 => ProseTopKind::H2, 3 => ProseTopKind::H3, _ => ProseTopKind::H4 };
            let after = &t[hashes..];
            if after.is_empty() { return (kind, false); }
            if after.starts_with([' ', '\t', '\n']) || after.starts_with("\r\n") { return (kind, true); }
            return if after.trim_start().is_empty() { (kind, false) } else { (ProseTopKind::Body, true) };
        }
    }
    (ProseTopKind::Body, true)
}

fn update_top_kind(s: &str, prev_len: usize, delta_blank: bool, was_blank: bool, meta: &mut u16) {
    if (*meta & META_TOP_LOCKED) != 0 { return; }
    if was_blank {
        if !delta_blank {
            let (kind, locked) = classify_top_locked(&s[prev_len..]);
            set_top_kind(meta, kind, locked);
        }
        return;
    }
    let bytes = s.as_bytes();
    let last_prev = bytes[prev_len - 1];
    if decode_top_kind(*meta) != ProseTopKind::Body && last_prev != b'#' {
        if last_prev == b'\r' && bytes[prev_len] == b'\n' && prev_len >= 2 && bytes[prev_len - 2] == b'#' {
            *meta |= META_TOP_LOCKED;
        } else if !delta_blank {
            set_top_kind(meta, ProseTopKind::Body, true);
        }
        return;
    }
    let mut k = prev_len;
    while k > 0 && bytes[k - 1] == last_prev { k -= 1; }
    let (kind, locked) = classify_top_locked(&s[k..]);
    set_top_kind(meta, kind, locked);
}

#[inline]
fn scan_meta(s: &str) -> (u16, u8) {
    let (mut meta, mut aux) = (FLAG_BLANK | ((ProseTopKind::Body as u16) << TOP_KIND_SHIFT), 0u8);
    update_live_meta(s, 0, &mut meta, &mut aux);
    (meta, aux)
}

#[inline]
fn live_storage(text: String) -> ProseStorage {
    let (meta, aux) = scan_meta(&text);
    ProseStorage::Live { aux, meta, text }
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
    /// `meta`: bits `0..=11` flags, `12..=14` `ProseTopKind`, `15` top locked; `aux`: boundary state.
    Live { aux: u8, meta: u16, text: String },
    Settled(Box<SettledProse>),
}

/// Prose text with explicit `Empty` / `Live` / `Settled` storage (`32 B` inline on 64-bit,
/// matching `Part::Reasoning` so `Part` stays `<= 40 B` with zero extra `Box<String>` indirection
/// for live or short `< 512 B` bodies).
#[derive(Clone, Debug, Default)]
pub struct ProseText(ProseStorage);

#[cfg(target_pointer_width = "64")]
const _: () = { assert!(size_of::<ProseText>() <= 32); assert!(size_of::<SettledProse>() <= 40); };
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<ProseText>() <= 16);

impl ProseText {
    /// Minimum UTF-8 byte length before boxing/compressing a settled prose body.
    pub const COMPRESS_MIN_BYTES: usize = PROSE_COMPRESS_MIN_BYTES;

    fn settled_with(text: &str, flags: u16, top_kind: ProseTopKind) -> Self {
        let md_est = md_scan::compute_canonical(text);
        Self(ProseStorage::Settled(Box::new(SettledProse {
            body: ColdStr::compress_str(text), hash: content_hash_bytes(text.as_bytes()), flags,
            md_wrap_lines: md_est.wrap_lines, md_nowrap_lines: md_est.nowrap_lines,
            md_est_kind: md_est.kind, top_kind,
        })))
    }

    /// Creates an unsettled/live prose slot (`Empty` when empty, inline `String` otherwise).
    #[inline]
    pub fn live(text: String) -> Self {
        if text.is_empty() { Self(ProseStorage::Empty) } else { Self(live_storage(text)) }
    }

    /// Creates a settled prose slot directly from `&str`: short bodies (`< 512 B`) stay an
    /// exact-fit `Live` buffer with zero box/Arc overhead, while `>= 512 B` bodies precompute
    /// flags/hash and compress into [`ColdStr`].
    pub fn settled(text: &str) -> Self {
        if text.is_empty() { return Self(ProseStorage::Empty); }
        if text.len() < PROSE_COMPRESS_MIN_BYTES { return Self(live_storage(text.to_owned())); }
        let (meta, _) = scan_meta(text);
        Self::settled_with(text, meta & FLAGS_MASK, decode_top_kind(meta))
    }

    /// Transitions a `Live` slot to settled storage in place: empty becomes `Empty`, `< 512 B`
    /// trims excess doubling slack, and `>= 512 B` compresses into `Settled(ColdStr)`.
    /// Idempotent on `Empty` and `Settled`.
    pub fn settle(&mut self) {
        match &mut self.0 {
            ProseStorage::Live { text, .. } => {
                if text.is_empty() { self.0 = ProseStorage::Empty; return; }
                if text.len() < PROSE_COMPRESS_MIN_BYTES { shrink_string_slack(text); return; }
            }
            ProseStorage::Empty | ProseStorage::Settled(_) => return,
        }
        if let ProseStorage::Live { text, meta, .. } = std::mem::take(&mut self.0) {
            *self = Self::settled_with(&text, meta & FLAGS_MASK, decode_top_kind(meta));
        }
    }

    /// Trims excess doubling slack on a `Live` buffer without compressing (used at
    /// `session.text.ended` while the enclosing assistant step may still be open).
    pub fn shrink_live_slack(&mut self) {
        if let ProseStorage::Live { text, .. } = &mut self.0 {
            if text.is_empty() { self.0 = ProseStorage::Empty; } else { shrink_string_slack(text); }
        }
    }

    /// Restores a `Settled` slot back to `Live` when a text part stays open across a page merge,
    /// keeping streaming appends and `TextAppendProof` on uncompressed `String`.
    pub fn ensure_live(&mut self) {
        if !matches!(self.0, ProseStorage::Settled(_)) { return; }
        if let ProseStorage::Settled(sp) = std::mem::take(&mut self.0) {
            let text = sp.body.as_cow().into_owned();
            self.0 = if text.is_empty() { ProseStorage::Empty } else { live_storage(text) };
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
            ProseStorage::Empty => self.0 = live_storage(delta.to_owned()),
            ProseStorage::Live { text, meta, aux } => {
                let prev_len = text.len();
                text.push_str(delta);
                update_live_meta(text.as_str(), prev_len, meta, aux);
            }
            ProseStorage::Settled(sp) => {
                let mut text = String::with_capacity(sp.body.raw_len().saturating_add(delta.len()));
                text.push_str(&sp.body.as_cow());
                text.push_str(delta);
                self.0 = live_storage(text);
            }
        }
    }

    /// Uncompressed UTF-8 byte length (`O(1)`, zero decompression).
    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            ProseStorage::Empty => 0,
            ProseStorage::Live { text: s, .. } => s.len(),
            ProseStorage::Settled(sp) => sp.body.raw_len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    fn flags_mask(&self) -> u16 {
        match &self.0 {
            ProseStorage::Empty => FLAG_BLANK,
            ProseStorage::Live { meta, .. } => *meta & FLAGS_MASK,
            ProseStorage::Settled(sp) => sp.flags,
        }
    }

    /// Whether the prose text is empty or whitespace-only (`O(1)` for live and settled).
    #[inline] pub fn is_blank(&self) -> bool { (self.flags_mask() & FLAG_BLANK) != 0 }
    /// Whether the text may contain a fenced code block (`O(1)` for live and settled).
    #[inline] pub fn may_have_fence(&self) -> bool { (self.flags_mask() & FLAG_HAS_FENCE) != 0 }
    /// Whether the text contains a backtick `` ` `` (`O(1)` for live and settled).
    #[inline] pub fn may_have_tick(&self) -> bool { (self.flags_mask() & FLAG_HAS_TICK) != 0 }
    /// Whether the text may contain a Mermaid fenced code block (`O(1)` for live and settled).
    #[inline] pub fn may_have_mermaid(&self) -> bool { (self.flags_mask() & FLAG_MAY_HAVE_MERMAID) != 0 }
    /// Whether the text may contain inline or display math (`O(1)` for live and settled).
    #[inline] pub fn may_have_math(&self) -> bool { (self.flags_mask() & FLAG_MAY_HAVE_MATH) != 0 }
    /// Whether the text may mention a `ses_*` session ID (`O(1)` for live and settled).
    #[inline] pub fn may_have_session_id(&self) -> bool { (self.flags_mask() & FLAG_MAY_HAVE_SESSION_ID) != 0 }
    /// Whether the text may contain a Markdown image `![` (`O(1)` for live and settled).
    #[inline] pub fn may_have_image(&self) -> bool { (self.flags_mask() & FLAG_HAS_IMAGE) != 0 }
    /// Whether the text may contain a `://` URL (`O(1)` for live and settled).
    #[inline] pub fn may_have_url(&self) -> bool { (self.flags_mask() & FLAG_HAS_URL) != 0 }
    /// Whether the text contains `www.` (`O(1)` for live and settled).
    #[inline] pub fn may_have_www(&self) -> bool { (self.flags_mask() & FLAG_HAS_WWW) != 0 }
    /// Whether the text may contain a Markdown link to a video file (`O(1)` for live and settled).
    #[inline] pub fn may_have_video_link(&self) -> bool { (self.flags_mask() & FLAG_MAY_HAVE_VIDEO_LINK) != 0 }
    /// Whether the text may contain an inline-code media mention (`O(1)` for live and settled).
    #[inline] pub fn may_have_inline_media(&self) -> bool { (self.flags_mask() & FLAG_MAY_HAVE_INLINE_MEDIA) != 0 }
    /// Whether the text contains `|` (`O(1)` for live and settled).
    #[inline] pub fn may_have_pipe(&self) -> bool { (self.flags_mask() & FLAG_HAS_PIPE) != 0 }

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
            ProseStorage::Empty | ProseStorage::Live { .. } => None,
        }
    }

    /// Precomputed first-line Markdown kind (`O(1)` for live and settled, zero decompression).
    #[inline]
    pub fn top_kind(&self) -> ProseTopKind {
        match &self.0 {
            ProseStorage::Empty => ProseTopKind::Body,
            ProseStorage::Live { meta, .. } => decode_top_kind(*meta),
            ProseStorage::Settled(sp) => sp.top_kind,
        }
    }

    /// Per-process-seeded XXH3-64 hash of the uncompressed UTF-8 bytes (`O(1)` when settled).
    #[inline]
    pub fn content_hash(&self) -> u64 {
        match &self.0 {
            ProseStorage::Empty => content_hash_bytes(&[]),
            ProseStorage::Live { text: s, .. } => content_hash_bytes(s.as_bytes()),
            ProseStorage::Settled(sp) => sp.hash,
        }
    }

    /// Borrows the underlying text directly when uncompressed (`Empty`, `Live`, or plain `Settled`).
    #[inline]
    pub fn as_live_str(&self) -> Option<&str> {
        match &self.0 {
            ProseStorage::Empty => Some(""),
            ProseStorage::Live { text: s, .. } => Some(s.as_str()),
            ProseStorage::Settled(sp) => sp.body.as_plain_str(),
        }
    }

    /// Returns the full prose text, decompressing on demand only for compressed settled slots.
    #[inline]
    pub fn as_cow(&self) -> Cow<'_, str> {
        match &self.0 {
            ProseStorage::Empty => Cow::Borrowed(""),
            ProseStorage::Live { text: s, .. } => Cow::Borrowed(s.as_str()),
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
            ProseStorage::Live { text: s, .. } => {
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
            ProseStorage::Live { text: s, .. } => f(s.as_str()),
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
            ProseStorage::Live { text: s, .. } => f(&s[..s.floor_char_boundary(s.len().min(max_bytes))]),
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
            ProseStorage::Live { text: s, .. } => {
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
            ProseStorage::Live { text: s, .. } => s.as_str() == other,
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
            ProseStorage::Live { text: s, .. } => s.capacity(),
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
            ProseStorage::Live { text: s, .. } => s.capacity(),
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
            Self(live_storage(text.to_owned()))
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
            (ProseStorage::Live { text: a, .. }, ProseStorage::Live { text: b, .. }) => a == b,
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
