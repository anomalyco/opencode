//! Compact two-state storage and summary heading extraction for [`super::Part::Reasoning`].
//!
//! While streaming or unsettled, reasoning text stays a plain [`String`] inside boxed
//! `LiveReasoning` (`Live`) with incremental blank/heading/flag/UTF-16-length state and a lazily
//! cached content hash, so delta appends and incremental Markdown streaming borrow `&str` directly
//! without rescanning
//! `0..len` on every frame. On settle
//! (`session.reasoning.ended`, `Parts::shrink_settled`, or parsing a completed part), text
//! transitions to `Settled`: precomputing `(is_blank, heading, flags, content_hash, utf16_len)` and
//! compressing bodies `>= 512 B` via [`super::tool::ColdStr`] (`zstd --fast=1` on native, fast
//! deflate on `wasm32`, `Incompressible` on misses). Collapsed rows read precomputed metadata
//! with zero bytes decompressed and decompress only when expanded.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

mod live;

use live::{LiveReasoning, last_html_heading};

use super::tool::ColdStr;

const FLAG_BLANK: u8 = 1 << 0;
const FLAG_HAS_FENCE: u8 = 1 << 1;
const FLAG_MAY_HAVE_MERMAID: u8 = 1 << 2;
const FLAG_MAY_HAVE_MATH: u8 = 1 << 3;
const FLAG_MAY_HAVE_SESSION_ID: u8 = 1 << 4;

const AUX_HAS_MERMAID: u8 = 1 << 0;
const AUX_HAS_MATH_OR_LATEX: u8 = 1 << 1;

use super::content_hash_bytes;
use super::prose::{has_ascii_ci, has_math_backslash};

#[inline]
fn utf16_len_of(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.encode_utf16().count() }
}

fn update_flags(s: &str, prev_len: usize, flags: &mut u8, aux: &mut u8) {
    let bytes = s.as_bytes();
    if (*flags & FLAG_BLANK) != 0 && !s[prev_len..].trim().is_empty() {
        *flags &= !FLAG_BLANK;
    }
    if (*flags & FLAG_HAS_FENCE) == 0 {
        let tail = &bytes[prev_len.saturating_sub(2)..];
        if memchr::memmem::find(tail, b"```").is_some()
            || memchr::memmem::find(tail, b"~~~").is_some()
        {
            *flags |= FLAG_HAS_FENCE;
        }
    }
    if (*flags & FLAG_MAY_HAVE_MERMAID) == 0 {
        if (*aux & AUX_HAS_MERMAID) == 0
            && has_ascii_ci(&bytes[prev_len.saturating_sub(6)..], b"mermaid")
        {
            *aux |= AUX_HAS_MERMAID;
        }
        if (*flags & FLAG_HAS_FENCE) != 0 && (*aux & AUX_HAS_MERMAID) != 0 {
            *flags |= FLAG_MAY_HAVE_MERMAID;
        }
    }
    if (*flags & FLAG_MAY_HAVE_MATH) == 0 {
        if memchr::memchr(b'$', &bytes[prev_len..]).is_some()
            || has_math_backslash(&bytes[prev_len.saturating_sub(1)..])
        {
            *flags |= FLAG_MAY_HAVE_MATH;
        } else {
            if (*aux & AUX_HAS_MATH_OR_LATEX) == 0 {
                let tail = &bytes[prev_len.saturating_sub(4)..];
                if has_ascii_ci(tail, b"math") || has_ascii_ci(tail, b"latex") {
                    *aux |= AUX_HAS_MATH_OR_LATEX;
                }
            }
            if (*flags & FLAG_HAS_FENCE) != 0 && (*aux & AUX_HAS_MATH_OR_LATEX) != 0 {
                *flags |= FLAG_MAY_HAVE_MATH;
            }
        }
    }
    if (*flags & FLAG_MAY_HAVE_SESSION_ID) == 0
        && memchr::memmem::find(&bytes[prev_len.saturating_sub(3)..], b"ses_").is_some()
    {
        *flags |= FLAG_MAY_HAVE_SESSION_ID;
    }
}

fn compute_flags(s: &str) -> u8 {
    let mut flags = FLAG_BLANK;
    let mut aux = 0u8;
    update_flags(s, 0, &mut flags, &mut aux);
    flags
}

