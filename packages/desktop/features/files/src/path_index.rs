//! Shared per-workspace directory catalog and [`PathIndex`] deduplication across open tabs.
//!
//! **Product invariant:** Every open sidebar tab stays instant to switch to (never blanked).
//! When multiple open tabs share the same `(server, directory)` (e.g. 4 tabs in `opencode-rune`),
//! they share one `Arc<BTreeSet<String>>` for `known_files`, one `Arc<BTreeSet<String>>` for
//! `known_dirs`, and one `LivePaths` / `Arc<PathIndex>` via a strong `Rc<RefCell<SharedDir>>`
//! per tab. `FilesPane::shared_dirs` holds only `Weak` references, so closing the last tab for a
//! directory drops its catalog and search index immediately without extra reclaim wiring.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

pub use opencode_search::path_index::{LivePaths, PathIndex};
use rune::time::Instant;
use rune::{Tx, Waker};

use crate::{
    DirBatch, FilesHost, FilesPane, SessionFiles, TreeLoad, TreeLoadEffect, TreeLoadEvent,
    TreeRefresh, TreeRefreshEffect, TreeRefreshEvent,
};

/// Shared empty set so [`SessionFiles::default`] does zero heap allocation for path sets.
pub(crate) fn empty_path_set() -> Arc<BTreeSet<String>> {
    static EMPTY: OnceLock<Arc<BTreeSet<String>>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(BTreeSet::new())))
}

/// Normalizes a workspace directory the same way [`opencode_kit::path::same`] compares paths
/// (trims trailing separators; folds `\` -> `/` and ASCII case on Windows paths).
fn normalize_dir_key(dir: &str) -> String {
    let trimmed = opencode_kit::path::trim(dir);
    if opencode_kit::path::windows(trimmed) {
        trimmed.replace('\\', "/").to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

/// Server vs fixture namespace for [`DirKey`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DirScope {
    Live(String),
    Fixture,
}

/// Canonical cache key scoping a shared directory catalog to one server and workspace folder.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DirKey {
    scope: DirScope,
    dir: String,
}

impl DirKey {
    pub(crate) fn live(server_base: &str, directory: &str) -> Self {
        Self {
            scope: DirScope::Live(server_base.trim_end_matches('/').to_owned()),
            dir: normalize_dir_key(directory),
        }
    }

    pub(crate) fn fixture(directory: &str) -> Self {
        let dir = if directory.is_empty() {
            "fixture".to_owned()
        } else {
            normalize_dir_key(directory)
        };
        Self { scope: DirScope::Fixture, dir }
    }

    /// Zero-allocation comparison against a live `(server_base, directory)` pair, matching
    /// [`DirKey::live`] normalization byte for byte.
    pub(crate) fn matches_live(&self, server_base: &str, directory: &str) -> bool {
        let DirScope::Live(ref base) = self.scope else {
            return false;
        };
        if base != server_base.trim_end_matches('/') {
            return false;
        }
        let trimmed = opencode_kit::path::trim(directory);
        if opencode_kit::path::windows(trimmed) {
            self.dir.len() == trimmed.len()
                && self.dir.bytes().zip(trimmed.bytes()).all(|(a, b)| {
                    a == if b == b'\\' { b'/' } else { b.to_ascii_lowercase() }
                })
        } else {
            self.dir == trimmed
        }
    }
}

impl SessionFiles {
    /// Whether this session's directory binding matches `(server_base, directory)` (an unbound
    /// `Idle` session matches until its first load binds it).
    pub fn matches_live_dir(&self, server_base: &str, directory: &str) -> bool {
        match &self.dir_binding {
            DirBinding::Shared(dir) => dir.borrow().key.matches_live(server_base, directory),
            DirBinding::Unbound(_) => self.tree_load.is_idle(),
        }
    }
}

/// Directory file/folder sets and latest-wins [`PathIndex`] shared by every open session tab in
/// the same `(server, directory)`.
pub(crate) struct SharedDir {
    pub(crate) key: DirKey,
    pub(crate) known_files: Arc<BTreeSet<String>>,
    pub(crate) known_dirs: Arc<BTreeSet<String>>,
    pub(crate) listed_dirs: BTreeSet<String>,
    pub(crate) paths: LivePaths,
}

