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

use rune::{El, col};
use rune_kit::markdown::StreamSourceKey;

use super::row_height::{FLAG_MATH, TextScan};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{CodeWrap, MarkdownHints, SplitMarkdownOpts};
use crate::table_fmt::{StreamRole, TableCacheKey};

/// Minimum settled prefix byte length before splitting pays for a dedicated memo boundary.
const MIN_PREFIX_BYTES: usize = 64;

/// Container owning an open fenced code block so closing fences and propagated bottom margins
/// stay aligned for top-level, list-nested, and blockquote-nested code blocks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FenceOwner { TopLevel, List { min_indent: usize }, Quote { depth: usize } }
#[derive(Clone, Copy, PartialEq, Eq)]
enum MathGuard { None, Paren, Any }

/// Explicit CommonMark / GFM line-scanner state machine.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Normal,
    Unsupported,
    InFence { ch: u8, len: usize, lang: Option<(usize, usize)>, owner: FenceOwner },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind { Para, Heading(u8), Code, List, Quote, Rule, Table, Image }

#[derive(Clone, Copy)]
struct ListMarker<'a> {
    col: usize,
    after: &'a str,
    kind: u8,
    indented_code: bool,
    can_interrupt_para: bool,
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
    pub(crate) settled_fence_langs: Vec<Option<&'a str>>,
    pub(crate) settled_hints: MarkdownHints,
    pub(crate) tail_hints: MarkdownHints,
    pub(crate) tail_dir: Option<rune::Direction>,
}

#[inline]
fn table_margin() -> [f32; 2] {
    if opencode_ui::readability::table_look() == opencode_ui::readability::TableLook::LegacyTray {
        [12.0, 16.0]
    } else {
        [16.0, 16.0]
    }
}

/// Top/bottom margins matching `rune-kit-core/src/markdown/style.rs:244-249` and
/// `crates/opencode-ui/src/style.rs:438, 525`.
#[inline]
fn block_margins(kind: BlockKind, tbl: [f32; 2]) -> (f32, f32) {
    match kind {
        BlockKind::Para => (0.0, 12.0),
        BlockKind::Heading(1) => (28.0, 12.0),
        BlockKind::Heading(2) => (24.0, 10.0),
        BlockKind::Heading(_) => (20.0, 8.0),
        BlockKind::Code => (12.0, 24.0),
        BlockKind::List => (8.0, 12.0),
        BlockKind::Quote => (16.0, 16.0),
        BlockKind::Rule => (20.0, 20.0),
        BlockKind::Table => (tbl[0], tbl[1]),
        BlockKind::Image => (24.0, 24.0),
    }
}

/// Collapsed vertical margin at a top-level block seam, matching
/// `rune-kit-core/src/markdown/render/blocks/stack.rs:235-241` and `render.rs:198-238`.
#[inline]
fn seam_margin(prev: BlockKind, prev_bottom: BlockKind, next: BlockKind, tbl: [f32; 2]) -> f32 {
    let prev_mb = block_margins(prev, tbl).1.max(block_margins(prev_bottom, tbl).1);
    let (next_mt, _) = block_margins(next, tbl);
    match next {
        BlockKind::Heading(_) | BlockKind::Rule | BlockKind::Image => next_mt.max(prev_mb),
        _ if matches!(prev, BlockKind::Heading(_)) => prev_mb,
        _ => next_mt.max(prev_mb),
    }
}

fn leading_indent(line: &str) -> (usize, &str) {
    let bytes = line.as_bytes();
    let (mut cols, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        match bytes[i] {
            b' ' => { cols += 1; i += 1; }
            b'\t' => { cols += 4 - (cols % 4); i += 1; }
            _ => break,
        }
    }
    (cols, &line[i..])
}

/// Matches `rune-kit-core/src/markdown/parser/tags.rs:43-47`: fence info tags split at both
/// whitespace and commas (e.g. `diff,ignore` -> `"diff"`).
fn fence_open(rest: &str) -> Option<(u8, usize, Option<&str>)> {
    let b = rest.as_bytes();
    let ch = *b.first()?;
    if ch != b'`' && ch != b'~' { return None; }
    let len = b.iter().take_while(|&&c| c == ch).count();
    if len < 3 || (ch == b'`' && b[len..].contains(&b'`')) { return None; }
    let lang = rest[len..].trim_start_matches([' ', '\t']).split(|c: char| c.is_whitespace() || c == ',').next().filter(|s| !s.is_empty());
    Some((ch, len, lang))
}

