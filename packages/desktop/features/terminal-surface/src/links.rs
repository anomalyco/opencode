//! What Ctrl+click (⌘-click on macOS) on terminal output opens: the cell's OSC 8 link, else a web
//! address or a file reference in the line under the pointer, joined across soft wraps.
//!
//! | Under the pointer | Opens |
//! | --- | --- |
//! | An OSC 8 hyperlink | Its URI |
//! | `https://…`, `http://…`, `file://…` (balanced brackets kept, trailing punctuation dropped) | The address |
//! | `src/a.rs:12:5`, `src/a.rs:12`, `src\a.ts(12,5)`, `File "a.py", line 9`, a bare `src/a.rs` | The file in the side viewer at that line, resolved against the shell's folder |

use rune::{KeyPlatform, Mods, Tx};
use terminal::{CellFlags, TerminalSnapshot};

use crate::TerminalSurfaceHost;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Url(String),
    File { path: String, line: Option<u32> },
}

/// The line under (`col`, `row`): its text, joined across soft wraps, and for each char the
/// viewport cell it starts in; `at` is the byte offset of the char under the pointer.
struct Line {
    text: String,
    cells: Vec<(u16, u16)>,
    at: usize,
}

fn line_at(snap: &TerminalSnapshot, col: u16, row: u16) -> Option<Line> {
    let rows = &snap.screen_rows;
    let r = usize::from(row);
    rows.get(r)?;
    let mut first = r;
    while first > 0 && rows[first - 1].wrapped {
        first -= 1;
    }
    let mut last = r;
    while rows[last].wrapped && last + 1 < rows.len() {
        last += 1;
    }
    let cols = usize::from(snap.cols);
    let cap: usize = rows[first..=last]
        .iter()
        .map(|row_data| if row_data.wrapped { row_data.cells.len().max(cols) } else { row_data.cells.len() })
        .sum();
    let (mut text, mut cells, mut at, mut last_char_byte) = (String::with_capacity(cap), Vec::with_capacity(cap), None, 0usize);
    for (ri, row_data) in rows.iter().enumerate().take(last + 1).skip(first) {
        for (ci, cell) in row_data.cells.iter().enumerate() {
            let here = (ci as u16, ri as u16);
            if cell.flags.contains(CellFlags::WIDE_SPACER_TAIL) {
                if here == (col, row) {
                    at = Some(last_char_byte);
                }
                continue;
            }
            if here == (col, row) {
                at = Some(text.len());
            }
            if let Some(ch) = cell.grapheme.single_char() {
                last_char_byte = text.len();
                text.push(ch);
                cells.push(here);
            } else if cell.grapheme.is_empty() {
                last_char_byte = text.len();
                text.push(' ');
                cells.push(here);
            } else {
                let cluster = row_data.cluster_str(cell.grapheme);
                if cluster.is_empty() {
                    last_char_byte = text.len();
                    text.push(' ');
                    cells.push(here);
                } else {
                    // Combining marks ride on their cell.
                    for ch in cluster.chars() {
                        last_char_byte = text.len();
                        text.push(ch);
                        cells.push(here);
                    }
                }
            }
        }
        if row_data.wrapped && row_data.cells.len() < cols {
            for ci in row_data.cells.len()..cols {
                let here = (ci as u16, ri as u16);
                if here == (col, row) {
                    at = Some(text.len());
                }
                last_char_byte = text.len();
                text.push(' ');
                cells.push(here);
            }
        }
    }
    Some(Line { text, cells, at: at? })
}

#[inline]
fn is_token_stop(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|')
}

/// Fast O(1) rejection when (`col`, `row`) is out of bounds or holds a token-stop cell (empty
/// space or quote/angle/pipe) that can never belong to a plain URL or file reference.
#[inline]
fn cell_is_plain_stop(snap: &TerminalSnapshot, col: u16, row: u16) -> bool {
    let Some(cell) = snap
        .screen_rows
        .get(usize::from(row))
        .and_then(|r| r.cells.get(usize::from(col)))
    else {
        return true;
    };
    if cell.flags.contains(CellFlags::WIDE_SPACER_TAIL) {
        return false;
    }
    match cell.grapheme.single_char() {
        Some(ch) => is_token_stop(ch),
        None => cell.grapheme.is_empty(),
    }
}

