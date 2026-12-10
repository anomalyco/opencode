//! Files panel (`packages/gui-extensions/src/file/`): workspace tree, file loading,
//! live watching, Markdown / HTML / table / Mermaid / image / video previews, inline-code path
//! resolution, and [`CodeViewer`](opencode_code_view::CodeViewer) integration.

#![forbid(unsafe_code)]

mod cache_budget;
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
pub mod video;
pub mod view;
pub mod viewer;
pub mod watch;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use opencode_code_view::CodeDocState;
use rune::time::Instant;
use rune::{Latest, TextEdit, Waker};
use rune_kit::{FileNode, TreeModel};

use data::build_workspace_tree;

pub use code_paths::{
    CodePaths, PathCheck, check_code_paths, open_code_path, open_file_picker, reply_code_links,
};
pub use host::{
    FilesHost, FilesJob, FilesKeyMatch, FilesReply, MenuPick, OpenInCurrent, OpenInMenuOption,
    ResolvedCodeLink,
};
pub use links::{Link, ReplyFileClick, click_reply_link, link_directory, open_link, open_reply_link};
pub use markdown::{
    MdView, PreviewMode, PreviewModeEvent, READ_ICON, READ_W, WRAP_STORAGE_KEY, WRAP_STORAGE_NS,
    WrapPrefs, file_find_step, scroll_to_heading, set_file_wrap, sync_rendered_find,
    toggle_rendered,
};
pub use ops::{
    apply_reply, ensure_file_loaded, ensure_workspace_files, execute_job, filtered_files,
    filtered_sidebar_files, on_tree_shown, open_workspace_file, open_workspace_file_at,
    open_workspace_file_for_session, open_workspace_file_source, open_workspace_file_viewer,
    prepare_preview_reload, read_file, refresh_workspace_tree, relist_workspace_dir,
    request_file_search, request_sidebar_file_search, retry_workspace_files, start_read,
    submit_files_filter, toggle_workspace_dir,
};
pub use poll::{key_files, poll_files, poll_reply_links};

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
    pub recent: Vec<String>,
    pub highlighted_filter_path: Option<String>,
    /// The server's search for the filter's query.
    pub search: Search,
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
    /// Video files, each with its player and controls.
    pub videos: HashMap<String, video::FileVideo>,
    /// Loaded PDF metadata and bounded bytes for inline browser-pane PDF preview.
    pub pdfs: HashMap<String, pdf::FilePdf>,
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
    /// What the narrow window's Files view shows (`narrow`).
    pub narrow: narrow::NarrowFiles,
}

/// Maximum number of automatic exponential-backoff retries when an initial root listing fails
/// while the Files tree is visible; further retries wait for stream reconnect or panel reopen.
const ROOT_RETRY_MAX_AUTO: u8 = 3;

/// Base backoff for failed initial root listings (doubles per retry: 1 s, 2 s, 4 s).
const ROOT_RETRY_BASE: Duration = Duration::from_secs(1);

/// Minimum interval between automatic workspace tree refreshes.
pub(crate) const TREE_REFRESH_THROTTLE: Duration = Duration::from_millis(500);

/// Root workspace directory listing lifecycle (`packages/app/src/workspaces/files/tree-machine.ts`
/// `DirectoryState` for the root `""`: `idle` -> `loading` -> `ready`, or `idle` -> `ready` for
/// fixtures). A failed live listing moves to retryable `RetryWait` / `Failed` instead of pinning
/// `Ready` with an empty directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TreeLoad {
    /// Root listing has not been requested yet.
    #[default]
    Idle,
    /// Live root listing request is in flight.
    Loading { attempt: u8 },
    /// Initial live root listing failed; eligible for one automatic retry at `retry_at` while shown.
    RetryWait { attempt: u8, retry_at: Instant },
    /// Automatic retries exhausted; waits quietly for stream reconnect or explicit panel reopen.
    Failed,
    /// Initial workspace listing (or fixture) has landed.
    Ready,
}