#[derive(Clone, Debug)]
struct SettledReasoning {
    body: ColdStr,
    heading: Option<Box<str>>,
    hash: u64,
    utf16_len: u32,
    flags: u8,
}

#[derive(Clone, Debug, Default)]
enum ReasoningStorage {
    #[default]
    Empty,
    // Boxed so `ReasoningText` stays 16 B inline and `Part::Reasoning` stays 32 B (`Part <= 40 B`).
    Live(Box<LiveReasoning>),
    Settled(Box<SettledReasoning>),
}

/// Reasoning text with explicit `Empty` / `Live` / `Settled` storage (`16 B` inline on 64-bit).
#[derive(Clone, Debug, Default)]
pub struct ReasoningText(ReasoningStorage);

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ReasoningText>() <= 16);
    assert!(size_of::<SettledReasoning>() <= 56);
};
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<ReasoningText>() <= 8);

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ReasoningText>();
};

impl ReasoningText {
    fn settled_with(
        text: &str,
        flags: u8,
        heading: Option<Box<str>>,
        hash: u64,
        utf16_len: usize,
    ) -> Self {
        Self(ReasoningStorage::Settled(Box::new(SettledReasoning {
            body: ColdStr::compress_str(text),
            heading,
            hash,
            utf16_len: u32::try_from(utf16_len).unwrap_or(u32::MAX),
            flags,
        })))
    }

    /// Creates an unsettled/live reasoning text slot (kept uncompressed with incremental metadata).
    #[inline]
    pub fn live(text: String) -> Self {
        if text.is_empty() {
            Self(ReasoningStorage::Empty)
        } else {
            Self(ReasoningStorage::Live(Box::new(LiveReasoning::new(text))))
        }
    }

    /// Creates a settled reasoning text slot directly from `&str`, precomputing summary
    /// metadata and compressing bodies `>= 512 B` into [`ColdStr`].
    pub fn settled(text: &str) -> Self {
        if text.is_empty() {
            return Self(ReasoningStorage::Empty);
        }
        let flags = compute_flags(text);
        let heading = if (flags & FLAG_BLANK) != 0 {
            None
        } else {
            reasoning_heading(text).map(String::into_boxed_str)
        };
        Self::settled_with(text, flags, heading, content_hash_bytes(text.as_bytes()), utf16_len_of(text))
    }

    /// Transitions a `Live` slot to `Settled` in place; idempotent on `Empty` and `Settled`.
    pub fn settle(&mut self) {
        if !matches!(self.0, ReasoningStorage::Live(_)) {
            return;
        }
        if let ReasoningStorage::Live(mut live) = std::mem::take(&mut self.0)
            && !live.text.is_empty()
        {
            let flags = live.flags;
            let utf16_len = live.utf16_len;
            let hash = live
                .cached_hash
                .take()
                .unwrap_or_else(|| content_hash_bytes(live.text.as_bytes()));
            let heading = live.take_heading();
            *self = Self::settled_with(&live.text, flags, heading, hash, utf16_len);
        }
    }

    /// Restores a `Settled` slot back to `Live` when a reasoning part stays open across a page
    /// merge, keeping streaming appends and proofs on uncompressed `String`.
    pub fn ensure_live(&mut self) {
        if !matches!(self.0, ReasoningStorage::Settled(_)) {
            return;
        }
        if let ReasoningStorage::Settled(sr) = std::mem::take(&mut self.0) {
            let s = sr.body.as_cow().into_owned();
            self.0 = if s.is_empty() {
                ReasoningStorage::Empty
            } else {
                ReasoningStorage::Live(Box::new(LiveReasoning::new(s)))
            };
        }
    }

    /// Whether this slot is settled (`Empty` or `Settled`) with precomputed metadata.
    #[inline]
    pub fn is_settled(&self) -> bool {
        matches!(self.0, ReasoningStorage::Empty | ReasoningStorage::Settled(_))
    }

    /// Replaces this slot with settled text (precomputing metadata and compressing `>= 512 B`).
    pub fn set_settled(&mut self, text: &str) {
        *self = Self::settled(text);
    }

    /// Replaces this slot with unsettled/live text.
    pub fn replace_live(&mut self, text: String) {
        *self = Self::live(text);
    }