/// Returns `row_data.text` directly in O(1) when `row` is a single non-wrapped row whose cells
/// map 1:1 (1 ASCII byte == 1 display column, width 1) with zero wide/spacer/multi-codepoint clusters.
#[inline]
fn single_row_ascii_text(snap: &TerminalSnapshot, col: u16, row: u16) -> Option<&str> {
    let rows = &snap.screen_rows;
    let r = usize::from(row);
    let row_data = rows.get(r)?;
    if !row_data.ascii_1to1 || usize::from(col) >= row_data.cells.len() {
        return None;
    }
    if (r > 0 && rows[r - 1].wrapped) || (row_data.wrapped && r + 1 < rows.len()) {
        return None;
    }
    Some(&*row_data.text)
}

/// The byte range inside `text` covered by a URL or file reference within `text[start..end]`.
fn link_byte_range(text: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let word = &text[start..end];
    let rest = &text[end..];
    match url_slice(word) {
        Some((offset, u)) => Some((start + offset, start + offset + u.len())),
        None if parse_file(word, rest).is_some() => {
            Some((start, start + word.trim_end_matches(['.', ',', ';', ':', ')', ']']).len()))
        }
        None => None,
    }
}

/// The web address or file reference under (`col`, `row`).
pub fn at(snap: &TerminalSnapshot, col: u16, row: u16) -> Option<Target> {
    if cell_is_plain_stop(snap, col, row) {
        return None;
    }
    if let Some(text) = single_row_ascii_text(snap, col, row) {
        let (start, end) = token(text, usize::from(col))?;
        let word = &text[start..end];
        if let Some((_, url)) = url_slice(word) {
            return Some(Target::Url(url.to_owned()));
        }
        return file(word, &text[end..]);
    }
    let line = line_at(snap, col, row)?;
    let (start, end) = token(&line.text, line.at)?;
    let word = &line.text[start..end];
    if let Some((_, url)) = url_slice(word) {
        return Some(Target::Url(url.to_owned()));
    }
    file(word, &line.text[end..])
}

/// Whether (`col`, `row`) sits on an OSC 8 hyperlink or a plain web/file URL (the links
/// Shift+click opens without Ctrl/⌘, matching Official `terminal-key-event.ts:44-56`).
pub fn is_url_at(snap: &TerminalSnapshot, col: u16, row: u16) -> bool {
    let linked = snap
        .screen_rows
        .get(usize::from(row))
        .and_then(|r| r.cells.get(usize::from(col)))
        .is_some_and(|c| c.flags.contains(CellFlags::HYPERLINK));
    if linked {
        return true;
    }
    if cell_is_plain_stop(snap, col, row) {
        return false;
    }
    if let Some(text) = single_row_ascii_text(snap, col, row) {
        return token(text, usize::from(col))
            .is_some_and(|(start, end)| url_slice(&text[start..end]).is_some());
    }
    let Some(line) = line_at(snap, col, row) else { return false };
    let Some((start, end)) = token(&line.text, line.at) else { return false };
    url_slice(&line.text[start..end]).is_some()
}

/// The cells of the link under (`col`, `row`), a run per row (row, first column, the column past
/// its last): the cell's OSC 8 run, else the address or file reference [`at`] reads there. Empty
/// off a link.
pub fn span(snap: &TerminalSnapshot, col: u16, row: u16) -> Vec<(u16, u16, u16)> {
    let Some(cells) = snap.screen_rows.get(usize::from(row)).map(|r| &r.cells) else { return Vec::new() };
    let linked = |i: usize| cells.get(i).is_some_and(|c| c.flags.contains(CellFlags::HYPERLINK));
    if linked(usize::from(col)) {
        let (mut a, mut b) = (usize::from(col), usize::from(col) + 1);
        while a > 0 && linked(a - 1) {
            a -= 1;
        }
        while linked(b) {
            b += 1;
        }
        return vec![(row, a as u16, b as u16)];
    }
    if cell_is_plain_stop(snap, col, row) {
        return Vec::new();
    }
    if let Some(text) = single_row_ascii_text(snap, col, row) {
        let Some((start, end)) = token(text, usize::from(col)) else {
            return Vec::new();
        };
        let Some((byte_from, byte_end)) = link_byte_range(text, start, end) else {
            return Vec::new();
        };
        return if byte_from < byte_end {
            vec![(row, byte_from as u16, byte_end as u16)]
        } else {
            Vec::new()
        };
    }
    let Some(line) = line_at(snap, col, row) else { return Vec::new() };
    let Some((start, end)) = token(&line.text, line.at) else { return Vec::new() };
    let Some((byte_from, byte_end)) = link_byte_range(&line.text, start, end) else {
        return Vec::new();
    };
    let (char_from, char_end) = if line.text.is_ascii() {
        (byte_from, byte_end)
    } else {
        let from = line.text[..byte_from].chars().count();
        (from, from + line.text[byte_from..byte_end].chars().count())
    };
    let mut runs: Vec<(u16, u16, u16)> = Vec::new();
    for &(c, r) in &line.cells[char_from..char_end.min(line.cells.len())] {
        let width = snap.screen_rows.get(usize::from(r)).and_then(|row| row.cells.get(usize::from(c))).map_or(1, |cell| u16::from(cell.width.max(1)));
        match runs.last_mut() {
            Some(run) if run.0 == r && c < run.2 + 1 => run.2 = run.2.max(c + width),
            _ => runs.push((r, c, c + width)),
        }
    }
    runs
}

