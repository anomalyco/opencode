//! Shared per-workspace directory catalog and [`PathIndex`] deduplication across open tabs.
//!
//! **Product invariant:** Every open sidebar tab stays instant to switch to (never blanked).
//! When multiple open tabs share the same `(server, directory)` (e.g. 4 tabs in `opencode-rune`),
//! they share one `Arc<PackedPaths>` for `known_files` (also shared directly by `PathIndex`),
//! one `Arc<BTreeSet<String>>` for `known_dirs`, and one `LivePaths` via `Rc<RefCell<SharedDir>>`
//! per tab. `FilesPane::shared_dirs` holds only `Weak` references, so closing the last tab for a
//! directory drops its catalog and search index immediately without extra reclaim wiring.

mod batch;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use opencode_search::SearchArena;
pub use opencode_search::path_index::{LivePaths, PackedPaths, PathIndex};
use rune::Waker;

pub(crate) use batch::{apply_dir_batch, on_location_event, prepare_root_load};
use crate::{FilesPane, SessionFiles, TreeLoadEvent, TreeRefresh};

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

    /// Whether this key belongs to live server `server_base` (ignoring trailing slashes).
    pub(crate) fn matches_server(&self, server_base: &str) -> bool {
        let want = server_base.trim_end_matches('/');
        !want.is_empty() && matches!(&self.scope, DirScope::Live(base) if base == want)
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

    /// Whether this session is bound to a server other than `server_base` (unbound returns `false`).
    pub(crate) fn bound_to_other_server(&self, server_base: &str) -> bool {
        matches!(&self.dir_binding, DirBinding::Shared(dir) if !dir.borrow().key.matches_server(server_base))
    }
}

/// Directory file/folder sets and latest-wins [`PathIndex`] shared by every open session tab in
/// the same `(server, directory)`.
pub(crate) struct SharedDir {
    pub(crate) key: DirKey,
    pub(crate) known_files: Arc<PackedPaths>,
    pub(crate) known_dirs: Arc<BTreeSet<String>>,
    pub(crate) listed_dirs: BTreeSet<String>,
    pub(crate) paths: LivePaths,
}

