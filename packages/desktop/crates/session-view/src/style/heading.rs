//! Zero-allocation single-pass line/container scanner for the shallowest `h1`..=`h3` heading
//! emitted by `rune_kit::markdown` under `REPLY_DIALECT`.

use std::cell::RefCell;
use std::hash::Hasher;

use rune_kit::markdown::StreamSourceKey;
use rustc_hash::FxHasher;

const MAX_CONTAINERS: usize = 8;
const HEADING_CACHE_SLOTS: usize = 4;

#[derive(Clone, Copy)]
pub(super) enum HeadingScan {
    /// Exact minimum heading level relevant to `heading_level_offset` (`1`..=`3`, or `u8::MAX`).
    Exact(u8),
    /// An ambiguous construct (HTML block, multi-line display math, nesting deeper than
    /// `MAX_CONTAINERS`, potential link reference definition or table delimiter before a Setext
    /// underline, or inline-only heading content) could lower the result; fall back to parsing.
    Fallback,
}

#[derive(Clone, Copy)]
pub(super) enum ScanContainer {
    Quote,
    Item { padding: usize, has_child: bool },
}

#[derive(Clone, Copy)]
pub(super) enum ScanLeaf {
    Empty,
    Para { maybe_refdef: bool, maybe_empty: bool },
    MaybeTable,
    Fence { ch: u8, len: usize },
    HtmlUntilBlank,
}

#[derive(Clone, Copy)]
pub(super) struct Scanner {
    pub(super) containers: [ScanContainer; MAX_CONTAINERS],
    pub(super) depth: usize,
    pub(super) leaf: ScanLeaf,
}

impl Scanner {
    pub(super) const fn new() -> Self {
        Self { containers: [ScanContainer::Quote; MAX_CONTAINERS], depth: 0, leaf: ScanLeaf::Empty }
    }

    pub(super) fn reset_leaf(&mut self, matched: usize, leaf: ScanLeaf) {
        self.depth = matched;
        if let Some(ScanContainer::Item { has_child, .. }) = self.containers[..matched].last_mut() {
            *has_child = true;
        }
        self.leaf = leaf;
    }

    pub(super) fn push_container(&mut self, matched: usize, container: ScanContainer) -> bool {
        if matched == MAX_CONTAINERS {
            return false;
        }
        self.reset_leaf(matched, ScanLeaf::Empty);
        self.containers[matched] = container;
        self.depth = matched + 1;
        true
    }
}

/// Column-aware byte cursor inside one line, tracking partial 4-column tab stops (CommonMark §2.2).
#[derive(Clone, Copy)]
pub(super) struct LineCur {
    pub(super) pos: usize,
    pub(super) end: usize,
    col: usize,
    partial_tab: usize,
}

impl LineCur {
    pub(super) fn new(start: usize, end: usize) -> Self {
        Self { pos: start, end, col: 0, partial_tab: 0 }
    }

    pub(super) fn indent(self, bytes: &[u8]) -> usize {
        let (mut cols, mut i, mut c) = (self.partial_tab, self.pos, self.col + self.partial_tab);
        while i < self.end {
            match bytes[i] {
                b' ' => { cols += 1; c += 1; i += 1; }
                b'\t' => { let step = 4 - (c % 4); cols += step; c += step; i += 1; }
                _ => break,
            }
        }
        cols
    }

    pub(super) fn skip_spaces_up_to(&mut self, bytes: &[u8], mut max: usize) {
        let take = max.min(self.partial_tab);
        self.partial_tab -= take;
        self.col += take;
        max -= take;
        while max > 0 && self.pos < self.end {
            match bytes[self.pos] {
                b' ' => { self.pos += 1; self.col += 1; max -= 1; }
                b'\t' => {
                    let step = 4 - (self.col % 4);
                    self.pos += 1;
                    if step <= max {
                        self.col += step;
                        max -= step;
                    } else {
                        self.col += max;
                        self.partial_tab = step - max;
                        break;
                    }
                }
                _ => break,
            }
        }
    }