/// The byte range of non-space characters around `at`, without the quotes and brackets that wrap it.
fn token(text: &str, at: usize) -> Option<(usize, usize)> {
    let ch = text.get(at..)?.chars().next()?;
    if is_token_stop(ch) {
        return None;
    }
    let mut start = text[..at]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| !is_token_stop(c))
        .last()
        .map_or(at, |(i, _)| i);
    let end = text[at..]
        .char_indices()
        .find(|&(_, c)| is_token_stop(c))
        .map_or(text.len(), |(i, _)| at + i);
    // An opening bracket before the word, and its closer, aren't part of it (`(see x.rs:3)`).
    while start < end && matches!(text.as_bytes()[start], b'(' | b'[' | b'{') {
        start += 1;
    }
    Some((start, end)).filter(|(s, e)| s < e && *s <= at)
}

fn url_slice(word: &str) -> Option<(usize, &str)> {
    let start = ["https://", "http://", "file://"].iter().filter_map(|p| word.find(p)).min()?;
    let mut url = &word[start..];
    // Trailing punctuation ends a sentence, not the address; a closing bracket stays only when
    // the address opened it (`https://en.wikipedia.org/wiki/Rust_(language)`).
    loop {
        let trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let trimmed = match trimmed.as_bytes().last().copied() {
            Some(b @ (b')' | b']' | b'}')) => {
                let open = match b { b')' => b'(', b']' => b'[', _ => b'{' };
                let (mut opens, mut closes) = (0usize, 0usize);
                for &x in trimmed.as_bytes() {
                    if x == open {
                        opens += 1;
                    } else if x == b {
                        closes += 1;
                    }
                }
                if opens < closes { &trimmed[..trimmed.len() - 1] } else { trimmed }
            }
            _ => trimmed,
        };
        if trimmed.len() == url.len() {
            break;
        }
        url = trimmed;
    }
    (url.len() > url.find("://")? + 3).then_some((start, url))
}

/// `path:line:col`, `path:line`, `path(line,col)`, `path(line)`, a quoted path followed by
/// `, line N` (Python), or a bare path that looks like one (a separator or an extension).
fn parse_file<'a>(word: &'a str, rest: &str) -> Option<(&'a str, Option<u32>)> {
    let word = word.trim_end_matches(['.', ',', ';', ':', ')', ']']);
    // MSVC and dotnet: `src\a.ts(12,5)`.
    if let Some(open) = word.rfind('(')
        && let Some(nums) = word[open + 1..].strip_suffix(')').or(Some(&word[open + 1..]))
        && let Some(line) = nums.split(',').next().and_then(|n| n.trim().parse::<u32>().ok())
    {
        return looks_like_path(&word[..open]).then_some((&word[..open], Some(line)));
    }
    // `path:12:5` and `path:12`; a drive letter's colon (`C:\x`) isn't one.
    let mut path = word;
    let mut line = None;
    for _ in 0..2 {
        if let Some(i) = path.rfind(':').filter(|&i| i > 1)
            && let Ok(n) = path[i + 1..].parse::<u32>()
        {
            line = Some(n);
            path = &path[..i];
        }
    }
    // Python's `File "a.py", line 9`.
    if line.is_none()
        && let Some(n) = rest.trim_start_matches(['"', '\'']).trim_start().strip_prefix(", line ").or_else(|| rest.trim_start_matches(['"', '\'']).strip_prefix(", line "))
    {
        line = n.split(|c: char| !c.is_ascii_digit()).next().and_then(|d| d.parse().ok());
    }
    looks_like_path(path).then_some((path, line))
}

