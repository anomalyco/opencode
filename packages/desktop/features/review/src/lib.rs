//! The changes engine behind Desktop's review plugin (`packages/gui-plugins/src/review/`), which
//! now runs as a plugin (`plugins/review`): each session's diffs for the current source (`git`,
//! `branch` or `turn`) read from the server, parsed off the UI thread into the diff view's state,
//! and the file the preview shows. Also provides untracked folder loading (`folders`), the narrow
//! Changes view (`mobile`), focus anchor matching (`focus`), and the file-panel chrome Review and
//! Files share (`chrome`).

#![forbid(unsafe_code)]

pub mod chrome;
mod engine;
mod focus;
mod folders;
pub mod mobile;
mod reclaim;
mod session;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use opencode_code_view::data::review::{ChangeList, FetchedDiffs, FetchedVcs, ReviewFetchScope, ReviewFileMeta};
use opencode_code_view::SharedFileDiffs;
use opencode_code_view::prepared::{drop_off_ui, into_send_files};
use opencode_code_view::{DiffDocState, ExpandMode};
use opencode_kit::client::Server;
use opencode_kit::async_task::AsyncLatest;
use opencode_kit::references::{ReferenceCatalog, ReferenceInfo};
use opencode_kit::wire_error::WireError;
use rune::time::Instant;
use rune::{Tx, Waker};
use rune_kit::diff::{DiffMode, FileDiff};
use serde_json::Value;

pub use engine::{
    apply_reply, ensure_session, ensure_session_summary, execute_job, flush_deferred_pane_widths,
    note_branch_updated, note_event, note_references_updated, open_for_session, poll, prefetch_vcs,
    refresh, refresh_on_open, rehydrate_if_reclaimed, request_file_text,
    request_missing_file_texts, seed_pane_width, set_diff_mode, set_expand_mode, set_mode,
    set_pane_width, set_session_mode, show, sync_narrow_wrap,
};
pub use focus::{Anchor, Located, focus_change, locate};
pub use folders::expand_folder;
pub use opencode_code_view::data::review as data;
pub use opencode_code_view::data::review::ChangeMode;
pub use reclaim::{ReviewSweepContext, ReviewSweepMode, SharedSlice};
pub use session::{DiffPayloads, DiffPayloadsEvent, Load, SessionReview};

/// The review panel's one tab (Desktop's `review:changes`).
pub const REVIEW_KEY: &str = "review:changes";

/// Minimum rendered review diff pane width (in logical points) required for side-by-side split
/// diffs. Below this width (e.g. iPad portrait `768–1024 pt` beside the timeline or narrow split
/// desktop panes), rendered diffs auto-switch to [`DiffMode::Unified`] without mutating the user's
/// saved [`ReviewPane::diff_mode`] preference.
pub const SPLIT_MIN_PANE_W: f32 = 680.0;

/// Hysteresis band (in logical points) above [`SPLIT_MIN_PANE_W`] required before leaving
/// [`DiffWidthMode::Compact`], preventing fractional DPI rounding (`680.0 <-> 679.75 pt`) from
/// oscillating across frames.
pub const SPLIT_HYSTERESIS_W: f32 = 2.0;

/// Explicit per-session responsive width band for a rendered wide Review diff pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffWidthMode {
    /// Unmeasured or at least [`SPLIT_MIN_PANE_W`]: honor the user's saved [`ReviewPane::diff_mode`].
    #[default]
    Wide,
    /// Strictly below [`SPLIT_MIN_PANE_W`]: render unified without mutating saved preference.
    Compact,
}

/// Events driving [`DiffWidthMode::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiffWidthEvent {
    /// The rendered review diff pane laid out at `width` logical points. While `flight_active` is
    /// `true` (sidebar spring flight or active horizontal divider drag), holds the current width
    /// band so mid-flight frames do not thrash `Split <-> Unified`.
    Measured { width: f32, flight_active: bool },
}

