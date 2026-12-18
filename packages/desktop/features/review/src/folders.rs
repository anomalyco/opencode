//! An untracked folder is one Git status row. Only opening it reads its entries; the panel
//! remembers a loaded listing across collapse (`gui-plugins/src/review/folder-machine.ts`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use rune::Tx;

use crate::data::{ChangeList, FULL_DIFF_CONTEXT, insert_folder_nodes};
use crate::{ChangeMode, ReviewHost, ReviewJob, SessionReview};

/// Cached tree hashes for `SessionReview`, stored in one `Cell` so `bump_tree_rev` clears both.
#[derive(Clone, Copy)]
pub(crate) struct CachedTreeVersions {
    pub(crate) rev: u64,
    pub(crate) visible_len: usize,
    pub(crate) visible_ids: Option<u64>,
    pub(crate) snapshot: Option<(u64, bool)>,
}

pub(crate) type TreeVersionCache = std::cell::Cell<Option<CachedTreeVersions>>;

#[derive(Default)]
pub(crate) enum Listing {
    #[default]
    Unopened,
    Loading(Option<Weak<()>>),
    Ready { entries: usize, more: bool },
    Failed,
}

enum Event {
    Open(Option<Weak<()>>),
    Close,
    Loaded(usize, bool),
    Failed,
}

impl Listing {
    pub(crate) fn is_loading_live(&self) -> bool {
        matches!(self, Self::Loading(token) if token.as_ref().is_none_or(|t| t.strong_count() > 0))
    }

    pub(crate) fn is_unopened_or_dead(&self) -> bool {
        matches!(self, Self::Unopened) || (matches!(self, Self::Loading(_)) && !self.is_loading_live())
    }

    /// A transition returns true only when its caller needs to issue a request.
    fn step(&mut self, event: Event) -> bool {
        match event {
            Event::Open(token) if self.is_unopened_or_dead() => {
                *self = Self::Loading(token);
                return true;
            }
            Event::Close if matches!(self, Self::Failed) || self.is_unopened_or_dead() => {
                *self = Self::Unopened;
            }
            Event::Loaded(entries, more) if matches!(self, Self::Loading(_)) => {
                *self = Self::Ready { entries, more };
            }
            Event::Failed if matches!(self, Self::Loading(_)) => {
                *self = Self::Failed;
            }
            _ => {}
        }
        false
    }
}

impl SessionReview {
    pub fn folder_label(&self, path: &str) -> Option<String> {
        match self.folders.get(path)? {
            Listing::Ready { entries, more: true } => Some(opencode_i18n::t!("plugin.review.folder.more", count = *entries)),
            Listing::Ready { entries, .. } => Some(entries.to_string()),
            Listing::Failed => Some(opencode_i18n::t!("plugin.review.folder.failed").to_owned()),
            _ => None,
        }
    }

    /// Cached semantic hash of visible tree rows, folder-label states (without allocating
    /// `String` labels), and `listed` file statuses, keyed by `(tree_rev, tree.visible_len())`.
    /// Also returns whether any visible folder displays a localized label (`more` or `failed`).
    pub fn tree_snapshot_version(&self) -> (u64, bool) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let rev = self.tree_rev;
        let len = self.tree.visible_len();
        let cached = self.tree_version_cache.get().filter(|c| c.rev == rev && c.visible_len == len);
        if let Some(snap) = cached.and_then(|c| c.snapshot) {
            return snap;
        }
        let mut h = DefaultHasher::new();
        let mut localized = false;
        len.hash(&mut h);
        for i in 0..len {
            if let Some((node, tr)) = self.tree.row(i) {
                let label_key = self.folders.get(tr.id).map_or((0u8, 0usize), |listing| match listing {
                    Listing::Ready { entries, more: true } => {
                        localized = true;
                        (1, *entries)
                    }
                    Listing::Ready { entries, more: false } => (2, *entries),
                    Listing::Failed => {
                        localized = true;
                        (3, 0)
                    }
                    Listing::Unopened | Listing::Loading(_) => (0, 0),
                });
                (tr.id, node.dir, tr.depth, node.dir && self.tree.is_expanded(tr.id), label_key).hash(&mut h);
            }
        }
        self.listed.len().hash(&mut h);
        for path in &self.listed {
            let st = self.tree.get(path).and_then(|n| n.data.as_ref()).map(|m| m.status);
            (path, st).hash(&mut h);
        }
        let snap = (h.finish(), localized);
        self.tree_version_cache.set(Some(CachedTreeVersions {
            rev,
            visible_len: len,
            visible_ids: cached.and_then(|c| c.visible_ids),
            snapshot: Some(snap),
        }));
        snap
    }

    pub(crate) fn add_folder_nodes(&mut self) {
        insert_folder_nodes(&mut self.tree, self.folders.keys().map(String::as_str));
    }
}

