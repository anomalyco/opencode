//! Paths as the server reports them, ready to show: either separator (`/` or `\`), drive
//! letters (`C:\`), UNC shares (`\\server\share`) and the home folder as `~`, whatever OS this
//! client runs on (Desktop's `getFilename`, `getDirectory` and `containsDirectory` in
//! `packages/util/src/path.ts`).

mod directories;
pub use directories::Directories;

/// Both separators, for `split` and `trim_end_matches`.
pub const SEPARATORS: [char; 2] = ['/', '\\'];

/// The last segment: `acme-web` for `C:\repos\acme-web\`, `format.ts` for `src/util/format.ts`.
/// A root is its own name (`C:\`, `/`), a UNC share root its share (`share`).
pub fn basename(path: &str) -> &str {
    let path = trim(path);
    let root = root_len(path);
    if path.len() <= root {
        return if unc(path) { path[2..].rsplit(SEPARATORS).next().unwrap_or(path) } else { path };
    }
    path[root..].rsplit(SEPARATORS).next().unwrap_or(path)
}

/// Draft tabs persist only their directory. Recognize the managed scratch layout on
/// either server OS, including on restore before the session and project lists load.
pub fn is_scratch(path: &str) -> bool {
    let name = basename(path);
    name.len() == 36 && name.bytes().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        14 => b == b'4',
        _ => b.is_ascii_hexdigit(),
    }) && basename(parent(path)) == "scratch" && basename(parent(parent(path))) == "opencode"
}

/// Movie types the desktop file viewer and chat recognize (util/src/artifact.ts).
const VIDEO_EXTENSIONS: [&str; 6] = ["mp4", "m4v", "webm", "mov", "ogv", "mkv"];

pub fn is_video(path: &str) -> bool {
    basename(path).rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty() && VIDEO_EXTENSIONS.iter().any(|e| extension.eq_ignore_ascii_case(e))
    })
}

/// Cheap reject before parsing a reply a second time for standalone movie links.
pub fn mentions_video(source: &str) -> bool {
    source.match_indices('.').any(|(pos, _)| {
        let tail = &source.as_bytes()[pos + 1..];
        VIDEO_EXTENSIONS.iter().any(|e| tail.get(..e.len()).is_some_and(|t| t.eq_ignore_ascii_case(e.as_bytes())))
    })
}

/// Image, video, and audio extensions recognized in inline-code media mentions (`opencode#68464`).
pub const INLINE_IMAGE_EXTENSIONS: [&str; 9] = ["png", "jpeg", "jpg", "gif", "webp", "svg", "avif", "bmp", "ico"];
pub const INLINE_VIDEO_EXTENSIONS: [&str; 5] = ["mp4", "m4v", "mov", "webm", "ogv"];
pub const INLINE_AUDIO_EXTENSIONS: [&str; 7] = ["mp3", "wav", "ogg", "opus", "m4a", "aac", "flac"];

const INLINE_MEDIA_EXTENSION_GROUPS: [&[&str]; 3] =
    [&INLINE_IMAGE_EXTENSIONS, &INLINE_VIDEO_EXTENSIONS, &INLINE_AUDIO_EXTENSIONS];

#[inline]
fn has_inline_media_ext(tail: &[u8]) -> bool {
    let Some(&first) = tail.first() else {
        return false;
    };
    if tail.len() < 3 || !first.is_ascii_alphabetic() {
        return false;
    }
    let first_lower = first.to_ascii_lowercase();
    for group in INLINE_MEDIA_EXTENSION_GROUPS {
        for &ext in group {
            let bytes = ext.as_bytes();
            if bytes[0] == first_lower
                && tail.get(..bytes.len()).is_some_and(|head| head.eq_ignore_ascii_case(bytes))
                && !tail.get(bytes.len()).is_some_and(u8::is_ascii_alphanumeric)
            {
                return true;
            }
        }
    }
    false
}

/// Cheap zero-allocation reject before decompressing or Markdown-parsing a reply for inline-code
/// media galleries (`opencode#68464`: image, video, and audio extensions inside backtick spans).
pub fn mentions_inline_media(source: &str) -> bool {
    let bytes = source.as_bytes();
    let Some(first_tick) = bytes.iter().position(|&b| b == b'`') else {
        return false;
    };
    let last_tick = bytes.iter().rposition(|&b| b == b'`').unwrap_or(first_tick);
    if first_tick >= last_tick {
        return false;
    }
    let inner = &bytes[first_tick + 1..last_tick];
    inner.iter().enumerate().any(|(pos, &b)| {
        b == b'.'
            && pos > 0
            && inner[pos - 1] != b'`'
            && !inner[pos - 1].is_ascii_whitespace()
            && has_inline_media_ext(&inner[pos + 1..])
    })
}

