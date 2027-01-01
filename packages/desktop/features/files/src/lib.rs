//! Files panel (`packages/gui-extensions/src/file/`): workspace tree, file loading,
//! live watching, Markdown / HTML / table / Mermaid / image / video previews, inline-code path
//! resolution, and [`CodeViewer`](opencode_code_view::CodeViewer) integration.

#![forbid(unsafe_code)]

mod cache_budget;
mod download;
mod search;
mod sweep;
pub mod code_paths;
pub mod content;
pub mod data;
pub mod delimited;
mod frontmatter;
pub mod host;
pub mod html;
pub mod image;
mod label_find;
pub mod link_tip;
pub mod links;
pub mod markdown;
mod mermaid;
pub mod narrow;
pub mod ops;
pub mod path_index;
pub mod pdf;
pub mod poll;
mod table_view;
pub mod trace;
mod tree_machine;
pub mod video;
pub mod view;
pub mod viewer;
pub mod watch;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use opencode_code_view::CodeDocState;
use rune::{TextEdit, Waker};
use rune_kit::{FileNode, TreeModel};

use data::build_workspace_tree;

pub use search::Search;
pub use sweep::{FilesSweepMode, hibernate_sessions, sweep_files};
pub use code_paths::{
    CodePaths, PathCheck, check_code_paths, open_code_path, open_file_picker, reply_code_links,
};
pub use host::{
    FilesHost, FilesJob, FilesKeyMatch, FilesReply, MarkdownSelection, MenuPick, OpenInCurrent,
    OpenInMenuOption, ResolvedCodeLink,
};
pub use links::{Link, ReplyFileClick, click_reply_link, link_directory, open_link, open_reply_link};
pub use markdown::{
    MdView, Pictures, PreviewMode, PreviewModeEvent, READ_ICON, READ_W, ReadPicture,
    WRAP_STORAGE_KEY, WRAP_STORAGE_NS, WrapPrefs, file_find_step, scroll_to_heading,
    set_file_wrap, sync_rendered_find, toggle_rendered,
};
pub use ops::{
    apply_reply, ensure_file_loaded, ensure_workspace_files, execute_job, filtered_files,
    filtered_sidebar_files, on_tree_shown, open_workspace_file, open_workspace_file_at,
    open_workspace_file_for_session, open_workspace_file_source, open_workspace_file_viewer,
    prepare_preview_reload, read_file, read_script_file, refresh_workspace_tree, request_file_search,
    request_sidebar_file_search, retry_workspace_files, start_read, submit_files_filter,
    toggle_workspace_dir,
};
pub use poll::{key_files, poll_files, poll_reply_links};
pub use tree_machine::{
    TreeLoad, TreeLoadEffect, TreeLoadEvent, TreeRefresh, TreeRefreshEffect, TreeRefreshEvent,
};
pub use view::tree_scroll_tls_bytes;

