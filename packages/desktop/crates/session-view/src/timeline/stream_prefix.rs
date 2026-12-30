//! Settled-prefix Markdown memoization for streaming `TurnText` rows.
//!
//! While an assistant reply streams (`tick.stream` or `line_reveal` pacing), splitting `src` at the
//! last safe top-level CommonMark blank-line boundary lets the entire settled prefix live inside a
//! single `rune::memo("{row_key}-md-prefix", ...)` boundary. Subsequent streaming deltas skip
//! re-parsing, rebuilding, flattening, and applying all earlier blocks and only render the active
//! trailing block. Constructs that can cross blank lines, alter container unwinding, or interact
//! globally (indented code blocks, link reference definitions, display math, CommonMark §4.6 HTML
//! blocks, active Find hits, multi-block images, plugin code-block actions, or RTL prose mixed with
//! code fences) fall back to single-pass rendering.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, col};
use rune_kit::markdown::StreamSourceKey;

mod syntax;

use syntax::{
    BlockKind, ListMarker, atx_heading_level, clean, fence_close, fence_open, is_diff_lang,
    is_plain_list_start, is_plain_quote_start, is_table_delimiter, is_thematic_break, lang_range,
    leading_indent, line_dir_and_rtl, list_child_bottom, list_marker, merge, nested_quote_bottom,
    quote_child_bottom, scan_hints, seam_margin, setext_level, starts_with_html_block,
    strip_blockquote_cols, table_delimiter_cols, table_header_cols,
    table_margin, table_pair_matches,
};

use super::row_height::{FLAG_DISPLAY_MATH, FLAG_MATH, TextScan};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{CodeWrap, MarkdownHints, SplitMarkdownOpts, reply_heading_offset_split_keyed};
use crate::table_fmt::{StreamRole, TableCacheKey};

/// Minimum settled prefix byte length before splitting pays for a dedicated memo boundary.
const MIN_PREFIX_BYTES: usize = 64;
/// Inline language-tag cap for `StreamSplit`, matching `Cursor::find`'s 8-language checkpoint cap.
const MAX_SETTLED_LANGS: usize = 8;
/// Inline nesting cap for tracked CommonMark list-item content indents.
const MAX_LIST_DEPTH: usize = 8;
/// Non-zero mask XORed into `StreamSourceKey::source_id` for the settled split prefix so it stays
/// disjoint from the full stream and tail `source_id` (and preserves distinctness across parts).
const PREFIX_TAG: u64 = 0xa076_1d64_78bd_642f;

/// Derives a verified `StreamSourceKey` for the settled split prefix `src[..settled_len]`.
///
/// While `k.epoch` is unchanged, `src` is a prefix of one append-only stream, so `src[..settled_len]`
/// is byte-for-byte append-only whenever `settled_len` grows (any shrink hits `ShorterPrefix`).
#[inline]
pub(crate) fn prefix_stream_key(
    stream_key: Option<StreamSourceKey>,
    src_len: usize,
    settled_len: usize,
) -> Option<StreamSourceKey> {
    stream_key
        .filter(|k| k.len == src_len && settled_len <= src_len)
        .map(|k| StreamSourceKey::new(k.source_id ^ PREFIX_TAG, k.epoch, settled_len))
}

/// Container owning an open fenced code block so closing fences and propagated bottom margins
/// stay aligned for top-level, list-nested, and blockquote-nested code blocks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FenceOwner { TopLevel, List { min_indent: usize }, Quote { depth: usize } }
#[derive(Clone, Copy, PartialEq, Eq)]
enum MathGuard { None, Any }

/// Explicit CommonMark / GFM line-scanner state machine.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Normal,
    Unsupported,
    InFence { ch: u8, len: usize, lang: Option<(usize, usize)>, owner: FenceOwner },
}

#[derive(Clone, Copy)]
struct SplitCandidate {
    split: usize,
    prev_block: BlockKind,
    prev_bottom: BlockKind,
    next_block: BlockKind,
    settled_hints: MarkdownHints,
    settled_fences: usize,
    settled_source_fences: usize,
    settled_langs_len: usize,
    tail_dir: Option<rune::Direction>,
    settled_has_rtl: bool,
}

pub(crate) struct StreamSplit<'a> {
    pub(crate) split: usize,
    pub(crate) seam_mt: f32,
    pub(crate) settled_fences: usize,
    pub(crate) settled_source_fences: usize,
    pub(crate) settled_fence_langs: [Option<&'a str>; MAX_SETTLED_LANGS],
    pub(crate) settled_langs_len: u8,
    pub(crate) settled_langs_overflow: Vec<Option<&'a str>>,
    pub(crate) settled_hints: MarkdownHints,
    pub(crate) tail_hints: MarkdownHints,
    pub(crate) tail_dir: Option<rune::Direction>,
}

