//! Bounded LRU budgets for hidden `Files` tab caches (`CodeDocState` syntax highlight chunks,
//! folded Find slabs, parsed CSV/TSV `tables` and inert `html` previews, and oversized raw text
//! `docs`).
//!
//! **Product invariant:** Every currently visible file tab (`host.visible_file_tabs()` across
//! `Side`, `Split`, `Bottom`, and narrow) is strictly pinned and never trimmed. Hidden normal
//! source files keep their raw text in memory (under [`HIDDEN_DOC_BUDGET`]) so switching between
//! open sidebar tabs stays instant — dropping only excess cached syntax-highlight chunks (the
//! visible viewport re-lexes in `< 1 ms`) and excess parsed `tables`/`html` previews (re-parsed
//! directly from resident `doc.text()` with zero HTTP round-trip). Only when total eligible hidden
//! text exceeds [`HIDDEN_DOC_BUDGET`] are hidden `tab_opened` docs evicted, large files
//! (`>= LARGE_DOC_THRESHOLD`) first so multi-MiB logs/CSVs/JSONs cannot pin unbounded RAM while
//! small source files stay instant.

use std::collections::HashSet;

use rustc_hash::FxHashSet;

use crate::{FilesHost, FilesPane, SessionFiles, delimited, html, ops};

/// Global byte budget across all hidden `CodeDocState` syntax-highlight chunks and ready Find
/// slabs (~25–60 chunks kept warm for rapid switching; drops multi-MiB scrolled highlight caches).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const HIDDEN_HIGHLIGHT_BUDGET: usize = 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub(crate) const HIDDEN_HIGHLIGHT_BUDGET: usize = 512 * 1024;

/// Global byte budget across all hidden parsed `delimited::Table` and `html::Page` projections
/// (including their `SlabFind` cell/run indexes).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const HIDDEN_PREVIEW_BUDGET: usize = 4 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub(crate) const HIDDEN_PREVIEW_BUDGET: usize = 1024 * 1024;

/// Global byte budget across all eligible hidden loaded text `docs` (plus remaining parsed
/// previews). Typical source files across 4+ tabs stay well under this cap and remain instant to
/// switch to; multi-MiB monster logs/CSVs/JSONs are evicted oldest-first above it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const HIDDEN_DOC_BUDGET: usize = 16 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub(crate) const HIDDEN_DOC_BUDGET: usize = 2 * 1024 * 1024;

/// Hidden docs at or above this size are evicted before small source files when enforcing
/// [`HIDDEN_DOC_BUDGET`], so a single 20 MiB log does not evict dozens of 20 KiB `.rs` tabs.
pub(crate) const LARGE_DOC_THRESHOLD: usize = 512 * 1024;

/// Kind of parsed preview dropped from a hidden tab whose raw `doc.text()` is still resident.
/// Strictly mutually exclusive with `SessionFiles::tables` and `SessionFiles::html`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EvictedPreview {
    Table,
    Html,
}

impl FilesPane {
    pub(crate) fn current_doc_seq(&self) -> u64 {
        self.doc_seq
    }

    pub(crate) fn next_doc_seq(&mut self) -> u64 {
        self.doc_seq = self.doc_seq.wrapping_add(1).max(1);
        self.doc_seq
    }