pub struct SessionFiles {
    pub docs: HashMap<String, CodeDocState>,
    /// Shared across open tabs on the same `(server, directory)` (`path_index::SharedDir`).
    pub known_files: std::sync::Arc<path_index::PackedPaths>,
    pub(crate) dir_binding: path_index::DirBinding,
    /// Shared across open tabs on the same `(server, directory)` (`path_index::SharedDir`).
    pub known_dirs: std::sync::Arc<BTreeSet<String>>,
    pub expanded_dirs: BTreeSet<String>,
    pub listed_dirs: BTreeSet<String>,
    pub tree: TreeModel<FileNode<bool>>,
    /// Recently opened paths, oldest first (at most 30; the oldest drops off the front in O(1)).
    pub recent: VecDeque<String>,
    pub highlighted_filter_path: Option<String>,
    /// The server's search for the filter's query, its request sequence, and ask/clear revision.
    pub search: Search,
    pub(crate) search_seq: u64,
    pub(crate) search_rev: u64,
    /// Single-slot cached result of sidebar filtered-file ranking.
    filtered_cache: std::cell::RefCell<Option<FilteredCacheEntry>>,
    /// Cached non-placeholder visible row indices and `visible_ids_version` for `tree`.
    visible_tree_cache: std::cell::RefCell<Option<VisibleTreeCache>>,
    pub pending_jump: HashMap<String, (u32, u32)>,
    /// Files a link asked for, opened once they load.
    pub link_opens: HashMap<String, LinkOpen>,
    pub md: HashMap<String, markdown::MdView>,
    /// Decoded CSV/TSV documents. A failed or replaced read drops the previous revision.
    pub(crate) tables: HashMap<String, std::sync::Arc<delimited::Table>>,
    pub(crate) table_find: label_find::TableFind,
    pub(crate) html: HashMap<String, std::sync::Arc<html::Page>>,
    pub(crate) html_find: label_find::LabelFind<std::sync::Arc<html::Page>>,
    pub(crate) diagram_find: label_find::DiagramFind,
    pub(crate) diagram: mermaid::Stage,
    /// Each Markdown file's inline code paths, checked (`code_paths`).
    pub code_paths: HashMap<String, code_paths::CodePaths>,
    /// Picture files (and SVGs) as decoded images, with their zoom.
    pub images: HashMap<String, image::FileImage>,
    /// Evicted background picture metadata (0 decoded pixel bytes), mutually exclusive with `images`.
    pub(crate) evicted_images: HashMap<String, image::EvictedImage>,
    /// Evicted hidden CSV/TSV/HTML preview kinds, mutually exclusive with `tables` and `html`.
    pub(crate) evicted_previews: HashMap<String, cache_budget::EvictedPreview>,
    /// Hidden `tab_opened` text files evicted above `HIDDEN_DOC_BUDGET`, mutually exclusive with `docs`.
    pub(crate) evicted_docs: HashSet<String>,
    /// Monotonic MRU counter per loaded text document (used by `cache_budget`).
    pub(crate) doc_last_used: HashMap<String, u64>,
    /// Paths opened as concrete `file:` side-panel tabs so `prune_closed_tabs` never evicts
    /// documents created directly by third-party plugins via `Workspace.OpenDocument`.
    pub(crate) tab_opened: HashSet<String>,
    /// Paths loaded lazily by expanded patchless script file rows so hidden-tab cache budgets and
    /// sweeps evict them once unpinned without touching plugin `Workspace.OpenDocument` handles.
    pub(crate) script_loaded: HashSet<String>,
    /// Video files, each with its player and controls.
    pub videos: HashMap<String, video::FileVideo>,
    /// Loaded PDF metadata and bounded bytes for inline browser-pane PDF preview.
    pub pdfs: HashMap<String, pdf::FilePdf>,
    /// Paths whose inline preview exceeded the read budget (still downloadable via the toolbar).
    pub(crate) too_large: HashSet<String>,
    /// Root workspace directory listing lifecycle (`packages/app/src/workspaces/files/tree-machine.ts`).
    pub tree_load: TreeLoad,
    /// Throttled refresh lifecycle for an already-loaded workspace tree.
    pub tree_refresh: TreeRefresh,
    /// Monotonic generation of the active live root load batch (0 = none).
    pub(crate) tree_load_gen: u64,
    /// Monotonic generation of the active live refresh batch (0 = none).
    pub(crate) tree_refresh_gen: u64,
    /// Monotonic revision bumped whenever the rebuilt workspace tree changes.
    pub tree_rev: u64,
    /// Monotonic revision bumped whenever a document read starts, lands, or invalidates.
    pub docs_rev: u64,
    /// What the narrow window's Files view shows (`narrow`).
    pub narrow: narrow::NarrowFiles,
}

type VisibleTreeCache = (u64, usize, std::rc::Rc<[usize]>, u64);

/// Single-slot cached result of sidebar filtered-file ranking on [`SessionFiles`].
struct FilteredCacheEntry {
    query: String,
    dir_ver: (usize, u64),
    search_rev: (u64, u64, u8),
    locale_id: &'static str,
    keys_version: u64,
    list: std::rc::Rc<[String]>,
}

/// Where a link asked to land in the file it opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkOpen {
    pub lines: Option<(u32, u32)>,
    pub heading: Option<String>,
    pub origin: ops::OpenOrigin,
}

impl Default for SessionFiles {
    fn default() -> Self {
        Self {
            docs: HashMap::new(),
            known_files: path_index::PackedPaths::empty_arc(),
            dir_binding: Default::default(),
            known_dirs: path_index::empty_path_set(),
            expanded_dirs: BTreeSet::new(),
            listed_dirs: BTreeSet::new(),
            tree: TreeModel::new().key("files-tree"),
            recent: VecDeque::new(),
            highlighted_filter_path: None,
            search: Search::Idle,
            search_seq: 0,
            search_rev: 0,
            filtered_cache: std::cell::RefCell::new(None),
            visible_tree_cache: std::cell::RefCell::new(None),
            pending_jump: HashMap::new(),
            link_opens: HashMap::new(),
            md: HashMap::new(),
            tables: HashMap::new(),
            table_find: Default::default(),
            html: HashMap::new(),
            html_find: Default::default(),
            diagram_find: Default::default(),
            diagram: Default::default(),
            code_paths: HashMap::new(),
            images: HashMap::new(),
            evicted_images: HashMap::new(),
            evicted_previews: HashMap::new(),
            evicted_docs: HashSet::new(),
            doc_last_used: HashMap::new(),
            tab_opened: HashSet::new(),
            script_loaded: HashSet::new(),
            videos: HashMap::new(),
            pdfs: HashMap::new(),
            too_large: HashSet::new(),
            tree_load: TreeLoad::Idle,
            tree_refresh: TreeRefresh::Idle,
            tree_load_gen: 0,
            tree_refresh_gen: 0,
            tree_rev: 0,
            docs_rev: 0,
            narrow: narrow::NarrowFiles::default(),
        }
    }
}

