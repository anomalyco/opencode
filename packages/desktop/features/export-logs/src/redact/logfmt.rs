//! Logfmt-aware line redactor for plain-text `.log` files.
//!
//! Unescapes `key="quoted value"` tokens in linear time, redacts sensitive/content keys or
//! nested JSON payloads via [`Redactor::redact_json`] (catching `content`, `text`, `prompt`,
//! `body`, nested secrets, and double-escaped home paths), and re-escapes cleanly.

use std::borrow::Cow;

use serde_json::Value;

use super::keys::KeyWords;
use super::{
    Redactor, is_session_id_words, next_char_len, secrets, sensitive_key_str_placeholder,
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
                        out.push_str(&redactor.redact_cow(&line[plain_from..i]));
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
                QuoteScan::NotQuotedKey(next) => {
                    i = next;
                    continue;
                }
            }
        }
        i += next_char_len(bytes, i);
    }
    if plain_from < line.len() {
        out.push_str(&redactor.redact_cow(&line[plain_from..]));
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
    NotQuotedKey(usize),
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
        return QuoteScan::NotQuotedKey(key_end);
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

fn redact_logfmt_value<'a>(redactor: &Redactor, key: &str, unescaped: &'a str) -> Cow<'a, str> {
    let words = KeyWords::parse(key);

    // For payload/error/body/data keys carrying JSON (or prefixed JSON like `HTTP 400: {...}`),
    // parse and run `redact_json` so nested `content`/`text`/`prompt`/`body`/secrets/paths are
    // scrubbed while preserving error codes and non-sensitive structure.
    let is_json_container_key = words.last_eq_any(&[
        "error", "err", "payload", "body", "data", "response", "event", "detail", "details",
        "context", "meta", "msg", "message",
    ]);

    if is_json_container_key
        && let Some(scrubbed) = try_redact_embedded_json(redactor, unescaped)
    {
        return Cow::Owned(scrubbed);
    }

    if is_session_id_words(&words) {
        return Cow::Owned(redactor.pseudonymize_session(unescaped));
    }

    if let Some(placeholder) = sensitive_key_str_placeholder(&words, unescaped) {
        return Cow::Borrowed(placeholder);
    }

    if words.last_eq_any(&["args", "argv"])
        && let Some(scrubbed) = try_redact_argv_json(redactor, unescaped)
    {
        return Cow::Owned(scrubbed);
    }

    if let Some(scrubbed) = try_redact_embedded_json(redactor, unescaped) {
        return Cow::Owned(scrubbed);
    }

    redactor.redact_cow(unescaped)
}

#[derive(Clone, Copy)]
enum ArgvState {
    Normal,
    NextCommand,
    NextPosixC,
    NextRedacted,
    RestCommand,
}

enum ArgvEffect {
    KeepFlag,
    Replace(Cow<'static, str>),
    RedactText,
}

/// Parses a JSON-encoded `args`/`argv` array string and scrubs shell-command and free-text/auth
/// CLI flag payloads in place before serializing it back to JSON.
pub(super) fn try_redact_argv_json(redactor: &Redactor, text: &str) -> Option<String> {
    if text.len() > MAX_INLINE_JSON_BYTES {
        return None;
    }
    let trimmed = text.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return None;
    }
    let Ok(Value::Array(mut items)) = serde_json::from_str::<Value>(trimmed) else {
        return None;
    };
    redact_argv_array(redactor, &mut items);
    serde_json::to_string(&Value::Array(items)).ok()
}

/// Scrubs shell-command, inline-eval, and free-text/auth payloads inside an `args`/`argv` JSON
/// array while running [`Redactor::redact_str`] on every remaining string element.
pub(super) fn redact_argv_array(redactor: &Redactor, items: &mut [Value]) {
    let mut state = ArgvState::Normal;
    for item in items {
        match item {
            Value::String(s) => match step_argv_state(&mut state, s) {
                ArgvEffect::KeepFlag => {}
                ArgvEffect::Replace(replacement) => *s = replacement.into_owned(),
                ArgvEffect::RedactText => {
                    if let Cow::Owned(cleaned) = redactor.redact_cow(s) {
                        *s = cleaned;
                    }
                }
            },
            other => match state {
                ArgvState::Normal => redactor.redact_json(other),
                ArgvState::NextCommand | ArgvState::NextPosixC => {
                    *other = Value::String("<REDACTED_COMMAND>".to_owned());
                    state = ArgvState::Normal;
                }
                ArgvState::NextRedacted => {
                    *other = Value::String("<REDACTED>".to_owned());
                    state = ArgvState::Normal;
                }
                ArgvState::RestCommand => {
                    *other = Value::String("<REDACTED_COMMAND>".to_owned());
                }
            },
        }
    }
}

