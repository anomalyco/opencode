//! What a path in inline code names on the server: a workspace file, an absolute file, or a
//! machine's file.

use opencode_kit::client::Server;

use super::syntax::{file_link, is_absolute_link, path_line_suffix, strip_parent_prefix};
use super::{Link, ReplyMatch, classify};
use crate::ResolvedCodeLink;

fn absolute_path_exists(srv: &Server, dir: &str, path: &str) -> bool {
    let drive = path.as_bytes().get(1) == Some(&b':');
    if browser_policy::is_unc_or_device_path_for(path, drive) {
        return false;
    }
    // On a local server, verify fixed-drive/MNT_LOCAL and zero reparse points BEFORE asking the
    // server to list an absolute parent directory (prevents zero-click SMB/autofs probes on
    // mapped drives, `subst`-to-UNC, junctions, or `/net/`).
    if srv.is_local() {
        return browser_policy::verify_local_path(path).is_ok_and(|v| v.is_file);
    }
    // Lists the folder instead of reading the file, so a check moves no content.
    let name = opencode_kit::path::basename(path);
    crate::data::fetch_live_dir(srv, dir, opencode_kit::path::parent(path))
        .is_some_and(|entries| entries.iter().any(|(p, is_dir)| !is_dir && opencode_kit::path::basename(p) == name))
}

/// What a relative path names in the workspace (`findFileLink`): when `path` explicitly traverses
/// above `dir` (`../...`) and that outside file exists, prefer the actual outside file instead of
/// substituting a same-named file inside `dir`. Otherwise, the path itself when the search finds
/// it (or as an exact workspace file when search skips gitignored paths), else the one file ending
/// with it, else the picker on it for several.
pub(crate) fn execute_resolve_code_link(srv: &Server, dir: &str, path: &str) -> Option<ResolvedCodeLink> {
    if (path.starts_with("../") || path == "..")
        && !dir.is_empty()
        && let Link::Outside { path: abs, .. } = classify(path, "", dir, "")
        && is_absolute_link(&abs)
        && absolute_path_exists(srv, dir, &abs)
    {
        return Some(ResolvedCodeLink::File(abs));
    }
    let query = strip_parent_prefix(path);
    if query.is_empty() || query == ".." {
        return None;
    }
    let tail = format!("/{query}");
    let matches: Vec<String> = crate::data::fetch_live_find(srv, dir, query, 200)
        .into_iter()
        .filter(|f| f == query || f.ends_with(&tail))
        .collect();
    if matches.iter().any(|f| f == query) {
        return Some(ResolvedCodeLink::File(query.to_owned()));
    }
    if !dir.is_empty()
        && !path.starts_with("../")
        && path != ".."
        && let Some(file) = exact_workspace_file(srv, dir, query)
    {
        return Some(ResolvedCodeLink::File(file));
    }
    match matches.len() {
        0 => None,
        1 => matches.into_iter().next().map(ResolvedCodeLink::File),
        _ => Some(ResolvedCodeLink::Picker(query.to_owned())),
    }
}

/// Returns the matching workspace-relative file path for `target` inside `dir` by listing its
/// parent folder via `/api/fs/list`, so gitignored files skipped by `/api/fs/find` still resolve.
fn exact_workspace_file(srv: &Server, dir: &str, target: &str) -> Option<String> {
    if dir.is_empty() || target.is_empty() {
        return None;
    }
    if crate::data::is_machine_file(target) {
        return machine_file_exists(srv, target).then(|| target.to_owned());
    }
    let parent = opencode_kit::path::parent(target);
    let fold = opencode_kit::path::windows(dir);
    crate::data::fetch_live_dir(srv, dir, parent)?.into_iter().find_map(|(p, is_dir)| {
        (!is_dir && (p == target || (fold && p.eq_ignore_ascii_case(target)))).then_some(p)
    })
}

/// Checks whether workspace path `target` exists inside `dir` by listing its parent folder.
pub(crate) fn execute_check_code_path(srv: &Server, dir: &str, target: &str) -> bool {
    if crate::data::is_machine_file(target) {
        return machine_file_exists(srv, target);
    }
    let parent = opencode_kit::path::parent(target);
    crate::data::fetch_live_dir(srv, dir, parent)
        .is_some_and(|entries| entries.iter().any(|(p, is_dir)| !is_dir && p == target))
}

/// Whether machine file `path` exists, by listing its folder on its machine (a check moves no
/// content, as for a local one). Uses `split_file` / `matches_entry` so POSIX literal backslashes
/// stay intact and Windows filenames match case-insensitively (`opencode#68381`).
fn machine_file_exists(srv: &Server, path: &str) -> bool {
    let Some(target) = opencode_kit::machine_path::split_file(path) else { return false };
    srv.machine_files(&target.directory)
        .is_ok_and(|entries| entries.iter().any(|(e, is_dir)| !is_dir && target.matches_entry(e)))
}

/// `checkFileLinkExists` with no base: `~` names the server's `home` (no until it is known,
/// opencode#65689) and network shares are no; an absolute path is listed in its folder (never
/// falling back to a workspace basename search); any other is searched for and tagged when the
/// match came from a suffix/basename substitution rather than an exact path.
pub(super) fn resolve_reply_path(srv: &Server, dir: &str, home: &str, code: &str) -> Option<ReplyMatch> {
    if browser_policy::is_raw_unc_href(code) {
        return None;
    }
    let machine = path_line_suffix(code.trim()).0;
    if crate::data::is_machine_file(machine) {
        return machine_file_exists(srv, machine).then_some(ReplyMatch::Exact { outside: true });
    }
    let (path, _) = file_link(code);
    // `home` is normalized only when the path starts with `~` (`replace` keeps it empty iff `home` is).
    let expanded = path
        .strip_prefix("~/")
        .or((path == "~").then_some(""))
        .filter(|_| !home.is_empty())
        .map(|rest| {
            let home_norm = home.replace('\\', "/");
            let base = home_norm.trim_end_matches('/');
            if rest.is_empty() { base.to_owned() } else { format!("{base}/{rest}") }
        });
    let path = expanded.unwrap_or(path);
    if path.is_empty() || path.starts_with('~') || path.starts_with("//") || browser_policy::is_raw_unc_href(&path) {
        return None;
    }
    if !is_absolute_link(&path) {
        // Reject unrooted Windows drive-relative paths (`C:foo.json`) from workspace search.
        if opencode_kit::path::is_absolute(&path) {
            return None;
        }
        return match execute_resolve_code_link(srv, dir, &path)? {
            ResolvedCodeLink::File(file) if is_absolute_link(&file) => Some(ReplyMatch::Exact { outside: true }),
            ResolvedCodeLink::File(file)
                if file == path || (opencode_kit::path::windows(dir) && file.eq_ignore_ascii_case(&path)) =>
            {
                Some(ReplyMatch::Exact { outside: false })
            }
            ResolvedCodeLink::File(file) => Some(ReplyMatch::Substituted(file)),
            ResolvedCodeLink::Picker(_) => Some(ReplyMatch::Picker),
        };
    }
    if !absolute_path_exists(srv, dir, &path) {
        return None;
    }
    let dir_norm = dir.replace('\\', "/");
    let outside = dir_norm.is_empty() || crate::data::relative_path(&path, &dir_norm).is_none();
    Some(ReplyMatch::Exact { outside })
}