impl SessionFiles {
    pub fn has_evicted_image(&self, path: &str) -> bool {
        self.evicted_images.contains_key(path)
    }

    pub fn is_script_loaded(&self, path: &str) -> bool {
        self.script_loaded.contains(path)
    }

    pub fn clear_script_loaded(&mut self, path: &str) {
        self.script_loaded.remove(path);
    }

    pub(crate) fn is_evictable_owner(&self, path: &str) -> bool {
        self.tab_opened.contains(path) || self.script_loaded.contains(path)
    }

    pub(crate) fn is_forced_source(&self, path: &str) -> bool {
        self.md.get(path).is_some_and(|v| v.mode.is_forced_source())
    }

    pub(crate) fn clear_derived_previews(&mut self, path: &str) {
        if let Some(previous) = self.tables.remove(path) {
            self.table_find.forget(&previous);
            opencode_code_view::drop_off_ui(previous);
        }
        if let Some(previous) = self.html.remove(path) {
            self.html_find.forget(&previous);
            opencode_code_view::drop_off_ui(previous);
        }
    }

    /// A reread starts with no rendered document. Drop the projection at the same time as the
    /// source: two revisions with the same path, dimensions and query can have different hits.
    pub fn invalidate_document(&mut self, path: &str) -> bool {
        self.close_preview(path);
        if let Some(mut doc) = self.docs.remove(path) {
            doc.release_buffers_off_ui();
        }
        self.evicted_previews.remove(path);
        self.evicted_docs.remove(path);
        self.too_large.remove(path);
        self.doc_last_used.remove(path);
        self.code_paths.remove(path);
        let had_pdf = self.pdfs.remove(path).is_some();
        self.clear_derived_previews(path);
        self.md.remove(path);
        self.docs_rev = self.docs_rev.wrapping_add(1);
        had_pdf || pdf::is_pdf(path)
    }

    /// Only a loaded, shown table is a Find target. A table in the source view keeps CodeViewer's
    /// ordinary selection, scroll and match ranges.
    pub(crate) fn shown_table(&self, path: &str) -> Option<&std::sync::Arc<delimited::Table>> {
        if self.is_forced_source(path) {
            return None;
        }
        self.tables.get(path).filter(|_| self.docs.get(path).is_some_and(|d| d.content().is_text()))
    }

    /// (Active index, count) for both the visible bar and its polite announcement.
    pub fn file_matches(&self, path: &str, doc: &CodeDocState) -> (usize, usize) {
        if let Some(page) = self.shown_html(path) {
            self.html_find.count(page)
        } else if let Some(table) = self.shown_table(path) {
            self.table_find.count(table)
        } else if let Some(drawing) = self.shown_diagram(path) {
            self.diagram_find.count(&drawing)
        } else if markdown::shows_rendered(self, path) {
            self.md.get(path).map_or((0, 0), |v| (v.active, v.matches.len()))
        } else {
            (doc.active_match_index(), doc.match_count())
        }
    }

    /// Resets rendered-preview state when switching to source view while keeping the loaded
    /// document and decoded media in memory.
    pub fn close_preview(&mut self, path: &str) {
        if let Some(doc) = self.docs.get(path)
            && let Some(drawing) = self.diagram.current(doc)
        {
            self.diagram_find.forget(&drawing);
            self.diagram.clear(doc);
        }
        if let Some(table) = self.tables.get(path) {
            self.table_find.forget(table);
        }
        if let Some(page) = self.html.get(path) {
            self.html_find.forget(page);
        }
        self.md.remove(path);
        if let Some(doc) = self.docs.get_mut(path) {
            doc.set_find_open(false);
        }
    }

    /// Releases all buffers (code, decoded images, video players, tables, HTML, code-path checks,
    /// pending jumps/link opens) when a file side tab closes or a preview tab is displaced.
    pub fn close_file(&mut self, path: &str) {
        self.clear_filtered_cache();
        self.invalidate_document(path);
        self.remove_image(path);
        self.tab_opened.remove(path);
        self.script_loaded.remove(path);
        self.videos.remove(path);
        self.pending_jump.remove(path);
        self.link_opens.remove(path);
        macro_rules! shrink_empty {
            ($($c:expr),+ $(,)?) => {
                $(if $c.is_empty() && $c.capacity() > 8 { $c.shrink_to_fit(); })+
            };
        }
        shrink_empty!(
            self.docs, self.images, self.evicted_images, self.evicted_previews,
            self.doc_last_used, self.tables, self.html, self.videos, self.pdfs,
            self.code_paths, self.md, self.evicted_docs, self.tab_opened, self.script_loaded,
        );
    }

