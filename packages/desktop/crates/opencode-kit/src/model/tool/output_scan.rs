//! Single-pass output fact pre-extraction at scan/settle time so collapsed `execute`, `websearch`,
//! `script_notice`, and `projection::shape` (`sources_chip::hash_assistant_sources`) never
//! decompress [`super::ColdStr`] payloads.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Pre-extracted output summary facts stored inline in [`super::ToolSummary`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OutputFacts {
    /// Non-empty after stripping ANSI escapes and trimming whitespace, and not `"undefined"`.
    pub(crate) has_clean_output: bool,
    /// Contains at least one `http://` or `https://` URL (checked for outputs `<= 8192 B`).
    pub(crate) has_urls: bool,
    /// Matches the server's backgrounded `execute` placeholder (`Script <job_id> is still running;`).
    pub(crate) is_bg_placeholder: bool,
    pub(crate) wait_status_only: bool,
    pub(crate) job_error: bool,
    /// Number of `\n`-delimited lines in the cleaned, trimmed output (`0` when absent or omitted).
    pub(crate) clean_output_lines: u32,
    /// Non-zero structural hash of `## [title](url)` websearch result URLs (`0` when none).
    pub(crate) sources_hash: u64,
}

pub(crate) fn scan_output_facts(
    output: Option<&str>,
    job_id: Option<&str>,
    count_lines: bool,
) -> OutputFacts {
    let Some(raw) = output.filter(|s| !s.is_empty()) else {
        return OutputFacts::default();
    };
    let has_urls = raw.len() <= 8192 && has_url_in_output(raw);
    let sources_hash = websearch_sources_hash(raw);
    let cleaned = strip_ansi_cow(raw);
    let trimmed = cleaned.trim();
    let has_clean_output = !trimmed.is_empty() && trimmed != "undefined";
    let is_bg_placeholder = has_clean_output
        && job_id.is_some_and(|jid| !jid.is_empty() && is_bg_placeholder_str(jid, trimmed));
    let clean_output_lines = if has_clean_output && count_lines {
        count_clean_lines(trimmed)
    } else {
        0
    };
    OutputFacts {
        has_clean_output,
        has_urls,
        is_bg_placeholder,
        wait_status_only: wait_status_only(trimmed),
        job_error: trimmed.starts_with("Job ") && trimmed.split("\n\n").any(|part| {
            let Some((head, _)) = part.strip_prefix("Job ").and_then(|job| job.split_once("):\n")) else { return false };
            !head.contains('\n') && head.split_once(" (").is_some_and(|(_, status)| status == "error" || status.starts_with("error, took "))
        }),
        clean_output_lines,
        sources_hash,
    }
}

// `wait` consumes claimed results instead of sending a separate background notice
// (packages/core/src/tool/plugin/wait.ts). Only discard known bookkeeping sections.
// A worker may prepare the output before it knows the tool name.
fn wait_status_only(text: &str) -> bool {
    if !text.starts_with(['J', 'W', 'N', 'S']) { return false; }
    text.split("\n\n").all(|part| {
        if let Some(list) = part.strip_prefix("Still running:\n") {
            return list.lines().all(|line| line.starts_with("- "));
        }
        !part.contains('\n') && (matches!(part,
            "No background jobs are currently running." | "Wait ended early because a user message arrived.")
            || (part.starts_with("Wait timed out after ") && part.ends_with(" with no jobs finished."))
            || (part.starts_with("Job ") && part.ends_with("): its result arrives as a <background-result> message.")))
    })
}

fn is_bg_placeholder_str(job_id: &str, trimmed: &str) -> bool {
    trimmed
        .strip_prefix("Script ")
        .and_then(|r| r.strip_prefix(job_id))
        .is_some_and(|r| r.starts_with(" is still running;"))
}

fn count_clean_lines(s: &str) -> u32 {
    let bytes = s.as_bytes();
    let mut breaks = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                breaks += 1;
                i += 1;
            }
            b'\r' => {
                breaks += 1;
                i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            }
            _ => i += 1,
        }
    }
    breaks.saturating_add(1).min(u32::MAX as usize) as u32
}