    pub(super) fn skip_all_spaces(&mut self, bytes: &[u8]) {
        self.col += self.partial_tab;
        self.partial_tab = 0;
        while self.pos < self.end {
            match bytes[self.pos] {
                b' ' => { self.pos += 1; self.col += 1; }
                b'\t' => { self.col += 4 - (self.col % 4); self.pos += 1; }
                _ => break,
            }
        }
    }

    pub(super) fn is_blank(self, bytes: &[u8]) -> bool {
        bytes[self.pos..self.end].iter().all(|&b| matches!(b, b' ' | b'\t'))
    }

    fn advance_ascii(&mut self, n: usize) {
        self.pos += n;
        self.col += n;
    }
}

pub(super) struct ListMatch {
    pub(super) can_interrupt_para: bool,
    pub(super) padding: usize,
    pub(super) next: LineCur,
}

pub(super) fn next_line(bytes: &[u8], pos: usize) -> Option<(usize, usize, usize)> {
    if pos >= bytes.len() { return None; }
    match memchr::memchr2(b'\n', b'\r', &bytes[pos..]) {
        Some(rel) => {
            let end = pos + rel;
            let next = if bytes[end] == b'\r' && bytes.get(end + 1) == Some(&b'\n') {
                end + 2
            } else {
                end + 1
            };
            Some((pos, end, next))
        }
        None => Some((pos, bytes.len(), bytes.len())),
    }
}

pub(super) fn trim_end_ws(mut s: &[u8]) -> &[u8] {
    while s.last().is_some_and(|&b| matches!(b, b' ' | b'\t')) {
        s = &s[..s.len() - 1];
    }
    s
}

fn is_display_math_opener(trimmed: &[u8]) -> bool {
    matches!(trimmed, b"$$" | b"$" | b"\\[")
}

fn has_blank_bracket(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(rel) = memchr::memchr(b'[', &bytes[i..]) {
        i += rel + 1;
        if text[i..].trim_start().starts_with(']') { return true; }
    }
    false
}

/// True when `text` could yield empty `Inline::text` after `rune_kit::markdown` inline parsing
/// (which drops empty headings) or open a masked multi-line display equation.
fn maybe_empty_inline(text: &str) -> bool {
    let bytes = text.as_bytes();
    let trimmed = text.trim();
    trimmed.is_empty()
        || trimmed == "\\"
        || memchr::memchr(b'<', bytes).is_some()
        || text.contains("![")
        || has_blank_bracket(text)
        || (memchr::memchr(b'&', bytes).is_some() && memchr::memchr(b';', bytes).is_some())
        || is_display_math_opener(trim_end_ws(bytes))
}

pub(super) fn match_blockquote(bytes: &[u8], cur: LineCur) -> Option<LineCur> {
    if cur.indent(bytes) > 3 { return None; }
    let mut c = cur;
    c.skip_all_spaces(bytes);
    if c.pos >= c.end || bytes[c.pos] != b'>' { return None; }
    c.advance_ascii(1);
    c.skip_spaces_up_to(bytes, 1);
    Some(c)
}

pub(super) fn match_atx_heading(src: &str, rest_start: usize, end: usize) -> Option<(u8, &str)> {
    let bytes = src.as_bytes();
    let count = bytes[rest_start..end].iter().take_while(|&&b| b == b'#').count();
    let after = rest_start + count;
    if !(1..=6).contains(&count) || (after < end && !matches!(bytes[after], b' ' | b'\t')) {
        return None;
    }
    let mut start = after;
    while start < end && matches!(bytes[start], b' ' | b'\t') { start += 1; }
    let mut stop = end;
    while stop > start && matches!(bytes[stop - 1], b' ' | b'\t') { stop -= 1; }
    let mut tail = stop;
    while tail > start && bytes[tail - 1] == b'#' { tail -= 1; }
    if tail < stop && (tail == start || matches!(bytes[tail - 1], b' ' | b'\t')) {
        stop = tail;
        while stop > start && matches!(bytes[stop - 1], b' ' | b'\t') { stop -= 1; }
    }
    Some((count as u8, &src[start..stop]))
}

pub(super) fn match_setext_level(rest: &[u8]) -> Option<u8> {
    let trimmed = trim_end_ws(rest);
    match *trimmed.first()? {
        b'=' if trimmed.iter().all(|&b| b == b'=') => Some(1),
        b'-' if trimmed.iter().all(|&b| b == b'-') => Some(2),
        _ => None,
    }
}

