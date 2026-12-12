//! Settled-prefix Markdown memoization for streaming `TurnText` rows.
//!
//! While an assistant reply streams (`tick.stream` or `line_reveal` pacing), splitting `src` at the
//! last safe top-level CommonMark blank-line boundary lets the entire settled prefix live inside a
//! single `rune::memo("{row_key}-md-prefix", ...)` boundary. Subsequent streaming deltas skip
//! re-parsing, rebuilding, flattening, and applying all earlier blocks and only render the active
//! trailing block. Any construct that can cross blank lines, alter block indices, propagate nested
//! margins, or interact globally (fences in both halves, nested/indented/quoted fences, indented
//! code blocks, link reference definitions, display math, CommonMark §4.6 HTML blocks, active Find
//! hits, multi-block images, plugin code-block actions, or RTL prose mixed with code fences) falls
//! back cleanly to single-pass rendering.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{El, col};
use rune_kit::markdown::StreamSourceKey;

use super::row_height::{FLAG_MATH, TextScan};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{CodeWrap, MarkdownHints};

/// Minimum settled prefix byte length before splitting pays for a dedicated memo boundary.
const MIN_PREFIX_BYTES: usize = 64;

/// Explicit CommonMark / GFM line-scanner state machine.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Normal,
    Unsupported,
    InFence { ch: u8, len: usize, lang: Option<(usize, usize)> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Para,
    Heading(u8),
    Code,
    List,
    Quote,
    Rule,
    Table,
}

#[derive(Clone, Copy)]
struct SplitCandidate {
    split: usize,
    prev_block: BlockKind,
    next_block: BlockKind,
    settled_hints: MarkdownHints,
    settled_fences: usize,
    settled_langs_len: usize,
    tail_dir: Option<rune::Direction>,
    settled_has_rtl: bool,
}

pub(super) struct StreamSplit<'a> {
    pub(super) split: usize,
    pub(super) seam_mt: f32,
    pub(super) settled_fences: usize,
    pub(super) settled_fence_langs: Vec<Option<&'a str>>,
    pub(super) settled_hints: MarkdownHints,
    pub(super) tail_hints: MarkdownHints,
    pub(super) tail_dir: Option<rune::Direction>,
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
    }
}

/// Exact collapsed vertical margin at a top-level block seam, matching
/// `rune-kit-core/src/markdown/render/blocks/stack.rs:211-217`.
#[inline]
fn seam_margin(prev: BlockKind, next: BlockKind, tbl: [f32; 2]) -> f32 {
    let (_, prev_mb) = block_margins(prev, tbl);
    let (next_mt, _) = block_margins(next, tbl);
    match next {
        BlockKind::Heading(_) | BlockKind::Rule => next_mt.max(prev_mb),
        _ if matches!(prev, BlockKind::Heading(_)) => prev_mb,
        _ => next_mt.max(prev_mb),
    }
}

fn leading_indent(line: &str) -> (usize, &str) {
    let bytes = line.as_bytes();
    let mut cols = 0usize;
    let mut i = 0usize;
    while i < bytes.len() && cols < 4 {
        match bytes[i] {
            b' ' => {
                cols += 1;
                i += 1;
            }
            b'\t' => {
                cols = 4;
                i += 1;
            }
            _ => break,
        }
    }
    (cols, &line[i..])
}

fn fence_open(rest: &str) -> Option<(u8, usize, Option<&str>)> {
    let b = rest.as_bytes();
    let ch = *b.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = b.iter().take_while(|&&c| c == ch).count();
    if len < 3 {
        return None;
    }
    if ch == b'`' && b[len..].contains(&b'`') {
        return None;
    }
    let lang = rest[len..].trim_matches([' ', '\t']).split([' ', '\t']).next().filter(|s| !s.is_empty());
    Some((ch, len, lang))
}

fn fence_close(rest: &str, ch: u8, len: usize) -> bool {
    let b = rest.as_bytes();
    let run = b.iter().take_while(|&&c| c == ch).count();
    run >= len && b[run..].iter().all(|&c| c == b' ' || c == b'\t')
}

fn atx_heading_level(rest: &str) -> Option<u8> {
    let b = rest.as_bytes();
    let hashes = b.iter().take_while(|&&c| c == b'#').count();
    if (1..=6).contains(&hashes) && b.get(hashes).is_none_or(|&c| c == b' ' || c == b'\t') {
        Some(hashes.min(4) as u8)
    } else {
        None
    }
}