fn fence_close(rest: &str, ch: u8, len: usize) -> bool {
    let b = rest.as_bytes();
    let run = b.iter().take_while(|&&c| c == ch).count();
    run >= len && b[run..].iter().all(|&c| c == b' ' || c == b'\t')
}

fn is_diff_lang(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| l.eq_ignore_ascii_case("diff") || l.eq_ignore_ascii_case("patch"))
}

fn lang_range(line_start: usize, line: &str, lang: Option<&str>) -> Option<(usize, usize)> {
    lang.map(|s| { let start = line_start + (s.as_ptr() as usize - line.as_ptr() as usize); (start, start + s.len()) })
}

fn atx_heading_level(rest: &str) -> Option<u8> {
    let b = rest.as_bytes();
    let hashes = b.iter().take_while(|&&c| c == b'#').count();
    ((1..=6).contains(&hashes) && b.get(hashes).is_none_or(|&c| c == b' ' || c == b'\t')).then_some(hashes.min(4) as u8)
}

fn setext_level(rest: &str) -> Option<u8> {
    let b = rest.trim_end_matches([' ', '\t']).as_bytes();
    let ch = *b.first()?;
    ((ch == b'=' || ch == b'-') && b.iter().all(|&c| c == ch)).then_some(if ch == b'=' { 1 } else { 2 })
}