pub(super) fn match_fence_open(rest: &[u8]) -> Option<(u8, usize)> {
    let &ch = rest.first()?;
    if ch != b'`' && ch != b'~' { return None; }
    let len = rest.iter().take_while(|&&b| b == ch).count();
    if len < 3 || (ch == b'`' && memchr::memchr(b'`', &rest[len..]).is_some()) { return None; }
    Some((ch, len))
}

pub(super) fn is_fence_close(rest: &[u8], ch: u8, len: usize) -> bool {
    let run = rest.iter().take_while(|&&b| b == ch).count();
    run >= len && rest[run..].iter().all(|&b| matches!(b, b' ' | b'\t'))
}

pub(super) fn is_thematic_break(rest: &[u8]) -> bool {
    let Some(&marker) = rest.first() else { return false; };
    if !matches!(marker, b'*' | b'-' | b'_') { return false; }
    let mut count = 0usize;
    for &b in rest {
        if b == marker { count += 1; } else if !matches!(b, b' ' | b'\t') { return false; }
    }
    count >= 3
}

pub(super) fn is_table_delim_like(trimmed: &[u8]) -> bool {
    let (mut has_pipe, mut has_dash) = (false, false);
    for &b in trimmed {
        match b {
            b'|' => has_pipe = true,
            b'-' => has_dash = true,
            b':' | b' ' | b'\t' => {}
            _ => return false,
        }
    }
    has_pipe && has_dash
}

fn starts_html_multiline(rest: &[u8]) -> bool {
    if rest.starts_with(b"<!") || rest.starts_with(b"<?") { return true; }
    const TAGS: &[&[u8]] = &[b"<pre", b"<script", b"<style", b"<textarea"];
    TAGS.iter().any(|tag| {
        rest.len() >= tag.len()
            && rest[..tag.len()].eq_ignore_ascii_case(tag)
            && rest.get(tag.len()).is_none_or(|&b| matches!(b, b' ' | b'\t' | b'>' | b'/'))
    })
}

pub(super) fn match_list_marker(bytes: &[u8], cur: LineCur) -> Option<ListMatch> {
    let base_indent = cur.indent(bytes);
    let mut c = cur;
    c.skip_all_spaces(bytes);
    if c.pos >= c.end { return None; }
    let (marker_width, ordered_one) = if matches!(bytes[c.pos], b'-' | b'+' | b'*') {
        c.advance_ascii(1);
        (1usize, true)
    } else {
        let (mut digits, mut value) = (0usize, 0u64);
        while c.pos + digits < c.end && digits < 9 && bytes[c.pos + digits].is_ascii_digit() {
            value = value * 10 + u64::from(bytes[c.pos + digits] - b'0');
            digits += 1;
        }
        if digits == 0 || c.pos + digits >= c.end || !matches!(bytes[c.pos + digits], b'.' | b')') {
            return None;
        }
        c.advance_ascii(digits + 1);
        (digits + 1, value == 1)
    };
    let rest_blank = c.is_blank(bytes);
    if !rest_blank && !matches!(bytes[c.pos], b' ' | b'\t') { return None; }
    let spaces = c.indent(bytes);
    let (padding, consume) = if rest_blank || spaces >= 5 {
        (base_indent + marker_width + 1, 1)
    } else {
        (base_indent + marker_width + spaces, spaces)
    };
    if !rest_blank { c.skip_spaces_up_to(bytes, consume); }
    Some(ListMatch { can_interrupt_para: !rest_blank && ordered_one, padding, next: c })
}

fn step_container_prefix(rest: &[u8]) -> Option<usize> {
    let &first = rest.first()?;
    if first == b'>' { return Some(1); }
    if matches!(first, b'-' | b'*' | b'+') && rest.get(1).is_some_and(|&b| matches!(b, b' ' | b'\t')) {
        return Some(2);
    }
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&digits)
        && rest.get(digits).is_some_and(|&b| matches!(b, b'.' | b')'))
        && rest.get(digits + 1).is_some_and(|&b| matches!(b, b' ' | b'\t'))
    {
        return Some(digits + 2);
    }
    None
}

