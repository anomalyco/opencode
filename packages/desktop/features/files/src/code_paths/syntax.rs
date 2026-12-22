//! How inline code reads as a path: its shape, its line suffix, and the path it names with `.` and
//! `..` collapsed.

/// Extensions of common files accepted by bare name (no folder separator). A bare dotted token
/// like `tools.search`, `console.log` or `foo.bar` is a dotted identifier unless it ends in a
/// known file extension (`codemode.ts`, `Cargo.toml`, `README.md`); otherwise ordinary code in
/// prose would ask `/api/fs/find` to search for it. Deliberately leaves out names that are
/// usually code properties or methods rather than files (`log`, `map`, `search`, `bar`, `length`,
/// `filter`, `get`, `set`).
const BARE_FILE_EXTENSIONS: &[&str] = &[
    "adoc", "ai", "apk", "avi", "avif", "bak", "bash", "bat", "bin", "bmp", "bz2", "c", "cc", "cfg", "cjs", "clj",
    "cljc", "cljs", "cmd", "cmake", "conf", "cpp", "crt", "cs", "csx", "css", "csv", "cts", "cue", "cxx", "dart",
    "db", "deb", "dll", "dmg", "doc", "docx", "dylib", "edn", "ejs", "env", "erl", "ex", "exe", "exs", "fish",
    "flac", "fs", "fsx", "gif", "go", "gradle", "graphql", "gz", "gql", "h", "hbs", "hcl", "heic", "hh", "hpp",
    "hrl", "hs", "htm", "html", "hxx", "ico", "ini", "ipynb", "iso", "jar", "java", "jl", "jpeg", "jpg", "js",
    "json", "json5", "jsonc", "jsx", "key", "kt", "kts", "less", "lhs", "liquid", "lock", "lua", "luau", "m",
    "m3u8", "m4a", "m4v", "markdown", "md", "mdx", "mk", "mkv", "ml", "mli", "mm", "mov", "mp3", "mp4", "mts",
    "nix", "nim", "nu", "o", "ogg", "ogv", "opus", "otf", "org", "parquet", "patch", "pdf", "pem", "php", "pkg",
    "plist", "png", "ppt", "pptx", "properties", "proto", "ps1", "psd", "psm1", "pub", "py", "pyi", "r", "rar",
    "rb", "rpm", "rs", "rst", "s", "sass", "scala", "scss", "sh", "so", "sol", "sql", "sqlite", "sqlite3", "srt",
    "styl", "sv", "svelte", "svg", "swift", "tar", "tex", "tf", "tfvars", "tgz", "tif", "tiff", "toml", "ts",
    "tsv", "tsx", "ttf", "txt", "vue", "vtt", "war", "wasm", "wat", "wav", "webm", "webp", "woff", "woff2",
    "xhtml", "xls", "xlsx", "xml", "xz", "yaml", "yml", "zig", "zip", "zsh",
];

/// Inline code that reads as a path (`inlineCodeKind` `path`): no non-space whitespace or outer
/// spaces, URL scheme, code or glob characters, nor a network share; a folder separator or a dot
/// beside a letter, a filesystem root (`/` or `<Drive>:/`), or a common file name that has none
/// (`Makefile`). Spans with spaces must keep an explicit path separator and avoid prose/CLI
/// patterns. Bare dotted identifiers need a known file extension, and parentheses/brackets are
/// accepted only as route path segments (`app/[id]/page.tsx`, `(group)/layout.tsx`), never as a
/// bare call or index expression (`tools.search(...)`, `foo.bar()`, `items[0]`).
pub fn reads_as_path(text: &str) -> bool {
    const NAMES: &[&str] = &[
        "CHANGELOG",
        "CODEOWNERS",
        "Containerfile",
        "Dockerfile",
        "Gemfile",
        "Justfile",
        "LICENSE",
        "Makefile",
        "Procfile",
        "README",
        "Rakefile",
        "Vagrantfile",
    ];
    if text.is_empty()
        || text.trim() != text
        || text.chars().any(|c| c.is_whitespace() && c != ' ')
        || has_scheme(text)
    {
        return false;
    }
    if text.contains(['{', '}', '<', '>', '"', '\'', '`', ';', '=', '|', '&', '*', ',']) || text.contains("::") {
        return false;
    }
    let has_space = text.contains(' ');
    if has_space
        && (text.starts_with("- ")
            || text.starts_with("$ ")
            || text.contains(['?', '$'])
            || [" /", "/ ", " \\", "\\ ", ": ", " -"].iter().any(|&p| text.contains(p)))
    {
        return false;
    }
    // A network share (`\\host\share`), device path, or remote `file:` URI is never probed.
    if browser_policy::is_raw_unc_href(text) {
        return false;
    }
    let path = path_line_suffix(text).0;
    if !route_expression_free(path) {
        return false;
    }
    if has_space {
        return path.contains(['/', '\\']) && path.contains(|c: char| c.is_ascii_alphabetic());
    }
    is_root_path(text)
        || NAMES.contains(&path)
        || (path.chars().any(|c| c.is_ascii_alphabetic())
            && (path.contains(['/', '\\']) || bare_file_name(path)))
}