/// Events driving [`TreeLoad`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeLoadEvent {
    /// Request a live listing of the workspace root.
    RequestLive(Instant),
    /// Retry immediately (stream connected/reconnected or tree explicitly shown again).
    RetryNow,
    /// Frame poll while the tree is visible, checking whether a retry backoff has elapsed.
    Poll(Instant),
    /// A root directory listing or fixture load succeeded.
    Loaded,
    /// The in-flight live root directory listing failed (server/network error).
    Failed(Instant),
    /// Reset a failed state back to idle (e.g. off-screen session when stream reconnects).
    ResetFailed,
    /// Release an in-flight `Loading` state whose reply was discarded as obsolete.
    CancelLoading,
    /// Reset any state back to idle (e.g. rebinding to another server or workspace directory).
    Reset,
}

/// Effects returned by [`TreeLoad::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeLoadEffect {
    None,
    /// Issue the root directory fetch against the live server.
    FetchRoot,
    /// Schedule a one-shot wake after the given delay while the tree is visible.
    WakeAfter(Duration),
}

impl TreeLoad {
    pub fn is_idle(self) -> bool { matches!(self, Self::Idle) }
    pub fn is_ready(self) -> bool { matches!(self, Self::Ready) }
    pub fn is_failed(self) -> bool { matches!(self, Self::Failed) }

    pub fn can_request_live(self, now: Instant) -> bool {
        match self {
            Self::Idle => true,
            Self::RetryWait { retry_at, .. } => now >= retry_at,
            Self::Loading { .. } | Self::Failed | Self::Ready => false,
        }
    }

    pub fn step(&mut self, event: TreeLoadEvent) -> TreeLoadEffect {
        match (*self, event) {
            (Self::Idle, TreeLoadEvent::RequestLive(_)) => { *self = Self::Loading { attempt: 0 }; TreeLoadEffect::FetchRoot }
            (Self::RetryWait { attempt, retry_at }, TreeLoadEvent::RequestLive(now)) if now >= retry_at => { *self = Self::Loading { attempt }; TreeLoadEffect::FetchRoot }
            (Self::Idle | Self::RetryWait { .. } | Self::Failed, TreeLoadEvent::RetryNow) => { *self = Self::Loading { attempt: 0 }; TreeLoadEffect::FetchRoot }
            (Self::RetryWait { retry_at, .. }, TreeLoadEvent::Poll(now)) if now < retry_at => TreeLoadEffect::WakeAfter(retry_at - now),
            (Self::RetryWait { attempt, .. }, TreeLoadEvent::Poll(_)) => { *self = Self::Loading { attempt }; TreeLoadEffect::FetchRoot }
            (Self::Loading { attempt }, TreeLoadEvent::Failed(now)) => {
                let next = attempt.saturating_add(1);
                if next <= ROOT_RETRY_MAX_AUTO {
                    let delay = ROOT_RETRY_BASE.saturating_mul(1u32 << u32::from(attempt).min(4));
                    *self = Self::RetryWait { attempt: next, retry_at: now + delay };
                    TreeLoadEffect::WakeAfter(delay)
                } else {
                    *self = Self::Failed;
                    TreeLoadEffect::None
                }
            }
            (Self::RetryWait { .. } | Self::Failed, TreeLoadEvent::ResetFailed)
            | (Self::Loading { .. }, TreeLoadEvent::CancelLoading)
            | (_, TreeLoadEvent::Reset) => { *self = Self::Idle; TreeLoadEffect::None }
            (_, TreeLoadEvent::Loaded) => { *self = Self::Ready; TreeLoadEffect::None }
            _ => TreeLoadEffect::None,
        }
    }
}

/// Throttled refresh lifecycle for an already-loaded workspace tree: leading-edge immediate
/// refresh when idle, trailing-edge coalescing within `TREE_REFRESH_THROTTLE`, and zero timers
/// while idle or off-screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TreeRefresh {
    /// Ready to refresh immediately on the next trigger.
    #[default]
    Idle,
    /// A refresh batch is currently in flight on a background worker.
    Running { started: Instant },
    /// A refresh batch is in flight and another change arrived; schedule one trailing refresh.
    RunningStale { started: Instant },
    /// Last refresh finished recently; throttle window ends at `until`.
    Cooldown { until: Instant },
    /// A change arrived during cooldown; run one refresh at `due`.
    Scheduled { due: Instant },
    /// Workspace changed while this session or tree was hidden; refresh when shown again.
    Stale,
}

