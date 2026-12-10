//! Markdown rendering, detection, visual line counting, and row memo stamps for user bubbles.
//!
//! Gated behind the `User message Markdown` (`⌘⇧K` › Timeline, default `On`) knob. Plain human
//! messages with no Markdown syntax (`has_markdown == false`, including multi-paragraph prose,
//! bare URLs, `@` mentions, and `<angle>` text) stay on the plain `text(...)` path so they render
//! pixel-identical to plain mode.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::mention;
use rune::{Color, El, TextStyle};
use rune_kit::markdown::{Block, Dialect, parse_cached_with};
use rune_kit::{Highlight, Markdown};

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{
    CODE, CodeWrap, MarkdownLinkOpts, USER_MD, bubble_font, bubble_headings, configure_markdown,
    user_markdown_style,
};
use crate::user_parts::{recorded_mentions, session_link, short_session_id};

/// Parse dialect used to render and index Markdown user bubbles: single newlines become line
/// breaks (matching Shift+Return in the composer) and raw `<tag>` text stays literal.
pub const DIALECT: Dialect = Dialect::new().hard_breaks(true).html_as_text(true);

/// Detection dialect: identical to [`DIALECT`] with bare-URL autolinking off so plain prompts
/// containing a bare `https://…` link keep using the plain-text bubble renderer.
const CHECK_DIALECT: Dialect = Dialect::new().autolink(false).hard_breaks(true).html_as_text(true);

/// Fast byte pre-scan returning `false` when `src` has no Markdown syntax bytes, ordered-list
/// markers (`<digit>.` / `<digit>)`), or 4-space/tab line indents.
fn may_have_markdown(src: &str) -> bool {
    let mut line_start = true;
    let mut spaces = 0u8;
    let mut prev_digit = false;
    for &b in src.as_bytes() {
        if matches!(
            b,
            b'#' | b'*' | b'_' | b'`' | b'~' | b'[' | b'<' | b'>' | b'-' | b'+' | b'|' | b'$' | b'\\' | b'=' | b'\t'
        ) {
            return true;
        }
        if prev_digit && (b == b'.' || b == b')') {
            return true;
        }
        if b == b'\n' {
            line_start = true;
            spaces = 0;
            prev_digit = false;
            continue;
        }
        if line_start {
            if b == b' ' {
                spaces += 1;
                if spaces >= 4 {
                    return true;
                }
            } else {
                line_start = false;
            }
        }
        prev_digit = b.is_ascii_digit();
    }
    false
}

/// Whether `src` contains a fenced code block (```` ``` ```` / `~~~`) or a 4-column indented line
/// that can parse as an indented code block.
fn has_indented_code_line(src: &str) -> bool {
    src.split('\n').any(|line| {
        let mut cols = 0usize;
        for &b in line.as_bytes() {
            match b {
                b' ' => cols += 1,
                b'\t' => cols += 4 - (cols % 4),
                b'\r' => return false,
                _ => return cols >= 4,
            }
            if cols >= 4 {
                return !line.trim().is_empty();
            }
        }
        false
    })
}

/// Whether `src` contains a fenced code block or a 4-column indented line.
pub(crate) fn has_code_block(src: &str) -> bool {
    src.contains("```") || src.contains("~~~") || has_indented_code_line(src)
}

/// Whether `src` contains Markdown block or inline syntax beyond plain paragraphs and bare URLs.
pub fn has_markdown(src: &str) -> bool {
    if src.trim().is_empty() || !may_have_markdown(src) {
        return false;
    }
    // Reuse `DIALECT` directly when no bare URL (or character reference that could decode to one)
    // can trigger GFM autolinking, avoiding duplicate entries in `rune-kit`'s 8 MiB parse cache.
    let dialect = if src.contains("://") || src.contains("www.") || src.contains('&') {
        CHECK_DIALECT
    } else {
        DIALECT
    };
    let blocks = parse_cached_with(src, dialect);
    blocks.iter().any(|b| match b {
        Block::Para(inl) => !inl.spans.is_empty() || !inl.links.is_empty(),
        _ => true,
    })
}

