//! Pure workspace file path normalization, tab ID helpers, `path:line` / `path#Lline` parsing,
//! case-insensitive file query ranking, and review path filtering/sorting.

use std::cmp::Ordering;
use std::collections::HashMap;

pub const OPEN_TAB_ID: &str = "open";
pub const OPEN_TAB_KEY: &str = "file:open";

/// Normalizes a path of the session's folder: backslashes become `/`, leading/trailing slashes
/// are stripped, and repeated `/` runs collapse to a single `/`.
///
/// For a path that is known to be inside the folder (a tree row, a find result, a diff's file).
/// It keeps no root and no scheme: `/Users/kit/notes.md` gives `Users/kit/notes.md` and
/// `skill://id/SKILL.md` gives `skill:/id/SKILL.md`. A path that may name a file outside the
/// folder, or a skill's virtual file, goes through [`document_path`]. The one function of this
/// name: `opencode-code-view` re-exports it.
pub fn normalize_path(value: &str) -> String {
    let replaced = value.replace('\\', "/");
    let trimmed = replaced.trim_matches('/');
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_slash = false;
    for ch in trimmed.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    out
}

/// The path a file's tab and its document go by. What it keeps that [`normalize_path`] drops:
///
/// - a paired-machine path (`<machine>:<absolute path>`, `opencode_kit::machine_path`), kept
///   verbatim so `#`, `?`, `%XX`, and POSIX literal backslashes stay intact (`opencode#68381`);
/// - the `/` an absolute path starts at: a file outside the folder is `/Users/kit/notes.md`
///   (a drive path, `C:/notes.md`, has none to lose);
/// - a skill's virtual file's scheme, `skill://<id>/<file>` (official
///   `packages/app/src/workspaces/files/model.tsx:245`): it is no path of the folder.
///
/// A file of the folder is its normalized path.
pub fn document_path(value: &str) -> String {
    if is_machine_path(value) {
        return value.to_owned();
    }
    if let Some(scheme) = value.get(..8).filter(|scheme| scheme.eq_ignore_ascii_case("skill://")) {
        return format!("{scheme}{}", normalize_path(&value[8..]));
    }
    let path = normalize_path(value);
    if value.starts_with('/') && !path.is_empty() { format!("/{path}") } else { path }
}

/// Whether `value` is a paired-machine path (`<machine>:<absolute path>`, matching
/// `opencode_kit::machine_path::parse` without introducing a crate dependency).
fn is_machine_path(value: &str) -> bool {
    let Some((machine, path)) = value.split_once(':') else { return false };
    let b = machine.as_bytes();
    let named = (2..=63).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
    let workspace = machine
        .strip_prefix("wrk_")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'));
    let unc = path.as_bytes().get(..2).is_some_and(|s| s.iter().all(|c| matches!(c, b'/' | b'\\')));
    let drive = path.len() >= 3
        && path.as_bytes()[0].is_ascii_alphabetic()
        && path.as_bytes()[1] == b':'
        && matches!(path.as_bytes()[2], b'/' | b'\\');
    let rooted = path.starts_with('/')
        || path == "~"
        || path.starts_with("~/")
        || (!workspace && (path.starts_with("~\\") || drive));
    (workspace || (named && machine != "local")) && !unc && rooted
}

/// A file tab's id: `//` and the file's path, whole, so the path read back from it
/// (`file_tab_path`) is the one the file was opened by: `///Users/kit/notes.md` for a file
/// outside the folder (official `packages/gui-plugins/src/file/path.ts:9-11`).
pub fn file_tab_id(path: &str) -> String {
    format!("//{}", document_path(path))
}

pub fn file_tab_key(path: &str) -> String {
    format!("file:{}", file_tab_id(path))
}

pub fn file_tab_path(tab_id: &str) -> Option<String> {
    let path = document_path(tab_id.strip_prefix("//")?);
    (!path.is_empty()).then_some(path)
}