/// Whether parentheses/brackets in `path` are route path segments rather than a code expression.
/// A route segment starts with a balanced `(...)`, `[...]` or `[[...]]` group (optionally followed
/// by an extension such as `[id].tsx`), and brackets are never accepted without a folder separator,
/// so `tools.search(...)`, `foo.bar()`, `a.b(c)` and `items[0]` are rejected while
/// `app/[id]/page.tsx` and `(group)/layout.tsx` stay paths.
fn route_expression_free(path: &str) -> bool {
    if !path.contains(['(', ')', '[', ']']) {
        return true;
    }
    if !path.contains(['/', '\\']) {
        return false;
    }
    path.split(['/', '\\']).all(route_segment)
}

fn route_segment(segment: &str) -> bool {
    if !segment.contains(['(', ')', '[', ']']) {
        return true;
    }
    let bytes = segment.as_bytes();
    let mut stack = [0u8; 8];
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'[' => {
                if depth == stack.len() {
                    return false;
                }
                stack[depth] = bytes[i];
                depth += 1;
            }
            b')' => {
                if depth == 0 || stack[depth - 1] != b'(' {
                    return false;
                }
                depth -= 1;
            }
            b']' => {
                if depth == 0 || stack[depth - 1] != b'[' {
                    return false;
                }
                depth -= 1;
            }
            _ if depth == 0 => break,
            _ => {}
        }
        i += 1;
        if depth == 0 {
            break;
        }
    }
    if depth != 0 || i == 0 {
        return false;
    }
    let rest = &segment[i..];
    rest.is_empty() || (rest.starts_with('.') && rest.len() > 1 && !rest.contains(['(', ')', '[', ']']))
}

/// Whether a bare dotted token (no folder separator) names a file: a dotfile (`.gitignore`), or
/// an identifier ending in a known file extension (`codemode.ts`, `Cargo.toml`).
fn bare_file_name(path: &str) -> bool {
    if path.starts_with('.') {
        return path.len() > 1 && path[1..].chars().any(|c| c.is_ascii_alphabetic());
    }
    let Some((stem, ext)) = path.rsplit_once('.') else { return false };
    !stem.is_empty() && !ext.is_empty() && BARE_FILE_EXTENSIONS.iter().any(|known| ext.eq_ignore_ascii_case(known))
}