/// Events driving [`TreeRefresh`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeRefreshEvent {
    /// Request a throttled refresh now (panel shown, watcher / tool event on visible tree).
    Request(Instant),
    /// Bypass cooldown and refresh immediately (stream reconnect, explicit refresh).
    Force(Instant),
    /// Record that workspace files may have changed while this tree is hidden.
    MarkStale,
    /// Background refresh batch completed.
    Finished(Instant),
    /// In-flight refresh batch was discarded as obsolete; fall back to `Stale`.
    Cancel,
    /// A sibling tab sharing this workspace directory just refreshed root and our expanded dirs.
    Synced(Instant),
    /// Frame poll check for a scheduled trailing refresh.
    Poll(Instant),
}

/// Effects returned by [`TreeRefresh::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeRefreshEffect {
    None,
    /// Spawn the background refresh batch for root + expanded directories.
    Run,
    /// Schedule a one-shot wake after the given delay.
    WakeAfter(Duration),
}

impl TreeRefresh {
    pub fn step(&mut self, event: TreeRefreshEvent) -> TreeRefreshEffect {
        match (*self, event) {
            (Self::Idle | Self::Stale, TreeRefreshEvent::Request(now)) => {
                *self = Self::Running { started: now };
                TreeRefreshEffect::Run
            }
            (Self::Cooldown { until }, TreeRefreshEvent::Request(now)) if now >= until => {
                *self = Self::Running { started: now };
                TreeRefreshEffect::Run
            }
            (Self::Cooldown { until }, TreeRefreshEvent::Request(now)) => {
                *self = Self::Scheduled { due: until };
                TreeRefreshEffect::WakeAfter(until - now)
            }
            (Self::Scheduled { due }, TreeRefreshEvent::Request(now)) if now >= due => {
                *self = Self::Running { started: now };
                TreeRefreshEffect::Run
            }
            (Self::Running { started }, TreeRefreshEvent::Request(_) | TreeRefreshEvent::Force(_) | TreeRefreshEvent::MarkStale) => {
                *self = Self::RunningStale { started };
                TreeRefreshEffect::None
            }
            (Self::Idle | Self::Cooldown { .. } | Self::Scheduled { .. } | Self::Stale, TreeRefreshEvent::Force(now)) => {
                *self = Self::Running { started: now };
                TreeRefreshEffect::Run
            }
            (Self::Idle | Self::Cooldown { .. } | Self::Scheduled { .. } | Self::Stale, TreeRefreshEvent::MarkStale) => {
                *self = Self::Stale;
                TreeRefreshEffect::None
            }
            (Self::Running { .. }, TreeRefreshEvent::Finished(now)) => {
                *self = Self::Cooldown { until: now + TREE_REFRESH_THROTTLE };
                TreeRefreshEffect::None
            }
            (Self::RunningStale { .. }, TreeRefreshEvent::Finished(now)) => {
                *self = Self::Scheduled { due: now + TREE_REFRESH_THROTTLE };
                TreeRefreshEffect::WakeAfter(TREE_REFRESH_THROTTLE)
            }
            (Self::Running { .. } | Self::RunningStale { .. }, TreeRefreshEvent::Cancel) => {
                *self = Self::Stale;
                TreeRefreshEffect::None
            }
            (Self::Stale | Self::Idle | Self::Cooldown { .. }, TreeRefreshEvent::Synced(now)) => {
                *self = Self::Cooldown { until: now + TREE_REFRESH_THROTTLE };
                TreeRefreshEffect::None
            }
            (Self::Scheduled { due }, TreeRefreshEvent::Poll(now)) if now < due => {
                TreeRefreshEffect::WakeAfter(due - now)
            }
            (Self::Scheduled { .. }, TreeRefreshEvent::Poll(now)) => {
                *self = Self::Running { started: now };
                TreeRefreshEffect::Run
            }
            (Self::Cooldown { until }, TreeRefreshEvent::Poll(now)) if now >= until => {
                *self = Self::Idle;
                TreeRefreshEffect::None
            }
            _ => TreeRefreshEffect::None,
        }
    }
}

