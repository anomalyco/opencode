//! Incremental blank, heading, flag, UTF-16-length, and lazy content-hash state for [`super::ReasoningText`]'s `Live`
//! variant.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::sync::OnceLock;

use super::{
    FLAG_BLANK, clean_heading, content_hash_bytes, is_setext_underline, parse_atx_heading,
    parse_strong_heading, strip_html_tags, update_flags, utf16_len_of,
};

#[derive(Clone, Copy, Debug)]
enum HtmlScan {
    /// No unclosed `<h1..6>` open tag starts before `pos`.
    Clear { pos: usize },
    /// An unclosed `<h1..6>` open tag starts at `open_at` with no closing `</h1..6>` yet.
    Open { open_at: usize },
}

/// Live streaming reasoning buffer paired with incremental heading/blank state and a lazily cached
/// hash (`OnceLock` preserves `Send + Sync` without atomics on `&mut self` invalidation).
#[derive(Clone, Debug)]
pub(super) struct LiveReasoning {
    pub(super) text: String,
    best: Option<(usize, Box<str>)>,
    setext: Option<Box<str>>,
    pub(super) cached_hash: OnceLock<u64>,
    html: HtmlScan,
    /// Byte span of the last sealed line for setext underlines (`start == end` when none/empty).
    prev_line: (usize, usize),
    /// Byte offset after the last sealed line terminator (`\n`, or `\r` not at EOF).
    sealed_pos: usize,
    pub(super) utf16_len: usize,
    pub(super) flags: u8,
    aux: u8,
}

impl LiveReasoning {
    pub(super) fn new(text: String) -> Self {
        let mut flags = FLAG_BLANK;
        let mut aux = 0u8;
        update_flags(&text, 0, &mut flags, &mut aux);
        let utf16_len = utf16_len_of(&text);
        let mut live = Self {
            text,
            best: None,
            setext: None,
            cached_hash: OnceLock::new(),
            html: HtmlScan::Clear { pos: 0 },
            prev_line: (0, 0),
            sealed_pos: 0,
            utf16_len,
            flags,
            aux,
        };
        live.advance_lines(0);
        live.advance_html(0);
        live
    }

    pub(super) fn push_str(&mut self, delta: &str) {
        let prev_len = self.text.len();
        self.text.push_str(delta);
        self.cached_hash = OnceLock::new();
        self.utf16_len = self.utf16_len.saturating_add(utf16_len_of(delta));
        update_flags(&self.text, prev_len, &mut self.flags, &mut self.aux);
        self.advance_lines(prev_len);
        self.advance_html(prev_len);
    }

