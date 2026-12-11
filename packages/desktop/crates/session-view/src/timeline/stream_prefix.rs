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
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Normal,
    InFence { ch: u8, len: usize },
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
    seam_mt: f32,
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
    pub(super) settled_has_img: bool,
    pub(super) settled_has_link: bool,
    pub(super) tail_has_fence: bool,
    pub(super) tail_has_img: bool,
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

/// Scans `src` in one linear pass and returns the last safe top-level split boundary before the
/// trailing block, or `None` when single-pass rendering should be used.
pub(super) fn find_stream_split(src: &str, scan_missing: bool) -> Option<StreamSplit<'_>> {
    if src.len() < MIN_PREFIX_BYTES + 2 {
        return None;
    }
    let tbl = table_margin();
    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut pos = 0usize;
    for raw in src.split_inclusive('\n') {
        let stripped = raw.strip_suffix('\n').unwrap_or(raw);
        let clean = stripped.strip_suffix('\r').unwrap_or(stripped);
        lines.push((pos, clean));
        pos += raw.len();
    }
    if lines.len() < 3 {
        return None;
    }

    let mut state = ScanState::Normal;
    let mut saw_blank = false;
    let mut prev_block: Option<BlockKind> = None;
    let mut block_start = 0usize;
    let mut fences_closed = 0usize;
    let mut open_fence_lang: Option<&str> = None;
    let mut closed_fence_langs: Vec<Option<&str>> = Vec::new();
    let mut last_prose_dir: Option<rune::Direction> = None;
    let mut seen_rtl = false;
    let mut candidate: Option<SplitCandidate> = None;

    for (idx, &(line_start, line)) in lines.iter().enumerate() {
        let (indent, rest) = leading_indent(line);
        let is_blank = rest.is_empty();

        match state {
            ScanState::InFence { ch, len } => {
                if indent <= 3 && fence_close(rest, ch, len) {
                    state = ScanState::Normal;
                    fences_closed += 1;
                    let lang = open_fence_lang.take();
                    if !closed_fence_langs.contains(&lang) {
                        closed_fence_langs.push(lang);
                    }
                    prev_block = Some(BlockKind::Code);
                }
                continue;
            }
            ScanState::Normal => {}
        }

        if is_blank {
            saw_blank = true;
            continue;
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
            if prev_block == Some(BlockKind::List) && let Some(after_marker) = list_marker_rest(rest) {
                // Nested list item inside a list: bail if it embeds a fence directly.
                if fence_open(after_marker).is_some() {
                    return None;
                }
                saw_blank = false;
                continue;
            }
            return None;
        }

        if let Some((ch, len, lang)) = fence_open(rest) {
            // Nested fences inside lists/quotes or indented fences propagate 24 pt code margins
            // and complicate block indices: fall back to single-pass.
            if indent > 0 || (!saw_blank && prev_block.is_some_and(|k| matches!(k, BlockKind::List | BlockKind::Quote))) {
                return None;
            }
            if saw_blank && line_start >= MIN_PREFIX_BYTES && let Some(prev) = prev_block {
                candidate = Some(SplitCandidate {
                    split: line_start,
                    prev_block: prev,
                    seam_mt: seam_margin(prev, BlockKind::Code, tbl),
                    settled_fences: fences_closed,
                    settled_langs_len: closed_fence_langs.len(),
                    tail_dir: last_prose_dir,
                    settled_has_rtl: seen_rtl,
                });
            }
            state = ScanState::InFence { ch, len };
            open_fence_lang = lang;
            saw_blank = false;
            prev_block = Some(BlockKind::Code);
            block_start = line_start;
            continue;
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

        let next_rest = lines.get(idx + 1).map(|(_, l)| leading_indent(l).1);

        if saw_blank {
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
            if safe_start && let Some(prev) = prev_block {
                candidate = Some(SplitCandidate {
                    split: line_start,
                    prev_block: prev,
                    seam_mt: seam_margin(prev, cur_kind, tbl),
                    settled_fences: fences_closed,
                    settled_langs_len: closed_fence_langs.len(),
                    tail_dir: last_prose_dir,
                    settled_has_rtl: seen_rtl,
                });
            }
            saw_blank = false;
            if !(indent > 0 && prev_block == Some(BlockKind::List)) {
                prev_block = Some(cur_kind);
                block_start = line_start;
            }
        } else if let Some(lvl) = atx {
            prev_block = Some(BlockKind::Heading(lvl));
            block_start = line_start;
        } else if prev_block == Some(BlockKind::Para) && let Some(lvl) = setext_level(rest) {
            prev_block = Some(BlockKind::Heading(lvl));
            if let Some(cand) = candidate.as_mut()
                && cand.split == block_start
            {
                cand.seam_mt = seam_margin(cand.prev_block, BlockKind::Heading(lvl), tbl);
            }
        } else if prev_block == Some(BlockKind::Para) && is_table_delimiter(rest) {
            prev_block = Some(BlockKind::Table);
            if let Some(cand) = candidate.as_mut()
                && cand.split == block_start
            {
                cand.seam_mt = seam_margin(cand.prev_block, BlockKind::Table, tbl);
            }
        } else if is_rule {
            prev_block = Some(BlockKind::Rule);
            block_start = line_start;
        } else if is_quote {
            if prev_block != Some(BlockKind::Quote) {
                block_start = line_start;
            }
            prev_block = Some(BlockKind::Quote);
        } else if is_list {
            if prev_block != Some(BlockKind::List) {
                block_start = line_start;
            }
            prev_block = Some(BlockKind::List);
        } else {
            match prev_block {
                Some(BlockKind::Table) if rest.contains('|') => {}
                Some(BlockKind::Para | BlockKind::List | BlockKind::Quote) => {}
                _ => {
                    prev_block = Some(BlockKind::Para);
                    block_start = line_start;
                }
            }
        }

        if !is_rule {
            let (dir, rtl) = line_dir_and_rtl(rest);
            if dir.is_some() {
                last_prose_dir = dir;
            }
            seen_rtl |= rtl;
        }
    }

    let cand = candidate?;
    if cand.split == 0 || cand.split >= src.len() {
        return None;
    }
    if cand.settled_has_rtl && cand.settled_fences > 0 {
        return None;
    }
    let settled = &src[..cand.split];
    let tail = &src[cand.split..];
    if tail.trim().is_empty() {
        return None;
    }
    let settled_hints = scan_hints(settled);
    let tail_hints = scan_hints(tail);
    closed_fence_langs.truncate(cand.settled_langs_len);
    Some(StreamSplit {
        split: cand.split,
        seam_mt: cand.seam_mt,
        settled_fences: cand.settled_fences,
        settled_fence_langs: closed_fence_langs,
        settled_has_img: settled_hints.has_img,
        settled_has_link: settled_hints.has_link,
        tail_has_fence: tail_hints.has_fence,
        tail_has_img: tail_hints.has_img,
        tail_hints,
        tail_dir: cand.tail_dir,
    })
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
    let info = find_stream_split(src, scan.is_none())?;
    if (info.settled_has_img && info.tail_has_img) || (info.settled_fences > 0 && info.tail_has_fence) {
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
        if info.settled_has_img || info.settled_has_link {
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
        let settled_hints = scan_hints(settled);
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
            Some(settled_hints),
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