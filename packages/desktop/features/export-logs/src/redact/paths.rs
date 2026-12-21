//! User-home, non-home filesystem path, URL, and Git remote scrubbers for [`super::Redactor`].
//!
//! Every pass is strictly linear `O(n)` with zero backtracking and UTF-8 boundary safe.

use super::{
    is_ident_byte, is_path_end_boundary, is_word_boundary_before, looks_like_fs_path,
    next_char_len, split_key_words,
};

#[inline]
fn is_scheme_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
}

#[inline]
fn is_url_delim(b: u8) -> bool {
    b <= b' ' || matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>')
}

#[inline]
fn is_fs_path_delim(b: u8) -> bool {
    b <= b' '
        || matches!(
            b,
            b'"' | b'\'' | b'`' | b',' | b';' | b')' | b']' | b'}' | b'?' | b'#' | b'<' | b'>'
        )
}

const MAX_QUOTED_PATH_SCAN: usize = 4096;

#[inline]
fn is_path_key_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// Scrubs OS usernames after any `/Users/<n>`, `/home/<n>`, Windows/UNC/WSL `\\Users\\<n>` /
/// `\\home\\<n>`, JSON-escaped (`\/Users\/`, `\u002fUsers\u002f`, `\\\\Users\\\\`), and
/// percent-encoded variants to `<USER>`.
pub(super) fn scrub_generic_user_paths(input: &str) -> String {
    const SLASH_PREFIXES: &[&[u8]] = &[b"/Users/", b"/home/"];
    const BACKSLASH_PREFIXES: &[&[u8]] = &[
        b"\\\\\\\\Users\\\\\\\\",
        b"\\\\Users\\\\",
        b"\\Users\\",
        b"\\/Users\\/",
        b"\\\\\\\\home\\\\\\\\",
        b"\\\\home\\\\",
        b"\\home\\",
        b"\\/home\\/",
        b"\\u002fUsers\\u002f",
        b"\\u002fhome\\u002f",
        b"\\u005cUsers\\u005c",
        b"\\u005chome\\u005c",
    ];
    const PCT_PREFIXES: &[&[u8]] = &[
        b"%2FUsers%2F",
        b"%2Fhome%2F",
        b"%5CUsers%5C",
        b"%5Chome%5C",
    ];

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut copy_from = 0;
    while i < bytes.len() {
        let prefixes: Option<&[&[u8]]> = match bytes[i] {
            b'/' => Some(SLASH_PREFIXES),
            b'\\' => Some(BACKSLASH_PREFIXES),
            b'%' => Some(PCT_PREFIXES),
            _ => None,
        };
        if let Some(list) = prefixes {
            let mut hit = None;
            for &pb in list {
                if i + pb.len() <= bytes.len() && bytes[i..i + pb.len()].eq_ignore_ascii_case(pb) {
                    hit = Some(pb.len());
                    break;
                }
            }
            if let Some(prefix_len) = hit {
                let seg_start = i + prefix_len;
                let seg_end = scan_path_segment(bytes, seg_start);
                let seg = &input[seg_start..seg_end];
                if !seg.is_empty() && seg != "<USER>" && seg != "<HOME>" {
                    out.push_str(&input[copy_from..seg_start]);
                    out.push_str("<USER>");
                    i = seg_end;
                    copy_from = i;
                    continue;
                }
            }
        }
        i += next_char_len(bytes, i);
    }
    out.push_str(&input[copy_from..]);
    out
}

fn scan_path_segment(bytes: &[u8], start: usize) -> usize {
    let mut j = start;
    while j < bytes.len() && !is_path_end_boundary(bytes, j) {
        j += next_char_len(bytes, j);
    }
    j
}