impl SharedDir {
    fn new(key: DirKey, known_files: Arc<BTreeSet<String>>, known_dirs: Arc<BTreeSet<String>>) -> Self {
        Self {
            key,
            known_files,
            known_dirs,
            listed_dirs: BTreeSet::new(),
            paths: LivePaths::default(),
        }
    }

    pub(crate) fn root_listed(&self) -> bool {
        self.listed_dirs.contains("")
    }

    fn reindex(&mut self, waker: Option<&Waker>) {
        if let Some(w) = waker {
            self.paths.set_waker(w.clone());
        }
        self.paths.changed(self.known_files.iter().cloned().collect());
    }
}

/// Explicit binding between one [`SessionFiles`] and its path index.
pub(crate) enum DirBinding {
    /// Not yet attached to a concrete `(server, directory)` (e.g. `Default`, restored before the
    /// server reported its folder).
    Unbound(LivePaths),
    /// Attached to the shared directory catalog for `dir.borrow().key`.
    Shared(Rc<RefCell<SharedDir>>),
}

impl Default for DirBinding {
    fn default() -> Self {
        Self::Unbound(LivePaths::default())
    }
}

impl DirBinding {
    pub(crate) fn query(&self, q: &str, limit: usize) -> Vec<String> {
        match self {
            Self::Unbound(paths) => paths.query(q, limit),
            Self::Shared(dir) => dir.borrow().paths.query(q, limit),
        }
    }

    fn shared_rc(&self) -> Option<Rc<RefCell<SharedDir>>> {
        match self {
            Self::Unbound(_) => None,
            Self::Shared(dir) => Some(Rc::clone(dir)),
        }
    }
}

fn parent_of(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Fast read-only check so no-op refreshes skip `Arc::make_mut` entirely.
fn dir_entries_differ(
    known_files: &BTreeSet<String>,
    known_dirs: &BTreeSet<String>,
    rel_dir: &str,
    listed_files: &BTreeSet<&str>,
    listed_dirs: &BTreeSet<&str>,
) -> bool {
    let mut existing_files = 0usize;
    for f in known_files {
        if parent_of(f) == rel_dir {
            if !listed_files.contains(f.as_str()) {
                return true;
            }
            existing_files += 1;
        }
    }
    if existing_files != listed_files.len() {
        return true;
    }
    let mut existing_dirs = 0usize;
    for d in known_dirs {
        if parent_of(d) == rel_dir {
            if !listed_dirs.contains(d.as_str()) {
                return true;
            }
            existing_dirs += 1;
        }
    }
    existing_dirs != listed_dirs.len()
}

/// Merges one successfully listed directory's direct children into `(files, dirs, listed)`,
/// calling `Arc::make_mut` only when the directory's entries actually differ.
/// Returns `(dirs_changed, files_changed, removed_dirs)`.
fn merge_into_sets(
    known_files: &mut Arc<BTreeSet<String>>,
    known_dirs: &mut Arc<BTreeSet<String>>,
    listed_dirs_set: &mut BTreeSet<String>,
    rel_dir: &str,
    entries: Vec<(String, bool)>,
) -> (bool, bool, Vec<String>) {
    let mut listed_files: BTreeSet<&str> = BTreeSet::new();
    let mut listed_dirs: BTreeSet<&str> = BTreeSet::new();
    for (path, is_dir) in &entries {
        if *is_dir {
            listed_dirs.insert(path.as_str());
        } else {
            listed_files.insert(path.as_str());
        }
    }
    if !dir_entries_differ(known_files, known_dirs, rel_dir, &listed_files, &listed_dirs) {
        return (false, false, Vec::new());
    }
    let files_mut = Arc::make_mut(known_files);
    let dirs_mut = Arc::make_mut(known_dirs);
    let removed_dirs: Vec<String> = dirs_mut
        .iter()
        .filter(|d| parent_of(d) == rel_dir && !listed_dirs.contains(d.as_str()))
        .cloned()
        .collect();
    let before_files = files_mut.len();
    let before_dirs = dirs_mut.len();
    files_mut.retain(|f| parent_of(f) != rel_dir || listed_files.contains(f.as_str()));
    dirs_mut.retain(|d| parent_of(d) != rel_dir || listed_dirs.contains(d.as_str()));
    for dead in &removed_dirs {
        let prefix = format!("{dead}/");
        files_mut.retain(|f| !f.starts_with(&prefix));
        dirs_mut.retain(|d| d != dead && !d.starts_with(&prefix));
        listed_dirs_set.retain(|d| d != dead && !d.starts_with(&prefix));
    }
    let mut files_changed = files_mut.len() != before_files;
    let mut dirs_changed = dirs_mut.len() != before_dirs;
    for (path, is_dir) in entries {
        if is_dir {
            dirs_changed |= dirs_mut.insert(path);
        } else {
            files_changed |= files_mut.insert(path);
        }
    }
    (dirs_changed, files_changed, removed_dirs)
}

fn prune_removed_from_session(ws: &mut SessionFiles, removed_dirs: &[String]) -> bool {
    let before = ws.expanded_dirs.len();
    for dead in removed_dirs {
        let prefix = format!("{dead}/");
        ws.listed_dirs.retain(|d| d != dead && !d.starts_with(&prefix));
        ws.expanded_dirs.retain(|d| d != dead && !d.starts_with(&prefix));
    }
    ws.expanded_dirs.len() != before
}

/// RAII guard restoring every sibling session's `known_files`/`known_dirs` `Arc` clones even if
/// the in-place mutation closure unwinds.
struct RestoreSiblings<'a> {
    sessions: &'a mut HashMap<String, SessionFiles>,
    target: &'a Rc<RefCell<SharedDir>>,
    siblings: Vec<String>,
}

