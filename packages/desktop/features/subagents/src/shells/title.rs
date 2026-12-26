//! Compact single-line title extraction for background shells, skipping comments,
//! `export` / `set` / `cd` / env-assignment preambles, and outer shell wrappers.

use std::borrow::Cow;

const MAX_TITLE_CHARS: usize = 160;

/// Extracts the first meaningful command from `command` for the activity list row, skipping
/// comments, heredoc bodies, `export` / `set` / `cd` / env-assignment preambles, and outer
/// `sh -c` / `bash -lc` wrappers. Returns `None` when nothing readable remains.
pub(super) fn shell_title(command: &str) -> Option<String> {
    let unwrapped = unwrap_shell_wrapper(command.trim());
    let cleaned = strip_heredoc_bodies(unwrapped);
    let mut buf = String::new();
    let mut in_cont = false;
    for raw in cleaned.lines() {
        let trimmed = raw.trim();
        if !in_cont && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        if let Some(without_bs) = trimmed.strip_suffix('\\') {
            if !buf.is_empty() {
                buf.push(' ');
            }
            buf.push_str(without_bs.trim_end());
            in_cont = true;
            continue;
        }
        if !buf.is_empty() {
            buf.push(' ');
        }
        buf.push_str(trimmed);
        in_cont = false;
        if let Some(found) = first_meaningful_statement(&buf) {
            return Some(found);
        }
        buf.clear();
    }
    if !buf.is_empty() {
        return first_meaningful_statement(&buf);
    }
    None
}

fn unwrap_shell_wrapper(cmd: &str) -> &str {
    let mut rest = cmd;
    for bin in ["bash", "sh", "zsh"] {
        if let Some(after) = rest.strip_prefix(bin)
            && after.chars().next().is_some_and(char::is_whitespace)
        {
            rest = after.trim_start();
            for flag in ["-lc", "-cl", "-c"] {
                if let Some(after_flag) = rest.strip_prefix(flag)
                    && after_flag.chars().next().is_some_and(char::is_whitespace)
                {
                    let inner = after_flag.trim();
                    if inner.len() >= 2
                        && ((inner.starts_with('\'') && inner.ends_with('\''))
                            || (inner.starts_with('"') && inner.ends_with('"')))
                        && single_quoted_span(inner) == Some(inner.len())
                    {
                        return &inner[1..inner.len() - 1];
                    }
                    return cmd;
                }
            }
            return cmd;
        }
    }
    cmd
}

fn single_quoted_span(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let q = *bytes.first()?;
    if q != b'\'' && q != b'"' {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        if q == b'"' && bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == q {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn strip_heredoc_bodies(cmd: &str) -> Cow<'_, str> {
    if !cmd.contains("<<") {
        return Cow::Borrowed(cmd);
    }
    let mut out = String::with_capacity(cmd.len());
    let mut tag: Option<String> = None;
    for raw in cmd.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(t) = tag.as_deref() {
            if line.trim() == t {
                tag = None;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
        tag = find_heredoc_tag(line);
    }
    Cow::Owned(out)
}

fn find_heredoc_tag(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                i += single_quoted_span(&line[i..]).unwrap_or(bytes.len() - i);
                continue;
            }
            b'<' if bytes.get(i + 1) == Some(&b'<') => {
                // Skip `<<<` here-strings.
                if bytes.get(i + 2) == Some(&b'<') {
                    i += 3;
                    continue;
                }
                i += 2;
                if bytes.get(i) == Some(&b'-') {
                    i += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let q = bytes.get(i).copied().filter(|&b| b == b'\'' || b == b'"');
                if q.is_some() {
                    i += 1;
                }
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
                {
                    i += 1;
                }
                if i > start {
                    return Some(line[start..i].to_owned());
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn first_meaningful_statement(line: &str) -> Option<String> {
    for (start, end) in split_statement_ranges(line) {
        let raw = &line[start..end];
        let leading = raw.len() - raw.trim_start().len();
        let seg = raw.trim();
        if seg.is_empty() || seg.starts_with('#') {
            continue;
        }
        let after_env = strip_env_assignments(seg);
        if after_env.is_empty() {
            continue;
        }
        let head = after_env.split_whitespace().next().unwrap_or("");
        if is_preamble_builtin(head) {
            continue;
        }
        let offset = start + leading + (seg.len() - after_env.len());
        let collapsed = rune::text::collapse_whitespace(&line[offset..]);
        let trimmed = collapsed.trim();
        if !trimmed.is_empty() {
            return Some(truncate_chars(trimmed, MAX_TITLE_CHARS));
        }
    }
    None
}

fn split_statement_ranges(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q != b'\'' && b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => {
                i = (i + 2).min(bytes.len());
            }
            b'\'' | b'"' | b'`' => {
                quote = Some(b);
                i += 1;
            }
            b';' => {
                out.push((start, i));
                i += 1;
                start = i;
            }
            b'&' if bytes.get(i + 1) == Some(&b'&') => {
                out.push((start, i));
                i += 2;
                start = i;
            }
            b'|' if bytes.get(i + 1) == Some(&b'|') => {
                out.push((start, i));
                i += 2;
                start = i;
            }
            _ => i += 1,
        }
    }
    out.push((start, bytes.len()));
    out
}

fn strip_env_assignments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        let Some(next) = skip_one_assignment(s) else {
            return s;
        };
        s = next;
    }
}

fn skip_one_assignment(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    if bytes.get(i) != Some(&b'=') {
        return None;
    }
    i += 1;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        match bytes[i] {
            b'\'' | b'"' => {
                i += single_quoted_span(&s[i..]).unwrap_or(bytes.len() - i);
            }
            b'\\' => i = (i + 2).min(bytes.len()),
            _ => i += 1,
        }
    }
    Some(&s[i..])
}

fn is_preamble_builtin(word: &str) -> bool {
    matches!(
        word,
        "export"
            | "unset"
            | "set"
            | "shopt"
            | "local"
            | "declare"
            | "typeset"
            | "readonly"
            | "cd"
            | "pushd"
            | "popd"
            | "source"
            | "."
            | "umask"
            | "ulimit"
            | "alias"
            | "true"
            | ":"
    )
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut it = s.char_indices();
    if let Some((idx, _)) = it.nth(max.saturating_sub(1))
        && it.next().is_some()
    {
        let mut out = String::with_capacity(idx + '…'.len_utf8());
        out.push_str(&s[..idx]);
        out.push('…');
        out
    } else {
        s.to_owned()
    }
}
