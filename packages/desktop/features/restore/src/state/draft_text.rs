//! Compact synchronous draft text storage (`DraftText`) and 2x-hysteresis collection shrink
//! helpers for `opencode-feature-restore`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use opencode_kit::model::ProseText;

/// Maximum UTF-8 bytes cached for a compressed draft's sidebar title preview line.
const FIRST_LINE_CACHE_MAX_BYTES: usize = 128;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Stable FNV-1a 64-bit hash matching [`ProseText::content_hash`] for canonical draft stamping.
#[inline]
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

fn extract_first_line(text: &str) -> Option<&str> {
    let line = text
        .split(opencode_ui::style::is_line_break)
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let end = line.floor_char_boundary(line.len().min(FIRST_LINE_CACHE_MAX_BYTES));
    Some(&line[..end])
}

#[derive(Clone, Debug)]
struct CompressedDraft {
    body: ProseText,
    /// Cached first non-blank line (`<= 128 B`) so sidebar title and stamp reads stay O(1)
    /// without decompressing parked drafts.
    first_line: Option<Box<str>>,
}

#[derive(Clone, Debug, Default)]
enum DraftStorage {
    #[default]
    Empty,
    /// Unsettled/recently-parked plain text (non-empty) that may still hold doubling slack or be
    /// eligible for compression on the next maintenance trim.
    Live(String),
    /// Settled exact-fit plain text (non-empty): either shorter than
    /// [`DraftText::COMPRESS_MIN_BYTES`] or not strictly smaller when compressed + title-cached;
    /// kept plain and never retried by maintenance trims.
    SettledPlain(Box<str>),
    /// Compressed settled `ProseText` paired with its cached first non-blank line, guaranteed to
    /// retain strictly fewer heap bytes than the raw uncompressed string.
    Compressed(Box<CompressedDraft>),
}

/// Compact synchronous draft text storage with explicit `Empty` / `Live` / `SettledPlain` /
/// `Compressed` states (`<= 32 B` inline on 64-bit): uncompressed below 512 B, and `zstd -1`
/// (native) / fast `flate2` deflate (`wasm32`) once settled for inactive drafts `>= 512 B` only
/// when total allocation-layout bytes (including `CompressedDraft`, `SettledProse`, the
/// alignment-padded `Arc<[u8]>` header + payload, and the `<= 128 B` cached title line) are
/// strictly smaller than raw UTF-8 bytes.
#[derive(Clone, Debug, Default)]
pub struct DraftText(DraftStorage);

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<DraftText>() <= 32);
    assert!(size_of::<CompressedDraft>() <= 48);
};

impl PartialEq for DraftText {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (DraftStorage::Empty, DraftStorage::Empty) => true,
            (DraftStorage::Live(a), DraftStorage::Live(b)) => a == b,
            (DraftStorage::SettledPlain(a), DraftStorage::SettledPlain(b)) => a == b,
            (DraftStorage::Compressed(a), DraftStorage::Compressed(b)) => a.body == b.body,
            (DraftStorage::Live(a), DraftStorage::SettledPlain(b))
            | (DraftStorage::SettledPlain(b), DraftStorage::Live(a)) => a.as_str() == &**b,
            (DraftStorage::Compressed(c), DraftStorage::Live(s))
            | (DraftStorage::Live(s), DraftStorage::Compressed(c)) => c.body.eq_str(s.as_str()),
            (DraftStorage::Compressed(c), DraftStorage::SettledPlain(s))
            | (DraftStorage::SettledPlain(s), DraftStorage::Compressed(c)) => c.body.eq_str(s),
            _ => false,
        }
    }
}

impl Eq for DraftText {}

