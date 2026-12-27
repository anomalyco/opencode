//! Pure-Rust conservative lower-bound Markdown line scanner shared between
//! [`super::ProseText`] (which precomputes canonical-width line counts on settle in its
//! `SettledProse` padding bytes) and `session-view`'s `row_height` estimators.

#![forbid(unsafe_code)]

/// Hard O(1) prefix byte cap scanned per cold row before any trimming or splitting.
pub const ESTIMATE_MAX_BYTES: usize = 16_384;
/// Canonical column width in tenths of a point (`696.0 pt`, matching `opencode_ui::style::CONTENT_W`
/// for the default `Comfortable` timeline width).
pub const CANONICAL_COL_W_TENTHS: usize = 6_960;

/// Packed 5-byte canonical line-count estimate stored inside `SettledProse`'s tail padding.
///
/// Encoding of `kind`:
/// - `0`: unset or line-count overflow (`> u16::MAX`).
/// - `1`: `scan_markdown` bailed out (`None` at every width and `wrap_code` setting).
/// - `2..=254`: no line exceeded `CANONICAL_COL_W_TENTHS`; `max(max_prose, max_code) <= (kind - 2) * 40`
///   tenths, so `wrap_lines == nowrap_lines` is exact for every `col_w_tenths >= (kind - 2) * 40`
///   as well as `col_w_tenths == CANONICAL_COL_W_TENTHS`.
/// - `255`: valid only when `col_w_tenths == CANONICAL_COL_W_TENTHS`.
#[derive(Clone, Copy, Debug)]
pub(super) struct CanonicalEstimate {
    pub(super) wrap_lines: u16,
    pub(super) nowrap_lines: u16,
    pub(super) kind: u8,
}

struct CanonicalSink {
    wrap_lines: usize,
    nowrap_lines: usize,
    max_prose: usize,
    max_code: usize,
}

impl MarkdownSink for CanonicalSink {
    #[inline]
    fn push_prose(&mut self, tenths: usize) {
        if tenths > 0 {
            let n = wrapped_lines(tenths, CANONICAL_COL_W_TENTHS);
            self.wrap_lines = self.wrap_lines.saturating_add(n);
            self.nowrap_lines = self.nowrap_lines.saturating_add(n);
            if tenths > self.max_prose {
                self.max_prose = tenths;
            }
        }
    }

    #[inline]
    fn push_code(&mut self, wrappable: bool, body: &str) {
        if wrappable {
            let t = code_line_tenths(body);
            self.wrap_lines = self.wrap_lines.saturating_add(wrapped_lines(t, CANONICAL_COL_W_TENTHS));
            if t > self.max_code {
                self.max_code = t;
            }
        } else {
            self.wrap_lines = self.wrap_lines.saturating_add(1);
        }
        self.nowrap_lines = self.nowrap_lines.saturating_add(1);
    }

    #[inline]
    fn push_table_row(&mut self) {
        self.wrap_lines = self.wrap_lines.saturating_add(1);
        self.nowrap_lines = self.nowrap_lines.saturating_add(1);
    }
}

pub(super) fn compute_canonical(body: &str) -> CanonicalEstimate {
    let mut sink = CanonicalSink { wrap_lines: 0, nowrap_lines: 0, max_prose: 0, max_code: 0 };
    if !scan_markdown(body, &mut sink) {
        return CanonicalEstimate { wrap_lines: 0, nowrap_lines: 0, kind: 1 };
    }
    let (Ok(wrap_lines), Ok(nowrap_lines)) =
        (u16::try_from(sink.wrap_lines), u16::try_from(sink.nowrap_lines))
    else {
        return CanonicalEstimate { wrap_lines: 0, nowrap_lines: 0, kind: 0 };
    };
    let max_tenths = sink.max_prose.max(sink.max_code);
    let kind = if max_tenths <= CANONICAL_COL_W_TENTHS {
        let q = max_tenths.div_ceil(40);
        debug_assert!(q <= 174);
        (2 + q) as u8
    } else {
        255
    };
    CanonicalEstimate { wrap_lines, nowrap_lines, kind }
}

