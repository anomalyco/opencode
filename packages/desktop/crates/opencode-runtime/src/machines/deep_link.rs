//! Parsing and local-path validation for `opencode-rune://` deep links
//! (`packages/app/src/shell/deep-links/machine.ts`, `opencode#65803`, `opencode#64180`).

/// An absolute folder on this computer: `/…` or `C:\…`. Rejects relative paths, `.`/`..`
/// segments, UNC/network shares (`\\host\share`, `//host/share`, `/net/<host>`), and control or
/// bidirectional characters (`packages/app/src/shell/deep-links/machine.ts:117-131`).
pub fn is_local_directory(directory: &str) -> bool {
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
pub fn project(url: &str, own: &str) -> Option<(String, Option<String>)> {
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
pub enum Jump {
    NewWindow,
    NewSession,
    /// `session?id=<id>`: a session on the app's own server.
    Session(String),
}

pub fn jump(url: &str, own: &str) -> Option<Jump> {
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

/// Parses a `<own>://link#<token>`, `opencode://link#<token>`, `opencode-rune://link#<token>`,
/// or `https://opencode.ai/link#<token>` deep link (also accepting legacy `pair#`), returning
/// the canonical 22-character token with exact case preserved.
pub fn pair_code(url: &str, own: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if scheme.eq_ignore_ascii_case("https") {
        let (before, frag) = rest.split_once('#')?;
        let before = before.split_once('?').map_or(before, |(b, _)| b);
        let (host, path) = before.split_once('/')?;
        if !host.eq_ignore_ascii_case("opencode.ai") {
            return None;
        }
        let seg = path.trim_end_matches('/');
        if !seg.eq_ignore_ascii_case("link") && !seg.eq_ignore_ascii_case("pair") {
            return None;
        }
        let code = frag.trim_ascii();
        return opencode_kit::pairing::is_pair_token(code).then(|| code.to_owned());
    }
    if !scheme.eq_ignore_ascii_case(own)
        && !scheme.eq_ignore_ascii_case("opencode")
        && !scheme.eq_ignore_ascii_case("opencode-rune")
    {
        return None;
    }
    let (before, frag) = rest.split_once('#')?;
    let host = before.split_once('?').map_or(before, |(h, _)| h).trim_end_matches('/');
    if !host.eq_ignore_ascii_case("link") && !host.eq_ignore_ascii_case("pair") {
        return None;
    }
    let code = frag.trim_ascii();
    opencode_kit::pairing::is_pair_token(code).then(|| code.to_owned())
}

/// A return link from OpenCode Console, carrying the originating window identifier from
/// `?window=<id>` when present and valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsoleReturn {
    /// `<own>://console/authorized` (optionally `?window=<id>`).
    Authorized(Option<String>),
    /// `<own>://go/activated` (optionally `?window=<id>`).
    GoActivated(Option<String>),
}

/// Parses a `<own>://console/authorized` or `<own>://go/activated` return link, with or without
/// `?window=<id>`. Missing or invalid `window` values (empty, over 256 bytes, or containing control
/// characters) yield `None` so the caller falls back to the main window.
pub fn console_return(url: &str, own: &str) -> Option<ConsoleReturn> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !scheme.eq_ignore_ascii_case(own) {
        return None;
    }
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, tail) = path.split_once('/')?;
    let tail = tail.trim_end_matches('/');
    let make: fn(Option<String>) -> ConsoleReturn =
        if host.eq_ignore_ascii_case("console") && tail == "authorized" {
            ConsoleReturn::Authorized
        } else if host.eq_ignore_ascii_case("go") && tail == "activated" {
            ConsoleReturn::GoActivated
        } else {
            return None;
        };
    let window = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("window="))
        .map(unpercent)
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control));
    Some(make(window))
}

/// Whether a notification click id is a single non-empty, non-traversal identifier without path
/// separators, percent-encoded separators/dots/NUL, or control characters (including NUL).
pub fn is_valid_notification_id(id: &str) -> bool {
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

/// A query value: `%XX` escapes and `+` for a space, as `URLSearchParams` reads it.
fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()))
            .flatten();
        match (b[i], hex) {
            (_, Some(v)) => {
                out.push(v);
                i += 3;
            }
            (b'+', None) => {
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
