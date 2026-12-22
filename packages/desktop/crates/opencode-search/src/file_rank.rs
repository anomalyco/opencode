//! Pure workspace file path normalization, tab ID helpers, `path:line` / `path#Lline` parsing,
//! case-insensitive file query ranking, and review path filtering/sorting.

use std::borrow::Cow;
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
    if is_normalized_path(value) {
        return value.to_owned();
    }
    normalize_path_slow(value)
}

#[inline]
fn is_normalized_path(value: &str) -> bool {
    !value.starts_with('/')
        && !value.ends_with('/')
        && memchr::memchr(b'\\', value.as_bytes()).is_none()
        && !value.contains("//")
}

#[inline]
fn normalize_path_cow(value: &str) -> Cow<'_, str> {
    if is_normalized_path(value) {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(normalize_path_slow(value))
    }
}

fn normalize_path_slow(value: &str) -> String {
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

/// [`rank_file_query`] capped to the highest-ranked `limit` paths without sorting or cloning
/// matches past the cutoff.
pub fn rank_file_query_top_k(paths: &[String], query: &str, limit: usize) -> Vec<String> {
    rank_file_query_top_k_with(paths, query, limit, compare_names_natural)
}

/// [`rank_file_query`] with a caller-supplied tie-breaker (for example OS locale collation).
pub fn rank_file_query_with(
    paths: &[String],
    query: &str,
    tie_break: impl FnMut(&str, &str) -> Ordering,
) -> Vec<String> {
    rank_file_query_top_k_with(paths, query, usize::MAX, tie_break)
}

/// [`rank_file_query_with`] capped to the highest-ranked `limit` paths, preserving the exact
/// prefix of [`rank_file_query_with`] while skipping full sorting and cloning past `limit`.
pub fn rank_file_query_top_k_with(
    paths: &[String],
    query: &str,
    limit: usize,
    mut tie_break: impl FnMut(&str, &str) -> Ordering,
) -> Vec<String> {
    if limit == 0 || paths.is_empty() {
        return Vec::new();
    }
    let (clean, _) = parse_path_and_line(query);
    let needle = crate::case_fold::lower_query(clean.trim());
    if needle.is_empty() {
        return paths[..paths.len().min(limit)].to_vec();
    }
    let mut scored: Vec<(i32, usize, &String)> = paths
        .iter()
        .enumerate()
        .filter_map(|(idx, p)| score_path(p, &needle).map(|sc| (sc, idx, p)))
        .collect();
    // Each entry carries its distinct input index `a.1`, so `cmp_scored` is a total order when
    // `tie_break` is a strict weak ordering; selecting `limit` first preserves the exact
    // top-`limit` prefix without sorting or cloning the discarded tail.
    if scored.len() > limit {
        scored.select_nth_unstable_by(limit, |a, b| cmp_scored(a, b, &mut tie_break));
        scored.truncate(limit);
    }
    scored.sort_unstable_by(|a, b| cmp_scored(a, b, &mut tie_break));
    scored.into_iter().map(|(_, _, p)| p.clone()).collect()
}

#[inline]
fn cmp_scored(
    a: &(i32, usize, &String),
    b: &(i32, usize, &String),
    tie_break: &mut impl FnMut(&str, &str) -> Ordering,
) -> Ordering {
    b.0.cmp(&a.0)
        .then_with(|| tie_break(a.2.as_str(), b.2.as_str()))
        .then_with(|| a.1.cmp(&b.1))
}

fn contains_ascii_lower(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, tail)) = needle.split_first() else {
        return true;
    };
    if needle.len() > hay.len() {
        return false;
    }
    let lower = first.to_ascii_lowercase();
    let upper = first.to_ascii_uppercase();
    let end = hay.len() - tail.len();
    let mut from = 0;
    while from < end {
        let found = if upper == lower {
            memchr::memchr(lower, &hay[from..end])
        } else {
            memchr::memchr2(lower, upper, &hay[from..end])
        };
        let Some(rel) = found else {
            return false;
        };
        if tail.is_empty() {
            return true;
        }
        let next = from + rel + 1;
        if hay[next..next + tail.len()].eq_ignore_ascii_case(tail) {
            return true;
        }
        from = next;
    }
    false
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
    if path.is_ascii() {
        // ASCII paths lowercase strictly to non-uppercase ASCII, so a non-ASCII or uppercase
        // `needle_lower` cannot match; skip allocating `path.to_lowercase()`.
        return None;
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
pub fn filter_review_files<I, S>(paths: I, query: &str) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let q = query.trim();
    if q.is_empty() {
        return paths.into_iter().map(|p| p.as_ref().to_owned()).collect();
    }
    // `contains_ascii_lower` folds `first` and checks `tail` with `eq_ignore_ascii_case`,
    // matching `to_ascii_lowercase` (including exact bytes for non-ASCII) without allocating.
    let qb = q.as_bytes();
    paths
        .into_iter()
        .filter_map(|p| {
            let s = p.as_ref();
            contains_ascii_lower(s.as_bytes(), qb).then(|| s.to_owned())
        })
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
    compare: impl FnMut(&str, &str) -> Ordering,
) -> Vec<String> {
    sort_normalized_review_indices(paths.iter().map(String::as_str), compare)
        .into_iter()
        .map(|idx| paths[idx].clone())
        .collect()
}

