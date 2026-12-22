//! What a path in inline code names on the server: a workspace file or directory, an absolute file
//! or directory, or a machine's file.

use std::borrow::Cow;
use std::collections::HashSet;

use opencode_kit::async_task::BoxFuture;
use opencode_kit::client::Server;

use super::syntax::{file_link, is_absolute_link, path_line_suffix, strip_parent_prefix};
use super::{Link, ReplyMatch, classify};
use crate::ResolvedCodeLink;
use crate::data::FsFetch;

/// Maximum cached missing relative parent directories tracked per session.
pub(super) const MAX_MISSING_PARENTS: usize = 256;

/// Outcome of resolving one inline-code or media candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ResolveOutcome {
    Found(ReplyMatch),
    Missing,
    MissingLocation,
    Failed,
}

/// Intra-batch set of normalized relative parent directories already known to return `404` under
/// the session's workspace, seeded from [`super::replies::Replies`]'s cached misses.
#[derive(Default)]
pub(super) struct MissingParents {
    known: HashSet<String>,
    added: Vec<String>,
}

impl MissingParents {
    pub(super) fn seeded(known: HashSet<String>) -> Self {
        Self { known, added: Vec::new() }
    }

    fn contains(&self, key: &str) -> bool {
        if key.is_empty() || self.known.is_empty() {
            return false;
        }
        if self.known.contains(key) {
            return true;
        }
        let mut cur = key;
        while let Some((head, _)) = cur.rsplit_once('/') {
            if head.is_empty() {
                break;
            }
            if self.known.contains(head) {
                return true;
            }
            cur = head;
        }
        false
    }

    fn insert(&mut self, key: Cow<'_, str>) {
        if key.is_empty() || self.known.len() >= MAX_MISSING_PARENTS {
            return;
        }
        let key = key.into_owned();
        if self.known.insert(key.clone()) {
            self.added.push(key);
        }
    }

    pub(super) fn into_added(self) -> Vec<String> {
        self.added
    }
}

fn parent_cache_key(parent: &str, fold: bool) -> Cow<'_, str> {
    let trimmed = parent.trim_end_matches(['/', '\\']);
    if trimmed.as_bytes().contains(&b'\\') {
        let mut out = trimmed.replace('\\', "/");
        if fold {
            out.make_ascii_lowercase();
        }
        return Cow::Owned(out);
    }
    if fold && trimmed.as_bytes().iter().any(u8::is_ascii_uppercase) {
        return Cow::Owned(trimmed.to_ascii_lowercase());
    }
    Cow::Borrowed(trimmed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathKind {
    File,
    Directory,
}

impl PathKind {
    fn into_link(self, path: String) -> ResolvedCodeLink {
        match self {
            Self::File => ResolvedCodeLink::File(path),
            Self::Directory => ResolvedCodeLink::Directory(path),
        }
    }
}

// Multi-caller private async helpers below are outlined behind `BoxFuture` (`+ Send` on native,
// `!Send`-compatible on `wasm32`) so caller futures do not duplicate their HTTP state machines.
#[cold]
#[inline(never)]
fn absolute_path_kind_status<'a>(
    srv: &'a Server,
    dir: &'a str,
    path: &'a str,
) -> BoxFuture<'a, FsFetch<Option<PathKind>>> {
    Box::pin(async move {
        let drive = path.as_bytes().get(1) == Some(&b':');
        if browser_policy::is_unc_or_device_path_for(path, drive) {
            return FsFetch::Ok(None);
        }
        // On a local server, verify fixed-drive/MNT_LOCAL and zero reparse points BEFORE asking the
        // server to list an absolute parent directory (prevents zero-click SMB/autofs probes on
        // mapped drives, `subst`-to-UNC, junctions, or `/net/`).
        #[cfg(not(target_arch = "wasm32"))]
        if srv.is_local() {
            return FsFetch::Ok(browser_policy::verify_local_path(path).ok().and_then(|v| {
                if v.is_file {
                    Some(PathKind::File)
                } else if v.is_dir {
                    Some(PathKind::Directory)
                } else {
                    None
                }
            }));
        }
        // Lists the folder instead of reading the file, so a check moves no content.
        let trimmed = opencode_kit::path::trim(path);
        let parent = opencode_kit::path::parent(trimmed);
        let name = opencode_kit::path::basename(trimmed);
        let has_session_loc = !dir.is_empty();
        let loc = if has_session_loc {
            dir
        } else if parent.is_empty() {
            trimmed
        } else {
            parent
        };
        // Roots have no parent; `dir` itself and its ancestors report `.` / `..` relative to `dir`.
        if parent.is_empty() || name.is_empty() || (has_session_loc && opencode_kit::path::contains(trimmed, dir)) {
            return match crate::data::fetch_live_dir_status(srv, loc, trimmed).await {
                FsFetch::Ok(_) => FsFetch::Ok(Some(PathKind::Directory)),
                FsFetch::MissingPath => FsFetch::Ok(None),
                FsFetch::MissingLocation if has_session_loc => FsFetch::MissingLocation,
                FsFetch::MissingLocation => FsFetch::Ok(None),
                FsFetch::Failed => FsFetch::Failed,
            };
        }
        let fold = opencode_kit::path::windows(trimmed);
        match crate::data::fetch_live_dir_status(srv, loc, parent).await {
            FsFetch::Ok(entries) => FsFetch::Ok(entries.into_iter().find_map(|(p, is_dir)| {
                let base = opencode_kit::path::basename(&p);
                (base == name || (fold && base.eq_ignore_ascii_case(name)))
                    .then_some(if is_dir { PathKind::Directory } else { PathKind::File })
            })),
            FsFetch::MissingPath => FsFetch::Ok(None),
            FsFetch::MissingLocation if has_session_loc => FsFetch::MissingLocation,
            FsFetch::MissingLocation => FsFetch::Ok(None),
            FsFetch::Failed => FsFetch::Failed,
        }
    })
}