/// Effects returned by [`DiffWidthMode::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffWidthEffect {
    /// Pane width remained in the same band (or was held mid-flight / unmeasured / non-positive).
    Unchanged,
    /// Pane width crossed the responsive threshold: sync this session's diff to effective mode.
    Crossed,
}

impl DiffWidthMode {
    pub fn step(&mut self, event: DiffWidthEvent) -> DiffWidthEffect {
        let DiffWidthEvent::Measured { width, flight_active } = event;
        if flight_active || !width.is_finite() || width <= 0.0 {
            return DiffWidthEffect::Unchanged;
        }
        let next = match *self {
            Self::Wide if width < SPLIT_MIN_PANE_W => Self::Compact,
            Self::Compact if width >= SPLIT_MIN_PANE_W + SPLIT_HYSTERESIS_W => Self::Wide,
            state => state,
        };
        if next == *self {
            DiffWidthEffect::Unchanged
        } else {
            *self = next;
            DiffWidthEffect::Crossed
        }
    }

    /// Computes the effective render [`DiffMode`] for a saved user `preferred` mode.
    pub const fn effective(self, preferred: DiffMode) -> DiffMode {
        match self {
            Self::Wide => preferred,
            Self::Compact => DiffMode::Unified,
        }
    }
}

/// Trailing-edge 100 ms debounce on `filesystem.changed`, matching Desktop's
/// `debounce(..., 100)` (`packages/gui-plugins/src/review/model.ts:403-420`), so a burst of
/// agent writes runs one diff read once it settles. Opening the panel, switching source,
/// pressing Retry or ending a turn step asks at once (`Due`).
const FILESYSTEM_DEBOUNCE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Refresh {
    #[default]
    Idle,
    Due,
    Waiting(Instant),
}

pub enum RefreshEvent {
    Debounced(Instant),
    Immediate,
    Poll(Instant),
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshEffect {
    None,
    WakeNow,
    WakeAfter(Duration),
    Run,
}

impl Refresh {
    pub fn step(&mut self, event: RefreshEvent) -> RefreshEffect {
        match event {
            RefreshEvent::Clear => {
                *self = Self::Idle;
                RefreshEffect::None
            }
            RefreshEvent::Immediate => {
                *self = Self::Due;
                RefreshEffect::WakeNow
            }
            RefreshEvent::Debounced(now) => {
                let was_idle = matches!(self, Self::Idle);
                if !matches!(self, Self::Due) {
                    *self = Self::Waiting(now + FILESYSTEM_DEBOUNCE);
                }
                if was_idle { RefreshEffect::WakeNow } else { RefreshEffect::None }
            }
            RefreshEvent::Poll(now) => match *self {
                Self::Idle => RefreshEffect::None,
                Self::Due => {
                    *self = Self::Idle;
                    RefreshEffect::Run
                }
                Self::Waiting(due) if now < due => RefreshEffect::WakeAfter(due - now),
                Self::Waiting(_) => {
                    *self = Self::Idle;
                    RefreshEffect::Run
                }
            },
        }
    }
}

/// Canonical directory key for VCS and diff caches: normalizes separators and folds ASCII case on
/// Windows drive/UNC paths (`opencode_kit::path::windows`).
pub fn dir_key(dir: &str) -> String {
    let trimmed = opencode_kit::path::trim(dir);
    let mut out = trimmed.replace('\\', "/");
    if opencode_kit::path::windows(trimmed) {
        out.make_ascii_lowercase();
    }
    out
}

/// The reference roots a review asks, in order: the main root's directory first, then the
/// catalog's roots minus any nested inside an earlier one (Asa Q2), named by the kit display
/// chain reserved against the main root's display (Asa 3г: the main root never yields its name).
pub(crate) fn review_refs(
    catalog: &opencode_kit::references::ReferenceCatalog,
    directory: &str,
) -> Vec<(String, String)> {
    if directory.is_empty() {
        return Vec::new();
    }
    let reserved = opencode_kit::references::main_display(directory);
    let mut taken = vec![dir_key(directory)];
    let mut out = Vec::new();
    for (name, root) in opencode_kit::references::display_names(catalog.roots(), &reserved) {
        let key = dir_key(&root.path);
        let nested = taken.iter().any(|parent| {
            key == *parent || key.strip_prefix(parent.as_str()).is_some_and(|rest| rest.starts_with('/'))
        });
        if nested {
            continue;
        }
        taken.push(key);
        out.push((name, root.path.clone()));
    }
    out
}

/// The only inverse of the review path prefix: `@<root>/<rel>` → `(root, rel)`; `None` for a
/// bare path (Turn mode). The main root is recognised by [`opencode_kit::references::main_display`].
pub fn strip_main_prefix<'a>(path: &'a str, main: &str) -> Option<&'a str> {
    let (root, rel) = opencode_kit::references::parse_reference_path(path)?;
    (root == main).then_some(rel)
}