/// Depth-first input indices with directories before sibling files, matching
/// [`sort_review_paths_with`] (omitting empty normalized paths and keeping the first-seen entry on
/// duplicate normalized paths or file/directory collisions).
///
/// Borrows already-normalized slices directly with zero `String` allocations; if any entry needs
/// [`normalize_path`] (`\`, leading/trailing `/`, or `//`), only those entries allocate via
/// [`Cow::Owned`].
pub fn sort_normalized_review_indices<'a>(
    paths: impl ExactSizeIterator<Item = &'a str> + Clone,
    compare: impl FnMut(&str, &str) -> Ordering,
) -> Vec<usize> {
    if paths.clone().next().is_none() {
        return Vec::new();
    }
    if paths.clone().all(is_normalized_path) {
        return sort_borrowed_review_indices(paths, compare);
    }
    let normalized: Vec<Cow<'a, str>> = paths.map(normalize_path_cow).collect();
    sort_borrowed_review_indices(normalized.iter().map(Cow::as_ref), compare)
}

/// Depth-first index sort assuming every yielded slice satisfies [`is_normalized_path`], so every
/// prefix and parent borrows from the input without allocating any `String`.
fn sort_borrowed_review_indices<'a>(
    paths: impl ExactSizeIterator<Item = &'a str>,
    mut compare: impl FnMut(&str, &str) -> Ordering,
) -> Vec<usize> {
    /// One tree entry borrowing its normalized path prefix; `None` is a directory and `Some(idx)`
    /// is the first input index that resolved to this path as a file.
    struct Node<'n> {
        path: &'n str,
        idx: Option<usize>,
    }
    impl Node<'_> {
        fn name(&self) -> &str {
            self.path
                .rfind('/')
                .map_or(self.path, |i| &self.path[i + 1..])
        }
    }
    let count = paths.len();
    // Each normalized path's first-seen input index (`None` for a directory), keyed by the
    // borrowed prefix slice so the first spelling wins without cloning strings.
    let mut nodes: HashMap<&'a str, Option<usize>> = HashMap::with_capacity(count);
    for (idx, norm) in paths.enumerate() {
        if norm.is_empty() {
            continue;
        }
        // `norm` has no leading, trailing, or repeated `/`, so every prefix is a borrowed slice
        // ending at a `/` or at its end: no per-segment `Vec`, `join`, or string allocation.
        let mut start = 0;
        loop {
            let end = norm[start..].find('/').map_or(norm.len(), |i| start + i);
            let leaf = end == norm.len();
            nodes
                .entry(&norm[..end])
                .or_insert(if leaf { Some(idx) } else { None });
            if leaf {
                break;
            }
            start = end + 1;
        }
    }
    let mut children: HashMap<&'a str, Vec<Node<'a>>> = HashMap::new();
    for (path, idx) in nodes {
        let parent = path.rfind('/').map_or("", |i| &path[..i]);
        children.entry(parent).or_default().push(Node { path, idx });
    }
    for list in children.values_mut() {
        list.sort_unstable_by(|a, b| {
            a.idx
                .is_some()
                .cmp(&b.idx.is_some())
                .then_with(|| compare(a.name(), b.name()))
                .then_with(|| a.name().cmp(b.name()))
        });
    }
    let mut out = Vec::with_capacity(count);
    let mut stack: Vec<Node<'a>> = children
        .remove("")
        .unwrap_or_default()
        .into_iter()
        .rev()
        .collect();
    while let Some(node) = stack.pop() {
        if let Some(idx) = node.idx {
            out.push(idx);
        } else if let Some(kids) = children.remove(node.path) {
            // Each folder is reached once (paths are unique), so its children move onto the
            // stack instead of being cloned.
            stack.extend(kids.into_iter().rev());
        }
    }
    out
}

/// Natural name comparison: case-folded characters with ASCII digit runs compared by numeric value,
/// falling back to raw code-point order so ties are total and stable across platforms.
pub fn compare_names_natural(a: &str, b: &str) -> Ordering {
    natural(a, b).then_with(|| a.cmp(b))
}

/// Zero-allocation: digit runs compare as borrowed slices (ASCII digits are single bytes) and an
/// ASCII pair compares by its ASCII lowercase, which is what `char::to_lowercase` yields for it.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut i, mut j) = (0, 0);
    loop {
        let (c, d) = match (a[i..].chars().next(), b[j..].chars().next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) => (c, d),
        };
        if c.is_ascii_digit() && d.is_ascii_digit() {
            let (ie, je) = (digit_run_end(a, i), digit_run_end(b, j));
            let (m, n) = (
                a[i..ie].trim_start_matches('0'),
                b[j..je].trim_start_matches('0'),
            );
            let by_value = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
            if by_value != Ordering::Equal {
                return by_value;
            }
            (i, j) = (ie, je);
        } else {
            let by_char = if c.is_ascii() && d.is_ascii() {
                c.to_ascii_lowercase().cmp(&d.to_ascii_lowercase())
            } else {
                c.to_lowercase().cmp(d.to_lowercase())
            };
            if by_char != Ordering::Equal {
                return by_char;
            }
            (i, j) = (i + c.len_utf8(), j + d.len_utf8());
        }
    }
}

/// The byte index where the ASCII digit run starting at `from` ends.
#[inline]
fn digit_run_end(s: &str, from: usize) -> usize {
    from + s.as_bytes()[from..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count()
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
