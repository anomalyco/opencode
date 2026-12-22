//! Central export-time anonymizer and secret scrubber for `Export Logs`.
//!
//! Every text log, JSONL file, structured diagnostic JSON, and manifest path passes through
//! [`Redactor`] before bytes enter the `.zip` archive. Pure-Rust linear byte/ASCII scanning:
//! zero regex dependencies, zero ReDoS surface, zero `unsafe`, and UTF-8 boundary safe.

mod logfmt;
mod network;
mod paths;
mod secrets;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use serde_json::{Map, Value};

/// Maximum single JSONL line size parsed as JSON before failing closed.
const MAX_JSONL_LINE_BYTES: usize = 512 * 1024;
const UNPARSEABLE_JSONL_PLACEHOLDER: &str = "{\"_redacted\":\"unparseable_jsonl_line\"}";
/// Maximum distinct session IDs tracked per export before collapsing to `<SESSION_OVERFLOW>`.
const MAX_SESSION_PSEUDONYMS: usize = 4096;
/// Maximum raw session ID byte length retained in the pseudonym map.
const MAX_SESSION_ID_BYTES: usize = 256;

/// Deterministic export-time scrubber configured with the current user's home directory.
pub(super) struct Redactor {
    /// Home path variants ordered longest-first (raw, slash/backslash, JSON-escaped,
    /// double-escaped logfmt-JSON, percent-encoded).
    home_variants: Vec<String>,
    /// Stable per-export `raw session ID -> <SESSION_NNN>` mapping so sessions stay correlatable
    /// across log lines and JSON files without leaking real IDs.
    sessions: RefCell<HashMap<String, String>>,
}

impl Redactor {
    /// Builds a [`Redactor`] seeded with the current OS home directory.
    pub(super) fn new(home: &str) -> Self {
        let trimmed = home.trim_end_matches(['/', '\\']);
        let mut variants = Vec::new();
        if trimmed.len() >= 3 {
            let fwd = trimmed.replace('\\', "/");
            let back = trimmed.replace('/', "\\");
            let back_escaped = back.replace('\\', "\\\\");
            let back_double_escaped = back.replace('\\', "\\\\\\\\");
            push_unique(&mut variants, back_double_escaped);
            push_unique(&mut variants, back_escaped);
            push_unique(&mut variants, back.clone());
            push_unique(&mut variants, fwd.replace(' ', "%20"));
            push_unique(&mut variants, fwd.clone());
            push_unique(&mut variants, percent_encode_path(&fwd));
            push_unique(&mut variants, percent_encode_path(&back));
            variants.sort_by(|a, b| b.len().cmp(&a.len()));
        }
        Self { home_variants: variants, sessions: RefCell::new(HashMap::new()) }
    }

    /// Maps a raw session ID to a stable per-export pseudonym (`<SESSION_001>`, `<SESSION_002>`,
    /// ...). Benign scalar literals and already-pseudonymized tags pass through unchanged.
    pub(super) fn pseudonymize_session(&self, raw: &str) -> String {
        if raw.is_empty()
            || raw == "<REDACTED>"
            || raw.starts_with("<SESSION_")
            || raw.eq_ignore_ascii_case("null")
            || raw.eq_ignore_ascii_case("none")
            || raw.eq_ignore_ascii_case("true")
            || raw.eq_ignore_ascii_case("false")
        {
            return raw.to_owned();
        }
        if raw.len() > MAX_SESSION_ID_BYTES {
            return "<REDACTED>".to_owned();
        }
        let mut map = self.sessions.borrow_mut();
        if let Some(existing) = map.get(raw) {
            return existing.clone();
        }
        if map.len() >= MAX_SESSION_PSEUDONYMS {
            return "<SESSION_OVERFLOW>".to_owned();
        }
        let idx = map.len() + 1;
        let tag = format!("<SESSION_{idx:03}>");
        map.insert(raw.to_owned(), tag.clone());
        tag
    }

    /// Formats `path` with the user's home directory and any OS username segments anonymized.
    pub(super) fn redact_path(&self, path: &Path) -> String {
        self.redact_str(&path.to_string_lossy())
    }