fn try_compress_settled(text: &str) -> Option<Box<CompressedDraft>> {
    let body = ProseText::settled(text);
    if !body.is_compressed() {
        return None;
    }
    let first_line: Option<Box<str>> = extract_first_line(text).map(Box::from);
    let first_line_bytes = first_line.as_ref().map_or(0, |s| s.len());
    // Account for `Arc<[u8]>`'s alignment-padded allocation layout (`2 * usize` refcount header +
    // payload rounded up to `align_of::<usize>()`; `SettledProse` is already `usize`-aligned).
    let align = align_of::<usize>();
    let body_layout_bytes = body
        .heap_bytes()
        .saturating_add(2 * size_of::<usize>())
        .saturating_add(align - 1)
        & !(align - 1);
    let settled_bytes = size_of::<CompressedDraft>()
        .saturating_add(body_layout_bytes)
        .saturating_add(first_line_bytes);
    (settled_bytes < text.len()).then(|| Box::new(CompressedDraft { body, first_line }))
}

impl DraftText {
    /// Minimum UTF-8 byte length before attempting compression on a settled draft.
    pub const COMPRESS_MIN_BYTES: usize = ProseText::COMPRESS_MIN_BYTES;

    /// Stores `text` uncompressed for fast active tab-switch parking.
    #[inline]
    pub fn live(text: String) -> Self {
        if text.is_empty() {
            Self(DraftStorage::Empty)
        } else {
            Self(DraftStorage::Live(text))
        }
    }

    /// Stores `text` settled immediately (compressing `>= 512 B` via zstd/deflate only when
    /// total retained bytes shrink strictly below `text.len()`).
    #[inline]
    pub fn settled(text: &str) -> Self {
        if text.is_empty() {
            return Self(DraftStorage::Empty);
        }
        if text.len() >= Self::COMPRESS_MIN_BYTES
            && let Some(compressed) = try_compress_settled(text)
        {
            return Self(DraftStorage::Compressed(compressed));
        }
        Self(DraftStorage::SettledPlain(Box::from(text)))
    }

    /// Compresses `>= 512 B` live text (when total retained bytes strictly shrink) or freezes
    /// shorter/incompressible live text into exact-fit `SettledPlain`.
    /// Returns `true` when a `>= 512 B` compression attempt ran so callers can release TLS zstd
    /// contexts once per batch.
    pub fn settle(&mut self) -> bool {
        if !self.can_trim() {
            return false;
        }
        let DraftStorage::Live(s) = std::mem::take(&mut self.0) else {
            return false;
        };
        if s.is_empty() {
            self.0 = DraftStorage::Empty;
            return false;
        }
        if s.len() < Self::COMPRESS_MIN_BYTES {
            self.0 = DraftStorage::SettledPlain(s.into_boxed_str());
            return false;
        }
        self.0 = match try_compress_settled(&s) {
            Some(compressed) => DraftStorage::Compressed(compressed),
            None => DraftStorage::SettledPlain(s.into_boxed_str()),
        };
        true
    }

    /// Returns `true` when [`Self::settle`] will compress or shrink this slot.
    pub(crate) fn can_trim(&self) -> bool {
        let DraftStorage::Live(s) = &self.0 else {
            return false;
        };
        let len = s.len();
        if len >= Self::COMPRESS_MIN_BYTES {
            return true;
        }
        let cap = s.capacity();
        let slack = cap.saturating_sub(len);
        slack >= 4096 || (slack >= 256 && cap >= len.saturating_mul(2))
    }

    /// First non-blank line for sidebar draft titles and stamps (`O(1)` with zero decompression
    /// on compressed drafts).
    #[inline]
    pub fn first_nonblank_line(&self) -> Option<&str> {
        match &self.0 {
            DraftStorage::Empty => None,
            DraftStorage::Live(s) => extract_first_line(s),
            DraftStorage::SettledPlain(s) => extract_first_line(s),
            DraftStorage::Compressed(c) => c.first_line.as_deref(),
        }
    }