/// The internal review path for a bare workspace-relative path: `@<main>/rel` in Git/Branch
/// modes (`main` set), unchanged in Turn; a path already naming a root (`@root/…`) stays.
pub fn with_main_prefix(path: &str, main: Option<&str>) -> String {
    if path.starts_with('@') {
        return path.to_owned();
    }
    match main {
        Some(root) => opencode_kit::references::format_reference_path(root, path),
        None => path.to_owned(),
    }
}

/// Ordering of the review change tree's root folders: the main root pinned first (default) or
/// every root by name (main included).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RootSort {
    #[default]
    MainFirst,
    Name,
}

impl RootSort {
    pub fn parse(value: &str) -> Self {
        if value == "name" { Self::Name } else { Self::MainFirst }
    }
}

/// Sorts the tree's sibling folders: directories first, then by name, with the main root's node
/// pinned first in [`RootSort::MainFirst`] (the root folder id is `@<main>`).
pub(crate) fn sort_review_tree(
    tree: &mut rune_kit::TreeModel<rune_kit::FileNode<Arc<ReviewFileMeta>>>,
    main_root: Option<&str>,
    sort: RootSort,
) {
    let main_node = main_root.map(|root| format!("@{root}"));
    tree.sort_by(|a, b| {
        if sort == RootSort::MainFirst {
            let a_main = main_node.as_deref() == Some(a.path.as_str());
            let b_main = main_node.as_deref() == Some(b.path.as_str());
            if a_main != b_main {
                return if a_main { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
            }
        }
        b.dir.cmp(&a.dir).then_with(|| rune::text::compare_names(&a.name, &b.name))
    });
}

/// Sets session `sid`'s review root ordering (`"main-first"` | `"name"`) and re-sorts the shown
/// tree at once.
pub fn set_root_sort(host: &mut dyn ReviewHost, sid: &str, sort: &str) {
    let mode = RootSort::parse(sort);
    let Some(sr) = host.review_mut().sessions.get_mut(sid) else { return };
    if sr.root_sort == mode {
        return;
    }
    sr.root_sort = mode;
    let main = sr.main_root.clone();
    crate::sort_review_tree(&mut sr.tree, main.as_deref(), mode);
    sr.bump_tree_rev();
    sr.stamp += 1;
    host.on_review_changed(sid);
}

/// The reference roots' `(display, config alias)` pairs annotation keys resolve against
/// (Asa 4а: canonical keys use the stable config alias, not the mutable display name).
pub fn annotation_roots(
    catalog: &opencode_kit::references::ReferenceCatalog,
    directory: &str,
) -> Vec<(String, String)> {
    let reserved = opencode_kit::references::main_display(directory);
    opencode_kit::references::display_names(catalog.roots(), &reserved)
        .into_iter()
        .map(|(display, local)| (display, local.name.clone()))
        .collect()
}

/// The review's internal doc path for a canonical annotation key (the inverse of the Notes
/// mapper): a bare key becomes `@<main_root>/key` in Git/Branch modes; `@configAlias/rel`
/// becomes `@display/rel`; anything unknown stays as it is.
pub fn annotation_doc_path(
    catalog: &opencode_kit::references::ReferenceCatalog,
    directory: &str,
    main_root: Option<&str>,
    key: &str,
) -> String {
    let Some((root, rel)) = opencode_kit::references::parse_reference_path(key) else {
        return match main_root {
            Some(main) => opencode_kit::references::format_reference_path(main, key),
            None => key.to_owned(),
        };
    };
    annotation_roots(catalog, directory)
        .into_iter()
        .find(|(_, alias)| alias == root)
        .map(|(display, _)| opencode_kit::references::format_reference_path(&display, rel))
        .unwrap_or_else(|| key.to_owned())
}

/// Resolves an internal review path to the `(directory, server-relative path)` a host server
/// read needs: `@main/rel` → the session directory + `rel`; `@ref/rel` → the reference root's
/// path + `rel`; a bare path (Turn mode) → the session directory + the path. `None` when the
/// path names a root the catalog does not know.
pub(crate) fn review_read_target(
    catalog: &opencode_kit::references::ReferenceCatalog,
    directory: &str,
    path: &str,
) -> Option<(String, String)> {
    let Some((root, rel)) = opencode_kit::references::parse_reference_path(path) else {
        return Some((directory.to_owned(), path.to_owned()));
    };
    if root == opencode_kit::references::main_display(directory) {
        return Some((directory.to_owned(), rel.to_owned()));
    }
    review_refs(catalog, directory)
        .into_iter()
        .find(|(name, _)| name == root)
        .map(|(_, root_path)| (root_path, rel.to_owned()))
}

/// Cached `/api/vcs` metadata for one `(server_base, dir_key)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedVcs {
    pub branch_current: Option<String>,
    pub branch_default: Option<String>,
    pub lacks_provider: bool,
}