/// Joins a relative untracked folder path beneath `root`, preserving `root`'s separator style
/// while rejecting empty or whitespace-only roots, null bytes, absolute/drive-prefixed paths,
/// empty segments, and `.` / `..` traversal segments.
fn join_untracked_subdir(root: &str, rel: &str) -> Option<String> {
    let base = opencode_kit::path::trim(root);
    if base.trim().is_empty()
        || root.trim().is_empty()
        || root.contains('\0')
        || rel.contains('\0')
        || opencode_kit::path::is_absolute(rel)
    {
        return None;
    }
    let clean = rel.trim_matches(opencode_kit::path::SEPARATORS);
    if clean.is_empty()
        || clean
            .split(opencode_kit::path::SEPARATORS)
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || opencode_kit::path::windows(clean)
    {
        return None;
    }
    let sep = if root.contains('\\') { '\\' } else { '/' };
    let joined = if sep == '\\' { clean.replace('/', "\\") } else { clean.replace('\\', "/") };
    if base.ends_with(opencode_kit::path::SEPARATORS) {
        Some(format!("{base}{joined}"))
    } else {
        Some(format!("{base}{sep}{joined}"))
    }
}

/// Re-fetches any untracked folder on the active session that stayed expanded after a
/// non-live `ReadFolder` reply reset its listing to [`Listing::Unopened`].
pub(crate) fn reopen_expanded(host: &mut dyn ReviewHost) -> bool {
    if !host.route_matches_server() {
        return false;
    }
    let Some(base) = host.live_server().map(|s| s.base.as_str()).filter(|b| !b.is_empty()) else {
        return false;
    };
    let Some(sid) = host.active_session_id() else { return false };
    let r = host.review_untracked();
    if r.waiting.contains(sid)
        || (r.diff_fetch.is_pending() && r.asked.as_ref().is_some_and(|(id, ..)| id == sid))
    {
        return false;
    }
    let Some(sr) = r
        .sessions
        .get(sid)
        .filter(|sr| sr.server_base == base && sr.load.ready() && !sr.folders.is_empty())
    else {
        return false;
    };
    let needs_reopen = sr
        .folders
        .iter()
        .any(|(p, l)| l.is_unopened_or_dead() && sr.tree.is_expanded(p));
    if !needs_reopen || !host.review_surface_visible() {
        return false;
    }
    let mut paths: Vec<String> = sr
        .folders
        .iter()
        .filter_map(|(p, l)| {
            (l.is_unopened_or_dead() && sr.tree.is_expanded(p)).then(|| p.clone())
        })
        .collect();
    paths.sort();
    let sid = sid.to_owned();
    for path in paths {
        expand_folder(host, &sid, &path, true);
    }
    true
}

/// Expands or collapses folder `path` in session `sid`'s change tree, issuing a server read
/// when an untracked folder is opened for the first time.
pub fn expand_folder(host: &mut dyn ReviewHost, sid: &str, path: &str, open: bool) {
    let live_base = host.live_server().map(|s| s.base.clone());
    let token = host.server_jobs_token();
    let resolved_dir = (open
        && host
            .review()
            .session_for(sid, live_base.as_deref())
            .is_some_and(|sr| sr.folders.get(path).is_some_and(Listing::is_unopened_or_dead))
        && live_base.is_some())
    .then(|| {
        let directory = host.session_directory(sid)?;
        let (root, rel) = crate::review_read_target(&host.review().refs, &directory, path)?;
        join_untracked_subdir(&root, &rel)
    })
    .flatten();
    let request = {
        let Some(sr) = host.review_mut().session_for_mut(sid, live_base.as_deref()) else { return };
        sr.tree.set_expanded(path, open);
        sr.bump_tree_rev();
        sr.stamp += 1;
        let (mode, generation) = (sr.mode, sr.generation);
        sr.folders.get_mut(path).and_then(|listing| {
            if open && listing.is_unopened_or_dead() {
                let Some(dir) = resolved_dir else {
                    *listing = Listing::Failed;
                    return None;
                };
                listing.step(Event::Open(token)).then_some((mode, generation, dir))
            } else {
                listing.step(if open { Event::Open(token) } else { Event::Close });
                None
            }
        })
    };
    host.on_review_changed(sid);
    let Some((mode, generation, dir)) = request else { return };
    let mode_name = if mode == ChangeMode::Branch { "branch" } else { "working" };
    let url = format!(
        "/api/vcs/diff?location%5Bdirectory%5D={}&mode={mode_name}&untracked=folders&context={}",
        opencode_search::query::percent_encode(&dir),
        FULL_DIFF_CONTEXT,
    );
    let server_base = live_base.unwrap_or_default();
    host.spawn_job(ReviewJob::ReadFolder {
        session_id: sid.to_owned(),
        server_base,
        path: path.to_owned(),
        mode,
        generation,
        url,
    });
}