impl RestoreSiblings<'_> {
    fn restore_now(&mut self) {
        let Ok(shared) = self.target.try_borrow() else {
            return;
        };
        let files = Arc::clone(&shared.known_files);
        let dirs = Arc::clone(&shared.known_dirs);
        drop(shared);
        for sid in &self.siblings {
            if let Some(ws) = self.sessions.get_mut(sid) {
                ws.known_files = Arc::clone(&files);
                ws.known_dirs = Arc::clone(&dirs);
            }
        }
    }
}

impl Drop for RestoreSiblings<'_> {
    fn drop(&mut self) {
        self.restore_now();
    }
}

/// Mutates a [`SharedDir`]'s `Arc<BTreeSet<String>>` sets **in place** without cloning the sets
/// by temporarily swapping every bound sibling's `Arc` handle to [`empty_path_set`] (dropping the
/// strong count to 1 while `f` runs), then restoring the updated `Arc` clones onto all siblings
/// via [`RestoreSiblings`].
fn mutate_shared_sets<R>(
    pane: &mut FilesPane,
    target: &Rc<RefCell<SharedDir>>,
    f: impl FnOnce(&mut SharedDir) -> R,
) -> (Vec<String>, R) {
    let siblings: Vec<String> = pane
        .sessions
        .iter()
        .filter(|(_, ws)| matches!(&ws.dir_binding, DirBinding::Shared(d) if Rc::ptr_eq(d, target)))
        .map(|(sid, _)| sid.clone())
        .collect();
    let empty = empty_path_set();
    for sid in &siblings {
        if let Some(ws) = pane.sessions.get_mut(sid) {
            ws.known_files = Arc::clone(&empty);
            ws.known_dirs = Arc::clone(&empty);
        }
    }
    let mut guard = RestoreSiblings { sessions: &mut pane.sessions, target, siblings };
    let result = {
        let mut shared = target.borrow_mut();
        f(&mut shared)
    };
    guard.restore_now();
    let siblings = std::mem::take(&mut guard.siblings);
    drop(guard);
    (siblings, result)
}

impl FilesPane {
    /// Drops expired `Weak` entries from `shared_dirs` once the last tab for a directory closes.
    pub(crate) fn prune_dead_shared_dirs(&mut self) {
        self.shared_dirs.retain(|_, w| w.strong_count() > 0);
        crate::shrink_if_empty(&mut self.shared_dirs);
    }