/// Scrubs URL userinfo, sensitive query parameters, and remote hosts for ANY RFC 3986 URI scheme
/// (`https://`, `postgres://`, `redis://`, `mongodb+srv://`, `amqp://`, `ftp://`, `ssh://`, ...)
/// plus `git@host:repo` remotes. Strictly linear `O(n)`.
pub(super) fn scrub_urls_and_git(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut copy_from = 0;
    while i < bytes.len() {
        if i + 4 < bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"git@")
            && is_word_boundary_before(bytes, i)
        {
            let mut raw_end = i + 4;
            while raw_end < bytes.len() && !is_url_delim(bytes[raw_end]) {
                raw_end += next_char_len(bytes, raw_end);
            }
            let end = trim_url_trailing_punct(bytes, i, i + 4, raw_end);
            if end > i + 4 && input[i + 4..end].contains(':') {
                out.push_str(&input[copy_from..i]);
                out.push_str("git@<redacted-host>:<redacted-path>");
                i = end;
                copy_from = i;
            } else {
                // No `:` anywhere in `[i + 4..raw_end]`, so neither another `git@host:repo` nor
                // `scheme://` can start inside it; advance past the whole run in O(n).
                i = raw_end;
            }
            continue;
        }

        if bytes[i].is_ascii_alphabetic() && (i == 0 || !is_scheme_byte(bytes[i - 1])) {
            let mut s_end = i + 1;
            let cap = (i + 32).min(bytes.len());
            while s_end < cap && is_scheme_byte(bytes[s_end]) {
                s_end += 1;
            }
            if bytes.get(s_end..s_end + 3) == Some(b"://") {
                let after_scheme = s_end + 3;
                let mut raw_end = after_scheme;
                while raw_end < bytes.len() && !is_url_delim(bytes[raw_end]) {
                    raw_end += next_char_len(bytes, raw_end);
                }
                let end = trim_url_trailing_punct(bytes, i, after_scheme, raw_end);
                if end > after_scheme {
                    let scheme = &input[i..after_scheme];
                    let redacted = redact_single_url(scheme, &input[after_scheme..end]);
                    out.push_str(&input[copy_from..i]);
                    out.push_str(&redacted);
                    i = end;
                    copy_from = i;
                } else {
                    i = after_scheme;
                }
                continue;
            }
        }

        i += next_char_len(bytes, i);
    }
    out.push_str(&input[copy_from..]);
    out
}

/// Trims trailing sentence punctuation (`.`, `,`, `;`, `:`, `!`, `?`), unmatched closing brackets
/// (`)`, `]`, `}`), and trailing `\` immediately before `"` from a scanned URL span in O(n).
fn trim_url_trailing_punct(
    bytes: &[u8],
    url_start: usize,
    tail_start: usize,
    mut end: usize,
) -> usize {
    if end > tail_start && bytes[end - 1] == b'\\' && bytes.get(end) == Some(&b'"') {
        end -= 1;
    }
    let (mut p_open, mut p_close) = (0usize, 0usize);
    let (mut b_open, mut b_close) = (0usize, 0usize);
    let (mut c_open, mut c_close) = (0usize, 0usize);
    for &b in &bytes[url_start..end] {
        match b {
            b'(' => p_open += 1,
            b')' => p_close += 1,
            b'[' => b_open += 1,
            b']' => b_close += 1,
            b'{' => c_open += 1,
            b'}' => c_close += 1,
            _ => {}
        }
    }
    while end > tail_start {
        match bytes[end - 1] {
            b'.' | b',' | b';' | b':' | b'!' | b'?' => end -= 1,
            b')' if p_close > p_open => {
                p_close -= 1;
                end -= 1;
            }
            b']' if b_close > b_open => {
                b_close -= 1;
                end -= 1;
            }
            b'}' if c_close > c_open => {
                c_close -= 1;
                end -= 1;
            }
            _ => break,
        }
    }
    end
}