fn setext_level(rest: &str) -> Option<u8> {
    let trimmed = rest.trim_end_matches([' ', '\t']);
    let b = trimmed.as_bytes();
    let ch = *b.first()?;
    if (ch == b'=' || ch == b'-') && b.iter().all(|&c| c == ch) {
        Some(if ch == b'=' { 1 } else { 2 })
    } else {
        None
    }
}

fn is_thematic_break(rest: &str) -> bool {
    let b = rest.as_bytes();
    let mut marker = 0u8;
    let mut count = 0usize;
    for &c in b {
        match c {
            b' ' | b'\t' => {}
            b'-' | b'*' | b'_' => {
                if marker == 0 {
                    marker = c;
                } else if c != marker {
                    return false;
                }
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

/// CommonMark §5.2 list marker (including bare empty list items like `1.` or `-` at EOL).
fn list_marker_rest(rest: &str) -> Option<&str> {
    let b = rest.as_bytes();
    if let Some(&first) = b.first()
        && matches!(first, b'-' | b'*' | b'+')
        && b.get(1).is_none_or(|&c| c == b' ' || c == b'\t')
    {
        return Some(rest[1..].trim_start_matches([' ', '\t']));
    }
    let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if (1..=9).contains(&digits)
        && b.get(digits).is_some_and(|&c| c == b'.' || c == b')')
        && b.get(digits + 1).is_none_or(|&c| c == b' ' || c == b'\t')
    {
        return Some(rest[digits + 1..].trim_start_matches([' ', '\t']));
    }
    None
}

fn strip_blockquote_prefix(mut rest: &str) -> &str {
    loop {
        let (_, next) = leading_indent(rest);
        let Some(after) = next.strip_prefix('>') else {
            return next;
        };
        rest = after.strip_prefix(' ').or_else(|| after.strip_prefix('\t')).unwrap_or(after);
    }
}

fn is_table_delimiter(rest: &str) -> bool {
    let t = rest.trim_matches([' ', '\t']);
    if t.is_empty() || !t.contains('-') || !t.contains('|') {
        return false;
    }
    t.bytes().all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

/// CommonMark §4.6 HTML block openers (including `<!--`, `<?`, `<!DOCTYPE`, `<![CDATA[`, and
/// container/raw tags that may span blank lines).
fn starts_with_html_block(rest: &str) -> bool {
    if !rest.starts_with('<') {
        return false;
    }
    if rest.starts_with("<!") || rest.starts_with("<?") {
        return true;
    }
    let b = rest.as_bytes();
    const TAGS: &[&[u8]] = &[
        b"<pre",
        b"<script",
        b"<style",
        b"<textarea",
        b"<div",
        b"<table",
        b"<details",
    ];
    TAGS.iter().any(|tag| {
        b.len() >= tag.len()
            && b[..tag.len()].eq_ignore_ascii_case(tag)
            && b.get(tag.len()).is_none_or(|&c| matches!(c, b' ' | b'\t' | b'>' | b'/'))
    })
}

fn scan_hints(s: &str) -> MarkdownHints {
    let b = s.as_bytes();
    let has_pipe = b.contains(&b'|');
    let has_img = s.contains("![");
    let has_link = has_img || b.contains(&b'[') || s.contains("://") || s.contains("www.");
    let has_ses_raw = s.contains("session-raw:");
    let has_fence = s.contains("```") || s.contains("~~~");
    MarkdownHints { has_pipe, has_img, has_link, has_ses_raw, has_fence }
}

/// First strong directional character on a prose line (matching Unicode UAX #9 P2/P3) plus whether
/// the line contains any RTL strong character.
fn line_dir_and_rtl(s: &str) -> (Option<rune::Direction>, bool) {
    if s.is_ascii() {
        let dir = s.bytes().any(|b| b.is_ascii_alphabetic()).then_some(rune::Direction::Ltr);
        return (dir, false);
    }
    let (mut first, mut has_rtl) = (None, false);
    for ch in s.chars() {
        let cp = ch as u32;
        if (0x0590..=0x08FF).contains(&cp) || (0xFB1D..=0xFEFC).contains(&cp) {
            has_rtl = true;
            if first.is_none() {
                first = Some(rune::Direction::Rtl);
            }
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
    block_start: usize,
    fences_closed: usize,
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

    pub(super) fn find<'a>(&mut self, src: &'a str, scan_missing: bool) -> Option<StreamSplit<'a>> {
        if src.len() < MIN_PREFIX_BYTES + 2 || self.state == ScanState::Unsupported {
            return None;
        }
        super::record_reply_scan(self.pos, src.len());
        let mut lines = src[self.pos..].split_inclusive('\n').peekable();
        let mut scratch = None;
        while let Some(raw) = lines.next() {
            let next = lines.peek().copied();
            // More than eight distinct code languages? Finish this frame normally,
            // but stop growing the retained checkpoint.
            if scratch.is_none() && (self.langs.len() >= 8
                || !raw.ends_with('\n')
                || (self.saw_blank && next.is_none_or(|s| !s.ends_with('\n'))))
            {
                scratch = Some(self.clone());
            }
            let scan = scratch.as_mut().unwrap_or(self);
            let line = clean(raw);
            let start = scan.pos;
            if scan.step(src, line, next.map(clean), scan_missing).is_none() {
                scan.state = ScanState::Unsupported;
                return None;
            }
            if scan.candidate.is_some_and(|c| c.split == start) {
                scan.tail = MarkdownHints::default();
            }
            let hints = scan_hints(line);
            merge(&mut scan.all, hints);
            merge(&mut scan.tail, hints);
            scan.pos += raw.len();
            if !line.trim().is_empty() {
                scan.last_ink = scan.pos;
            }
        }
        let scan = scratch.as_ref().unwrap_or(self);
        let cand = scan.candidate?;
        if scan.last_ink <= cand.split || (cand.settled_has_rtl && cand.settled_fences > 0) {
            return None;
        }
        Some(StreamSplit {
            split: cand.split,
            seam_mt: seam_margin(cand.prev_block, cand.next_block, table_margin()),
            settled_fences: cand.settled_fences,
            settled_fence_langs: scan.langs[..cand.settled_langs_len].iter()
                .map(|lang| lang.map(|(a, b)| &src[a..b])).collect(),
            settled_hints: cand.settled_hints,
            tail_hints: scan.tail,
            tail_dir: cand.tail_dir,
        })
    }

    fn seam(&mut self, next_block: BlockKind) {
        if self.pos >= MIN_PREFIX_BYTES && let Some(prev_block) = self.prev_block {
            self.candidate = Some(SplitCandidate {
                split: self.pos,
                prev_block,
                next_block,
                settled_fences: self.fences_closed,
                settled_langs_len: self.langs.len(),
                settled_hints: self.all,
                tail_dir: self.last_prose_dir,
                settled_has_rtl: self.seen_rtl,
            });
        }
    }

    fn step(&mut self, src: &str, line: &str, next: Option<&str>, scan_missing: bool) -> Option<()> {
        let line_start = self.pos;
        let (indent, rest) = leading_indent(line);
        let is_blank = rest.is_empty();

        match self.state {
            ScanState::InFence { ch, len, lang } => {
                if indent <= 3 && fence_close(rest, ch, len) {
                    self.state = ScanState::Normal;
                    self.fences_closed += 1;
                    let name = |range: Option<(usize, usize)>| range.map(|(a, b)| &src[a..b]);
                    if !self.langs.iter().any(|&saved| name(saved) == name(lang)) {
                        self.langs.push(lang);
                    }
                    self.prev_block = Some(BlockKind::Code);
                }
                return Some(());
            }
            ScanState::Unsupported => return None,
            ScanState::Normal => {}
        }

        if is_blank {
            self.saw_blank = true;
            return Some(());
        }

        // CommonMark §4.7 link reference definitions anywhere outside fences (top-level, multi-line,
        // or container-nested) can resolve links across the whole document.
        if line.contains("]:") {
            return None;
        }
        // Display math delimiters and CommonMark §4.6 HTML blocks fall back cleanly to single-pass.
        if line.contains("$$")
            || line.contains("\\[")
            || rest.trim_end_matches([' ', '\t']) == "$"
            || (scan_missing && line.contains("\\("))
            || (indent <= 3 && starts_with_html_block(rest))
        {
            return None;
        }

        // Indented code blocks (4+ columns outside nested list items) and indented fences fall back
        // to single-pass so code-block indices and list/code bottom margins stay exact.
        if indent >= 4 {
            if self.prev_block == Some(BlockKind::List) && let Some(after_marker) = list_marker_rest(rest) {
                // Nested list item inside a list: bail if it embeds a fence directly.
                if fence_open(after_marker).is_some() {
                    return None;
                }
                self.saw_blank = false;
                return Some(());
            }
            return None;
        }

        if let Some((ch, len, lang)) = fence_open(rest) {
            // Nested fences inside lists/quotes or indented fences propagate 24 pt code margins
            // and complicate block indices: fall back to single-pass.
            if indent > 0 || (!self.saw_blank && self.prev_block.is_some_and(|k| matches!(k, BlockKind::List | BlockKind::Quote))) {
                return None;
            }
            if self.saw_blank { self.seam(BlockKind::Code); }
            let lang = lang.map(|s| {
                let start = line_start + len + (rest[len..].len() - rest[len..].trim_start_matches([' ', '\t']).len());
                (start, start + s.len())
            });
            self.state = ScanState::InFence { ch, len, lang };
            self.saw_blank = false;
            self.prev_block = Some(BlockKind::Code);
            self.block_start = line_start;
            return Some(());
        }

        let is_rule = is_thematic_break(rest);
        let is_quote = rest.starts_with('>');
        let list_after = (!is_rule).then(|| list_marker_rest(rest)).flatten();
        let is_list = list_after.is_some();
        let atx = atx_heading_level(rest);

        // Bail out on quoted or list-prefixed fenced/indented code blocks so nested 24 pt code
        // margins and code-block indices never drift.
        if is_quote {
            let inner = strip_blockquote_prefix(rest);
            let (inner_indent, inner_rest) = leading_indent(inner);
            if inner_indent >= 4 || fence_open(inner_rest).is_some() {
                return None;
            }
        }
        if let Some(after_marker) = list_after
            && fence_open(after_marker).is_some()
        {
            return None;
        }

        let next_rest = next.map(|l| leading_indent(l).1);

        if self.saw_blank {
            let cur_kind = if let Some(lvl) = atx {
                BlockKind::Heading(lvl)
            } else if is_rule {
                BlockKind::Rule
            } else if is_quote {
                BlockKind::Quote
            } else if is_list {
                BlockKind::List
            } else if next_rest.is_some_and(is_table_delimiter) {
                BlockKind::Table
            } else if let Some(lvl) = next_rest.and_then(setext_level) {
                BlockKind::Heading(lvl)
            } else {
                BlockKind::Para
            };
            let safe_start = indent == 0
                && !is_list
                && !is_quote
                && !rest.starts_with("![")
                && line_start >= MIN_PREFIX_BYTES;
            if safe_start { self.seam(cur_kind); }
            self.saw_blank = false;
            if !(indent > 0 && self.prev_block == Some(BlockKind::List)) {
                self.prev_block = Some(cur_kind);
                self.block_start = line_start;
            }
        } else if let Some(lvl) = atx {
            self.prev_block = Some(BlockKind::Heading(lvl));
            self.block_start = line_start;
        } else if self.prev_block == Some(BlockKind::Para) && let Some(lvl) = setext_level(rest) {
            self.prev_block = Some(BlockKind::Heading(lvl));
            if let Some(cand) = self.candidate.as_mut()
                && cand.split == self.block_start
            {
                cand.next_block = BlockKind::Heading(lvl);
            }
        } else if self.prev_block == Some(BlockKind::Para) && is_table_delimiter(rest) {
            self.prev_block = Some(BlockKind::Table);
            if let Some(cand) = self.candidate.as_mut()
                && cand.split == self.block_start
            {
                cand.next_block = BlockKind::Table;
            }
        } else if is_rule {
            self.prev_block = Some(BlockKind::Rule);
            self.block_start = line_start;
        } else if is_quote {
            if self.prev_block != Some(BlockKind::Quote) {
                self.block_start = line_start;
            }
            self.prev_block = Some(BlockKind::Quote);
        } else if is_list {
            if self.prev_block != Some(BlockKind::List) {
                self.block_start = line_start;
            }
            self.prev_block = Some(BlockKind::List);
        } else {
            match self.prev_block {
                Some(BlockKind::Table) if rest.contains('|') => {}
                Some(BlockKind::Para | BlockKind::List | BlockKind::Quote) => {}
                _ => {
                    self.prev_block = Some(BlockKind::Para);
                    self.block_start = line_start;
                }
            }
        }

        if !is_rule {
            let (dir, rtl) = line_dir_and_rtl(rest);
            if dir.is_some() {
                self.last_prose_dir = dir;
            }
            self.seen_rtl |= rtl;
        }
        Some(())
    }
}

/// Attempts to render a streaming Markdown reply as a memoized settled prefix plus an active
/// trailing block. Returns `None` whenever single-pass rendering is required for exact parity.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_render_split<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    row_key: &str,
    src: &str,
    fade: f32,
    message: Option<&str>,
    prompt: Option<rune::Direction>,
    scan: Option<TextScan>,
    tips: &[(String, String)],
    stream_key: Option<StreamSourceKey>,
    style: &rune_kit::MarkdownStyle,
    bool_code_ov: bool,
    row_max_w: f32,
    row_pl: f32,
    msg_rc: Option<&Rc<str>>,
    make_media: &impl Fn() -> Option<crate::images::markdown::MdMedia>,
) -> Option<El> {
    if scan.is_some_and(|sc| sc.has(FLAG_MATH)) || S::rewrite_markdown(src).is_some() {
        return None;
    }
    let epoch = stream_key.filter(|k| k.len == src.len() && scan.is_some()).map(|k| k.epoch);
    let info = super::row_height::with_reply(epoch, src.len(), |reply| {
        if reply.single_line(src.len()) { return None; }
        reply.split.find(src, scan.is_none())
    })?;
    if (info.settled_hints.has_img && info.tail_hints.has_img) || (info.settled_fences > 0 && info.tail_hints.has_fence) {
        return None;
    }
    if info.settled_fences > 0
        && (!S::code_block_actions(p, None, "").is_empty()
            || info.settled_fence_langs.iter().any(|&lang| !S::code_block_actions(p, lang, "").is_empty()))
    {
        return None;
    }

    let copied = crate::copied::current(s);
    let settled = &src[..info.split];
    let tail = &src[info.split..];
    let overflow_frame = bool_code_ov.then(|| crate::genui::column_frame_key(s)).flatten();
    let prefix_key = format!("{row_key}-md-prefix");
    let prefix_ver = {
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            crate::scroller::device_scale().to_bits(),
            crate::style::hover_none(),
            (
                row_max_w.to_bits(),
                row_pl.to_bits(),
                bool_code_ov,
                crate::style::content_w().to_bits(),
                overflow_frame.as_deref(),
            ),
            (prompt, message, session, row_key, tips, S::reply_link_help_version()),
        )
            .hash(&mut h);
        match stream_key {
            Some(k) if k.len == src.len() => (1u8, k.source_id, k.epoch, info.split).hash(&mut h),
            _ => (0u8, settled).hash(&mut h),
        }
        if info.settled_fences > 0 {
            (
                crate::copied::stamp(s),
                s.wrap_code_blocks(),
                super::group_hash::code_wrap_stamp(s.code_wrap_overrides(), row_key),
                crate::genui::width(s).to_bits(),
                crate::genui::diagram_width(s).to_bits(),
                crate::diagram::shown_id(),
                s.diagrams().hidden_in(settled),
                (rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()),
            )
                .hash(&mut h);
        }
        if info.settled_hints.has_img || info.settled_hints.has_link {
            let m = s.media_store();
            (
                m.markdown.version(),
                m.viewing.as_ref().map(|v| v.id.as_str()),
                s.session_directory(session),
            )
                .hash(&mut h);
        }
        h.finish()
    };

    let prefix_el = rune::memo(prefix_key.as_str(), prefix_ver, || {
        let wrap = CodeWrap::of(s, row_key).with_overflow_frame(overflow_frame.clone());
        crate::style::markdown_styled_wrap_scanned::<S, (&[std::ops::Range<usize>], rune_kit::Highlight)>(
            p,
            settled,
            0.0,
            false,
            style.clone(),
            Vec::new(),
            copied.clone(),
            msg_rc.cloned(),
            make_media,
            tips,
            prompt,
            None,
            wrap,
            Some(info.settled_hints),
            None,
        )
        .key(prefix_key.clone())
    });

    // Derive a tail-scoped verified `StreamSourceKey` sharing `source_id` so `VerifiedCache`
    // reuses a single slot per streaming row and resets cleanly via `EpochMismatch` when `split` advances.
    let tail_stream_key = stream_key.filter(|k| k.len == src.len()).map(|k| {
        let mixed_epoch = k.epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (info.split as u64);
        StreamSourceKey::new(k.source_id, mixed_epoch, tail.len())
    });
    let tail_wrap = CodeWrap::of(s, row_key).with_overflow_frame(overflow_frame);
    let tail_el = crate::style::markdown_styled_wrap_scanned::<S, (&[std::ops::Range<usize>], rune_kit::Highlight)>(
        p,
        tail,
        fade,
        true,
        style.clone(),
        Vec::new(),
        copied,
        msg_rc.cloned(),
        make_media,
        tips,
        info.tail_dir.or(prompt),
        None,
        tail_wrap,
        Some(info.tail_hints),
        tail_stream_key,
    )
    .key("md-tail");
    let tail_el = if info.seam_mt > 0.0 { tail_el.mt(info.seam_mt) } else { tail_el };
    Some(col().w_full().child(prefix_el).child(tail_el))
}