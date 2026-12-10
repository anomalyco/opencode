//! Pure path normalization, display, truncation, root, and parent helpers for the remote folder
//! picker (`workspaces/selection/domain.ts`).

use opencode_kit::servers::fs::{absolute_path, canonical};

/// `inferHomeDirectory`: `/Users/<you>`, `/home/<you>`, `/root` or `C:/Users/<you>` that `dir`
/// starts with.
pub(crate) fn infer_home(dir: &str) -> String {
    canonical(&opencode_kit::path::infer_home(dir))
}

pub(super) fn is_windows_drive(p: &str) -> bool {
    p.as_bytes().get(1) == Some(&b':')
}

/// `pickerAbsoluteInput`: `~` and `~/…` from home, a rooted path as it is, else from `base`.
pub(super) fn resolve(value: &str, home: &str, base: &str) -> String {
    let value = value.replace('\\', "/");
    if value == "~" { return home.to_owned(); }
    match value.strip_prefix("~/") {
        Some(rest) => absolute_path(rest, home),
        None => absolute_path(&value, base),
    }
}

/// `displayPickerPath`: a Windows path with backslashes, else `~` for home.
pub fn display(path: &str, home: &str) -> String {
    if is_windows_drive(path) || is_windows_drive(home) { return path.replace('/', "\\"); }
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