fn is_thematic_break(rest: &str) -> bool {
    let (mut marker, mut count) = (0u8, 0usize);
    for &c in rest.as_bytes() {
        match c {
            b' ' | b'\t' => {}
            b'-' | b'*' | b'_' => {
                if marker == 0 { marker = c; } else if c != marker { return false; }
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

/// CommonMark §5.2 list marker (matching `pulldown-cmark`'s paragraph-interruption rule: only
/// non-empty unordered markers or `1.`/`1)` can interrupt an open paragraph).
fn list_marker(line_indent: usize, rest: &str) -> Option<ListMarker<'_>> {
    let b = rest.as_bytes();
    let (marker_len, kind, ordered_one) = if let Some(&first) = b.first()
        && matches!(first, b'-' | b'*' | b'+')
        && b.get(1).is_none_or(|&c| c == b' ' || c == b'\t')
    {
        (1, first, true)
    } else {
        let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
        if (1..=9).contains(&digits)
            && let Some(&delim @ (b'.' | b')')) = b.get(digits)
            && b.get(digits + 1).is_none_or(|&c| c == b' ' || c == b'\t')
        {
            (digits + 1, delim, digits == 1 && b[0] == b'1')
        } else {
            return None;
        }
    };
    let (sp_cols, after) = leading_indent(&rest[marker_len..]);
    let col = line_indent + marker_len + if after.is_empty() || sp_cols >= 5 { 1 } else { sp_cols };
    Some(ListMarker { col, after, kind, indented_code: !after.is_empty() && sp_cols >= 5, can_interrupt_para: !after.is_empty() && ordered_one })
}

fn strip_blockquote_prefix(mut rest: &str) -> (usize, &str) {
    let mut depth = 0usize;
    loop {
        let (sp, next) = leading_indent(rest);
        let Some(after) = (sp <= 3).then(|| next.strip_prefix('>')).flatten() else { return (depth, rest); };
        depth += 1;
        rest = after.strip_prefix(' ').or_else(|| after.strip_prefix('\t')).unwrap_or(after);
    }
}

fn strip_blockquote_exact(mut rest: &str, depth: usize) -> Option<&str> {
    for _ in 0..depth {
        let (sp, next) = leading_indent(rest);
        let after = (sp <= 3).then(|| next.strip_prefix('>')).flatten()?;
        rest = after.strip_prefix(' ').or_else(|| after.strip_prefix('\t')).unwrap_or(after);
    }
    Some(rest)
}

fn is_table_delimiter(rest: &str) -> bool {
    let t = rest.trim_matches([' ', '\t']);
    !t.is_empty() && t.contains('-') && t.contains('|') && t.bytes().all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

/// CommonMark §4.6 HTML block openers (including `<!--`, `<?`, `<!DOCTYPE`, `<![CDATA[`, and
/// container/raw tags that may span blank lines).
fn starts_with_html_block(rest: &str) -> bool {
    if !rest.starts_with('<') { return false; }
    if rest.starts_with("<!") || rest.starts_with("<?") { return true; }
    let b = rest.as_bytes();
    const TAGS: &[&[u8]] = &[b"<pre", b"<script", b"<style", b"<textarea", b"<div", b"<table", b"<details"];
    TAGS.iter().any(|tag| {
        b.len() >= tag.len()
            && b[..tag.len()].eq_ignore_ascii_case(tag)
            && b.get(tag.len()).is_none_or(|&c| matches!(c, b' ' | b'\t' | b'>' | b'/'))
    })
}

fn child_bottom_kind(inner: &str, next_is_table: bool) -> BlockKind {
    if inner.starts_with("![") { BlockKind::Image }
    else if is_thematic_break(inner) { BlockKind::Rule }
    else if is_table_delimiter(inner) || next_is_table { BlockKind::Table }
    else { BlockKind::Para }
}

fn list_child_bottom(after: &str, next: Option<&str>) -> Option<BlockKind> {
    if starts_with_html_block(after) { return None; }
    if after.starts_with('>') {
        let (qi, qr) = leading_indent(strip_blockquote_prefix(after).1);
        if qi >= 4 || fence_open(qr).is_some() || starts_with_html_block(qr) { return None; }
        return Some(BlockKind::Quote);
    }
    let next_tbl = next.is_some_and(|l| { let (ni, nr) = leading_indent(l); ni <= 3 && is_table_delimiter(nr) });
    Some(child_bottom_kind(after, next_tbl))
}

fn quote_child_bottom(rest: &str, next: Option<&str>, carry: Option<BlockKind>) -> BlockKind {
    let inner = leading_indent(strip_blockquote_prefix(rest).1).1;
    // Trailing empty `>` lines preserve the previous quoted block's bottom margin (e.g. 24 pt Code).
    if inner.is_empty() { return carry.unwrap_or(BlockKind::Para); }
    let next_tbl = next.is_some_and(|l| { let (ni, nr) = leading_indent(strip_blockquote_prefix(l).1); ni <= 3 && is_table_delimiter(nr) });
    child_bottom_kind(inner, next_tbl)
}

fn nested_quote_bottom(rest: &str, next: Option<&str>, carry: Option<BlockKind>) -> BlockKind {
    let qb = quote_child_bottom(rest, next, carry);
    if block_margins(qb, [16.0, 16.0]).1 > 16.0 { qb } else { BlockKind::Quote }
}

fn is_plain_container_head(s: &str) -> bool {
    !s.is_empty() && !s.starts_with("![") && atx_heading_level(s).is_none()
        && !is_thematic_break(s) && list_marker(0, s).is_none() && !starts_with_html_block(s)
}

fn is_plain_list_start(after: &str, next: Option<&str>) -> bool {
    is_plain_container_head(after) && !after.starts_with('>') && fence_open(after).is_none()
        && !next.is_some_and(|l| { let r = leading_indent(l).1; setext_level(r).is_some() || is_table_delimiter(r) })
}

fn is_plain_quote_start(inner_rest: &str, next: Option<&str>) -> bool {
    is_plain_container_head(inner_rest)
        && !next.is_some_and(|l| { let (ni, nr) = leading_indent(strip_blockquote_prefix(l).1); ni <= 3 && setext_level(nr).is_some() })
}

fn scan_hints(s: &str) -> MarkdownHints {
    let b = s.as_bytes();
    let has_img = s.contains("![");
    MarkdownHints {
        has_pipe: b.contains(&b'|'),
        has_img,
        has_link: has_img || b.contains(&b'[') || s.contains("://") || s.contains("www."),
        has_ses_raw: s.contains("session-raw:"),
        has_fence: s.contains("```") || s.contains("~~~"),
    }
}

/// First strong directional character on a prose line (matching Unicode UAX #9 P2/P3) plus whether
/// the line contains any RTL strong character.
fn line_dir_and_rtl(s: &str) -> (Option<rune::Direction>, bool) {
    if s.is_ascii() {
        return (s.bytes().any(|b| b.is_ascii_alphabetic()).then_some(rune::Direction::Ltr), false);
    }
    let (mut first, mut has_rtl) = (None, false);
    for ch in s.chars() {
        let cp = ch as u32;
        if (0x0590..=0x08FF).contains(&cp) || (0xFB1D..=0xFEFC).contains(&cp) {
            has_rtl = true;
            if first.is_none() { first = Some(rune::Direction::Rtl); }
        } else if ch.is_alphabetic() && first.is_none() {
            first = Some(rune::Direction::Ltr);
        }
    }
    (first, has_rtl)
}

fn merge(all: &mut MarkdownHints, add: MarkdownHints) {
    all.has_pipe |= add.has_pipe;
    all.has_img |= add.has_img;
    all.has_link |= add.has_link;
    all.has_ses_raw |= add.has_ses_raw;
    all.has_fence |= add.has_fence;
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
    root_list_indent: usize,
    root_list_kind: u8,
    list_indent: usize,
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

fn clean(raw: &str) -> &str {
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    line.strip_suffix('\r').unwrap_or(line)
}

impl Cursor {
    pub(in crate::timeline) fn heap_bytes(&self) -> usize {
        self.langs.capacity() * size_of::<Option<(usize, usize)>>()
    }

    pub(super) fn find<'a>(&mut self, src: &'a str, guard: MathGuard) -> Option<StreamSplit<'a>> {
        if src.len() < MIN_PREFIX_BYTES + 2 || self.state == ScanState::Unsupported { return None; }
        super::record_reply_scan(self.pos, src.len());
        let mut lines = src[self.pos..].split_inclusive('\n').peekable();
        let mut scratch = None;
        while let Some(raw) = lines.next() {
            let next = lines.peek().copied();
            // More than eight distinct code languages? Finish this frame normally,
            // but stop growing the retained checkpoint.
            if scratch.is_none()
                && (self.langs.len() >= 8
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
        if scan.last_ink <= cand.split || (cand.settled_has_rtl && cand.settled_fences > 0) { return None; }
        Some(StreamSplit {
            split: cand.split,
            seam_mt: seam_margin(cand.prev_block, cand.prev_bottom, cand.next_block, table_margin()),
            settled_fences: cand.settled_fences,
            settled_source_fences: cand.settled_source_fences,
            settled_fence_langs: scan.langs[..cand.settled_langs_len].iter().map(|l| l.map(|(a, b)| &src[a..b])).collect(),
            settled_hints: cand.settled_hints,
            tail_hints: scan.tail,
            tail_dir: cand.tail_dir,
        })
    }

    fn set_top(&mut self, kind: BlockKind, line_start: usize) {
        self.prev_block = Some(kind);
        self.prev_bottom = Some(kind);
        self.block_start = line_start;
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
            && indent <= self.list_indent + 3
            && let Some(fence) = fence_open(rest)
        {
            let min_indent = if indent >= self.list_indent { self.list_indent } else { self.root_list_indent };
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
        self.prev_bottom = Some(BlockKind::Code);
        match owner {
            FenceOwner::TopLevel => { self.prev_block = Some(BlockKind::Code); self.block_start = line_start; }
            FenceOwner::Quote { .. } => { self.prev_block = Some(BlockKind::Quote); self.block_start = line_start; }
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
        self.prev_bottom = Some(BlockKind::Code);
        self.prev_block = Some(match owner {
            FenceOwner::TopLevel => BlockKind::Code,
            FenceOwner::List { .. } => BlockKind::List,
            FenceOwner::Quote { .. } => BlockKind::Quote,
        });
    }

    fn step(&mut self, src: &str, line: &str, next: Option<&str>, guard: MathGuard) -> Option<()> {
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
                    }
                    FenceOwner::Quote { depth } => {
                        let (inner_indent, inner_rest) = leading_indent(strip_blockquote_exact(line, depth)?);
                        if inner_indent <= 3 && fence_close(inner_rest, ch, len) { self.close_fence(src, lang, owner); }
                    }
                    _ => {}
                }
                return Some(());
            }
            ScanState::Unsupported => return None,
            ScanState::Normal => {}
        }

        if is_blank { self.saw_blank = true; return Some(()); }

        // CommonMark §4.7 link reference definitions anywhere outside fences (top-level, multi-line,
        // or container-nested) can resolve links across the whole document.
        if line.contains("]:") { return None; }
        // Display math delimiters and CommonMark §4.6 HTML blocks fall back cleanly to single-pass.
        if line.contains("$$") || line.contains("\\[") || rest.trim_end_matches([' ', '\t']) == "$"
            || (guard != MathGuard::None && line.contains("\\(")) || (guard == MathGuard::Any && line.as_bytes().contains(&b'$'))
            || (indent <= 3 && starts_with_html_block(rest))
        { return None; }

        // Indented lines (4+ columns): allow nested list items and list-scoped fenced code blocks
        // whose indent sits inside the active list item, bailing on indented code blocks.
        if indent >= 4 {
            if self.prev_block == Some(BlockKind::List) {
                if let Some(m) = list_marker(indent, rest) {
                    if m.indented_code || !self.accepts_list_marker(indent, m) { return None; }
                    self.list_indent = m.col;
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
            let (q_depth, q_inner) = strip_blockquote_prefix(rest);
            let (inner_indent, inner_rest) = leading_indent(q_inner);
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
                    self.root_list_indent = m.col;
                    self.root_list_kind = m.kind;
                    self.block_start = line_start;
                }
                self.list_indent = m.col;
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
            else if next_rest.is_some_and(is_table_delimiter) { BlockKind::Table }
            else if let Some(lvl) = next_rest.and_then(setext_level) { BlockKind::Heading(lvl) }
            else { BlockKind::Para };
            let safe_start = indent == 0 && line_start >= MIN_PREFIX_BYTES && match cur_kind {
                BlockKind::List => self.prev_block != Some(BlockKind::List) && list_match.is_some_and(|m| is_plain_list_start(m.after, next)),
                BlockKind::Quote => is_plain_quote_start(leading_indent(strip_blockquote_prefix(rest).1).1, next),
                _ => !rest.starts_with("!["),
            };
            if safe_start { self.seam(cur_kind); }
            self.saw_blank = false;
            if inside_list {
                if let Some(m) = list_match {
                    self.list_indent = m.col;
                    self.prev_bottom = list_child_bottom(m.after, next);
                } else if is_quote {
                    self.prev_bottom = Some(nested_quote_bottom(rest, next, None));
                } else {
                    self.prev_bottom = Some(if rest.starts_with("![") { BlockKind::Image } else { cur_kind });
                }
            } else {
                self.prev_block = Some(cur_kind);
                self.block_start = line_start;
                self.prev_bottom = Some(match cur_kind {
                    BlockKind::List => match list_match {
                        Some(m) => {
                            self.root_list_indent = m.col;
                            self.root_list_kind = m.kind;
                            self.list_indent = m.col;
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
            if inside_list { self.prev_bottom = Some(BlockKind::Heading(lvl)); } else { self.set_top(BlockKind::Heading(lvl), line_start); }
        } else if self.prev_block == Some(BlockKind::Para) && let Some(lvl) = setext_level(rest) {
            self.prev_block = Some(BlockKind::Heading(lvl));
            self.prev_bottom = Some(BlockKind::Heading(lvl));
            if let Some(cand) = self.candidate.as_mut() && cand.split == self.block_start { cand.next_block = BlockKind::Heading(lvl); }
        } else if self.prev_block == Some(BlockKind::Para) && is_table_delimiter(rest) {
            self.prev_block = Some(BlockKind::Table);
            self.prev_bottom = Some(BlockKind::Table);
            if let Some(cand) = self.candidate.as_mut() && cand.split == self.block_start { cand.next_block = BlockKind::Table; }
        } else if is_rule {
            if inside_list {
                let kind = if setext_level(rest).is_some() && self.prev_bottom == Some(BlockKind::Para) { BlockKind::Heading(2) } else { BlockKind::Rule };
                self.prev_bottom = Some(kind);
            } else {
                self.set_top(BlockKind::Rule, line_start);
            }
        } else if is_quote {
            if inside_list {
                self.prev_bottom = Some(nested_quote_bottom(rest, next, self.prev_bottom));
            } else {
                let carry = (self.prev_block == Some(BlockKind::Quote)).then_some(self.prev_bottom).flatten();
                if self.prev_block != Some(BlockKind::Quote) { self.block_start = line_start; }
                self.prev_block = Some(BlockKind::Quote);
                self.prev_bottom = Some(quote_child_bottom(rest, next, carry));
            }
        } else if let Some(m) = list_match {
            if self.prev_block != Some(BlockKind::List) || indent < self.root_list_indent {
                self.root_list_indent = m.col;
                self.root_list_kind = m.kind;
            }
            if self.prev_block != Some(BlockKind::List) { self.block_start = line_start; }
            self.list_indent = m.col;
            self.prev_block = Some(BlockKind::List);
            self.prev_bottom = list_child_bottom(m.after, next);
        } else {
            match self.prev_block {
                Some(BlockKind::Table) if rest.contains('|') => {}
                Some(BlockKind::List) if matches!(self.prev_bottom, Some(BlockKind::Code | BlockKind::Rule)) && indent < self.root_list_indent => {
                    self.set_top(BlockKind::Para, line_start);
                }
                Some(BlockKind::List | BlockKind::Quote) => {
                    if rest.starts_with("![") { self.prev_bottom = Some(BlockKind::Image); }
                    else if is_table_delimiter(rest) { self.prev_bottom = Some(BlockKind::Table); }
                    else if matches!(self.prev_bottom, Some(BlockKind::Code | BlockKind::Rule | BlockKind::Image)) { self.prev_bottom = Some(BlockKind::Para); }
                }
                Some(BlockKind::Para) => {
                    if self.prev_bottom == Some(BlockKind::Image) { self.prev_bottom = Some(BlockKind::Para); }
                }
                _ => {
                    self.prev_block = Some(BlockKind::Para);
                    self.prev_bottom = Some(if rest.starts_with("![") { BlockKind::Image } else { BlockKind::Para });
                    self.block_start = line_start;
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

/// Incremental settled-prefix split lookup for streaming reasoning Markdown (`style::reasoning`).
pub(crate) fn find_split(src: &str, stream_key: Option<StreamSourceKey>) -> Option<StreamSplit<'_>> {
    let epoch = stream_key.filter(|k| k.len == src.len()).map(|k| k.epoch);
    super::row_height::with_reply(epoch, src.len(), |reply| reply.split.find(src, MathGuard::Any))
}

/// Attempts to render a streaming Markdown reply as a memoized settled prefix plus an active
/// trailing block. Returns `None` whenever single-pass rendering is required.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_render_split<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, row_key: &str, src: &str, fade: f32,
    animate: bool, message: Option<&str>,
    prompt: Option<rune::Direction>, scan: Option<TextScan>, tips: &[(String, String)],
    stream_key: Option<StreamSourceKey>, style: &rune_kit::MarkdownStyle, bool_code_ov: bool,
    row_max_w: f32, row_pl: f32, msg_rc: Option<&Rc<str>>,
    make_media: &impl Fn() -> Option<crate::images::markdown::MdMedia>,
) -> Option<El> {
    // Rune derives FenceId.offset from the start of the supplied document. Moving a
    // diagram from md-tail to md-prefix and then the full body would change both
    // that offset and its scroll parent. Let Rune memoize the original blocks instead.
    if scan.is_some_and(|sc| sc.has(FLAG_MATH) || sc.has(super::row_height::FLAG_MERMAID))
        || (scan.is_none() && crate::style::may_have_mermaid_diagram(src))
        || S::rewrite_markdown(src).is_some()
    { return None; }
    let epoch = stream_key.filter(|k| k.len == src.len() && scan.is_some()).map(|k| k.epoch);
    let info = super::row_height::with_reply(epoch, src.len(), |reply| {
        if reply.single_line(src.len()) { return None; }
        reply.split.find(src, if scan.is_none() { MathGuard::Paren } else { MathGuard::None })
    })?;
    if info.settled_hints.has_img && info.tail_hints.has_img { return None; }
    if info.settled_fences > 0 && (!S::code_block_actions(p, None, "").is_empty()
        || info.settled_fence_langs.iter().any(|&lang| !S::code_block_actions(p, lang, "").is_empty()))
    { return None; }

    let copied = crate::copied::current(s);
    let settled = &src[..info.split];
    let tail = &src[info.split..];
    let overflow_frame = bool_code_ov.then(|| crate::genui::column_frame_key(s)).flatten();
    let table_doc_key = stream_key.map(|k| k.source_id).unwrap_or_else(|| {
        let mut h = DefaultHasher::new();
        (Rc::as_ptr(&s.media_store().markdown).addr(), row_key).hash(&mut h);
        h.finish()
    });
    let prefix_key = format!("{row_key}-md-prefix");
    let prefix_ver = {
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(), crate::scroller::device_scale().to_bits(),
            (crate::style::hover_none(), animate),
            (row_max_w.to_bits(), row_pl.to_bits(), bool_code_ov, crate::style::content_w().to_bits(), overflow_frame.as_deref()),
            (prompt, message, session, row_key, tips, S::reply_link_help_version()),
        ).hash(&mut h);
        match stream_key {
            Some(k) if k.len == src.len() => (1u8, k.source_id, k.epoch, info.split).hash(&mut h),
            _ => (0u8, settled).hash(&mut h),
        }
        if info.settled_fences > 0 {
            (crate::copied::stamp(s), s.wrap_code_blocks(), super::group_hash::code_wrap_stamp(s.code_wrap_overrides(), row_key),
                crate::genui::width(s).to_bits(), crate::genui::diagram_width(s).to_bits(), crate::diagram::shown_id(), s.diagrams().hidden_in(settled),
                (rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation())).hash(&mut h);
        }
        if info.settled_hints.has_img || info.settled_hints.has_link {
            let m = s.media_store();
            (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str()), s.session_directory(session)).hash(&mut h);
        }
        h.finish()
    };

    let prefix_el = rune::memo(prefix_key.as_str(), prefix_ver, || {
        let wrap = CodeWrap::of(s, row_key).with_overflow_frame(overflow_frame.clone());
        crate::style::markdown_styled_wrap_split::<S, (&[std::ops::Range<usize>], rune_kit::Highlight)>(
            p, settled, 0.0, false, animate, style.clone(), Vec::new(), copied.clone(), msg_rc.cloned(),
            make_media, tips, prompt, None, wrap, Some(info.settled_hints), None,
            SplitMarkdownOpts { table_key: Some(TableCacheKey::new(table_doc_key, StreamRole::Prefix)), code_index_offset: 0 },
        ).key(prefix_key.clone())
    });

    // Derive a tail-scoped verified `StreamSourceKey` sharing `source_id` so `VerifiedCache`
    // reuses a single slot per streaming row and resets cleanly via `EpochMismatch` when `split` advances.
    let tail_stream_key = stream_key.filter(|k| k.len == src.len()).map(|k| {
        let mixed_epoch = k.epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (info.split as u64);
        StreamSourceKey::new(k.source_id, mixed_epoch, tail.len())
    });
    let tail_wrap = CodeWrap::of(s, row_key).with_overflow_frame(overflow_frame);
    let tail_el = crate::style::markdown_styled_wrap_split::<S, (&[std::ops::Range<usize>], rune_kit::Highlight)>(
        p, tail, fade, true, animate, style.clone(), Vec::new(), copied, msg_rc.cloned(), make_media, tips,
        info.tail_dir.or(prompt), None, tail_wrap, Some(info.tail_hints), tail_stream_key,
        SplitMarkdownOpts { table_key: Some(TableCacheKey::new(table_doc_key, StreamRole::Tail)), code_index_offset: info.settled_source_fences },
    ).key("md-tail");
    let tail_el = if info.seam_mt > 0.0 { tail_el.mt(info.seam_mt) } else { tail_el };
    Some(col().w_full().child(prefix_el).child(tail_el))
}