fn line_has_heading_candidate(line: &[u8], min_level: u8) -> bool {
    let mut i = 0usize;
    loop {
        while i < line.len() && matches!(line[i], b' ' | b'\t') { i += 1; }
        let rest = &line[i..];
        let Some(&first) = rest.first() else { return false; };
        if first == b'#' {
            let count = rest.iter().take_while(|&&b| b == b'#').count();
            return (1..=3).contains(&count) && (count as u8) < min_level
                && rest.get(count).is_some_and(|&b| matches!(b, b' ' | b'\t'))
                && rest[count..].iter().any(|&b| !matches!(b, b' ' | b'\t'));
        }
        if first == b'=' && match_setext_level(rest) == Some(1) { return true; }
        if first == b'-' && min_level > 2 && match_setext_level(rest) == Some(2) { return true; }
        let Some(step) = step_container_prefix(rest) else { return false; };
        i += step;
    }
}

fn taint_scan(bytes: &[u8], mut pos: usize, min_level: u8) -> HeadingScan {
    if min_level <= 1 { return HeadingScan::Exact(1); }
    let has_hint = if min_level <= 2 {
        memchr::memchr2(b'#', b'=', &bytes[pos..]).is_some()
    } else {
        memchr::memchr3(b'#', b'=', b'-', &bytes[pos..]).is_some()
    };
    if !has_hint { return HeadingScan::Exact(min_level); }
    while let Some((start, end, next)) = next_line(bytes, pos) {
        if line_has_heading_candidate(&bytes[start..end], min_level) {
            return HeadingScan::Fallback;
        }
        pos = next;
    }
    HeadingScan::Exact(min_level)
}

enum LineOutcome { Continue, Exact(u8), Fallback, TaintFromHere, TaintFromNext }