    pub(crate) fn shown_diagram(&self, path: &str) -> Option<std::rc::Rc<mermaid::Diagram>> {
        (!self.is_forced_source(path)).then(|| self.diagram.current(self.docs.get(path)?)).flatten()
    }

    pub fn shown_html(&self, path: &str) -> Option<&std::sync::Arc<html::Page>> {
        markdown::shows_rendered(self, path).then(|| self.html.get(path)).flatten()
    }
    /// Whether `viewer::code_area_on` renders `path` through `CodeViewer` rather than any built-in
    /// preview or media stage (HTML, table, diagram, image, video, PDF, or rendered Markdown).
    pub fn shows_source(&self, path: &str) -> bool {
        self.shown_html(path).is_none()
            && self.shown_table(path).is_none()
            && self.shown_diagram(path).is_none()
            && image::showing(self, path).is_none()
            && image::evicted(self, path).is_none()
            && !self.videos.contains_key(path)
            && !self.pdfs.contains_key(path)
            && !(markdown::is_markdown(path) && markdown::shows_rendered(self, path))
    }

    pub(crate) fn previewable(&self, path: &str) -> bool {
        self.docs.get(path).is_some_and(|d| {
            d.content().is_text()
                && (markdown::is_markdown(path)
                    || image::is_svg(path)
                    || self.html.contains_key(path)
                    || self.tables.contains_key(path)
                    || self.evicted_previews.contains_key(path)
                    || self.diagram.current(d).is_some())
        })
    }

    pub fn local_files(&self, q: &str, limit: usize) -> Vec<String> { self.dir_binding.query(q, limit) }

    pub(crate) fn ask_search(&mut self, query: &str) -> bool {
        if !self.search.ask(query) { return false; }
        self.search_rev = self.search_rev.wrapping_add(1);
        true
    }

    pub(crate) fn clear_filtered_cache(&mut self) { *self.filtered_cache.get_mut() = None; self.search_rev = self.search_rev.wrapping_add(1); }

    /// Cached filtered file paths for `query`, keyed on `(trimmed query, dir_binding.version(),
    /// search rev/seq/phase)` so redraws reuse one `Rc<[String]>` without re-hashing `Search`.
    pub fn filtered_files_cached(&self, query: &str) -> std::rc::Rc<[String]> { self.filtered_files_cached_versioned(query).0 }

