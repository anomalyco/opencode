//! Paths as the server reports them, ready to show: either separator (`/` or `\`), drive
//! letters (`C:\`), UNC shares (`\\server\share`) and the home folder as `~`, whatever OS this
//! client runs on (Desktop's `getFilename`, `getDirectory` and `containsDirectory` in
//! `packages/util/src/path.ts`).

use std::borrow::Cow;

pub(crate) mod directories;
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

/// Sessions from the removed `no_project` experiment live in managed scratch folders. Draft tabs
/// persist only their directory, so recognize the layout on either server OS, including on restore
/// before the session and project lists load.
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

const fn first_letter_mask(groups: &[&[&str]]) -> u32 {
    let mut mask = 0u32;
    let mut g = 0;
    while g < groups.len() {
        let mut i = 0;
        while i < groups[g].len() {
            mask |= 1u32 << (groups[g][i].as_bytes()[0] - b'a');
            i += 1;
        }
        g += 1;
    }
    mask
}

const VIDEO_FIRST_MASK: u32 = first_letter_mask(&[&VIDEO_EXTENSIONS]);

pub fn is_audio(path: &str) -> bool {
    basename(path).rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty() && INLINE_AUDIO_EXTENSIONS.iter().any(|e| extension.eq_ignore_ascii_case(e))
    })
}

/// Cheap reject before parsing a reply a second time for standalone movie links.
pub fn mentions_video(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut pos = 0;
    while let Some(off) = memchr::memchr(b'.', &bytes[pos..]) {
        let tail = &bytes[pos + off + 1..];
        if let Some(&first) = tail.first()
            && first.is_ascii_alphabetic()
            && (VIDEO_FIRST_MASK & (1u32 << (first.to_ascii_lowercase() - b'a'))) != 0
            && VIDEO_EXTENSIONS.iter().any(|e| tail.get(..e.len()).is_some_and(|t| t.eq_ignore_ascii_case(e.as_bytes())))
        {
            return true;
        }
        pos += off + 1;
    }
    false
}

/// Image, video, and audio extensions recognized in inline-code media mentions (`opencode#68464`).
pub const INLINE_IMAGE_EXTENSIONS: [&str; 9] = ["png", "jpeg", "jpg", "gif", "webp", "svg", "avif", "bmp", "ico"];
pub const INLINE_VIDEO_EXTENSIONS: [&str; 5] = ["mp4", "m4v", "mov", "webm", "ogv"];
pub const INLINE_AUDIO_EXTENSIONS: [&str; 7] = ["mp3", "wav", "ogg", "opus", "m4a", "aac", "flac"];

const INLINE_MEDIA_EXTENSION_GROUPS: [&[&str]; 3] =
    [&INLINE_IMAGE_EXTENSIONS, &INLINE_VIDEO_EXTENSIONS, &INLINE_AUDIO_EXTENSIONS];

const INLINE_MEDIA_FIRST_MASK: u32 = first_letter_mask(&INLINE_MEDIA_EXTENSION_GROUPS);

#[inline]
fn has_inline_media_ext(tail: &[u8]) -> bool {
    let Some(&first) = tail.first() else {
        return false;
    };
    if tail.len() < 3 || !first.is_ascii_alphabetic() {
        return false;
    }
    let first_lower = first.to_ascii_lowercase();
    if (INLINE_MEDIA_FIRST_MASK & (1u32 << (first_lower - b'a'))) == 0 {
        return false;
    }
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
    let Some(first_tick) = memchr::memchr(b'`', bytes) else {
        return false;
    };
    let Some(last_off) = memchr::memrchr(b'`', &bytes[first_tick + 1..]) else {
        return false;
    };
    let inner = &bytes[first_tick + 1..first_tick + 1 + last_off];
    let mut pos = 0;
    while let Some(off) = memchr::memchr(b'.', &inner[pos..]) {
        let dot = pos + off;
        if dot > 0
            && inner[dot - 1] != b'`'
            && !inner[dot - 1].is_ascii_whitespace()
            && has_inline_media_ext(&inner[dot + 1..])
        {
            return true;
        }
        pos = dot + 1;
    }
    false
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
    if a.as_bytes() == b.as_bytes() {
        return true;
    }
    if a.len() != b.len() || (!windows(a) && !windows(b)) {
        return false;
    }
    let sep = |c: u8| c == b'/' || c == b'\\';
    a.bytes().zip(b.bytes()).all(|(x, y)| x == y || (sep(x) && sep(y)) || x.eq_ignore_ascii_case(&y))
}

/// `comparablePath` (`packages/util/src/path.ts:51-74`): forward slashes for Windows paths, no
/// trailing slash except on roots (`/` and bare ASCII drives such as `C:/`).
pub fn comparable_path(path: &str) -> String {
    ComparableDir::parse(path).to_comparable()
}