fn strip_ansi_cow(text: &str) -> Cow<'_, str> {
    if !text.contains(['\u{1b}', '\u{9b}']) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['\u{1b}', '\u{9b}']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match escape_len(tail) {
            Some(n) => rest = &tail[n..],
            None => {
                let ch = tail.chars().next().map_or(1, char::len_utf8);
                out.push_str(&tail[..ch]);
                rest = &tail[ch..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn escape_len(s: &str) -> Option<usize> {
    if let Some(payload) = s.strip_prefix("\u{1b}]") {
        let stop = payload.find(['\u{7}', '\u{1b}', '\u{9c}']);
        let end = stop.and_then(|i| {
            let t = &payload[i..];
            if t.starts_with('\u{7}') {
                Some(i + 1)
            } else if t.starts_with("\u{1b}\\") {
                Some(i + 2)
            } else if t.starts_with('\u{9c}') {
                Some(i + '\u{9c}'.len_utf8())
            } else {
                None
            }
        });
        if let Some(end) = end {
            return Some(2 + end);
        }
    }
    let lead = s.chars().next()?.len_utf8();
    let b = &s.as_bytes()[lead..];
    let mut i = b.iter().take_while(|c| b"[]()#;?".contains(c)).count();
    let start = i;
    let digits = |from: usize| b[from..].iter().take(4).take_while(|c| c.is_ascii_digit()).count();
    let n = digits(i);
    if n > 0 {
        i += n;
        while i < b.len() && (b[i] == b';' || b[i] == b':') {
            i += 1;
            i += digits(i);
        }
    }
    let fin = |c: u8| {
        c.is_ascii_digit()
            || matches!(
                c,
                b'A'..=b'P'
                    | b'R'..=b'T'
                    | b'Z'
                    | b'c'
                    | b'f'..=b'n'
                    | b'q'..=b'u'
                    | b'y'
                    | b'='
                    | b'>'
                    | b'<'
                    | b'~'
            )
    };
    if b.get(i).is_some_and(|&c| fin(c)) {
        return Some(lead + i + 1);
    }
    (i > start && b[i - 1].is_ascii_digit()).then_some(lead + i)
}

fn url_stop(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '<' | '>'
                | '"'
                | '\''
                | '`'
                | '\u{00AB}'
                | '\u{00BB}'
                | '\u{2014}'
                | '\u{2018}'..='\u{201F}'
                | '\u{2026}'
                | '\u{2039}'
                | '\u{203A}'
                | '\u{3001}'
                | '\u{3002}'
                | '\u{3008}'..='\u{3011}'
                | '\u{3014}'..='\u{301F}'
                | '\u{FE50}'..='\u{FE6B}'
                | '\u{FF01}'..='\u{FF0F}'
                | '\u{FF1A}'..='\u{FF20}'
                | '\u{FF3B}'..='\u{FF40}'
                | '\u{FF5B}'..='\u{FF65}'
        )
}

fn trim_url_end(s: &str, scheme: usize) -> &str {
    let mut url = s;
    while url.len() > scheme {
        let Some(last) = url.chars().next_back() else { break };
        let drop = match last {
            ',' | '.' | ';' | ':' | '!' | '?' => true,
            ')' => {
                let body = &url[scheme..];
                body.bytes().filter(|&b| b == b')').count()
                    > body.bytes().filter(|&b| b == b'(').count()
            }
            ']' => {
                let body = &url[scheme..];
                body.bytes().filter(|&b| b == b']').count()
                    > body.bytes().filter(|&b| b == b'[').count()
            }
            _ => false,
        };
        if !drop {
            break;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
    url
}

fn has_url_in_output(text: &str) -> bool {
    let mut from = 0;
    while let Some(at) = text[from..].find("http").map(|i| from + i) {
        let tail = &text[at..];
        let scheme = if tail.starts_with("https://") {
            8
        } else if tail.starts_with("http://") {
            7
        } else {
            0
        };
        if scheme == 0 {
            from = at + 4;
            continue;
        }
        let end = tail.find(url_stop).unwrap_or(tail.len());
        let url = trim_url_end(&tail[..end], scheme);
        let rest = &url[scheme..];
        if !rest.is_empty() && !matches!(rest.as_bytes()[0], b'/' | b'?' | b'#' | b':') {
            return true;
        }
        from = at + end.max(scheme);
    }
    false
}

fn websearch_page_parts(url: &str) -> Option<(&str, &str, Option<&str>)> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = rest[..end].rsplit('@').next()?.split(':').next()?;
    if host.is_empty() {
        return None;
    }
    let tail = rest[end..].split('#').next().unwrap_or_default();
    let (path, query) = tail.split_once('?').map_or((tail, None), |(p, q)| (p, Some(q)));
    Some((host, path.trim_end_matches('/'), query))
}

/// Deterministic structural hash of `## [title](url)` websearch results matching
/// `session_view::sources_chip::hash_assistant_sources` (`0` when no headings are present).
fn websearch_sources_hash(text: &str) -> u64 {
    if !text.starts_with("## [") && !text.contains("\n## [") {
        return 0;
    }
    let mut h = DefaultHasher::new();
    let mut any = false;
    for line in text.split('\n') {
        if !line.starts_with("## [") || !line.ends_with(')') {
            continue;
        }
        let Some(split) = line.rfind("](").filter(|&i| i >= 4) else {
            continue;
        };
        any = true;
        let url = &line[split + 2..line.len() - 1];
        match websearch_page_parts(url) {
            Some((host, path, query)) => {
                true.hash(&mut h);
                host.len().hash(&mut h);
                for c in host.chars() {
                    for lc in c.to_lowercase() {
                        lc.hash(&mut h);
                    }
                }
                (path, query).hash(&mut h);
            }
            None => false.hash(&mut h),
        }
    }
    if any { h.finish().max(1) } else { 0 }
}