/// A landed reference-catalog fetch, keyed by the `(server_base, dir_key)` it was asked for;
/// a panel that rebound to another key drops the stale answer instead of applying it.
pub(crate) struct RefsAnswer {
    pub(crate) key: (String, String),
    pub(crate) result: Result<Vec<ReferenceInfo>, WireError>,
}

/// Per-reference load state for one session's review (Asa Q2: substates live inside
/// [`SessionReview`]; a failed reference never blocks the main root's changes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefState {
    Ready { count: usize },
    NoVcs,
    Failed { why: String },
}

/// A landed diff fetch: the main root's answer plus the reference roots' outcomes, keyed by
/// reference alias in the order they were asked for.
pub struct DiffFetch {
    pub(crate) fetched: FetchedDiffs,
    pub(crate) refs: Vec<(String, RefState)>,
    /// The main root's `@<root>/` display prefix the fetch applied (`None` in Turn mode, where
    /// paths stay bare); the inverse strip boundaries read it from [`SessionReview::main_root`].
    pub(crate) main_root: Option<String>,
}

/// Cache key mirroring Desktop's query key (`packages/gui-plugins/src/review/model.ts:327-330`):
/// Git/Branch diffs are shared per `(server_base, directory, mode)`; Turn diffs are per session.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ReviewCacheKey {
    Vcs { server_base: String, directory: String, mode: ChangeMode },
    Turn { server_base: String, session_id: String },
}

impl ReviewCacheKey {
    pub fn for_target(server_base: &str, directory: &str, session_id: &str, mode: ChangeMode) -> Self {
        match mode {
            ChangeMode::Turn => Self::Turn { server_base: server_base.to_owned(), session_id: session_id.to_owned() },
            ChangeMode::Git | ChangeMode::Branch => Self::Vcs { server_base: server_base.to_owned(), directory: dir_key(directory), mode },
        }
    }

    pub(crate) fn is_prunable(&self, keep_sessions: &HashSet<&str>, keep_dirs: &HashSet<String>) -> bool {
        match self {
            Self::Turn { session_id, .. } => !keep_sessions.contains(session_id.as_str()),
            Self::Vcs { directory, .. } => !keep_dirs.contains(directory),
        }
    }
}

