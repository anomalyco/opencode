//! Secret, PEM, auth-header, compound key-value, and API token scrubbers for [`super::Redactor`].
//!
//! Every scanner guarantees strictly linear `O(n)` worst-case time on hostile inputs.

use std::borrow::Cow;

use super::paths::is_loopback_host;
use super::{
    is_ident_byte, is_session_id_words, is_word_boundary_before, next_char_len, split_key_words,
};

const MAX_KV_VALUE_SCAN: usize = 16 * 1024;

#[inline]
fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=' | b'~')
}

#[inline]
fn is_kv_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// Replaces `-----BEGIN ... PRIVATE KEY----- ... -----END ... PRIVATE KEY-----` blocks.
///
/// When `-----END ` is absent within the bounded 16 KiB window, redacts only through the header
/// line plus any immediately contiguous base64 body lines and continues scanning the rest of the
/// log so trailing diagnostics are never dropped. Strictly linear `O(n)`.
pub(super) fn scrub_pem_blocks(input: &str) -> String {
    const BEGIN: &str = "-----BEGIN ";
    const PRIV: &str = "PRIVATE KEY-----";
    const END_PREFIX: &str = "-----END ";
    if !input.contains(BEGIN) {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(BEGIN) {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let header_cap = after.floor_char_boundary(after.len().min(128));
        let header_end = after[..header_cap].find('\n').unwrap_or(header_cap);
        if after[..header_end].contains(PRIV) {
            out.push_str("<REDACTED_PRIVATE_KEY>");
            let search_end =
                after.floor_char_boundary(after.len().min(16 * 1024)).max(header_end);
            if let Some(end_pos) = after[header_end..search_end].find(END_PREFIX) {
                let tail_start = header_end + end_pos;
                let line_cap = after.floor_char_boundary((tail_start + 128).min(after.len()));
                let tail_slice = &after[tail_start..line_cap];
                let line_end = tail_slice
                    .find("-----")
                    .and_then(|p| {
                        tail_slice[p + 5..]
                            .find("-----")
                            .map(|q| tail_start + p + 10 + q)
                    })
                    .unwrap_or(search_end);
                let resume = after.floor_char_boundary(line_end.min(after.len()));
                rest = &after[resume..];
            } else {
                let resume = pem_unterminated_end(after, search_end);
                rest = &after[resume..];
            }
        } else {
            out.push_str(BEGIN);
            rest = &after[BEGIN.len()..];
        }
    }
    out.push_str(rest);
    out
}

/// Computes the byte offset where an unterminated `-----BEGIN ... PRIVATE KEY-----` snippet ends
/// (the end of its line, plus any immediately contiguous base64-only body lines within `limit`).
fn pem_unterminated_end(after: &str, limit: usize) -> usize {
    let window = &after[..limit];
    let Some(first_nl) = window.find('\n') else {
        return limit;
    };
    let mut pos = first_nl;
    let mut cursor = first_nl + 1;
    while cursor < limit {
        let next_nl = window[cursor..].find('\n').map_or(limit, |rel| cursor + rel);
        let line = window[cursor..next_nl].trim_end_matches('\r');
        let is_b64_line = !line.is_empty()
            && line.len() <= 128
            && line
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
        if !is_b64_line {
            break;
        }
        pos = next_nl;
        cursor = if next_nl < limit { next_nl + 1 } else { limit };
    }
    after.floor_char_boundary(pos.min(after.len()))
}

/// Scrubs HTTP auth/cookie headers, `Bearer`/`Basic` tokens, compound env/camelCase/CLI-flag
/// secret keys (`AWS_SECRET_ACCESS_KEY=...`, `--password=...`, `--api-key=...`, `_authToken=...`,
/// `"clientSecret":"..."`), session IDs (`sessionID=...` -> `<SESSION_NNN>`), and bare `host=` /
/// `USERNAME=` / `pid=` pairs. Strictly linear `O(n)`.
pub(super) fn scrub_headers_and_kv(
    input: &str,
    mut pseudonymize_session: impl FnMut(&str) -> String,
) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut copy_from = 0;
    while i < bytes.len() {
        if i > 0 && is_kv_ident_byte(bytes[i - 1]) {
            i += next_char_len(bytes, i);
            continue;
        }
        if !(bytes[i].is_ascii_alphabetic() || matches!(bytes[i], b'-' | b'_' | b'.')) {
            i += next_char_len(bytes, i);
            continue;
        }
        let mut key_start = i;
        while key_start < bytes.len() && matches!(bytes[key_start], b'-' | b'_' | b'.') {
            key_start += 1;
        }
        if key_start >= bytes.len() || !bytes[key_start].is_ascii_alphabetic() {
            i = key_start.max(i + 1);
            continue;
        }
        let mut key_end = key_start;
        while key_end < bytes.len() && is_kv_ident_byte(bytes[key_end]) {
            key_end += 1;
        }
        let key = &input[key_start..key_end];

        // 1. `Bearer <token>` / `Basic <token>`
        if (key.eq_ignore_ascii_case("bearer") || key.eq_ignore_ascii_case("basic"))
            && bytes.get(key_end) == Some(&b' ')
        {
            let val_start = key_end + 1;
            let mut val_end = val_start;
            while val_end < bytes.len() && is_token_byte(bytes[val_end]) {
                val_end += 1;
            }
            if val_end - val_start >= 8 && &input[val_start..val_end] != "<REDACTED>" {
                out.push_str(&input[copy_from..val_start]);
                out.push_str("<REDACTED>");
                i = val_end;
                copy_from = i;
                continue;
            }
            i = key_end;
            continue;
        }

        if key.len() <= 128 && !is_source_filename(key) {
            let words = split_key_words(key);

            // 2. Line-oriented auth/cookie headers matched by last word (`Authorization:`,
            //    `Proxy-Authorization:`, `X-Authorization:`, `Set-Cookie:`, `req.headers.cookie=`).
            if is_line_header_words(&words)
                && let Some(kv) = scan_kv_value(bytes, key_end, true)
            {
                let cur = &input[kv.val_start..kv.val_end];
                if !cur.is_empty() && cur != "<REDACTED>" {
                    out.push_str(&input[copy_from..kv.val_start]);
                    out.push_str("<REDACTED>");
                    i = kv.resume_at;
                    copy_from = kv.val_end;
                    continue;
                }
            }

            // 3. Compound env-style / camelCase / CLI-flag / bare secret, session ID, host, user,
            //    and PID keys.
            if let Some(rule) = classify_kv_words(&words)
                && let Some(kv) = scan_kv_value(bytes, key_end, false)
            {
                let cur = &input[kv.val_start..kv.val_end];
                let skip = cur.is_empty()
                    || cur == "<REDACTED>"
                    || matches!(rule.action, KvAction::Placeholder(p) if cur == p)
                    || (!kv.quoted && rule.allow_scalar && is_benign_scalar(cur))
                    || (!kv.quoted && rule.skip_numeric && is_numeric_like(cur))
                    || (rule.skip_loopback && is_loopback_host(cur))
                    || (kv.sep == b':'
                        && !kv.quoted
                        && !rule.redact_colon_digits
                        && is_digits_only(cur));
                if !skip {
                    let replacement: Cow<'_, str> = match rule.action {
                        KvAction::Placeholder(p) => Cow::Borrowed(p),
                        KvAction::SessionPseudonym => Cow::Owned(pseudonymize_session(cur)),
                    };
                    if cur != replacement.as_ref() {
                        out.push_str(&input[copy_from..kv.val_start]);
                        out.push_str(&replacement);
                        i = kv.resume_at;
                        copy_from = kv.val_end;
                        continue;
                    }
                }
            }
        }

        i = key_end;
    }
    out.push_str(&input[copy_from..]);
    out
}