    /// Attaches session `sid` to the shared catalog for `key`. Returns `true` when that catalog
    /// already has a root listing (`""`) hydrated onto `sid`, so `ensure_workspace_files` can
    /// skip a redundant `/api/fs/list` RPC and reuse the existing `Arc<PathIndex>`.
    pub(crate) fn bind_session_dir(&mut self, sid: &str, key: DirKey) -> bool {
        let already = self.sessions.get(sid).and_then(|ws| ws.dir_binding.shared_rc());
        if let Some(old_rc) = already {
            if old_rc.borrow().key == key {
                return old_rc.borrow().root_listed();
            }
            // Rebinding to a different `(server, directory)`: detach, reset session-cached sets
            // so files from the previous workspace cannot leak into the new `SharedDir`, and bump
            // load/refresh generations so obsolete in-flight replies cannot clobber the new target.
            let dir_changed = old_rc.borrow().key.dir != key.dir;
            if let Some(ws) = self.sessions.get_mut(sid) {
                ws.known_files = empty_path_set();
                ws.known_dirs = empty_path_set();
                ws.listed_dirs.clear();
                if dir_changed {
                    ws.expanded_dirs.clear();
                }
                ws.dir_binding = DirBinding::default();
                ws.tree_load.step(TreeLoadEvent::Reset);
                ws.tree_refresh = TreeRefresh::Idle;
                ws.tree_load_gen = ws.tree_load_gen.wrapping_add(1).max(1);
                ws.tree_refresh_gen = ws.tree_refresh_gen.wrapping_add(1).max(1);
            }
            drop(old_rc);
        }
        self.prune_dead_shared_dirs();
        let existing = self.shared_dirs.get(&key).and_then(std::rc::Weak::upgrade);
        let ws = self.sessions.entry(sid.to_owned()).or_default();
        if let Some(rc) = existing {
            let shared = rc.borrow();
            ws.known_files = Arc::clone(&shared.known_files);
            ws.known_dirs = Arc::clone(&shared.known_dirs);
            ws.listed_dirs.extend(shared.listed_dirs.iter().cloned());
            let hydrated = shared.root_listed();
            drop(shared);
            ws.dir_binding = DirBinding::Shared(rc);
            return hydrated;
        }
        let files = Arc::clone(&ws.known_files);
        let dirs = Arc::clone(&ws.known_dirs);
        let mut shared = SharedDir::new(key.clone(), files, dirs);
        if !ws.listed_dirs.is_empty() {
            shared.listed_dirs = ws.listed_dirs.clone();
        }
        if !shared.known_files.is_empty() {
            shared.reindex(self.waker.as_ref());
        }
        let rc = Rc::new(RefCell::new(shared));
        self.shared_dirs.insert(key, Rc::downgrade(&rc));
        ws.dir_binding = DirBinding::Shared(rc);
        false
    }

    /// Replaces `known_files` for `sid` (and any sibling tab sharing its directory, e.g. fixture
    /// mode) and rebuilds the shared [`PathIndex`] once.
    pub(crate) fn replace_known_files(&mut self, sid: &str, files: BTreeSet<String>) {
        let waker = self.waker.clone();
        let shared = self.sessions.get(sid).and_then(|ws| ws.dir_binding.shared_rc());
        if let Some(rc) = shared {
            let new_arc = Arc::new(files);
            let (siblings, changed) = mutate_shared_sets(self, &rc, |d| {
                if *d.known_files == *new_arc && d.listed_dirs.contains("") {
                    return false;
                }
                d.known_files = new_arc;
                d.listed_dirs.insert(String::new());
                d.reindex(waker.as_ref());
                true
            });
            if changed {
                for other in siblings {
                    if other != sid
                        && let Some(ws) = self.sessions.get_mut(&other)
                        && ws.tree_load.is_ready()
                    {
                        ws.rebuild_tree();
                    }
                }
            }
            return;
        }
        if let Some(ws) = self.sessions.get_mut(sid) {
            ws.known_files = Arc::new(files);
            ws.reindex(waker.as_ref());
        }
    }

