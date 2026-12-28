//! Bounded TLS cache for single-pass user-prompt Markdown/fold content flags.
//!
//! Keyed by `(ProseText::content_hash(), text.len())` so settled compressed `ProseText`
//! (`>= 512 B`) answers Markdown detection, fold viewport eligibility, code-block, tick,
//! media, Mermaid, math, and newline predicates in O(1) with zero `ColdStr` decompression
//! on cache hits, and shares entries with `&str` callers via [`opencode_kit::model::content_hash_bytes`].

use std::cell::RefCell;

use opencode_kit::model::ProseText;
use rune_kit::markdown::{Block, parse_cached_with};

use super::{CHECK_DIALECT, DIALECT};
use crate::timeline::lru::{SessionLru, ensure_rest_hook};

const USER_MD_SCAN_KEPT: usize = 512;

/// Byte cap above which user prompts bypass Markdown scanning and stay on the bounded plain path.
pub(crate) const MAX_USER_MARKDOWN_BYTES: usize = 64 * 1024;

const HAS_MARKDOWN: u16 = 1 << 0;
const HAS_FENCE: u16 = 1 << 1;
const HAS_INDENTED_CODE: u16 = 1 << 2;
const HAS_TICK: u16 = 1 << 3;
const HAS_MEDIA: u16 = 1 << 4;
const HAS_MERMAID: u16 = 1 << 5;
const HAS_MATH: u16 = 1 << 6;
const HAS_NEWLINE: u16 = 1 << 7;
const PLAIN_NEEDS_VIEWPORT: u16 = 1 << 8;
const HAS_PIPE: u16 = 1 << 9;
const HAS_BLOCK: u16 = 1 << 10;
const HAS_OVER_LINES: u16 = 1 << 11;

const LUT_NEWLINE: u8 = 1 << 0;
const LUT_MAY_MD_PUNCT: u8 = 1 << 1;
const LUT_DIGIT_DOT_PAREN: u8 = 1 << 2;
const LUT_SPECIAL: u8 = 1 << 3;
const LUT_ALL: u8 = LUT_NEWLINE | LUT_MAY_MD_PUNCT | LUT_DIGIT_DOT_PAREN | LUT_SPECIAL;

/// Per-byte dispatch mask for [`compute_scan`]; bytes whose bits under the active mask are `0` are
/// inert mid-line prose and UTF-8 bytes once leading indentation and `md_line_start` are settled.
static USER_SCAN_LUT: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        let c = b as u8;
        let mut m = 0u8;
        if c == b'\n' {
            m |= LUT_NEWLINE;
        }
        if matches!(
            c,
            b'#' | b'*'
                | b'_'
                | b'`'
                | b'~'
                | b'['
                | b'<'
                | b'>'
                | b'-'
                | b'+'
                | b'|'
                | b'$'
                | b'\\'
                | b'='
                | b'\t'
        ) {
            m |= LUT_MAY_MD_PUNCT;
        }
        if c.is_ascii_digit() || c == b'.' || c == b')' {
            m |= LUT_DIGIT_DOT_PAREN;
        }
        if matches!(
            c,
            b'`' | b'~' | b'|' | b'!' | b':' | b'w' | b'&' | b'$' | b'\\' | b'l' | b'L' | b'm'
                | b'M'
        ) {
            m |= LUT_SPECIAL;
        }
        t[b] = m;
        b += 1;
    }
    t
};

/// Cached content-independent flags for a user prompt body.
#[derive(Clone, Copy, Default)]
pub(crate) struct UserMarkdownScan {
    flags: u16,
}

impl UserMarkdownScan {
    pub(crate) const EMPTY: Self = Self { flags: 0 };
    pub(crate) const OVERSIZED: Self = Self { flags: HAS_NEWLINE | HAS_OVER_LINES };

    #[inline]
    fn has(self, bit: u16) -> bool {
        self.flags & bit != 0
    }

    #[inline]
    pub(crate) fn has_markdown(self) -> bool {
        self.has(HAS_MARKDOWN)
    }

    #[inline]
    pub(crate) fn is_active(self) -> bool {
        super::enabled() && self.has_markdown()
    }

    #[inline]
    pub(crate) fn has_fence(self) -> bool {
        self.has(HAS_FENCE)
    }

