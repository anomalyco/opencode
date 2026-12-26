//! Summary titles for background Code Mode scripts and shells in the subagents popup,
//! skipping `// @input:` heredoc blocks, comments, `export` / `set` / `cd` preambles, and
//! summarizing script tool calls (`shell · read (2 calls)`).

/// Extracts a concise single-line title from a Code Mode script's `code`, returning `None`
/// when only `@input:` blocks, comments, or imports are present.
pub(super) fn script_code_label(code: &str) -> Option<String> {
    let lines: Vec<&str> = code.lines().map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let body = strip_input_blocks(&lines);
    if let Some(summary) = summarize_calls(&body) {
        return Some(truncate_chars(&summary, 120));
    }
    first_meaningful_line(&body).map(|line| truncate_chars(&line, 120))
}

/// Extracts the first meaningful command from a shell command string, skipping comments,
/// heredoc bodies, `export` / `set` / `cd` / env-assignment preambles, and outer `sh -c` /
/// `bash -lc` wrappers. Falls back to `"Shell"`.
pub(super) fn shell_label(command: &str) -> String {
    shell_command_label(command).unwrap_or_else(|| "Shell".to_owned())
}

fn shell_command_label(command: &str) -> Option<String> {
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
    let len = bytes.iter().take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$').count();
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
        if matches!(s, "'use strict';" | "\"use strict\";" | "'use strict'" | "\"use strict\"") {
            continue;
        }
        if s.starts_with("import ") || s.starts_with("import{") {
            continue;
        }
        return Some(s.to_owned());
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

fn strip_heredoc_bodies(cmd: &str) -> std::borrow::Cow<'_, str> {
    if !cmd.contains("<<") {
        return std::borrow::Cow::Borrowed(cmd);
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
    std::borrow::Cow::Owned(out)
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
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-') {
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
        let collapsed: String = line[offset..].split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            return Some(truncate_chars(&collapsed, 160));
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
            b'\\' => i = (i + 2).min(bytes.len()),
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
            b'\'' | b'"' => i += single_quoted_span(&s[i..]).unwrap_or(bytes.len() - i),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_skips_input_blocks_and_summarizes_calls() {
        let code = "\
// @input: leak <<'END'
export T=/private/var/folders/qb/lb3gt2zx0h
END
const out = await tools.shell({ command: inputs.leak });
await tools.read({ path: \"/tmp/out.log\" });";
        assert_eq!(script_code_label(code).as_deref(), Some("shell · read (2 calls)"));
    }

    #[test]
    fn script_skips_comments_and_handles_empty_input_only() {
        let commented = "// comment\nconst a = 1 + 2;";
        assert_eq!(script_code_label(commented).as_deref(), Some("const a = 1 + 2;"));
        let only_input = "// @input: x <<'END'\nhello\nEND\n// trailing comment";
        assert_eq!(script_code_label(only_input), None);
    }

    #[test]
    fn shell_skips_exports_and_preamble() {
        let cmd = "export T=/private/var/folders/qb/lb3gt2zx0h\nbun test packages/core/test/leak.test.ts";
        assert_eq!(shell_label(cmd), "bun test packages/core/test/leak.test.ts");
        let chained = "set -euo pipefail && cd /work && RUST_LOG=info cargo check -p opencode-desktop && echo ok";
        assert_eq!(shell_label(chained), "cargo check -p opencode-desktop && echo ok");
        let wrapped = "bash -lc 'export FOO=1; pytest -q'";
        assert_eq!(shell_label(wrapped), "pytest -q");
        assert_eq!(shell_label("# comment\nexport FOO=1"), "Shell");
    }
}