    /// Approximate `(docs, images, paths)` heap bytes across all open file sessions, deduplicating
    /// shared `known_files` / `known_dirs` `Arc` sets and shared `PathIndex` bindings.
    pub fn estimated_bytes(&self) -> (usize, usize, usize) {
        let mut docs = 0usize;
        let mut images = 0usize;
        let mut paths = 0usize;
        // Keys are this process's own pointer addresses (trusted), so Fx hashing.
        let mut seen_packed: FxHashSet<usize> = FxHashSet::default();
        let mut seen_sets: FxHashSet<usize> = FxHashSet::default();
        let mut seen_dirs: FxHashSet<usize> = FxHashSet::default();
        let mut seen_pdfs: FxHashSet<usize> = FxHashSet::default();
        docs = docs
            .saturating_add(self.empty_doc.resident_bytes())
            .saturating_add(self.filter.text.capacity());
        paths = paths
            .saturating_add(
                self.sessions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, SessionFiles)>() + 1),
            )
            .saturating_add(
                self.shared_dirs.capacity().saturating_mul(
                    std::mem::size_of::<(
                        crate::path_index::DirKey,
                        std::rc::Weak<std::cell::RefCell<crate::path_index::SharedDir>>,
                    )>() + 1,
                ),
            )
            .saturating_add(self.replies.estimated_bytes())
            .saturating_add(self.media.estimated_bytes())
            .saturating_add(watches_bytes(&self.watches));
        let mut count_packed = |set: &std::sync::Arc<crate::path_index::PackedPaths>| -> usize {
            if !seen_packed.insert(std::sync::Arc::as_ptr(set).addr()) {
                return 0;
            }
            set.estimated_bytes()
        };
        let mut count_set = |set: &std::sync::Arc<std::collections::BTreeSet<String>>| -> usize {
            if !seen_sets.insert(std::sync::Arc::as_ptr(set).addr()) {
                return 0;
            }
            set.iter().fold(0usize, |a, s| {
                a.saturating_add(std::mem::size_of::<String>()).saturating_add(s.capacity())
            })
        };
        for (sid, ws) in &self.sessions {
            paths = paths.saturating_add(sid.capacity());
            for (k, doc) in &ws.docs {
                docs = docs.saturating_add(k.capacity()).saturating_add(doc.resident_bytes());
                if self.reads.stale(sid, k) {
                    paths = paths
                        .saturating_add(sid.len())
                        .saturating_add(k.len())
                        .saturating_add(std::mem::size_of::<((String, String), u64)>() + 1);
                }
                #[cfg(not(target_arch = "wasm32"))]
                if self.auth_videos.is_loading(sid, k) || self.auth_videos.has_failed(sid, k) {
                    docs = docs
                        .saturating_add(sid.len())
                        .saturating_add(k.len())
                        .saturating_add(std::mem::size_of::<((String, String), u64)>() + 1);
                }
            }
            for path in self.reads.running_in(sid) {
                paths = paths
                    .saturating_add(sid.len())
                    .saturating_add(path.len())
                    .saturating_add(std::mem::size_of::<((String, String), u64)>() + 1);
            }
            for (k, table) in &ws.tables {
                docs = docs.saturating_add(k.capacity()).saturating_add(table.estimated_bytes());
            }
            for (k, page) in &ws.html {
                docs = docs.saturating_add(k.capacity()).saturating_add(page.estimated_bytes());
            }
            for (k, pdf) in &ws.pdfs {
                docs = docs
                    .saturating_add(k.capacity())
                    .saturating_add(pdf.estimated_bytes(&mut seen_pdfs));
            }
            docs = docs.saturating_add(ws.diagram.estimated_bytes());
            if ws.videos.capacity() > 0 {
                docs = docs.saturating_add(
                    ws.videos
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(String, crate::video::FileVideo)>() + 1),
                );
            }
            for (k, video) in &ws.videos {
                docs = docs
                    .saturating_add(k.capacity())
                    .saturating_add(video.estimated_bytes());
                #[cfg(not(target_arch = "wasm32"))]
                if (self.auth_videos.is_loading(sid, k) || self.auth_videos.has_failed(sid, k))
                    && !ws.docs.contains_key(k)
                {
                    docs = docs
                        .saturating_add(sid.len())
                        .saturating_add(k.len())
                        .saturating_add(std::mem::size_of::<((String, String), u64)>() + 1);
                }
            }
            for (k, img) in &ws.images {
                images = images.saturating_add(k.capacity()).saturating_add(img.decoded_bytes());
            }
            let btree_set_bytes = |set: &std::collections::BTreeSet<String>| -> usize {
                set.iter().fold(0usize, |a, s| {
                    a.saturating_add(std::mem::size_of::<String>())
                        .saturating_add(s.capacity())
                })
            };
            let tree_bytes = tree_model_bytes(&ws.tree);
            let search_bytes = search_state_bytes(&ws.search);
            let mut code_paths_bytes = ws
                .code_paths
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, crate::code_paths::CodePaths)>() + 1);
            for (k, cp) in &ws.code_paths {
                code_paths_bytes = code_paths_bytes
                    .saturating_add(k.capacity())
                    .saturating_add(cp.estimated_bytes());
            }
            let meta_paths = string_set_bytes(&ws.evicted_docs)
                .saturating_add(string_set_bytes(&ws.tab_opened))
                .saturating_add(string_set_bytes(&ws.script_loaded))
                .saturating_add(
                    ws.recent
                        .capacity()
                        .saturating_mul(std::mem::size_of::<String>())
                        .saturating_add(ws.recent.iter().fold(0usize, |a, s| a.saturating_add(s.capacity()))),
                )
                .saturating_add(
                    ws.doc_last_used
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(String, u64)>() + 1)
                        .saturating_add(ws.doc_last_used.keys().fold(0usize, |a, k| a.saturating_add(k.capacity()))),
                )
                .saturating_add(
                    ws.pending_jump
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(String, (u32, u32))>() + 1)
                        .saturating_add(ws.pending_jump.keys().fold(0usize, |a, k| a.saturating_add(k.capacity()))),
                )
                .saturating_add(
                    ws.link_opens
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(String, crate::LinkOpen)>() + 1)
                        .saturating_add(ws.link_opens.iter().fold(0usize, |a, (k, l)| {
                            a.saturating_add(k.capacity())
                                .saturating_add(l.heading.as_ref().map_or(0, String::capacity))
                        })),
                );
            paths = paths
                .saturating_add(count_packed(&ws.known_files))
                .saturating_add(count_set(&ws.known_dirs))
                .saturating_add(btree_set_bytes(&ws.expanded_dirs))
                .saturating_add(btree_set_bytes(&ws.listed_dirs))
                .saturating_add(tree_bytes)
                .saturating_add(search_bytes)
                .saturating_add(code_paths_bytes)
                .saturating_add(meta_paths);
            match &ws.dir_binding {
                crate::path_index::DirBinding::Unbound(lp) => {
                    paths = paths.saturating_add(lp.estimated_bytes_with(&mut count_packed));
                }
                crate::path_index::DirBinding::Shared(shared) => {
                    if seen_dirs.insert(std::rc::Rc::as_ptr(shared).addr())
                        && let Ok(dir) = shared.try_borrow()
                    {
                        paths = paths
                            .saturating_add(count_packed(&dir.known_files))
                            .saturating_add(count_set(&dir.known_dirs))
                            .saturating_add(dir.paths.estimated_bytes_with(&mut count_packed));
                    }
                }
            }
        }
        (docs, images, paths)
    }

    /// Whether any session holds a file tab/cache requiring `visible_file_tabs()` tracking.
    pub(crate) fn has_tracked_files(&self) -> bool {
        !self.shown_visible.is_empty()
            || !self.mounted_image_pins.is_empty()
            || !self.pending_mounted_images.borrow().is_empty()
            || !self.mounted_script_pins.borrow().is_empty()
            || self.sessions.values().any(|ws| {
                !ws.images.is_empty()
                    || !ws.evicted_images.is_empty()
                    || !ws.docs.is_empty()
                    || !ws.tables.is_empty()
                    || !ws.html.is_empty()
                    || !ws.pdfs.is_empty()
                    || !ws.evicted_previews.is_empty()
                    || !ws.evicted_docs.is_empty()
            })
    }

    /// Removes session `id` and offloads its heavy document, preview, image, PDF, and catalog
    /// buffers off the UI thread via `bg-drop`.
    pub fn remove_session(&mut self, id: &str) {
        self.clear_script_pins(id);
        crate::markdown::evict_session(id);
        self.stl_renders.forget_session(id);
        let Some(mut sess) = self.sessions.remove(id) else { return };
        for (_, mut doc) in sess.docs.drain() {
            doc.release_buffers_off_ui();
        }
        for (_, img) in sess.images.drain() {
            img.drop_pixels_off_ui();
        }
        for (_, view) in sess.stl_views.drain() {
            opencode_code_view::drop_off_ui(view.mesh);
        }
        for table in sess.tables.values() {
            sess.table_find.forget(table);
        }
        for page in sess.html.values() {
            sess.html_find.forget(page);
        }
        let tables = std::mem::take(&mut sess.tables);
        let html = std::mem::take(&mut sess.html);
        let pdfs = std::mem::take(&mut sess.pdfs);
        let known_files = std::mem::replace(&mut sess.known_files, crate::path_index::PackedPaths::empty_arc());
        let known_dirs = std::mem::replace(&mut sess.known_dirs, crate::path_index::empty_path_set());
        if !tables.is_empty()
            || !html.is_empty()
            || !pdfs.is_empty()
            || !known_files.is_empty()
            || !known_dirs.is_empty()
        {
            opencode_code_view::drop_off_ui((tables, html, pdfs, known_files, known_dirs));
        }
        self.maybe_drop_image_cache();
        if !self.has_open_docs() && crate::markdown::has_trimmable_cache() {
            crate::markdown::rest_trim_cache();
        }
    }
}