/// Splits `"src/net/stream.ts:24"` or `"src/net/stream.ts#L24"` into `("src/net/stream.ts", Some(24))`.
pub fn parse_path_and_line(raw: &str) -> (String, Option<u32>) {
    let trimmed = raw.trim();
    if let Some((base, frag)) = trimmed.rsplit_once("#L") {
        let digits: String = frag.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(line) = digits.parse::<u32>() {
            return (base.trim().to_owned(), Some(line.max(1)));
        }
    }
    if let Some((base, tail)) = trimmed.rsplit_once(':')
        && !base.is_empty()
        && let Ok(line) = tail.split(':').next().unwrap_or("").parse::<u32>()
    {
        return (base.trim().to_owned(), Some(line.max(1)));
    }
    (trimmed.to_owned(), None)
}

/// Case-insensitive fuzzy/substring scorer for `⌘P` and sidebar file search, using
/// [`compare_names_natural`] for score tie-breaks.
pub fn rank_file_query(paths: &[String], query: &str) -> Vec<String> {
    rank_file_query_with(paths, query, compare_names_natural)
}

/// [`rank_file_query`] with a caller-supplied tie-breaker (for example OS locale collation).
pub fn rank_file_query_with(
    paths: &[String],
    query: &str,
    mut tie_break: impl FnMut(&str, &str) -> Ordering,
) -> Vec<String> {
    let (clean, _) = parse_path_and_line(query);
    let needle = clean.trim().to_lowercase();
    if needle.is_empty() {
        return paths.to_vec();
    }
    let mut scored: Vec<(i32, usize, &String)> = paths
        .iter()
        .enumerate()
        .filter_map(|(idx, p)| score_path(p, &needle).map(|sc| (sc, idx, p)))
        .collect();
    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| tie_break(a.2, b.2)).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, p)| p.clone()).collect()
}

fn contains_ascii_lower(hay: &[u8], needle_lower: &[u8]) -> bool {
    needle_lower.is_empty() || hay.windows(needle_lower.len()).any(|w| w.eq_ignore_ascii_case(needle_lower))
}

/// Scores `path` against a pre-lowercased `needle_lower`: exact basename match > basename prefix >
/// basename substring > full-path substring > ordered subsequence across path characters.
pub fn score_path(path: &str, needle_lower: &str) -> Option<i32> {
    if path.is_ascii() && needle_lower.is_ascii() && !needle_lower.as_bytes().iter().any(u8::is_ascii_uppercase) {
        let base = basename(path);
        let nb = needle_lower.as_bytes();
        if base.eq_ignore_ascii_case(needle_lower) {
            return Some(1000 - path.len() as i32);
        }
        if base.as_bytes().get(..nb.len()).is_some_and(|p| p.eq_ignore_ascii_case(nb)) {
            return Some(850 - path.len() as i32);
        }
        if contains_ascii_lower(base.as_bytes(), nb) {
            return Some(700 - path.len() as i32);
        }
        if contains_ascii_lower(path.as_bytes(), nb) {
            return Some(500 - path.len() as i32);
        }
        // Ordered subsequence match across path characters.
        let mut bytes = path.bytes();
        for &nc in nb {
            bytes.find(|&hc| hc.to_ascii_lowercase() == nc)?;
        }
        return Some(200 - path.len() as i32);
    }
    let hay = path.to_lowercase();
    let base = basename(&hay);
    if base == needle_lower {
        return Some(1000 - path.len() as i32);
    }
    if base.starts_with(needle_lower) {
        return Some(850 - path.len() as i32);
    }
    if base.contains(needle_lower) {
        return Some(700 - path.len() as i32);
    }
    if hay.contains(needle_lower) {
        return Some(500 - path.len() as i32);
    }
    // Ordered subsequence match across path characters.
    let mut chars = hay.chars();
    for nc in needle_lower.chars() {
        chars.find(|&hc| hc == nc)?;
    }
    Some(200 - path.len() as i32)
}

/// Case-insensitive ASCII substring filter over review file paths (`opencode-code-view` re-exports it).
pub fn filter_review_files(paths: &[String], query: &str) -> Vec<String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return paths.to_vec();
    }
    let qb = q.as_bytes();
    paths
        .iter()
        .filter(|p| contains_ascii_lower(p.as_bytes(), qb))
        .cloned()
        .collect()
}

/// Depth-first file order with directories before sibling files (`review/kinds.ts::sortReviewPaths`),
/// using [`compare_names_natural`] to order sibling entries.
pub fn sort_review_paths(paths: &[String]) -> Vec<String> {
    sort_review_paths_with(paths, compare_names_natural)
}