    #[inline]
    pub(crate) fn has_code_block(self) -> bool {
        self.flags & (HAS_FENCE | HAS_INDENTED_CODE) != 0
    }

    #[inline]
    pub(crate) fn has_tick(self) -> bool {
        self.has(HAS_TICK)
    }

    #[inline]
    pub(crate) fn has_media(self) -> bool {
        self.has(HAS_MEDIA)
    }

    #[inline]
    pub(crate) fn has_mermaid(self) -> bool {
        self.has(HAS_MERMAID)
    }

    #[inline]
    pub(crate) fn has_math(self) -> bool {
        self.has(HAS_MATH)
    }

    #[inline]
    pub(crate) fn has_newline(self) -> bool {
        self.has(HAS_NEWLINE)
    }

    #[inline]
    pub(crate) fn plain_needs_viewport(self) -> bool {
        self.has(PLAIN_NEEDS_VIEWPORT)
    }

    #[inline]
    pub(crate) fn has_block(self) -> bool {
        self.has(HAS_BLOCK)
    }

    #[inline]
    pub(crate) fn has_over_lines(self) -> bool {
        self.has(HAS_OVER_LINES)
    }

    #[inline]
    pub(crate) fn has_pipe(self) -> bool {
        self.has(HAS_PIPE)
    }

    #[inline]
    pub(crate) fn needs_block_width(self) -> bool {
        self.is_active()
            && self.has(HAS_BLOCK)
            && self.flags & (HAS_FENCE | HAS_INDENTED_CODE | HAS_PIPE) != 0
    }
}

/// Process-stable hash matching [`ProseText::content_hash`] bit-for-bit.
#[inline]
pub(crate) fn content_hash(src: &str) -> u64 {
    opencode_kit::model::content_hash_bytes(src.as_bytes())
}

thread_local! {
    static USER_MD_SCANS: RefCell<SessionLru<(u64, usize), UserMarkdownScan, USER_MD_SCAN_KEPT>> =
        RefCell::new(SessionLru::new());
}

/// Detects code blocks nested inside blockquotes or list items where leading container markers
/// stop the byte scan's column-4 indentation check before the code block's own indentation.
fn blocks_have_code(blocks: &[Block], rem: usize) -> bool {
    if rem == 0 {
        return true;
    }
    blocks.iter().any(|b| match b {
        Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) => true,
        Block::Quote(inner) => blocks_have_code(inner, rem - 1),
        Block::List { items, .. } => items.iter().any(|item| blocks_have_code(item, rem - 1)),
        _ => false,
    })
}