fn is_line_header_words(words: &[String]) -> bool {
    matches!(words.last().map(String::as_str), Some("authorization" | "cookie"))
}

#[derive(Clone, Copy)]
enum KvAction {
    Placeholder(&'static str),
    SessionPseudonym,
}

struct KvRule {
    action: KvAction,
    allow_scalar: bool,
    skip_numeric: bool,
    skip_loopback: bool,
    redact_colon_digits: bool,
}

fn classify_kv_words(words: &[String]) -> Option<KvRule> {
    if words.is_empty() {
        return None;
    }
    let last = words.last().map_or("", String::as_str);
    let compact: String = words.concat();
    let has_word = |target: &str| words.iter().any(|w| w == target);

    if has_word("password")
        || has_word("passwd")
        || has_word("passphrase")
        || compact.contains("password")
        || compact.contains("passwd")
    {
        return Some(KvRule {
            action: KvAction::Placeholder("<REDACTED>"),
            allow_scalar: false,
            skip_numeric: false,
            skip_loopback: false,
            redact_colon_digits: true,
        });
    }

    if is_session_id_words(words) {
        return Some(KvRule {
            action: KvAction::SessionPseudonym,
            allow_scalar: false,
            skip_numeric: false,
            skip_loopback: false,
            redact_colon_digits: false,
        });
    }

    let is_compound_secret = has_word("secret")
        || has_word("secrets")
        || has_word("apikey")
        || has_word("authorization")
        || has_word("cookie")
        || has_word("cookies")
        || has_word("credential")
        || has_word("credentials")
        || has_word("jwt")
        || has_word("bearer")
        || has_word("token")
        || has_word("tokens")
        || (has_word("key")
            && words.iter().any(|w| {
                matches!(
                    w.as_str(),
                    "api"
                        | "private"
                        | "access"
                        | "secret"
                        | "signing"
                        | "auth"
                        | "encryption"
                        | "master"
                        | "session"
                        | "client"
                        | "license"
                        | "ssh"
                        | "gpg"
                        | "pgp"
                )
            }))
        || (has_word("session")
            && words
                .iter()
                .any(|w| matches!(w.as_str(), "id" | "token" | "key" | "secret" | "cookie")))
        || (has_word("auth")
            && (words.len() == 1
                || words.iter().any(|w| {
                    matches!(w.as_str(), "token" | "key" | "header" | "secret" | "pass" | "code")
                })));

    if is_compound_secret {
        let single_generic =
            words.len() == 1 && matches!(last, "secret" | "token" | "tokens" | "auth");
        return Some(KvRule {
            action: KvAction::Placeholder("<REDACTED>"),
            allow_scalar: single_generic,
            skip_numeric: single_generic,
            skip_loopback: false,
            redact_colon_digits: false,
        });
    }

    if matches!(compact.as_str(), "pid" | "mainpid") || last == "pid" {
        return Some(KvRule {
            action: KvAction::Placeholder("<REDACTED>"),
            allow_scalar: false,
            skip_numeric: false,
            skip_loopback: false,
            redact_colon_digits: true,
        });
    }

    if matches!(compact.as_str(), "hostname" | "host") || matches!(last, "hostname" | "host") {
        return Some(KvRule {
            action: KvAction::Placeholder("<redacted-host>"),
            allow_scalar: true,
            skip_numeric: true,
            skip_loopback: true,
            redact_colon_digits: false,
        });
    }

    if matches!(compact.as_str(), "username" | "user") || last == "username" {
        return Some(KvRule {
            action: KvAction::Placeholder("<USER>"),
            allow_scalar: true,
            skip_numeric: true,
            skip_loopback: false,
            redact_colon_digits: false,
        });
    }

    if compact == "email" || compact == "emailaddress" || last == "email" {
        return Some(KvRule {
            action: KvAction::Placeholder("<email>"),
            allow_scalar: true,
            skip_numeric: true,
            skip_loopback: false,
            redact_colon_digits: false,
        });
    }

    None
}

fn is_source_filename(key: &str) -> bool {
    let Some((_, ext)) = key.rsplit_once('.') else {
        return false;
    };
    const EXTS: &[&str] = &[
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "c", "h", "cpp", "swift",
        "java", "json", "jsonl", "toml", "yaml", "yml", "md", "log", "txt",
    ];
    EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

struct ScannedKv {
    sep: u8,
    val_start: usize,
    val_end: usize,
    quoted: bool,
    resume_at: usize,
}

/// After a matched key ending at `after_key`, checks for optional closing quote (raw or `\"`),
/// `:`/`=`, and extracts the bounded value span.
fn scan_kv_value(bytes: &[u8], after_key: usize, to_eol: bool) -> Option<ScannedKv> {
    let mut p = after_key;
    let key_escaped_quote = bytes.get(p) == Some(&b'\\') && bytes.get(p + 1) == Some(&b'"');
    if key_escaped_quote {
        p += 2;
    } else if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
        p += 1;
    }
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    let sep = *bytes.get(p)?;
    if !matches!(sep, b':' | b'=') {
        return None;
    }
    p += 1;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= bytes.len() {
        return None;
    }
    let cap = (p + MAX_KV_VALUE_SCAN).min(bytes.len());
    if bytes.get(p) == Some(&b'\\') && bytes.get(p + 1) == Some(&b'"') {
        let start = p + 2;
        let mut end = start;
        while end < cap {
            if bytes[end] == b'\\' && bytes.get(end + 1) == Some(&b'"') {
                break;
            }
            if matches!(bytes[end], b'\r' | b'\n') {
                break;
            }
            end += next_char_len(bytes, end);
        }
        let closed = bytes.get(end) == Some(&b'\\') && bytes.get(end + 1) == Some(&b'"');
        let resume_at = if closed { (end + 2).min(bytes.len()) } else { end };
        Some(ScannedKv { sep, val_start: start, val_end: end, quoted: true, resume_at })
    } else if matches!(bytes[p], b'"' | b'\'') {
        let quote = bytes[p];
        let start = p + 1;
        let mut end = start;
        while end < cap {
            if bytes[end] == b'\\' && end + 1 < cap {
                end += 1 + next_char_len(bytes, end + 1);
                continue;
            }
            if bytes[end] == quote || matches!(bytes[end], b'\r' | b'\n') {
                break;
            }
            end += next_char_len(bytes, end);
        }
        let closed = bytes.get(end) == Some(&quote);
        let resume_at = if closed { (end + 1).min(bytes.len()) } else { end };
        Some(ScannedKv { sep, val_start: start, val_end: end, quoted: true, resume_at })
    } else {
        let start = p;
        let mut end = start;
        while end < cap {
            let b = bytes[end];
            if matches!(b, b'\r' | b'\n') {
                break;
            }
            if !to_eol
                && (b <= b' '
                    || matches!(b, b'&' | b',' | b';' | b')' | b']' | b'}' | b'"' | b'\''))
            {
                break;
            }
            end += next_char_len(bytes, end);
        }
        // Extend unquoted auth-scheme values (`auth=Bearer tok`, `auth: Token tok`, `auth=Basic tok`)
        // across the whitespace separator so the credential token itself is never left behind.
        if !to_eol && end < cap && matches!(bytes[end], b' ' | b'\t') {
            let scheme = &bytes[start..end];
            if scheme.eq_ignore_ascii_case(b"bearer")
                || scheme.eq_ignore_ascii_case(b"basic")
                || scheme.eq_ignore_ascii_case(b"token")
            {
                let mut next = end;
                while next < cap && matches!(bytes[next], b' ' | b'\t') {
                    next += 1;
                }
                let tok_start = next;
                while next < cap {
                    let b = bytes[next];
                    if b <= b' '
                        || matches!(
                            b,
                            b'&' | b',' | b';' | b')' | b']' | b'}' | b'"' | b'\''
                        )
                    {
                        break;
                    }
                    next += next_char_len(bytes, next);
                }
                if next > tok_start {
                    end = next;
                }
            }
        }
        Some(ScannedKv { sep, val_start: start, val_end: end, quoted: false, resume_at: end })
    }
}

fn is_benign_scalar(s: &str) -> bool {
    s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("null")
        || s.eq_ignore_ascii_case("none")
        || is_digits_only(s)
}

fn is_digits_only(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_numeric_like(s: &str) -> bool {
    let trimmed = s
        .strip_suffix("ms")
        .or_else(|| s.strip_suffix("us"))
        .or_else(|| s.strip_suffix("ns"))
        .or_else(|| s.strip_suffix('%'))
        .unwrap_or(s);
    if trimmed.is_empty() {
        return false;
    }
    let mut dots = 0usize;
    let mut digits = 0usize;
    for (idx, b) in trimmed.bytes().enumerate() {
        if b.is_ascii_digit() {
            digits += 1;
        } else if b == b'.' {
            dots += 1;
            if dots > 1 {
                return false;
            }
        } else if b == b'-' && idx == 0 {
            continue;
        } else {
            return false;
        }
    }
    digits > 0
}

/// Scrubs bare `[pid <id>]` and `pid <id>` tokens (case-insensitive, 1+ ASCII spaces, decimal
/// `1..=10` digits or `0x` hex `1..=8` digits, word boundary before `pid`, and trailing token
/// boundary excluding `[A-Za-z0-9_.]`). Strictly linear `O(n)`.
pub(super) fn scrub_bare_pids(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut copy_from = 0;
    while i + 4 < bytes.len() {
        if matches!(bytes[i], b'p' | b'P')
            && bytes[i..i + 3].eq_ignore_ascii_case(b"pid")
            && is_word_boundary_before(bytes, i)
            && bytes[i + 3] == b' '
        {
            let mut p = i + 4;
            while p < bytes.len() && bytes[p] == b' ' {
                p += 1;
            }
            let val_start = p;
            let valid_len = if bytes.get(p) == Some(&b'0')
                && matches!(bytes.get(p + 1), Some(b'x' | b'X'))
            {
                let hex_start = p + 2;
                p = hex_start;
                while p < bytes.len() && bytes[p].is_ascii_hexdigit() {
                    p += 1;
                }
                (1..=8).contains(&(p - hex_start))
            } else {
                while p < bytes.len() && bytes[p].is_ascii_digit() {
                    p += 1;
                }
                (1..=10).contains(&(p - val_start))
            };
            let trailing_ok = !bytes.get(p).is_some_and(|b| is_ident_byte(*b) || *b == b'.');
            if valid_len && trailing_ok {
                out.push_str(&input[copy_from..val_start]);
                out.push_str("<REDACTED>");
                copy_from = p;
            }
            i = p;
            continue;
        }
        i += next_char_len(bytes, i);
    }
    out.push_str(&input[copy_from..]);
    out
}

/// Scrubs known API key / credential prefixes and JWTs anywhere in text. Strictly linear `O(n)`.
pub(super) fn scrub_known_tokens(input: &str) -> String {
    // `(prefix, min_tail_len, allow_dot_in_tail)` ordered longest-first.
    const PREFIX_RULES: &[(&str, usize, bool)] = &[
        ("github_pat_", 12, false),
        ("sk-ant-", 12, false),
        ("sk-proj-", 12, false),
        ("sk-live-", 12, false),
        ("pk_live_", 12, false),
        ("sk_live_", 12, false),
        ("rk_live_", 12, false),
        ("whsec_", 12, false),
        ("glpat-", 12, false),
        ("tskey-", 10, false),
        ("xapp-", 10, false),
        ("ya29.", 12, true),
        ("ghp_", 12, false),
        ("gho_", 12, false),
        ("ghu_", 12, false),
        ("ghs_", 12, false),
        ("ghr_", 12, false),
        ("xoxb-", 10, false),
        ("xoxa-", 10, false),
        ("xoxp-", 10, false),
        ("xoxr-", 10, false),
        ("xoxs-", 10, false),
        ("AIza", 20, false),
        ("npm_", 12, false),
        ("gsk_", 12, false),
        ("xai-", 12, false),
        ("hf_", 12, false),
        ("sk_", 12, false),
        ("sk-", 12, false),
    ];

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut copy_from = 0;
    while i < bytes.len() {
        if is_word_boundary_before(bytes, i) {
            let jwt_boundary = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || matches!(bytes[i - 1], b'-' | b'_' | b'.'));
            if jwt_boundary && let Some(jwt_end) = match_jwt(bytes, i) {
                out.push_str(&input[copy_from..i]);
                out.push_str("<REDACTED_JWT>");
                i = jwt_end;
                copy_from = i;
                continue;
            }
            if (bytes[i..].starts_with(b"AKIA") || bytes[i..].starts_with(b"ASIA"))
                && i + 20 <= bytes.len()
                && bytes[i + 4..i + 20]
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                && !bytes.get(i + 20).is_some_and(u8::is_ascii_alphanumeric)
            {
                out.push_str(&input[copy_from..i]);
                out.push_str("<REDACTED_TOKEN>");
                i += 20;
                copy_from = i;
                continue;
            }
            let mut matched = None;
            for &(prefix, min_tail, allow_dot) in PREFIX_RULES {
                let pb = prefix.as_bytes();
                if bytes[i..].starts_with(pb) {
                    let mut end = i + pb.len();
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric()
                            || matches!(bytes[end], b'_' | b'-')
                            || (allow_dot && bytes[end] == b'.'))
                    {
                        end += 1;
                    }
                    while allow_dot && end > i + pb.len() && bytes[end - 1] == b'.' {
                        end -= 1;
                    }
                    if end - (i + pb.len()) >= min_tail {
                        matched = Some(end);
                        break;
                    }
                }
            }
            if let Some(end) = matched {
                out.push_str(&input[copy_from..i]);
                out.push_str("<REDACTED_TOKEN>");
                i = end;
                copy_from = i;
                continue;
            }
        }
        i += next_char_len(bytes, i);
    }
    out.push_str(&input[copy_from..]);
    out
}