pub(crate) async fn absolute_path_is_dir(srv: &Server, dir: &str, path: &str) -> bool {
    matches!(absolute_path_kind_status(srv, dir, path).await, FsFetch::Ok(Some(PathKind::Directory)))
}

/// What a relative path names in the workspace (`findFileLink`): when `path` explicitly traverses
/// above `dir` (`../...`) and that outside file or directory exists, prefer the actual outside
/// target instead of substituting a same-named file inside `dir`. Otherwise, the path itself when
/// the search finds it (or as an exact workspace entry when search skips directories or gitignored
/// paths), else the one file ending with it, else the picker on it for several. On a broad
/// workspace directory (a filesystem root or the home directory, see [`skips_fuzzy_find`]) the
/// recursive search is skipped and only an explicit relative path is checked with a folder listing.
pub(crate) async fn execute_resolve_code_link(srv: &Server, dir: &str, home: &str, path: &str) -> Option<ResolvedCodeLink> {
    match resolve_code_link_status(srv, dir, home, path, &mut MissingParents::default()).await {
        FsFetch::Ok(link) => link,
        FsFetch::MissingLocation | FsFetch::MissingPath | FsFetch::Failed => None,
    }
}

/// Whether `dir` is too broad for a recursive `/api/fs/find`: a filesystem root (`/`, a Windows
/// drive root, a UNC share root) or the server's home folder. `home` is what
/// `FilesHost::home_directory` knows (`sync.data.path.home`: the local sidecar's real home, or a
/// remote server's home inferred from `/api/location`); standard home shapes are also recognized
/// when `home` is not known yet or differs from the remote server's actual `$HOME`.
fn skips_fuzzy_find(dir: &str, home: &str) -> bool {
    let dir = opencode_kit::path::trim(dir);
    if dir.is_empty() {
        return false;
    }
    if opencode_kit::path::is_absolute(dir) && opencode_kit::path::parent(dir).is_empty() {
        return true;
    }
    if !home.is_empty() && opencode_kit::path::same(dir, opencode_kit::path::trim(home)) {
        return true;
    }
    is_standard_home_dir(dir)
}

/// `/root`, `/Users/<user>`, `/home/<user>` or `<Drive>:/Users/<user>` (the exact home folder,
/// not folders under it).
fn is_standard_home_dir(dir: &str) -> bool {
    let norm = dir.replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    let mut parts = trimmed.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(""), Some("root"), None, None) => true,
        (Some(""), Some("Users" | "home"), Some(user), None) => !user.is_empty(),
        (Some(drive), Some(users), Some(user), None) => {
            is_windows_drive(drive) && users.eq_ignore_ascii_case("Users") && !user.is_empty()
        }
        _ => false,
    }
}