/// `comparablePathKey` (`packages/util/src/path.ts:51-74`): applies [`comparable_path`] and
/// lowercases Windows drive (`^[a-z]:/`) and UNC (`//`) paths so `C:\Repos\x` and `c:\repos\x`
/// compare equal while POSIX paths stay case-sensitive.
pub fn same_directory_key(path: &str) -> String {
    ComparableDir::parse(path).to_key()
}

/// Borrow-when-normalized counterpart to [`same_directory_key`] (`packages/util/src/path.ts:51-74`),
/// returning byte-identical output across POSIX, Windows drive, and UNC paths without allocating
/// when no slash replacement, drive-root slash insertion, or case folding is required.
pub fn same_directory_cow(path: &str) -> Cow<'_, str> {
    let dir = ComparableDir::parse(path);
    if (dir.windows_sep && dir.body.as_bytes().contains(&b'\\'))
        || (dir.fold_case
            && dir
                .body
                .bytes()
                .any(|c| !c.is_ascii() || c.is_ascii_uppercase()))
    {
        return Cow::Owned(dir.to_key());
    }
    if dir.append_slash {
        return if path.as_bytes().get(2) == Some(&b'/') {
            Cow::Borrowed(&path[..3])
        } else {
            Cow::Owned(dir.to_key())
        };
    }
    Cow::Borrowed(dir.body)
}

/// `sameDirectory` (`packages/util/src/path.ts:51-74`): compares two directory paths by
/// [`same_directory_key`], zero-allocation for POSIX and ASCII Windows/UNC paths.
///
/// Unlike [`same`], this trims trailing slashes (preserving literal trailing `\` on POSIX paths),
/// appends `/` to bare ASCII drive roots (`C:` matches `C:\`), and folds case only on Windows
/// drive (`^[a-z]:/`) and UNC (`//`) paths, falling back to `to_lowercase` for non-ASCII
/// Windows/UNC paths.
pub fn same_directory(a: &str, b: &str) -> bool {
    let (a, b) = (ComparableDir::parse(a), ComparableDir::parse(b));
    if (!a.fold_case || a.body.is_ascii()) && (!b.fold_case || b.body.is_ascii()) {
        let len = a.body.len() + usize::from(a.append_slash);
        return len == b.body.len() + usize::from(b.append_slash)
            && (0..len).all(|i| a.byte_at(i) == b.byte_at(i));
    }
    a.to_key() == b.to_key()
}

/// Borrowed decomposition of a path matching `packages/util/src/path.ts:51-63`.
struct ComparableDir<'a> {
    body: &'a str,
    append_slash: bool,
    windows_sep: bool,
    fold_case: bool,
}

impl<'a> ComparableDir<'a> {
    fn parse(path: &'a str) -> Self {
        let windows_sep = path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\");
        let trimmed = if windows_sep {
            path.trim_end_matches(SEPARATORS)
        } else {
            path.trim_end_matches('/')
        };
        let is_root = trimmed.is_empty()
            && (path.starts_with('/') || (windows_sep && path.starts_with('\\')));
        let (body, append_slash) = if is_root {
            ("/", false)
        } else {
            (trimmed, trimmed.len() == 2 && drive(trimmed))
        };
        let bb = body.as_bytes();
        let is_sep = |c: u8| c == b'/' || (windows_sep && c == b'\\');
        let windows_drive = drive(body) && (append_slash || bb.get(2).copied().is_some_and(is_sep));
        let is_unc = bb.len() >= 2 && is_sep(bb[0]) && is_sep(bb[1]);
        Self {
            body,
            append_slash,
            windows_sep,
            fold_case: windows_drive || is_unc,
        }
    }

    fn to_comparable(&self) -> String {
        let mut out = if self.windows_sep && self.body.as_bytes().contains(&b'\\') {
            self.body.replace('\\', "/")
        } else {
            let mut s = String::with_capacity(self.body.len() + usize::from(self.append_slash));
            s.push_str(self.body);
            s
        };
        if self.append_slash {
            out.push('/');
        }
        out
    }

    fn to_key(&self) -> String {
        let mut key = self.to_comparable();
        if !self.fold_case {
            return key;
        }
        // ASCII paths fold in place (identical to `to_lowercase` for ASCII) without a second
        // allocation; non-ASCII paths keep the full Unicode fold.
        if key.is_ascii() {
            key.make_ascii_lowercase();
            key
        } else {
            key.to_lowercase()
        }
    }

    fn byte_at(&self, i: usize) -> u8 {
        let c = match self.body.as_bytes().get(i).copied().unwrap_or(b'/') {
            b'\\' if self.windows_sep => b'/',
            other => other,
        };
        if self.fold_case {
            c.to_ascii_lowercase()
        } else {
            c
        }
    }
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
