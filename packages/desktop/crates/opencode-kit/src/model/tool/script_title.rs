//! Compact summary title extraction for Code Mode `execute` scripts (`input.code`),
//! stripping `// @input:` heredoc blocks and leading comments/imports before summarizing
//! recognized tool calls (`shell · read (2 calls)`) or falling back to the first real line.

use super::summary::truncate_line;

/// Derives a concise single-line title from a Code Mode script's `code`, skipping
/// `// @input: <name> <<'TAG' ... TAG` heredoc blocks, comments, and `import` / `'use strict'`
/// boilerplate. Returns `None` when the script contains no readable body.
pub(crate) fn script_title(code: &str) -> Option<Box<str>> {
    let lines: Vec<&str> = code
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let body = strip_input_blocks(&lines);
    let summary = summarize_calls(&body);
    if let Some(summary) = summary {
        return Some(truncate_line(&summary).into_boxed_str());
    }
    first_meaningful_line(&body).map(|line| truncate_line(&line).into_boxed_str())
}

fn parse_input_opener(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("//")?.trim_start();
    let rest = rest.strip_prefix("@input:")?.trim_start();
    let (name, rest) = take_ident(rest)?;
    if name.is_empty() {
        return None;
    }
    let rest = rest.trim_start().strip_prefix("<<")?.trim_start();
    let (quote, rest) = match rest.as_bytes().first().copied() {
        Some(q @ (b'\'' | b'"')) => (Some(q), &rest[1..]),
        _ => (None, rest),
    };
    let (tag, rest) = take_ident(rest)?;
    if tag.is_empty() {
        return None;
    }
    let rest = match quote {
        Some(q) => rest.strip_prefix(q as char)?,
        None => rest,
    };
    rest.trim().is_empty().then_some(tag)
}

fn take_ident(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return None;
    }
    let len = bytes
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
        .count();
    Some((&s[..len], &s[len..]))
}

fn strip_input_blocks(lines: &[&str]) -> String {
    let mut out = String::new();
    let mut started = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(tag) = parse_input_opener(line) {
            if let Some(rel) = lines[i + 1..].iter().position(|&l| l == tag) {
                i += rel + 2;
                continue;
            }
            if !started {
                i += 1;
                continue;
            }
        }
        if !line.trim().is_empty() {
            started = true;
        }
        out.push_str(line);
        out.push('\n');
        i += 1;
    }
    out
}

fn summarize_calls(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    let mut names: Vec<String> = Vec::new();
    let mut total: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                i = skip_quoted(bytes, i);
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            _ => {}
        }
        if !is_ident_start(bytes[i]) {
            i += 1;
            continue;
        }
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        let start = i;
        while i < bytes.len() && is_ident_continue(bytes[i]) {
            i += 1;
        }
        if prev.is_some_and(|b| is_ident_continue(b) || b == b'.') {
            continue;
        }
        let ident = &body[start..i];
        let mut called: Option<String> = None;
        let mut cursor = i;
        match ident {
            "tools" => {
                let mut parts: Vec<String> = Vec::new();
                for _ in 0..2 {
                    if let Some((seg, next)) = read_prop(body, cursor) {
                        parts.push(seg);
                        cursor = next;
                    } else {
                        break;
                    }
                }
                if !parts.is_empty() && next_non_ws(bytes, cursor) == Some(b'(') {
                    called = Some(parts.join("."));
                }
            }
            "agent" => {
                let after = read_prop(body, cursor).map_or(cursor, |(_, n)| n);
                if next_non_ws(bytes, after) == Some(b'(') {
                    called = Some("agent".to_owned());
                    cursor = after;
                }
            }
            "llm" | "fetch" if next_non_ws(bytes, cursor) == Some(b'(') => {
                called = Some(ident.to_owned());
            }
            "Bun" => {
                if let Some((seg, next)) = read_prop(body, cursor)
                    && matches!(seg.as_str(), "spawn" | "write" | "file")
                    && next_non_ws(bytes, next) == Some(b'(')
                {
                    called = Some(format!("Bun.{seg}"));
                    cursor = next;
                }
            }
            _ => {}
        }
        if let Some(name) = called {
            total += 1;
            if !names.iter().any(|n| n == &name) {
                names.push(name);
            }
            i = cursor;
        }
    }
    if total == 0 {
        return None;
    }
    if total == 1 {
        return Some(names.into_iter().next().unwrap_or_default());
    }
    let shown = names.len().min(3);
    let head = names[..shown].join(" · ");
    if names.len() > 3 {
        Some(format!("{head} +{} ({total} calls)", names.len() - 3))
    } else {
        Some(format!("{head} ({total} calls)"))
    }
}

fn read_prop(s: &str, mut i: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if !bytes.get(i).is_some_and(|&b| is_ident_start(b)) {
            return None;
        }
        let start = i;
        while i < bytes.len() && is_ident_continue(bytes[i]) {
            i += 1;
        }
        return Some((s[start..i].to_owned(), i));
    }
    if bytes.get(i) == Some(&b'[') {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let q = *bytes.get(i)?;
        if q != b'\'' && q != b'"' {
            return None;
        }
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != q && bytes[i] != b'\\' && bytes[i] != b'\n' {
            i += 1;
        }
        if bytes.get(i) != Some(&q) || i == start {
            return None;
        }
        let name = s[start..i].to_owned();
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b']') {
            return None;
        }
        return Some((name, i + 1));
    }
    None
}

fn next_non_ws(bytes: &[u8], mut i: usize) -> Option<u8> {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    bytes.get(i).copied()
}

fn skip_quoted(bytes: &[u8], start: usize) -> usize {
    let q = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == q {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn first_meaningful_line(body: &str) -> Option<String> {
    let mut in_block = false;
    for raw in body.lines() {
        let mut s = raw.trim();
        loop {
            if in_block {
                if let Some(end) = s.find("*/") {
                    s = s[end + 2..].trim_start();
                    in_block = false;
                    continue;
                }
                s = "";
                break;
            }
            if let Some(rest) = s.strip_prefix("/*") {
                if let Some(end) = rest.find("*/") {
                    s = rest[end + 2..].trim_start();
                    continue;
                }
                in_block = true;
                s = "";
                break;
            }
            break;
        }
        if s.is_empty() || s.starts_with("//") {
            continue;
        }
        if matches!(
            s,
            "'use strict';" | "\"use strict\";" | "'use strict'" | "\"use strict\""
        ) {
            continue;
        }
        if s.starts_with("import ") || s.starts_with("import{") {
            continue;
        }
        return Some(s.to_owned());
    }
    None
}