/// `/` or a Windows drive root (`C:/`, `C:\`).
fn is_root_path(path: &str) -> bool {
    let b = path.as_bytes();
    path == "/"
        || (b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
}

/// `scheme://` at the start (`/^[a-z][a-z0-9+.-]*:\/\//i`).
fn has_scheme(text: &str) -> bool {
    let Some((head, _)) = text.split_once("://") else { return false };
    let mut chars = head.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}

/// `parsePathLineSuffix`: `path#L12`, `path#L12-L20` (columns `C5` dropped), `path:12`,
/// `path:12:5`, `path:12-20`: the path, and the lines when both are 1 to 1,000,000. A drive's
/// colon (`C:`) is no line.
pub fn path_line_suffix(input: &str) -> (&str, Option<(u32, u32)>) {
    for (i, _) in input.match_indices('#') {
        if let Some(lines) = hash_lines(&input[i + 1..]) {
            return (&input[..i], lines);
        }
    }
    for (i, _) in input.match_indices(':') {
        let path = &input[..i];
        let drive = path.len() <= 2
            && path.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && path[1..].chars().all(|c| c == ':');
        if !drive && let Some(lines) = colon_lines(&input[i + 1..]) {
            return (path, lines);
        }
    }
    (input, None)
}

/// `L12`, `L12C5`, `L12-L20`, `L12-20C3` (`lineHashSuffixPattern`'s tail).
fn hash_lines(s: &str) -> Option<Option<(u32, u32)>> {
    let s = s.strip_prefix(['L', 'l'])?;
    let (a, rest) = digits(s)?;
    let rest = column(rest, ['C', 'c']);
    if rest.is_empty() {
        return Some(range(a, a));
    }
    let rest = rest.strip_prefix('-')?;
    let rest = rest.strip_prefix(['L', 'l']).unwrap_or(rest);
    let (b, rest) = digits(rest)?;
    column(rest, ['C', 'c']).is_empty().then(|| range(a, b))
}

/// `12`, `12:5`, `12-20`, `12:5-20:3`, each with a trailing `:` allowed (`lineColonSuffixPattern`'s tail).
fn colon_lines(s: &str) -> Option<Option<(u32, u32)>> {
    let (a, rest) = digits(s)?;
    let rest = column(rest, [':', ':']);
    let (b, rest) = match rest.strip_prefix('-') {
        Some(r) => {
            let (b, r) = digits(r)?;
            (b, column(r, [':', ':']))
        }
        None => (a, rest),
    };
    matches!(rest, "" | ":").then(|| range(a, b))
}

fn digits(s: &str) -> Option<(u64, &str)> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    (n > 0).then(|| (s[..n].parse::<u64>().unwrap_or(u64::MAX), &s[n..]))
}

/// `s` past a column (`C5` or `:5`) when one leads it.
fn column(s: &str, mark: [char; 2]) -> &str {
    match s.strip_prefix(mark).and_then(digits) {
        Some((_, rest)) => rest,
        None => s,
    }
}

fn range(a: u64, b: u64) -> Option<(u32, u32)> {
    let ok = |n: u64| (1..=1_000_000).contains(&n);
    (ok(a) && ok(b)).then(|| (a.min(b) as u32, a.max(b) as u32))
}

/// `parseFileLink` for inline code: the path with `/` separators, `./` and `..` collapsed
/// (a relative path keeps its leading `..`), and its lines.
pub(super) fn file_link(code: &str) -> (String, Option<(u32, u32)>) {
    let raw = code.trim().replace('\\', "/");
    let (path, lines) = path_line_suffix(&raw);
    let path = path.strip_prefix("./").unwrap_or(path);
    let drive = path.len() >= 3
        && path.as_bytes()[0].is_ascii_alphabetic()
        && path.as_bytes()[1] == b':'
        && path.as_bytes()[2] == b'/';
    let path = if drive && path[3..].bytes().all(|b| b == b'/') {
        &path[..3]
    } else if path == "/" {
        "/"
    } else {
        path.trim_end_matches('/')
    };
    let (prefix, rest) = match () {
        _ if drive => (&path[..3], &path[3..]),
        _ if path.starts_with("//") => ("//", &path[2..]),
        _ if path.starts_with('/') => ("/", &path[1..]),
        _ => ("", path),
    };
    let mut out: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." if out.last().is_some_and(|l| *l != "..") => {
                out.pop();
            }
            ".." if prefix.is_empty() => out.push(".."),
            ".." => {}
            p => out.push(p),
        }
    }
    // Builds `prefix` + the `/`-joined parts in one exact-size buffer (no `join` temporary).
    let len = prefix.len() + out.iter().map(|p| p.len()).sum::<usize>() + out.len().saturating_sub(1);
    let mut joined = String::with_capacity(len);
    joined.push_str(prefix);
    for (i, part) in out.iter().enumerate() {
        if i > 0 {
            joined.push('/');
        }
        joined.push_str(part);
    }
    (joined, lines)
}

pub(super) fn is_absolute_link(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with('/')
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/')
}

pub(super) fn strip_parent_prefix(mut path: &str) -> &str {
    while let Some(rest) = path.strip_prefix("../") {
        path = rest;
    }
    path
}