fn step_line(src: &str, bytes: &[u8], line_start: usize, line_end: usize, st: &mut Scanner, min_level: &mut u8) -> LineOutcome {
    let mut cur = LineCur::new(line_start, line_end);

    let mut matched = 0usize;
    while matched < st.depth {
        match st.containers[matched] {
            ScanContainer::Quote => {
                let Some(next) = match_blockquote(bytes, cur) else { break; };
                cur = next;
                matched += 1;
            }
            ScanContainer::Item { padding, has_child } => {
                if cur.is_blank(bytes) {
                    if !has_child { break; }
                    matched += 1;
                } else if cur.indent(bytes) >= padding {
                    cur.skip_spaces_up_to(bytes, padding);
                    matched += 1;
                } else {
                    break;
                }
            }
        }
    }
    let mut all_matched = matched == st.depth;

    match st.leaf {
        ScanLeaf::Fence { ch, len } if all_matched => {
            if cur.indent(bytes) <= 3 {
                let mut c = cur;
                c.skip_all_spaces(bytes);
                if is_fence_close(&bytes[c.pos..c.end], ch, len) {
                    st.leaf = ScanLeaf::Empty;
                }
            }
            return LineOutcome::Continue;
        }
        ScanLeaf::Fence { .. } => {
            st.depth = matched;
            all_matched = true;
            st.leaf = ScanLeaf::Empty;
        }
        ScanLeaf::HtmlUntilBlank => {
            if cur.is_blank(bytes) {
                st.depth = matched;
                st.leaf = ScanLeaf::Empty;
                return LineOutcome::Continue;
            }
            if !all_matched { return LineOutcome::TaintFromHere; }
            if cur.indent(bytes) <= 3 {
                let mut c = cur;
                c.skip_all_spaces(bytes);
                let rest = &bytes[c.pos..c.end];
                if line_has_heading_candidate(rest, *min_level)
                    || step_container_prefix(rest).is_some()
                    || match_fence_open(rest).is_some()
                    || starts_html_multiline(rest)
                    || is_display_math_opener(trim_end_ws(rest))
                {
                    return LineOutcome::TaintFromHere;
                }
            }
            return LineOutcome::Continue;
        }
        ScanLeaf::Empty | ScanLeaf::Para { .. } | ScanLeaf::MaybeTable => {}
    }

    let mut maybe_lazy = !all_matched && matches!(st.leaf, ScanLeaf::Para { .. });
    let mut opened_new = false;

    while !cur.is_blank(bytes) {
        let in_para = matches!(st.leaf, ScanLeaf::Para { .. });
        let in_table = matches!(st.leaf, ScanLeaf::MaybeTable);
        if cur.indent(bytes) >= 4 {
            if !in_para && !in_table && !maybe_lazy {
                st.reset_leaf(matched, ScanLeaf::Empty);
                return LineOutcome::Continue;
            }
            break;
        }

        if let Some(next) = match_blockquote(bytes, cur) {
            if !st.push_container(matched, ScanContainer::Quote) {
                return LineOutcome::TaintFromHere;
            }
            matched = st.depth;
            all_matched = true;
            maybe_lazy = false;
            opened_new = true;
            cur = next;
            continue;
        }

        let mut trimmed_c = cur;
        trimmed_c.skip_all_spaces(bytes);
        let rest = &bytes[trimmed_c.pos..trimmed_c.end];

        if let Some((level, content)) = match_atx_heading(src, trimmed_c.pos, trimmed_c.end) {
            if is_display_math_opener(content.as_bytes()) {
                return LineOutcome::TaintFromHere;
            }
            st.reset_leaf(matched, ScanLeaf::Empty);
            if !content.is_empty() && level <= 3 && level < *min_level {
                if maybe_empty_inline(content) { return LineOutcome::Fallback; }
                if level == 1 { return LineOutcome::Exact(1); }
                *min_level = level;
            }
            return LineOutcome::Continue;
        }

        if let Some((ch, len)) = match_fence_open(rest) {
            st.reset_leaf(matched, ScanLeaf::Fence { ch, len });
            return LineOutcome::Continue;
        }

        if rest.first() == Some(&b'<') {
            if rest.starts_with(b"<!--") && src[trimmed_c.pos..trimmed_c.end].contains("-->") {
                st.reset_leaf(matched, ScanLeaf::Empty);
                return LineOutcome::Continue;
            }
            if starts_html_multiline(rest) || (!all_matched && (in_para || in_table)) {
                return LineOutcome::TaintFromHere;
            }
            st.reset_leaf(matched, ScanLeaf::HtmlUntilBlank);
            return LineOutcome::Continue;
        }

        if all_matched && let Some(level) = match_setext_level(rest) {
            match st.leaf {
                ScanLeaf::Para { maybe_refdef, maybe_empty } => {
                    if maybe_refdef { return LineOutcome::Fallback; }
                    st.leaf = ScanLeaf::Empty;
                    if level < *min_level {
                        if maybe_empty { return LineOutcome::Fallback; }
                        if level == 1 { return LineOutcome::Exact(1); }
                        *min_level = 2;
                    }
                    return LineOutcome::Continue;
                }
                ScanLeaf::MaybeTable => {
                    if level < *min_level { return LineOutcome::Fallback; }
                    if is_thematic_break(rest) {
                        st.leaf = ScanLeaf::Empty;
                        return LineOutcome::Continue;
                    }
                    return LineOutcome::TaintFromNext;
                }
                _ => {}
            }
        }

        if all_matched && in_para && is_table_delim_like(trim_end_ws(rest)) {
            // If `rune-markdown` rejects the table (mismatched column count), a delimiter line
            // starting with `- ` / `-\t` falls through and opens a list item (e.g. `- | ---`).
            if match_list_marker(bytes, cur).is_some() {
                return LineOutcome::TaintFromHere;
            }
            st.leaf = ScanLeaf::MaybeTable;
            return LineOutcome::Continue;
        }

        if is_thematic_break(rest) {
            st.reset_leaf(matched, ScanLeaf::Empty);
            return LineOutcome::Continue;
        }

        if let Some(m) = match_list_marker(bytes, cur) {
            let is_list = matched < st.depth
                && matches!(st.containers[matched], ScanContainer::Item { .. });
            if !m.can_interrupt_para && !is_list {
                if in_table { return LineOutcome::TaintFromHere; }
                if in_para { break; }
            }
            if !st.push_container(matched, ScanContainer::Item { padding: m.padding, has_child: false }) {
                return LineOutcome::TaintFromHere;
            }
            matched = st.depth;
            all_matched = true;
            maybe_lazy = false;
            opened_new = true;
            cur = m.next;
            continue;
        }

        break;
    }

    if cur.is_blank(bytes) {
        st.depth = matched;
        st.leaf = ScanLeaf::Empty;
        return LineOutcome::Continue;
    }

    cur.skip_all_spaces(bytes);
    if is_display_math_opener(trim_end_ws(&bytes[cur.pos..cur.end])) {
        return LineOutcome::TaintFromHere;
    }
    let rest_str = &src[cur.pos..cur.end];

    let continue_leaf = !opened_new
        && (maybe_lazy
            || (all_matched && matches!(st.leaf, ScanLeaf::Para { .. } | ScanLeaf::MaybeTable)));
    if continue_leaf {
        if let ScanLeaf::Para { maybe_empty, .. } = &mut st.leaf
            && *maybe_empty
        {
            *maybe_empty = maybe_empty_inline(rest_str);
        }
        return LineOutcome::Continue;
    }
    if !opened_new && !all_matched && matches!(st.leaf, ScanLeaf::MaybeTable) {
        return LineOutcome::TaintFromHere;
    }

    st.reset_leaf(matched, ScanLeaf::Para { maybe_refdef: bytes[cur.pos] == b'[', maybe_empty: maybe_empty_inline(rest_str) });
    LineOutcome::Continue
}