impl SharedDir {
    fn new(key: DirKey, known_files: Arc<PackedPaths>, known_dirs: Arc<BTreeSet<String>>) -> Self {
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
        self.paths.changed_packed(Arc::clone(&self.known_files));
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

    pub(crate) fn version(&self) -> (usize, u64) {
        match self {
            Self::Unbound(paths) => (0, paths.version()),
            Self::Shared(dir) => (Rc::as_ptr(dir).addr(), dir.borrow().paths.version()),
        }
    }

    fn shared_rc(&self) -> Option<Rc<RefCell<SharedDir>>> {
        match self {
            Self::Unbound(_) => None,
            Self::Shared(dir) => Some(Rc::clone(dir)),
        }
    }
}

fn pack_or_empty(paths: PackedPaths) -> Arc<PackedPaths> {
    if paths.is_empty() { PackedPaths::empty_arc() } else { Arc::new(paths) }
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

/// Mutates a [`SharedDir`]'s shared sets without cloning sibling `Arc` handles by temporarily
/// swapping every bound sibling to shared empty singletons (dropping strong count to 1 while `f`
/// runs), then restoring the updated `Arc` clones onto all siblings via [`RestoreSiblings`].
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
    let empty_files = PackedPaths::empty_arc();
    let empty_dirs = empty_path_set();
    for sid in &siblings {
        if let Some(ws) = pane.sessions.get_mut(sid) {
            ws.known_files = Arc::clone(&empty_files);
            ws.known_dirs = Arc::clone(&empty_dirs);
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
    /// Detaches `sid` from its current workspace catalog, drops cached documents/previews off the
    /// UI thread, and forgets pending reads/fetches so stale workspace contents never leak across
    /// a server or directory rebind. Returns `true` if `sid` held any PDF entries to close.
    pub(crate) fn clear_session_binding(&mut self, sid: &str, clear_expanded: bool) -> bool {
        self.reads.forget_session(sid);
        self.forget_video_auth_session(sid);
        self.clear_deferred_search(sid);
        if let Some(prev) = self.find_fetches.remove(sid) {
            prev.cancel();
            crate::shrink_if_empty(&mut self.find_fetches);
        }
        self.mounted_image_pins.retain(|(s, _)| s != sid);
        self.pending_mounted_images.borrow_mut().retain(|(s, _)| s != sid);
        self.clear_script_pins(sid);
        if self.shown.as_ref().is_some_and(|(s, _)| s == sid) {
            self.shown = None;
        }
        if self.shown_watched.as_ref().is_some_and(|(s, _)| s == sid) {
            self.shown_watched = None;
        }
        self.shown_visible.retain(|(s, _)| s != sid);
        self.last_vis_stamp.set(None);
        let mut had_pdfs = false;
        if let Some(ws) = self.sessions.get_mut(sid) {
            ws.known_files = PackedPaths::empty_arc();
            ws.known_dirs = empty_path_set();
            ws.listed_dirs.clear();
            if clear_expanded {
                ws.expanded_dirs.clear();
            }
            ws.dir_binding = DirBinding::default();
            ws.search = crate::Search::Idle;
            ws.highlighted_filter_path = None;
            ws.clear_filtered_cache();
            for (_, mut doc) in ws.docs.drain() {
                doc.release_buffers_off_ui();
            }
            for (_, img) in ws.images.drain() {
                img.drop_pixels_off_ui();
            }
            for (_, table) in ws.tables.drain() {
                ws.table_find.forget(&table);
                opencode_code_view::drop_off_ui(table);
            }
            for (_, page) in ws.html.drain() {
                ws.html_find.forget(&page);
                opencode_code_view::drop_off_ui(page);
            }
            had_pdfs = !ws.pdfs.is_empty();
            let pdf_bytes: Vec<_> = ws.pdfs.drain().filter_map(|(_, p)| p.bytes).collect();
            if !pdf_bytes.is_empty() {
                opencode_code_view::drop_off_ui(pdf_bytes);
            }
            ws.diagram.clear_all();
            ws.diagram_find = Default::default();
            ws.md.clear();
            ws.videos.clear();
            ws.code_paths.clear();
            ws.evicted_images.clear();
            ws.evicted_previews.clear();
            ws.evicted_docs.clear();
            ws.doc_last_used.clear();
            ws.pending_jump.clear();
            ws.link_opens.clear();
            ws.tab_opened.clear();
            ws.script_loaded.clear();
            ws.recent.clear();
            ws.docs_rev = ws.docs_rev.wrapping_add(1);
            ws.tree_load.step(TreeLoadEvent::Reset);
            ws.tree_refresh = TreeRefresh::Idle;
            ws.tree_load_gen = ws.tree_load_gen.wrapping_add(1).max(1);
            ws.tree_refresh_gen = ws.tree_refresh_gen.wrapping_add(1).max(1);
        }
        crate::markdown::evict_session(sid);
        self.maybe_drop_image_cache();
        self.prune_dead_shared_dirs();
        had_pdfs
    }

    /// Discards unbound catalog sets, orphaned reads, and pre-loaded evictable docs before a
    /// session's first live bind while preserving pre-open UI intent (`tab_opened`, `md`
    /// source mode, `pending_jump`, `link_opens`, `expanded_dirs`), `Loading` placeholders,
    /// and plugin-owned `Workspace.OpenDocument` entries.
    fn prune_unbound_for_live(&mut self, sid: &str) {
        self.reads.forget_session(sid);
        self.forget_video_auth_session(sid);
        self.clear_deferred_search(sid);
        if let Some(prev) = self.find_fetches.remove(sid) {
            prev.cancel();
            crate::shrink_if_empty(&mut self.find_fetches);
        }
        let Some(ws) = self.sessions.get_mut(sid) else { return };
        ws.known_files = PackedPaths::empty_arc();
        ws.known_dirs = empty_path_set();
        ws.listed_dirs.clear();
        ws.search = crate::Search::Idle;
        ws.clear_filtered_cache();
        let stale: Vec<String> = ws
            .docs
            .iter()
            .filter(|(p, d)| ws.is_evictable_owner(p) && !d.content().is_loading())
            .map(|(p, _)| p.clone())
            .collect();
        for path in &stale {
            if let Some(mut doc) = ws.docs.remove(path) {
                doc.release_buffers_off_ui();
            }
            ws.remove_image(path);
            ws.clear_derived_previews(path);
            ws.code_paths.remove(path);
            ws.evicted_previews.remove(path);
            ws.evicted_docs.remove(path);
            ws.doc_last_used.remove(path);
            ws.videos.remove(path);
            if let Some(bytes) = ws.pdfs.remove(path).and_then(|p| p.bytes) {
                opencode_code_view::drop_off_ui(bytes);
            }
            crate::markdown::evict_doc(sid, path);
        }
        if !stale.is_empty() {
            ws.docs_rev = ws.docs_rev.wrapping_add(1);
        }
        self.maybe_drop_image_cache();
    }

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
            drop(old_rc);
            self.clear_session_binding(sid, dir_changed);
        } else if matches!(&key.scope, DirScope::Live(base) if !base.is_empty()) {
            self.prune_unbound_for_live(sid);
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
            ws.clear_filtered_cache();
            return hydrated;
        }
        let files = Arc::clone(&ws.known_files);
        let dirs = Arc::clone(&ws.known_dirs);
        let mut shared = SharedDir::new(key.clone(), files, dirs);
        if !ws.listed_dirs.is_empty() {
            shared.listed_dirs.clone_from(&ws.listed_dirs);
        }
        if !shared.known_files.is_empty() {
            shared.reindex(self.waker.as_ref());
        }
        let rc = Rc::new(RefCell::new(shared));
        self.shared_dirs.insert(key, Rc::downgrade(&rc));
        ws.dir_binding = DirBinding::Shared(rc);
        ws.clear_filtered_cache();
        false
    }

    fn rebuild_sibling_trees(&mut self, skip_sid: &str, siblings: Vec<String>) {
        for other in siblings {
            if other != skip_sid
                && let Some(ws) = self.sessions.get_mut(&other)
                && ws.tree_load.is_ready()
            {
                ws.rebuild_tree();
            }
        }
    }

    fn mutate_session_known_files(
        &mut self,
        sid: &str,
        mark_root_listed: bool,
        next_for: impl FnOnce(&PackedPaths, bool) -> Option<Arc<PackedPaths>>,
    ) -> bool {
        let waker = self.waker.clone();
        if let Some(rc) = self.sessions.get(sid).and_then(|ws| ws.dir_binding.shared_rc()) {
            let next = {
                let d = rc.borrow();
                next_for(&d.known_files, d.listed_dirs.contains(""))
            };
            let Some(next) = next else { return false };
            let (siblings, ()) = mutate_shared_sets(self, &rc, |d| {
                d.known_files = next;
                if mark_root_listed {
                    d.listed_dirs.insert(String::new());
                }
                d.reindex(waker.as_ref());
            });
            self.rebuild_sibling_trees(sid, siblings);
            return true;
        }
        if let Some(ws) = self.sessions.get_mut(sid)
            && let Some(next) = next_for(&ws.known_files, false)
        {
            ws.known_files = next;
            ws.reindex(waker.as_ref());
            return true;
        }
        false
    }

    /// Replaces `known_files` for `sid` (and any sibling tab sharing its directory, e.g. fixture
    /// mode) and rebuilds the shared [`PathIndex`] once.
    pub(crate) fn replace_known_files(&mut self, sid: &str, files: BTreeSet<String>) {
        let new_arc = if files.is_empty() { PackedPaths::empty_arc() } else { Arc::new(PackedPaths::from_btree(&files)) };
        self.mutate_session_known_files(sid, true, |cur, root_listed| {
            (!root_listed || *cur != *new_arc).then_some(new_arc)
        });
    }

    /// Inserts `path` into `sid`'s (shared) `known_files`, reindexing once on change.
    pub(crate) fn insert_known_file(&mut self, sid: &str, path: String) -> bool {
        self.mutate_session_known_files(sid, false, |cur, _| cur.with_inserted(&path).map(Arc::new))
    }

    /// Removes `path` from `sid`'s (shared) `known_files`, reindexing once on change.
    pub(crate) fn remove_known_file(&mut self, sid: &str, path: &str) -> bool {
        self.mutate_session_known_files(sid, false, |cur, _| cur.with_removed(path).map(pack_or_empty))
    }

    /// Read-only check for whether any shared or unbound [`LivePaths`] build is in flight.
    pub(crate) fn any_paths_building(&self) -> bool {
        self.shared_dirs
            .values()
            .any(|w| w.upgrade().is_some_and(|d| d.borrow().paths.is_building()))
            || self.sessions.values().any(|ws| {
                matches!(&ws.dir_binding, DirBinding::Unbound(paths) if paths.is_building())
            })
    }

    /// Read-only check so `poll_files` skips `files_mut()` until a built [`LivePaths`] is ready
    /// to land or an expired `shared_dirs` entry needs pruning.
    pub(crate) fn any_paths_ready_or_dead(&self) -> bool {
        self.shared_dirs
            .values()
            .any(|w| w.upgrade().is_none_or(|d| d.borrow().paths.has_ready()))
            || self.sessions.values().any(|ws| {
                matches!(&ws.dir_binding, DirBinding::Unbound(paths) if paths.has_ready())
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

/// Case-insensitive fuzzy/substring scorer reusing [`SearchArena`] (the scorer backing
/// [`PathIndex`] and `SessionFiles::local_files`) so merged sidebar file search matches local
/// ranking without pulling `rank_file_query_with` into `workspace_code`. Strips `:line` and
/// `#Lline` suffixes via `parse_path_and_line`, returns all matches (or `paths` verbatim when the
/// stripped query is empty), and breaks score ties by input order.
pub fn rank_file_query(paths: &[String], query: &str) -> Vec<String> {
    if paths.is_empty() {
        return Vec::new();
    }
    let (clean, _) = crate::data::parse_path_and_line(query);
    let q = clean.trim();
    if q.is_empty() {
        return paths.to_vec();
    }
    let mut arena = SearchArena::default();
    for path in paths {
        arena.push(path);
    }
    arena.query(q, paths.len()).into_iter().map(|i| paths[i].clone()).collect()
}
