//! Parsing and local-path validation for `opencode-rune://` deep links
//! (`packages/app/src/shell/deep-links/machine.ts`, `opencode#65803`, `opencode#64180`).

/// An absolute folder on this computer: `/…` or `C:\…`. Rejects relative paths, `.`/`..`
/// segments, UNC/network shares (`\\host\share`, `//host/share`, `/net/<host>`), and control or
/// bidirectional characters (`packages/app/src/shell/deep-links/machine.ts:117-131`).
pub(crate) fn is_local_directory(directory: &str) -> bool {
    if directory.is_empty() {
        return false;
    }
    if directory.chars().any(|c| {
        c <= '\u{001f}'
            || c == '\u{007f}'
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return false;
    }
    let bytes = directory.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'/' | b'\\') && matches!(bytes[1], b'/' | b'\\') {
        return false;
    }
    let unix_abs = bytes[0] == b'/';
    let win_abs = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\');
    if !unix_abs && !win_abs {
        return false;
    }
    let mut segments = directory.split(['/', '\\']);
    let first = segments.next();
    let second = segments.next();
    if first.is_some_and(|s| s == "." || s == "..") || second.is_some_and(|s| s == "." || s == "..") {
        return false;
    }
    if segments.any(|s| s == "." || s == "..") {
        return false;
    }
    if unix_abs && second.is_some_and(|s| s.eq_ignore_ascii_case("net")) {
        return false;
    }
    true
}

/// The folder (and `new-session`'s prompt) a project link on the app's scheme `own` names:
/// `open-project?directory=`, `new-session?directory=&prompt=`, or the older `open?project=`.
pub(super) fn project(url: &str, own: &str) -> Option<(String, Option<String>)> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !scheme.eq_ignore_ascii_case(own) {
        return None;
    }
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (host, query) = rest.split_once('?')?;
    let param = |name: &str| query.split('&').find_map(|pair| pair.strip_prefix(name).and_then(|v| v.strip_prefix('='))).map(unpercent);
    let host = host.trim_end_matches('/');
    let (dir, prompt) = if host.eq_ignore_ascii_case("open") {
        (param("project")?, None)
    } else if host.eq_ignore_ascii_case("open-project") {
        (param("directory")?, None)
    } else if host.eq_ignore_ascii_case("new-session") {
        (param("directory")?, param("prompt").filter(|p| !p.is_empty()))
    } else {
        return None;
    };
    is_local_directory(&dir).then_some((dir, prompt))
}

/// The jump list's entries (`jump_list`), besides `open?project=`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Jump {
    NewWindow,
    NewSession,
    /// `session?id=<id>`: a session on the app's own server.
    Session(String),
}

pub(super) fn jump(url: &str, own: &str) -> Option<Jump> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !scheme.eq_ignore_ascii_case(own) {
        return None;
    }
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = path.trim_end_matches('/');
    if path.eq_ignore_ascii_case("new-window") {
        Some(Jump::NewWindow)
    } else if path.eq_ignore_ascii_case("new-session") && !query.split('&').any(|pair| pair.starts_with("directory=")) {
        Some(Jump::NewSession)
    } else if path.eq_ignore_ascii_case("session") {
        let id = query.split('&').find_map(|pair| pair.strip_prefix("id=")).map(unpercent)?;
        (!id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)).then_some(Jump::Session(id))
    } else {
        None
    }
}

/// The window a `<own>://console/authorized?window=<id>` link names.
pub(super) fn console_return(url: &str, own: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !scheme.eq_ignore_ascii_case(own) {
        return None;
    }
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (path, query) = rest.split_once('?')?;
    let (host, tail) = path.split_once('/')?;
    if !host.eq_ignore_ascii_case("console") || tail.trim_end_matches('/') != "authorized" {
        return None;
    }
    let id = query.split('&').find_map(|pair| pair.strip_prefix("window=")).map(unpercent)?;
    (!id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)).then_some(id)
}

/// Whether a notification click id is a single non-empty, non-traversal identifier without path
/// separators, percent-encoded separators/dots/NUL, or control characters (including NUL).
pub(super) fn is_valid_notification_id(id: &str) -> bool {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains(['/', '\\', '\0'])
        || id.chars().any(char::is_control)
    {
        return false;
    }
    let b = id.as_bytes();
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i] == b'%'
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            && matches!(v, b'/' | b'\\' | b'.' | b'\0')
        {
            return false;
        }
        i += 1;
    }
    true
}

/// Extracts and validates the raw notification ID segment from `<scheme>://notification/<id>?…`,
/// rejecting empty IDs, trailing-slash-only paths, extra path segments, and raw traversal/encoded
/// separators (allowing at most one trailing `/`).
#[cfg(windows)]
fn raw_notification_parts(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, raw_id) = path.split_once('/')?;
    if !host.eq_ignore_ascii_case("notification") {
        return None;
    }
    let raw_id = raw_id.strip_suffix('/').unwrap_or(raw_id);
    is_valid_notification_id(raw_id).then_some((scheme, raw_id, query))
}

#[cfg(windows)]
pub(super) fn is_valid_notification_path(url: &str) -> bool {
    raw_notification_parts(url).is_some()
}

/// Parses a Windows protocol-activated notification link (`<own>://notification/<id>?<query>`)
/// when `rune_notify::click_from_url` returns `None` (before `settle_identity` adopts `SCHEME`
/// off-thread after Frame 0, or when running as `Identity::Copy`). Matches `rune-notify`'s
/// RFC 3986 percent encoding (preserving `+` literally and sorting `info` pairs).
#[cfg(windows)]
pub(super) fn notification_click(url: &str, own: &str) -> Option<rune_notify::Click> {
    let (scheme, raw_id, query) = raw_notification_parts(url)?;
    if !scheme.eq_ignore_ascii_case(own) {
        return None;
    }
    let id = decode_percent(raw_id, false);
    if !is_valid_notification_id(&id) {
        return None;
    }
    let mut info: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (decode_percent(k, false), decode_percent(v, false))
        })
        .collect();
    info.sort_unstable();
    Some(rune_notify::Click { id, info })
}

/// A query value: `%XX` escapes and `+` for a space, as `URLSearchParams` reads it.
fn unpercent(s: &str) -> String {
    decode_percent(s, true)
}

fn decode_percent(s: &str, plus_as_space: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| {
                std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .flatten();
        match (b[i], hex) {
            (_, Some(v)) => {
                out.push(v);
                i += 3;
            }
            (b'+', None) if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            (c, None) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

