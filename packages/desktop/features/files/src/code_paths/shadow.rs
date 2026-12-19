//! Pure lexical detection of outside-workspace paths mentioned in a reply body, so bare or
//! partial inline-code filenames (e.g. `opencode.json`) never silently substitute an unrelated
//! nested workspace file (e.g. `tmp/oc-config-backup/opencode.json`) when the same reply
//! references an outside-workspace file sharing that trailing path (`opencode-rune#2659`).

use super::super::links::{Link, classify};
use super::{ReplyMatch, path_line_suffix};

/// Common POSIX top-level filesystem roots used to distinguish real outside-workspace paths
/// written in prose (`/Users/...`, `/etc/...`) from HTTP/API routes (`/api/v1/schema.json`).
const POSIX_FS_ROOTS: &[&str] = &[
    "Applications", "Library", "System", "Users", "Volumes", "bin", "boot", "data", "dev", "etc",
    "home", "lib", "lib64", "media", "mnt", "nix", "opt", "private", "proc", "root", "run", "sbin",
    "srv", "sys", "tmp", "usr", "var",
];

fn looks_like_external_path(raw: &str) -> bool {
    if raw.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://")) {
        return true;
    }
    let b = raw.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\') {
        return true;
    }
    if raw.starts_with("~/") || raw.starts_with("~\\") || browser_policy::is_raw_unc_href(raw) {
        return true;
    }
    if let Some(rest) = raw.strip_prefix('/')
        && !rest.starts_with('/')
        && let Some((first, tail)) = rest.split_once('/')
    {
        return !tail.is_empty() && POSIX_FS_ROOTS.contains(&first);
    }
    false
}

/// Pure lexical check: normalizes `raw` to an outside-workspace `/`-separated path when it names
/// a location outside `dir` (and optional aliased physical root `phys`). Performs zero disk/net I/O.
fn normalize_outside_candidate(
    raw: &str,
    dir: &str,
    phys: Option<&str>,
    home: &str,
    verified_outside: bool,
) -> Option<String> {
    let trimmed = raw.trim().trim_matches(|c: char| {
        matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | '`' | ',' | ';' | '!' | '?' | '*')
    });
    let trimmed = trimmed.trim_end_matches('.');
    let trimmed = if trimmed.len() > 2 { trimmed.trim_end_matches(':') } else { trimmed };
    if trimmed.is_empty() {
        return None;
    }
    let path_part = path_line_suffix(trimmed).0;
    if let Some(mp) = opencode_kit::machine_path::parse(path_part) {
        let norm = mp.path.replace('\\', "/");
        let norm = norm.trim_end_matches('/');
        return norm.contains('/').then(|| norm.to_owned());
    }
    if !verified_outside && !looks_like_external_path(path_part) {
        return None;
    }
    let inferred;
    let effective_home = if home.is_empty() && (path_part.starts_with("~/") || path_part.starts_with("~\\")) {
        inferred = opencode_kit::path::infer_home(dir);
        inferred.as_str()
    } else {
        home
    };
    let Link::Outside { path, .. } = classify(path_part, "", dir, effective_home) else {
        return None;
    };
    if let Some(p) = phys
        && p != dir
        && matches!(classify(path_part, "", p, effective_home), Link::Inside { .. })
    {
        return None;
    }
    let norm = path.trim_end_matches('/');
    (!opencode_kit::path::basename(norm).is_empty()).then(|| norm.to_owned())
}

/// Collects normalized outside-workspace paths referenced anywhere in `body` (inline code,
/// Markdown link destinations, or plain/fenced tokens) plus any verified outside code links.
pub(super) fn outside_paths_in(
    body: &str,
    dir: &str,
    phys: Option<&str>,
    home: &str,
    raw: &[(String, ReplyMatch)],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |token: &str, verified: bool| {
        if let Some(path) = normalize_outside_candidate(token, dir, phys, home, verified)
            && !out.iter().any(|existing| existing == &path)
        {
            out.push(path);
        }
    };
    for (code, hit) in raw {
        if matches!(hit, ReplyMatch::Exact { outside: true }) {
            push(code, true);
        }
    }
    if !body.contains(['/', '\\', '~', ':']) {
        return out;
    }
    let mut rest = body;
    while let Some(i) = rest.find("](") {
        let after = &rest[i + 2..];
        let dest = if let Some(inner) = after.strip_prefix('<') {
            let Some(end) = inner.find('>') else {
                rest = after;
                continue;
            };
            rest = &inner[end + 1..];
            &inner[..end]
        } else {
            let end = after.find([')', '\n', '\r']).unwrap_or(after.len());
            let dest = after[..end].split_whitespace().next().unwrap_or("");
            rest = &after[end..];
            dest
        };
        push(dest, false);
    }
    for line in body.lines() {
        if line.contains('`') {
            let mut parts = line.split('`');
            parts.next();
            while let (Some(span), Some(_)) = (parts.next(), parts.next()) {
                push(span, false);
            }
        }
        for tok in line.split_whitespace() {
            push(tok, false);
            if let Some((_, rhs)) = tok.split_once('=') {
                push(rhs, false);
            }
        }
    }
    out
}

/// Whether relative `query` (e.g. `opencode.json` or `opencode/opencode.json`) matches the
/// trailing path segment(s) of any outside-workspace path referenced in the same reply.
pub(super) fn shadowed_by_outside(query: &str, outside: &[String], dir: &str) -> bool {
    if query.is_empty() || outside.is_empty() {
        return false;
    }
    let dir_win = opencode_kit::path::windows(dir);
    outside.iter().any(|ext| {
        let fold = dir_win || opencode_kit::path::windows(ext);
        let Some(prefix_len) = ext.len().checked_sub(query.len()) else {
            return false;
        };
        // `b'/'` is ASCII (< 0x80), so checking it guarantees `prefix_len` is a UTF-8 char boundary.
        if prefix_len > 0 && ext.as_bytes()[prefix_len - 1] != b'/' {
            return false;
        }
        let tail = &ext[prefix_len..];
        if fold { tail.eq_ignore_ascii_case(query) } else { tail == query }
    })
}