impl SessionFiles {
    /// Whether `path` was a loaded text file whose raw buffers were evicted while hidden under
    /// [`HIDDEN_DOC_BUDGET`] (mutually exclusive with `docs`). Used by `Workspace.OpenDocument`
    /// and `missing_version` so hidden-tab status checks do not trigger an evict/re-download loop.
    pub fn doc_evicted(&self, path: &str) -> bool {
        self.evicted_docs.contains(path)
    }

    /// Snapshot of `(has_table, has_html, has_evicted_preview)` for `path`, hashed into
    /// `Dep::Files` / `Dep::FilesDoc` so restoring an evicted preview invalidates UI memos.
    pub fn preview_cache_state(&self, path: &str) -> (bool, bool, bool) {
        (
            self.tables.contains_key(path),
            self.html.contains_key(path),
            self.evicted_previews.contains_key(path),
        )
    }

    /// Drops a hidden tab's parsed `Table` or `html::Page` off the UI thread while keeping its
    /// source text in `docs`, recording the preview kind so it re-parses instantaneously when
    /// shown again without an HTTP round-trip.
    pub(crate) fn evict_preview(&mut self, path: &str) -> bool {
        if let Some(table) = self.tables.remove(path) {
            self.table_find.forget(&table);
            opencode_code_view::drop_off_ui(table);
            self.evicted_previews.insert(path.to_owned(), EvictedPreview::Table);
            crate::shrink_if_empty(&mut self.tables);
            return true;
        }
        if let Some(page) = self.html.remove(path) {
            self.html_find.forget(&page);
            opencode_code_view::drop_off_ui(page);
            self.evicted_previews.insert(path.to_owned(), EvictedPreview::Html);
            crate::shrink_if_empty(&mut self.html);
            return true;
        }
        false
    }

