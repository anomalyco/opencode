//! Single-line notification preview formatting for assistant replies and errors.

/// Maximum Unicode scalar values kept in a notification preview line (including trailing `…`).
pub const PREVIEW_CHARS: usize = 100;

/// Tail window within which clipped previews prefer breaking on whitespace.
const WORD_BREAK_WINDOW: usize = 16;

/// Maximum UTF-8 bytes scanned from raw input so huge replies cannot stall the UI thread.
const MAX_SCAN_BYTES: usize = 8192;

/// Maximum recursive link/image nesting depth parsed by [`strip_inline`].
const MAX_INLINE_DEPTH: usize = 8;

fn bounded_prefix(raw: &str) -> &str {
    if raw.len() <= MAX_SCAN_BYTES {
        raw
    } else {
        &raw[..raw.floor_char_boundary(MAX_SCAN_BYTES)]
    }
}

/// Summarizes Markdown reply text into a single-line preview (`<= PREVIEW_CHARS` chars).
///
/// Pass 1 collects prose lines while skipping fenced code blocks, thematic breaks, and GFM table
/// delimiter rows, stripping block prefixes (`>`, `#`, list markers, task checkboxes) and inline
/// Markdown syntax without breaking `snake_case`. Pass 2 falls back to non-empty lines inside
/// fenced code blocks for code-only replies.
pub fn summarize_markdown(raw: &str) -> Option<String> {
    let cleaned = crate::strip_bidi(bounded_prefix(raw));
    let mut prose = String::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut saw_code = false;

    for line in cleaned.lines() {
        let t = line.trim();
        if let Some((ch, len)) = fence {
            if is_close_fence(t, ch, len) {
                fence = None;
            } else if !t.is_empty() {
                saw_code = true;
            }
            continue;
        }
        if let Some(f) = open_fence(t) {
            fence = Some(f);
            continue;
        }
        if t.is_empty() || is_thematic_break(t) || is_table_delim(t) {
            continue;
        }
        let plain = strip_inline(strip_block_prefix(t), 0);
        if !plain.trim().is_empty() {
            if !prose.is_empty() {
                prose.push(' ');
            }
            prose.push_str(&plain);
            if prose.chars().count() >= PREVIEW_CHARS + WORD_BREAK_WINDOW {
                break;
            }
        }
    }
    if let Some(out) = normalize_and_clip(&prose) {
        return Some(out);
    }
    if !saw_code {
        return None;
    }

    // Pass 2: code-only replies surface leading non-empty lines inside fenced blocks.
    let mut code = String::new();
    let mut fence: Option<(u8, usize)> = None;
    for line in cleaned.lines() {
        let t = line.trim();
        if let Some((ch, len)) = fence {
            if is_close_fence(t, ch, len) {
                fence = None;
            } else if !t.is_empty() {
                if !code.is_empty() {
                    code.push(' ');
                }
                code.push_str(t);
                if code.chars().count() >= PREVIEW_CHARS + WORD_BREAK_WINDOW {
                    break;
                }
            }
        } else if let Some(f) = open_fence(t) {
            fence = Some(f);
        }
    }
    normalize_and_clip(&code)
}

/// Summarizes plain text (such as an error message) into a single-line preview (`<= PREVIEW_CHARS` chars).
pub fn summarize_plain(raw: &str) -> Option<String> {
    normalize_and_clip(&crate::strip_bidi(bounded_prefix(raw)))
}

/// Joins a session `title` with an optional preview `detail`, falling back to `fallback()` when both are empty.
pub fn join_title_detail(title: &str, detail: Option<&str>, fallback: impl FnOnce() -> String) -> String {
    let title = title.trim();
    let detail = detail.map(str::trim).filter(|s| !s.is_empty());
    match (title.is_empty(), detail) {
        (false, Some(d)) => format!("{title}\n{d}"),
        (false, None) => title.to_owned(),
        (true, Some(d)) => d.to_owned(),
        (true, None) => fallback(),
    }
}

fn open_fence(t: &str) -> Option<(u8, usize)> {
    let b = *t.as_bytes().first()?;
    if b != b'`' && b != b'~' {
        return None;
    }
    let len = t.bytes().take_while(|&x| x == b).count();
    (len >= 3 && (b != b'`' || !t[len..].contains('`'))).then_some((b, len))
}

fn is_close_fence(t: &str, ch: u8, min_len: usize) -> bool {
    let len = t.bytes().take_while(|&x| x == ch).count();
    len >= min_len && t[len..].trim().is_empty()
}