fn match_jwt(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes[start..].starts_with(b"eyJ") {
        return None;
    }
    let seg1_end = scan_b64url(bytes, start);
    if seg1_end - start < 7 || bytes.get(seg1_end) != Some(&b'.') {
        return None;
    }
    let seg2_start = seg1_end + 1;
    if !bytes[seg2_start..].starts_with(b"eyJ") {
        return None;
    }
    let seg2_end = scan_b64url(bytes, seg2_start);
    let seg2_len = seg2_end - seg2_start;
    if seg2_len < 7 {
        return None;
    }
    if bytes.get(seg2_end) == Some(&b'.') {
        let seg3_start = seg2_end + 1;
        let seg3_end = scan_b64url(bytes, seg3_start);
        if seg3_end - seg3_start >= 8 || seg2_len >= 64 {
            return Some(seg3_end);
        }
        return None;
    }
    // Redact long truncated `eyJ<header>.eyJ<payload>` JWTs whose signature was clipped.
    (seg2_len >= 64).then_some(seg2_end)
}

/// Scans a contiguous base64url segment in `O(len)`. Because `match_jwt` is only entered at a
/// `jwt_boundary` (preceding byte not in `[A-Za-z0-9\-_.]`), scanning full segments—including
/// enterprise JWT payloads > 4096 bytes—remains strictly linear `O(n)` with zero bypasses.
fn scan_b64url(bytes: &[u8], start: usize) -> usize {
    let mut p = start;
    while p < bytes.len() && (bytes[p].is_ascii_alphanumeric() || matches!(bytes[p], b'-' | b'_')) {
        p += 1;
    }
    p
}