impl<'a> StreamSplit<'a> {
    #[inline]
    pub(crate) fn settled_langs(&self) -> impl Iterator<Item = Option<&'a str>> + '_ {
        self.settled_fence_langs[..usize::from(self.settled_langs_len)]
            .iter()
            .copied()
            .chain(self.settled_langs_overflow.iter().copied())
    }
}

/// Byte offsets only: the transcript's String can move on every append. Never save
/// decisions that read an unfinished line, including a table/setext lookahead.
#[derive(Clone, Default)]
pub(in crate::timeline) struct Cursor {
    pos: usize,
    state: ScanState,
    saw_blank: bool,
    prev_block: Option<BlockKind>,
    prev_bottom: Option<BlockKind>,
    block_start: usize,
    para_lines: u32,
    para_last_header: Option<(usize, u16)>,
    root_list_indent: usize,
    root_list_kind: u8,
    list_indents: [u16; MAX_LIST_DEPTH],
    list_depth: u8,
    list_empty: bool,
    fences_closed: usize,
    source_fences_closed: usize,
    langs: Vec<Option<(usize, usize)>>,
    last_prose_dir: Option<rune::Direction>,
    seen_rtl: bool,
    candidate: Option<SplitCandidate>,
    all: MarkdownHints,
    tail: MarkdownHints,
    last_ink: usize,
}

impl Cursor {
    pub(in crate::timeline) fn heap_bytes(&self) -> usize {
        self.langs.capacity() * size_of::<Option<(usize, usize)>>()
    }