fn is_windows_drive(part: &str) -> bool {
    let b = part.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

#[cold]
#[inline(never)]
fn resolve_code_link_status<'a>(
    srv: &'a Server,
    dir: &'a str,
    home: &'a str,
    path: &'a str,
    missing: &'a mut MissingParents,
) -> BoxFuture<'a, FsFetch<Option<ResolvedCodeLink>>> {
    Box::pin(async move {
        if (path.starts_with("../") || path == "..")
            && !dir.is_empty()
            && let Link::Outside { path: abs, .. } = classify(path, "", dir, "")
            && is_absolute_link(&abs)
        {
            match absolute_path_kind_status(srv, dir, &abs).await {
                FsFetch::Ok(Some(kind)) => return FsFetch::Ok(Some(kind.into_link(abs))),
                FsFetch::Ok(None) | FsFetch::MissingPath => {}
                FsFetch::MissingLocation => return FsFetch::MissingLocation,
                FsFetch::Failed => return FsFetch::Failed,
            }
        }
        let query = strip_parent_prefix(path);
        if query.is_empty() || query == ".." {
            return FsFetch::Ok(None);
        }
        let broad = skips_fuzzy_find(dir, home);
        let tail = format!("/{query}");
        let mut find_failed = false;
        let matches: Vec<String> = if broad {
            Vec::new()
        } else {
            match crate::data::fetch_live_find_status(srv, dir, query, 200).await {
                FsFetch::Ok(raw) => raw.into_iter().filter(|f| f == query || f.ends_with(&tail)).collect(),
                FsFetch::MissingLocation => return FsFetch::MissingLocation,
                FsFetch::MissingPath => Vec::new(),
                FsFetch::Failed => {
                    find_failed = true;
                    Vec::new()
                }
            }
        };
        if matches.iter().any(|f| f == query) {
            return FsFetch::Ok(Some(ResolvedCodeLink::File(query.to_owned())));
        }
        // A folder listing is exact and bounded (never recursive), so an explicit relative path
        // containing a separator (`notes/status.md`) still resolves on a home/root workspace. A
        // bare name there would probe the broad root for a file fuzzy search would find anywhere
        // below it, so it is left unresolved instead.
        let explicit = !broad || query.contains(['/', '\\']);
        if !dir.is_empty() && !path.starts_with("../") && path != ".." && explicit {
            match exact_workspace_entry(srv, dir, query, missing).await {
                FsFetch::Ok(Some((entry, kind))) => return FsFetch::Ok(Some(kind.into_link(entry))),
                FsFetch::Ok(None) | FsFetch::MissingPath => {}
                FsFetch::MissingLocation => return FsFetch::MissingLocation,
                FsFetch::Failed => find_failed = true,
            }
        }
        match matches.len() {
            0 if find_failed => FsFetch::Failed,
            0 => FsFetch::Ok(None),
            1 => FsFetch::Ok(matches.into_iter().next().map(ResolvedCodeLink::File)),
            _ => FsFetch::Ok(Some(ResolvedCodeLink::Picker(query.to_owned()))),
        }
    })
}

/// Returns the matching workspace-relative entry and kind for `target` inside `dir` by listing its
/// parent folder via `/api/fs/list`, so directories and gitignored files skipped by `/api/fs/find`
/// still resolve.
async fn exact_workspace_entry(
    srv: &Server,
    dir: &str,
    target: &str,
    missing: &mut MissingParents,
) -> FsFetch<Option<(String, PathKind)>> {
    if dir.is_empty() || target.is_empty() {
        return FsFetch::Ok(None);
    }
    if crate::data::is_machine_file(target) {
        return FsFetch::Ok(machine_file_exists(srv, target).await.then(|| (target.to_owned(), PathKind::File)));
    }
    let parent = opencode_kit::path::parent(target);
    let fold = opencode_kit::path::windows(dir);
    let key = parent_cache_key(parent, fold);
    if missing.contains(&key) {
        return FsFetch::MissingPath;
    }
    match crate::data::fetch_live_dir_status(srv, dir, parent).await {
        FsFetch::Ok(entries) => FsFetch::Ok(entries.into_iter().find_map(|(p, is_dir)| {
            (p == target || (fold && p.eq_ignore_ascii_case(target)))
                .then_some((p, if is_dir { PathKind::Directory } else { PathKind::File }))
        })),
        FsFetch::MissingPath => {
            missing.insert(key);
            FsFetch::MissingPath
        }
        FsFetch::MissingLocation => FsFetch::MissingLocation,
        FsFetch::Failed => FsFetch::Failed,
    }
}

/// Checks whether workspace path `target` (file or directory) exists inside `dir` by listing its
/// parent folder.
pub(crate) async fn execute_check_code_path(srv: &Server, dir: &str, target: &str) -> bool {
    matches!(check_code_path_status(srv, dir, target, true, &mut MissingParents::default()).await, FsFetch::Ok(true))
}

/// Checks whether workspace path `target` exists as a file (never a directory) inside `dir` by
/// listing its parent folder, so media probes ignore directories such as `clip.mp4`.
pub(super) async fn check_code_file_status(
    srv: &Server,
    dir: &str,
    target: &str,
    missing: &mut MissingParents,
) -> FsFetch<bool> {
    check_code_path_status(srv, dir, target, false, missing).await
}