    #[inline]
    pub fn as_cow(&self) -> Cow<'_, str> {
        match &self.0 {
            DraftStorage::Empty => Cow::Borrowed(""),
            DraftStorage::Live(s) => Cow::Borrowed(s.as_str()),
            DraftStorage::SettledPlain(s) => Cow::Borrowed(s),
            DraftStorage::Compressed(c) => c.body.as_cow(),
        }
    }

    #[inline]
    pub fn to_string_owned(&self) -> String {
        self.as_cow().into_owned()
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            DraftStorage::Empty => 0,
            DraftStorage::Live(s) => s.len(),
            DraftStorage::SettledPlain(s) => s.len(),
            DraftStorage::Compressed(c) => c.body.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn is_blank(&self) -> bool {
        match &self.0 {
            DraftStorage::Empty => true,
            DraftStorage::Live(s) => s.trim().is_empty(),
            DraftStorage::SettledPlain(s) => s.trim().is_empty(),
            DraftStorage::Compressed(c) => c.body.is_blank(),
        }
    }

    #[inline]
    pub fn content_hash(&self) -> u64 {
        match &self.0 {
            DraftStorage::Empty => FNV_OFFSET,
            DraftStorage::Live(s) => fnv1a64(s.as_bytes()),
            DraftStorage::SettledPlain(s) => fnv1a64(s.as_bytes()),
            DraftStorage::Compressed(c) => c.body.content_hash(),
        }
    }

    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match &self.0 {
            DraftStorage::Empty => 0,
            DraftStorage::Live(s) => s.capacity(),
            DraftStorage::SettledPlain(s) => s.len(),
            DraftStorage::Compressed(c) => size_of::<CompressedDraft>()
                .saturating_add(c.body.heap_bytes())
                .saturating_add(c.first_line.as_ref().map_or(0, |s| s.len())),
        }
    }

    #[inline]
    pub fn resident_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        match &self.0 {
            DraftStorage::Empty => 0,
            DraftStorage::Live(s) => s.capacity(),
            DraftStorage::SettledPlain(s) => s.len(),
            DraftStorage::Compressed(c) => size_of::<CompressedDraft>()
                .saturating_add(c.body.resident_bytes_dedup(seen))
                .saturating_add(c.first_line.as_ref().map_or(0, |s| s.len())),
        }
    }
}

impl From<String> for DraftText {
    #[inline]
    fn from(text: String) -> Self {
        Self::live(text)
    }
}

impl From<&str> for DraftText {
    #[inline]
    fn from(text: &str) -> Self {
        Self::settled(text)
    }
}

pub(crate) fn map_has_slack<K, V>(map: &HashMap<K, V>) -> bool {
    if map.is_empty() {
        map.capacity() > 0
    } else {
        map.capacity() > map.len().saturating_mul(2).max(16)
    }
}

pub(crate) fn shrink_map_2x<K: Eq + Hash, V>(map: &mut HashMap<K, V>) -> bool {
    if !map_has_slack(map) {
        return false;
    }
    if map.is_empty() {
        map.shrink_to_fit();
    } else {
        map.shrink_to(map.len());
    }
    true
}

pub(crate) fn set_has_slack<K>(set: &HashSet<K>) -> bool {
    if set.is_empty() {
        set.capacity() > 0
    } else {
        set.capacity() > set.len().saturating_mul(2).max(16)
    }
}

pub(crate) fn shrink_set_2x<K: Eq + Hash>(set: &mut HashSet<K>) -> bool {
    if !set_has_slack(set) {
        return false;
    }
    if set.is_empty() {
        set.shrink_to_fit();
    } else {
        set.shrink_to(set.len());
    }
    true
}

pub(crate) fn vec_has_slack<T>(vec: &Vec<T>) -> bool {
    if vec.is_empty() {
        vec.capacity() > 0
    } else {
        vec.capacity() > vec.len().saturating_mul(2).max(8)
    }
}

pub(crate) fn shrink_vec_2x<T>(vec: &mut Vec<T>) -> bool {
    if !vec_has_slack(vec) {
        return false;
    }
    if vec.is_empty() {
        vec.shrink_to_fit();
    } else {
        vec.shrink_to(vec.len().saturating_mul(2));
    }
    true
}
