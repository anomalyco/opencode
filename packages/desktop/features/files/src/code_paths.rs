//! Inline code that names a file becomes a link to it, as Desktop's Markdown marks it
//! (`session-ui/src/components/markdown.tsx` `markInlineCode` and `inlineCodeKind`): code that
//! reads as a path is checked, and shows as a link (`text-code-path`, no chip) while the answer is
//! yes. In a previewed Markdown file the path resolves against the file's folder and is checked
//! by listing that folder (`artifact-view.tsx`'s `links.exists`). In a finished reply it is
//! checked as Desktop's file plugin checks a link with no base (`resolve-link.ts`
//! `checkFileLinkExists`): an absolute path by listing its folder, any other by listing its
//! parent folder via `/api/fs/list` first and, only outside a home or filesystem-root workspace,
//! falling back to the server's file search (`/api/fs/find`), where the path itself or a unique or
//! several files ending with it count; a click resolves again and opens the file, or the Open file
//! picker on the path when several match.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use rune::Tx;

use super::links::{
    Link, classify, is_workspace_root, link_directory, open_link_from, open_workspace_directory,
    reveal_outside_file,
};
use crate::{FilesHost, FilesJob, ResolvedCodeLink};

/// What is known about one path (`LinkExistsEntry`, without its expiry: a document's checks go
/// with it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathCheck {
    Checking,
    Settled { exists: bool },
}

/// One document's checks, by the code's text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodePaths {
    checks: HashMap<String, PathCheck>,
    /// Moves when a check settles, so the preview draws again.
    pub rev: u64,
}

impl CodePaths {
    pub(crate) fn estimated_bytes(&self) -> usize {
        let table = self
            .checks
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, PathCheck)>() + 1);
        self.checks
            .keys()
            .fold(table, |acc, k| acc.saturating_add(k.capacity()))
    }

    /// The code naming files that exist.
    pub fn found(&self) -> impl Iterator<Item = &str> {
        self.checks
            .iter()
            .filter(|(_, c)| **c == PathCheck::Settled { exists: true })
            .map(|(k, _)| k.as_str())
    }
}

/// How long a positive, confirmed-missing, missing-location, or transient-failed reply path
/// answer stands. Negative entries clear early on file creation and stream reconnect (`watch.rs`).
const FOUND_FOR: Duration = Duration::from_secs(60);
const MISSING_FOR: Duration = Duration::from_secs(120);
const FAILED_FOR: Duration = Duration::from_secs(5);
const MISSING_LOCATION_FOR: Duration = Duration::from_secs(300);

/// What a finished reply's inline-code path resolved to on the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ReplyMatch {
    /// Matched the path directly without workspace suffix fallback (absolute, `~`, machine,
    /// existing `../` outside path, or exact workspace-relative path `file == path`).
    Exact { outside: bool },
    /// Relative/bare code resolved via workspace suffix search to a different nested path
    /// (e.g. `opencode.json` -> `tmp/oc-config-backup/opencode.json`).
    Substituted(String),
    /// Relative/bare code matched several workspace files; clicking opens the Open file picker.
    Picker,
}

mod media;
mod replies;
mod resolve;
mod shadow;
mod syntax;
pub use media::{MediaProbe, reply_media_found};
pub(crate) use replies::Replies;
pub(crate) use resolve::{absolute_path_is_dir, execute_check_code_path, execute_resolve_code_link};
use shadow::{outside_paths_in, shadowed_by_outside};
pub use syntax::{path_line_suffix, reads_as_path};
use syntax::{file_link, is_absolute_link, strip_parent_prefix};