fn step_argv_state(state: &mut ArgvState, token: &str) -> ArgvEffect {
    const PWSH_FLAGS: &[&str] = &["--command", "-encodedcommand", "-command", "-enc", "-ec"];
    const EVAL_INLINE_FLAGS: &[&str] = &["--eval", "--print"];
    const SECRET_INLINE_FLAGS: &[&str] = &[
        "--message",
        "--body",
        "--title",
        "--notes",
        "--prompt",
        "--system-prompt",
        "--append-system-prompt",
        "--header",
        "--user",
        "--data",
        "--data-raw",
        "--data-binary",
    ];

    match *state {
        ArgvState::RestCommand => return ArgvEffect::Replace(Cow::Borrowed("<REDACTED_COMMAND>")),
        ArgvState::NextCommand => {
            *state = ArgvState::Normal;
            return ArgvEffect::Replace(Cow::Borrowed("<REDACTED_COMMAND>"));
        }
        ArgvState::NextPosixC => {
            *state = ArgvState::Normal;
            return if is_benign_git_config_scalar(token) {
                ArgvEffect::RedactText
            } else {
                ArgvEffect::Replace(Cow::Borrowed("<REDACTED_COMMAND>"))
            };
        }
        ArgvState::NextRedacted => {
            *state = ArgvState::Normal;
            return ArgvEffect::Replace(Cow::Borrowed("<REDACTED>"));
        }
        ArgvState::Normal => {}
    }

    if token.eq_ignore_ascii_case("/c") || token.eq_ignore_ascii_case("/k") {
        *state = ArgvState::RestCommand;
        return ArgvEffect::KeepFlag;
    }
    if PWSH_FLAGS.iter().any(|f| token.eq_ignore_ascii_case(f)) {
        *state = ArgvState::NextCommand;
        return ArgvEffect::KeepFlag;
    }
    if let Some(replaced) = redact_inline_switch_ci(token, PWSH_FLAGS, "<REDACTED_COMMAND>") {
        return ArgvEffect::Replace(Cow::Owned(replaced));
    }
    if token == "-c" {
        *state = ArgvState::NextPosixC;
        return ArgvEffect::KeepFlag;
    }
    if matches!(token, "-lc" | "-ic" | "-ilc" | "-lic" | "-xc" | "-e" | "--eval" | "--print") {
        *state = ArgvState::NextCommand;
        return ArgvEffect::KeepFlag;
    }
    if let Some(replaced) = redact_inline_eq(token, EVAL_INLINE_FLAGS, "<REDACTED_COMMAND>") {
        return ArgvEffect::Replace(Cow::Owned(replaced));
    }
    if matches!(token, "-m" | "-H" | "-u" | "-d") || SECRET_INLINE_FLAGS.contains(&token) {
        *state = ArgvState::NextRedacted;
        return ArgvEffect::KeepFlag;
    }
    if let Some(replaced) = redact_inline_eq(token, SECRET_INLINE_FLAGS, "<REDACTED>") {
        return ArgvEffect::Replace(Cow::Owned(replaced));
    }
    ArgvEffect::RedactText
}

fn redact_inline_switch_ci(token: &str, flags: &[&str], placeholder: &str) -> Option<String> {
    let bytes = token.as_bytes();
    for &flag in flags {
        let fb = flag.as_bytes();
        if bytes.len() > fb.len()
            && bytes[..fb.len()].eq_ignore_ascii_case(fb)
            && matches!(bytes[fb.len()], b':' | b'=')
        {
            return Some(format!("{}{placeholder}", &token[..=fb.len()]));
        }
    }
    None
}

fn redact_inline_eq(token: &str, flags: &[&str], placeholder: &str) -> Option<String> {
    for &flag in flags {
        if let Some(rest) = token.strip_prefix(flag)
            && rest.starts_with('=')
        {
            return Some(format!("{flag}={placeholder}"));
        }
    }
    None
}

fn is_benign_git_config_scalar(token: &str) -> bool {
    let Some((key, val)) = token.split_once('=') else {
        return false;
    };
    let ok = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    (1..=32).contains(&key.len())
        && (1..=16).contains(&val.len())
        && key.bytes().all(ok)
        && val.bytes().all(ok)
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
    rebuilt.push_str(&redactor.redact_cow(&text[..open]));
    rebuilt.push_str(&serialized);
    rebuilt.push_str(&redactor.redact_cow(&text[close + 1..]));
    Some(rebuilt)
}

fn unescape_logfmt(raw: &str) -> Cow<'_, str> {
    if !raw.as_bytes().contains(&b'\\') {
        return Cow::Borrowed(raw);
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
    Cow::Owned(out)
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