    /// Appends a streaming delta, transitioning from `Empty` or `Settled` into `Live` if needed.
    pub fn push_str(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        match &mut self.0 {
            ReasoningStorage::Empty => {
                self.0 = ReasoningStorage::Live(Box::new(LiveReasoning::new(delta.to_owned())));
            }
            ReasoningStorage::Live(live) => live.push_str(delta),
            ReasoningStorage::Settled(settled) => {
                let mut s = String::with_capacity(settled.body.raw_len().saturating_add(delta.len()));
                s.push_str(&settled.body.as_cow());
                s.push_str(delta);
                self.0 = ReasoningStorage::Live(Box::new(LiveReasoning::new(s)));
            }
        }
    }

    /// Uncompressed UTF-8 byte length (`O(1)`, zero decompression).
    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            ReasoningStorage::Empty => 0,
            ReasoningStorage::Live(live) => live.text.len(),
            ReasoningStorage::Settled(sr) => sr.body.raw_len(),
        }
    }

    /// JavaScript string length for turn throughput, without inflating settled reasoning.
    pub(super) fn utf16_len(&self) -> usize {
        match &self.0 {
            ReasoningStorage::Empty => 0,
            ReasoningStorage::Live(live) => live.utf16_len,
            ReasoningStorage::Settled(sr) => sr.utf16_len as usize,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    fn flags_mask(&self) -> u8 {
        match &self.0 {
            ReasoningStorage::Empty => FLAG_BLANK,
            ReasoningStorage::Live(live) => live.flags,
            ReasoningStorage::Settled(sr) => sr.flags,
        }
    }

    /// Whether the reasoning text is empty or whitespace-only (`O(1)` for live and settled).
    #[inline]
    pub fn is_blank(&self) -> bool {
        (self.flags_mask() & FLAG_BLANK) != 0
    }

    /// Precomputed summary heading (`O(1)` borrowed `&str` when settled, incremental while live).
    #[inline]
    pub fn heading(&self) -> Option<Cow<'_, str>> {
        match &self.0 {
            ReasoningStorage::Empty => None,
            ReasoningStorage::Live(live) => live.heading(),
            ReasoningStorage::Settled(sr) => sr.heading.as_deref().map(Cow::Borrowed),
        }
    }

    /// Whether the text may contain a fenced code block (`O(1)` for live and settled).
    #[inline]
    pub fn may_have_fence(&self) -> bool {
        (self.flags_mask() & FLAG_HAS_FENCE) != 0
    }

    /// Whether the text may contain a Mermaid fenced code block (`O(1)` for live and settled).
    #[inline]
    pub fn may_have_mermaid(&self) -> bool {
        (self.flags_mask() & FLAG_MAY_HAVE_MERMAID) != 0
    }

    /// Whether the text may contain inline or display math (`O(1)` for live and settled).
    #[inline]
    pub fn may_have_math(&self) -> bool {
        (self.flags_mask() & FLAG_MAY_HAVE_MATH) != 0
    }

    /// Whether the text may mention a `ses_*` session ID (`O(1)` for live and settled).
    #[inline]
    pub fn may_have_session_id(&self) -> bool {
        (self.flags_mask() & FLAG_MAY_HAVE_SESSION_ID) != 0
    }

    /// Per-process-seeded XXH3-64 hash of the uncompressed UTF-8 bytes (cached while live, `O(1)` when settled).
    #[inline]
    pub fn content_hash(&self) -> u64 {
        match &self.0 {
            ReasoningStorage::Empty => content_hash_bytes(&[]),
            ReasoningStorage::Live(live) => live.content_hash(),
            ReasoningStorage::Settled(sr) => sr.hash,
        }
    }

    /// Borrows the underlying text when still unsettled (`Empty` or `Live`).
    #[inline]
    pub fn as_live_str(&self) -> Option<&str> {
        match &self.0 {
            ReasoningStorage::Empty => Some(""),
            ReasoningStorage::Live(live) => Some(live.text.as_str()),
            ReasoningStorage::Settled(_) => None,
        }
    }

    /// Returns the full reasoning text, decompressing on demand only for compressed settled slots.
    #[inline]
    pub fn as_cow(&self) -> Cow<'_, str> {
        match &self.0 {
            ReasoningStorage::Empty => Cow::Borrowed(""),
            ReasoningStorage::Live(live) => Cow::Borrowed(live.text.as_str()),
            ReasoningStorage::Settled(sr) => sr.body.as_cow(),
        }
    }

    /// Appends the uncompressed UTF-8 bytes of `self` directly into `dst`, delegating settled
    /// bodies to [`ColdStr::write_into_vec`] so native zstd payloads skip an intermediate `String`
    /// allocation. Returns `false` (leaving `dst` unchanged) when decompression or UTF-8 validation
    /// fails, matching [`Self::as_cow`]'s `""` fallback.
    #[inline]
    pub(crate) fn write_into_vec(&self, dst: &mut Vec<u8>) -> bool {
        match &self.0 {
            ReasoningStorage::Empty => true,
            ReasoningStorage::Live(live) => {
                dst.extend_from_slice(live.text.as_bytes());
                true
            }
            ReasoningStorage::Settled(sr) => sr.body.write_into_vec(dst),
        }
    }

    /// Returns a bounded UTF-8 prefix (`<= max_bytes`), streaming only leading bytes when compressed.
    pub fn prefix(&self, max_bytes: usize) -> Cow<'_, str> {
        if max_bytes == 0 {
            return Cow::Borrowed("");
        }
        match &self.0 {
            ReasoningStorage::Empty => Cow::Borrowed(""),
            ReasoningStorage::Live(live) => {
                let s = live.text.as_str();
                Cow::Borrowed(&s[..s.floor_char_boundary(s.len().min(max_bytes))])
            }
            ReasoningStorage::Settled(sr) => sr.body.prefix(max_bytes),
        }
    }

    /// Whether `self` starts with `prefix` without decompressing on empty prefixes or equal lengths.
    pub fn starts_with_reasoning(&self, prefix: &Self) -> bool {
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

    /// Resident heap bytes held by this reasoning slot (accurate compressed size when `ColdStr::Compressed`).
    #[inline]
    pub fn retained_bytes(&self) -> usize {
        match &self.0 {
            ReasoningStorage::Empty => 0,
            ReasoningStorage::Live(live) => live.retained_bytes(),
            ReasoningStorage::Settled(sr) => size_of::<SettledReasoning>()
                .saturating_add(sr.body.resident_bytes())
                .saturating_add(sr.heading.as_deref().map_or(0, str::len)),
        }
    }

    /// Deduplicated resident heap bytes for memory-breakdown attribution across shared `ColdStr` `Arc`s.
    #[inline]
    pub fn resident_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        match &self.0 {
            ReasoningStorage::Empty => 0,
            ReasoningStorage::Live(live) => live.retained_bytes(),
            ReasoningStorage::Settled(sr) => size_of::<SettledReasoning>()
                .saturating_add(sr.body.resident_bytes_dedup(seen))
                .saturating_add(sr.heading.as_deref().map_or(0, str::len)),
        }
    }

    /// Whether this slot's backing body is currently zstd/deflate compressed.
    #[inline]
    pub fn is_compressed(&self) -> bool {
        matches!(&self.0, ReasoningStorage::Settled(sr) if sr.body.is_compressed())
    }
}