/// Whether `User message Markdown` (`⌘⇧K` › Timeline) is enabled on this UI thread.
#[inline]
pub fn enabled() -> bool {
    opencode_ui::readability::user_markdown()
}

/// Whether `src` should render through [`view`] on this frame.
#[inline]
pub fn active_on(src: &str) -> bool {
    enabled() && has_markdown(src)
}

fn inline_height_capped(text: &str, font: TextStyle, width: f32, limit: f32) -> f32 {
    let lh = font.line_px().max(1.0);
    if text.is_empty() {
        return lh.min(limit);
    }
    let avail = width.max(1.0);
    if limit.is_finite() && avail.is_finite() {
        let max_lines = ((limit / lh).ceil() as usize).max(1);
        let max_ascii = ((avail / 2.5).ceil() as usize).saturating_mul(max_lines);
        let (mut hard, mut visible, mut ascii) = (1usize, 0usize, true);
        for &b in text.as_bytes() {
            if b == b'\n' {
                hard += 1;
                if hard >= max_lines {
                    return limit;
                }
            } else if ascii {
                if b >= 0x80 {
                    ascii = false;
                } else if b > 0x20 && b != 0x7f {
                    visible += 1;
                    if visible > max_ascii {
                        return limit;
                    }
                }
            }
        }
    }
    let hard = text.split('\n').count() as f32 * lh;
    if hard >= limit {
        return limit;
    }
    let (_, h) = rune::text::measure_with(
        text,
        &[],
        font,
        Some(avail),
        rune::text::RichLayoutOptions::new().wrap_anywhere(),
    );
    h.max(hard).min(limit)
}

fn code_block_height(code: &str, width: f32, wrap_code: bool, limit: f32) -> f32 {
    let trimmed = code.trim_end_matches('\n');
    let lh = CODE.line_px().max(1.0);
    let pad_y = USER_MD.code_pad.1 * 2.0 + 1.0;
    let max_lines = if limit.is_finite() {
        ((limit - pad_y).max(0.0) / lh).ceil() as usize + 1
    } else {
        usize::MAX
    };
    let cols = if wrap_code {
        let inner_w = (width - USER_MD.code_pad.0 * 2.0 - 1.0).max(1.0);
        (inner_w / (CODE.size * 0.6).max(1.0)).floor().max(1.0) as usize
    } else {
        usize::MAX
    };
    let mut lines = 0usize;
    for raw in trimmed.split('\n') {
        let wrapped = if !wrap_code {
            1
        } else if raw.is_ascii() {
            raw.len().div_ceil(cols).max(1)
        } else if raw.len().div_ceil(4) >= cols.saturating_mul(max_lines.saturating_sub(lines)) {
            return limit;
        } else {
            raw.chars().count().div_ceil(cols).max(1)
        };
        lines = lines.saturating_add(wrapped);
        if lines >= max_lines {
            return limit;
        }
    }
    (lines.max(1) as f32 * lh + pad_y).min(limit)
}

fn block_margins(block: &Block, in_item: bool, is_last: bool) -> (f32, f32) {
    match block {
        Block::Para(_) => (USER_MD.para.0, if in_item && is_last { 0.0 } else { USER_MD.para.1 }),
        Block::Heading(lvl, _) => USER_MD.headings[(*lvl as usize).clamp(1, 4) - 1],
        Block::List { .. } => USER_MD.list_margin,
        Block::Quote(_) | Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) | Block::Table(_) => USER_MD.block_margin,
        Block::Rule => USER_MD.rule,
        Block::Image { .. } => USER_MD.image,
    }
}