fn file(word: &str, rest: &str) -> Option<Target> {
    parse_file(word, rest).map(|(path, line)| Target::File { path: path.to_owned(), line })
}

fn looks_like_path(p: &str) -> bool {
    if p.is_empty() || p.len() > 1024 || p.contains("://") {
        return false;
    }
    let name = p.rsplit(['/', '\\']).next().unwrap_or(p);
    let ext = name.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty() && ext.len() <= 12 && ext.bytes().all(|b| b.is_ascii_alphanumeric()));
    let separated = p.contains(['/', '\\']) && !name.is_empty();
    // A version number or a time isn't a file (`1.2.3`, `12:30`).
    let numeric = name.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    (ext || separated) && !numeric
}

#[cfg(not(target_arch = "wasm32"))]
fn local_hostname() -> Option<&'static str> {
    static HOSTNAME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOSTNAME
        .get_or_init(|| {
            #[cfg(windows)]
            {
                std::env::var_os("COMPUTERNAME")
                    .or_else(|| std::env::var_os("HOSTNAME"))
                    .and_then(|v| v.into_string().ok())
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            }
            #[cfg(target_os = "linux")]
            {
                std::fs::read_to_string("/proc/sys/kernel/hostname")
                    .or_else(|_| std::fs::read_to_string("/etc/hostname"))
                    .ok()
                    .or_else(|| std::env::var_os("HOSTNAME").and_then(|v| v.into_string().ok()))
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            }
            #[cfg(target_os = "macos")]
            {
                std::env::var_os("HOSTNAME")
                    .or_else(|| std::env::var_os("HOST"))
                    .and_then(|v| v.into_string().ok())
                    .or_else(|| {
                        let out = std::process::Command::new("/bin/hostname").output().ok()?;
                        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
                    })
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            }
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
            {
                std::env::var_os("HOSTNAME")
                    .and_then(|v| v.into_string().ok())
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            }
        })
        .as_deref()
}

#[cfg(not(target_arch = "wasm32"))]
fn strip_dot_local(host: &str) -> &str {
    host.len()
        .checked_sub(6)
        .filter(|&i| host.is_char_boundary(i) && host[i..].eq_ignore_ascii_case(".local"))
        .map_or(host, |i| &host[..i])
}

/// Whether the `host` authority in an OSC 7 `file://<host>/<path>` URI names this machine.
fn is_local_osc7_host(host: &str) -> bool {
    let host = host.trim();
    if host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || matches!(host, "127.0.0.1" | "::1" | "[::1]")
    {
        return true;
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(local) = local_hostname() else {
            return false;
        };
        host.eq_ignore_ascii_case(local)
            || strip_dot_local(host).eq_ignore_ascii_case(strip_dot_local(local))
    }
}