    fn find<'a>(&mut self, src: &'a str, guard: MathGuard) -> Option<StreamSplit<'a>> {
        if src.len() < MIN_PREFIX_BYTES + 2 || self.state == ScanState::Unsupported { return None; }
        super::record_reply_scan(self.pos, src.len());
        let mut lines = src[self.pos..].split_inclusive('\n').peekable();
        let mut scratch = None;
        while let Some(raw) = lines.next() {
            let next = lines.peek().copied();
            // More than eight distinct code languages? Finish this frame normally,
            // but stop growing the retained checkpoint.
            if scratch.is_none()
                && (self.langs.len() >= MAX_SETTLED_LANGS
                    || !raw.ends_with('\n')
                    || (self.saw_blank && next.is_none_or(|s| !s.ends_with('\n'))))
            {
                scratch = Some(self.clone());
            }
            let scan = scratch.as_mut().unwrap_or(self);
            let line = clean(raw);
            let start = scan.pos;
            if scan.step(src, line, next.map(clean), guard).is_none() {
                scan.state = ScanState::Unsupported;
                return None;
            }
            // A table's last cells can still be revealing after a blank line.
            // From the delimiter onward use the same document tree as the
            // settled renderer. Never promote its cells to a zero-fade memo.
            if scan.prev_bottom == Some(BlockKind::Table) {
                scan.state = ScanState::Unsupported;
                return None;
            }
            if scan.candidate.is_some_and(|c| c.split == start) { scan.tail = MarkdownHints::default(); }
            let hints = scan_hints(line);
            merge(&mut scan.all, hints);
            merge(&mut scan.tail, hints);
            scan.pos += raw.len();
            if !line.trim().is_empty() { scan.last_ink = scan.pos; }
        }
        let scan = scratch.as_ref().unwrap_or(self);
        let cand = scan.candidate?;
        if scan.last_ink <= cand.split || (cand.settled_has_rtl && cand.settled_fences > 0) {
            return None;
        }
        let inline_len = cand.settled_langs_len.min(MAX_SETTLED_LANGS);
        let mut settled_fence_langs = [None; MAX_SETTLED_LANGS];
        for (dst, l) in settled_fence_langs
            .iter_mut()
            .zip(scan.langs[..inline_len].iter())
        {
            *dst = l.map(|(a, b)| &src[a..b]);
        }
        let settled_langs_overflow = if cand.settled_langs_len > MAX_SETTLED_LANGS {
            scan.langs[MAX_SETTLED_LANGS..cand.settled_langs_len]
                .iter()
                .map(|l| l.map(|(a, b)| &src[a..b]))
                .collect()
        } else {
            Vec::new()
        };
        Some(StreamSplit {
            split: cand.split,
            seam_mt: seam_margin(cand.prev_block, cand.prev_bottom, cand.next_block, table_margin()),
            settled_fences: cand.settled_fences,
            settled_source_fences: cand.settled_source_fences,
            settled_fence_langs,
            settled_langs_len: inline_len as u8,
            settled_langs_overflow,
            settled_hints: cand.settled_hints,
            tail_hints: scan.tail,
            tail_dir: cand.tail_dir,
        })
    }

    fn clear_para(&mut self) {
        self.para_lines = 0;
        self.para_last_header = None;
    }

    fn note_para_line(&mut self, line_start: usize, rest: &str, continuation: bool) {
        self.para_lines = if continuation {
            self.para_lines.saturating_add(1)
        } else {
            1
        };
        self.para_last_header =
            table_header_cols(rest, continuation).map(|cols| (line_start, cols));
    }

    fn list_indent(&self) -> usize {
        self.list_depth.checked_sub(1).map_or(0, |i| usize::from(self.list_indents[usize::from(i)]))
    }

    fn active_list_indent(&self, indent: usize) -> usize {
        self.list_indents[..usize::from(self.list_depth)]
            .iter()
            .rev()
            .map(|&c| usize::from(c))
            .find(|&c| indent >= c)
            .unwrap_or(0)
    }

    fn clear_lists(&mut self) {
        self.root_list_indent = 0;
        self.list_depth = 0;
        self.list_empty = false;
    }

    fn unwind_lists(&mut self, indent: usize) {
        while self.list_depth > 0
            && indent < usize::from(self.list_indents[usize::from(self.list_depth - 1)])
        {
            self.list_depth -= 1;
        }
    }

    fn push_list(&mut self, indent: usize, col: usize, kind: u8, empty: bool) -> Option<()> {
        let col_u16 = u16::try_from(col).ok()?;
        if self.prev_block != Some(BlockKind::List) || self.list_depth == 0 || indent < self.root_list_indent {
            self.root_list_indent = col;
            self.root_list_kind = kind;
            self.list_depth = 0;
        } else {
            self.unwind_lists(indent);
        }
        let depth = usize::from(self.list_depth);
        if depth >= MAX_LIST_DEPTH { return None; }
        self.list_indents[depth] = col_u16;
        self.list_depth += 1;
        self.list_empty = empty;
        Some(())
    }

    fn set_top(&mut self, kind: BlockKind, line_start: usize) {
        self.clear_lists();
        self.prev_block = Some(kind);
        self.prev_bottom = Some(kind);
        self.block_start = line_start;
        self.clear_para();
    }

    fn seam(&mut self, next_block: BlockKind) {
        if self.pos >= MIN_PREFIX_BYTES && let Some(prev_block) = self.prev_block {
            self.candidate = Some(SplitCandidate {
                split: self.pos,
                prev_block,
                prev_bottom: self.prev_bottom.unwrap_or(prev_block),
                next_block,
                settled_fences: self.fences_closed,
                settled_source_fences: self.source_fences_closed,
                settled_langs_len: self.langs.len(),
                settled_hints: self.all,
                tail_dir: self.last_prose_dir,
                settled_has_rtl: self.seen_rtl,
            });
        }
    }

    fn para_open(&self) -> bool {
        !self.saw_blank
            && matches!((self.prev_block, self.prev_bottom), (Some(BlockKind::Para), _) | (Some(BlockKind::List | BlockKind::Quote), Some(BlockKind::Para)))
    }

    fn accepts_list_marker(&self, indent: usize, m: ListMarker<'_>) -> bool {
        let same_outer = self.prev_block == Some(BlockKind::List) && indent < self.root_list_indent && m.kind == self.root_list_kind;
        !self.para_open() || m.can_interrupt_para || same_outer
    }

    fn try_open_list_fence(&mut self, line_start: usize, line: &str, indent: usize, rest: &str, guard: MathGuard) -> Option<bool> {
        if self.prev_block == Some(BlockKind::List)
            && self.root_list_indent > 0
            && indent >= self.root_list_indent
            && let Some(fence) = fence_open(rest)
        {
            let min_indent = self.active_list_indent(indent);
            if indent > min_indent + 3 { return Some(false); }
            self.unwind_lists(indent);
            self.open_fence(line_start, line, fence, FenceOwner::List { min_indent }, guard)?;
            return Some(true);
        }
        Some(false)
    }

    fn open_fence(&mut self, line_start: usize, line: &str, (ch, len, lang): (u8, usize, Option<&str>), owner: FenceOwner, guard: MathGuard) -> Option<()> {
        if lang.is_some_and(|l| {
            l.eq_ignore_ascii_case("mermaid") || l.contains(['&', '\\'])
                || (guard == MathGuard::Any && (l.eq_ignore_ascii_case("math") || l.eq_ignore_ascii_case("latex") || l.eq_ignore_ascii_case("tex")))
        }) { return None; }
        self.state = ScanState::InFence { ch, len, lang: lang_range(line_start, line, lang), owner };
        self.saw_blank = false;
        self.clear_para();
        self.prev_bottom = Some(BlockKind::Code);
        match owner {
            FenceOwner::TopLevel => { self.clear_lists(); self.prev_block = Some(BlockKind::Code); self.block_start = line_start; }
            FenceOwner::Quote { .. } => { self.clear_lists(); self.prev_block = Some(BlockKind::Quote); self.block_start = line_start; }
            FenceOwner::List { .. } => { self.prev_block = Some(BlockKind::List); }
        }
        Some(())
    }

    fn close_fence(&mut self, src: &str, lang: Option<(usize, usize)>, owner: FenceOwner) {
        self.state = ScanState::Normal;
        self.fences_closed += 1;
        let lang_str = lang.map(|(a, b)| &src[a..b]);
        if !is_diff_lang(lang_str) { self.source_fences_closed += 1; }
        if !self.langs.iter().any(|&saved| saved.map(|(a, b)| &src[a..b]) == lang_str) { self.langs.push(lang); }
        self.clear_para();
        self.prev_bottom = Some(BlockKind::Code);
        self.prev_block = Some(match owner {
            FenceOwner::TopLevel => BlockKind::Code,
            FenceOwner::List { .. } => BlockKind::List,
            FenceOwner::Quote { .. } => BlockKind::Quote,
        });
    }

    fn step(&mut self, src: &str, line: &str, next: Option<&str>, guard: MathGuard) -> Option<()> {
        if line.as_bytes().contains(&b'\r') { return None; }
        let line_start = self.pos;
        let (indent, rest) = leading_indent(line);
        let is_blank = rest.is_empty();

        match self.state {
            ScanState::InFence { ch, len, lang, owner } => {
                match owner {
                    FenceOwner::TopLevel if indent <= 3 && fence_close(rest, ch, len) => self.close_fence(src, lang, owner),
                    FenceOwner::List { min_indent } if !is_blank => {
                        if indent < min_indent { return None; }
                        if indent - min_indent <= 3 && fence_close(rest, ch, len) { self.close_fence(src, lang, owner); }
                        else if guard == MathGuard::Any && has_math_marker(line) { return None; }
                    }
                    FenceOwner::Quote { depth } => {
                        let (got, inner_indent, inner_rest) = strip_blockquote_cols(line, depth);
                        if got < depth { return None; }
                        if inner_indent <= 3 && fence_close(inner_rest, ch, len) { self.close_fence(src, lang, owner); }
                    }
                    _ => {}
                }
                return Some(());
            }
            ScanState::Unsupported => return None,
            ScanState::Normal => {}
        }

        if is_blank {
            if self.list_empty { return None; }
            self.saw_blank = true;
            self.clear_para();
            return Some(());
        }
        self.list_empty = false;

        // CommonMark §4.7 link reference definitions anywhere outside fences (top-level, multi-line,
        // or container-nested) can resolve links across the whole document.
        if line.contains("]:") { return None; }
        // Display math delimiters and CommonMark §4.6 HTML blocks fall back cleanly to single-pass.
        if line.contains("$$") || line.contains("\\[") || rest.trim_end_matches([' ', '\t']) == "$"
            || (guard == MathGuard::Any && has_math_marker(line))
            || (indent <= 3 && starts_with_html_block(rest))
        { return None; }

        // Indented lines (4+ columns): allow nested list items and list-scoped fenced code blocks
        // whose indent sits inside the active list item, bailing on indented code blocks.
        if indent >= 4 {
            if self.prev_block == Some(BlockKind::List) {
                if let Some(m) = list_marker(indent, rest) {
                    if m.indented_code || indent > self.active_list_indent(indent) + 3 || !self.accepts_list_marker(indent, m) { return None; }
                    self.push_list(indent, m.col, m.kind, m.after.is_empty())?;
                    if let Some(fence) = fence_open(m.after) {
                        self.open_fence(line_start, line, fence, FenceOwner::List { min_indent: m.col }, guard)?;
                        return Some(());
                    }
                    self.prev_bottom = Some(list_child_bottom(m.after, next)?);
                    self.saw_blank = false;
                    return Some(());
                }
                if self.try_open_list_fence(line_start, line, indent, rest, guard)? { return Some(()); }
            }
            return None;
        }

        if self.try_open_list_fence(line_start, line, indent, rest, guard)? { return Some(()); }
        if let Some(fence) = fence_open(rest) {
            if self.saw_blank && indent == 0 { self.seam(BlockKind::Code); }
            self.open_fence(line_start, line, fence, FenceOwner::TopLevel, guard)?;
            return Some(());
        }

        let is_rule = is_thematic_break(rest);
        let is_quote = rest.starts_with('>');
        let inside_list = indent > 0 && self.prev_block == Some(BlockKind::List) && indent >= self.root_list_indent;
        let list_match = (!is_rule).then(|| list_marker(indent, rest)).flatten().filter(|&m| self.accepts_list_marker(indent, m));
        let is_list = list_match.is_some();
        let atx = atx_heading_level(rest);

        if is_quote {
            let (q_depth, inner_indent, inner_rest) = strip_blockquote_cols(line, usize::MAX);
            if inner_indent >= 4 || starts_with_html_block(inner_rest) { return None; }
            if let Some(fence) = fence_open(inner_rest) {
                if inside_list { return None; }
                if self.saw_blank && indent == 0 && line_start >= MIN_PREFIX_BYTES { self.seam(BlockKind::Quote); }
                self.open_fence(line_start, line, fence, FenceOwner::Quote { depth: q_depth }, guard)?;
                return Some(());
            }
            if let Some(qm) = list_marker(inner_indent, inner_rest) && (qm.indented_code || fence_open(qm.after).is_some()) {
                return None;
            }
        }
        if let Some(m) = list_match {
            if m.indented_code { return None; }
            if let Some(fence) = fence_open(m.after) {
                if self.prev_block != Some(BlockKind::List) || indent < self.root_list_indent {
                    self.block_start = line_start;
                }
                self.push_list(indent, m.col, m.kind, false)?;
                self.open_fence(line_start, line, fence, FenceOwner::List { min_indent: m.col }, guard)?;
                return Some(());
            }
            list_child_bottom(m.after, next)?;
        }

        let next_rest = next.and_then(|l| { let (ni, nr) = leading_indent(l); (ni <= 3).then_some(nr) });

        if self.saw_blank {
            let cur_kind = if let Some(lvl) = atx { BlockKind::Heading(lvl) }
            else if is_rule { BlockKind::Rule }
            else if is_quote { BlockKind::Quote }
            else if is_list { BlockKind::List }
            else if next_rest.is_some_and(|nr| table_pair_matches(rest, nr, false)) { BlockKind::Table }
            else if let Some(lvl) = next_rest.and_then(setext_level) { BlockKind::Heading(lvl) }
            else { BlockKind::Para };
            let safe_start = indent == 0 && line_start >= MIN_PREFIX_BYTES && match cur_kind {
                BlockKind::List => self.prev_block != Some(BlockKind::List) && list_match.is_some_and(|m| is_plain_list_start(m.after, next)),
                BlockKind::Quote => is_plain_quote_start(strip_blockquote_cols(line, usize::MAX).2, next),
                _ => !rest.starts_with("!["),
            };
            if safe_start { self.seam(cur_kind); }
            self.saw_blank = false;
            if inside_list {
                if let Some(m) = list_match {
                    self.push_list(indent, m.col, m.kind, m.after.is_empty())?;
                    self.prev_bottom = list_child_bottom(m.after, next);
                } else {
                    self.unwind_lists(indent);
                    if is_quote {
                        self.prev_bottom = Some(nested_quote_bottom(rest, next, None));
                    } else {
                        self.prev_bottom = Some(if rest.starts_with("![") { BlockKind::Image } else { cur_kind });
                    }
                }
            } else {
                self.clear_lists();
                self.prev_block = Some(cur_kind);
                self.block_start = line_start;
                if cur_kind == BlockKind::Para {
                    self.note_para_line(line_start, rest, false);
                } else {
                    self.clear_para();
                }
                self.prev_bottom = Some(match cur_kind {
                    BlockKind::List => match list_match {
                        Some(m) => {
                            self.push_list(indent, m.col, m.kind, m.after.is_empty())?;
                            list_child_bottom(m.after, next).unwrap_or(BlockKind::Para)
                        }
                        None => BlockKind::Para,
                    },
                    BlockKind::Quote => quote_child_bottom(rest, next, None),
                    _ if rest.starts_with("![") => BlockKind::Image,
                    _ => cur_kind,
                });
            }
        } else if let Some(lvl) = atx {
            if inside_list { self.unwind_lists(indent); self.prev_bottom = Some(BlockKind::Heading(lvl)); } else { self.set_top(BlockKind::Heading(lvl), line_start); }
        } else if self.prev_block == Some(BlockKind::Para) && let Some(lvl) = setext_level(rest) {
            self.set_top(BlockKind::Heading(lvl), self.block_start);
            if let Some(cand) = self.candidate.as_mut() && cand.split == self.block_start { cand.next_block = BlockKind::Heading(lvl); }
        } else if self.prev_block == Some(BlockKind::Para)
            && let Some(delim_cols) = table_delimiter_cols(rest)
            && let Some((hdr_start, hdr_cols)) = self.para_last_header
            && hdr_cols == delim_cols
        {
            // When `para_lines >= 2`, split off the preceding paragraph lines before `hdr_start`
            // (matching `rune-markdown`'s `TABLES_INTERRUPT_PARAGRAPH`) instead of swallowing them
            // into `BlockKind::Table` or rewriting a candidate anchored at `self.block_start`.
            let table_start = if self.para_lines >= 2 {
                hdr_start
            } else {
                self.block_start
            };
            self.set_top(BlockKind::Table, table_start);
            if let Some(cand) = self.candidate.as_mut()
                && cand.split == table_start
            {
                cand.next_block = BlockKind::Table;
            }
        } else if inside_list && self.prev_bottom == Some(BlockKind::Para) && indent >= self.list_indent() && let Some(lvl) = setext_level(rest) {
            self.prev_bottom = Some(BlockKind::Heading(lvl));
        } else if is_rule {
            if inside_list {
                self.unwind_lists(indent);
                self.prev_bottom = Some(BlockKind::Rule);
            } else {
                self.set_top(BlockKind::Rule, line_start);
            }
        } else if is_quote {
            if inside_list {
                self.unwind_lists(indent);
                self.prev_bottom = Some(nested_quote_bottom(rest, next, self.prev_bottom));
            } else {
                let carry = (self.prev_block == Some(BlockKind::Quote)).then_some(self.prev_bottom).flatten();
                if self.prev_block != Some(BlockKind::Quote) { self.block_start = line_start; }
                self.clear_lists();
                self.clear_para();
                self.prev_block = Some(BlockKind::Quote);
                self.prev_bottom = Some(quote_child_bottom(rest, next, carry));
            }
        } else if let Some(m) = list_match {
            if self.prev_block != Some(BlockKind::List) { self.block_start = line_start; }
            self.push_list(indent, m.col, m.kind, m.after.is_empty())?;
            self.clear_para();
            self.prev_block = Some(BlockKind::List);
            self.prev_bottom = list_child_bottom(m.after, next);
        } else {
            match self.prev_block {
                Some(BlockKind::Table) if rest.contains('|') => {}
                Some(BlockKind::List) if matches!(self.prev_bottom, Some(BlockKind::Code | BlockKind::Rule | BlockKind::Heading(_))) && indent < self.root_list_indent => {
                    self.set_top(BlockKind::Para, line_start);
                    self.note_para_line(line_start, rest, false);
                }
                Some(BlockKind::List | BlockKind::Quote) => {
                    if self.prev_block == Some(BlockKind::List) && !self.para_open() && indent < self.list_indent() {
                        if !matches!(self.prev_bottom, Some(BlockKind::Code | BlockKind::Rule | BlockKind::Heading(_))) {
                            return None;
                        }
                        self.unwind_lists(indent);
                    }
                    if rest.starts_with("![") { self.prev_bottom = Some(BlockKind::Image); }
                    else if is_table_delimiter(rest) { self.prev_bottom = Some(BlockKind::Table); }
                    else if matches!(self.prev_bottom, Some(BlockKind::Code | BlockKind::Rule | BlockKind::Image | BlockKind::Heading(_))) { self.prev_bottom = Some(BlockKind::Para); }
                }
                Some(BlockKind::Para) => {
                    if self.prev_bottom == Some(BlockKind::Image) { self.prev_bottom = Some(BlockKind::Para); }
                    self.note_para_line(line_start, rest, true);
                }
                _ => {
                    self.set_top(BlockKind::Para, line_start);
                    if rest.starts_with("![") { self.prev_bottom = Some(BlockKind::Image); }
                    self.note_para_line(line_start, rest, false);
                }
            }
        }

        if !is_rule {
            let (dir, rtl) = line_dir_and_rtl(rest);
            if dir.is_some() { self.last_prose_dir = dir; }
            self.seen_rtl |= rtl;
        }
        Some(())
    }
}