#[cold]
#[inline(never)]
fn check_code_path_status<'a>(
    srv: &'a Server,
    dir: &'a str,
    target: &'a str,
    allow_dirs: bool,
    missing: &'a mut MissingParents,
) -> BoxFuture<'a, FsFetch<bool>> {
    Box::pin(async move {
        if crate::data::is_machine_file(target) {
            return FsFetch::Ok(machine_file_exists(srv, target).await);
        }
        let parent = opencode_kit::path::parent(target);
        let fold = opencode_kit::path::windows(dir);
        let key = parent_cache_key(parent, fold);
        if missing.contains(&key) {
            return FsFetch::MissingPath;
        }
        match crate::data::fetch_live_dir_status(srv, dir, parent).await {
            FsFetch::Ok(entries) => FsFetch::Ok(entries.iter().any(|(p, is_dir)| {
                (allow_dirs || !is_dir) && (p == target || (fold && p.eq_ignore_ascii_case(target)))
            })),
            FsFetch::MissingPath => {
                missing.insert(key);
                FsFetch::MissingPath
            }
            FsFetch::MissingLocation => FsFetch::MissingLocation,
            FsFetch::Failed => FsFetch::Failed,
        }
    })
}

/// Whether machine file `path` exists, by listing its folder on its machine (a check moves no
/// content, as for a local one). Uses `split_file` / `matches_entry` so POSIX literal backslashes
/// stay intact and Windows filenames match case-insensitively (`opencode#68381`).
#[cold]
#[inline(never)]
fn machine_file_exists<'a>(srv: &'a Server, path: &'a str) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let Some(target) = opencode_kit::machine_path::split_file(path) else { return false };
        srv.machine_files(&target.directory)
            .await
            .is_ok_and(|entries| entries.iter().any(|(e, is_dir)| !is_dir && target.matches_entry(e)))
    })
}

/// `checkFileLinkExists` with no base: `~` names the server's `home` (no until it is known,
/// opencode#65689) and network shares are no; an absolute path is listed in its folder (never
/// falling back to a workspace basename search); any other is searched for and tagged when the
/// match came from a suffix/basename substitution rather than an exact path.
pub(super) async fn resolve_reply_path(
    srv: &Server,
    dir: &str,
    home: &str,
    code: &str,
    missing: &mut MissingParents,
) -> ResolveOutcome {
    if browser_policy::is_raw_unc_href(code) {
        return ResolveOutcome::Missing;
    }
    let machine = path_line_suffix(code.trim()).0;
    if crate::data::is_machine_file(machine) {
        return if machine_file_exists(srv, machine).await {
            ResolveOutcome::Found(ReplyMatch::Exact { outside: true })
        } else {
            ResolveOutcome::Missing
        };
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
        return ResolveOutcome::Missing;
    }
    if !is_absolute_link(&path) {
        // Reject unrooted Windows drive-relative paths (`C:foo.json`) from workspace search.
        if opencode_kit::path::is_absolute(&path) {
            return ResolveOutcome::Missing;
        }
        return match resolve_code_link_status(srv, dir, home, &path, missing).await {
            FsFetch::Ok(Some(ResolvedCodeLink::File(entry) | ResolvedCodeLink::Directory(entry)))
                if is_absolute_link(&entry) =>
            {
                ResolveOutcome::Found(ReplyMatch::Exact { outside: true })
            }
            FsFetch::Ok(Some(ResolvedCodeLink::File(entry) | ResolvedCodeLink::Directory(entry)))
                if entry == path || (opencode_kit::path::windows(dir) && entry.eq_ignore_ascii_case(&path)) =>
            {
                ResolveOutcome::Found(ReplyMatch::Exact { outside: false })
            }
            FsFetch::Ok(Some(ResolvedCodeLink::File(file))) => ResolveOutcome::Found(ReplyMatch::Substituted(file)),
            FsFetch::Ok(Some(ResolvedCodeLink::Directory(_))) => ResolveOutcome::Found(ReplyMatch::Exact { outside: false }),
            FsFetch::Ok(Some(ResolvedCodeLink::Picker(_))) => ResolveOutcome::Found(ReplyMatch::Picker),
            FsFetch::Ok(None) | FsFetch::MissingPath => ResolveOutcome::Missing,
            FsFetch::MissingLocation => ResolveOutcome::MissingLocation,
            FsFetch::Failed => ResolveOutcome::Failed,
        };
    }
    match absolute_path_kind_status(srv, dir, &path).await {
        FsFetch::Ok(Some(_)) => {}
        FsFetch::Ok(None) | FsFetch::MissingPath => return ResolveOutcome::Missing,
        FsFetch::MissingLocation => return ResolveOutcome::MissingLocation,
        FsFetch::Failed => return ResolveOutcome::Failed,
    }
    let dir_norm = dir.replace('\\', "/");
    let is_root = !dir_norm.is_empty()
        && opencode_kit::path::same(opencode_kit::path::trim(&path), opencode_kit::path::trim(&dir_norm));
    let outside = dir_norm.is_empty() || (!is_root && crate::data::relative_path(&path, &dir_norm).is_none());
    ResolveOutcome::Found(ReplyMatch::Exact { outside })
}