impl From<String> for ReasoningText {
    #[inline]
    fn from(text: String) -> Self {
        Self::live(text)
    }
}

impl From<&str> for ReasoningText {
    #[inline]
    fn from(text: &str) -> Self {
        if text.is_empty() {
            Self(ReasoningStorage::Empty)
        } else {
            Self::live(text.to_owned())
        }
    }
}

impl PartialEq for ReasoningText {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (ReasoningStorage::Empty, ReasoningStorage::Empty) => true,
            (ReasoningStorage::Live(a), ReasoningStorage::Live(b)) => a.text == b.text,
            (ReasoningStorage::Settled(a), ReasoningStorage::Settled(b)) => {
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

impl Eq for ReasoningText {}

impl Hash for ReasoningText {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.len(), self.content_hash()).hash(state);
    }
}

/// Extracts the latest completed heading from a reasoning body, matching Desktop's
/// `reasoningHeading` (`packages/session-ui/src/timeline/projection.ts`): picks the latest by
/// position among HTML `<h1..6>`, ATX `#` headings, and standalone bold lines (`**...**` or
/// `__...__`), falling back to the last setext heading (`===` / `---`). Partial/unclosed bold
/// headings still streaming at the tail are ignored so the previous heading stays visible.
pub fn reasoning_heading(src: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    let mut setext: Option<String> = None;
    let mut consider = |index: usize, candidate: String| {
        if !candidate.is_empty() && best.as_ref().is_none_or(|(at, _)| index >= *at) {
            best = Some((index, candidate));
        }
    };

    if src.contains('<')
        && let Some((idx, val)) = last_html_heading(src)
    {
        consider(idx, val);
    }

    let bytes = src.as_bytes();
    let mut pos = 0;
    let mut prev_line: Option<&str> = None;
    while pos <= bytes.len() {
        let line_start = pos;
        let mut line_end = pos;
        while line_end < bytes.len() && bytes[line_end] != b'\n' && bytes[line_end] != b'\r' {
            line_end += 1;
        }
        let line = &src[line_start..line_end];

        if let Some(atx) = parse_atx_heading(line) {
            consider(line_start, clean_heading(atx));
        }
        if let Some(strong) = parse_strong_heading(line) {
            consider(line_start, clean_heading(strong));
        }
        if let Some(prev) = prev_line
            && !prev.is_empty()
            && is_setext_underline(line)
        {
            let cleaned = clean_heading(prev);
            if !cleaned.is_empty() {
                setext = Some(cleaned);
            }
        }

        prev_line = Some(line);
        if line_end >= bytes.len() {
            break;
        }
        pos = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
            line_end + 2
        } else {
            line_end + 1
        };
    }

    best.map(|(_, value)| value).or(setext)
}

