//! Pure path normalization, display, truncation, root, and parent helpers for the remote folder
//! picker (`workspaces/selection/domain.ts`).

use opencode_kit::servers::fs::{absolute_path, canonical};

/// `inferHomeDirectory`: `/Users/<you>`, `/home/<you>`, `/root` or `C:/Users/<you>` that `dir`
/// starts with.
pub(crate) fn infer_home(dir: &str) -> String {
    canonical(&opencode_kit::path::infer_home(dir))
}

pub(super) fn is_windows_drive(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn is_bare_drive(p: &str) -> bool {
    p.len() == 2 && is_windows_drive(p)
}

pub(super) fn is_windows_path(p: &str) -> bool {
    opencode_kit::path::windows(p)
}

/// `pickerAbsoluteInput`: `~` and `~/…` from home (falling back to `base` when `home` is
/// empty), a rooted path as it is, else from `base`.
pub(super) fn resolve(value: &str, home: &str, base: &str) -> String {
    let value = value.replace('\\', "/");
    let home_or_base = if home.is_empty() { base } else { home };
    if value == "~" {
        return if home_or_base.is_empty() { String::new() } else { canonical(home_or_base) };
    }
    match value.strip_prefix("~/") {
        Some(rest) => absolute_path(rest, home_or_base),
        None => absolute_path(&value, base),
    }
}

/// Splits a typed path into `(parent_dir, prefix)` before canonicalizing away trailing separators,
/// `~`, bare drive roots (`C:`), or UNC share roots (`//server/share`), so `~/`,
/// `/home/alice/`, `C:\Users\`, `~`, and bare `C:` all list child directories with `prefix = ""`.
pub(super) fn split_typed(value: &str, home: &str, base: &str) -> (String, String) {
    let norm = value.replace('\\', "/");
    let home_or_base = if home.is_empty() { base } else { home };
    let is_unc_root = norm.starts_with("//")
        && !norm.starts_with("///")
        && norm[2..].matches('/').count() == 1
        && !norm.ends_with('/');
    if norm == "~" || norm.ends_with('/') || is_bare_drive(&norm) || is_unc_root {
        let dir = resolve(&norm, home, base);
        return (canonical(&dir), String::new());
    }
    if let Some(i) = norm.rfind('/') {
        let (head, tail) = (&norm[..=i], &norm[i + 1..]);
        let parent = if head == "~/" {
            canonical(home_or_base)
        } else {
            resolve(head, home, base)
        };
        return (canonical(&parent), tail.to_owned());
    }
    let parent = if base.is_empty() { home } else { base };
    (canonical(parent), norm)
}

/// `displayPickerPath`: a Windows drive or UNC path with backslashes, else `~` for home.
pub fn display(path: &str, home: &str) -> String {
    if is_windows_path(path) || is_windows_drive(home) { return path.replace('/', "\\"); }
    if !home.is_empty() {
        if path == home { return "~".into(); }
        if let Some(rest) = path.strip_prefix(home).and_then(|s| s.strip_prefix('/')) {
            return format!("~/{rest}");
        }
    }
    path.to_owned()
}

/// `shortenPickerRecentPath`: the last two folders after `~/…/`, `/<first>/…/` or the drive.
pub fn shorten(path: &str, home: &str) -> String {
    let shown = display(path, home);
    let keep = |prefix: &str, rest: &str, sep: char| {
        let mut tail = rest.rsplit(sep).filter(|p| !p.is_empty());
        let (Some(b), Some(a), Some(_)) = (tail.next(), tail.next(), tail.next()) else { return None };
        Some(format!("{prefix}…{sep}{a}{sep}{b}"))
    };
    if let Some(rest) = shown.strip_prefix("~/") { return keep("~/", rest, '/').unwrap_or(shown); }
    if shown.starts_with('/') && !shown.starts_with("//") {
        let rest = &shown[1..];
        let first = rest.split('/').next().unwrap_or_default();
        return keep(&format!("/{first}/"), rest.trim_start_matches(first), '/').unwrap_or(shown);
    }
    if is_windows_drive(&shown)
        && shown.split('\\').filter(|p| !p.is_empty()).count() > 3
        && let (Some(drive), Some(rest)) = (shown.get(..3), shown.get(3..))
    {
        return keep(drive, rest, '\\').unwrap_or(shown);
    }
    shown
}

/// `pickerRoot`: `/`, `C:/`, `//server/share`.
pub fn root_of(path: &str) -> String {
    if path.starts_with("//") {
        let end = path.match_indices('/').nth(3).map_or(path.len(), |(i, _)| i);
        return path[..end].to_owned();
    }
    if is_windows_drive(path) && let Some(drive) = path.get(..2) { return format!("{drive}/"); }
    "/".into()
}

/// `pickerParent`.
pub fn parent_of(path: &str) -> String {
    let root = root_of(path);
    if path == root || path.len() <= root.len() { return root; }
    match path.rfind('/') {
        Some(i) if i >= root.len() => path[..i].to_owned(),
        _ => root,
    }
}