#[inline]
fn has_math_marker(line: &str) -> bool {
    line.as_bytes().contains(&b'$') || line.contains("\\(") || line.contains("\\[")
}

/// Incremental settled-prefix split lookup for streaming reasoning Markdown (`style::reasoning`).
pub(crate) fn find_split(src: &str, stream_key: Option<StreamSourceKey>) -> Option<StreamSplit<'_>> {
    let epoch = stream_key.filter(|k| k.len == src.len()).map(|k| k.epoch);
    super::row_height::with_reply(epoch, src.len(), |reply| reply.split.find(src, MathGuard::Any))
}

/// Attempts to render a streaming Markdown reply as a memoized settled prefix plus an active
/// trailing block. Returns `None` whenever single-pass rendering is required.
type MdMedia = crate::images::markdown::MdMedia;

struct TrySplitArgs<'a> {
    session: &'a str, row_key: &'a str, src: &'a str, fade: f32, animate: bool, windowed: bool,
    message: Option<&'a str>, prompt: Option<rune::Direction>, scan: Option<TextScan>,
    tips: &'a [(String, String)], stream_key: Option<StreamSourceKey>,
    style: &'a rune_kit::MarkdownStyle, bool_code_ov: bool, row_max_w: f32, row_pl: f32,
    get_msg_rc: &'a dyn Fn() -> Option<Rc<str>>, make_media: &'a dyn Fn() -> Option<MdMedia>,
}