    pub(crate) fn filtered_files_cached_versioned(&self, query: &str) -> (std::rc::Rc<[String]>, u64) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let q = query.trim();
        let dir_ver = self.dir_binding.version();
        // Only `ask_search` enters `Searching` (bumping `search_rev`); `data.rs`, `path_index.rs`,
        // and `sweep.rs` only transition to `Ready` (from `Searching`) or `Idle`, changing `phase`.
        let s_rev = (self.search_rev, self.search_seq, self.search.phase());
        let locale_id = opencode_i18n::locale().id();
        if let Some(hit) = self.filtered_cache.borrow().as_ref().filter(|c| {
            c.dir_ver == dir_ver && c.search_rev == s_rev && c.locale_id == locale_id && c.query == q
        }) {
            return (std::rc::Rc::clone(&hit.list), hit.keys_version);
        }
        let mut pool: Vec<String> = self.search.found().to_vec();
        let (clean, _) = data::parse_path_and_line(q);
        let local = self.local_files(clean.trim(), 100);
        let list: std::rc::Rc<[String]> = if pool.is_empty() {
            std::rc::Rc::from(local)
        } else {
            for f in local {
                if !pool.contains(&f) { pool.push(f); }
            }
            std::rc::Rc::from(data::rank_file_query(&pool, q))
        };
        let mut kh = DefaultHasher::new();
        list.hash(&mut kh);
        let keys_version = kh.finish();
        *self.filtered_cache.borrow_mut() = Some(FilteredCacheEntry {
            query: q.to_owned(),
            dir_ver,
            search_rev: s_rev,
            locale_id,
            keys_version,
            list: std::rc::Rc::clone(&list),
        });
        (list, keys_version)
    }

    /// The known files changed: their index builds again, off the UI thread.
    pub fn reindex(&mut self, waker: Option<&Waker>) {
        self.clear_filtered_cache();
        let packed = std::sync::Arc::clone(&self.known_files);
        match &mut self.dir_binding {
            path_index::DirBinding::Unbound(paths) => {
                if let Some(w) = waker { paths.set_waker(w.clone()); }
                paths.changed_packed(packed);
            }
            path_index::DirBinding::Shared(dir) => {
                let mut shared = dir.borrow_mut();
                if !std::sync::Arc::ptr_eq(&shared.known_files, &packed) {
                    shared.known_files = std::sync::Arc::clone(&packed);
                }
                if let Some(w) = waker { shared.paths.set_waker(w.clone()); }
                shared.paths.changed_packed(packed);
            }
        }
    }

    /// Cached non-placeholder visible row indices and [`view::visible_ids_version`] for `tree`,
    /// invalidated whenever `tree_rev` or `tree.visible_len()` changes.
    pub fn visible_tree_rows(&self) -> (std::rc::Rc<[usize]>, u64) {
        let rev = self.tree_rev;
        let vis_len = self.tree.visible_len();
        if let Some((r, len, indices, ver)) = self.visible_tree_cache.borrow().as_ref()
            && *r == rev
            && *len == vis_len
        {
            return (std::rc::Rc::clone(indices), *ver);
        }
        let indices: std::rc::Rc<[usize]> = (0..vis_len)
            .filter(|&i| self.tree.row(i).is_some_and(|(n, _)| n.data != Some(true)))
            .collect();
        let ver = view::visible_ids_version(&self.tree, Some(&indices));
        *self.visible_tree_cache.borrow_mut() = Some((rev, vis_len, std::rc::Rc::clone(&indices), ver));
        (indices, ver)
    }

    pub fn rebuild_tree(&mut self) {
        let selected: Vec<String> = self.tree.selected().map(str::to_owned).collect();
        self.tree = build_workspace_tree(&self.known_files, &self.known_dirs, &self.expanded_dirs);
        let mut first = true;
        for id in selected {
            if self.tree.contains(&id) {
                if first { self.tree.select(&id); first = false; } else { self.tree.set_selected(&id, true); }
            }
        }
        *self.visible_tree_cache.get_mut() = None;
        self.tree_rev = self.tree_rev.wrapping_add(1);
    }

    /// Toggles `dir_path` in place when `known_files`/`known_dirs` (and placeholders) are unchanged,
    /// keeping a selected descendant selected across collapse (matching `rebuild_tree`).
    pub(crate) fn set_dir_expanded(&mut self, dir_path: &str, open: bool) {
        let reselect = (!open).then(|| self.tree.cursor().filter(|&id| self.tree.is_selected(id) && std::iter::successors(self.tree.parent(id), |&p| self.tree.parent(p)).any(|p| p == dir_path))).flatten().map(str::to_owned);
        self.tree.set_expanded(dir_path, open);
        if let Some(id) = reselect && !self.tree.is_selected(&id) { self.tree.select(&id); }
        *self.visible_tree_cache.get_mut() = None;
        self.tree_rev = self.tree_rev.wrapping_add(1);
    }

    pub fn push_recent(&mut self, path: &str) {
        self.recent.retain(|p| p != path);
        self.recent.push_back(path.to_owned());
        if self.recent.len() > 30 { self.recent.pop_front(); }
    }
}

/// Direct children of one directory: `(relative_path, is_dir)`.
pub(crate) type DirEntries = Vec<(String, bool)>;

/// One completed background directory listing or tree refresh batch.
/// `None` entries represent a failed server/network fetch (never treated as an empty folder).
pub(crate) struct DirBatch {
    pub session_id: String,
    pub dir_key: Option<path_index::DirKey>,
    pub generation: u64,
    pub is_refresh: bool,
    pub missing_location: bool,
    pub results: Vec<(String, Option<DirEntries>)>,
}
pub(crate) struct FindBatch { pub dir_key: path_index::DirKey, pub session_id: String, pub seq: u64, pub query: String, pub found: Vec<String> }

