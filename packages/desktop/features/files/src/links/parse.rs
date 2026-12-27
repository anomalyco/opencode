//! Reading a link's text: its scheme, machine path, line suffix, percent escapes and path
//! segments, and a heading's anchor.

use opencode_kit::path::is_absolute;

use super::Link;

/// `href` as a machine's file, at its lines (`:12`, `:12-20`, `#L12`). A relative link in a
/// machine's file (`base` its folder) names a file beside it.
pub(super) fn machine(href: &str, base: &str) -> Option<Link> {
    use opencode_kit::machine_path::{canonical, is_machine_path, parse};
    // Only strip a trailing `#L…` line fragment so literal `#` characters in machine file names
    // (such as `gpu:/work/a#b.txt`) stay intact (`opencode#68381`).
    let (raw, frag_lines) = match href.rsplit_once('#').and_then(|(p, f)| Some((p, parse_l_fragment(f)?))) {
        Some((p, l)) => (p, Some(l)),
        None => (href, None),
    };
    let (raw, lines) = split_line_suffix(raw);
    let raw = decode(raw);
    let raw = if is_machine_path(base) && !is_absolute(&raw) && !raw.starts_with('~') && !scheme(&raw) {
        format!("{}/{raw}", base.trim_end_matches('/'))
    } else {
        raw
    };
    let path = canonical(&raw)?;
    let p = parse(&path)?;
    Some(Link::Machine { path: format!("{}:{}", p.machine, collapse(p.path)), lines: frag_lines.or(lines) })
}

/// Whether `href` starts with a URL scheme (`https:`, `mailto:`, `opencode-rune:`) rather than a path
/// with a line (`README.md:12`).
pub(super) fn scheme(href: &str) -> bool {
    let Some((head, rest)) = href.split_once(':') else { return false };
    let mut chars = head.chars();
    let named = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c));
    named && head.len() > 1 && !rest.starts_with(|c: char| c.is_ascii_digit())
}

/// `path:12`, `path:12-20` and `path:12:5` (a column, dropped): the path and its lines.
pub(super) fn split_line_suffix(raw: &str) -> (&str, Option<(u32, u32)>) {
    let mut parts = raw.rsplitn(3, ':');
    let (Some(last), Some(mid)) = (parts.next(), parts.next()) else { return (raw, None) };
    // `path:12:5`: line 12, column 5.
    if let Some(first) = parts.next()
        && !first.is_empty()
        && let (Ok(line), true) = (mid.parse::<u32>(), last.chars().all(|c| c.is_ascii_digit()) && !last.is_empty())
    {
        return (first, Some((line.max(1), line.max(1))));
    }
    let base = &raw[..raw.len() - last.len() - 1];
    match parse_range(last) {
        Some(r) if !base.is_empty() => (base, Some(r)),
        _ => (raw, None),
    }
}

/// `L12`, `L12-L20`, `L12-20`.
pub(super) fn parse_l_fragment(f: &str) -> Option<(u32, u32)> {
    let rest = f.strip_prefix('L')?;
    let (a, b) = match rest.split_once('-') {
        Some((a, b)) => (a, Some(b.strip_prefix('L').unwrap_or(b))),
        None => (rest, None),
    };
    let a = a.parse::<u32>().ok()?.max(1);
    let b = match b {
        Some(b) => b.parse::<u32>().ok()?.max(a),
        None => a,
    };
    Some((a, b))
}

/// `12` or `12-20`.
fn parse_range(s: &str) -> Option<(u32, u32)> {
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    let a = a.parse::<u32>().ok()?.max(1);
    Some((a, b.parse::<u32>().ok()?.max(a)))
}

/// `a/./b/../c` → `a/c`; leading `..` stay on a relative path and drop at `/` (or a drive root
/// `C:/`). Root paths keep their trailing `/`.
pub(super) fn collapse(path: &str) -> String {
    let abs = is_absolute(path);
    let b = path.as_bytes();
    let drive_root = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/';
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                // A drive (`C:`) is a root, like `/`.
                if out
                    .last()
                    .is_some_and(|l| *l != ".." && !(abs && out.len() == 1 && l.ends_with(':')))
                {
                    out.pop();
                } else if !abs {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if path.starts_with('/') {
        format!("/{joined}")
    } else if drive_root && out.len() == 1 {
        format!("{joined}/")
    } else {
        joined
    }
}

/// Percent-decodes `s`; a malformed escape stays as written.
pub(super) fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// A heading's GitHub-style anchor: lowercase, spaces to `-`, punctuation dropped.
pub fn slug(text: &str) -> String {
    text.trim()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c.to_ascii_lowercase()),
            _ => None,
        })
        .flat_map(char::to_lowercase)
        .collect()
}