/// The shell's folder as a path: OSC 7's `file://host/path` (percent-decoded; `/C:/x` is `C:/x`),
/// or the plain path of Windows Terminal's OSC 9;9 (Nushell and PowerShell prompts send it,
/// sometimes quoted), else the folder the terminal started in. On local servers (`is_local`),
/// rejects non-local OSC 7 hosts (e.g. from an SSH session inside a local terminal); on remote
/// servers, accepts valid remote host authorities while still rejecting malformed hosts and UNC paths.
pub fn shell_folder(snap: &TerminalSnapshot, started_in: &str, is_local: bool) -> String {
    let rest = if snap.pwd.len() >= 7 && snap.pwd.as_bytes()[..7].eq_ignore_ascii_case(b"file://") {
        &snap.pwd[7..]
    } else {
        let plain = snap.pwd.trim().trim_matches('"');
        return if plain.is_empty() { started_in.to_owned() } else { plain.to_owned() };
    };
    let Some(slash) = rest.find('/') else {
        return started_in.to_owned();
    };
    let (host, path) = (&rest[..slash], &rest[slash..]);
    if path.starts_with("//") {
        return started_in.to_owned();
    }
    let decoded_host: std::borrow::Cow<'_, str> = if host.as_bytes().contains(&b'%') {
        std::borrow::Cow::Owned(percent_decode(host))
    } else {
        std::borrow::Cow::Borrowed(host)
    };
    if decoded_host.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return started_in.to_owned();
    }
    if is_local && !is_local_osc7_host(&decoded_host) {
        return started_in.to_owned();
    }
    let decoded = percent_decode(path);
    if decoded.is_empty() || decoded.starts_with("//") || decoded.starts_with("/\\") || decoded.starts_with('\\') {
        return started_in.to_owned();
    }
    let b = decoded.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        return decoded[1..].to_owned();
    }
    // A Windows server's shells: Git Bash says `/c/x` and WSL `/mnt/c/x` for `C:/x`; a folder only
    // WSL has (`/home/u`) is none the server can start in, so the terminal's own is used.
    let windows = started_in.as_bytes().get(1) == Some(&b':');
    let drive = decoded.strip_prefix("/mnt").unwrap_or(&decoded);
    match drive.as_bytes() {
        [b'/', d, rest @ ..] if windows && d.is_ascii_alphabetic() && (rest.is_empty() || rest[0] == b'/') => format!("{}:{}", char::from(d.to_ascii_uppercase()), if rest.is_empty() { "/" } else { &drive[2..] }),
        _ if windows => started_in.to_owned(),
        _ => decoded,
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    if !b.contains(&b'%') {
        return s.to_owned();
    }
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(hi), Some(lo)) = (b.get(i + 1).copied().and_then(hex_nibble), b.get(i + 2).copied().and_then(hex_nibble))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `mods` holds the primary link-follow modifier for `platform`: `⌘` on macOS
/// (excluding `Ctrl`, since `Mods::cmd` is `logo || ctrl` on `wasm32`), else `Ctrl`.
pub(crate) fn primary_link_mod(mods: Mods, platform: KeyPlatform) -> bool {
    if platform == KeyPlatform::Mac { mods.cmd && !mods.ctrl } else { mods.ctrl }
}

/// Ctrl+click (⌘-click) or Shift+click at (`col`, `row`) of terminal `tid`: opens the cell's OSC 8
/// link (with confirmation when the target differs from the visible text or uses a non-web scheme),
/// else what [`at`] finds (plain URLs for Shift+click; URLs and file references for Ctrl/⌘-click).
/// Plain web URLs route through [`TerminalSurfaceHost::open_web_link`] with `shift` so Shift+click
/// opens in the system browser (`terminal-key-event.ts:51`) and Ctrl/⌘-click obeys browser policy.
pub fn follow(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, col: u16, row: u16, tx: &mut Tx) {
    let mods = tx.mods();
    let primary = primary_link_mod(mods, tx.key_platform());
    let shift = mods.shift;
    let shift_only = shift && !primary;
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::links_follow(host, wk, tid, (col, row), (shift, shift_only), tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        follow_with_flags(host, wk, tid, (col, row), (shift, shift_only), tx);
    }
}

/// Snapshot-resolved hyperlink data returned across `TerminalCoreOps::resolve_link` so
/// `terminal_overlays` runs confirmation/dispatch without linking `at`, `shell_folder`, or
/// `TerminalSession::snapshot` / `hyperlink_at`.
pub(crate) struct ResolvedLink {
    pub(crate) osc8: Option<String>,
    pub(crate) osc8_visible: Option<String>,
    pub(crate) plain: Option<Target>,
    pub(crate) folder: String,
}