fn redact_single_url(scheme: &str, rest: &str) -> String {
    if scheme.eq_ignore_ascii_case("file://") {
        let mut out = String::with_capacity(scheme.len() + 16);
        out.push_str(scheme);
        out.push_str("<redacted-path>");
        return out;
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let tail = &rest[auth_end..];
    let (has_userinfo, host_port) = match authority.rsplit_once('@') {
        Some((_, hp)) => (true, hp),
        None => (false, authority),
    };
    let bare = extract_bare_host(host_port);
    if is_loopback_host(bare) {
        let mut out = String::with_capacity(scheme.len() + rest.len());
        out.push_str(scheme);
        if has_userinfo {
            out.push_str("<REDACTED>@");
        }
        out.push_str(host_port);
        out.push_str(&scrub_query_params(tail));
        out
    } else {
        let mut out = String::with_capacity(scheme.len() + 16);
        out.push_str(scheme);
        out.push_str("<redacted-host>");
        out
    }
}

fn extract_bare_host(host_port: &str) -> &str {
    if let Some(after_bracket) = host_port.strip_prefix('[') {
        after_bracket.split(']').next().unwrap_or(host_port)
    } else {
        host_port.rsplit_once(':').map_or(host_port, |(h, _)| h)
    }
}

pub(super) fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

fn scrub_query_params(tail: &str) -> String {
    const SENSITIVE_PARAMS: &[&str] = &[
        "token",
        "key",
        "api_key",
        "apikey",
        "auth",
        "code",
        "sig",
        "signature",
        "password",
        "passwd",
        "secret",
        "ticket",
        "access_token",
        "refresh_token",
        "x-amz-signature",
        "x-amz-credential",
        "x-amz-security-token",
    ];
    let Some(qpos) = tail.find('?') else {
        return tail.to_owned();
    };
    let (path, after_q) = tail.split_at(qpos + 1);
    let (query, frag) = match after_q.find('#') {
        Some(f) => (&after_q[..f], &after_q[f..]),
        None => (after_q, ""),
    };
    let mut out = String::with_capacity(tail.len());
    out.push_str(path);
    for (idx, part) in query.split('&').enumerate() {
        if idx > 0 {
            out.push('&');
        }
        if let Some((k, _)) = part.split_once('=')
            && SENSITIVE_PARAMS.iter().any(|p| k.eq_ignore_ascii_case(p))
        {
            out.push_str(k);
            out.push_str("=<REDACTED>");
        } else {
            out.push_str(part);
        }
    }
    out.push_str(frag);
    out
}

/// Scrubs non-home filesystem paths (`D:\org\repo\file.rs`, `\\server\share\...`, `/opt/...`,
/// `/var/...`, `/srv/...`, `/mnt/...`, and explicit `directory=` / `path=` / `cwd=` / `worktree=`
/// values) so org, repo, worktree, and branch names never leak. Strictly linear `O(n)`.
pub(super) fn scrub_non_home_paths(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut copy_from = 0;
    while i < bytes.len() {
        // 1. Explicit path-key=value (unquoted): `directory=...`, `event.location.directory=...`,
        //    `path=...`, `cwd=...`, `worktree=...`, `workdir=...`.
        if bytes[i].is_ascii_alphabetic()
            && (i == 0 || !is_path_key_ident_byte(bytes[i - 1]))
            && let Some((val_start, val_end, keep_file)) = match_path_kv(input, bytes, i)
        {
            let replacement = format_redacted_path(&input[val_start..val_end], keep_file);
            out.push_str(&input[copy_from..val_start]);
            out.push_str(&replacement);
            i = val_end;
            copy_from = i;
            continue;
        }

        // 2. Bare Windows drive path: `D:\org\repo\file.rs`, `label:D:\...`, or `D:/...`.
        if bytes[i].is_ascii_alphabetic()
            && is_word_boundary_before(bytes, i)
            && bytes.get(i + 1) == Some(&b':')
            && matches!(bytes.get(i + 2), Some(b'\\' | b'/'))
        {
            let end = scan_fs_path(bytes, i, true);
            let raw = &input[i..end];
            if let Some(after_user) = strip_scrubbed_win_user_prefix(raw) {
                let subpath = after_user.trim_start_matches(['/', '\\']);
                if !subpath.is_empty() && !is_allowlisted_home_subpath(subpath) {
                    out.push_str(&input[copy_from..i]);
                    out.push_str(&format_home_redacted_path(subpath));
                    copy_from = end;
                }
            } else if raw.len() > 3 {
                out.push_str(&input[copy_from..i]);
                out.push_str(&format_redacted_path(raw, true));
                copy_from = end;
            }
            i = end;
            continue;
        }

        // 3. Scrubbed user-home path (`<HOME>/...`, `/Users/<USER>/...`, `\home\<USER>\...`,
        //    single or escaped backslashes): collapse unless inside an allowlisted OpenCode dir.
        if matches!(bytes[i], b'<' | b'/' | b'\\')
            && let Some((end, replacement)) = match_scrubbed_home_path(input, bytes, i)
        {
            if let Some(replacement) = replacement {
                out.push_str(&input[copy_from..i]);
                out.push_str(&replacement);
                copy_from = end;
            }
            i = end;
            continue;
        }

        // 4. Bare Windows UNC path: `\\server\share\...` or `\\\\server\\share\\...`.
        if bytes[i] == b'\\'
            && (i == 0 || !matches!(bytes[i - 1], b'\\' | b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9'))
            && let Some(end) = match_unc_path(bytes, i)
        {
            let replacement = format_redacted_path(&input[i..end], true);
            out.push_str(&input[copy_from..i]);
            out.push_str(&replacement);
            i = end;
            copy_from = i;
            continue;
        }

        // 5. Bare Unix absolute non-home path: `/opt/...`, `/var/...`, `/srv/...`, `/mnt/...`, etc.
        if bytes[i] == b'/'
            && (i == 0 || is_unix_path_before(bytes[i - 1]))
            && let Some(end) = match_unix_non_home_path(bytes, i)
        {
            let replacement = format_redacted_path(&input[i..end], true);
            out.push_str(&input[copy_from..i]);
            out.push_str(&replacement);
            i = end;
            copy_from = i;
            continue;
        }

        i += next_char_len(bytes, i);
    }
    out.push_str(&input[copy_from..]);
    out
}

fn match_path_kv(input: &str, bytes: &[u8], start: usize) -> Option<(usize, usize, bool)> {
    let mut key_end = start;
    let cap = (start + 96).min(bytes.len());
    while key_end < cap && is_path_key_ident_byte(bytes[key_end]) {
        key_end += 1;
    }
    if key_end == start || key_end >= bytes.len() {
        return None;
    }
    let key = &input[start..key_end];
    let words = split_key_words(key);
    let last = words.last().map_or("", String::as_str);
    let keep_file = match last {
        "directory" | "dir" | "cwd" | "workdir" | "worktree" | "workspace" | "dirpath" | "root" => {
            false
        }
        "path" | "file" | "filepath" => true,
        _ => return None,
    };
    let mut p = key_end;
    if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
        p += 1;
    }
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if !matches!(bytes.get(p), Some(b'=' | b':')) {
        return None;
    }
    p += 1;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    let quote = bytes.get(p).copied().filter(|b| matches!(b, b'"' | b'\''));
    let val_start = if quote.is_some() { p + 1 } else { p };
    if val_start >= bytes.len() || !starts_like_fs_path(bytes, val_start) {
        return None;
    }
    let val_end = quote
        .and_then(|q| scan_quoted_fs_path(bytes, val_start, q))
        .unwrap_or_else(|| scan_fs_path(bytes, val_start, true));
    let raw = &input[val_start..val_end];
    if raw.is_empty() || raw == "<path>" || !looks_like_fs_path(raw) {
        return None;
    }
    Some((val_start, val_end, keep_file))
}

fn scan_quoted_fs_path(bytes: &[u8], start: usize, quote: u8) -> Option<usize> {
    let cap = (start + MAX_QUOTED_PATH_SCAN).min(bytes.len());
    let mut j = start;
    while j < cap {
        let b = bytes[j];
        if b == b'\\' && j + 1 < cap && (bytes[j + 1] == quote || bytes[j + 1] == b'\\') {
            j += 2;
            continue;
        }
        if b == quote {
            return Some(j);
        }
        if matches!(b, b'\r' | b'\n') {
            return None;
        }
        j += next_char_len(bytes, j);
    }
    None
}

/// O(1) prefix check before scanning a path KV value so pathological inputs like `dir=dir=dir=...`
/// never invoke `scan_fs_path` and stay strictly linear `O(n)`.
fn starts_like_fs_path(bytes: &[u8], at: usize) -> bool {
    let Some(&first) = bytes.get(at) else {
        return false;
    };
    match first {
        b'/' | b'\\' => true,
        b'~' => matches!(bytes.get(at + 1), Some(b'/' | b'\\')),
        b'<' => bytes[at..].starts_with(b"<HOME>") || bytes[at..].starts_with(b"<USER>"),
        b if b.is_ascii_alphabetic() => {
            bytes.get(at + 1) == Some(&b':')
                && matches!(bytes.get(at + 2), Some(b'\\' | b'/'))
        }
        _ => false,
    }
}

fn scan_fs_path(bytes: &[u8], start: usize, allow_drive_colon: bool) -> usize {
    let mut j = start;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'<' {
            if bytes[j..].starts_with(b"<HOME>") || bytes[j..].starts_with(b"<USER>") {
                j += 6;
                continue;
            }
            break;
        }
        if b == b':' {
            let is_drive = allow_drive_colon
                && j == start + 1
                && bytes[start].is_ascii_alphabetic()
                && matches!(bytes.get(j + 1), Some(b'\\' | b'/'));
            if !is_drive {
                break;
            }
        } else if b == b' '
            && j > start
            && !matches!(bytes[j - 1], b'\\' | b'/' | b' ' | b'>')
            && let Some(sep) = scan_spaced_path_segment(bytes, j)
        {
            j = sep;
            continue;
        } else if is_fs_path_delim(b) {
            break;
        }
        j += next_char_len(bytes, j);
    }
    while j > start && bytes[j - 1] == b'.' {
        j -= 1;
    }
    j
}

/// Bounded `O(1)` lookahead allowing a single space inside a directory component (plus optional
/// ` (x86)`) only when it terminates directly at a path separator.
fn scan_spaced_path_segment(bytes: &[u8], space_at: usize) -> Option<usize> {
    let mut p = space_at + 1;
    let cap = (p + 48).min(bytes.len());
    while p < cap
        && (bytes[p].is_ascii_alphanumeric()
            || matches!(bytes[p], b'.' | b'_' | b'(' | b')' | b'-'))
    {
        p += 1;
    }
    if p == space_at + 1 {
        return None;
    }
    if bytes.get(p..p + 6).is_some_and(|s| s.eq_ignore_ascii_case(b" (x86)")) {
        p += 6;
    }
    match bytes.get(p) {
        Some(&b'/') => Some(p),
        Some(&b'\\') if !matches!(bytes.get(p + 1), Some(b'"' | b'\'')) => Some(p),
        _ => None,
    }
}

const SLASH_USER_PREFIXES: &[&[u8]] = &[b"/Users/<USER>", b"/home/<USER>"];
const BACKSLASH_USER_PREFIXES: &[&[u8]] = &[
    br"\\\\Users\\\\<USER>",
    br"\\\\home\\\\<USER>",
    br"\\Users\\<USER>",
    br"\\home\\<USER>",
    br"\/Users\/<USER>",
    br"\/home\/<USER>",
    br"\Users\<USER>",
    br"\home\<USER>",
];

fn match_ci_prefix(bytes: &[u8], prefixes: &[&[u8]]) -> Option<usize> {
    for &pb in prefixes {
        if bytes.len() >= pb.len() && bytes[..pb.len()].eq_ignore_ascii_case(pb) {
            return Some(pb.len());
        }
    }
    None
}

#[inline]
fn matches_app_prefix(seg: &str, prefix: &str) -> bool {
    let (sb, pb) = (seg.as_bytes(), prefix.as_bytes());
    sb.len() >= pb.len()
        && sb[..pb.len()].eq_ignore_ascii_case(pb)
        && matches!(sb.get(pb.len()), None | Some(b'.' | b'-'))
}

fn strip_scrubbed_win_user_prefix(raw: &str) -> Option<&str> {
    let tail = raw.get(2..)?.as_bytes();
    let len = match_ci_prefix(tail, SLASH_USER_PREFIXES)
        .or_else(|| match_ci_prefix(tail, BACKSLASH_USER_PREFIXES))?;
    let rest = &raw[2 + len..];
    (rest.is_empty() || rest.starts_with(['/', '\\'])).then_some(rest)
}

fn match_scrubbed_home_path(
    input: &str,
    bytes: &[u8],
    start: usize,
) -> Option<(usize, Option<String>)> {
    let prefix_len = match bytes[start] {
        b'<' if bytes[start..].starts_with(b"<HOME>") => 6,
        b'/' if start == 0 || is_unix_path_before(bytes[start - 1]) => {
            match_ci_prefix(&bytes[start..], SLASH_USER_PREFIXES)?
        }
        b'\\'
            if start == 0
                || !matches!(bytes[start - 1], b'\\' | b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9') =>
        {
            match_ci_prefix(&bytes[start..], BACKSLASH_USER_PREFIXES)?
        }
        _ => return None,
    };
    let after_prefix = start + prefix_len;
    if !matches!(bytes.get(after_prefix), Some(b'/' | b'\\')) {
        return Some((after_prefix, None));
    }
    let end = scan_fs_path(bytes, start, false);
    let subpath = input[after_prefix..end].trim_start_matches(['/', '\\']);
    let replacement = (!subpath.is_empty() && !is_allowlisted_home_subpath(subpath))
        .then(|| format_home_redacted_path(subpath));
    Some((end, replacement))
}

fn is_allowlisted_home_subpath(subpath: &str) -> bool {
    const APP_IDS: &[&str] = &[
        "opencode",
        "rune-opencode",
        "opencode-rune",
        "co.anomaly.opencode",
        "ai.opencode.desktop",
        "anomaly.opencode-rune",
    ];
    if subpath.split(['/', '\\']).any(|s| s == "..") {
        return false;
    }
    let mut segs = subpath.split(['/', '\\']).filter(|s| !s.is_empty());
    let Some(s0) = segs.next() else {
        return false;
    };
    let is_app = |seg: &str| APP_IDS.iter().any(|p| matches_app_prefix(seg, p));
    let matched_root = if matches_app_prefix(s0, ".opencode") {
        true
    } else if let Some(s1) = segs.next() {
        if (s0.eq_ignore_ascii_case(".config") || s0.eq_ignore_ascii_case(".cache")) && is_app(s1) {
            true
        } else if let Some(s2) = segs.next() {
            let valid_parent = (s0.eq_ignore_ascii_case(".local")
                && (s1.eq_ignore_ascii_case("share") || s1.eq_ignore_ascii_case("state")))
                || (s0.eq_ignore_ascii_case("appdata")
                    && (s1.eq_ignore_ascii_case("roaming") || s1.eq_ignore_ascii_case("local")))
                || (s0.eq_ignore_ascii_case("library")
                    && ["application support", "caches", "logs", "preferences"]
                        .iter()
                        .any(|d| s1.eq_ignore_ascii_case(d)));
            valid_parent && is_app(s2)
        } else {
            false
        }
    } else {
        false
    };
    matched_root && is_allowlisted_app_tail(segs)
}

fn is_allowlisted_app_tail<'a>(mut rest: impl Iterator<Item = &'a str>) -> bool {
    let Some(first) = rest.next() else {
        return true;
    };
    if first.eq_ignore_ascii_case("cache") {
        // `dirs::updates()` places Windows updates under `<LocalAppData>/<app>/Cache/Updates`.
        let Some(second) = rest.next() else {
            return true;
        };
        if !second.eq_ignore_ascii_case("updates") {
            return is_safe_filename(second) && rest.next().is_none();
        }
    } else if first.eq_ignore_ascii_case("opencode") {
        if !rest.next().is_some_and(|s| s.eq_ignore_ascii_case("log")) {
            return false;
        }
    } else if !["log", "logs", "caches", "updates", "bin"]
        .iter()
        .any(|d| first.eq_ignore_ascii_case(d))
    {
        return false;
    }
    rest.next().is_none_or(|leaf| is_safe_filename(leaf) && rest.next().is_none())
}

fn format_home_redacted_path(subpath: &str) -> String {
    format!("<HOME>/{}", format_redacted_path(subpath, true))
}

fn match_unc_path(bytes: &[u8], start: usize) -> Option<usize> {
    let prefix_len = if bytes[start..].starts_with(b"\\\\\\\\") {
        4
    } else if bytes[start..].starts_with(b"\\\\") {
        2
    } else {
        return None;
    };
    let host_start = start + prefix_len;
    if !bytes.get(host_start).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_') {
        return None;
    }
    let end = scan_fs_path(bytes, start, false);
    let rest = &bytes[host_start..end];
    // Require a share separator `\` followed by at least one share-name char so JSON escapes
    // like `\\n` or `\\t` are never matched.
    let sep = rest.iter().position(|&b| b == b'\\')?;
    if sep == 0 {
        return None;
    }
    let after_sep = &rest[sep..];
    let share_start = after_sep.iter().position(|&b| b != b'\\')?;
    let share_ok = after_sep.get(share_start).is_some_and(|b| !is_fs_path_delim(*b));
    share_ok.then_some(end)
}