fn blocks_height(blocks: &[Block], width: f32, list_depth: usize, in_item: bool, wrap_code: bool, limit: f32) -> f32 {
    let body_font = bubble_font(true);
    let headings = bubble_headings();
    let avail = width.max(1.0);
    let mut total = 0.0f32;
    let mut prev_bot: Option<f32> = None;
    for (idx, block) in blocks.iter().enumerate() {
        if total >= limit {
            return limit;
        }
        let (top_m, bot_m) = block_margins(block, in_item, idx + 1 == blocks.len());
        if let Some(pb) = prev_bot {
            total += pb.max(top_m);
        }
        prev_bot = Some(bot_m);
        if total >= limit {
            return limit;
        }
        let rem = limit - total;
        total += match block {
            Block::Para(inl) => inline_height_capped(&inl.text, body_font, avail, rem),
            Block::Heading(lvl, inl) => {
                let font = headings[(*lvl as usize).clamp(1, 4) - 1];
                inline_height_capped(&inl.text, font, avail, rem)
            }
            Block::Code(code) | Block::Diff(code) => code_block_height(code, avail, wrap_code, rem),
            Block::Mermaid(_) => 180.0,
            Block::List { start, items } => {
                let indent = if list_depth == 0 {
                    USER_MD.list.0
                } else if start.is_some() {
                    USER_MD.list_nested.1
                } else {
                    USER_MD.list_nested.0
                };
                let item_w = (avail - indent).max(1.0);
                let mut list_h = 0.0f32;
                for (k, item) in items.iter().enumerate() {
                    if list_h >= rem {
                        return limit;
                    }
                    if k > 0 {
                        list_h += USER_MD.list.1;
                    }
                    list_h += blocks_height(item, item_w, list_depth + 1, true, wrap_code, (rem - list_h).max(0.0));
                }
                list_h
            }
            Block::Quote(inner) => blocks_height(inner, (avail - 8.5).max(1.0), list_depth, false, wrap_code, rem),
            Block::Table(t) => 41.0 + (t.rows.len() as f32) * 36.0,
            Block::Rule => 1.0,
            Block::Image { .. } => 160.0,
        };
    }
    total.min(limit)
}

/// Estimated rendered height (in points) of Markdown `src` laid out at `width` inside a user
/// bubble, stopping early once `limit` points are reached.
pub fn visual_height_capped(src: &str, width: f32, wrap_code: bool, limit: f32) -> f32 {
    if src.trim().is_empty() || limit <= 0.0 {
        return 0.0;
    }
    let blocks = parse_cached_with(src, DIALECT);
    blocks_height(&blocks, width, 0, false, wrap_code, limit)
}

/// Estimated rendered height (in points) of Markdown `src` laid out at `width` inside a user bubble.
pub fn visual_height(src: &str, width: f32) -> f32 {
    visual_height_capped(src, width, false, f32::INFINITY)
}

/// Visual line count of Markdown `src` at `width` in units of [`bubble_font`]'s line height.
pub fn visual_lines(src: &str, width: f32) -> usize {
    let lh = bubble_font(true).line_px().max(1.0);
    (visual_height(src, width) / lh).round() as usize
}

#[inline]
fn count_byte(b: &[u8], from: usize, to: usize, ch: u8) -> usize {
    b[from..to].iter().take_while(|&&c| c == ch).count()
}

#[inline]
fn skip_ws(b: &[u8], mut i: usize, to: usize) -> usize {
    while i < to && matches!(b[i], b' ' | b'\t' | b'\n' | b'\r') {
        i += 1;
    }
    i
}

/// Finds the end byte of a CommonMark inline backtick code span opening at `start` (`b[start] == b'`'`).
fn scan_code_span(b: &[u8], start: usize, to: usize) -> Option<usize> {
    let n = count_byte(b, start, to, b'`');
    let mut j = start + n;
    while j < to {
        if b[j] == b'`' {
            let m = count_byte(b, j, to, b'`');
            if m == n {
                return Some(j + m);
            }
            j += m;
        } else {
            j += 1;
        }
    }
    None
}