/// Fused single-pass byte scan + at most one `parse_cached_with` call for all user-bubble flags.
fn compute_scan(src: &str) -> UserMarkdownScan {
    if src.is_empty() {
        return UserMarkdownScan::EMPTY;
    }
    if src.len() > MAX_USER_MARKDOWN_BYTES {
        return UserMarkdownScan::OVERSIZED;
    }
    let trimmed = src.trim_end();
    let trimmed_len = trimmed.len();
    let bytes = src.as_bytes();
    let len = bytes.len();

    let mut flags = 0u16;
    let mut may_md = false;
    let mut autolink_check = false;
    let mut inline_math = false;
    let mut math_word = false;
    let mut mermaid_word = false;
    let mut has_fence_escape = false;

    let mut line_start_idx = 0usize;
    let mut md_line_start = true;
    let mut md_spaces = 0u8;
    let mut prev_digit = false;

    let mut indent_open = true;
    let mut indent_cols = 0usize;
    let mut line_has_4_cols = false;

    let mut trimmed_newlines = 0usize;

    let mut i = 0usize;
    while i < len {
        if (!indent_open || flags & HAS_INDENTED_CODE != 0) && (may_md || !md_line_start) {
            let mask = if may_md { LUT_NEWLINE | LUT_SPECIAL } else { LUT_ALL };
            let start = i;
            while i < len && USER_SCAN_LUT[bytes[i] as usize] & mask == 0 {
                i += 1;
            }
            if i > start {
                prev_digit = false;
                if i >= len {
                    break;
                }
            }
        }
        let b = bytes[i];
        if b == b'\n' {
            flags |= HAS_NEWLINE;
            if i < trimmed_len && trimmed_newlines < crate::fold::OVER {
                trimmed_newlines += 1;
            }
            if line_has_4_cols
                && (flags & HAS_INDENTED_CODE == 0)
                && !src[line_start_idx..i].trim().is_empty()
            {
                flags |= HAS_INDENTED_CODE;
            }
            line_start_idx = i + 1;
            md_line_start = true;
            md_spaces = 0;
            prev_digit = false;
            indent_open = true;
            indent_cols = 0;
            line_has_4_cols = false;
            i += 1;
            continue;
        }

        let class = USER_SCAN_LUT[b as usize];

        if indent_open && (flags & HAS_INDENTED_CODE == 0) {
            match b {
                b' ' => {
                    indent_cols += 1;
                    if indent_cols >= 4 {
                        line_has_4_cols = true;
                        indent_open = false;
                    }
                }
                b'\t' => {
                    indent_cols += 4 - (indent_cols % 4);
                    if indent_cols >= 4 {
                        line_has_4_cols = true;
                        indent_open = false;
                    }
                }
                // `b'\r'` and non-indent bytes stop leading-indent tracking before column 4.
                _ => {
                    indent_open = false;
                }
            }
        }

        if !may_md {
            if class & LUT_MAY_MD_PUNCT != 0 || (prev_digit && (b == b'.' || b == b')')) {
                may_md = true;
            } else if md_line_start {
                if b == b' ' {
                    md_spaces += 1;
                    if md_spaces >= 4 {
                        may_md = true;
                    }
                } else {
                    md_line_start = false;
                }
            }
            prev_digit = b.is_ascii_digit();
        }

        if class & LUT_SPECIAL == 0 {
            i += 1;
            continue;
        }

        match b {
            b'`' => {
                flags |= HAS_TICK;
                if (flags & HAS_FENCE == 0)
                    && i + 3 <= len
                    && bytes[i + 1] == b'`'
                    && bytes[i + 2] == b'`'
                {
                    flags |= HAS_FENCE;
                }
            }
            b'~' => {
                if (flags & HAS_FENCE == 0)
                    && i + 3 <= len
                    && bytes[i + 1] == b'~'
                    && bytes[i + 2] == b'~'
                {
                    flags |= HAS_FENCE;
                }
            }
            b'|' => {
                flags |= HAS_PIPE;
            }
            b'!' => {
                if (flags & HAS_MEDIA == 0) && i + 1 < len && bytes[i + 1] == b'[' {
                    flags |= HAS_MEDIA;
                }
            }
            b':' => {
                if i + 3 <= len && bytes[i + 1] == b'/' && bytes[i + 2] == b'/' {
                    flags |= HAS_MEDIA;
                    autolink_check = true;
                }
            }
            b'w' => {
                if i + 4 <= len && &bytes[i + 1..i + 4] == b"ww." {
                    flags |= HAS_MEDIA;
                    autolink_check = true;
                }
            }
            b'&' => {
                autolink_check = true;
                has_fence_escape = true;
            }
            b'$' => {
                inline_math = true;
            }
            b'\\' => {
                has_fence_escape = true;
                if !inline_math && i + 1 < len && matches!(bytes[i + 1], b'(' | b'[') {
                    inline_math = true;
                }
            }
            b'l' | b'L' => {
                if !math_word && i + 5 <= len && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"atex") {
                    math_word = true;
                }
            }
            b'm' | b'M' => {
                if !math_word && i + 4 <= len && bytes[i + 1..i + 4].eq_ignore_ascii_case(b"ath") {
                    math_word = true;
                }
                if !mermaid_word
                    && i + 7 <= len
                    && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"ermaid")
                {
                    mermaid_word = true;
                }
            }
            _ => {}
        }

        i += 1;
    }

    if line_has_4_cols
        && (flags & HAS_INDENTED_CODE == 0)
        && !src[line_start_idx..].trim().is_empty()
    {
        flags |= HAS_INDENTED_CODE;
    }

    if inline_math || ((flags & HAS_FENCE != 0) && math_word) {
        flags |= HAS_MATH;
    }
    if (flags & HAS_FENCE != 0)
        && (mermaid_word || has_fence_escape)
        && crate::style::may_have_mermaid_diagram(src)
    {
        flags |= HAS_MERMAID;
    }
    if trimmed_newlines >= crate::fold::OVER {
        flags |= HAS_OVER_LINES;
    } else if len > 30 * crate::fold::OVER {
        flags |= PLAIN_NEEDS_VIEWPORT;
    }
    if may_md && !trimmed.is_empty() {
        // Reuse `DIALECT` directly when no bare URL (or character reference that could decode to
        // one) can trigger GFM autolinking, avoiding duplicate entries in `rune-kit`'s parse cache.
        let dialect = if autolink_check {
            CHECK_DIALECT
        } else {
            DIALECT
        };
        let blocks = parse_cached_with(src, dialect);
        let mut has_md = false;
        let mut has_block = false;
        for b in &*blocks {
            match b {
                Block::Para(inl) => {
                    has_md |= !inl.spans.is_empty() || !inl.links.is_empty();
                }
                _ => {
                    has_md = true;
                    has_block = true;
                    break;
                }
            }
        }
        if has_md {
            flags |= HAS_MARKDOWN;
        }
        if has_block {
            flags |= HAS_BLOCK;
            if (flags & (HAS_FENCE | HAS_INDENTED_CODE) == 0) && blocks_have_code(&blocks, 256) {
                flags |= HAS_INDENTED_CODE;
            }
        }
    }

    UserMarkdownScan { flags }
}