/// The server's search for the files a filter names, as Desktop's
/// `gui-plugins/src/file/search-machine.ts` (`FileSearchState`): idle, searching a query (the
/// last results stay listed meanwhile, as its `previous`), or that query's results.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Search {
    #[default]
    Idle,
    Searching { query: String, previous: Vec<String> },
    Ready { query: String, files: Vec<String> },
}

impl Search {
    /// The query asked last, answered or not.
    pub fn asked(&self) -> Option<&str> {
        match self {
            Search::Idle => None,
            Search::Searching { query, .. } | Search::Ready { query, .. } => Some(query),
        }
    }

    /// The files found: the last answer, while the next query loads too.
    pub fn found(&self) -> &[String] {
        match self {
            Search::Idle => &[],
            Search::Searching { previous, .. } => previous,
            Search::Ready { files, .. } => files,
        }
    }

    /// Asks for query; false when it was asked already.
    pub(crate) fn ask(&mut self, query: &str) -> bool {
        if self.asked() == Some(query) {
            return false;
        }
        let previous = std::mem::take(self).found().to_vec();
        *self = Search::Searching { query: query.to_owned(), previous };
        true
    }

    /// The answer to query; an answer to an earlier query is stale. True when it landed.
    pub(crate) fn answered(&mut self, query: &str, files: Vec<String>) -> bool {
        if !matches!(self, Search::Searching { query: q, .. } if q == query) {
            return false;
        }
        *self = Search::Ready { query: query.to_owned(), files };
        true
    }
}

/// Where a link asked to land in the file it opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkOpen {
    pub lines: Option<(u32, u32)>,
    pub heading: Option<String>,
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
            recent: Vec::new(),
            highlighted_filter_path: None,
            search: Search::Idle,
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
            videos: HashMap::new(),
            pdfs: HashMap::new(),
            tree_load: TreeLoad::Idle,
            tree_refresh: TreeRefresh::Idle,
            tree_load_gen: 0,
            tree_refresh_gen: 0,
            tree_rev: 0,
            narrow: narrow::NarrowFiles::default(),
        }
    }
}

impl SessionFiles {
    /// A reread starts with no rendered document. Drop the projection at the same time as the
    /// source: two revisions with the same path, dimensions and query can have different hits.
    pub fn invalidate_document(&mut self, path: &str) -> bool {
        self.close_preview(path);
        if let Some(mut doc) = self.docs.remove(path) {
            doc.release_buffers_off_ui();
        }
        self.evicted_previews.remove(path);
        self.evicted_docs.remove(path);
        self.doc_last_used.remove(path);
        self.code_paths.remove(path);
        let had_pdf = self.pdfs.remove(path).is_some();
        if let Some(previous) = self.tables.remove(path) {
            self.table_find.forget(&previous);
            opencode_code_view::drop_off_ui(previous);
        }
        if let Some(previous) = self.html.remove(path) {
            self.html_find.forget(&previous);
            opencode_code_view::drop_off_ui(previous);
        }
        self.md.remove(path);
        had_pdf || pdf::is_pdf(path)
    }