#[inline]
pub(super) fn lookup_canonical(
    wrap_lines: u16,
    nowrap_lines: u16,
    kind: u8,
    col_w_tenths: usize,
    wrap_code: bool,
) -> Option<Option<u16>> {
    if col_w_tenths == 0 {
        return None;
    }
    match kind {
        0 => None,
        1 => Some(None),
        255 => (col_w_tenths == CANONICAL_COL_W_TENTHS)
            .then_some(Some(if wrap_code { wrap_lines } else { nowrap_lines })),
        k => {
            let max_tenths = usize::from(k - 2) * 40;
            (col_w_tenths == CANONICAL_COL_W_TENTHS || col_w_tenths >= max_tenths)
                .then_some(Some(if wrap_code { wrap_lines } else { nowrap_lines }))
        }
    }
}

/// Safe UTF-8 prefix slice capped at `max_bytes` BEFORE any scanning, trimming, or splitting.
#[inline]
pub fn cap_utf8(s: &str, max_bytes: usize) -> &str {
    let mut end = s.len().min(max_bytes);
    while end > 0 && !s.is_char_boundary(end) { end -= 1; }
    &s[..end]
}

#[inline]
pub fn wrapped_lines(tenths: usize, width_tenths: usize) -> usize {
    if tenths == 0 || width_tenths == 0 { 1 } else { 1usize.saturating_add(tenths.saturating_sub(1) / width_tenths) }
}

/// Lower-bound advance width in tenths of a point (0 for control, combining marks including kana
/// `U+3099..=U+309A`, Arabic tatweel `U+0640`, ZWJ, format, and unknown symbols). Hebrew and
/// Arabic stay at `25` tenths even in mono blocks to match proportional fallback widths.
#[inline]
fn glyph_min_tenths(c: char, mono: bool) -> usize {
    match c as u32 {
        0x20 => if mono { 0 } else { 25 },
        0x21..=0x7E if mono => 60, // 13 pt IBM Plex Mono real advance ~7.8 pt
        0x21..=0x7E => match c {
            'i' | 'l' | 'I' | 'j' | 't' | 'f' | 'r' | '.' | ',' | ':' | ';' | '!' | '|'
            | '\'' | '"' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '/' | '\\' | '-' | '^' => 25,
            _ => 50,
        },
        0x3099..=0x309A | 0x0640 => 0,
        0x3040..=0x30FF | 0x3400..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF01..=0xFF60 => 100,
        0x00C0..=0x024F | 0x0386..=0x03CE | 0x0400..=0x0481 | 0x048A..=0x052F | 0x0660..=0x0669 => if mono { 50 } else { 25 },
        0x05D0..=0x05EA | 0x0621..=0x064A => 25,
        _ => 0,
    }
}

pub fn plain_visible_tenths(line: &str) -> usize {
    let (mut tenths, mut prev_space) = (0usize, true);
    for c in line.trim_end().chars() {
        if matches!(c, ' ' | '\t') { if !prev_space { tenths = tenths.saturating_add(25); prev_space = true; } }
        else { prev_space = false; tenths = tenths.saturating_add(glyph_min_tenths(c, false)); }
    }
    tenths
}

/// Explicit inline scanner mode carried across soft-joined prose lines, stripping link targets
/// `](...)`, reference labels `][...]`, image alt text `![...]`, inline HTML tags `<...>`,
/// entities `&...;` (0 tenths for `&zwj;`/`&#8203;`/`&shy;`), `ses_[A-Za-z0-9]+` chips, and syntax.
enum InlineMode { Text { prev_space: bool }, LinkDest { depth: usize }, BracketSkip { depth: usize }, HtmlTag }
impl Default for InlineMode { fn default() -> Self { Self::Text { prev_space: true } } }

const fn ascii_prose_tenth(b: u8) -> u8 {
    match b {
        b' ' | b'i' | b'l' | b'I' | b'j' | b't' | b'f' | b'r' | b'.' | b',' | b':' | b';'
        | b'!' | b'|' | b'\'' | b'"' | b'`' | b'(' | b')' | b'[' | b']' | b'{' | b'}'
        | b'/' | b'\\' | b'-' | b'^' => 25,
        _ => 50,
    }
}

static ASCII_PROSE_TENTHS: [u8; 128] = {
    let mut t = [0u8; 128];
    let mut b = 0x20usize;
    while b <= 0x7E {
        t[b] = ascii_prose_tenth(b as u8);
        b += 1;
    }
    t
};

