//! Compact synchronous draft text storage (`DraftText`) and 2x-hysteresis collection shrink
//! helpers for `opencode-feature-restore`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use opencode_kit::model::ProseText;

const DRAFT_COMPRESS_MIN_BYTES: usize = 2048;
/// Maximum UTF-8 bytes cached for a compressed draft's sidebar title preview line.
const FIRST_LINE_CACHE_MAX_BYTES: usize = 512;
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

/// Compact synchronous draft text storage backed by [`ProseText`]: uncompressed `String` below
/// 2 KiB, and `zstd -1` (native) / fast `flate2` deflate (`wasm32`) once settled for inactive
/// drafts `>= 2 KiB`. Reads and writes are 100% synchronous with zero async hydration races.
#[derive(Clone, Debug, Default)]
pub struct DraftText {
    body: ProseText,
    /// Cached first non-blank line populated only when `body` is compressed so sidebar title and
    /// stamp reads (`first_nonblank_line`) stay O(1) without decompressing parked drafts.
    first_line: Option<Box<str>>,
}

impl PartialEq for DraftText {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.body == other.body
    }
}

impl Eq for DraftText {}

impl DraftText {
    /// Stores `text` uncompressed for fast active tab-switch parking.
    #[inline]
    pub fn live(text: String) -> Self {
        Self {
            body: ProseText::live(text),
            first_line: None,
        }
    }

    /// Stores `text` settled immediately (compressing `>= 2 KiB` via zstd/deflate).
    #[inline]
    pub fn settled(text: &str) -> Self {
        let body = ProseText::settled(text);
        let first_line = body
            .is_compressed()
            .then(|| extract_first_line(text).map(Box::from))
            .flatten();
        Self { body, first_line }
    }

    /// Compresses `>= 2 KiB` live text or shrinks doubling slack on shorter strings.
    /// Returns `true` when a `>= 2 KiB` compression attempt ran so callers can release TLS zstd
    /// contexts once per batch.
    pub fn settle(&mut self) -> bool {
        if !self.can_trim() {
            return false;
        }
        let ran_codec = self.body.len() >= DRAFT_COMPRESS_MIN_BYTES;
        let cached_line = if ran_codec {
            self.body
                .as_live_str()
                .and_then(extract_first_line)
                .map(Box::from)
        } else {
            None
        };
        self.body.settle();
        self.first_line = if self.body.is_compressed() {
            cached_line
        } else {
            None
        };
        ran_codec
    }

    /// Returns `true` when [`Self::settle`] will compress or shrink this slot.
    pub(crate) fn can_trim(&self) -> bool {
        if self.body.is_settled() {
            return false;
        }
        let len = self.body.len();
        if len >= DRAFT_COMPRESS_MIN_BYTES {
            return true;
        }
        let cap = self.body.heap_bytes();
        let slack = cap.saturating_sub(len);
        slack >= 4096 || (slack >= 256 && cap >= len.saturating_mul(2))
    }

    /// First non-blank line for sidebar draft titles and stamps (`O(1)` with zero decompression
    /// on compressed drafts).
    #[inline]
    pub fn first_nonblank_line(&self) -> Option<&str> {
        if let Some(line) = self.first_line.as_deref() {
            return Some(line);
        }
        let s = self.body.as_live_str()?;
        extract_first_line(s)
    }

    #[inline]
    pub fn as_cow(&self) -> Cow<'_, str> {
        self.body.as_cow()
    }

    #[inline]
    pub fn to_string_owned(&self) -> String {
        self.body.as_cow().into_owned()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.body.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn is_blank(&self) -> bool {
        self.body.is_blank()
    }

    #[inline]
    pub fn content_hash(&self) -> u64 {
        self.body.content_hash()
    }

    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.body
            .heap_bytes()
            .saturating_add(self.first_line.as_ref().map_or(0, |s| s.len()))
    }

    #[inline]
    pub fn resident_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        self.body
            .resident_bytes_dedup(seen)
            .saturating_add(self.first_line.as_ref().map_or(0, |s| s.len()))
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