pub struct FilesPane {
    pub(crate) replies: code_paths::Replies,
    /// Whether the video and audio files replies name are there (`code_paths/media.rs`).
    pub(crate) media: code_paths::Replies,
    /// Last count read for the active find bar; don't repeat it for every typed character.
    pub(crate) spoken_match: Option<(String, String, usize, usize)>,
    pub sessions: HashMap<String, SessionFiles>,
    /// Weak directory catalog table keyed by `(server, normalized_dir)`; drops automatically
    /// once the last open tab for that directory closes.
    pub(crate) shared_dirs: HashMap<path_index::DirKey, std::rc::Weak<std::cell::RefCell<path_index::SharedDir>>>,
    pub empty_doc: CodeDocState,
    /// Shared empty session returned when a session is absent or its binding changed.
    empty_session: SessionFiles,
    pub filter: TextEdit,
    pub wrap: markdown::WrapPrefs,
    /// How wide rendered Markdown and HTML run, the same for every file.
    pub read_width: markdown::ReadWidth,
    /// Each file's reads (`content`), and each spawned read attempt's originating server base URL.
    pub reads: content::Reads,
    pub(crate) read_servers: HashMap<u64, String>,
    /// Authenticated remote video downloads (`Authorization` header -> `TempMediaFile`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) auth_videos: video::AuthVideoDownloads,
    /// In-flight byte-preserving file downloads from the artifact preview menu.
    pub(crate) downloads: download::FileDownloads,
    /// The server watches the open files hold (`watch`).
    pub watches: watch::Watches,
    /// The active file tab last transitioned to (settled immediately, even for unwatched paths).
    pub(crate) shown: Option<(String, String)>,
    /// The active file tab whose server file watch was last settled.
    pub(crate) shown_watched: Option<(String, String)>,
    /// Last observed `side_open()` state so collapsing the side panel on a non-file tab trims RAM.
    pub(crate) shown_side_open: bool,
    /// Last settled [`FilesHost::visibility_stamp`] for zero-alloc quiet `poll_files` ticks.
    pub(crate) last_vis_stamp: std::cell::Cell<Option<u64>>,
    /// Pending image/cache trims deferred while route side effects are armed.
    pub(crate) deferred_trims: std::cell::Cell<poll::TrimDeferred>,
    /// Last observed set of concrete visible `file:` tabs across `Side`, `Split`, `Bottom`, narrow.
    pub(crate) shown_visible: Vec<(String, String)>,
    /// The session on screen last, so one that comes to show reads what changed meanwhile.
    pub(crate) shown_session: Option<String>,
    /// The sessions (and live `DirKey`, if any) whose workspace file trees were visible last, so
    /// reopening, switching back, server moves, or `/cd` trigger a reload or throttled refresh.
    pub(crate) shown_trees: Vec<(String, Option<path_index::DirKey>)>,
    /// Completed directory listings and refresh batches from background workers.
    pub(crate) dir_results: (std::sync::mpsc::Sender<DirBatch>, std::sync::mpsc::Receiver<DirBatch>),
    /// In-flight `spawn_dir_batch` workers not yet drained from `dir_results` (1:1 via `DirBatchGuard`).
    pub(crate) pending_dir_batches: std::cell::Cell<usize>,
    /// Background-encoded image clipboard writes, drained by `poll_files`.
    pub(crate) clipboard_writes: image::ClipboardWrites,
    /// Active per-session debounced or running file searches, pruned once settled or forgotten.
    pub(crate) find_fetches: HashMap<String, data::FindFetch>,
    pub(crate) find_seq: u64,
    /// Active-session `(session_id, trimmed_query)` search deferred while route side effects settle.
    pub(crate) deferred_search: Option<(String, String)>,
    /// Shared image decoder cache, created lazily and cleared once zero live images remain.
    pub(crate) images: Option<std::sync::Arc<rune::ImageCache>>,
    /// Monotonic MRU counter assigned to `FileImage::last_used`.
    pub(crate) image_seq: u64,
    /// Monotonic MRU counter assigned to `SessionFiles::doc_last_used`.
    pub(crate) doc_seq: u64,
    /// Non-tab plugin `ui.codeView` images pinned while the side panel stays open, oldest first
    /// (at most 4; the oldest drops off the front in O(1)).
    pub(crate) mounted_image_pins: VecDeque<(String, String)>,
    /// Evicted images rendered by a live pane and queued for reload on the next `poll_files`.
    pub(crate) pending_mounted_images: std::cell::RefCell<Vec<(String, String)>>,
    /// Open patchless script file rows rendered unloaded and queued for read on the next `poll_files`.
    pub(crate) pending_script_reads: std::cell::RefCell<Vec<(String, String, path_index::DirKey)>>,
    /// Active-session open script fallback docs pinned against immediate self-eviction (at most 4;
    /// cleared on session switch so background script docs evict under hidden-tab budgets).
    pub(crate) mounted_script_pins: std::cell::RefCell<VecDeque<(String, String)>>,
    pub(crate) waker: Option<Waker>,
    /// The zoom a picture's stage acts on while no picture is open.
    pub spare_zoom: rune_kit::StageZoom,
    /// The open picture's stage, as last laid out.
    pub stage_size: std::rc::Rc<std::cell::Cell<[f32; 2]>>,
    /// Side-panel video currently expanded to full screen, if any.
    pub(crate) fullscreen_video: Option<video::FullscreenVideo>,
    /// Last observed OS/browser full-screen state of the host window (`Cx::is_full_screen`).
    pub(crate) window_full_screen: std::cell::Cell<bool>,
    /// True while an exit from temporary video-owned OS full screen is still animating out.
    pub(crate) restoring_window_fs: std::cell::Cell<bool>,
}