/// Fast-path proportional tenths (`0` marks bytes requiring inline dispatch: control chars,
/// whitespace, Markdown/HTML/entity/`ses_` triggers, and non-ASCII UTF-8 bytes).
static ASCII_FAST_TENTHS: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut b = 0x21usize;
    while b <= 0x7E {
        t[b] = match b as u8 {
            b'!' | b'&' | b'*' | b'<' | b'[' | b'\\' | b']' | b'_' | b'`' | b's' | b'~' => 0,
            c => ascii_prose_tenth(c),
        };
        b += 1;
    }
    t
};

#[inline]
fn next_char_end(s: &str, i: usize) -> usize {
    match s.as_bytes().get(i) {
        Some(&b) if b < 0x80 => i + 1,
        Some(_) => i + s[i..].chars().next().map_or(1, char::len_utf8),
        None => i,
    }
}

#[inline]
fn prose_visible_tenths(line: &str, mode: &mut InlineMode) -> usize {
    prose_visible_tenths_trimmed(line.trim(), mode)
}

fn prose_visible_tenths_trimmed(trimmed: &str, mode: &mut InlineMode) -> usize {
    if let InlineMode::Text { prev_space } = mode { *prev_space = true; }
    let bytes = trimmed.as_bytes();
    let (mut tenths, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        match mode {
            InlineMode::Text { prev_space } => {
                while i < bytes.len() {
                    let b = bytes[i];
                    let w = ASCII_FAST_TENTHS[b as usize];
                    if w != 0 {
                        let mut sum = usize::from(w);
                        i += 1;
                        while i < bytes.len() {
                            let nw = ASCII_FAST_TENTHS[bytes[i] as usize];
                            if nw == 0 { break; }
                            sum = sum.saturating_add(usize::from(nw));
                            i += 1;
                        }
                        if bytes.get(i) == Some(&b' ') {
                            sum = sum.saturating_add(25);
                            *prev_space = true;
                            i += 1;
                        } else {
                            *prev_space = false;
                        }
                        tenths = tenths.saturating_add(sum);
                        continue;
                    }
                    if b >= 0x80 {
                        let Some(c) = trimmed[i..].chars().next() else { return tenths };
                        i += c.len_utf8();
                        *prev_space = false;
                        tenths = tenths.saturating_add(glyph_min_tenths(c, false));
                        continue;
                    }
                    let idx = i;
                    i += 1;
                    match b {
                        b'!' | b']' if bytes.get(i) == Some(&b'[') => { i += 1; *mode = InlineMode::BracketSkip { depth: 1 }; break; }
                        b']' if bytes.get(i) == Some(&b'(') => { i += 1; *mode = InlineMode::LinkDest { depth: 1 }; break; }
                        b'<' if bytes.get(i).is_some_and(|n| n.is_ascii_alphabetic() || matches!(n, b'/' | b'!' | b'?')) => { *mode = InlineMode::HtmlTag; break; }
                        b'&' => {
                            let rest = &bytes[i..];
                            if let Some(semi) = rest.iter().take(32).position(|&x| x == b';')
                                && semi > 0 && rest[..semi].iter().all(|x| x.is_ascii_alphanumeric() || *x == b'#')
                            {
                                i += semi + 1;
                            } else { *prev_space = false; tenths = tenths.saturating_add(50); }
                        }
                        b's' if bytes[idx..].starts_with(b"ses_") && bytes.get(idx + 4).is_some_and(u8::is_ascii_alphanumeric) => {
                            i = idx + 5;
                            while bytes.get(i).is_some_and(u8::is_ascii_alphanumeric) { i += 1; }
                        }
                        b'*' | b'_' | b'~' | b'`' | b'\\' | b'[' | b']' => {}
                        b' ' | b'\t' => if !*prev_space { tenths = tenths.saturating_add(25); *prev_space = true; },
                        _ if b.is_ascii_whitespace() => {}
                        _ => { *prev_space = false; tenths = tenths.saturating_add(usize::from(ASCII_PROSE_TENTHS[b as usize])); }
                    }
                }
            }
            InlineMode::HtmlTag => {
                if let Some(off) = bytes[i..].iter().position(|&b| b == b'>') {
                    i += off + 1;
                    *mode = InlineMode::Text { prev_space: false };
                } else {
                    return tenths;
                }
            }
            InlineMode::LinkDest { depth } => {
                while i < bytes.len() {
                    let b = bytes[i];
                    i += 1;
                    match b {
                        b'\\' => i = next_char_end(trimmed, i),
                        b'(' => *depth = depth.saturating_add(1),
                        b')' => { *depth = depth.saturating_sub(1); if *depth == 0 { *mode = InlineMode::Text { prev_space: false }; break; } }
                        _ => {}
                    }
                }
            }
            InlineMode::BracketSkip { depth } => {
                while i < bytes.len() {
                    let b = bytes[i];
                    i += 1;
                    match b {
                        b'\\' => i = next_char_end(trimmed, i),
                        b'[' => *depth = depth.saturating_add(1),
                        b']' => {
                            *depth = depth.saturating_sub(1);
                            if *depth == 0 {
                                *mode = match bytes.get(i) {
                                    Some(b'(') => { i += 1; InlineMode::LinkDest { depth: 1 } }
                                    Some(b'[') => { i += 1; InlineMode::BracketSkip { depth: 1 } }
                                    _ => InlineMode::Text { prev_space: false },
                                };
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    tenths
}

fn leading_indent(line: &str) -> (usize, usize) {
    let (bytes, mut i, mut indent) = (line.as_bytes(), 0usize, 0usize);
    while let Some(&b) = bytes.get(i) {
        match b { b' ' => indent = indent.saturating_add(1), b'\t' => indent = indent.saturating_add(4), _ => break }
        i += 1;
    }
    (i, indent)
}

enum FenceOpen { None, Bail, Code { marker: u8, len: usize, wrappable: bool } }

fn parse_fence_open(line: &str) -> FenceOpen {
    let bytes = line.as_bytes();
    let (mut i, indent) = leading_indent(line);
    let Some(&marker) = bytes.get(i).filter(|&&b| b == b'`' || b == b'~') else { return FenceOpen::None };
    let start = i;
    while bytes.get(i) == Some(&marker) { i += 1; }
    let (len, info) = (i - start, &line[i..]);
    if len < 3 || (marker == b'`' && info.contains('`')) { return FenceOpen::None; }
    // Bail on HTML entities/escapes in info strings (e.g. `merm&#97;id`) and compact card/math langs.
    if info.contains(['&', '\\']) { return FenceOpen::Bail; }
    let w = info.trim_start_matches([' ', '\t']).split([' ', '\t', ',', ';', '{', ':']).next().unwrap_or("");
    if w.eq_ignore_ascii_case("ui") || w.eq_ignore_ascii_case("mermaid") || w.eq_ignore_ascii_case("math") || w.eq_ignore_ascii_case("latex") {
        return FenceOpen::Bail;
    }
    if indent <= 3 { FenceOpen::Code { marker, len, wrappable: !(w.eq_ignore_ascii_case("diff") || w.eq_ignore_ascii_case("patch")) } }
    else { FenceOpen::None }
}

fn is_fence_close(line: &str, marker: u8, open_len: usize) -> bool {
    let bytes = line.as_bytes();
    let mut i = bytes.iter().take(3).take_while(|&&b| b == b' ').count();
    let start = i;
    while bytes.get(i) == Some(&marker) { i += 1; }
    i - start >= open_len && bytes[i..].iter().all(|&b| b == b' ' || b == b'\t')
}

fn strip_blockquote_max(mut line: &str, max: usize) -> (usize, &str) {
    if max == 0 || !line.as_bytes().first().is_some_and(|&b| b == b'>' || b == b' ') { return (0, line); }
    let mut depth = 0usize;
    while depth < max && let Some(rest) = Some(line.trim_start_matches(' ')).filter(|t| line.len() - t.len() <= 3).and_then(|t| t.strip_prefix('>')) {
        depth = depth.saturating_add(1);
        line = rest.strip_prefix(' ').unwrap_or(rest);
    }
    (depth, line)
}

/// CommonMark Type 1 (`style`/`script`/`pre`/`textarea`), 3 (`<?`), 4 (`<!A`), 5 (`<![`) raw HTML.
fn is_unbounded_html_open(trimmed: &str) -> bool {
    let Some(a) = trimmed.strip_prefix('<') else { return false };
    if a.starts_with('?') || a.starts_with("![") || a.strip_prefix('!').and_then(|s| s.as_bytes().first()).is_some_and(u8::is_ascii_alphabetic) { return true; }
    let t = a.split(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/')).next().unwrap_or("");
    t.eq_ignore_ascii_case("style") || t.eq_ignore_ascii_case("script") || t.eq_ignore_ascii_case("pre") || t.eq_ignore_ascii_case("textarea")
}

fn is_thematic_break(trimmed: &str) -> bool {
    let (mut marker, mut count) = (0u8, 0usize);
    for b in trimmed.bytes() {
        match b {
            b' ' | b'\t' => {}
            b'-' | b'*' | b'_' if marker == 0 || marker == b => { marker = b; count = count.saturating_add(1); }
            _ => return false,
        }
    }
    count >= 3
}

fn parse_atx_heading(trimmed: &str) -> Option<&str> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    let rest = (1..=6).contains(&hashes).then(|| &trimmed[hashes..])?;
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) { return None; }
    let body = rest.trim().trim_end_matches('#');
    Some(if body.ends_with([' ', '\t']) || body.is_empty() { body.trim_end() } else { rest.trim() })
}

fn parse_list_item(trimmed: &str, can_interrupt_ordered: bool) -> Option<&str> {
    let bytes = trimmed.as_bytes();
    if bytes.first().is_some_and(|&b| matches!(b, b'-' | b'*' | b'+')) && bytes.get(1).is_some_and(|&b| b == b' ' || b == b'\t') {
        let r = trimmed[2..].trim_start_matches([' ', '\t']);
        let r = r.strip_prefix("[ ] ").or_else(|| r.strip_prefix("[x] ")).or_else(|| r.strip_prefix("[X] ")).unwrap_or(r);
        return (!r.is_empty()).then_some(r);
    }
    let d = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&d) && bytes.get(d).is_some_and(|&b| b == b'.' || b == b')')
        && bytes.get(d + 1).is_some_and(|&b| b == b' ' || b == b'\t') && (can_interrupt_ordered || &trimmed[..d] == "1")
    {
        let r = trimmed[d + 2..].trim_start_matches([' ', '\t']);
        return (!r.is_empty()).then_some(r);
    }
    None
}

fn table_cell_count(trimmed: &str) -> usize {
    if !trimmed.contains('|') || trimmed.contains("\\|") { return 0; }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    if inner.trim().is_empty() { return 0; }
    let (mut in_code, mut cells) = (false, 1usize);
    for b in inner.bytes() {
        match b { b'`' => in_code = !in_code, b'|' if in_code => return 0, b'|' => cells = cells.saturating_add(1), _ => {} }
    }
    cells
}

fn table_separator_cells(trimmed: &str) -> usize {
    if !trimmed.contains('|') { return 0; }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut count = 0usize;
    for seg in inner.split('|') {
        let s = seg.trim_matches([' ', '\t']);
        let s = s.strip_prefix(':').unwrap_or(s);
        let s = s.strip_suffix(':').unwrap_or(s);
        if s.is_empty() || !s.bytes().all(|b| b == b'-') { return 0; }
        count = count.saturating_add(1);
    }
    count
}

#[inline]
pub fn code_line_tenths(body: &str) -> usize {
    let s = body.trim_end();
    if s.is_ascii() {
        return s.bytes().filter(|&b| (0x21..=0x7E).contains(&b)).count().saturating_mul(60);
    }
    s.chars().fold(0usize, |a, c| a.saturating_add(glyph_min_tenths(c, true)))
}

#[derive(Default)]
struct ProseAcc { prev_tenths: usize, last_tenths: usize, last_table_cells: usize, inline: InlineMode, in_list: bool, quote_depth: usize }
impl ProseAcc {
    #[inline]
    fn join(a: usize, b: usize) -> usize { if a > 0 && b > 0 { a.saturating_add(25).saturating_add(b) } else { a.saturating_add(b) } }
}

/// Explicit block-level state machine shared by `session-view`'s height estimators.
enum ScanMode { Idle, Prose(ProseAcc), Fence { marker: u8, len: usize, wrappable: bool, quote_depth: usize }, Table, HtmlBlock, HtmlComment, MathBlock }
enum ScanEffect { Continue, Bail }

pub trait MarkdownSink {
    fn push_prose(&mut self, tenths: usize);
    fn push_code(&mut self, wrappable: bool, body: &str);
    fn push_table_row(&mut self);
}

const _: Option<&dyn MarkdownSink> = None;


fn flush_mode(mode: &mut ScanMode, sink: &mut dyn MarkdownSink) {
    if let ScanMode::Prose(acc) = std::mem::replace(mode, ScanMode::Idle) {
        sink.push_prose(ProseAcc::join(acc.prev_tenths, acc.last_tenths));
    }
}

#[inline(never)]
fn step_markdown_line(mode: &mut ScanMode, sink: &mut dyn MarkdownSink, raw: &str, has_comment: bool, has_pipe: bool) -> ScanEffect {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    // Inside a fence, strip AT MOST the fence's own `quote_depth` so literal `> ``` ` cannot close it.
    if let ScanMode::Fence { marker, len, wrappable, quote_depth: qd } = *mode {
        let (depth, body) = strip_blockquote_max(line, qd);
        if depth < qd { *mode = ScanMode::Idle; }
        else if is_fence_close(body, marker, len) { *mode = ScanMode::Idle; return ScanEffect::Continue; }
        else {
            sink.push_code(wrappable, body);
            return ScanEffect::Continue;
        }
    }
    let (quote_depth, rest) = strip_blockquote_max(line, usize::MAX);
    // Bail on any fence marker inside skip modes to prevent fence desync.
    match mode {
        ScanMode::HtmlComment => { if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } else if line.contains("-->") { *mode = ScanMode::Idle; } return ScanEffect::Continue; }
        ScanMode::MathBlock => { if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } else if rest.contains("$$") { *mode = ScanMode::Idle; } return ScanEffect::Continue; }
        ScanMode::HtmlBlock => { if rest.trim().is_empty() { *mode = ScanMode::Idle; } else if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } return ScanEffect::Continue; }
        ScanMode::Idle | ScanMode::Prose(_) | ScanMode::Table | ScanMode::Fence { .. } => {}
    }
    let (lead_i, indent) = leading_indent(rest);
    if lead_i == rest.len() { flush_mode(mode, sink); return ScanEffect::Continue; }
    let rest_bytes = rest.as_bytes();
    let first_non_tab = rest_bytes[lead_i];
    let last_byte = rest_bytes[rest_bytes.len() - 1];
    let trimmed = if first_non_tab > b' ' && first_non_tab < 0x80 && last_byte > b' ' && last_byte < 0x80 {
        &rest[lead_i..]
    } else {
        rest[lead_i..].trim()
    };
    if trimmed.is_empty() { flush_mode(mode, sink); return ScanEffect::Continue; }
    let tbytes = trimmed.as_bytes();
    let first = tbytes[0];
    // Bail on 4-space/tab indented blocks when `Idle` (indented code vs loose-list continuation).
    if matches!(mode, ScanMode::Idle) && indent >= 4 { return ScanEffect::Bail; }
    if matches!(first_non_tab, b'`' | b'~') {
        match parse_fence_open(rest) {
            FenceOpen::Bail => return ScanEffect::Bail,
            FenceOpen::Code { marker, len, wrappable } => {
                flush_mode(mode, sink);
                *mode = ScanMode::Fence { marker, len, wrappable, quote_depth };
                return ScanEffect::Continue;
            }
            FenceOpen::None => {}
        }
    }
    // Bail on list-indented fence openers (`indent >= 4` inside a list continuation).
    if indent >= 4 && matches!(first, b'`' | b'~') && matches!(mode, ScanMode::Prose(acc) if acc.in_list) && !matches!(parse_fence_open(trimmed), FenceOpen::None) {
        return ScanEffect::Bail;
    }
    if has_comment && memchr::memchr(b'<', tbytes).is_some() && let Some(pos) = trimmed.rfind("<!--") && !trimmed[pos + 4..].contains("-->") {
        flush_mode(mode, sink); *mode = ScanMode::HtmlComment; return ScanEffect::Continue;
    }
    if first == b'<' {
        if is_unbounded_html_open(trimmed) { return ScanEffect::Bail; }
        if tbytes.get(1).is_some_and(|&b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?')) {
            flush_mode(mode, sink); *mode = ScanMode::HtmlBlock; return ScanEffect::Continue;
        }
    }
    if first == b'$' || first == b'\\' {
        if trimmed == "$" || trimmed.starts_with("\\[") { return ScanEffect::Bail; }
        if let Some(after) = trimmed.strip_prefix("$$") {
            flush_mode(mode, sink); if !after.contains("$$") { *mode = ScanMode::MathBlock; } return ScanEffect::Continue;
        }
    }
    if has_pipe && quote_depth == 0 && indent <= 3 && let ScanMode::Prose(acc) = mode && acc.last_table_cells > 0 && memchr::memchr(b'|', tbytes).is_some() && table_separator_cells(trimmed) == acc.last_table_cells {
        sink.push_prose(acc.prev_tenths);
        sink.push_table_row();
        *mode = ScanMode::Table;
        return ScanEffect::Continue;
    }
    if (matches!(first, b'-' | b'*' | b'_') && is_thematic_break(trimmed))
        || (first == b'=' && matches!(mode, ScanMode::Prose(_)) && tbytes.iter().all(|&b| b == b'='))
    {
        flush_mode(mode, sink); return ScanEffect::Continue;
    }
    if first == b'#' && let Some(heading) = parse_atx_heading(trimmed) {
        flush_mode(mode, sink);
        sink.push_prose(prose_visible_tenths(heading, &mut InlineMode::default()));
        return ScanEffect::Continue;
    }
    // Bail on link reference definitions (`[id]: url` can hide multi-line invisible titles).
    if first == b'[' && trimmed.contains("]:") { return ScanEffect::Bail; }
    if matches!(mode, ScanMode::Table) {
        if has_pipe && quote_depth == 0 && memchr::memchr(b'|', tbytes).is_some() && (!matches!(first, b'-' | b'*' | b'+' | b'0'..=b'9') || parse_list_item(trimmed, true).is_none()) {
            if table_separator_cells(trimmed) == 0 { sink.push_table_row(); }
            return ScanEffect::Continue;
        }
        *mode = ScanMode::Idle;
    }
    let can_interrupt_ordered = match mode { ScanMode::Prose(acc) => acc.in_list, _ => true };
    if matches!(first, b'-' | b'*' | b'+' | b'0'..=b'9') && let Some(item) = parse_list_item(trimmed, can_interrupt_ordered) {
        if item.as_bytes().first().is_some_and(|&b| matches!(b, b' ' | b'\t' | b'`' | b'~')) && !matches!(parse_fence_open(item), FenceOpen::None) { return ScanEffect::Bail; }
        flush_mode(mode, sink);
        let mut inline = InlineMode::default();
        let last_tenths = prose_visible_tenths(item, &mut inline);
        *mode = ScanMode::Prose(ProseAcc { last_tenths, inline, in_list: true, quote_depth, ..ProseAcc::default() });
        return ScanEffect::Continue;
    }
    if let ScanMode::Prose(acc) = mode && quote_depth <= acc.quote_depth {
        let tenths = prose_visible_tenths_trimmed(trimmed, &mut acc.inline);
        acc.prev_tenths = ProseAcc::join(acc.prev_tenths, acc.last_tenths);
        acc.last_tenths = tenths;
        acc.last_table_cells = if has_pipe && quote_depth == 0 && indent <= 3 && matches!(acc.inline, InlineMode::Text { .. }) && memchr::memchr(b'|', tbytes).is_some() { table_cell_count(trimmed) } else { 0 };
        acc.quote_depth = quote_depth;
        return ScanEffect::Continue;
    }
    flush_mode(mode, sink);
    let mut inline = InlineMode::default();
    let last_tenths = prose_visible_tenths_trimmed(trimmed, &mut inline);
    let last_table_cells = if has_pipe && quote_depth == 0 && indent <= 3 && matches!(inline, InlineMode::Text { .. }) && memchr::memchr(b'|', tbytes).is_some() { table_cell_count(trimmed) } else { 0 };
    *mode = ScanMode::Prose(ProseAcc { last_tenths, last_table_cells, inline, quote_depth, ..ProseAcc::default() });
    ScanEffect::Continue
}

#[inline(never)]
pub fn scan_markdown(body: &str, sink: &mut dyn MarkdownSink) -> bool {
    let capped = cap_utf8(body, ESTIMATE_MAX_BYTES);
    let cbytes = capped.as_bytes();
    let has_comment = memchr::memmem::find(cbytes, b"<!--").is_some();
    let has_pipe = memchr::memchr(b'|', cbytes).is_some();
    let mut mode = ScanMode::Idle;
    let mut start = 0usize;
    while let Some(off) = memchr::memchr(b'\n', &cbytes[start..]) {
        let end = start + off;
        if matches!(step_markdown_line(&mut mode, sink, &capped[start..end], has_comment, has_pipe), ScanEffect::Bail) { return false; }
        start = end + 1;
    }
    if matches!(step_markdown_line(&mut mode, sink, &capped[start..], has_comment, has_pipe), ScanEffect::Bail) { return false; }
    flush_mode(&mut mode, sink);
    true
}