    /// Only a loaded, shown table is a Find target. A table in the source view keeps CodeViewer's
    /// ordinary selection, scroll and match ranges.
    pub(crate) fn shown_table(&self, path: &str) -> Option<&std::sync::Arc<delimited::Table>> {
        if self.md.get(path).is_some_and(|v| v.mode.is_forced_source()) {
            return None;
        }
        self.tables.get(path).filter(|_| {
            self.docs
                .get(path)
                .is_some_and(|d| d.content().is_text())
        })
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
        self.close_preview(path);
        if let Some(t) = self.tables.remove(path) { opencode_code_view::drop_off_ui(t); }
        if let Some(h) = self.html.remove(path) { opencode_code_view::drop_off_ui(h); }
        self.remove_image(path);
        self.tab_opened.remove(path);
        self.videos.remove(path);
        self.pdfs.remove(path);
        self.code_paths.remove(path);
        self.pending_jump.remove(path);
        self.link_opens.remove(path);
        self.evicted_previews.remove(path);
        self.evicted_docs.remove(path);
        self.doc_last_used.remove(path);
        if let Some(mut doc) = self.docs.remove(path) {
            doc.release_buffers_off_ui();
        }
        shrink_if_empty(&mut self.docs);
        shrink_if_empty(&mut self.images);
        shrink_if_empty(&mut self.evicted_images);
        shrink_if_empty(&mut self.evicted_previews);
        shrink_if_empty(&mut self.doc_last_used);
        shrink_if_empty(&mut self.tables);
        shrink_if_empty(&mut self.html);
        shrink_if_empty(&mut self.videos);
        shrink_if_empty(&mut self.pdfs);
        shrink_if_empty(&mut self.code_paths);
        shrink_if_empty(&mut self.md);
        if self.evicted_docs.is_empty() && self.evicted_docs.capacity() > 8 {
            self.evicted_docs.shrink_to_fit();
        }
        if self.tab_opened.is_empty() && self.tab_opened.capacity() > 8 {
            self.tab_opened.shrink_to_fit();
        }
    }

    pub(crate) fn shown_diagram(&self, path: &str) -> Option<std::rc::Rc<mermaid::Diagram>> {
        if self.md.get(path).is_some_and(|v| v.mode.is_forced_source()) {
            return None;
        }
        self.diagram.current(self.docs.get(path)?)
    }