pub(crate) struct AppliedPrepared {
    pub(crate) changed: bool,
    pub(crate) within_budget: bool,
    pub(crate) reopen: Vec<String>,
    pub(crate) cache: Option<CachedReview>,
    pub(crate) focus: Option<(String, Option<Anchor>)>,
}

/// Last landed diff snapshot for one [`ReviewCacheKey`], used to paint reopen, same-directory
/// session switches, and mode switches immediately while refreshing in the background.
#[derive(Clone)]
pub struct CachedReview {
    pub files: SharedFileDiffs,
    pub meta: SharedSlice<Arc<ReviewFileMeta>>,
    pub listed: SharedSlice<String>,
    pub folders: Vec<String>,
    pub count: usize,
    pub bytes: usize,
    pub no_git: bool,
    pub branch_current: Option<String>,
    pub branch_default: Option<String>,
    pub seq: u64,
}

impl CachedReview {
    pub(crate) fn into_send(self) -> impl Send + 'static {
        (into_send_files(self.files), self.meta, self.listed, self.folders, self.branch_current, self.branch_default)
    }
    pub(crate) fn drop_heavy_off_ui(self) { drop_off_ui(self.into_send()); }
}

pub(crate) const REVIEW_CACHE_CAP: usize = 4;
/// Total changed lines / hunk bytes pinned across `ReviewPane.cache` snapshots (shared via `Rc`
/// with live same-directory `SessionReview`s; still capped so closed tabs do not retain unbounded diffs).
pub(crate) const REVIEW_CACHE_MAX_LINES: usize = 20_000;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const REVIEW_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub(crate) const REVIEW_CACHE_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Maximum cached `/api/vcs` records kept hot while active across worktrees and servers.
pub(crate) const VCS_CACHE_CAP: usize = 64;
/// Resident `SessionReview` entries kept hot; older inactive sessions drop off the UI thread.
pub(crate) const REVIEW_SESSIONS_CAP: usize = 4;
/// Total retained bytes allowed across inactive background `SessionReview` entries (`16 MiB` native / `2 MiB` wasm32).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const REVIEW_SESSIONS_MAX_INACTIVE_BYTES: usize = 16 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub(crate) const REVIEW_SESSIONS_MAX_INACTIVE_BYTES: usize = 2 * 1024 * 1024;

pub(crate) fn meta_lines(meta: &[Arc<ReviewFileMeta>]) -> usize {
    meta.iter().fold(0usize, |acc, m| acc.saturating_add(m.additions as usize).saturating_add(m.deletions as usize))
}

pub(crate) fn diff_bytes(files: &[FileDiff]) -> usize { opencode_code_view::diff::state::files_bytes(files) }

pub(crate) struct FetchedFileText {
    pub session_id: String,
    pub server_base: String,
    pub dir_key: String,
    pub path: String,
    pub content: Option<String>,
}

pub struct ReviewPane {
    pub sessions: HashMap<String, SessionReview>,
    pub empty_diffs: DiffDocState,
    pub diff_mode: DiffMode,
    pub expand_mode: ExpandMode,
    pub refresh: Refresh,
    pub revision: u64,
    pub(crate) diff_fetch: AsyncLatest<DiffFetch>,
    pub(crate) vcs_fetch: AsyncLatest<(String, String, Option<FetchedVcs>)>,
    pub(crate) file_fetch: AsyncLatest<FetchedFileText>,
    pub(crate) file_fetch_session: Option<String>,
    /// The reference roots of the panel's `(server_base, dir_key)` (Asa Q3: the shared kit
    /// catalog; state, roots and revision live there, the fetch below feeds it).
    pub refs: ReferenceCatalog,
    /// The `(server_base, dir_key)` the catalog was fetched for; another key restarts it.
    pub(crate) refs_key: Option<(String, String)>,
    pub(crate) refs_asked: Option<(String, String)>,
    pub(crate) refs_fetch: AsyncLatest<RefsAnswer>,
    pub(crate) asked: Option<(String, ChangeMode, u64, ReviewFetchScope)>,
    /// Desktop's `waiting` (`packages/gui-plugins/src/review/machine.ts:22-28, 50, 92`): sessions
    /// whose changes were wanted before the server listed them, so their folder isn't known.
    /// Nothing is asked for them, since the server would answer for its own folder; they show
    /// as loading, and [`poll`] asks once the folder is known.
    pub(crate) waiting: HashSet<String>,
    pub(crate) vcs_asked: Option<(String, String)>,
    pub(crate) vcs_cache: HashMap<(String, String), CachedVcs>,
    pub(crate) cache: HashMap<ReviewCacheKey, CachedReview>,
    pub(crate) cache_seq: u64,
    pub(crate) session_seq: u64,
    /// Last armed debounce wake `(due_instant, due_clock)` so repeated polls do not re-push the
    /// same `tx.wake_after` deadline (kept in a `Cell` to avoid dirtying the `Slot`).
    pub(crate) wake_due: std::cell::Cell<Option<(Instant, f64)>>,
}