fn is_thematic_break(t: &str) -> bool {
    let (mut marker, mut count) = (None, 0usize);
    for b in t.bytes().filter(|b| !matches!(b, b' ' | b'\t')) {
        if !matches!(b, b'-' | b'*' | b'_') || *marker.get_or_insert(b) != b {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn is_table_delim(t: &str) -> bool {
    t.contains('-') && t.contains('|') && t.bytes().all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

fn strip_block_prefix(mut s: &str) -> &str {
    loop {
        let prev = s;
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix('>') {
            s = rest;
            continue;
        }
        let hashes = s.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && (s[hashes..].is_empty() || s[hashes..].starts_with([' ', '\t'])) {
            s = s[hashes..].trim_start().trim_end_matches('#').trim_end();
            continue;
        }
        if let Some(first) = s.as_bytes().first().copied()
            && matches!(first, b'-' | b'*' | b'+')
            && s[1..].starts_with([' ', '\t'])
        {
            s = s[1..].trim_start();
            continue;
        }
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        if (1..=9).contains(&digits)
            && let Some(after) = s[digits..].strip_prefix('.').or_else(|| s[digits..].strip_prefix(')'))
            && after.starts_with([' ', '\t'])
        {
            s = after.trim_start();
            continue;
        }
        let b = s.as_bytes();
        if b.len() >= 3
            && b[0] == b'['
            && matches!(b[1], b' ' | b'x' | b'X')
            && b[2] == b']'
            && (b.len() == 3 || s[3..].starts_with([' ', '\t']))
        {
            s = s[3..].trim_start();
            continue;
        }
        if s == prev {
            return s;
        }
    }
}

fn strip_inline(s: &str, depth: usize) -> String {
    let (mut out, mut i, bytes) = (String::with_capacity(s.len()), 0usize, s.as_bytes());
    let last_tick = bytes.iter().rposition(|&x| x == b'`');
    let last_close = bytes.iter().rposition(|&x| x == b']');
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&x| x == b'`').count();
            let start = i + ticks;
            if last_tick.is_some_and(|end| start <= end)
                && let Some(close) = find_ticks(bytes, start, ticks)
            {
                let inner = &s[start..close];
                out.push_str(inner.strip_prefix(' ').and_then(|t| t.strip_suffix(' ')).unwrap_or(inner));
                i = close + ticks;
                continue;
            }
            i += ticks;
            continue;
        }
        if depth < MAX_INLINE_DEPTH
            && ((b == b'!' && bytes.get(i + 1) == Some(&b'[')) || b == b'[')
        {
            let open = if b == b'!' { i + 1 } else { i };
            if last_close.is_some_and(|end| open < end)
                && let Some((label, next)) = parse_link(s, open)
            {
                out.push_str(&strip_inline(label, depth + 1));
                i = next;
                continue;
            }
        }
        if b == b'~' && bytes.get(i + 1) == Some(&b'~') {
            i += 2;
            continue;
        }
        if b == b'*' || b == b'_' {
            let run = bytes[i..].iter().take_while(|&&x| x == b).count();
            if b == b'_'
                && s[..i].chars().next_back().is_some_and(char::is_alphanumeric)
                && s[i + run..].chars().next().is_some_and(char::is_alphanumeric)
            {
                out.push_str(&s[i..i + run]);
            }
            i += run;
            continue;
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn find_ticks(bytes: &[u8], mut i: usize, ticks: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&x| x == b'`').count();
            if run == ticks {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn parse_link(s: &str, open: usize) -> Option<(&str, usize)> {
    let (bytes, mut depth, mut i, mut close) = (s.as_bytes(), 0usize, open, None);
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close = Some(i);
                    break;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    let close = close?;
    let next = close + 1;
    let label = &s[open + 1..close];
    match bytes.get(next) {
        Some(b'(') => {
            let (mut pdepth, mut j) = (0usize, next);
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' if j + 1 < bytes.len() => j += 2,
                    b'(' => {
                        pdepth += 1;
                        j += 1;
                    }
                    b')' => {
                        pdepth = pdepth.saturating_sub(1);
                        if pdepth == 0 {
                            return Some((label, j + 1));
                        }
                        j += 1;
                    }
                    _ => j += 1,
                }
            }
            None
        }
        Some(b'[') => {
            let mut j = next + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                } else if bytes[j] == b']' {
                    return Some((label, j + 1));
                } else {
                    j += 1;
                }
            }
            None
        }
        _ => None,
    }
}

fn normalize_and_clip(raw: &str) -> Option<String> {
    let mut collapsed = String::with_capacity(raw.len().min(PREVIEW_CHARS * 4 + 16));
    let mut last_ws = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !last_ws {
                collapsed.push(' ');
                last_ws = true;
            }
        } else if !ch.is_control() {
            collapsed.push(ch);
            last_ws = false;
        }
    }
    let text = collapsed.trim_end();
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= PREVIEW_CHARS {
        return Some(text.to_owned());
    }
    let limit = PREVIEW_CHARS - 1;
    let min_break = limit.saturating_sub(WORD_BREAK_WINDOW);
    let (mut cut, mut last_space) = (text.len(), None);
    for (idx, (pos, ch)) in text.char_indices().enumerate() {
        if idx == limit {
            cut = pos;
            break;
        }
        if ch == ' ' && idx >= min_break {
            last_space = Some(pos);
        }
    }
    let mut out = text[..last_space.unwrap_or(cut)].trim_end().to_owned();
    out.push('…');
    Some(out)
}