    /// Re-parses an evicted `Table` or `html::Page` preview from resident `doc.text()`.
    pub(crate) fn restore_evicted_preview(&mut self, path: &str) -> bool {
        let Some(kind) = self.evicted_previews.remove(path) else {
            return false;
        };
        crate::shrink_if_empty(&mut self.evicted_previews);
        let Some(text) = self
            .docs
            .get(path)
            .filter(|d| d.content().is_text())
            .map(|d| d.text())
        else {
            return false;
        };
        match kind {
            EvictedPreview::Table => {
                if let Some(table) = delimited::Table::parse(path, text) {
                    self.tables.insert(path.to_owned(), table.into());
                    return true;
                }
            }
            EvictedPreview::Html => {
                if let Some(page) = html::Page::parse(path, text) {
                    self.html.insert(path.to_owned(), page);
                    return true;
                }
            }
        }
        false
    }

    /// Releases a hidden `tab_opened` text document's heavy buffers off the UI thread and records
    /// `path` in `evicted_docs` so switching back reloads it lazily from the live server.
    pub(crate) fn evict_doc(&mut self, path: &str) -> bool {
        let Some(mut doc) = self.docs.remove(path) else {
            return false;
        };
        if let Some(drawing) = self.diagram.current(&doc) {
            self.diagram_find.forget(&drawing);
            self.diagram.clear(&doc);
        }
        if let Some(table) = self.tables.remove(path) {
            self.table_find.forget(&table);
            opencode_code_view::drop_off_ui(table);
        }
        if let Some(page) = self.html.remove(path) {
            self.html_find.forget(&page);
            opencode_code_view::drop_off_ui(page);
        }
        if let Some(view) = self.md.get_mut(path) {
            view.clear_find();
        }
        self.evicted_previews.remove(path);
        self.code_paths.remove(path);
        self.doc_last_used.remove(path);
        doc.release_buffers_off_ui();
        drop(doc);
        self.script_loaded.remove(path);
        if self.script_loaded.is_empty() && self.script_loaded.capacity() > 8 {
            self.script_loaded.shrink_to_fit();
        }
        if self.tab_opened.contains(path) {
            self.evicted_docs.insert(path.to_owned());
        }
        self.docs_rev = self.docs_rev.wrapping_add(1);
        shrink_map_slack(&mut self.docs);
        crate::shrink_if_empty(&mut self.tables);
        crate::shrink_if_empty(&mut self.html);
        crate::shrink_if_empty(&mut self.evicted_previews);
        crate::shrink_if_empty(&mut self.code_paths);
        crate::shrink_if_empty(&mut self.doc_last_used);
        true
    }