/// The single-backtick code spans of Markdown `src` outside fenced blocks that read as paths.
fn candidates(src: &str) -> Vec<String> {
    const INDEX_THRESHOLD: usize = 16;
    let mut out: Vec<String> = Vec::new();
    let mut refs: [&str; INDEX_THRESHOLD] = [""; INDEX_THRESHOLD];
    let mut seen: Option<HashSet<&str>> = None;
    let mut fenced = false;
    for line in src.lines() {
        let lead = line.trim_start();
        if lead.starts_with("```") || lead.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut parts = line.split('`');
        parts.next();
        while let (Some(code), Some(_)) = (parts.next(), parts.next()) {
            let code = code.trim();
            if !reads_as_path(code) {
                continue;
            }
            if let Some(set) = &mut seen {
                if !set.insert(code) {
                    continue;
                }
            } else if out.len() >= INDEX_THRESHOLD {
                let mut set = HashSet::with_capacity(INDEX_THRESHOLD * 2);
                set.extend(refs);
                let inserted = set.insert(code);
                seen = Some(set);
                if !inserted {
                    continue;
                }
            } else if refs[..out.len()].contains(&code) {
                continue;
            } else {
                refs[out.len()] = code;
            }
            out.push(code.to_owned());
        }
    }
    out
}