struct SplitRenderArgs<'a> {
    src: &'a str, fade: f32, streaming: bool, animate: bool, style: rune_kit::MarkdownStyle,
    copied: Rc<[String]>, get_msg_rc: &'a dyn Fn() -> Option<Rc<str>>,
    make_media: &'a dyn Fn() -> Option<MdMedia>, tips: &'a [(String, String)],
    dir: Option<rune::Direction>, wrap: CodeWrap, hints: Option<MarkdownHints>,
    stream_key: Option<StreamSourceKey>, split_opts: SplitMarkdownOpts,
}

mod ops {
    use std::rc::Rc;
    use rune::El;
    use super::{CodeWrap, SplitRenderArgs};
    use crate::TimelineHost;
    use crate::images::MediaStore;
    use crate::palette::Pal;

    pub(super) trait SplitOps: 'static {
        fn has_rewrite_markdown(&self, src: &str) -> bool;
        fn has_code_block_actions(&self, p: &Pal, lang: Option<&str>) -> bool;
        fn copied_shared(&self) -> Rc<[String]>;
        fn copied_stamp(&self) -> u64;
        fn code_blocks_version(&self) -> u64;
        fn column_frame_key(&self, session: &str) -> Option<Rc<str>>;
        fn media_store(&self) -> &MediaStore;
        fn reply_link_help_version(&self) -> Option<u64>;
        fn wrap_code_blocks(&self) -> bool;
        fn code_wrap_row_stamp(&self, row_key: &str) -> u64;
        fn session_directory(&self, session: &str) -> Option<&str>;
        fn code_wrap(&self, row_key: &str) -> CodeWrap;
        fn render_split(&self, p: &Pal, a: SplitRenderArgs<'_>) -> El;
    }