fn discard_loaded(result: Result<ChangeList, String>) {
    if let Ok(rows) = result
        && !rows.files.is_empty()
    {
        opencode_code_view::prepared::drop_off_ui(rows.files);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_loaded(
    host: &mut dyn ReviewHost,
    sid: &str,
    server_base: &str,
    path: &str,
    mode: ChangeMode,
    generation: u64,
    result: Result<ChangeList, String>,
    tx: &mut Tx,
) {
    if server_base.is_empty() {
        discard_loaded(result);
        return;
    }
    let matches_session = host.review_untracked().sessions.get(sid).is_some_and(|sr| {
        sr.server_base == server_base
            && sr.mode == mode
            && sr.generation == generation
            && matches!(sr.folders.get(path), Some(Listing::Loading(_)))
    });
    if !matches_session {
        discard_loaded(result);
        return;
    }
    if host.live_server().is_none_or(|s| s.base != server_base) {
        discard_loaded(result);
        // Reset the matching parked listing so eviction is no longer pinned by a stale
        // `Listing::Loading` entry, while keeping tree expansion intact for `reopen_expanded`
        // to re-fetch once this server is active again.
        let Some(sr) = host.review_mut().sessions.get_mut(sid) else { return };
        if let Some(state) = sr.folders.get_mut(path) {
            *state = Listing::Unopened;
        }
        sr.bump_tree_rev();
        sr.stamp += 1;
        host.on_review_changed(sid);
        tx.instant();
        return;
    }
    let wrap = host.wrap_lines();
    {
        let review = host.review_mut();
        let (preferred_mode, expand_mode) = (review.diff_mode, review.expand_mode);
        let Some(sr) = review.sessions.get_mut(sid) else {
            discard_loaded(result);
            return;
        };
        let diff_mode = sr.effective_diff_mode(preferred_mode);
        match result {
            Err(_) => {
                if let Some(state) = sr.folders.get_mut(path) {
                    state.step(Event::Failed);
                    if !sr.tree.is_expanded(path) {
                        state.step(Event::Close);
                    }
                }
            }
            Ok(rows) => {
                let prefix = path.trim_matches(opencode_kit::path::SEPARATORS);
                let is_descendant = |p: &str| {
                    !prefix.is_empty()
                        && p.strip_prefix(prefix).is_some_and(|rest| {
                            rest.starts_with(opencode_kit::path::SEPARATORS)
                                && !rest.trim_matches(opencode_kit::path::SEPARATORS).is_empty()
                        })
                };
                let mut opened: HashMap<_, _> =
                    sr.folders.keys().map(|f| (f.clone(), sr.tree.is_expanded(f))).collect();
                let mut seen_folders = HashSet::new();
                let prev_folders = sr.folders.len();
                for folder in rows.folders {
                    if !is_descendant(&folder) || !seen_folders.insert(folder.clone()) {
                        continue;
                    }
                    opened.entry(folder.clone()).or_default();
                    sr.folders.entry(folder).or_default();
                }
                let added_folder = sr.folders.len() != prev_folders;
                let mut known: HashSet<String> = sr.meta.iter().map(|m| m.path.clone()).collect();
                let mut seen_files = HashSet::new();
                let mut known_added = HashSet::new();
                let mut new_meta = Vec::new();
                for m in rows.meta {
                    if !is_descendant(&m.path) || !seen_files.insert(m.path.clone()) {
                        continue;
                    }
                    if known.insert(m.path.clone()) {
                        known_added.insert(m.path.clone());
                        new_meta.push(m);
                    }
                }
                let scoped_entries = seen_files.len() + seen_folders.len();
                if let Some(state) = sr.folders.get_mut(path) {
                    state.step(Event::Loaded(scoped_entries, rows.more));
                }
                if !added_folder && new_meta.is_empty() {
                    if !rows.files.is_empty() {
                        opencode_code_view::prepared::drop_off_ui(rows.files);
                    }
                } else {
                    let offset =
                        sr.meta.iter().map(|m| m.listed.saturating_add(1)).max().unwrap_or(0);
                    let mut meta = std::mem::take(&mut sr.meta);
                    meta.extend(new_meta.into_iter().map(|mut m| {
                        m.listed = m.listed.saturating_add(offset);
                        Arc::new(m)
                    }));
                    let mut listed = (0..meta.len()).collect::<Vec<_>>();
                    listed.sort_unstable_by_key(|i| meta[*i].listed);
                    let paths = listed.into_iter().map(|i| meta[i].path.clone()).collect();
                    if sr.payloads.is_full() {
                        let (accepted, discarded): (Vec<_>, Vec<_>) = rows
                            .files
                            .into_iter()
                            .partition(|fd| known_added.remove(fd.path()));
                        if !discarded.is_empty() {
                            opencode_code_view::prepared::drop_off_ui(discarded);
                        }
                        sr.append_files(accepted, meta, paths, diff_mode, expand_mode, wrap);
                    } else {
                        sr.land_summary(meta, crate::SharedSlice::from(paths));
                        if !rows.files.is_empty() {
                            opencode_code_view::prepared::drop_off_ui(rows.files);
                        }
                    }
                    for (folder, open) in opened {
                        sr.tree.set_expanded(&folder, open);
                    }
                }
            }
        }
        sr.bump_tree_rev();
        sr.stamp += 1;
    }
    host.on_review_changed(sid);
    tx.instant();
}