/// [`sort_review_paths`] with a caller-supplied sibling name comparator.
pub fn sort_review_paths_with(
    paths: &[String],
    mut compare: impl FnMut(&str, &str) -> Ordering,
) -> Vec<String> {
    #[derive(Clone)]
    struct Node {
        name: String,
        path: String,
        is_file: bool,
        original: String,
    }
    let mut nodes: HashMap<String, Node> = HashMap::new();
    for raw in paths {
        let norm = normalize_path(raw);
        if norm.is_empty() {
            continue;
        }
        let parts: Vec<&str> = norm.split('/').collect();
        for (idx, name) in parts.iter().enumerate() {
            let p = parts[..=idx].join("/");
            let leaf = idx + 1 == parts.len();
            nodes.entry(p).or_insert_with_key(|k| Node {
                name: (*name).to_owned(),
                path: k.clone(),
                is_file: leaf,
                original: if leaf { raw.clone() } else { k.clone() },
            });
        }
    }
    let mut children: HashMap<String, Vec<Node>> = HashMap::new();
    for node in nodes.into_values() {
        let parent = match node.path.rfind('/') {
            Some(i) => node.path[..i].to_owned(),
            None => String::new(),
        };
        children.entry(parent).or_default().push(node);
    }
    for list in children.values_mut() {
        list.sort_unstable_by(|a, b| match (a.is_file, b.is_file) {
            (false, true) => Ordering::Less,
            (true, false) => Ordering::Greater,
            _ => compare(&a.name, &b.name).then_with(|| a.name.cmp(&b.name)),
        });
    }
    let mut out = Vec::with_capacity(paths.len());
    let mut stack: Vec<Node> = children
        .remove("")
        .unwrap_or_default()
        .into_iter()
        .rev()
        .collect();
    while let Some(node) = stack.pop() {
        if node.is_file {
            out.push(node.original);
        } else if let Some(kids) = children.get(&node.path) {
            stack.extend(kids.iter().rev().cloned());
        }
    }
    out
}

/// Natural name comparison: case-folded characters with ASCII digit runs compared by numeric value,
/// falling back to raw code-point order so ties are total and stable across platforms.
pub fn compare_names_natural(a: &str, b: &str) -> Ordering {
    natural(a, b).then_with(|| a.cmp(b))
}

fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let run = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut s = String::new();
                    while let Some(ch) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(ch);
                        it.next();
                    }
                    s.trim_start_matches('0').to_owned()
                };
                let (m, n) = (run(&mut x), run(&mut y));
                let by_value = m.len().cmp(&n.len()).then_with(|| m.cmp(&n));
                if by_value != Ordering::Equal {
                    return by_value;
                }
            }
            (Some(c), Some(d)) => {
                let by_char = c.to_lowercase().cmp(d.to_lowercase());
                if by_char != Ordering::Equal {
                    return by_char;
                }
                x.next();
                y.next();
            }
        }
    }
}

const SEPARATORS: [char; 2] = ['/', '\\'];

/// Last path segment across POSIX, Windows drive, and UNC paths (matches `opencode_kit::path::basename`).
fn basename(path: &str) -> &str {
    let path = trim_path(path);
    let root = root_len(path);
    if path.len() <= root {
        return if is_unc(path) {
            path[2..].rsplit(SEPARATORS).next().unwrap_or(path)
        } else {
            path
        };
    }
    path[root..].rsplit(SEPARATORS).next().unwrap_or(path)
}

fn trim_path(path: &str) -> &str {
    let trimmed = path.trim_end_matches(SEPARATORS);
    let root = root_len(path);
    if trimmed.len() < root {
        &path[..root]
    } else {
        trimmed
    }
}

fn is_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn is_unc(path: &str) -> bool {
    path.len() > 2
        && (path.starts_with("\\\\") || path.starts_with("//"))
        && !path[2..].starts_with(SEPARATORS)
}

fn root_len(path: &str) -> usize {
    if is_drive(path) {
        return if path[2..].starts_with(SEPARATORS) {
            3
        } else {
            2
        };
    }
    if is_unc(path) {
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