impl Default for ReviewPane {
    fn default() -> Self {
        Self {
            sessions: HashMap::new(), empty_diffs: DiffDocState::default(),
            // Desktop's `review.diffStyle` starts split; `FILESYSTEM_DEBOUNCE` runs in `Refresh`.
            diff_mode: DiffMode::Split, expand_mode: ExpandMode::Collapse, refresh: Refresh::Idle, revision: 1,
            diff_fetch: AsyncLatest::default(), vcs_fetch: AsyncLatest::default(), file_fetch: AsyncLatest::default(),
            file_fetch_session: None, refs: ReferenceCatalog::default(), refs_key: None,
            refs_asked: None, refs_fetch: AsyncLatest::default(), asked: None,
            waiting: HashSet::new(), vcs_asked: None,
            vcs_cache: HashMap::new(), cache: HashMap::new(), cache_seq: 0, session_seq: 0,
            wake_due: std::cell::Cell::new(None),
        }
    }
}

impl ReviewPane {
    /// Returns session `sid`'s review when it belongs to `live_base` (or fixture/offline state
    /// when `live_base` is `None`).
    pub fn session_for(&self, sid: &str, live_base: Option<&str>) -> Option<&SessionReview> {
        let base = live_base.unwrap_or("");
        self.sessions.get(sid).filter(|sr| sr.server_base == base)
    }

    /// Mutable counterpart to [`Self::session_for`].
    pub fn session_for_mut(&mut self, sid: &str, live_base: Option<&str>) -> Option<&mut SessionReview> {
        let base = live_base.unwrap_or("");
        self.sessions.get_mut(sid).filter(|sr| sr.server_base == base)
    }

    /// Mutable diff document for `sid` on `live_base`, falling back to [`Self::empty_diffs`].
    pub fn diffs_for_mut(&mut self, sid: &str, live_base: Option<&str>) -> &mut DiffDocState {
        let base = live_base.unwrap_or("");
        match self.sessions.get_mut(sid).filter(|sr| sr.server_base == base) {
            Some(sr) => &mut sr.diffs,
            None => &mut self.empty_diffs,
        }
    }

    /// Whether any session on `live_base` has a deferred pane width waiting to flush.
    pub fn has_deferred_pane_width(&self, live_base: Option<&str>) -> bool {
        let base = live_base.unwrap_or("");
        self.sessions.values().any(|sr| sr.server_base == base && sr.deferred_pane_width.get().is_some())
    }

    /// Clears deferred pane widths for every session on `live_base`.
    pub fn clear_deferred_pane_widths(&self, live_base: Option<&str>) {
        let base = live_base.unwrap_or("");
        for sr in self.sessions.values().filter(|sr| sr.server_base == base) {
            sr.deferred_pane_width.set(None);
        }
    }