fn scan_tail(src: &str, mut pos: usize, mut st: Scanner, mut min_level: u8) -> HeadingScan {
    let bytes = src.as_bytes();
    while let Some((start, end, next)) = next_line(bytes, pos) {
        pos = next;
        match step_line(src, bytes, start, end, &mut st, &mut min_level) {
            LineOutcome::Continue => {}
            LineOutcome::Exact(level) => return HeadingScan::Exact(level),
            LineOutcome::Fallback => return HeadingScan::Fallback,
            LineOutcome::TaintFromHere => return taint_scan(bytes, start, min_level),
            LineOutcome::TaintFromNext => return taint_scan(bytes, next, min_level),
        }
    }
    HeadingScan::Exact(min_level)
}

pub(super) fn scan_min_heading_level(src: &str) -> HeadingScan {
    if memchr::memchr3(b'#', b'=', b'-', src.as_bytes()).is_none() { return HeadingScan::Exact(u8::MAX); }
    scan_tail(src, 0, Scanner::new(), u8::MAX)
}

#[derive(Clone, Copy)]
pub(super) enum SettledHeading { Done(u8), Unclosed(u8) }

#[derive(Clone, Copy)]
struct SettledHeadingEntry { source_id: u64, epoch: u64, len: usize, value: SettledHeading }

#[derive(Clone, Copy)]
enum FmState { Pending, Unclosed { scan_pos: usize }, Done { body_start: usize } }

#[derive(Clone, Copy)]
enum ScanMode { Normal { st: Scanner, min_level: u8 }, Tainted { min_level: u8, checked: usize }, Fallback }

#[derive(Clone, Copy)]
struct StreamHeadingEntry {
    source_id: u64, epoch: u64, prefix_len: usize, prefix_hash: u64, committed: usize, fm: FmState, mode: ScanMode,
}

impl StreamHeadingEntry {
    const fn new(key: StreamSourceKey) -> Self {
        Self { source_id: key.source_id, epoch: key.epoch, prefix_len: 0, prefix_hash: 0, committed: 0, fm: FmState::Pending, mode: ScanMode::Normal { st: Scanner::new(), min_level: u8::MAX } }
    }
    fn aux_pos(self) -> usize {
        match self.fm { FmState::Pending => 0, FmState::Unclosed { scan_pos } => scan_pos, FmState::Done { body_start } => body_start }
    }
    fn taint_checked(self) -> usize {
        match self.mode { ScanMode::Tainted { checked, .. } => checked, _ => self.committed }
    }
    fn matches(&self, key: StreamSourceKey, bom: usize, src: &str, bytes: &[u8]) -> bool {
        if self.source_id != key.source_id || self.epoch != key.epoch || bytes.len() < self.prefix_len { return false; }
        let aux = self.aux_pos();
        let checked = self.taint_checked();
        let min_pos = match self.fm { FmState::Done { body_start } => body_start, _ => bom };
        self.committed >= min_pos && self.committed <= self.prefix_len && aux <= self.prefix_len
            && checked >= self.committed && checked <= self.prefix_len
            && src.is_char_boundary(self.committed) && src.is_char_boundary(aux)
            && bounded_prefix_hash(&bytes[..self.prefix_len]) == self.prefix_hash
    }
}