    /// Inserts `path` into `sid`'s (shared) `known_files`, reindexing once on change.
    pub(crate) fn insert_known_file(&mut self, sid: &str, path: String) -> bool {
        let waker = self.waker.clone();
        let shared = self.sessions.get(sid).and_then(|ws| ws.dir_binding.shared_rc());
        if let Some(rc) = shared {
            if rc.borrow().known_files.contains(&path) {
                return false;
            }
            let (siblings, inserted) = mutate_shared_sets(self, &rc, |d| {
                let inserted = Arc::make_mut(&mut d.known_files).insert(path);
                if inserted {
                    d.reindex(waker.as_ref());
                }
                inserted
            });
            if inserted {
                for other in siblings {
                    if other != sid
                        && let Some(ws) = self.sessions.get_mut(&other)
                        && ws.tree_load.is_ready()
                    {
                        ws.rebuild_tree();
                    }
                }
            }
            return inserted;
        }
        if let Some(ws) = self.sessions.get_mut(sid) {
            if ws.known_files.contains(&path) {
                return false;
            }
            let inserted = Arc::make_mut(&mut ws.known_files).insert(path);
            if inserted {
                ws.reindex(waker.as_ref());
            }
            return inserted;
        }
        false
    }

    /// Removes `path` from `sid`'s (shared) `known_files`, reindexing once on change.
    pub(crate) fn remove_known_file(&mut self, sid: &str, path: &str) -> bool {
        let waker = self.waker.clone();
        let shared = self.sessions.get(sid).and_then(|ws| ws.dir_binding.shared_rc());
        if let Some(rc) = shared {
            if !rc.borrow().known_files.contains(path) {
                return false;
            }
            let (siblings, removed) = mutate_shared_sets(self, &rc, |d| {
                let removed = Arc::make_mut(&mut d.known_files).remove(path);
                if removed {
                    d.reindex(waker.as_ref());
                }
                removed
            });
            if removed {
                for other in siblings {
                    if other != sid
                        && let Some(ws) = self.sessions.get_mut(&other)
                        && ws.tree_load.is_ready()
                    {
                        ws.rebuild_tree();
                    }
                }
            }
            return removed;
        }
        if let Some(ws) = self.sessions.get_mut(sid) {
            if !ws.known_files.contains(path) {
                return false;
            }
            let removed = Arc::make_mut(&mut ws.known_files).remove(path);
            if removed {
                ws.reindex(waker.as_ref());
            }
            return removed;
        }
        false
    }

    /// Read-only check so `poll_files` skips `files_mut()` when no worker build is in flight.
    pub(crate) fn any_paths_building(&self) -> bool {
        self.shared_dirs
            .values()
            .any(|w| w.upgrade().is_some_and(|d| d.borrow().paths.is_building()))
            || self.sessions.values().any(|ws| {
                matches!(&ws.dir_binding, DirBinding::Unbound(paths) if paths.is_building())
            })
    }

    /// Polls every in-flight [`LivePaths`] builder once per unique directory.
    pub(crate) fn poll_paths(&mut self) -> bool {
        let mut changed = false;
        let mut has_dead = false;
        for weak in self.shared_dirs.values() {
            match weak.upgrade() {
                Some(rc) => changed |= rc.borrow_mut().paths.poll(),
                None => has_dead = true,
            }
        }
        if has_dead {
            self.prune_dead_shared_dirs();
        }
        for ws in self.sessions.values_mut() {
            if let DirBinding::Unbound(paths) = &mut ws.dir_binding {
                changed |= paths.poll();
            }
        }
        changed
    }
}

/// Binds `session_id` to `(server_base, directory)`, hydrating immediately from any sibling tab's
/// ready [`SharedDir`] or stepping `tree_load` and returning the fresh batch generation to spawn.
pub(crate) fn prepare_root_load(
    pane: &mut FilesPane,
    session_id: &str,
    server_base: &str,
    directory: &str,
    event: TreeLoadEvent,
) -> Option<u64> {
    let dir_key = DirKey::live(server_base, directory);
    if pane.bind_session_dir(session_id, dir_key) {
        let ws = pane.sessions.entry(session_id.to_owned()).or_default();
        if !ws.tree_load.is_ready() {
            ws.tree_load.step(TreeLoadEvent::Loaded);
            ws.rebuild_tree();
        }
        return None;
    }
    let ws = pane.sessions.entry(session_id.to_owned()).or_default();
    let effective = match event {
        TreeLoadEvent::Poll(now) if ws.tree_load.is_idle() => TreeLoadEvent::RequestLive(now),
        other => other,
    };
    if ws.tree_load.step(effective) == TreeLoadEffect::FetchRoot {
        ws.tree_load_gen = ws.tree_load_gen.wrapping_add(1).max(1);
        Some(ws.tree_load_gen)
    } else {
        None
    }
}