fn parse_atx_heading(line: &str) -> Option<&str> {
    let mut indent = 0usize;
    let mut offset = 0usize;
    for ch in line.chars() {
        if ch.is_whitespace() && indent < 3 {
            indent += 1;
            offset += ch.len_utf8();
        } else {
            break;
        }
    }
    let rest = &line[offset..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &rest[hashes..];
    let first = *after.as_bytes().first()?;
    if first != b' ' && first != b'\t' {
        return None;
    }
    let content = after.trim_start_matches([' ', '\t']);
    let trimmed = content.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return None;
    }
    let without_hashes = trimmed.trim_end_matches('#');
    let result = if without_hashes.len() < trimmed.len() && without_hashes.ends_with([' ', '\t']) {
        without_hashes.trim_end_matches([' ', '\t'])
    } else {
        trimmed
    };
    (!result.is_empty()).then_some(result)
}

fn parse_strong_heading(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if let Some(inner) = trimmed.strip_prefix("**").and_then(|s| s.strip_suffix("**"))
        && !inner.is_empty()
        && !inner.contains("**")
    {
        return Some(inner);
    }
    if let Some(inner) = trimmed.strip_prefix("__").and_then(|s| s.strip_suffix("__"))
        && !inner.is_empty()
        && !inner.contains("__")
    {
        return Some(inner);
    }
    None
}

fn is_setext_underline(line: &str) -> bool {
    let trimmed = line.trim_end();
    !trimmed.is_empty() && (trimmed.bytes().all(|b| b == b'=') || trimmed.bytes().all(|b| b == b'-'))
}

fn strip_html_tags(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_tag = false;
    for ch in src.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn clean_heading(raw: &str) -> String {
    let no_code = strip_inline_code(raw);
    let no_links = strip_markdown_links(&no_code);
    let mut out = String::with_capacity(no_links.len());
    let mut space = false;
    for ch in no_links.chars() {
        if matches!(ch, '*' | '_' | '~') {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                space = true;
            }
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(ch);
    }
    out
}

fn strip_inline_code(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(start) = rest.find('`') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('`')
            && end > 0
        {
            out.push_str(&after[..end]);
            rest = &after[end + 1..];
        } else {
            out.push('`');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn strip_markdown_links(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find(']')
            && close > 0
            && after_open[close + 1..].starts_with('(')
            && let Some(paren_end) = after_open[close + 2..].find(')')
        {
            out.push_str(&after_open[..close]);
            rest = &after_open[close + 2 + paren_end + 1..];
        } else {
            out.push('[');
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}