/// Finds the end byte of a CommonMark angle-bracket URI or email autolink opening at `start`.
fn scan_autolink(b: &[u8], start: usize, to: usize) -> Option<usize> {
    let j = start + 1;
    let mut end = j;
    while end < to {
        let c = b[end];
        if c == b'>' {
            break;
        }
        if c <= 0x20 || c == b'<' || c == 0x7f {
            return None;
        }
        end += 1;
    }
    if end >= to || end == j {
        return None;
    }
    let inner = &b[j..end];
    if let Some(colon) = inner.iter().position(|&c| c == b':')
        && (2..=32).contains(&colon)
        && inner[0].is_ascii_alphabetic()
        && inner[1..colon].iter().all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
    {
        return Some(end + 1);
    }
    if let Some(at) = inner.iter().position(|&c| c == b'@')
        && at > 0
        && at + 1 < inner.len()
        && !inner[at + 1..].contains(&b'@')
        && !inner[at + 1..].starts_with(b".")
        && !inner[at + 1..].ends_with(b".")
        && inner[at + 1..].iter().all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    {
        return Some(end + 1);
    }
    None
}

/// Finds the end byte of a CommonMark inline link `[label](dest "title")` opening at `start`,
/// supporting nested brackets, code spans/autolinks in `label`, `<dest>`, balanced parentheses in
/// `dest`, and optional quoted/parenthesized titles.
fn scan_link(b: &[u8], start: usize, to: usize) -> Option<usize> {
    let mut j = start + 1;
    let mut depth = 1usize;
    let mut close_b = None;
    while j < to {
        match b[j] {
            b'\\' if j + 1 < to && b[j + 1].is_ascii_punctuation() => j += 2,
            b'`' => j = scan_code_span(b, j, to).unwrap_or_else(|| j + count_byte(b, j, to, b'`')),
            b'<' => j = scan_autolink(b, j, to).unwrap_or(j + 1),
            b'[' => {
                depth += 1;
                j += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    close_b = Some(j);
                    break;
                }
                j += 1;
            }
            _ => j += 1,
        }
    }
    let close_b = close_b?;
    if b.get(close_b + 1) != Some(&b'(') || close_b + 1 >= to {
        return None;
    }
    let mut k = skip_ws(b, close_b + 2, to);
    if k < to && b[k] == b'<' {
        k += 1;
        while k < to && b[k] != b'>' {
            match b[k] {
                b'\\' if k + 1 < to && b[k + 1].is_ascii_punctuation() => k += 2,
                b'\n' | b'\r' | b'<' => return None,
                _ => k += 1,
            }
        }
        if k >= to {
            return None;
        }
        k += 1;
    } else {
        let mut parens = 0usize;
        while k < to {
            match b[k] {
                b'\\' if k + 1 < to && b[k + 1].is_ascii_punctuation() => k += 2,
                b'(' => {
                    parens += 1;
                    k += 1;
                }
                b')' => {
                    if parens == 0 {
                        return Some(k + 1);
                    }
                    parens -= 1;
                    k += 1;
                }
                c if c <= 0x20 || c == 0x7f => {
                    if parens != 0 {
                        return None;
                    }
                    break;
                }
                _ => k += 1,
            }
        }
    }
    k = skip_ws(b, k, to);
    if k < to && matches!(b[k], b'"' | b'\'' | b'(') {
        let close_q = if b[k] == b'(' { b')' } else { b[k] };
        k += 1;
        while k < to && b[k] != close_q {
            if b[k] == b'\\' && k + 1 < to && b[k + 1].is_ascii_punctuation() {
                k += 2;
            } else if close_q == b')' && b[k] == b'(' {
                return None;
            } else {
                k += 1;
            }
        }
        if k >= to {
            return None;
        }
        k = skip_ws(b, k + 1, to);
    }
    (k < to && b[k] == b')').then_some(k + 1)
}