/// The folder `path` is in, without a trailing separator except on a root: `src/util`,
/// `C:\repos`, `C:\`, `/`. Empty for a single segment or a root.
pub fn parent(path: &str) -> &str {
    let path = trim(path);
    let root = root_len(path);
    if path.len() <= root {
        return "";
    }
    match path[root..].rfind(SEPARATORS) {
        Some(i) => trim(&path[..root + i]),
        None => &path[..root],
    }
}

/// `path` split before its last segment, the folder part keeping its separator, for a muted
/// folder beside a file name: `("src/util/", "format.ts")`, `("", "README.md")`.
pub fn split(path: &str) -> (&str, &str) {
    let trimmed = trim(path);
    let name = basename(path);
    (&trimmed[..trimmed.len() - name.len()], name)
}

/// The last `n` segments, joined as written: `util/format.ts` for `C:\acme\src\util\format.ts` at 2.
pub fn tail(path: &str, n: usize) -> &str {
    let path = trim(path);
    let mut start = path.len();
    for _ in 0..n {
        match path[..start].rfind(SEPARATORS) {
            Some(i) => start = i,
            None => return path,
        }
    }
    &path[start + 1..]
}

/// `path` without trailing separators, a root keeping its own (`C:\`, `/`).
pub fn trim(path: &str) -> &str {
    let trimmed = path.trim_end_matches(SEPARATORS);
    let root = root_len(path);
    if trimmed.len() < root { &path[..root] } else { trimmed }
}

/// `path` with the home folder `home` shown as `~`: `~/code/acme`, `~\repos\acme-web`. Drive and
/// UNC paths compare case-insensitively.
pub fn tilde(path: &str, home: &str) -> String {
    let home = trim(home);
    let Some(head) = path.get(..home.len()).filter(|_| !home.is_empty() && home != "/") else {
        return path.to_owned();
    };
    let rest = &path[home.len()..];
    if same(head, home) && (rest.is_empty() || rest.starts_with(SEPARATORS)) { format!("~{rest}") } else { path.to_owned() }
}

/// The home folder `dir` sits in, as Desktop infers a server's (`inferHomeDirectory`,
/// `global-sync/bootstrap.ts:76-83`): `/Users/<you>`, `/home/<you>`, `/root` or
/// `C:\Users\<you>`, in `dir`'s own separators; empty when it's in none.
pub fn infer_home(dir: &str) -> String {
    let mut parts = dir.split(SEPARATORS);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(""), Some("root"), _) => {
            if dir.as_bytes().contains(&b'\\') { "\\root".to_owned() } else { "/root".to_owned() }
        }
        (Some(""), Some(top @ ("Users" | "home")), Some(you)) if !you.is_empty() => {
            let sep = if dir.as_bytes().contains(&b'\\') { '\\' } else { '/' };
            format!("{sep}{top}{sep}{you}")
        }
        (Some(drive), Some("Users"), Some(you))
            if drive.len() == 2 && drive.as_bytes()[1] == b':' && drive.as_bytes()[0].is_ascii_alphabetic() && !you.is_empty() =>
        {
            let sep = if dir.as_bytes().contains(&b'\\') { '\\' } else { '/' };
            format!("{drive}{sep}Users{sep}{you}")
        }
        _ => String::new(),
    }
}

/// Whether `path` starts at a root: `/`, `C:` or a UNC share.
pub fn is_absolute(path: &str) -> bool {
    root_len(path) > 0
}

/// The part of `path` inside `dir`, without a leading separator: `src/a.ts` for
/// `C:\acme\src/a.ts` in `C:\acme`. None outside it, and for `dir` itself.
pub fn strip_dir<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let dir = trim(dir);
    let rest = path.get(dir.len()..).filter(|_| !dir.is_empty() && same(&path[..dir.len()], dir))?;
    let inside = dir.ends_with(SEPARATORS) || rest.starts_with(SEPARATORS);
    Some(rest.trim_start_matches(SEPARATORS)).filter(|r| inside && !r.is_empty())
}

/// `a` and `b` name the same path: separators match each other, and Windows paths ignore case.
pub fn same(a: &str, b: &str) -> bool {
    let fold = windows(a) || windows(b);
    let sep = |c: u8| c == b'/' || c == b'\\';
    a.len() == b.len() && a.bytes().zip(b.bytes()).all(|(x, y)| x == y || (fold && ((sep(x) && sep(y)) || x.eq_ignore_ascii_case(&y))))
}