pub(crate) fn resolve_at(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    col: u16,
    row: u16,
) -> Option<ResolvedLink> {
    let is_local = crate::ops::live_terminals(host).is_none_or(|(srv, _)| srv.is_local());
    crate::ops::terminal_tab_mut(host, wk, tid).map(|t| {
        let snap = t.session.snapshot();
        let linked = snap
            .screen_rows
            .get(usize::from(row))
            .and_then(|r| r.cells.get(usize::from(col)))
            .is_some_and(|c| c.flags.contains(CellFlags::HYPERLINK));
        let osc8 = linked
            .then(|| {
                snap.hyperlink_at(col, row).map(str::to_owned).or_else(|| {
                    snap.hyperlinks
                        .as_ref()
                        .is_some_and(|h| h.truncated)
                        .then(|| t.session.hyperlink_at(col, row))
                        .flatten()
                })
            })
            .flatten();
        let osc8_visible = osc8.as_ref().map(|_| {
            let Some(row_data) = snap.screen_rows.get(usize::from(row)) else {
                return String::new();
            };
            let cells = &*row_data.cells;
            let mut a = usize::from(col);
            while a > 0 && cells.get(a - 1).is_some_and(|c| c.flags.contains(CellFlags::HYPERLINK)) {
                a -= 1;
            }
            let mut b = usize::from(col) + 1;
            while cells.get(b).is_some_and(|c| c.flags.contains(CellFlags::HYPERLINK)) {
                b += 1;
            }
            let mut visible = String::new();
            for c in &cells[a..b] {
                if !c.flags.contains(CellFlags::WIDE_SPACER_TAIL) {
                    row_data.push_cell_text(c, &mut visible);
                }
            }
            visible.trim().to_owned()
        });
        let plain = if osc8.is_none() { at(&snap, col, row) } else { None };
        let folder = shell_folder(&snap, &t.cwd, is_local);
        ResolvedLink { osc8, osc8_visible, plain, folder }
    })
}

/// The OSC 8 confirm question for a followed link: the modal on either platform, but code
/// already inside `terminal_overlays` (wasm) skips the overlay-load request (`ask_loaded`).
fn ask_osc8(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    sid: &str,
    visible: String,
    url: String,
    shift: bool,
    tx: &mut Tx,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = tx;
        crate::osc8::ask_loaded(host, crate::osc8::Pending { ws: wk.to_owned(), sid: sid.to_owned(), visible, url, shift });
    }
    #[cfg(not(target_arch = "wasm32"))]
    crate::osc8::ask(host, crate::osc8::Pending { ws: wk.to_owned(), sid: sid.to_owned(), visible, url, shift }, tx);
}

pub(crate) fn follow_with_flags(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    (col, row): (u16, u16),
    (shift, shift_only): (bool, bool),
    tx: &mut Tx,
) {
    #[cfg(target_arch = "wasm32")]
    let Some(ResolvedLink { osc8, osc8_visible, plain, folder }) =
        crate::split_bridge::core_ops::resolve_link(host, wk, tid, col, row)
    else {
        return;
    };
    #[cfg(not(target_arch = "wasm32"))]
    let Some(ResolvedLink { osc8, osc8_visible, plain, folder }) =
        resolve_at(host, wk, tid, col, row)
    else {
        return;
    };
    let sid = wk.split_once('\0').map_or("", |(_, s)| s).to_owned();
    if let Some(url) = osc8 {
        let visible = osc8_visible.unwrap_or_default();
        if browser_policy::is_http_with_credentials(&url) {
            host.open_web_link(&sid, &url, shift, tx);
            return;
        }
        if browser_policy::is_raw_unc_href(&url) {
            host.open_link(&sid, &url, tx);
            return;
        }
        let is_file = url.trim().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"));
        if is_file {
            if browser_policy::osc8_needs_confirm(&visible, &url) {
                ask_osc8(host, wk, &sid, visible, url, shift, tx);
            } else {
                host.open_link(&sid, &url, tx);
            }
            return;
        }
        if browser_policy::osc8_needs_confirm(&visible, &url) {
            ask_osc8(host, wk, &sid, visible, url, shift, tx);
            return;
        }
        host.open_web_link(&sid, &url, shift, tx);
        return;
    }
    let Some(target) = plain else { return };
    let href = match target {
        Target::Url(url) if !url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://")) => {
            host.open_web_link(&sid, &url, shift, tx);
            return;
        }
        Target::Url(url) => url,
        Target::File { .. } if shift_only => return,
        Target::File { path, line } => {
            let path = path.replace('\\', "/");
            let abs = if opencode_kit::path::is_absolute(&path) || folder.is_empty() {
                path
            } else {
                [folder.replace('\\', "/").trim_end_matches('/'), "/", path.trim_start_matches("./")].concat()
            };
            match line {
                Some(n) => format!("{abs}:{n}"),
                None => abs,
            }
        }
    };
    host.open_link(&sid, &href, tx);
}