    /// Runs the full ordered scrubbing pipeline over arbitrary UTF-8 text, returning
    /// `Cow::Borrowed` when unchanged and eliminating the 9 redundant per-pass output `String`
    /// buffers. Pre-existing internal helper allocations (such as loopback-URL formatting in
    /// `paths::scrub_urls_and_git` and key splitting via `split_key_words`) are unchanged.
    pub(super) fn redact_cow<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if input.is_empty() {
            return Cow::Borrowed(input);
        }
        macro_rules! step {
            ($cur:expr, $s:ident => $body:expr) => {
                match $cur {
                    Cow::Borrowed($s) => $body,
                    Cow::Owned(owned) => {
                        let next = match {
                            let $s: &str = &owned;
                            $body
                        } {
                            Cow::Owned(n) => Some(n),
                            Cow::Borrowed(_) => None,
                        };
                        Cow::Owned(next.unwrap_or(owned))
                    }
                }
            };
        }
        let s = secrets::scrub_pem_blocks(input);
        let s = step!(s, t => self.scrub_home_paths(t));
        let s = step!(s, t => paths::scrub_generic_user_paths(t));
        let s = step!(s, t => paths::scrub_urls_and_git(t));
        let s = step!(s, t => paths::scrub_non_home_paths(t));
        let s = step!(
            s,
            t => secrets::scrub_headers_and_kv(t, |raw| self.pseudonymize_session(raw))
        );
        let s = step!(s, t => secrets::scrub_bare_pids(t));
        let s = step!(s, t => secrets::scrub_known_tokens(t));
        step!(s, t => network::scrub_network_and_emails(t))
    }

    /// Runs the full ordered scrubbing pipeline over arbitrary UTF-8 text.
    pub(super) fn redact_str(&self, input: &str) -> String {
        self.redact_cow(input).into_owned()
    }

    /// Recursively scrubs every string value, object key, and sensitive-key value at any depth in
    /// a JSON tree.
    pub(super) fn redact_json(&self, value: &mut Value) {
        match value {
            Value::String(s) => {
                if let Cow::Owned(cleaned) = self.redact_cow(s) {
                    *s = cleaned;
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.redact_json(item);
                }
            }
            Value::Object(map) => {
                let mut split = None;
                for (idx, (k, v)) in map.iter_mut().enumerate() {
                    match self.redact_cow(k) {
                        Cow::Borrowed(_) => self.redact_json_entry(k, v),
                        Cow::Owned(first_clean_key) => {
                            split = Some((idx, first_clean_key));
                            break;
                        }
                    }
                }
                if let Some((split_idx, first_clean_key)) = split {
                    let old = std::mem::take(map);
                    let mut rebuilt = Map::with_capacity(old.len());
                    let mut iter = old.into_iter();
                    for (k, v) in iter.by_ref().take(split_idx) {
                        rebuilt.insert(k, v);
                    }
                    if let Some((_, mut v)) = iter.next() {
                        self.redact_json_entry(&first_clean_key, &mut v);
                        rebuilt.insert(first_clean_key, v);
                    }
                    for (k, mut v) in iter {
                        let replaced = match self.redact_cow(&k) {
                            Cow::Borrowed(_) => None,
                            Cow::Owned(cleaned) => Some(cleaned),
                        };
                        let clean_key = replaced.unwrap_or(k);
                        self.redact_json_entry(&clean_key, &mut v);
                        rebuilt.insert(clean_key, v);
                    }
                    *map = rebuilt;
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    fn redact_json_entry(&self, clean_key: &str, v: &mut Value) {
        if let Value::String(raw) = v
            && is_session_id_words(&split_key_words(clean_key))
        {
            let tag = self.pseudonymize_session(raw);
            if tag != *raw {
                *raw = tag;
            }
        } else if let Value::String(raw) = v
            && matches!(clean_key, "installedVersion" | "servedVersion")
            && is_four_part_engine_version(raw)
        {
            // Preserve 4-part CEF/engine versions (e.g. "158.0.7.64") from `match_ipv4`.
        } else if let Some(placeholder) = sensitive_key_placeholder(clean_key, v) {
            *v = Value::String(placeholder.to_owned());
        } else if let Value::Array(items) = v
            && is_argv_key(clean_key)
        {
            logfmt::redact_argv_array(self, items);
        } else if let Value::String(raw) = v
            && is_argv_key(clean_key)
            && let Some(scrubbed) = logfmt::try_redact_argv_json(self, raw)
        {
            *raw = scrubbed;
        } else {
            self.redact_json(v);
        }
    }

    /// Redacts a raw log file read from disk before archiving.
    ///
    /// Returns `None` if the payload looks binary (contains a NUL byte in the first 8 KiB) so
    /// unredacted binary dumps never bypass the text scrubber.
    pub(super) fn redact_log_file(
        &self,
        zip_name: &str,
        raw: &[u8],
        was_truncated: bool,
    ) -> Option<Vec<u8>> {
        let probe_len = raw.len().min(8 * 1024);
        if raw[..probe_len].contains(&0) {
            return None;
        }
        let browser_page = is_browser_page_log(zip_name);
        let browser_tunnel = is_browser_tunnel_log(zip_name);
        let jsonl = browser_page || browser_tunnel || is_jsonl_log(zip_name);

        let mut slice = raw;
        if was_truncated {
            while let Some(&b) = slice.first()
                && (b & 0xC0) == 0x80
            {
                slice = &slice[1..];
            }
            if jsonl {
                if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
                    slice = &slice[nl + 1..];
                } else {
                    return Some(format!("{UNPARSEABLE_JSONL_PLACEHOLDER}\n").into_bytes());
                }
            } else {
                let scan = slice.len().min(64 * 1024);
                if let Some(nl) = slice[..scan].iter().position(|&b| b == b'\n') {
                    slice = &slice[nl + 1..];
                }
            }
        }
        let text = String::from_utf8_lossy(slice);
        let cleaned = if browser_page {
            self.redact_jsonl_lines(&text, Some(true))
        } else if browser_tunnel {
            self.redact_jsonl_lines(&text, Some(false))
        } else if jsonl {
            self.redact_jsonl_lines(&text, None)
        } else {
            logfmt::redact_text_log(self, &text)
        };
        Some(cleaned.into_bytes())
    }

    fn redact_jsonl_lines(&self, text: &str, browser_page_log: Option<bool>) -> String {
        let mut out = String::with_capacity(text.len());
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if line.len() <= MAX_JSONL_LINE_BYTES
                && let Ok(mut val) = serde_json::from_str::<Value>(line)
            {
                if let Some(page_log) = browser_page_log {
                    scrub_browser_value(&mut val, page_log);
                }
                self.redact_json(&mut val);
                if let Ok(serialized) = serde_json::to_string(&val) {
                    out.push_str(&serialized);
                    out.push('\n');
                    continue;
                }
            }
            out.push_str(UNPARSEABLE_JSONL_PLACEHOLDER);
            out.push('\n');
        }
        out
    }

    fn scrub_home_paths<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if self.home_variants.is_empty() {
            return Cow::Borrowed(input);
        }
        let bytes = input.as_bytes();
        let mut out = None;
        let mut i = 0;
        let mut copy_from = 0;
        while i < bytes.len() {
            let mut matched = None;
            for v in &self.home_variants {
                let vb = v.as_bytes();
                if i + vb.len() <= bytes.len()
                    && bytes[i..i + vb.len()].eq_ignore_ascii_case(vb)
                    && is_path_end_boundary(bytes, i + vb.len())
                {
                    matched = Some(vb.len());
                    break;
                }
            }
            if let Some(len) = matched {
                push_replacement(&mut out, input, copy_from, i, "<HOME>");
                i += len;
                copy_from = i;
            } else {
                i += next_char_len(bytes, i);
            }
        }
        finish_cow(out, input, copy_from)
    }
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !item.is_empty() && !list.iter().any(|existing| existing.eq_ignore_ascii_case(&item)) {
        list.push(item);
    }
}