/// `child` is `parent` or inside it, whichever separator either uses. Drive and UNC paths
/// compare case-insensitively.
pub fn contains(parent: &str, child: &str) -> bool {
    let (parent, child) = (trim(parent), trim(child));
    !parent.is_empty() && (same(child, parent) || strip_dir(child, parent).is_some())
}

/// `path` under `directory` unless it's already absolute (`request.ts`'s `absolute`).
pub fn absolute(directory: &str, path: &str) -> String {
    if is_absolute(path) {
        return path.to_owned();
    }
    format!("{}/{path}", directory.trim_end_matches(SEPARATORS))
}

/// Joins `path` under `directory` using `directory`'s own separator (`\` for backslash-formatted
/// Windows paths or bare drive roots, otherwise `/`). When `\` is chosen, `/` inside `path` is
/// converted to `\`; on POSIX directories, `path` is kept verbatim so literal backslashes stay
/// intact. Returns `path` unchanged when already absolute or `directory` is empty, and `directory`
/// (with trailing non-root separators trimmed) when `path` is empty.
pub fn join(directory: &str, path: &str) -> String {
    if is_absolute(path) || directory.is_empty() {
        return path.to_owned();
    }
    let use_backslash = !directory.starts_with('/')
        && (directory.as_bytes().contains(&b'\\') || (windows(directory) && !directory.as_bytes().contains(&b'/')));
    let trimmed = if use_backslash {
        trim(directory)
    } else {
        let t = directory.trim_end_matches('/');
        let root = root_len(directory);
        if t.len() < root { &directory[..root] } else { t }
    };
    if path.is_empty() {
        return trimmed.to_owned();
    }
    let mut out = String::with_capacity(trimmed.len() + 1 + path.len());
    out.push_str(trimmed);
    let has_sep = if use_backslash { trimmed.ends_with(SEPARATORS) } else { trimmed.ends_with('/') };
    if !has_sep {
        out.push(if use_backslash { '\\' } else { '/' });
    }
    if use_backslash {
        for (i, seg) in path.split('/').enumerate() {
            if i > 0 {
                out.push('\\');
            }
            out.push_str(seg);
        }
    } else {
        out.push_str(path);
    }
    out
}

/// `encodeFilePath`: each segment percent-encoded as `encodeURIComponent` does, `/` kept,
/// a Windows drive rooted (`/C:/…`), and a Windows UNC path (`\\server\share\…` or
/// `//server/share/…`) placed in the authority (`server/share/…`), for a `file://` URI.
pub fn encode_path(path: &str) -> String {
    let is_unc = unc(path);
    let body = if is_unc { &path[2..] } else { path };
    let is_drive =
        |s: &str| s.len() == 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':';
    let prepend_slash = !is_unc && body.get(..2).is_some_and(is_drive);
    let mut out = String::with_capacity(body.len() + usize::from(prepend_slash));
    if prepend_slash {
        out.push('/');
    }
    let drive_idx = usize::from(!prepend_slash);
    for (i, seg) in body.split(SEPARATORS).enumerate() {
        if i > 0 {
            out.push('/');
        }
        if (!is_unc && i == drive_idx && is_drive(seg)) || (is_unc && i == 0 && is_ipv6_host(seg)) {
            out.push_str(seg);
        } else {
            out.push_str(&crate::client::encode_component(seg));
        }
    }
    out
}

fn is_ipv6_host(host: &str) -> bool {
    host.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .is_some_and(|inner| inner.parse::<std::net::Ipv6Addr>().is_ok())
}

/// A Windows path: a drive (`C:`) or a UNC share (`\\server`).
pub fn windows(path: &str) -> bool {
    drive(path) || unc(path)
}

fn drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn unc(path: &str) -> bool {
    path.len() > 2 && (path.starts_with("\\\\") || path.starts_with("//")) && !path[2..].starts_with(SEPARATORS)
}

/// How long the root is: `C:\` 3, `C:` 2, `/` 1, `\\server\share` its length, else 0.
fn root_len(path: &str) -> usize {
    if drive(path) {
        return if path[2..].starts_with(SEPARATORS) { 3 } else { 2 };
    }
    if unc(path) {
        let rest = &path[2..];
        let server = rest.find(SEPARATORS).unwrap_or(rest.len());
        let after = &rest[server..];
        let share = after.trim_start_matches(SEPARATORS);
        let skipped = after.len() - share.len();
        let end = share.find(SEPARATORS).unwrap_or(share.len());
        return 2 + server + skipped + end;
    }
    usize::from(path.starts_with(SEPARATORS))
}