    const _: Option<&dyn SplitOps> = None;

    impl<S: TimelineHost> SplitOps for S {
        fn has_rewrite_markdown(&self, src: &str) -> bool { S::rewrite_markdown(src).is_some() }
        fn has_code_block_actions(&self, p: &Pal, lang: Option<&str>) -> bool { !S::code_block_actions(p, lang, "").is_empty() }
        fn copied_shared(&self) -> Rc<[String]> { crate::copied::shared(self) }
        fn copied_stamp(&self) -> u64 { crate::copied::stamp(self) }
        fn code_blocks_version(&self) -> u64 { <S as TimelineHost>::code_blocks_version(self) }
        fn column_frame_key(&self, session: &str) -> Option<Rc<str>> { crate::genui::column_frame_key_for(self, Some(session)) }
        fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
        fn reply_link_help_version(&self) -> Option<u64> { S::reply_link_help_version() }
        fn wrap_code_blocks(&self) -> bool { <S as TimelineHost>::wrap_code_blocks(self) }
        fn code_wrap_row_stamp(&self, row_key: &str) -> u64 { <S as TimelineHost>::code_wrap_row_info(self, row_key).0 }
        fn session_directory(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_directory(self, session) }
        fn code_wrap(&self, row_key: &str) -> CodeWrap { CodeWrap::of(self, row_key) }
        fn render_split(&self, p: &Pal, a: SplitRenderArgs<'_>) -> El {
            crate::style::markdown_styled_wrap_split::<S>(
                p, a.src, a.fade, a.streaming, a.animate, a.style, &[], a.copied, a.get_msg_rc,
                a.make_media, a.tips, a.dir, None, a.wrap, a.hints, a.stream_key, a.split_opts,
            )
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_render_split<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, row_key: &str, src: &str, fade: f32,
    animate: bool, windowed: bool, message: Option<&str>,
    prompt: Option<rune::Direction>, scan: Option<TextScan>, tips: &[(String, String)],
    stream_key: Option<StreamSourceKey>, style: &rune_kit::MarkdownStyle, bool_code_ov: bool,
    row_max_w: f32, row_pl: f32, get_msg_rc: &impl Fn() -> Option<Rc<str>>,
    make_media: &impl Fn() -> Option<MdMedia>,
) -> Option<El> {
    try_render_split_inner(s, p, TrySplitArgs {
        session, row_key, src, fade, animate, windowed, message, prompt, scan, tips, stream_key, style,
        bool_code_ov, row_max_w, row_pl, get_msg_rc, make_media,
    })
}

#[inline(never)]
fn try_render_split_inner(s: &dyn ops::SplitOps, p: &Pal, a: TrySplitArgs<'_>) -> Option<El> {
    let TrySplitArgs {
        session, row_key, src, fade, animate, windowed, message, prompt, scan, tips, stream_key, style,
        bool_code_ov, row_max_w, row_pl, get_msg_rc, make_media,
    } = a;
    if scan.is_some_and(|sc| sc.has(FLAG_DISPLAY_MATH) || sc.has(super::row_height::FLAG_MERMAID))
        || (scan.is_none() && crate::style::may_have_mermaid_diagram(src))
        || s.has_rewrite_markdown(src)
    { return None; }
    let epoch = stream_key.filter(|k| k.len == src.len() && scan.is_some()).map(|k| k.epoch);
    let math_guard = if scan.is_none_or(|sc| sc.has(FLAG_MATH)) { MathGuard::Any } else { MathGuard::None };
    let info = super::row_height::with_reply(epoch, src.len(), |reply| {
        if reply.single_line(src.len()) { return None; }
        reply.split.find(src, math_guard)
    })?;
    if info.settled_hints.has_img && info.tail_hints.has_img { return None; }
    if info.settled_fences > 0 && (s.has_code_block_actions(p, None)
        || info.settled_langs().any(|lang| s.has_code_block_actions(p, lang)))
    { return None; }

    let copied = s.copied_shared();
    let settled = &src[..info.split];
    let tail = &src[info.split..];
    let prefix_sk = prefix_stream_key(stream_key, src.len(), settled.len());
    let heading_offset = reply_heading_offset_split_keyed(settled, tail, prefix_sk);
    let overflow_frame = bool_code_ov.then(|| s.column_frame_key(session)).flatten();
    let table_doc_key = stream_key.map(|k| k.source_id).unwrap_or_else(|| {
        let mut h = DefaultHasher::new();
        (Rc::as_ptr(&s.media_store().markdown).addr(), row_key).hash(&mut h);
        h.finish()
    });
    let prefix_ver = {
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(), crate::scroller::device_scale().to_bits(),
            (crate::style::hover_none(), animate, windowed),
            (row_max_w.to_bits(), row_pl.to_bits(), bool_code_ov, crate::style::content_w().to_bits(), overflow_frame.as_deref()),
            (prompt, message, session, row_key, tips, s.reply_link_help_version(), heading_offset),
        ).hash(&mut h);
        match stream_key {
            Some(k) if k.len == src.len() => (1u8, k.source_id, k.epoch, info.split).hash(&mut h),
            _ => (0u8, settled).hash(&mut h),
        }
        if info.settled_fences > 0 {
            (s.copied_stamp(), s.wrap_code_blocks(), s.code_wrap_row_stamp(row_key),
                rune_kit::syntax::web_ready_generation(), s.code_blocks_version()).hash(&mut h);
        }
        // `row_max_w` holds the constant bleed cap for centered tables, so hash `style` (which
        // includes `text_width`) when a settled prefix may contain a table or un-bucketed fence.
        if !bool_code_ov && (info.settled_fences > 0 || info.settled_hints.has_pipe) {
            style.hash(&mut h);
        }
        if info.settled_hints.has_img || info.settled_hints.has_link {
            let m = s.media_store();
            (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str()), s.session_directory(session)).hash(&mut h);
        }
        h.finish()
    };