#[inline]
fn is_unix_path_before(b: u8) -> bool {
    b <= b' ' || matches!(b, b'=' | b':' | b'"' | b'\'' | b'(' | b'[' | b'{' | b',' | b';' | b'<')
}

fn match_unix_non_home_path(bytes: &[u8], start: usize) -> Option<usize> {
    const ROOTS: &[&[u8]] = &[
        b"app",
        b"opt",
        b"var",
        b"srv",
        b"mnt",
        b"media",
        b"volumes",
        b"private",
        b"tmp",
        b"etc",
        b"usr",
        b"root",
        b"workspace",
        b"workspaces",
        b"repos",
        b"repo",
        b"projects",
        b"project",
        b"data",
        b"code",
        b"work",
        b"builds",
        b"build",
        b"runner",
        b"github",
        b"library",
        b"applications",
        b"system",
    ];
    let seg_start = start + 1;
    let mut seg_end = seg_start;
    let cap = (seg_start + 24).min(bytes.len());
    while seg_end < cap && is_ident_byte(bytes[seg_end]) {
        seg_end += 1;
    }
    if seg_end == seg_start || bytes.get(seg_end) != Some(&b'/') {
        return None;
    }
    let root_seg = &bytes[seg_start..seg_end];
    let is_drive_root = root_seg.len() == 1 && root_seg[0].is_ascii_lowercase();
    if !is_drive_root && !ROOTS.iter().any(|r| root_seg.eq_ignore_ascii_case(r)) {
        return None;
    }
    let end = scan_fs_path(bytes, start, false);
    // Require at least one non-empty component after `/<root>/`.
    (end > seg_end + 1).then_some(end)
}

fn format_redacted_path(raw: &str, keep_filename: bool) -> String {
    if keep_filename
        && let Some(last) = raw.rsplit(['/', '\\']).find(|s| !s.is_empty())
        && is_safe_filename(last)
    {
        return format!("<path>/{last}");
    }
    "<path>".to_owned()
}

fn is_safe_filename(seg: &str) -> bool {
    if seg.len() < 3 || seg.len() > 48 || seg.starts_with('.') || seg.ends_with('.') {
        return false;
    }
    let Some((_, ext)) = seg.rsplit_once('.') else {
        return false;
    };
    if ext.is_empty() || ext.len() > 12 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