/// Checks the paths Markdown file `path`'s inline code names, once each.
pub fn check_code_paths(host: &mut dyn FilesHost, sid: &str, path: &str) {
    if !super::markdown::is_markdown(path) {
        return;
    }
    let todo: Vec<String> = {
        let Some(ws) = host.files().sessions.get(sid) else { return };
        let Some(doc) = ws.docs.get(path).filter(|d| d.content().is_text()) else { return };
        let known = ws.code_paths.get(path);
        candidates(doc.text())
            .into_iter()
            .filter(|c| known.is_none_or(|k| !k.checks.contains_key(c)))
            .collect()
    };
    if todo.is_empty() {
        return;
    }
    let dir = link_directory(host, sid);
    let base = opencode_kit::path::parent(path).to_owned();
    let home = host.home_directory().into_owned();
    let server_base = host.live_server().map(|s| s.base.clone()).filter(|b| !b.is_empty());
    let mut jobs = Vec::new();
    {
        let ws = host.files_mut().sessions.entry(sid.to_owned()).or_default();
        for code in todo {
            let target = match classify(&code, &base, &dir, &home) {
                Link::Inside { path, .. } | Link::Machine { path, .. } => Some(path),
                Link::Web(_) | Link::Heading(_) | Link::Outside { .. } | Link::Skill { .. } => None,
            };
            let known_exists = target.as_ref().is_some_and(|t| ws.known_files.contains(t));
            let checks = ws.code_paths.entry(path.to_owned()).or_default();
            let Some(target) = target else {
                checks.checks.insert(code, PathCheck::Settled { exists: false });
                continue;
            };
            let Some(ref server_base) = server_base else {
                checks.checks.insert(code, PathCheck::Settled { exists: known_exists });
                checks.rev += 1;
                continue;
            };
            checks.checks.insert(code.clone(), PathCheck::Checking);
            jobs.push(FilesJob::CheckCodePath {
                session_id: sid.to_owned(),
                server_base: server_base.clone(),
                doc_path: path.to_owned(),
                code,
                directory: dir.clone(),
                target,
            });
        }
    }
    for job in jobs {
        host.spawn_job(job);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_code_path_checked(
    host: &mut dyn FilesHost,
    sid: &str,
    server_base: &str,
    directory: &str,
    doc: &str,
    code: String,
    exists: bool,
    tx: &mut Tx,
) {
    if server_base.is_empty()
        || !crate::watch::matches_live_server(host, server_base)
        || !host.files_untracked().sessions.get(sid).is_some_and(|ws| {
            ws.matches_live_dir(server_base, directory)
                && ws
                    .code_paths
                    .get(doc)
                    .is_some_and(|c| c.checks.get(&code) == Some(&PathCheck::Checking))
        })
    {
        return;
    }
    if let Some(checks) = host
        .files_mut()
        .sessions
        .get_mut(sid)
        .and_then(|ws| ws.code_paths.get_mut(doc))
    {
        checks.checks.insert(code, PathCheck::Settled { exists });
        checks.rev += 1;
        tx.instant();
    }
}

fn format_code_tip(path: &str, lines: Option<(u32, u32)>) -> String {
    match lines {
        Some((a, b)) if a == b => format!("{path}:{a}"),
        Some((a, b)) => format!("{path}:{a}-{b}"),
        None => path.to_owned(),
    }
}

/// Inline code in finished reply `body` known to name a file, mapped to an optional hover tooltip
/// shown when the resolved target differs from what was written (a workspace suffix match, or a
/// workspace-root file sharing its name with an outside-workspace path mentioned in the same
/// reply). Reading new candidates starts their checks, not a second view; suffix/picker matches
/// shadowed by an outside-workspace path in the same reply are omitted so bare filenames never
/// silently substitute an unrelated nested workspace file.
pub fn reply_code_links(host: &dyn FilesHost, session: &str, body: &str, live: bool) -> Option<Rc<HashMap<String, Option<String>>>> {
    if live || !body.contains('`') {
        return None;
    }
    let server = host.live_server()?;
    let sid = if session.is_empty() { host.active_session_id()? } else { session };
    let codes = candidates(body);
    if codes.is_empty() {
        return None;
    }
    let dir = link_directory(host, sid);
    let home = host.home_directory().into_owned();
    let waker = host.waker();
    let raw = host.files_untracked().replies.read(sid, codes, &server.base, || dir.clone(), &home, waker.as_ref(), |_| {
        replies::Resolver::Reply { server: server.clone(), dir: dir.clone(), home: home.clone() }
    })?;
    let need_shadow_check = raw.iter().any(|(code, hit)| match hit {
        ReplyMatch::Substituted(_) | ReplyMatch::Picker => true,
        ReplyMatch::Exact { outside: false } => {
            let (path, _) = file_link(code);
            !is_absolute_link(&path) && !path.starts_with('~')
        }
        ReplyMatch::Exact { outside: true } => false,
    });
    let phys = need_shadow_check
        .then(|| host.session_physical_directory(sid))
        .flatten();
    let outside = if need_shadow_check {
        outside_paths_in(body, &dir, phys.as_deref(), &home, &raw)
    } else {
        Vec::new()
    };
    let mut out = HashMap::with_capacity(raw.len());
    for (code, hit) in raw {
        match hit {
            ReplyMatch::Exact { outside: true } => {
                out.insert(code, None);
            }
            ReplyMatch::Exact { outside: false } => {
                let (path, lines) = file_link(&code);
                let relative = !is_absolute_link(&path) && !path.starts_with('~');
                let tip = if relative && shadowed_by_outside(&path, &outside, &dir) {
                    let root = opencode_kit::path::basename(&dir).trim_end_matches(['/', '\\']);
                    let label = if root.is_empty() { path } else { format!("{root}/{path}") };
                    Some(format_code_tip(&label, lines))
                } else {
                    None
                };
                out.insert(code, tip);
            }
            ReplyMatch::Substituted(file) => {
                let (path, lines) = file_link(&code);
                if shadowed_by_outside(strip_parent_prefix(&path), &outside, &dir) {
                    continue;
                }
                out.insert(code, Some(format_code_tip(&file, lines)));
            }
            ReplyMatch::Picker => {
                let (path, _) = file_link(&code);
                if shadowed_by_outside(strip_parent_prefix(&path), &outside, &dir) {
                    continue;
                }
                out.insert(code, None);
            }
        }
    }
    (!out.is_empty()).then(|| Rc::new(out))
}

/// A click on reply code naming a file (`code`): a plugin's link handler takes it first, as
/// any link; else the file opens at its lines, or the Open file picker on the path when several
/// files end with it. The path is resolved by exact `/api/fs/list` first (directories and
/// gitignored files included); only outside home/root directories does it fall back to
/// `/api/fs/find`. A path neither finds still opens as written.
pub fn open_code_path(host: &mut dyn FilesHost, code: &str, tx: &mut Tx) {
    open_code_path_from(host, code, crate::ops::OpenOrigin::Timeline, tx);
}

pub(crate) fn open_code_path_from(
    host: &mut dyn FilesHost,
    code: &str,
    origin: crate::ops::OpenOrigin,
    tx: &mut Tx,
) {
    if browser_policy::is_raw_unc_href(code) {
        host.toast_say(opencode_i18n::t!("rune.files.link.outside").to_owned(), code.trim().to_owned());
        return;
    }
    if host.plugin_open_link(code, tx) {
        return;
    }
    let Some(sid) = host.checked_out_active_session_id().map(str::to_owned) else { return };
    let (path, lines) = file_link(code);
    let machine = crate::data::is_machine_file(path_line_suffix(code.trim()).0);
    if machine
        || path.is_empty()
        || is_absolute_link(&path)
        || opencode_kit::path::is_absolute(&path)
        || path.starts_with('~')
        || path.starts_with("//")
    {
        return open_link_from(host, &sid, None, code, origin, tx);
    }
    let Some(server_base) = host.live_server().map(|s| s.base.clone()).filter(|b| !b.is_empty()) else {
        return;
    };
    let dir = link_directory(host, &sid);
    let home = host.home_directory().into_owned();
    host.spawn_job(FilesJob::ResolveCodeLink {
        session_id: sid,
        server_base,
        directory: dir,
        home,
        path,
        code: code.to_owned(),
        lines,
        origin,
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_code_link_resolved(
    host: &mut dyn FilesHost,
    sid: &str,
    server_base: &str,
    directory: &str,
    code: &str,
    lines: Option<(u32, u32)>,
    origin: crate::ops::OpenOrigin,
    target: Option<ResolvedCodeLink>,
    tx: &mut Tx,
) {
    if host.checked_out_active_session_id() != Some(sid)
        || server_base.is_empty()
        || !crate::watch::matches_live_server(host, server_base)
        || !crate::path_index::DirKey::live(server_base, directory)
            .matches_live(server_base, &link_directory(host, sid))
        || host
            .files_untracked()
            .sessions
            .get(sid)
            .is_some_and(|ws| !ws.matches_live_dir(server_base, directory))
    {
        return;
    }
    match target {
        Some(ResolvedCodeLink::Picker(query)) => open_file_picker(host, &query, tx),
        Some(ResolvedCodeLink::Directory(dir_path)) => open_directory_link(host, sid, &dir_path, tx),
        Some(ResolvedCodeLink::File(file)) => {
            let href = match lines {
                Some((a, b)) => format!("{file}:{a}-{b}"),
                None => file,
            };
            open_link_from(host, sid, None, &href, origin, tx);
        }
        None => open_link_from(host, sid, None, code, origin, tx),
    }
}

fn open_directory_link(host: &mut dyn FilesHost, sid: &str, dir_path: &str, tx: &mut Tx) {
    if !is_absolute_link(dir_path) {
        return open_workspace_directory(host, sid, dir_path, tx);
    }
    let dir = link_directory(host, sid);
    let phys = host.session_physical_directory(sid);
    for root in [Some(dir.as_str()), phys.as_deref()].into_iter().flatten() {
        if !root.is_empty() && let Some(rel) = crate::data::relative_path(dir_path, root) {
            return open_workspace_directory(host, sid, &rel, tx);
        }
    }
    if is_workspace_root(dir_path, &dir, phys.as_deref()) {
        return open_workspace_directory(host, sid, "", tx);
    }
    reveal_outside_file(host, dir_path);
}

/// The side region's Open file picker, its filter holding `query` (`renderer.tsx` `openPicker`).
pub fn open_file_picker(host: &mut dyn FilesHost, query: &str, tx: &mut Tx) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    crate::ops::ensure_workspace_files(host, &sid);
    {
        let pane = host.files_mut();
        pane.filter = rune::TextEdit::new(query);
        pane.filter.focused = true;
        let ws = pane.sessions.entry(sid.clone()).or_default();
        ws.highlighted_filter_path = None;
        ws.narrow = ws.narrow.step(crate::narrow::NarrowFilesEvent::AllFiles);
    }
    host.open_side_tab(&sid, super::data::OPEN_TAB_KEY, true, true, false, tx);
    host.set_file_filter(query, true);
    crate::ops::request_file_search(host, &sid, query);
}