    /// Drops an unmounted `tab_opened` / `script_loaded` PDF's buffered bytes and binary
    /// placeholder doc, recording `path` in `evicted_docs` when opened as a file tab.
    pub(crate) fn evict_pdf(&mut self, path: &str) -> Option<std::sync::Arc<[u8]>> {
        let pdf = self.pdfs.remove(path)?;
        if let Some(mut doc) = self.docs.remove(path) {
            doc.release_buffers_off_ui();
        }
        self.doc_last_used.remove(path);
        self.script_loaded.remove(path);
        if self.script_loaded.is_empty() && self.script_loaded.capacity() > 8 {
            self.script_loaded.shrink_to_fit();
        }
        if self.tab_opened.contains(path) {
            self.evicted_docs.insert(path.to_owned());
        }
        self.docs_rev = self.docs_rev.wrapping_add(1);
        shrink_map_slack(&mut self.docs);
        crate::shrink_if_empty(&mut self.pdfs);
        crate::shrink_if_empty(&mut self.doc_last_used);
        pdf.bytes
    }
}

fn string_set_bytes(set: &HashSet<String>) -> usize {
    let base = set
        .capacity()
        .saturating_mul(std::mem::size_of::<String>() + 1);
    set.iter().fold(base, |acc, s| acc.saturating_add(s.capacity()))
}

fn watches_bytes(watches: &crate::watch::Watches) -> usize {
    let table = watches
        .capacity()
        .saturating_mul(std::mem::size_of::<(crate::watch::WatchKey, crate::watch::WatchEntry)>() + 1);
    crate::watch::holder_sessions(watches).fold(table, |acc, sid| {
        acc.saturating_add(std::mem::size_of::<String>()).saturating_add(sid.len())
    })
}

fn tree_model_bytes(tree: &rune_kit::TreeModel<rune_kit::FileNode<bool>>) -> usize {
    if tree.is_empty() {
        return 0;
    }
    let mut total = tree
        .len()
        .saturating_mul(std::mem::size_of::<rune_kit::FileNode<bool>>().saturating_add(64));
    let mut stack: Vec<&str> = tree.children(None).collect();
    while let Some(id) = stack.pop() {
        total = total.saturating_add(id.len());
        if let Some(node) = tree.get(id) {
            total = total.saturating_add(node.label().len());
        }
        stack.extend(tree.children(Some(id)));
    }
    total
}