fn percent_encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        match b {
            b'/' => out.push_str("%2F"),
            b'\\' => out.push_str("%5C"),
            b':' => out.push_str("%3A"),
            b' ' => out.push_str("%20"),
            0x21..=0x7E => out.push(b as char),
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

fn is_browser_page_log(zip_name: &str) -> bool {
    zip_name == "desktop/browser-page.log" || zip_name == "desktop/browser-page.prev.log"
}

fn is_browser_tunnel_log(zip_name: &str) -> bool {
    zip_name == "desktop/browser-tunnel.log" || zip_name == "desktop/browser-tunnel.prev.log"
}

fn is_jsonl_log(zip_name: &str) -> bool {
    let bytes = zip_name.as_bytes();
    bytes.len() > 6 && bytes[bytes.len() - 6..].eq_ignore_ascii_case(b".jsonl")
}

/// Recursively scrubs browser JSONL records (including nested `data` objects and arrays).
fn scrub_browser_value(value: &mut Value, page_log: bool) {
    match value {
        Value::Array(items) => {
            for item in items {
                scrub_browser_value(item, page_log);
            }
        }
        Value::Object(obj) => {
            if page_log {
                obj.retain(|k, _| {
                    !k.eq_ignore_ascii_case("title") && !k.eq_ignore_ascii_case("headers")
                });
                for (k, v) in obj.iter_mut() {
                    if k.eq_ignore_ascii_case("origin") {
                        if !v.is_null() {
                            *v = Value::String("<origin>".into());
                        }
                    } else if k.eq_ignore_ascii_case("url")
                        || k.eq_ignore_ascii_case("target")
                        || k.eq_ignore_ascii_case("href")
                    {
                        if !v.is_null() {
                            *v = Value::String("<redacted-url>".into());
                        }
                    } else {
                        scrub_browser_value(v, page_log);
                    }
                }
            } else {
                let is_repeated = obj.get("event").and_then(Value::as_str) == Some("repeated");
                for (k, v) in obj.iter_mut() {
                    if is_repeated && k == "key" {
                        if let Value::String(s) = v {
                            *s = scrub_tunnel_dedupe_key(s);
                        }
                    } else if k.eq_ignore_ascii_case("origin") {
                        if !v.is_null() {
                            *v = Value::String("<origin>".into());
                        }
                    } else if k.eq_ignore_ascii_case("url") || k.eq_ignore_ascii_case("href") {
                        if !v.is_null() {
                            *v = Value::String("<redacted-url>".into());
                        }
                    } else if k.eq_ignore_ascii_case("server")
                        || k.eq_ignore_ascii_case("host")
                        || k.eq_ignore_ascii_case("hostname")
                        || k.eq_ignore_ascii_case("target")
                    {
                        if !v.is_null() {
                            *v = Value::String("<redacted-host>".into());
                        }
                    } else {
                        scrub_browser_value(v, page_log);
                    }
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// Strips the embedded host segment from tunnel dedupe keys (`reject:status:cause:mode:host:port`
/// and `reset:code:host:port`) while keeping status/cause/mode/port diagnostics.
fn scrub_tunnel_dedupe_key(key: &str) -> String {
    let parts: Vec<&str> = key.split(':').collect();
    if parts.first() == Some(&"reject") && parts.len() >= 6 {
        let port = *parts.last().unwrap_or(&"");
        let head = parts[..4].join(":");
        return format!("{head}:<redacted-host>:{port}");
    }
    if parts.first() == Some(&"reset") && parts.len() >= 4 {
        let port = *parts.last().unwrap_or(&"");
        let head = parts[..2].join(":");
        return format!("{head}:<redacted-host>:{port}");
    }
    key.to_owned()
}

fn is_argv_key(key: &str) -> bool {
    split_key_words(key).last().is_some_and(|w| matches!(w.as_str(), "args" | "argv"))
}

/// Returns `true` for strict 4-part decimal browser/engine versions (`0..=9999` per segment, no
/// leading zeros except `"0"`) while rejecting RFC-1918, CGNAT, and link-local IPv4 ranges.
fn is_four_part_engine_version(raw: &str) -> bool {
    let mut parts = [0u16; 4];
    let mut count = 0usize;
    for seg in raw.split('.') {
        if count >= 4
            || seg.is_empty()
            || seg.len() > 4
            || (seg.len() > 1 && seg.starts_with('0'))
            || !seg.bytes().all(|b| b.is_ascii_digit())
        {
            return false;
        }
        let Ok(val) = seg.parse::<u16>() else {
            return false;
        };
        parts[count] = val;
        count += 1;
    }
    if count != 4 {
        return false;
    }
    let [a, b, c, d] = parts;
    if a <= 255 && b <= 255 && c <= 255 && d <= 255 {
        let is_private_or_reserved = a == 10
            || (a == 172 && (16..=31).contains(&b))
            || (a == 192 && b == 168)
            || (a == 100 && (64..=127).contains(&b))
            || (a == 169 && b == 254);
        if is_private_or_reserved {
            return false;
        }
    }
    true
}

/// Returns `true` when `value` is a non-empty JSON object containing strictly numeric/bool/null
/// counters (e.g. `"tokens": { "input": 120, "output": 45 }`) with no nested PID keys.
fn is_numeric_counts_tree(value: &Value, depth: u8) -> bool {
    if depth > 4 {
        return false;
    }
    let Some(map) = value.as_object() else {
        return false;
    };
    if map.is_empty() {
        return false;
    }
    map.iter().all(|(k, v)| {
        let words = split_key_words(k);
        if words.last().map_or("", String::as_str) == "pid"
            || k.eq_ignore_ascii_case("mainpid")
        {
            return false;
        }
        match v {
            Value::Number(_) | Value::Bool(_) | Value::Null => true,
            Value::Object(_) => is_numeric_counts_tree(v, depth + 1),
            Value::String(_) | Value::Array(_) => false,
        }
    })
}

pub(super) fn looks_like_fs_path(s: &str) -> bool {
    let t = s.trim();
    if t.starts_with('/')
        || t.starts_with('\\')
        || t.starts_with("~/")
        || t.starts_with("~\\")
        || t.starts_with("<HOME>")
        || t.starts_with("<USER>")
    {
        return true;
    }
    let b = t.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b[2], b'\\' | b'/')
}

/// Returns `true` when split key words identify a session ID (`sessionID`, `session_id`,
/// `parentSessionID`, etc.) rather than a session credential/token/cookie.
pub(super) fn is_session_id_words(words: &[String]) -> bool {
    let Some(last) = words.last().map(String::as_str) else {
        return false;
    };
    if last != "id" || words.len() < 2 || words[words.len() - 2] != "session" {
        return false;
    }
    !words.iter().any(|w| {
        matches!(
            w.as_str(),
            "secret"
                | "secrets"
                | "token"
                | "tokens"
                | "key"
                | "password"
                | "passwd"
                | "cookie"
                | "cookies"
                | "auth"
                | "authorization"
                | "credential"
                | "credentials"
                | "jwt"
                | "bearer"
        )
    })
}

/// Returns a redaction placeholder when a JSON object key matches a sensitive secret, header,
/// environment, prompt/content/body/text, or network/PII pattern (case-insensitive, any nesting
/// depth). Never replaces `Value::Bool` or `Value::Number` except strictly for PID keys.
pub(super) fn sensitive_key_placeholder(key: &str, value: &Value) -> Option<&'static str> {
    if value.is_null() || value.is_boolean() {
        return None;
    }
    let compact: String = key
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| b.to_ascii_lowercase() as char)
        .collect();
    if compact.is_empty() {
        return None;
    }
    let words = split_key_words(key);
    let last = words.last().map_or("", String::as_str);
    let is_pid_key = matches!(compact.as_str(), "pid" | "mainpid") || last == "pid";
    if value.is_number() {
        return is_pid_key.then_some("<REDACTED>");
    }
    if (matches!(compact.as_str(), "tokens" | "sessions")
        || matches!(last, "tokens" | "sessions"))
        && is_numeric_counts_tree(value, 0)
    {
        return None;
    }

    let is_credential_word = words.iter().any(|w| {
        matches!(
            w.as_str(),
            "password"
                | "passwd"
                | "passphrase"
                | "secret"
                | "secrets"
                | "token"
                | "tokens"
                | "apikey"
                | "auth"
                | "authorization"
                | "cookie"
                | "cookies"
                | "session"
                | "sessions"
                | "credential"
                | "credentials"
                | "refresh"
                | "bearer"
                | "jwt"
        )
    });
    if is_credential_word
        || compact.contains("apikey")
        || compact.contains("privatekey")
        || compact.contains("accesskey")
        || compact.contains("secretkey")
        || compact.contains("signingkey")
        || compact.contains("setcookie")
        || compact.contains("password")
        || compact.contains("passwd")
    {
        return Some("<REDACTED>");
    }

    if words.iter().any(|w| w == "email") || compact == "emailaddress" {
        return Some("<email>");
    }

    if matches!(
        last,
        "directory"
            | "dir"
            | "cwd"
            | "workdir"
            | "worktree"
            | "workspace"
            | "path"
            | "file"
            | "filepath"
            | "dirpath"
            | "root"
    ) && value.as_str().is_some_and(looks_like_fs_path)
    {
        return Some("<path>");
    }

    match compact.as_str() {
        "headers" | "header" | "requestheaders" | "responseheaders" | "env" | "environ"
        | "environment" | "envvars" | "prompt" | "prompts" | "content" | "contents" | "body"
        | "text" | "title" | "pid" | "mainpid" => return Some("<REDACTED>"),
        "url" | "href" => return Some("<redacted-url>"),
        "origin" => return Some("<origin>"),
        "host" | "hostname" => return Some("<redacted-host>"),
        "ip" | "ipaddress" | "ipaddr" | "address" => return Some("<redacted-ip>"),
        "user" | "username" | "userid" => return Some("<USER>"),
        _ => {}
    }

    match last {
        "headers" | "header" | "env" | "environ" | "environment" | "prompt" | "prompts"
        | "content" | "contents" | "body" | "text" | "title" | "pid" => Some("<REDACTED>"),
        "url" | "href" => Some("<redacted-url>"),
        "origin" => Some("<origin>"),
        "host" | "hostname" => Some("<redacted-host>"),
        "ip" | "ipaddr" | "address" => Some("<redacted-ip>"),
        "user" | "username" => Some("<USER>"),
        _ => None,
    }
}

/// Splits camelCase, snake_case, kebab-case, and dot-separated keys into lowercase ASCII words.
pub(super) fn split_key_words(key: &str) -> Vec<String> {
    let bytes = key.as_bytes();
    let mut words = Vec::new();
    let mut cur = String::new();
    for (i, &b) in bytes.iter().enumerate() {
        if !b.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let is_upper = b.is_ascii_uppercase();
        if is_upper && !cur.is_empty() {
            let prev_lower_or_digit =
                i > 0 && (bytes[i - 1].is_ascii_lowercase() || bytes[i - 1].is_ascii_digit());
            let next_lower = bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase);
            if prev_lower_or_digit || next_lower {
                words.push(std::mem::take(&mut cur));
            }
        }
        cur.push(b.to_ascii_lowercase() as char);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

#[inline]
pub(super) fn push_replacement(
    out: &mut Option<String>,
    input: &str,
    copy_from: usize,
    to: usize,
    rep: &str,
) {
    let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
    buf.push_str(&input[copy_from..to]);
    buf.push_str(rep);
}

#[inline]
pub(super) fn finish_cow(out: Option<String>, input: &str, copy_from: usize) -> Cow<'_, str> {
    match out {
        Some(mut s) => {
            s.push_str(&input[copy_from..]);
            Cow::Owned(s)
        }
        None => Cow::Borrowed(input),
    }
}

#[inline]
pub(super) fn next_char_len(bytes: &[u8], i: usize) -> usize {
    let b = bytes[i];
    if b < 0x80 {
        1
    } else if b & 0xE0 == 0xC0 {
        2.min(bytes.len() - i)
    } else if b & 0xF0 == 0xE0 {
        3.min(bytes.len() - i)
    } else {
        4.min(bytes.len() - i)
    }
}

#[inline]
fn is_percent_delim(bytes: &[u8], at: usize) -> bool {
    if at + 3 > bytes.len() || bytes[at] != b'%' {
        return false;
    }
    const DELIMS: &[[u8; 2]] = &[
        *b"2F", // '/'
        *b"5C", // '\'
        *b"3F", // '?'
        *b"23", // '#'
        *b"22", // '"'
        *b"27", // '''
    ];
    let hex = &bytes[at + 1..at + 3];
    DELIMS.iter().any(|d| hex.eq_ignore_ascii_case(d))
}

#[inline]
pub(super) fn is_path_end_boundary(bytes: &[u8], at: usize) -> bool {
    match bytes.get(at) {
        None => true,
        Some(&b'%') => is_percent_delim(bytes, at),
        Some(&b) => matches!(
            b,
            b'/' | b'\\' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'?' | b'#'
                | b'<' | b'>' | b' ' | b'\t' | b'\r' | b'\n'
        ),
    }
}

#[inline]
pub(super) fn is_word_boundary_before(bytes: &[u8], at: usize) -> bool {
    at == 0 || !is_ident_byte(bytes[at - 1])
}

#[inline]
pub(super) fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