    fn advance_lines(&mut self, prev_len: usize) {
        let bytes = self.text.as_bytes();
        let mut pos = self.sealed_pos;
        // A trailing `\r` from the previous chunk stays unsealed so a split `\r\n` never creates a
        // phantom blank line; probe from `prev_len - 1` so single-line streams stay `O(delta)`.
        let mut scan = prev_len.saturating_sub(1).max(pos);
        while let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[scan..]) {
            let line_end = scan + rel;
            let next_pos = if bytes[line_end] == b'\r' {
                match bytes.get(line_end + 1) {
                    Some(&b'\n') => line_end + 2,
                    Some(_) => line_end + 1,
                    None => break,
                }
            } else {
                line_end + 1
            };
            let line = &self.text[pos..line_end];
            if let Some(raw) = parse_atx_heading(line).or_else(|| parse_strong_heading(line)) {
                consider_heading(&mut self.best, pos, clean_heading(raw));
            }
            if self.prev_line.0 < self.prev_line.1 && is_setext_underline(line) {
                let cleaned = clean_heading(&self.text[self.prev_line.0..self.prev_line.1]);
                if !cleaned.is_empty() {
                    self.setext = Some(cleaned.into_boxed_str());
                }
            }
            self.prev_line = (pos, line_end);
            pos = next_pos;
            scan = next_pos;
        }
        self.sealed_pos = pos;
    }

    fn advance_html(&mut self, prev_len: usize) {
        let start = match self.html {
            HtmlScan::Clear { pos } => pos,
            HtmlScan::Open { open_at } => {
                // Closing `</h1..6>` tags are 5 bytes; re-scan only when one completes in `delta`.
                let probe = prev_len.saturating_sub(4).max(open_at);
                if find_closing_h_tag_bytes(self.text.as_bytes(), probe).is_none() {
                    return;
                }
                open_at
            }
        };
        self.html = scan_html_headings(&self.text, start, &mut self.best);
    }

    fn tail_line(&self) -> Option<&str> {
        let bytes = self.text.as_bytes();
        if self.sealed_pos >= bytes.len() {
            return None;
        }
        let end = bytes.len() - usize::from(bytes.last() == Some(&b'\r'));
        Some(&self.text[self.sealed_pos..end])
    }

    fn tail_md(&self, line: &str) -> Option<String> {
        if self.best.as_ref().is_some_and(|(at, _)| self.sealed_pos < *at) {
            return None;
        }
        let cleaned = clean_heading(parse_atx_heading(line).or_else(|| parse_strong_heading(line))?);
        (!cleaned.is_empty()).then_some(cleaned)
    }

    fn tail_setext(&self, line: &str) -> Option<String> {
        if self.prev_line.0 >= self.prev_line.1 || !is_setext_underline(line) {
            return None;
        }
        let cleaned = clean_heading(&self.text[self.prev_line.0..self.prev_line.1]);
        (!cleaned.is_empty()).then_some(cleaned)
    }

    pub(super) fn heading(&self) -> Option<Cow<'_, str>> {
        if (self.flags & FLAG_BLANK) != 0 {
            return None;
        }
        let tail = self.tail_line();
        if let Some(h) = tail.and_then(|l| self.tail_md(l)) {
            return Some(Cow::Owned(h));
        }
        if let Some((_, value)) = &self.best {
            return Some(Cow::Borrowed(value));
        }
        if let Some(h) = tail.and_then(|l| self.tail_setext(l)) {
            return Some(Cow::Owned(h));
        }
        self.setext.as_deref().map(Cow::Borrowed)
    }

    pub(super) fn take_heading(&mut self) -> Option<Box<str>> {
        if (self.flags & FLAG_BLANK) != 0 {
            return None;
        }
        if let Some(h) = self.tail_line().and_then(|l| self.tail_md(l)) {
            return Some(h.into_boxed_str());
        }
        if let Some((_, value)) = self.best.take() {
            return Some(value);
        }
        if let Some(h) = self.tail_line().and_then(|l| self.tail_setext(l)) {
            return Some(h.into_boxed_str());
        }
        self.setext.take()
    }

    #[inline]
    pub(super) fn content_hash(&self) -> u64 {
        *self.cached_hash.get_or_init(|| content_hash_bytes(self.text.as_bytes()))
    }

    #[inline]
    pub(super) fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.text.capacity())
            .saturating_add(self.best.as_ref().map_or(0, |(_, s)| s.len()))
            .saturating_add(self.setext.as_deref().map_or(0, str::len))
    }
}

pub(super) fn last_html_heading(src: &str) -> Option<(usize, String)> {
    let mut best = None;
    scan_html_headings(src, 0, &mut best);
    best.map(|(idx, val)| (idx, val.into_string()))
}

fn consider_heading(best: &mut Option<(usize, Box<str>)>, index: usize, candidate: String) {
    if !candidate.is_empty() && best.as_ref().is_none_or(|(at, _)| index >= *at) {
        *best = Some((index, candidate.into_boxed_str()));
    }
}

fn scan_html_headings(src: &str, mut i: usize, best: &mut Option<(usize, Box<str>)>) -> HtmlScan {
    let bytes = src.as_bytes();
    while i + 3 < bytes.len() {
        let Some(rel) = memchr::memchr(b'<', &bytes[i..]) else {
            return HtmlScan::Clear { pos: bytes.len() };
        };
        i += rel;
        if i + 3 >= bytes.len() {
            break;
        }
        if matches!(bytes[i + 1], b'h' | b'H')
            && (b'1'..=b'6').contains(&bytes[i + 2])
            && !bytes[i + 3].is_ascii_alphanumeric()
        {
            let Some(open_end_rel) = memchr::memchr(b'>', &bytes[i + 3..]) else {
                return HtmlScan::Open { open_at: i };
            };
            let inner_start = i + 3 + open_end_rel + 1;
            let Some((inner_end, after_close)) = find_closing_h_tag_bytes(bytes, inner_start) else {
                return HtmlScan::Open { open_at: i };
            };
            let stripped = strip_html_tags(&src[inner_start..inner_end]);
            consider_heading(best, i, clean_heading(&stripped));
            i = after_close;
            continue;
        }
        i += 1;
    }
    HtmlScan::Clear { pos: i }
}

fn find_closing_h_tag_bytes(bytes: &[u8], mut j: usize) -> Option<(usize, usize)> {
    while j + 4 < bytes.len() {
        j += memchr::memchr(b'<', &bytes[j..])?;
        if j + 4 >= bytes.len() {
            break;
        }
        if bytes[j + 1] == b'/'
            && matches!(bytes[j + 2], b'h' | b'H')
            && (b'1'..=b'6').contains(&bytes[j + 3])
            && bytes[j + 4] == b'>'
        {
            return Some((j, j + 5));
        }
        j += 1;
    }
    None
}