struct Ring4<T: Copy> { slots: [Option<T>; HEADING_CACHE_SLOTS], next: usize }

impl<T: Copy> Ring4<T> {
    const fn new() -> Self { Self { slots: [None; HEADING_CACHE_SLOTS], next: 0 } }
    fn insert(&mut self, value: T, same: impl Fn(&T) -> bool) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.as_ref().is_some_and(&same)) {
            *slot = Some(value);
            return;
        }
        self.slots[self.next] = Some(value);
        self.next = (self.next + 1) % HEADING_CACHE_SLOTS;
    }
}

thread_local! {
    static SETTLED_HEADINGS: RefCell<Ring4<SettledHeadingEntry>> = const { RefCell::new(Ring4::new()) };
    static STREAM_HEADINGS: RefCell<Ring4<StreamHeadingEntry>> = const { RefCell::new(Ring4::new()) };
}

pub(super) fn get_settled_heading(key: StreamSourceKey) -> Option<SettledHeading> {
    SETTLED_HEADINGS.with_borrow(|c| c.slots.iter().flatten().find_map(|e| (e.source_id == key.source_id && e.epoch == key.epoch && e.len == key.len).then_some(e.value)))
}

pub(super) fn insert_settled_heading(key: StreamSourceKey, value: SettledHeading) {
    let entry = SettledHeadingEntry { source_id: key.source_id, epoch: key.epoch, len: key.len, value };
    SETTLED_HEADINGS.with_borrow_mut(|c| c.insert(entry, |e| e.source_id == key.source_id && e.epoch == key.epoch));
}

fn bounded_prefix_hash(bytes: &[u8]) -> u64 {
    let (len, mut h) = (bytes.len(), FxHasher::default());
    h.write_usize(len);
    if len <= 96 { h.write(bytes); } else {
        let mid = len / 2;
        h.write(&bytes[..32]); h.write(&bytes[mid..mid + 32]); h.write(&bytes[len - 32..]);
    }
    h.finish()
}

fn trim_fm_line(line: &str) -> &str { line.strip_suffix('\r').unwrap_or(line).trim_end_matches([' ', '\t']) }
fn is_fm_close(line: &str) -> bool { matches!(trim_fm_line(line), "---" | "...") }

fn store_stream_entry(mut entry: StreamHeadingEntry, bytes: &[u8]) {
    entry.prefix_len = entry.committed.max(entry.aux_pos()).max(entry.taint_checked());
    entry.prefix_hash = bounded_prefix_hash(&bytes[..entry.prefix_len]);
    STREAM_HEADINGS.with_borrow_mut(|c| c.insert(entry, |e| e.source_id == entry.source_id));
}

#[inline]
fn find_heading_hint(bytes: &[u8], min_level: u8) -> Option<usize> {
    if min_level <= 2 { memchr::memchr2(b'#', b'=', bytes) } else { memchr::memchr3(b'#', b'=', b'-', bytes) }
}