pub(crate) fn shrink_if_empty<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
    if map.is_empty() && map.capacity() > 8 {
        map.shrink_to_fit();
    }
}

impl Default for FilesPane {
    fn default() -> Self {
        Self {
            sessions: HashMap::new(),
            shared_dirs: HashMap::new(),
            replies: Default::default(),
            media: Default::default(),
            spoken_match: None,
            empty_doc: CodeDocState::default(),
            empty_session: SessionFiles::default(),
            filter: TextEdit::new(""),
            wrap: markdown::WrapPrefs::default(),
            read_width: markdown::ReadWidth::default(),
            reads: Default::default(),
            read_servers: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            auth_videos: Default::default(),
            downloads: Default::default(),
            watches: Default::default(),
            shown: None,
            shown_watched: None,
            shown_side_open: false,
            last_vis_stamp: std::cell::Cell::new(None),
            deferred_trims: std::cell::Cell::new(poll::TrimDeferred::None),
            shown_visible: Vec::new(),
            shown_session: None,
            shown_trees: Vec::new(),
            dir_results: std::sync::mpsc::channel(),
            pending_dir_batches: std::cell::Cell::new(0),
            clipboard_writes: Default::default(),
            find_fetches: HashMap::new(),
            find_seq: 0,
            deferred_search: None,
            images: None,
            image_seq: 0,
            doc_seq: 0,
            mounted_image_pins: VecDeque::new(),
            pending_mounted_images: Default::default(),
            pending_script_reads: Default::default(),
            mounted_script_pins: Default::default(),
            waker: None,
            spare_zoom: rune_kit::StageZoom::default(),
            stage_size: Default::default(),
            fullscreen_video: None,
            window_full_screen: std::cell::Cell::new(false),
            restoring_window_fs: std::cell::Cell::new(false),
        }
    }
}

impl FilesPane {
    /// Shared empty session, avoiding per-frame `SessionFiles::default()` construction.
    pub fn empty_session(&self) -> &SessionFiles {
        &self.empty_session
    }

    /// Returns `sid`'s session files, or the shared empty session when absent.
    pub fn session_or_empty(&self, sid: &str) -> &SessionFiles {
        self.sessions.get(sid).unwrap_or(&self.empty_session)
    }

    /// Returns the trimmed query deferred for `sid`, if any.
    pub fn deferred_search_query(&self, sid: &str) -> Option<&str> {
        self.deferred_search.as_ref().filter(|(s, _)| s == sid).map(|(_, q)| q.as_str())
    }
    /// Whether `(sid, query)` is queued in `deferred_search` awaiting route settle.
    pub fn has_deferred_search(&self, sid: &str, query: &str) -> bool { self.deferred_search_query(sid) == Some(query) }
    pub(crate) fn clear_deferred_search(&mut self, sid: &str) {
        if self.deferred_search_query(sid).is_some() { self.deferred_search = None; }
    }
    /// Clears `deferred_search` only when it still matches `(sid, expected_query)`.
    pub fn clear_deferred_search_if(&mut self, sid: &str, expected_query: &str) {
        if self.has_deferred_search(sid, expected_query) { self.deferred_search = None; }
    }

    pub fn reply_version(&self, sid: &str) -> u64 {
        self.replies.version(sid)
    }

    /// Moves when a reply's video or audio file is found, or found gone.
    pub fn reply_media_version(&self, sid: &str) -> u64 {
        self.media.version(sid)
    }

    pub fn docs_version(&self, sid: &str) -> u64 {
        self.sessions.get(sid).map_or(0, |ws| ws.docs_rev)
    }

    /// Whether any session still holds a loaded code or preview document in [`FilesPane`].
    pub fn has_open_docs(&self) -> bool {
        self.sessions.values().any(|ws| !ws.docs.is_empty())
    }

    /// Whether [`FilesPane`] last observed an actually visible Files or Code View surface
    /// (a concrete visible file tab, active file tab, or visible workspace file tree).
    pub fn has_shown_surface(&self) -> bool {
        !self.shown_visible.is_empty() || self.shown.is_some() || !self.shown_trees.is_empty()
    }