/// Registers the timeline TLS rest hook on this UI thread for sibling caches (e.g. `fold`).
pub(crate) fn register_rest_hook() {
    ensure_rest_hook();
}

/// O(1) cache-only lookup for `text`; returns `None` on misses without decompressing `ColdStr`.
pub(crate) fn scan_prose_cached(text: &ProseText) -> Option<UserMarkdownScan> {
    let len = text.len();
    if len == 0 {
        return Some(UserMarkdownScan::EMPTY);
    }
    if len > MAX_USER_MARKDOWN_BYTES {
        return Some(UserMarkdownScan::OVERSIZED);
    }
    let key = (text.content_hash(), len);
    USER_MD_SCANS.with_borrow_mut(|m| m.get_mut(&key).copied())
}

/// Returns cached user-prompt flags for `text`, avoiding `ColdStr` decompression on hits.
pub(crate) fn scan_prose(text: &ProseText) -> UserMarkdownScan {
    let len = text.len();
    if len == 0 {
        return UserMarkdownScan::EMPTY;
    }
    if len > MAX_USER_MARKDOWN_BYTES {
        return UserMarkdownScan::OVERSIZED;
    }
    let key = (text.content_hash(), len);
    if let Some(hit) = USER_MD_SCANS.with_borrow_mut(|m| m.get_mut(&key).copied()) {
        return hit;
    }
    let scan = text.with_str(compute_scan);
    USER_MD_SCANS.with_borrow_mut(|m| {
        m.insert_or_evict(key, scan);
    });
    ensure_rest_hook();
    scan
}

/// Returns cached user-prompt flags for `src` using a precomputed [`content_hash`].
pub(crate) fn scan_str_with_hash(src: &str, hash: u64) -> UserMarkdownScan {
    if src.is_empty() {
        return UserMarkdownScan::EMPTY;
    }
    if src.len() > MAX_USER_MARKDOWN_BYTES {
        return UserMarkdownScan::OVERSIZED;
    }
    let key = (hash, src.len());
    if let Some(hit) = USER_MD_SCANS.with_borrow_mut(|m| m.get_mut(&key).copied()) {
        return hit;
    }
    let scan = compute_scan(src);
    USER_MD_SCANS.with_borrow_mut(|m| {
        m.insert_or_evict(key, scan);
    });
    ensure_rest_hook();
    scan
}

/// Returns cached user-prompt flags for `src`, sharing LRU slots with [`scan_prose`].
pub(crate) fn scan_str(src: &str) -> UserMarkdownScan {
    if src.is_empty() {
        return UserMarkdownScan::EMPTY;
    }
    if src.len() > MAX_USER_MARKDOWN_BYTES {
        return UserMarkdownScan::OVERSIZED;
    }
    scan_str_with_hash(src, content_hash(src))
}

pub(in crate::timeline) fn rest_trim(has_active: bool, full_rest: bool) {
    USER_MD_SCANS.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.trim_to(if !has_active {
                0
            } else if full_rest {
                64
            } else {
                128
            });
        }
    });
}

pub(in crate::timeline) fn cache_bytes() -> usize {
    USER_MD_SCANS.with(|c| c.try_borrow().map_or(0, |m| m.table_bytes()))
}