    /// Effective diff layout style applied to session `sid`'s rendered review diff: forces
    /// [`DiffMode::Unified`] while that session's [`SessionReview::diff_width`] is
    /// [`DiffWidthMode::Compact`] (`< 680 pt`) without mutating the user's saved
    /// [`Self::diff_mode`] preference.
    pub fn effective_diff_mode(&self, sid: &str) -> DiffMode {
        self.sessions
            .get(sid)
            .map_or(DiffWidthMode::Wide, |sr| sr.diff_width)
            .effective(self.diff_mode)
    }

    pub(crate) fn asked_covers(&self, sid: &str, mode: ChangeMode, rev: u64, scope: ReviewFetchScope) -> bool {
        self.asked.as_ref().is_some_and(|(id, m, r, s)| {
            id == sid && *m == mode && *r == rev && (*s == ReviewFetchScope::Full || *s == scope)
        })
    }

    /// Whether the data, the pending live request, or the wait for the session's folder already
    /// covers `sid` on `server_base` at `scope` (`SummaryOnly` or `Full`).
    pub fn has_read_scope(&self, sid: &str, server_base: &str, mode: ChangeMode, scope: ReviewFetchScope) -> bool {
        self.sessions.get(sid).is_some_and(|sr| {
            sr.server_base == server_base
                && (sr.satisfies_read(mode, self.revision, scope)
                    || (sr.mode == mode && self.waiting.contains(sid))
                    || self.asked_covers(sid, mode, self.revision, scope))
        })
    }

    /// Whether any session needs full diff hydration (reclaimed/summary-only) or a stale-revision
    /// refresh (invalidated while hidden) once a Review diff surface becomes visible.
    pub fn needs_rehydrate_check(&self) -> bool {
        let full_in_flight = self.diff_fetch.is_pending()
            && self.asked.as_ref().is_some_and(|(_, _, _, scope)| *scope == ReviewFetchScope::Full);
        if full_in_flight {
            return false;
        }
        let idle_refresh = matches!(self.refresh, Refresh::Idle);
        let rev = self.revision;
        self.sessions.values().any(|sr| {
            sr.needs_full_hydration()
                || (idle_refresh && !sr.satisfies_read(sr.mode, rev, ReviewFetchScope::Full))
        })
    }

    /// Session `sid`'s changes were wanted before the server listed it: what was said about it
    /// then (its source) was a default, and the engine reads its saved one once it's listed
    /// ([`ensure_session`]).
    pub fn wait_for_listing(&mut self, sid: &str) { self.waiting.insert(sid.to_owned()); }
    /// Whether session `sid` waits for the server to list it (Desktop's `waiting`).
    pub fn waits(&self, sid: &str) -> bool { self.waiting.contains(sid) }

    pub fn set_waker(&mut self, waker: Waker) {
        self.diff_fetch.set_waker(waker.clone());
        self.vcs_fetch.set_waker(waker.clone());
        self.file_fetch.set_waker(waker);
    }

    pub(crate) fn touch_cache(&mut self, key: &ReviewCacheKey) {
        if let Some(entry) = self.cache.get_mut(key) { self.cache_seq += 1; entry.seq = self.cache_seq; }
    }

    /// Clears `self.asked` and discards any pending or untaken `diff_fetch` (dropping a settled
    /// prepared payload off the UI thread) so an orphaned answer cannot land later.
    pub(crate) fn clear_asked(&mut self) {
        self.asked = None;
        if self.diff_fetch.is_busy() {
            if let Some(fetched) = self.diff_fetch.take() {
                if let Ok(prepared) = fetched.fetched.changes {
                    drop_off_ui(prepared);
                }
            } else {
                self.diff_fetch.cancel();
            }
        }
    }

    /// Calls [`Self::clear_asked`] when `self.asked` targets session `id`.
    pub(crate) fn clear_asked_for(&mut self, id: &str) {
        if self.asked.as_ref().is_some_and(|(sid, ..)| sid == id) {
            self.clear_asked();
        }
    }

    /// Clears `self.file_fetch_session` and drains or cancels `self.file_fetch` when it targets `id`.
    pub(crate) fn clear_file_fetch_for(&mut self, id: &str) {
        if self.file_fetch_session.as_deref() != Some(id) {
            return;
        }
        self.file_fetch_session = None;
        if self.file_fetch.is_busy() && self.file_fetch.take().is_none() {
            self.file_fetch.cancel();
        }
    }

