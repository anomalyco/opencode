//! Logfmt-aware line redactor for plain-text `.log` files.
//!
//! Unescapes `key="quoted value"` tokens in linear time, redacts sensitive/content keys or
//! nested JSON payloads via [`Redactor::redact_json`] (catching `content`, `text`, `prompt`,
//! `body`, nested secrets, and double-escaped home paths), and re-escapes cleanly.

use serde_json::Value;

use super::{
    Redactor, is_session_id_words, next_char_len, secrets, sensitive_key_placeholder,
    split_key_words,
};

const MAX_INLINE_JSON_BYTES: usize = 256 * 1024;

#[inline]
fn is_logfmt_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

#[inline]
fn is_logfmt_key_before(b: u8) -> bool {
    b <= b' ' || matches!(b, b',' | b';' | b'{' | b'[' | b'(')
}

/// Redacts a plain-text `.log` payload, preserving multi-line PEM scrubbing and applying
/// logfmt-aware unescape -> JSON/string redaction -> re-escape per line.
pub(super) fn redact_text_log(redactor: &Redactor, input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let pem_scrubbed = secrets::scrub_pem_blocks(input);
    let mut out = String::with_capacity(pem_scrubbed.len());
    for chunk in pem_scrubbed.split_inclusive('\n') {
        let (line, nl) = match chunk.strip_suffix('\n') {
            Some(l) => (l, "\n"),
            None => (chunk, ""),
        };
        let (line, cr) = match line.strip_suffix('\r') {
            Some(l) => (l, "\r"),
            None => (line, ""),
        };
        redact_log_line(redactor, line, &mut out);
        out.push_str(cr);
        out.push_str(nl);
    }
    out
}

fn redact_log_line(redactor: &Redactor, line: &str, out: &mut String) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        out.push_str(line);
        return;
    }
    if trimmed.len() <= MAX_INLINE_JSON_BYTES
        && ((trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && let Ok(mut val) = serde_json::from_str::<Value>(trimmed)
    {
        redactor.redact_json(&mut val);
        if let Ok(serialized) = serde_json::to_string(&val) {
            out.push_str(&serialized);
            return;
        }
    }

    let bytes = line.as_bytes();
    let mut i = 0;
    let mut plain_from = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() && (i == 0 || is_logfmt_key_before(bytes[i - 1])) {
            match scan_logfmt_quoted(bytes, i) {
                QuoteScan::Matched(tok) => {
                    if plain_from < i {
                        out.push_str(&redactor.redact_str(&line[plain_from..i]));
                    }
                    let key = &line[tok.key_start..tok.key_end];
                    let raw_val = &line[tok.val_start..tok.val_end];
                    let unescaped = unescape_logfmt(raw_val);
                    let cleaned = redact_logfmt_value(redactor, key, &unescaped);
                    out.push_str(key);
                    out.push_str("=\"");
                    push_escaped_logfmt(&cleaned, out);
                    out.push('"');
                    i = tok.after_quote;
                    plain_from = i;
                    continue;
                }
                QuoteScan::Unterminated => break,
                QuoteScan::NotQuotedKey => {}
            }
        }
        i += next_char_len(bytes, i);
    }
    if plain_from < line.len() {
        out.push_str(&redactor.redact_str(&line[plain_from..]));
    }
}

struct LogfmtToken {
    key_start: usize,
    key_end: usize,
    val_start: usize,
    val_end: usize,
    after_quote: usize,
}

enum QuoteScan {
    NotQuotedKey,
    Matched(LogfmtToken),
    Unterminated,
}

fn scan_logfmt_quoted(bytes: &[u8], start: usize) -> QuoteScan {
    let mut key_end = start;
    let key_cap = (start + 128).min(bytes.len());
    while key_end < key_cap && is_logfmt_key_byte(bytes[key_end]) {
        key_end += 1;
    }
    if key_end == start || bytes.get(key_end) != Some(&b'=') || bytes.get(key_end + 1) != Some(&b'"') {
        return QuoteScan::NotQuotedKey;
    }
    let val_start = key_end + 2;
    let mut p = val_start;
    while p < bytes.len() {
        if bytes[p] == b'\\' && p + 1 < bytes.len() {
            p += 1 + next_char_len(bytes, p + 1);
            continue;
        }
        if bytes[p] == b'"' {
            return QuoteScan::Matched(LogfmtToken {
                key_start: start,
                key_end,
                val_start,
                val_end: p,
                after_quote: p + 1,
            });
        }
        p += next_char_len(bytes, p);
    }
    QuoteScan::Unterminated
}

fn redact_logfmt_value(redactor: &Redactor, key: &str, unescaped: &str) -> String {
    let words = split_key_words(key);
    let last = words.last().map_or("", String::as_str);

    // For payload/error/body/data keys carrying JSON (or prefixed JSON like `HTTP 400: {...}`),
    // parse and run `redact_json` so nested `content`/`text`/`prompt`/`body`/secrets/paths are
    // scrubbed while preserving error codes and non-sensitive structure.
    let is_json_container_key = matches!(
        last,
        "error" | "err" | "payload" | "body" | "data" | "response" | "event" | "detail" | "details"
            | "context" | "meta" | "msg" | "message"
    );

    if is_json_container_key
        && let Some(scrubbed) = try_redact_embedded_json(redactor, unescaped)
    {
        return scrubbed;
    }

    if is_session_id_words(&words) {
        return redactor.pseudonymize_session(unescaped);
    }

    if let Some(placeholder) = sensitive_key_placeholder(key, &Value::String(unescaped.to_owned()))
    {
        return placeholder.to_owned();
    }

    if let Some(scrubbed) = try_redact_embedded_json(redactor, unescaped) {
        return scrubbed;
    }

    redactor.redact_str(unescaped)
}

fn try_redact_embedded_json(redactor: &Redactor, text: &str) -> Option<String> {
    if text.len() > MAX_INLINE_JSON_BYTES {
        return None;
    }
    let trimmed = text.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if let Ok(mut val) = serde_json::from_str::<Value>(trimmed) {
            redactor.redact_json(&mut val);
            if let Ok(serialized) = serde_json::to_string(&val) {
                return Some(serialized);
            }
        }
        return None;
    }
    let open = text.find('{')?;
    let close = text.rfind('}')?;
    if close <= open {
        return None;
    }
    let mut val = serde_json::from_str::<Value>(&text[open..=close]).ok()?;
    redactor.redact_json(&mut val);
    let serialized = serde_json::to_string(&val).ok()?;
    let mut rebuilt = String::with_capacity(text.len());
    rebuilt.push_str(&redactor.redact_str(&text[..open]));
    rebuilt.push_str(&serialized);
    rebuilt.push_str(&redactor.redact_str(&text[close + 1..]));
    Some(rebuilt)
}

fn unescape_logfmt(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'"' => {
                    out.push('"');
                    i += 2;
                    continue;
                }
                b'\\' => {
                    out.push('\\');
                    i += 2;
                    continue;
                }
                b'/' => {
                    out.push('/');
                    i += 2;
                    continue;
                }
                b'n' => {
                    out.push('\n');
                    i += 2;
                    continue;
                }
                b'r' => {
                    out.push('\r');
                    i += 2;
                    continue;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        let step = next_char_len(bytes, i);
        out.push_str(&raw[i..i + step]);
        i += step;
    }
    out
}

fn push_escaped_logfmt(clean: &str, out: &mut String) {
    for ch in clean.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
}