/// Applies a completed [`DirBatch`] onto its session and mirrors the single shared catalog and
/// [`PathIndex`] across every other open tab bound to the same `(server, directory)`.
pub(crate) fn apply_dir_batch(host: &mut dyn FilesHost, batch: DirBatch, tx: &mut Tx) -> bool {
    let has_root = batch.results.iter().any(|(rel, _)| rel.is_empty());
    // Reject obsolete replies if the session switched servers or workspace directory in flight,
    // releasing any matching in-flight load/refresh slot so the tree can never stick on Loading.
    if let Some(ref batch_key) = batch.dir_key {
        let current_key = host
            .live_server()
            .zip(host.session_directory(&batch.session_id).filter(|d| !d.is_empty()))
            .map(|(srv, dir)| DirKey::live(&srv.base, dir));
        if current_key.as_ref() != Some(batch_key) {
            let (rel_load, rel_ref) = host.files().sessions.get(&batch.session_id).map_or((false, false), |ws| (
                !batch.is_refresh && has_root && batch.generation != 0
                    && batch.generation == ws.tree_load_gen && matches!(ws.tree_load, TreeLoad::Loading { .. }),
                batch.is_refresh && batch.generation != 0 && batch.generation == ws.tree_refresh_gen
                    && matches!(ws.tree_refresh, TreeRefresh::Running { .. } | TreeRefresh::RunningStale { .. }),
            ));
            if let Some(ws) = (rel_load || rel_ref).then(|| host.files_mut().sessions.get_mut(&batch.session_id)).flatten() {
                if rel_load { ws.tree_load.step(TreeLoadEvent::CancelLoading); }
                if rel_ref { ws.tree_refresh.step(TreeRefreshEvent::Cancel); }
            }
            if rel_load && current_key.is_some()
                && host.files_tree_shown_session().as_deref() == Some(batch.session_id.as_str())
            {
                crate::ops::ensure_workspace_files(host, &batch.session_id);
                if host.files().sessions.get(&batch.session_id).is_some_and(|w| w.tree_load.is_ready()) {
                    tx.instant();
                    return true;
                }
            }
            return false;
        }
    }
    let now = Instant::now();
    let has_failed_root = batch
        .results
        .iter()
        .any(|(rel, entries)| rel.is_empty() && entries.is_none());
    let tree_visible = has_failed_root
        && host.files_tree_shown_session().as_deref() == Some(batch.session_id.as_str());
    let pane = host.files_mut();
    if !pane.sessions.contains_key(&batch.session_id) {
        return false;
    }
    if let Some(key) = batch.dir_key {
        pane.bind_session_dir(&batch.session_id, key);
    }
    let waker = pane.waker.clone();
    let shared_rc = pane
        .sessions
        .get(&batch.session_id)
        .and_then(|ws| ws.dir_binding.shared_rc());

    let mut root_succeeded = false;
    let mut root_failed = false;
    let mut succeeded_dirs: Vec<String> = Vec::new();
    let mut ok_batches: Vec<(String, Vec<(String, bool)>)> = Vec::new();
    for (rel_dir, maybe_entries) in batch.results {
        match maybe_entries {
            None => {
                if rel_dir.is_empty() {
                    root_failed = true;
                }
            }
            Some(entries) => {
                if rel_dir.is_empty() {
                    root_succeeded = true;
                }
                succeeded_dirs.push(rel_dir.clone());
                ok_batches.push((rel_dir, entries));
            }
        }
    }

    let (siblings, dirs_changed, files_changed, all_removed) = if ok_batches.is_empty() {
        (vec![batch.session_id.clone()], false, false, Vec::new())
    } else if let Some(rc) = shared_rc {
        let union_expanded: HashSet<String> = if batch.is_refresh && root_succeeded {
            pane.sessions
                .values()
                .filter(|ws| matches!(&ws.dir_binding, DirBinding::Shared(d) if Rc::ptr_eq(d, &rc)))
                .flat_map(|ws| ws.expanded_dirs.iter().cloned())
                .collect()
        } else {
            HashSet::new()
        };
        let (siblings, (d_chg, f_chg, removed)) = mutate_shared_sets(pane, &rc, |d| {
            let mut d_chg = false;
            let mut f_chg = false;
            let mut removed = Vec::new();
            for (rel_dir, entries) in ok_batches {
                d.listed_dirs.insert(rel_dir.clone());
                let (dc, fc, rem) = merge_into_sets(
                    &mut d.known_files,
                    &mut d.known_dirs,
                    &mut d.listed_dirs,
                    &rel_dir,
                    entries,
                );
                d_chg |= dc;
                f_chg |= fc;
                removed.extend(rem);
            }
            if batch.is_refresh && root_succeeded {
                d.listed_dirs.retain(|dir| dir.is_empty() || union_expanded.contains(dir));
            }
            if f_chg {
                d.reindex(waker.as_ref());
            }
            (d_chg, f_chg, removed)
        });
        (siblings, d_chg, f_chg, removed)
    } else {
        let Some(ws) = pane.sessions.get_mut(&batch.session_id) else {
            return false;
        };
        let mut d_chg = false;
        let mut f_chg = false;
        let mut removed = Vec::new();
        for (rel_dir, entries) in ok_batches {
            let (dc, fc, rem) = merge_into_sets(
                &mut ws.known_files,
                &mut ws.known_dirs,
                &mut ws.listed_dirs,
                &rel_dir,
                entries,
            );
            d_chg |= dc;
            f_chg |= fc;
            removed.extend(rem);
        }
        if f_chg {
            ws.reindex(waker.as_ref());
        }
        (vec![batch.session_id.clone()], d_chg, f_chg, removed)
    };

    let mut wake_delay = None;
    let origin_clean_refresh = if batch.is_refresh {
        if let Some(ws) = pane.sessions.get_mut(&batch.session_id)
            && batch.generation != 0
            && batch.generation == ws.tree_refresh_gen
        {
            match ws.tree_refresh.step(TreeRefreshEvent::Finished(now)) {
                TreeRefreshEffect::WakeAfter(d) => {
                    wake_delay = Some(d);
                    false
                }
                _ => root_succeeded,
            }
        } else {
            false
        }
    } else {
        false
    };

    let mut any_tree_changed = false;
    let mut any_became_failed = false;
    let succeeded_set: HashSet<&str> = succeeded_dirs.iter().map(String::as_str).collect();
    for sid in siblings {
        let is_origin = sid == batch.session_id;
        let Some(ws) = pane.sessions.get_mut(&sid) else {
            continue;
        };
        let mut newly_listed = false;
        for rel in &succeeded_dirs {
            newly_listed |= ws.listed_dirs.insert(rel.clone());
        }
        let expanded_changed = prune_removed_from_session(ws, &all_removed);
        let mut became_ready = false;
        if root_succeeded && !ws.tree_load.is_ready() {
            ws.tree_load.step(TreeLoadEvent::Loaded);
            became_ready = true;
        }
        if is_origin
            && !batch.is_refresh
            && root_failed
            && batch.generation != 0
            && batch.generation == ws.tree_load_gen
            && !ws.tree_load.is_ready()
        {
            let was_failed = ws.tree_load.is_failed();
            if let TreeLoadEffect::WakeAfter(d) = ws.tree_load.step(TreeLoadEvent::Failed(now))
                && tree_visible
            {
                wake_delay = Some(wake_delay.map_or(d, |cur| cur.min(d)));
            }
            any_became_failed |= !was_failed && ws.tree_load.is_failed();
        }
        if batch.is_refresh && root_succeeded {
            ws.listed_dirs.retain(|d| d.is_empty() || ws.expanded_dirs.contains(d));
        }
        if !is_origin
            && origin_clean_refresh
            && ws.expanded_dirs.iter().all(|e| succeeded_set.contains(e.as_str()))
        {
            // Sibling tab's entire visible tree was just refreshed cleanly (no trailing stale
            // refresh pending on origin): reset `Stale` to `Cooldown` to skip redundant rescans.
            ws.tree_refresh.step(TreeRefreshEvent::Synced(now));
        }
        let rebuild = became_ready
            || (ws.tree_load.is_ready()
                && (dirs_changed || files_changed || expanded_changed || (is_origin && newly_listed)));
        if rebuild {
            ws.rebuild_tree();
            any_tree_changed = true;
        }
    }
    if let Some(d) = wake_delay {
        tx.wake_after(d);
    }
    if any_tree_changed || any_became_failed {
        tx.instant();
        return true;
    }
    false
}
