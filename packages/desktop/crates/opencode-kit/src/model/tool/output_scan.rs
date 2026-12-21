//! Single-pass output fact pre-extraction at scan/settle time so collapsed `execute`, `websearch`,
//! `script_notice`, and `projection::shape` (`sources_chip::hash_assistant_sources`) never
//! decompress [`super::ColdStr`] payloads.

use super::summary::WaitOutput;
use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Proof carried from an upstream pass (e.g. `fast_env::unescape_swar_into`) that a string is
/// pure ASCII with zero `0x1b` ESC, zero `b'\r'`, and exactly `lf_count` `b'\n'` bytes.
#[derive(Clone, Copy)]
pub(in crate::model) struct PlainAsciiScan {
    pub(in crate::model) lf_count: usize,
}

/// Pre-extracted output summary facts stored inline in [`super::ToolSummary`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OutputFacts {
    /// Non-empty after stripping ANSI escapes and trimming whitespace, and not `"undefined"`.
    pub(crate) has_clean_output: bool,
    /// Contains at least one `http://` or `https://` URL (checked for outputs `<= 8192 B`).
    pub(crate) has_urls: bool,
    /// Matches the server's backgrounded `execute` placeholder (`Script <job_id> is still running;`).
    pub(crate) is_bg_placeholder: bool,
    pub(crate) wait: WaitOutput,
    /// Number of `\n`-delimited lines in the cleaned, trimmed output (`0` when absent or omitted).
    pub(crate) clean_output_lines: u32,
    /// Non-zero structural hash of `## [title](url)` websearch result URLs (`0` when none).
    pub(crate) sources_hash: u64,
}

pub(super) fn scan_output_facts(
    tool_name: &str,
    output: Option<&str>,
    job_id: Option<&str>,
    count_lines: bool,
    pre: Option<PlainAsciiScan>,
) -> OutputFacts {
    let Some(raw) = output.filter(|s| !s.is_empty()) else {
        return OutputFacts::default();
    };
    let has_urls = raw.len() <= 8192 && has_url_in_output(raw);
    let want_sources = tool_name.is_empty() || tool_name == "websearch";
    let want_wait = tool_name.is_empty() || tool_name == "wait";
    let sources_hash = if want_sources { websearch_sources_hash(raw) } else { 0 };
    // Neither ESC (0x1b) nor C1 CSI (U+009B) is Unicode whitespace, so trimming before scanning
    // preserves all ANSI introducers and lets the common ANSI/CR-free path scan `raw` once.
    let (cleaned, fused_lines) = if let Some(pre) = pre {
        debug_assert!(
            raw.is_ascii()
                && !raw.as_bytes().contains(&0x1b)
                && !raw.as_bytes().contains(&b'\r')
                && raw.bytes().filter(|&b| b == b'\n').count() == pre.lf_count
        );
        let after_lead = raw.trim_start();
        let trimmed = after_lead.trim_end();
        let lines = if count_lines {
            let lead_lf = raw.as_bytes()[..raw.len() - after_lead.len()].iter().filter(|&&b| b == b'\n').count();
            let trail_lf = after_lead.as_bytes()[trimmed.len()..].iter().filter(|&&b| b == b'\n').count();
            let breaks = pre.lf_count.saturating_sub(lead_lf + trail_lf);
            Some(breaks.saturating_add(1).min(u32::MAX as usize) as u32)
        } else {
            None
        };
        (Cow::Borrowed(trimmed), lines)
    } else if count_lines {
        let raw_trimmed = raw.trim();
        if let Some(breaks) = scan_no_ansi_lf_if_no_cr(raw_trimmed.as_bytes()) {
            (Cow::Borrowed(raw_trimmed), Some(breaks.saturating_add(1).min(u32::MAX as usize) as u32))
        } else {
            (strip_ansi_cow(raw), None)
        }
    } else {
        (strip_ansi_cow(raw), None)
    };
    let trimmed = if pre.is_some() || fused_lines.is_some() { &*cleaned } else { cleaned.trim() };
    let has_clean_output = !trimmed.is_empty() && trimmed != "undefined";
    let is_bg_placeholder = has_clean_output
        && job_id.is_some_and(|jid| !jid.is_empty() && is_bg_placeholder_str(jid, trimmed));
    let clean_output_lines = if has_clean_output && count_lines {
        fused_lines.unwrap_or_else(|| count_clean_lines(trimmed))
    } else {
        0
    };
    OutputFacts {
        has_clean_output,
        has_urls,
        is_bg_placeholder,
        wait: if has_clean_output && want_wait { wait_output(trimmed) } else { WaitOutput::StatusOnly },
        clean_output_lines,
        sources_hash,
    }
}

// A wait claims its results instead of delivering separate notices (core/src/tool/plugin/wait.ts).
// Discard only known bookkeeping. A prepared finish can arrive before we know the tool name.
fn wait_output(text: &str) -> WaitOutput {
    use WaitOutput::{FailedResult, Result, StatusOnly};
    if !text.starts_with(['J', 'W', 'N', 'S']) { return Result; }
    let text = text.strip_prefix("Wait ended early because a user message arrived.").unwrap_or(text).trim_start();
    if text.is_empty() || text == "No background jobs are currently running." { return StatusOnly; }
    let jobs = text.rsplit_once("\n\nStill running:\n").map_or(text, |(jobs, _)| jobs);
    if (jobs.starts_with("Still running:\n") && jobs.lines().skip(1).all(|s| s.starts_with("- ")))
        || (jobs.starts_with("Wait timed out after ") && jobs.ends_with(" with no jobs finished."))
    {
        return StatusOnly;
    }
    let Some(jobs) = jobs.strip_prefix("Job ") else { return Result };
    let mut outcome = StatusOnly;
    for job in jobs.split("\n\nJob ") {
        if !job.contains('\n') && job.ends_with("): its result arrives as a <background-result> message.") {
            continue;
        }
        outcome = Result;
        let Some((header, body)) = job.split_once("):\n") else { continue };
        let Some((id, status)) = header.split_once(" (") else { continue };
        let state = status.split_once(", took ").map_or(status, |(state, _)| state);
        if state == "error" || (state == "completed" && id.starts_with("sh_") && shell_failed(body)) {
            return FailedResult;
        }
    }
    outcome
}