    pub(crate) fn shown_html(&self, path: &str) -> Option<&std::sync::Arc<html::Page>> {
        if !markdown::shows_rendered(self, path) {
            return None;
        }
        self.html.get(path)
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

    pub fn local_files(&self, q: &str, limit: usize) -> Vec<String> {
        self.dir_binding.query(q, limit)
    }

    /// The known files changed: their index builds again, off the UI thread.
    pub fn reindex(&mut self, waker: Option<&Waker>) {
        match &mut self.dir_binding {
            path_index::DirBinding::Unbound(paths) => {
                if let Some(w) = waker {
                    paths.set_waker(w.clone());
                }
                paths.changed_packed(std::sync::Arc::clone(&self.known_files));
            }
            path_index::DirBinding::Shared(dir) => {
                let mut shared = dir.borrow_mut();
                if !std::sync::Arc::ptr_eq(&shared.known_files, &self.known_files) {
                    shared.known_files = std::sync::Arc::clone(&self.known_files);
                }
                if let Some(w) = waker {
                    shared.paths.set_waker(w.clone());
                }
                let packed = std::sync::Arc::clone(&shared.known_files);
                shared.paths.changed_packed(packed);
            }
        }
    }

    pub fn rebuild_tree(&mut self) {
        let selected: Vec<String> = self.tree.selected().map(str::to_owned).collect();
        self.tree = build_workspace_tree(&self.known_files, &self.known_dirs, &self.expanded_dirs);
        let mut first = true;
        for id in selected {
            if self.tree.contains(&id) {
                if first {
                    self.tree.select(&id);
                    first = false;
                } else {
                    self.tree.set_selected(&id, true);
                }
            }
        }
        self.tree_rev = self.tree_rev.wrapping_add(1);
    }

    pub fn push_recent(&mut self, path: &str) {
        self.recent.retain(|p| p != path);
        self.recent.push(path.to_owned());
        if self.recent.len() > 30 {
            self.recent.remove(0);
        }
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
    pub results: Vec<(String, Option<DirEntries>)>,
}

pub struct FilesPane {
    pub(crate) replies: code_paths::Replies,
    /// Last count read for the active find bar; don't repeat it for every typed character.
    pub(crate) spoken_match: Option<(String, String, usize, usize)>,
    pub sessions: HashMap<String, SessionFiles>,
    /// Weak directory catalog table keyed by `(server, normalized_dir)`; drops automatically
    /// once the last open tab for that directory closes.
    pub(crate) shared_dirs: HashMap<path_index::DirKey, std::rc::Weak<std::cell::RefCell<path_index::SharedDir>>>,
    pub empty_doc: CodeDocState,
    pub filter: TextEdit,
    pub wrap: markdown::WrapPrefs,
    /// Each file's reads (`content`).
    pub reads: content::Reads,
    /// Authenticated remote video downloads (`Authorization` header -> `TempMediaFile`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) auth_videos: video::AuthVideoDownloads,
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
    /// Last observed set of concrete visible `file:` tabs across `Side`, `Split`, `Bottom`, narrow.
    pub(crate) shown_visible: Vec<(String, String)>,
    /// The session on screen last, so one that comes to show reads what changed meanwhile.
    pub(crate) shown_session: Option<String>,
    /// The session (and live `DirKey`, if any) whose workspace file tree was visible last, so
    /// reopening, switching back, server moves, or `/cd` trigger a reload or throttled refresh.
    pub(crate) shown_tree: Option<(String, Option<path_index::DirKey>)>,
    /// Completed directory listings and refresh batches from background workers.
    pub(crate) dir_results: (
        std::sync::mpsc::Sender<DirBatch>,
        std::sync::mpsc::Receiver<DirBatch>,
    ),
    pub(crate) find_fetch: Latest<(String, String, Vec<String>)>,
    /// Shared image decoder cache, created lazily and cleared once zero live images remain.
    pub(crate) images: Option<std::sync::Arc<rune::ImageCache>>,
    /// Monotonic MRU counter assigned to `FileImage::last_used`.
    pub(crate) image_seq: u64,
    /// Monotonic MRU counter assigned to `SessionFiles::doc_last_used`.
    pub(crate) doc_seq: u64,
    /// Non-tab plugin `ui.codeView` images pinned while the side panel stays open.
    pub(crate) mounted_image_pins: Vec<(String, String)>,
    /// Evicted images rendered by a live pane and queued for reload on the next `poll_files`.
    pub(crate) pending_mounted_images: std::cell::RefCell<Vec<(String, String)>>,
    pub(crate) waker: Option<Waker>,
    /// The zoom a picture's stage acts on while no picture is open.
    pub spare_zoom: rune_kit::StageZoom,
    /// The open picture's stage, as last laid out.
    pub stage_size: std::rc::Rc<std::cell::Cell<[f32; 2]>>,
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
            spoken_match: None,
            empty_doc: CodeDocState::default(),
            filter: TextEdit::new(""),
            wrap: markdown::WrapPrefs::default(),
            reads: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            auth_videos: Default::default(),
            watches: Default::default(),
            shown: None,
            shown_watched: None,
            shown_side_open: false,
            last_vis_stamp: std::cell::Cell::new(None),
            shown_visible: Vec::new(),
            shown_session: None,
            shown_tree: None,
            dir_results: std::sync::mpsc::channel(),
            find_fetch: Latest::default().debounce(Duration::from_millis(100)),
            images: None,
            image_seq: 0,
            doc_seq: 0,
            mounted_image_pins: Vec::new(),
            pending_mounted_images: Default::default(),
            waker: None,
            spare_zoom: rune_kit::StageZoom::default(),
            stage_size: Default::default(),
        }
    }
}

impl FilesPane {
    pub fn reply_version(&self, sid: &str) -> u64 {
        self.replies.version(sid)
    }

    pub fn retain_reply_links(&self, keep: impl Fn(&str) -> bool) {
        view::retain_tree_state(&keep);
        self.replies.retain(keep);
    }

    pub fn video_loading(&self, sid: &str, path: &str) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.auth_videos.is_loading(sid, path)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (sid, path);
            false
        }
    }

    pub(crate) fn video_auth_failed(&self, sid: &str, path: &str) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.auth_videos.has_failed(sid, path)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (sid, path);
            false
        }
    }

    pub fn forget_video_auth(&mut self, sid: &str, path: &str) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.auth_videos.clear(sid, path);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (sid, path);
        }
    }

    pub(crate) fn forget_video_auth_session(&mut self, sid: &str) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.auth_videos.forget_session(sid);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = sid;
        }
    }

    pub fn set_waker(&mut self, waker: Waker) {
        opencode_code_view::register_syntax_waker(waker.clone());
        self.reads.set_waker(waker.clone());
        self.find_fetch.set_waker(waker.clone());
        self.waker = Some(waker);
    }
}