    /// Removes session `id` and drops its heavy diff buffers off the UI thread.
    pub fn remove_session(&mut self, id: &str) {
        self.waiting.remove(id);
        self.clear_asked_for(id);
        self.clear_file_fetch_for(id);
        if let Some(evicted) = self.sessions.remove(id) { evicted.drop_heavy_off_ui(); }
    }
}

/// Off-thread server work scheduled through [`ReviewHost::spawn_job`].
#[derive(Clone, Debug)]
pub enum ReviewJob {
    /// Lists an untracked folder's entries from `/api/vcs/diff?...&untracked=folders`.
    ReadFolder { session_id: String, server_base: String, path: String, mode: ChangeMode, generation: u64, url: String },
}

/// Result of a [`ReviewJob`], applied back on the UI thread via [`apply_reply`].
pub enum ReviewReply {
    FolderLoaded { session_id: String, server_base: String, path: String, mode: ChangeMode, generation: u64, result: Result<ChangeList, String> },
}

impl std::fmt::Debug for ReviewReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FolderLoaded { session_id, server_base, path, mode, generation, result } => f
                .debug_struct("FolderLoaded")
                .field("session_id", session_id)
                .field("server_base", server_base)
                .field("path", path)
                .field("mode", mode)
                .field("generation", generation)
                .field(
                    "result",
                    &result.as_ref().map(|rows| (rows.files.len(), rows.folders.len(), rows.count, rows.more)),
                )
                .finish(),
        }
    }
}

/// Object-safe host boundary for the Review changes engine, untracked folder loader,
/// and narrow Changes view.
pub trait ReviewHost: opencode_kernel::AppEnv {
    fn review(&self) -> &ReviewPane;
    fn review_untracked(&self) -> &ReviewPane { self.review() }
    fn review_mut(&mut self) -> &mut ReviewPane;
    /// Whether the currently routed session targets the currently checked-out server.
    fn route_matches_server(&self) -> bool { true }

    fn session_directory(&self, sid: &str) -> Option<&str>;
    fn session_project_root(&self, sid: &str) -> Option<String> { self.session_directory(sid).map(str::to_owned) }
    fn live_server(&self) -> Option<&Server>;
    fn fixture_root(&self) -> Option<&Value> { None }
    /// The source session `sid` last chose, where the host keeps one (Desktop's stored review state).
    fn saved_mode(&self, _sid: &str) -> Option<ChangeMode> { None }
    fn review_shown(&self) -> bool;
    /// Whether a Review diff surface (`review:changes`, narrow Changes, or a visible `ui.diffView`)
    /// is shown and needs full diff hunks rather than summary-only metadata.
    fn review_surface_visible(&self) -> bool { self.review_shown() }
    fn should_refresh_on_poll(&self) -> bool { self.review_shown() }
    fn wrap_lines(&self) -> bool { true }
    fn server_label(&self) -> String { String::new() }
    fn format_wire_error(&self, what: &str, error: &WireError) -> String {
        let server = self.server_label();
        if server.is_empty() { format!("{what}: {}", error.kind) } else { format!("{what} ({server}): {}", error.kind) }
    }
    fn show_review_tab(&mut self, _sid: &str, _focus_panel: bool, _tx: &mut Tx) {}
    fn open_file_in_files_panel(&mut self, _sid: &str, _path: &str, _tx: &mut Tx) {}
    fn spawn_job(&mut self, _job: ReviewJob) {}
    /// Weak token alive while the checked-out server's job queue exists.
    fn server_jobs_token(&self) -> Option<std::sync::Weak<()>> { None }
    fn trace_review_asked(&self, _sid: &str, _revision: u64) {}
    fn trace_review_landed(&self, _sid: &str, _revision: u64, _swap: Instant, _files: usize) {}
    fn on_review_changed(&mut self, _sid: &str) {}
}