fn advance_scan(src: &str, mode: &mut ScanMode, committed: &mut usize) -> HeadingScan {
    let bytes = src.as_bytes();
    loop {
        match *mode {
            ScanMode::Fallback => return HeadingScan::Fallback,
            ScanMode::Normal { min_level, .. } | ScanMode::Tainted { min_level, .. } if min_level <= 1 => return HeadingScan::Exact(1),
            ScanMode::Tainted { min_level, checked } => {
                // Invariant: `bytes[*committed..checked]` has no `\n` and no hint byte; jump straight
                // to the next hint line so tainted scanning stays strictly `O(N)`.
                let Some(rel) = find_heading_hint(&bytes[checked..], min_level) else {
                    if let Some(nl) = memchr::memrchr(b'\n', &bytes[checked..]) { *committed = checked + nl + 1; }
                    *mode = ScanMode::Tainted { min_level, checked: bytes.len() };
                    return HeadingScan::Exact(min_level);
                };
                if let Some(nl) = memchr::memrchr(b'\n', &bytes[checked..checked + rel]) { *committed = checked + nl + 1; }
                let pos = *committed;
                let Some((start, end, next)) = next_line(bytes, pos).filter(|&(_, e, n)| n > e && bytes[n - 1] == b'\n') else {
                    *mode = ScanMode::Tainted { min_level, checked: pos };
                    return taint_scan(bytes, pos, min_level);
                };
                if line_has_heading_candidate(&bytes[start..end], min_level) {
                    *mode = ScanMode::Fallback;
                    *committed = next;
                    return HeadingScan::Fallback;
                }
                *committed = next;
                *mode = ScanMode::Tainted { min_level, checked: next };
            }
            ScanMode::Normal { mut st, mut min_level } => {
                let pos = *committed;
                let Some((start, end, next)) = next_line(bytes, pos) else { return HeadingScan::Exact(min_level) };
                if next == end || bytes[next - 1] != b'\n' { return scan_tail(src, pos, st, min_level); }
                match step_line(src, bytes, start, end, &mut st, &mut min_level) {
                    LineOutcome::Continue => { *mode = ScanMode::Normal { st, min_level }; *committed = next; }
                    LineOutcome::Exact(level) => { *mode = ScanMode::Normal { st, min_level: level }; *committed = next; return HeadingScan::Exact(level); }
                    LineOutcome::Fallback => { *mode = ScanMode::Fallback; *committed = next; return HeadingScan::Fallback; }
                    LineOutcome::TaintFromHere => *mode = ScanMode::Tainted { min_level, checked: pos },
                    LineOutcome::TaintFromNext => { *mode = ScanMode::Tainted { min_level, checked: next }; *committed = next; }
                }
            }
        }
    }
}

/// Incrementally scans `src` for an unsplit streaming reply, checkpointing `Scanner` at `\n`
/// boundaries and returning `(scan, body_start)` matching `split_yaml_frontmatter`.
pub(super) fn scan_min_heading_level_stream(src: &str, key: StreamSourceKey) -> (HeadingScan, usize) {
    let bytes = src.as_bytes();
    let bom = if src.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let mut entry = STREAM_HEADINGS
        .with_borrow(|c| c.slots.iter().flatten().copied().find(|e| e.matches(key, bom, src, bytes)))
        .unwrap_or_else(|| StreamHeadingEntry::new(key));
    if matches!(entry.fm, FmState::Pending) {
        let Some(rel) = memchr::memchr(b'\n', &bytes[bom..]) else {
            return (scan_min_heading_level(&src[bom..]), bom);
        };
        let nl = bom + rel;
        entry.committed = bom;
        entry.mode = ScanMode::Normal { st: Scanner::new(), min_level: u8::MAX };
        entry.fm = if trim_fm_line(&src[bom..nl]) == "---" { FmState::Unclosed { scan_pos: nl + 1 } } else { FmState::Done { body_start: bom } };
    }
    if let FmState::Unclosed { mut scan_pos } = entry.fm {
        let mut closed = None;
        while let Some(rel) = memchr::memchr(b'\n', &bytes[scan_pos..]) {
            let nl = scan_pos + rel;
            let hit = is_fm_close(&src[scan_pos..nl]);
            scan_pos = nl + 1;
            if hit { closed = Some(scan_pos); break; }
        }
        if let Some(body_start) = closed {
            entry.fm = FmState::Done { body_start };
            entry.committed = body_start;
            entry.mode = ScanMode::Normal { st: Scanner::new(), min_level: u8::MAX };
        } else {
            entry.fm = FmState::Unclosed { scan_pos };
            if scan_pos < src.len() && is_fm_close(&src[scan_pos..]) {
                store_stream_entry(entry, bytes);
                return (HeadingScan::Exact(u8::MAX), src.len());
            }
        }
    }
    let body_start = match entry.fm { FmState::Done { body_start } => body_start, FmState::Unclosed { .. } | FmState::Pending => bom };
    let scan = advance_scan(src, &mut entry.mode, &mut entry.committed);
    store_stream_entry(entry, bytes);
    (scan, body_start)
}