    /// Releases per-file buffers, pins, unused image decoder cache, and cached Markdown virtual
    /// plans immediately when a file side tab closes.
    pub fn close_file_tab(&mut self, sid: &str, path: &str) {
        self.reads.clear(sid, path);
        self.forget_video_auth(sid, path);
        self.mounted_image_pins.retain(|(s, p)| !(s == sid && p == path));
        self.mounted_script_pins.borrow_mut().retain(|(s, p)| !(s == sid && p == path));
        if let Some(ws) = self.sessions.get_mut(sid) {
            ws.close_file(path);
        }
        self.maybe_drop_image_cache();
        crate::markdown::evict_doc(sid, path);
        if !self.has_open_docs() && crate::markdown::has_trimmable_cache() {
            crate::markdown::rest_trim_cache();
        }
    }

    /// Queues an asynchronous read for an expanded patchless script file row on the next
    /// `poll_files` tick without mutating `Tracked` state during view construction.
    pub fn queue_script_read(&self, sid: &str, path: String, server_base: Option<&str>, directory: &str) {
        let origin = match server_base {
            Some(base) if !base.trim_end_matches('/').is_empty() => path_index::DirKey::live(base, directory),
            Some(_) => return,
            None => path_index::DirKey::fixture(directory),
        };
        let mut pending = self.pending_script_reads.borrow_mut();
        if pending.len() < 32 && !pending.iter().any(|(s, p, o)| s == sid && p == &path && o == &origin) {
            pending.push((sid.to_owned(), path, origin));
            if let Some(w) = &self.waker { w(); }
        }
    }

    /// Pins an active-session open script fallback doc (at most 4 MRU) against self-eviction.
    /// Skips non-evictable plugin-owned documents so they never consume a pin slot.
    pub fn pin_script_doc(&self, sid: &str, path: &str) {
        if !self.sessions.get(sid).is_some_and(|ws| ws.is_evictable_owner(path)) {
            return;
        }
        let mut pins = self.mounted_script_pins.borrow_mut();
        if let Some(pos) = pins.iter().position(|(s, p)| s == sid && p == path) {
            if pos + 1 != pins.len()
                && let Some(item) = pins.remove(pos)
            {
                pins.push_back(item);
            }
            return;
        }
        if pins.len() >= 4 {
            pins.pop_front();
        }
        pins.push_back((sid.to_owned(), path.to_owned()));
    }

    /// Releases an active script fallback pin (and any queued read) once no open script disclosure
    /// in `sid` still references `path`, so script-only docs become eligible for cache budgets and
    /// idle sweeps.
    pub fn unpin_script_doc(&self, sid: &str, path: &str) {
        let mut pins = self.mounted_script_pins.borrow_mut();
        if !pins.is_empty() {
            pins.retain(|(s, p)| !(s == sid && p == path));
        }
        drop(pins);
        let mut pending = self.pending_script_reads.borrow_mut();
        if !pending.is_empty() {
            pending.retain(|(s, p, _)| !(s == sid && p == path));
        }
    }

    /// Clears all script fallback pins (and queued reads) for `sid` when no script row is open.
    pub fn clear_script_pins(&self, sid: &str) {
        let mut pins = self.mounted_script_pins.borrow_mut();
        if !pins.is_empty() {
            pins.retain(|(s, _)| s != sid);
        }
        drop(pins);
        let mut pending = self.pending_script_reads.borrow_mut();
        if !pending.is_empty() {
            pending.retain(|(s, _, _)| s != sid);
        }
    }

    pub fn retain_reply_links(&self, keep: impl Fn(&str) -> bool) {
        view::retain_tree_state(&keep);
        self.media.retain(&keep);
        self.replies.retain(keep);
    }

    pub fn set_waker(&mut self, waker: Waker) {
        opencode_code_view::register_syntax_waker(waker.clone());
        self.reads.set_waker(waker.clone());
        self.find_fetches.values().for_each(|entry| entry.fetch.set_waker(waker.clone()));
        self.waker = Some(waker);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl FilesPane {
    pub fn video_loading(&self, sid: &str, path: &str) -> bool { self.auth_videos.is_loading(sid, path) }
    pub(crate) fn video_auth_failed(&self, sid: &str, path: &str) -> bool { self.auth_videos.has_failed(sid, path) }
    pub fn forget_video_auth(&mut self, sid: &str, path: &str) { self.auth_videos.clear(sid, path); }
    pub(crate) fn forget_video_auth_session(&mut self, sid: &str) { self.auth_videos.forget_session(sid); }
}

#[cfg(target_arch = "wasm32")]
#[allow(unused_variables)]
impl FilesPane {
    pub fn video_loading(&self, sid: &str, path: &str) -> bool { false }
    pub(crate) fn video_auth_failed(&self, sid: &str, path: &str) -> bool { false }
    pub fn forget_video_auth(&mut self, sid: &str, path: &str) {}
    pub(crate) fn forget_video_auth_session(&mut self, sid: &str) {}
}