    let prefix_el = with_prefixed_key(row_key, "-md-prefix", |prefix_key| {
        rune::memo(prefix_key, prefix_ver, || {
            let wrap = s.code_wrap(row_key).with_overflow_frame(overflow_frame.clone());
            s.render_split(p, SplitRenderArgs {
                src: settled, fade: 0.0, streaming: false, animate, style: style.clone(),
                copied: Rc::clone(&copied), get_msg_rc, make_media, tips, dir: prompt, wrap,
                hints: Some(info.settled_hints), stream_key: prefix_sk,
                split_opts: SplitMarkdownOpts { table_key: Some(TableCacheKey::new(table_doc_key, StreamRole::Prefix)), code_index_offset: 0, diff_index_offset: 0, heading_level_offset: heading_offset, windowed, reply_streaming: true },
            }).key(prefix_key)
        })
    });

    let tail_stream_key = stream_key.filter(|k| k.len == src.len()).map(|k| {
        let mixed_epoch = k.epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (info.split as u64);
        StreamSourceKey::new(k.source_id, mixed_epoch, tail.len())
    });
    let tail_wrap = s.code_wrap(row_key).with_overflow_frame(overflow_frame);
    let tail_el = s.render_split(p, SplitRenderArgs {
        src: tail, fade, streaming: true, animate, style: style.clone(), copied, get_msg_rc,
        make_media, tips, dir: info.tail_dir.or(prompt), wrap: tail_wrap,
        hints: Some(info.tail_hints), stream_key: tail_stream_key,
        split_opts: SplitMarkdownOpts { table_key: Some(TableCacheKey::new(table_doc_key, StreamRole::Tail)), code_index_offset: info.settled_source_fences, diff_index_offset: info.settled_fences.saturating_sub(info.settled_source_fences), heading_level_offset: heading_offset, windowed, reply_streaming: true },
    }).key("md-tail");
    let tail_el = if info.seam_mt > 0.0 { tail_el.mt(info.seam_mt) } else { tail_el };
    Some(col().w_full().child(prefix_el).child(tail_el))
}