// Background shell jobs complete even on failure; the final notice carries the exit code.
fn shell_failed(body: &str) -> bool {
    let last = body.trim_end().rsplit("\n\n").next().unwrap_or_default();
    if last.starts_with("Command timed out") && last.contains("\nExit code: ") { return true; }
    let Some(code) = last.strip_prefix("Exit code: ") else { return false };
    code == "unknown" || code.split_ascii_whitespace().next().is_some_and(|s| s.parse::<i32>().is_ok_and(|n| n != 0))
}

fn is_bg_placeholder_str(job_id: &str, trimmed: &str) -> bool {
    trimmed
        .strip_prefix("Script ")
        .and_then(|r| r.strip_prefix(job_id))
        .is_some_and(|r| r.starts_with(" is still running;"))
}

/// Single-pass branchless `b'\n'` count over 240-byte chunks (`240 <= u8::MAX`), returning `None`
/// on any `0x1b`, `0x9b` (`(b & 0x7f) == 0x1b`, conservatively treating non-CSI `0x9b` UTF-8
/// continuation bytes via fallback), or `b'\r'` so the caller uses full ANSI/CRLF handling.
fn scan_no_ansi_lf_if_no_cr(bytes: &[u8]) -> Option<usize> {
    let mut total = 0usize;
    let (chunks, rem) = bytes.as_chunks::<240>();
    for chunk in chunks {
        let mut lf = 0u8;
        let mut special = 0u8;
        for &b in chunk {
            lf += u8::from(b == b'\n');
            special |= u8::from((b & 0x7f) == 0x1b || b == b'\r');
        }
        if special != 0 { return None; }
        total += usize::from(lf);
    }
    let mut lf = 0u8;
    let mut special = 0u8;
    for &b in rem {
        lf += u8::from(b == b'\n');
        special |= u8::from((b & 0x7f) == 0x1b || b == b'\r');
    }
    if special != 0 { return None; }
    Some(total + usize::from(lf))
}

/// Counts `b'\n'` bytes in one branchless pass over 240-byte chunks (`240 <= u8::MAX`, so the
/// scalar `u8` accumulator cannot overflow and auto-vectorizes with contiguous SIMD loads instead
/// of strided lane gathers), returning `None` if any `b'\r'` appears to collapse `\r\n` pairs.
fn count_lf_if_no_cr(bytes: &[u8]) -> Option<usize> {
    let mut total = 0usize;
    for chunk in bytes.chunks(240) {
        let mut lf = 0u8;
        let mut cr = 0u8;
        for &b in chunk {
            lf += u8::from(b == b'\n');
            cr |= u8::from(b == b'\r');
        }
        if cr != 0 {
            return None;
        }
        total += usize::from(lf);
    }
    Some(total)
}

fn count_clean_lines(s: &str) -> u32 {
    let bytes = s.as_bytes();
    if let Some(breaks) = count_lf_if_no_cr(bytes) {
        return breaks.saturating_add(1).min(u32::MAX as usize) as u32;
    }
    let mut breaks = 0usize;
    let mut i = 0;
    while let Some(off) = memchr::memchr2(b'\n', b'\r', &bytes[i..]) {
        let at = i + off;
        breaks += 1;
        i = at + if bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n') { 2 } else { 1 };
    }
    breaks.saturating_add(1).min(u32::MAX as usize) as u32
}

/// Finds the byte index of the first ASCII ESC (`\u{1b}`) or UTF-8 C1 CSI (`\u{9b}` = `0xC2 0x9B`).
#[inline]
fn find_ansi(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut pos = 0;
    while let Some(off) = memchr::memchr2(0x1b, 0x9b, &bytes[pos..]) {
        let i = pos + off;
        if bytes[i] == 0x1b {
            return Some(i);
        }
        if i > 0 && bytes[i - 1] == 0xc2 {
            return Some(i - 1);
        }
        pos = i + 1;
    }
    None
}

pub(super) fn strip_ansi_cow(text: &str) -> Cow<'_, str> {
    let Some(first) = find_ansi(text) else {
        return Cow::Borrowed(text);
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..first]);
    let mut rest = &text[first..];
    loop {
        match escape_len(rest) {
            Some(n) => rest = &rest[n..],
            None => {
                let ch = rest.chars().next().map_or(1, char::len_utf8);
                out.push_str(&rest[..ch]);
                rest = &rest[ch..];
            }
        }
        let Some(at) = find_ansi(rest) else {
            break;
        };
        out.push_str(&rest[..at]);
        rest = &rest[at..];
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
    while let Some(at) = memchr::memmem::find(&text.as_bytes()[from..], b"http").map(|i| from + i) {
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
    if !text.starts_with("## [") && memchr::memmem::find(text.as_bytes(), b"\n## [").is_none() {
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