fn scan_inline_protected(b: &[u8], from: usize, to: usize, out: &mut Vec<Range<usize>>) {
    let mut i = from;
    while i < to {
        match b[i] {
            b'\\' if i + 1 < to && b[i + 1].is_ascii_punctuation() => i += 2,
            b'`' => {
                if let Some(end) = scan_code_span(b, i, to) {
                    out.push(i..end);
                    i = end;
                } else {
                    i += count_byte(b, i, to, b'`');
                }
            }
            b'<' => {
                if let Some(end) = scan_autolink(b, i, to) {
                    out.push(i..end);
                    i = end;
                } else {
                    i += 1;
                }
            }
            b'[' => {
                if let Some(end) = scan_link(b, i, to) {
                    out.push(i..end);
                    i = end;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
}

/// Byte spans in `src` occupied by fenced code blocks, inline backtick code spans (including
/// exact-length delimiters across single newlines within a paragraph), `[label](dest)` links,
/// and `<scheme:…>` / `<user@host>` angle-bracket autolinks.
fn protected_spans(src: &str) -> Vec<Range<usize>> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut fence: Option<(u8, usize, usize)> = None;
    let mut para_start: Option<usize> = None;
    let mut line_start = 0usize;
    for line in src.split_inclusive('\n') {
        let at = line_start;
        line_start += line.len();
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let bytes = trimmed.as_bytes();
        let run = |ch: u8| bytes.iter().take_while(|&&c| c == ch).count();
        if let Some((ch, n, start)) = fence {
            let m = run(ch);
            if indent < 4 && m >= n && trimmed[m..].trim().is_empty() {
                out.push(start..line_start);
                fence = None;
            }
            continue;
        }
        let ticks = run(b'`');
        let tildes = run(b'~');
        if indent < 4 && ((ticks >= 3 && !trimmed[ticks..].contains('`')) || tildes >= 3) {
            if let Some(ps) = para_start.take() {
                scan_inline_protected(b, ps, at, &mut out);
            }
            let (ch, n) = if ticks >= 3 { (b'`', ticks) } else { (b'~', tildes) };
            fence = Some((ch, n, at));
            continue;
        }
        if trimmed.trim().is_empty() {
            if let Some(ps) = para_start.take() {
                scan_inline_protected(b, ps, at, &mut out);
            }
            continue;
        }
        // ATX headings (1..=6 `#` followed by whitespace or EOL) close at their line break, so
        // unclosed backticks inside one never span into the following paragraph.
        let hashes = run(b'#');
        if indent < 4 && (1..=6).contains(&hashes) && bytes.get(hashes).is_none_or(|&c| matches!(c, b' ' | b'\t' | b'\r' | b'\n')) {
            if let Some(ps) = para_start.take() {
                scan_inline_protected(b, ps, at, &mut out);
            }
            scan_inline_protected(b, at, line_start, &mut out);
            continue;
        }
        para_start.get_or_insert(at);
    }
    if let Some((_, _, start)) = fence {
        out.push(start..src.len());
    } else if let Some(ps) = para_start {
        scan_inline_protected(b, ps, src.len(), &mut out);
    }
    out
}

fn remap_ranges(ranges: &mut Vec<Range<usize>>, edits: &[(Range<usize>, usize)]) {
    ranges.retain_mut(|r| {
        let mut delta = 0isize;
        for (orig, new_len) in edits {
            if orig.end <= r.start {
                delta += *new_len as isize - orig.len() as isize;
            } else if orig.start < r.end {
                return false;
            } else {
                break;
            }
        }
        r.start = (r.start as isize + delta) as usize;
        r.end = (r.end as isize + delta) as usize;
        true
    });
}

/// Collects non-interactive recorded `@` mention byte ranges (painted via `Highlight`, never as
/// fake focusable links) and, when `rewrite_sessions` holds, rewrites `@session:ses_<id>` tokens
/// outside code/links into clickable session links.
struct PreparedMentions {
    ranges: Vec<Range<usize>>,
    rewritten: Option<String>,
    tips: Vec<(String, String)>,
}

fn prepare_mentions<S: TimelineHost>(s: &S, id: &str, body: &str, rewrite_sessions: bool) -> PreparedMentions {
    let mentions = mention::user_mentions(id);
    let has_session_tok = rewrite_sessions && body.contains("@session:ses_");
    if mentions.is_empty() && !has_session_tok {
        return PreparedMentions { ranges: Vec::new(), rewritten: None, tips: Vec::new() };
    }
    let protected = protected_spans(body);
    let overlaps = |r: &Range<usize>| protected.iter().any(|p| p.start < r.end && r.start < p.end);
    let mut ranges: Vec<Range<usize>> = recorded_mentions(body, &mentions)
        .filter(|m| !overlaps(&m.range))
        .map(|m| m.range.clone())
        .collect();
    if !has_session_tok {
        return PreparedMentions { ranges, rewritten: None, tips: Vec::new() };
    }
    let mut session_toks: Vec<(Range<usize>, &str)> = mention::session_tokens(body)
        .into_iter()
        .filter(|(r, _)| !overlaps(r))
        .collect();
    if session_toks.is_empty() {
        return PreparedMentions { ranges, rewritten: None, tips: Vec::new() };
    }
    session_toks.sort_by_key(|(r, _)| r.start);

    let mut out = String::with_capacity(body.len() + 32);
    let mut tips = Vec::with_capacity(session_toks.len());
    let mut edits = Vec::with_capacity(session_toks.len());
    let mut at = 0usize;
    for (r, sid) in session_toks {
        if r.start < at {
            continue;
        }
        out.push_str(&body[at..r.start]);
        let before = out.len();
        let info = s.session_ref(sid);
        let title = info
            .as_ref()
            .map(|i| i.title.as_str())
            .filter(|t| !t.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| s.session_title(sid));
        let shown = title.as_deref().unwrap_or_else(|| short_session_id(sid));
        let url = session_link(sid);
        tips.push((url.clone(), crate::user_parts::session_tip(sid, title.as_deref())));
        out.push_str(&format!("[@{}]({url})", crate::session_chips::escape(shown)));
        edits.push((r.clone(), out.len() - before));
        at = r.end;
    }
    out.push_str(&body[at..]);
    remap_ranges(&mut ranges, &edits);
    PreparedMentions { ranges, rewritten: Some(out), tips }
}

/// Auxiliary memo stamp for Markdown-specific host state on a user row (`0` for plain rows).
/// Note: callers (`memo_user_row`, `memo_pending_row`) already bail on `"ses_"`.
pub fn memo_aux<S: TimelineHost>(s: &S, session: &str, row_key: &str, body: &str) -> u64 {
    if !active_on(body) {
        return 0;
    }
    let mut h = DefaultHasher::new();
    let has_fence = body.contains("```") || body.contains("~~~");
    if has_fence || has_indented_code_line(body) {
        s.wrap_code_blocks().hash(&mut h);
        crate::timeline::group_hash::code_wrap_stamp(s.code_wrap_overrides(), row_key).hash(&mut h);
        crate::copied::stamp(s).hash(&mut h);
    }
    let has_tick = body.contains('`');
    let has_media = body.contains("![") || body.contains("://") || body.contains("www.");
    if has_tick || has_media {
        s.session_directory(session).hash(&mut h);
    }
    if has_tick {
        s.code_links_version(session).hash(&mut h);
    }
    if has_fence && crate::timeline::group_hash::has_mermaid_fence(body) {
        (crate::diagram::shown_id(), s.diagrams().open_id(), s.diagrams().hidden_in(body)).hash(&mut h);
    }
    if has_media {
        let m = s.media_store();
        (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str())).hash(&mut h);
    }
    if rune_kit::math::may_have_math(body) {
        super::row_height::math_row_version_tracked(row_key).hash(&mut h);
    }
    h.finish().max(1)
}

/// Renders `body` as compact user-bubble Markdown (`rune_kit::Markdown`) with `bubble_font`,
/// scaled-down headings, readable inline-code fill on `p.layer2` / `p.layer1`, paint-only
/// non-interactive `@mention` whisper chips, clickable links, session chips, inline-code file
/// links, Find highlights, and original-Markdown source copy.
#[allow(clippy::too_many_arguments)]
pub fn view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    id: &str,
    body: &str,
    pending: bool,
    ink: Color,
    width: f32,
) -> El {
    let row_key = format!("u-{id}");
    let has_find_hits = !pending && s.find_row_hits(&row_key).is_some();
    let PreparedMentions { ranges: mut mention_ranges, rewritten: session_src, mut tips } = prepare_mentions(s, id, body, !has_find_hits);
    let after_sessions = session_src.as_deref().unwrap_or(body);
    let chip_src = if !has_find_hits {
        crate::session_chips::rewrite_tracked(after_sessions, |sid| s.session_ref(sid)).map(|(rewritten, edits)| {
            tips.extend(crate::session_chips::tips(s, after_sessions));
            if !mention_ranges.is_empty() {
                remap_ranges(&mut mention_ranges, &edits);
            }
            rewritten
        })
    } else {
        None
    };
    let md_src = chip_src.as_deref().unwrap_or(after_sessions);
    let rewritten = session_src.is_some() || chip_src.is_some();

    let mut highlights: Vec<(Vec<Range<usize>>, Highlight)> = Vec::new();
    if !mention_ranges.is_empty() {
        let mention_fill = p.text.alpha(if p.dark { 0.075 } else { 0.065 });
        let mut chip = Highlight::new().bg(mention_fill).fg(ink).pad(2.5).radius(5.0).vpad(1.0);
        if p.forced {
            chip = chip.ring(p.border, 0.5);
        }
        highlights.extend(mention_ranges.into_iter().map(|r| (vec![r], chip.clone())));
    }
    if has_find_hits {
        highlights.extend(
            s.find_markdown_highlights(p, &row_key)
                .into_iter()
                .map(|(rs, hl)| (rs.to_vec(), hl)),
        );
    }

    let style = user_markdown_style(p, ink, width.max(1.0));
    let has_code = has_code_block(md_src);
    let code_wrap = if has_code { CodeWrap::of(s, &row_key) } else { CodeWrap::default() };
    let copied = if has_code { crate::copied::current(s) } else { Vec::new() };
    let code_links = md_src.contains('`').then(|| s.code_links(session, md_src, false)).flatten();
    let has_session_refs = !tips.is_empty() || md_src.contains("session-raw:");
    let link_opts = MarkdownLinkOpts {
        check_can_open_session: true,
        instant_external: true,
        session: (!session.is_empty()).then(|| session.to_owned()),
        message: Some(Rc::from(id)),
    };
    let md = configure_markdown::<S, _>(
        p,
        Markdown::new(md_src).dialect(DIALECT).copy_source(!rewritten),
        style,
        highlights,
        copied,
        tips,
        has_session_refs,
        code_links,
        code_wrap,
        link_opts,
    );
    let media = crate::images::markdown::MdMedia {
        message: Some(Rc::from(id)),
        scope: Some(Rc::from(row_key.as_str())),
        ..crate::images::md_media(s, session)
    };

    let build_el = || {
        let mut root = crate::images::markdown_pictures::<S>(p, md, media)
            .build(&crate::palette::kit(p))
            .selection_group(false)
            .key(format!("text-{id}"));
        if rewritten {
            let raw: Rc<str> = Rc::from(body);
            root = root.selection_copy(move |sel| {
                (sel.texts().iter().any(rune::SelectedText::is_selected)
                    && sel.texts().iter().all(|t| t.is_whole() || t.is_empty()))
                .then(|| raw.to_string())
            });
        }
        root
    };
    if rune_kit::math::may_have_math(body) {
        rune_kit::math::collect(&row_key, build_el)
    } else {
        build_el()
    }
}