fn search_state_bytes(search: &crate::Search) -> usize {
    match search {
        crate::Search::Idle => 0,
        crate::Search::Searching { query, previous } => query
            .capacity()
            .saturating_add(previous.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(previous.iter().fold(0usize, |a, s| a.saturating_add(s.capacity()))),
        crate::Search::Ready { query, files } => query
            .capacity()
            .saturating_add(files.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(files.iter().fold(0usize, |a, s| a.saturating_add(s.capacity()))),
    }
}

fn shrink_map_slack<K: Eq + std::hash::Hash, V>(map: &mut std::collections::HashMap<K, V>) {
    if map.is_empty() && map.capacity() > 8 {
        map.shrink_to_fit();
    } else if map.capacity() > map.len().saturating_mul(2).saturating_add(16) {
        map.shrink_to(map.len().max(8));
    }
}

/// Marks a visible document MRU (skipping `files_mut()` when already newest), re-warms any
/// dropped Find slab off-UI when Find is open, re-parses any evicted CSV/TSV/HTML preview from
/// resident `doc.text()`, or triggers a lazy reload if its raw text was evicted under
/// [`HIDDEN_DOC_BUDGET`] (only when live and `session_directory` is known).
pub(crate) fn touch_or_restore_doc(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
    let (was_evicted_doc, need_preview, need_slab, need_touch) = {
        let pane = host.files();
        let cur_seq = pane.current_doc_seq();
        let Some(ws) = pane.sessions.get(sid) else {
            return false;
        };
        let evicted_doc = ws.evicted_docs.contains(path);
        let forced_source = ws.md.get(path).is_some_and(|v| v.mode.is_forced_source());
        let preview = !forced_source && ws.evicted_previews.contains_key(path);
        let doc = ws.docs.get(path);
        let slab = doc.is_some_and(|d| d.find_open() && !d.has_find_slab());
        let touch = doc.is_some() && ws.doc_last_used.get(path).copied() != Some(cur_seq);
        (evicted_doc, preview, slab, touch)
    };
    if was_evicted_doc {
        if host.is_live() && crate::data::read_directory(host, sid, path).is_some() {
            // Keep `evicted_docs` intact while offline or before `session_directory` loads;
            // once reachable, `ensure_file_loaded` clears it and kicks off the single read.
            ops::ensure_file_loaded(host, sid, path);
            if let Some(ws) = host.files_mut().sessions.get_mut(sid)
                && ws.evicted_docs.is_empty()
                && ws.evicted_docs.capacity() > 8
            {
                ws.evicted_docs.shrink_to_fit();
            }
            return true;
        }
        return false;
    }
    let mut changed = false;
    if need_preview || need_slab || need_touch {
        let pane = host.files_mut();
        let seq = if need_touch { pane.next_doc_seq() } else { 0 };
        if let Some(ws) = pane.sessions.get_mut(sid) {
            if need_preview {
                changed |= ws.restore_evicted_preview(path);
            }
            if need_slab && let Some(doc) = ws.docs.get_mut(path) {
                doc.prepare_slab();
            }
            if need_touch {
                ws.doc_last_used.insert(path.to_owned(), seq);
            }
        }
    }
    changed
}

/// Enforces [`HIDDEN_HIGHLIGHT_BUDGET`], [`HIDDEN_PREVIEW_BUDGET`], and [`HIDDEN_DOC_BUDGET`]
/// across all non-visible file tabs. Performs a read-only pre-scan first and never calls
/// `host.files_mut()` when already within budget.
pub(crate) fn trim_hidden_caches(host: &mut dyn FilesHost, visible: &[(String, String)]) -> bool {
    let side_open = host.side_open();
    let is_live = host.is_live();

    let mut hl_victims: Vec<(String, String)> = Vec::new();
    let mut preview_victims: Vec<(String, String)> = Vec::new();
    let mut doc_victims: Vec<(String, String)> = Vec::new();

    {
        let active_sid = host.active_session_id();
        let pane = host.files();
        let script_pins = pane.mounted_script_pins.borrow();
        let is_pinned = |sid: &str, path: &str| {
            visible.iter().any(|(s, p)| s == sid && p == path)
                || (side_open && pane.mounted_image_pins.iter().any(|(s, p)| s == sid && p == path))
                || (active_sid == Some(sid) && script_pins.iter().any(|(s, p)| s == sid && p == path))
        };

        // Pass 1: hidden syntax-highlight chunks and folded Find slabs.
        let mut hl_entries: Vec<(String, String, u64, usize)> = Vec::new();
        let mut hl_total: usize = 0;
        // Pass 2: hidden parsed `Table` and `html::Page` projections (`tab_opened` only so
        // non-tab plugin `ui.codeView` mounts are never evicted without a restore path).
        let mut preview_entries: Vec<(String, String, u64, usize)> = Vec::new();
        let mut preview_total: usize = 0;

        for (sid, ws) in &pane.sessions {
            for (path, doc) in &ws.docs {
                if is_pinned(sid, path) {
                    continue;
                }
                let used = ws.doc_last_used.get(path).copied().unwrap_or(0);
                if doc.has_cached_highlights() || doc.has_find_slab() {
                    let bytes = doc.highlight_bytes().saturating_add(doc.find_slab_bytes());
                    hl_total = hl_total.saturating_add(bytes);
                    hl_entries.push((sid.clone(), path.clone(), used, bytes));
                }
            }
            for (path, table) in &ws.tables {
                if is_pinned(sid, path) || !ws.is_evictable_owner(path) {
                    continue;
                }
                let used = ws.doc_last_used.get(path).copied().unwrap_or(0);
                let bytes = table.estimated_bytes();
                preview_total = preview_total.saturating_add(bytes);
                preview_entries.push((sid.clone(), path.clone(), used, bytes));
            }
            for (path, page) in &ws.html {
                if is_pinned(sid, path) || !ws.is_evictable_owner(path) {
                    continue;
                }
                let used = ws.doc_last_used.get(path).copied().unwrap_or(0);
                let bytes = page.estimated_bytes();
                preview_total = preview_total.saturating_add(bytes);
                preview_entries.push((sid.clone(), path.clone(), used, bytes));
            }
        }

        if hl_total > HIDDEN_HIGHLIGHT_BUDGET {
            hl_entries.sort_unstable_by_key(|(_, _, used, _)| *used);
            for (sid, path, _, bytes) in hl_entries {
                if hl_total <= HIDDEN_HIGHLIGHT_BUDGET {
                    break;
                }
                hl_total = hl_total.saturating_sub(bytes);
                hl_victims.push((sid, path));
            }
        }

        if preview_total > HIDDEN_PREVIEW_BUDGET {
            preview_entries.sort_unstable_by_key(|(_, _, used, _)| *used);
            for (sid, path, _, bytes) in preview_entries {
                if preview_total <= HIDDEN_PREVIEW_BUDGET {
                    break;
                }
                preview_total = preview_total.saturating_sub(bytes);
                preview_victims.push((sid, path));
            }
        }

        // Pass 3: hidden raw text docs + remaining previews (live sessions with a known directory
        // and `tab_opened` files only, never evicting plugin `Workspace.OpenDocument` handles or
        // docs holding an open Find bar or line selection). Count only eligible bytes toward
        // `doc_total` so an un-evictable large plugin doc cannot evict unrelated small tabs.
        if is_live {
            // The victims so far are exactly what passes 1–2 dropped: borrow their keys instead of
            // cloning every `(sid, path)` twice (paths are workspace file names, so SipHash stays).
            let dropped_hl: HashSet<(&str, &str)> = hl_victims.iter().map(|(s, p)| (s.as_str(), p.as_str())).collect();
            let dropped_preview: HashSet<(&str, &str)> =
                preview_victims.iter().map(|(s, p)| (s.as_str(), p.as_str())).collect();
            let mut doc_total: usize = 0;
            let mut eligible: Vec<(String, String, u64, usize)> = Vec::new();
            for (sid, ws) in &pane.sessions {
                let has_dir = host.session_directory(sid).is_some_and(|d| !d.is_empty());
                for (path, doc) in &ws.docs {
                    if is_pinned(sid, path) || !doc.content().is_text() {
                        continue;
                    }
                    if !has_dir
                        && (crate::data::is_virtual(path) || !opencode_kit::path::is_absolute(path))
                    {
                        continue;
                    }
                    let can_evict = ws.is_evictable_owner(path)
                        && !doc.find_open()
                        && doc.selection().is_none()
                        && !pane.reads.running(sid, path)
                        && !ws.pending_jump.contains_key(path)
                        && !ws.link_opens.contains_key(path)
                        && !ws.images.contains_key(path);
                    if !can_evict {
                        continue;
                    }
                    let key = (sid.as_str(), path.as_str());
                    let mut bytes = doc.resident_bytes();
                    if dropped_hl.contains(&key) {
                        bytes = bytes
                            .saturating_sub(doc.highlight_bytes())
                            .saturating_sub(doc.find_slab_bytes());
                    }
                    if !dropped_preview.contains(&key) {
                        if let Some(t) = ws.tables.get(path) {
                            bytes = bytes.saturating_add(t.estimated_bytes());
                        }
                        if let Some(h) = ws.html.get(path) {
                            bytes = bytes.saturating_add(h.estimated_bytes());
                        }
                    }
                    doc_total = doc_total.saturating_add(bytes);
                    let used = ws.doc_last_used.get(path).copied().unwrap_or(0);
                    eligible.push((sid.clone(), path.clone(), used, bytes));
                }
            }
            if doc_total > HIDDEN_DOC_BUDGET {
                // Evict large files (`>= LARGE_DOC_THRESHOLD`) oldest-first before touching small
                // source files so multi-MiB logs/JSONs don't displace instant small code tabs.
                eligible.sort_unstable_by_key(|(_, _, used, bytes)| {
                    (*bytes < LARGE_DOC_THRESHOLD, *used)
                });
                for (sid, path, _, bytes) in eligible {
                    if doc_total <= HIDDEN_DOC_BUDGET {
                        break;
                    }
                    doc_total = doc_total.saturating_sub(bytes);
                    doc_victims.push((sid, path));
                }
            }
        }
    }

    if hl_victims.is_empty() && preview_victims.is_empty() && doc_victims.is_empty() {
        return false;
    }

    // Borrowed keys: the set is done before `doc_victims` is consumed below.
    let doc_victim_set: HashSet<(&str, &str)> = doc_victims.iter().map(|(s, p)| (s.as_str(), p.as_str())).collect();
    let pane = host.files_mut();
    let mut structural_change = false;
    for (sid, path) in hl_victims {
        if doc_victim_set.contains(&(sid.as_str(), path.as_str())) {
            continue;
        }
        if let Some(doc) = pane.sessions.get_mut(&sid).and_then(|w| w.docs.get_mut(&path)) {
            doc.clear_highlights_off_ui();
            doc.drop_find_slab_off_ui();
        }
    }
    for (sid, path) in preview_victims {
        if doc_victim_set.contains(&(sid.as_str(), path.as_str())) {
            continue;
        }
        if let Some(ws) = pane.sessions.get_mut(&sid) {
            structural_change |= ws.evict_preview(&path);
        }
    }
    for (sid, path) in doc_victims {
        pane.reads.clear(&sid, &path);
        if let Some(ws) = pane.sessions.get_mut(&sid) {
            structural_change |= ws.evict_doc(&path);
        }
    }
    structural_change
}
