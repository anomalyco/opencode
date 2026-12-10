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

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use opencode_code_view::data::review::{
    FetchedDiffs, FetchedVcs, PreparedDiffPayloads, PreparedFullPayloads, PreparedReview,
    ReviewFetchScope, ReviewFileMeta, build_change_tree, collapsed_folders,
};
use opencode_code_view::SharedFileDiffs;
use opencode_code_view::prepared::{drop_off_ui, into_send_files};
use opencode_code_view::{DiffDocState, ExpandMode};
use opencode_kit::client::Server;
use opencode_kit::wire_error::WireError;
use rune::time::Instant;
use rune::{Latest, Tx, Waker};
use rune_kit::diff::{DiffMode, FileDiff};
use rune_kit::{FileNode, TreeModel};
use serde_json::Value;

pub use engine::{
    apply_reply, ensure_session, ensure_session_summary, execute_job, note_branch_updated, note_event,
    open_for_session, poll, prefetch_vcs, refresh, refresh_on_open, rehydrate_if_reclaimed,
    request_file_text, request_missing_file_texts, set_diff_mode, set_expand_mode, set_mode,
    set_session_mode, show, sync_narrow_wrap,
};
pub use focus::{Anchor, Located, focus_change, locate};
pub use folders::expand_folder;
pub use opencode_code_view::data::review as data;
pub use opencode_code_view::data::review::ChangeMode;
pub use reclaim::{ReviewSweepContext, ReviewSweepMode, SharedSlice};

/// The review panel's one tab (Desktop's `review:changes`).
pub const REVIEW_KEY: &str = "review:changes";

/// Where a session's changes stand, as Desktop's `gui-plugins/src/review/machine.ts`
/// (`ReviewDiffState`) shows them (`ReviewDiffView`): loading, or landed for a mode and file
/// revision, where a project without a repository has none to show (`no-vcs`). A newer revision
/// reads again while the landed changes stay shown (`refreshing`).
#[derive(Debug)]
pub enum Load {
    /// The mode's changes haven't landed; `focus` is a change to scroll to once they do.
    Loading { focus: Option<(String, Option<Anchor>)> },
    Ready { mode: ChangeMode, revision: u64 },
    NoVcs { mode: ChangeMode, revision: u64 },
    /// Beyond Desktop, which shows "No file changes yet" when the read fails: the read failed,
    /// `why` in the host's words; the changes it showed before stay.
    Failed { mode: ChangeMode, revision: u64, why: String, offline: bool },
}

impl Load {
    /// The changes landed: what's listed is what there is.
    pub fn ready(&self) -> bool { matches!(self, Load::Ready { .. } | Load::NoVcs { .. }) }
    /// Why the last read failed, when it did.
    pub fn failed(&self) -> Option<&str> { match self { Load::Failed { why, .. } => Some(why), _ => None } }
    /// The last read failed for want of the server.
    pub fn offline(&self) -> bool { matches!(self, Load::Failed { offline: true, .. }) }
    pub fn no_git(&self) -> bool { matches!(self, Load::NoVcs { .. }) }

    /// The mode and revision whose changes landed.
    pub fn loaded_revision(&self) -> Option<(ChangeMode, u64)> {
        match *self {
            Load::Loading { .. } => None,
            Load::Ready { mode, revision } | Load::NoVcs { mode, revision } | Load::Failed { mode, revision, .. } => Some((mode, revision)),
        }
    }

    /// Changes of `mode` at `revision` landed; returns the change waiting to be shown.
    pub(crate) fn landed(&mut self, mode: ChangeMode, revision: u64, no_git: bool) -> Option<(String, Option<Anchor>)> {
        let next = if no_git { Load::NoVcs { mode, revision } } else { Load::Ready { mode, revision } };
        match std::mem::replace(self, next) {
            Load::Loading { focus } => focus,
            Load::Ready { .. } | Load::NoVcs { .. } | Load::Failed { .. } => None,
        }
    }

    /// The read of `mode` at `revision` failed; a change waiting to be shown waits for the next.
    pub(crate) fn failed_with(&mut self, mode: ChangeMode, revision: u64, why: String, offline: bool) {
        *self = Load::Failed { mode, revision, why, offline };
    }
    /// Another mode: its changes load from scratch.
    pub(crate) fn restart(&mut self) { *self = Load::Loading { focus: None }; }
}

/// Explicit hydration phase of diff payloads on [`SessionReview`], paired with [`Load::Ready`] so
/// callers never infer payload residency from `diffs.files().is_empty()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffPayloads {
    #[default]
    Empty,
    SummaryOnly,
    Full,
}

/// Transition events for [`DiffPayloads`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffPayloadsEvent {
    LandSummary,
    LandFull,
    ReleaseHeavy,
    Clear,
}

impl DiffPayloads {
    #[inline]
    pub fn is_full(self) -> bool { matches!(self, Self::Full) }
    #[inline]
    pub fn is_summary_only(self) -> bool { matches!(self, Self::SummaryOnly) }
    pub fn step(&mut self, event: DiffPayloadsEvent) {
        *self = match (*self, event) {
            (_, DiffPayloadsEvent::Clear) => Self::Empty,
            (_, DiffPayloadsEvent::LandSummary) => Self::SummaryOnly,
            (_, DiffPayloadsEvent::LandFull) => Self::Full,
            (Self::Full, DiffPayloadsEvent::ReleaseHeavy) => Self::SummaryOnly,
            (state, DiffPayloadsEvent::ReleaseHeavy) => state,
        };
    }
}

pub struct SessionReview {
    pub mode: ChangeMode,
    pub payloads: DiffPayloads,
    pub diffs: DiffDocState,
    pub meta: SharedSlice<Arc<ReviewFileMeta>>,
    pub root_count: usize,
    pub(crate) generation: u64,
    pub(crate) folders: HashMap<String, folders::Listing>,
    /// The changed files as the server listed them, newest change first.
    pub listed: SharedSlice<String>,
    pub tree: TreeModel<FileNode<Arc<ReviewFileMeta>>>,
    /// The file the preview shows: the one picked, else the server's first.
    pub active_path: Option<String>,
    /// The file highlighted by arrow keys inside the Review sidebar filter list (`review/panel.tsx:410-422`).
    pub highlighted_filter_path: Option<String>,
    pub load: Load,
    /// Pending jump target when `open_for_session` requested a file not yet in a hydrated cache
    /// while a background refresh is in flight.
    pub(crate) pending_focus: Option<(String, Option<Anchor>)>,
    pub branch_current: Option<String>,
    pub branch_default: Option<String>,
    /// The narrow window's Changes view: its open files (`mobile`).
    pub narrow: mobile::NarrowReview,
    /// Moves with every change a reader can see: the plugin's renders read it.
    pub stamp: u64,
    pub(crate) last_used: u64,
}

impl Default for SessionReview {
    fn default() -> Self {
        Self {
            mode: ChangeMode::Git, payloads: DiffPayloads::Empty, diffs: DiffDocState::default(),
            meta: SharedSlice::default(), root_count: 0, generation: 0, folders: HashMap::new(),
            listed: SharedSlice::default(), tree: TreeModel::new().key("review-tree"),
            active_path: None, highlighted_filter_path: None, load: Load::Loading { focus: None },
            pending_focus: None, branch_current: None, branch_default: None,
            narrow: mobile::NarrowReview::default(), stamp: 0, last_used: 0,
        }
    }
}

fn drop_review_parts_off_ui(
    diffs: DiffDocState,
    meta: SharedSlice<Arc<ReviewFileMeta>>,
    listed: SharedSlice<String>,
    tree: TreeModel<FileNode<Arc<ReviewFileMeta>>>,
    folders: HashMap<String, folders::Listing>,
    narrow: mobile::NarrowReview,
) {
    if !diffs.files().is_empty() || diffs.full_text_bytes() > 0 || !meta.is_empty() {
        drop_off_ui((diffs.into_send_drop(), meta, listed, tree, folders, narrow.into_send_drop()));
    }
}

impl SessionReview {
    pub fn totals(&self) -> (u32, u32) {
        self.meta.iter().fold((0, 0), |(a, d), m| (a + m.additions, d + m.deletions))
    }

    /// Shows `path` in the preview, alone (Desktop's `SessionReviewFilePreviewV2`), and selects it
    /// in the tree.
    pub fn show(&mut self, path: &str) {
        if self.active_path.as_deref() != Some(path) || self.diffs.only().is_none() {
            self.active_path = Some(path.to_owned());
            self.diffs.show_only(self.diffs.file_index(path));
            self.tree.select(path);
            self.stamp += 1;
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        diff_bytes(self.diffs.files()).saturating_add(self.diffs.full_text_bytes()).saturating_add(self.narrow.retained_bytes())
    }

    pub(crate) fn has_full_texts(&self) -> bool { self.diffs.full_text_bytes() > 0 || self.narrow.has_full_texts() }

    pub(crate) fn clear_full_texts(&mut self) {
        if (self.diffs.clear_full_texts() | self.narrow.clear_full_texts())
            && let Load::Ready { revision, .. } | Load::NoVcs { revision, .. } = &mut self.load
        {
            *revision = 0;
        }
    }

    pub(crate) fn drop_heavy_off_ui(self) {
        drop_review_parts_off_ui(self.diffs, self.meta, self.listed, self.tree, self.folders, self.narrow);
    }

    /// Whether this session needs full diff hydration when a Review diff surface becomes visible.
    pub fn needs_full_hydration(&self) -> bool {
        matches!(self.load, Load::Loading { .. })
            || (matches!(self.load, Load::Ready { .. }) && self.payloads.is_summary_only())
    }

    /// Defers jumping to `(path, anchor)` while diffs are loading or only `SummaryOnly` is
    /// resident (or when `rev` is newer than the landed revision and `path` is not listed yet).
    pub fn defer_focus(&mut self, path: &str, anchor: Option<&Anchor>, rev: Option<u64>) -> bool {
        match &mut self.load {
            Load::Loading { focus } => {
                *focus = Some((path.to_owned(), anchor.cloned()));
                true
            }
            Load::Ready { revision, .. }
                if !self.payloads.is_full()
                    || rev.is_some_and(|r| *revision != r && !self.listed.iter().any(|l| l == path)) =>
            {
                self.pending_focus = Some((path.to_owned(), anchor.cloned()));
                true
            }
            _ => false,
        }
    }

    /// Whether `self` already satisfies a read for `(mode, rev)` at `scope`.
    pub(crate) fn satisfies_read(&self, mode: ChangeMode, rev: u64, scope: ReviewFetchScope) -> bool {
        if self.mode != mode { return false; }
        match self.load {
            Load::Loading { .. } => false,
            Load::NoVcs { mode: m, revision: r } | Load::Failed { mode: m, revision: r, .. } => m == mode && r == rev,
            Load::Ready { mode: m, revision: r } => m == mode && r == rev && match scope {
                ReviewFetchScope::SummaryOnly => !matches!(self.payloads, DiffPayloads::Empty),
                ReviewFetchScope::Full => self.payloads.is_full(),
            },
        }
    }

    /// Resets a session's diff state when switching to an uncached mode so the previous mode's
    /// rows do not linger while the new mode loads.
    pub(crate) fn clear_for_mode_switch(&mut self) {
        drop_review_parts_off_ui(
            std::mem::take(&mut self.diffs), std::mem::take(&mut self.meta), std::mem::take(&mut self.listed),
            std::mem::replace(&mut self.tree, TreeModel::new().key("review-tree")),
            std::mem::take(&mut self.folders), std::mem::take(&mut self.narrow),
        );
        self.root_count = 0;
        self.active_path = None;
        self.highlighted_filter_path = None;
        self.pending_focus = None;
        self.payloads.step(DiffPayloadsEvent::Clear);
        self.load.restart();
        self.stamp += 1;
    }

    /// Installs a freshly fetched `PreparedReview` onto `self`, or skips swapping state and
    /// bumping `stamp` when identical. Displaced state is dropped off the UI thread.
    pub(crate) fn apply_prepared(
        &mut self,
        mut prepared: PreparedReview,
        target: (ChangeMode, u64, bool, bool, bool),
        branches: (Option<String>, Option<String>),
        view: (DiffMode, ExpandMode, bool),
        existing_cache: Option<&CachedReview>,
    ) -> AppliedPrepared {
        let (mode, revision, no_git, cacheable, skip_unchanged_cache) = target;
        let payloads = std::mem::replace(&mut prepared.payloads, PreparedDiffPayloads::SummaryOnly);
        let PreparedDiffPayloads::Full(full) = payloads else {
            return self.apply_summary(prepared, mode, revision, no_git, branches);
        };
        let PreparedFullPayloads { diffs, narrow } = *full;
        let (branch_current, branch_default) = branches;
        let (diff_mode, expand_mode, wrap) = view;
        let lines_ok = cacheable && meta_lines(&prepared.meta) <= REVIEW_CACHE_MAX_LINES;
        let unchanged = self.payloads.is_full()
            && !self.narrow.wraps_otherwise(wrap)
            && self.matches_summary(&prepared, mode, no_git, (&branch_current, &branch_default))
            && diffs.matches_state(&self.diffs, diff_mode, expand_mode);
        if unchanged {
            let bytes = if lines_ok { diff_bytes(self.diffs.files()) } else { usize::MAX };
            let within_budget = lines_ok && bytes <= REVIEW_CACHE_MAX_BYTES;
            let load_focus = self.load.landed(mode, revision, no_git);
            let focus = self.pending_focus.take().or(load_focus);
            let cache = (within_budget && !skip_unchanged_cache).then(|| CachedReview {
                files: self.diffs.shared_files(),
                meta: self.meta.clone(), listed: self.listed.clone(),
                folders: std::mem::take(&mut prepared.folders),
                count: prepared.count, bytes, no_git, branch_current, branch_default, seq: 0,
            });
            drop_off_ui((prepared, diffs, narrow));
            return AppliedPrepared { changed: false, within_budget, reopen: Vec::new(), cache, focus };
        }
        self.branch_current = branch_current.clone();
        self.branch_default = branch_default.clone();
        let reopen: Vec<String> = prepared.folders.iter().filter(|p| self.tree.is_expanded(p)).cloned().collect();
        self.generation += 1;
        let mut next_diffs = diffs.into_state_reusing(existing_cache.map(|c| &c.files));
        next_diffs.carry_find_from(&self.diffs);
        next_diffs.set_mode(diff_mode);
        next_diffs.set_expand_mode(expand_mode);
        let bytes = if lines_ok { diff_bytes(next_diffs.files()) } else { usize::MAX };
        let within_budget = lines_ok && bytes <= REVIEW_CACHE_MAX_BYTES;
        let folders_list = if within_budget { prepared.folders.clone() } else { Vec::new() };
        let old_folders = std::mem::replace(&mut self.folders, prepared.folders.into_iter().map(|p| (p, folders::Listing::default())).collect());
        self.root_count = prepared.count;
        let old_meta = std::mem::replace(&mut self.meta, SharedSlice::from(prepared.meta));
        let old_listed = std::mem::replace(&mut self.listed, SharedSlice::from(prepared.listed));
        let old_tree = std::mem::replace(&mut self.tree, prepared.tree);
        let old_diffs = std::mem::replace(&mut self.diffs, next_diffs);
        let mut next_narrow = mobile::NarrowReview::from_prepared(narrow);
        next_narrow.set_wrap(wrap);
        let old_narrow = std::mem::replace(&mut self.narrow, next_narrow);
        self.active_path = prepared.active_path;
        self.payloads.step(DiffPayloadsEvent::LandFull);
        self.stamp += 1;
        let cache = within_budget.then(|| CachedReview {
            files: self.diffs.shared_files(),
            meta: self.meta.clone(), listed: self.listed.clone(), folders: folders_list,
            count: prepared.count, bytes, no_git, branch_current, branch_default, seq: 0,
        });
        drop_review_parts_off_ui(old_diffs, old_meta, old_listed, old_tree, old_folders, old_narrow);
        let load_focus = self.load.landed(mode, revision, no_git);
        let focus = self.pending_focus.take().or(load_focus);
        AppliedPrepared { changed: true, within_budget, reopen, cache, focus }
    }

    fn apply_summary(
        &mut self,
        prepared: PreparedReview,
        mode: ChangeMode,
        revision: u64,
        no_git: bool,
        branches: (Option<String>, Option<String>),
    ) -> AppliedPrepared {
        if self.payloads.is_full()
            && matches!(self.load, Load::Ready { mode: m, revision: r } | Load::NoVcs { mode: m, revision: r } if m == mode && r >= revision)
        {
            drop_off_ui(prepared);
            return AppliedPrepared { changed: false, within_budget: true, reopen: Vec::new(), cache: None, focus: None };
        }
        let (branch_current, branch_default) = branches;
        if self.payloads.is_summary_only()
            && self.matches_summary(&prepared, mode, no_git, (&branch_current, &branch_default))
        {
            if let Some(focus) = self.load.landed(mode, revision, no_git) && self.pending_focus.is_none() {
                self.pending_focus = Some(focus);
            }
            drop_off_ui(prepared);
            return AppliedPrepared { changed: false, within_budget: true, reopen: Vec::new(), cache: None, focus: None };
        }
        self.branch_current = branch_current;
        self.branch_default = branch_default;
        let reopen: Vec<String> = prepared.folders.iter().filter(|p| self.tree.is_expanded(p)).cloned().collect();
        self.generation += 1;
        let old_diffs = self.take_diffs_preserving_find();
        let _ = self.narrow.release_heavy_diffs();
        let old_folders = std::mem::replace(&mut self.folders, prepared.folders.into_iter().map(|p| (p, folders::Listing::default())).collect());
        self.root_count = prepared.count;
        let old_meta = std::mem::replace(&mut self.meta, SharedSlice::from(prepared.meta));
        let old_listed = std::mem::replace(&mut self.listed, SharedSlice::from(prepared.listed));
        let old_tree = std::mem::replace(&mut self.tree, prepared.tree);
        self.active_path = prepared.active_path;
        self.payloads.step(DiffPayloadsEvent::LandSummary);
        self.stamp += 1;
        drop_review_parts_off_ui(old_diffs, old_meta, old_listed, old_tree, old_folders, mobile::NarrowReview::default());
        if let Some(focus) = self.load.landed(mode, revision, no_git) && self.pending_focus.is_none() {
            self.pending_focus = Some(focus);
        }
        // Store 0 B in `ReviewPane.cache` while preserving any warm shared `Vcs` full cache entry.
        AppliedPrepared { changed: true, within_budget: true, reopen, cache: None, focus: None }
    }

    fn take_diffs_preserving_find(&mut self) -> DiffDocState {
        if self.has_heavy_diffs() {
            let mut fresh = DiffDocState::default();
            fresh.carry_find_from(&self.diffs);
            std::mem::replace(&mut self.diffs, fresh)
        } else {
            DiffDocState::default()
        }
    }

    fn matches_summary(
        &self,
        prepared: &PreparedReview,
        mode: ChangeMode,
        no_git: bool,
        branches: (&Option<String>, &Option<String>),
    ) -> bool {
        let same_load = if no_git {
            matches!(self.load, Load::NoVcs { mode: m, .. } if m == mode)
        } else {
            matches!(self.load, Load::Ready { mode: m, .. } if m == mode)
        };
        same_load
            && self.branch_current == *branches.0 && self.branch_default == *branches.1
            && self.root_count == prepared.count && self.active_path == prepared.active_path
            && self.meta.as_ref() == prepared.meta.as_slice() && self.listed.as_ref() == prepared.listed.as_slice()
            && self.folders.len() == prepared.folders.len()
            && prepared.folders.iter().all(|p| matches!(self.folders.get(p), Some(folders::Listing::Unopened)) && !self.tree.is_expanded(p))
    }

    /// Hydrates this session from a cached diff snapshot so reopen, same-directory session
    /// switches, and mode switches paint on frame 1 while a background refresh runs
    /// (`packages/gui-plugins/src/review/model.ts:296, 311, 327-330`, `machine.ts:212-215, 238-240`).
    pub(crate) fn hydrate_from_cache(&mut self, cached: &CachedReview, vcs: Option<&CachedVcs>, diff_mode: DiffMode, expand_mode: ExpandMode, wrap: bool) {
        self.branch_current = vcs.and_then(|v| v.branch_current.clone()).or_else(|| cached.branch_current.clone());
        self.branch_default = vcs.and_then(|v| v.branch_default.clone()).or_else(|| cached.branch_default.clone());
        self.root_count = cached.count;
        self.folders = cached.folders.iter().map(|p| (p.clone(), folders::Listing::default())).collect();
        self.land_shared(Rc::clone(&cached.files), cached.meta.clone(), cached.listed.clone(), diff_mode, expand_mode, wrap);
        let no_git = vcs.map_or(cached.no_git, |v| v.lacks_provider && cached.count == 0);
        // Revision 0 marks the hydrated state ready to paint immediately while keeping it older
        // than `ReviewPane.revision` (>= 1) so `ensure_session` still refreshes in the background.
        let _ = self.load.landed(self.mode, 0, no_git);
    }

    /// Hydrates only lightweight summary metadata from `cached` (zero hunks pinned to `self.diffs`),
    /// releasing any prior source's heavy `diffs`/`narrow` payloads off-UI and bumping `generation`.
    pub(crate) fn hydrate_summary_from_cache(&mut self, cached: &CachedReview, vcs: Option<&CachedVcs>) {
        self.branch_current = vcs.and_then(|v| v.branch_current.clone()).or_else(|| cached.branch_current.clone());
        self.branch_default = vcs.and_then(|v| v.branch_default.clone()).or_else(|| cached.branch_default.clone());
        self.root_count = cached.count;
        self.generation += 1;
        let old_diffs = self.take_diffs_preserving_find();
        let _ = self.narrow.release_heavy_diffs();
        let old_folders = std::mem::replace(&mut self.folders, cached.folders.iter().map(|p| (p.clone(), folders::Listing::default())).collect());
        self.land_summary(cached.meta.clone(), cached.listed.clone());
        self.payloads.step(DiffPayloadsEvent::LandSummary);
        let no_git = vcs.map_or(cached.no_git, |v| v.lacks_provider && cached.count == 0);
        if let Some(focus) = self.load.landed(self.mode, 0, no_git) && self.pending_focus.is_none() {
            self.pending_focus = Some(focus);
        }
        if !old_diffs.files().is_empty() || old_diffs.full_text_bytes() > 0 || !old_folders.is_empty() {
            drop_off_ui((old_diffs.into_send_drop(), old_folders));
        }
    }

    /// Merges updated summary metadata (`meta`, `listed`, `tree`, folders) without promoting
    /// `payloads` to `Full` or mutating `diffs`/`narrow`.
    pub(crate) fn land_summary(&mut self, meta: SharedSlice<Arc<ReviewFileMeta>>, listed: SharedSlice<String>) {
        let prev = self.active_path.take();
        let old_meta = std::mem::replace(&mut self.meta, meta);
        let next_tree = build_change_tree(&self.meta, &collapsed_folders(&self.tree));
        let old_tree = std::mem::replace(&mut self.tree, next_tree);
        self.add_folder_nodes();
        let old_listed = std::mem::replace(&mut self.listed, listed);
        if !old_meta.is_empty() || !old_listed.is_empty() { drop_off_ui((old_meta, old_listed, old_tree)); }
        self.active_path = prev.filter(|p| self.tree.get(p).is_some_and(|n| !n.dir)).or_else(|| self.listed.first().cloned());
        if let Some(p) = &self.active_path { self.tree.select(p); }
        self.stamp += 1;
    }

    /// Takes a new list of changes: the tree keeps the folders the user closed, the preview keeps
    /// its file while it still changed, else shows the server's first (Desktop's `activeFile`).
    pub(crate) fn land(&mut self, mut files: Vec<FileDiff>, meta: impl Into<SharedSlice<Arc<ReviewFileMeta>>>, listed: Vec<String>, diff_mode: DiffMode, expand_mode: ExpandMode, wrap: bool) {
        files.shrink_to_fit();
        self.land_shared(Rc::new(files), meta.into(), SharedSlice::from(listed), diff_mode, expand_mode, wrap);
    }

    #[allow(clippy::too_many_arguments)]
    fn land_shared(&mut self, files: SharedFileDiffs, meta: SharedSlice<Arc<ReviewFileMeta>>, listed: SharedSlice<String>, diff_mode: DiffMode, expand_mode: ExpandMode, wrap: bool) {
        let prev = self.active_path.take();
        let old_meta = std::mem::replace(&mut self.meta, meta);
        let next_tree = build_change_tree(&self.meta, &collapsed_folders(&self.tree));
        let old_tree = std::mem::replace(&mut self.tree, next_tree);
        self.add_folder_nodes();
        self.diffs.set_mode(diff_mode);
        let next_narrow = mobile::NarrowReview::from_paths(&self.narrow.open_paths(), &files);
        self.diffs.set_shared_files(files);
        let old_narrow = std::mem::replace(&mut self.narrow, next_narrow);
        self.narrow.set_wrap(wrap);
        self.diffs.set_expand_mode(expand_mode);
        let old_listed = std::mem::replace(&mut self.listed, listed);
        if !old_meta.is_empty() || !old_listed.is_empty() || !old_narrow.open_diffs().is_empty() {
            drop_off_ui((old_meta, old_listed, old_tree, old_narrow.into_send_drop()));
        }
        self.payloads.step(DiffPayloadsEvent::LandFull);
        let next = prev.filter(|p| self.tree.get(p).is_some_and(|n| !n.dir)).or_else(|| self.listed.first().cloned());
        self.diffs.show_only(None);
        match next {
            Some(path) => self.show(&path),
            None => self.stamp += 1,
        }
        self.stamp += 1;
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

/// Cached `/api/vcs` metadata for one `(server_base, dir_key)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedVcs {
    pub branch_current: Option<String>,
    pub branch_default: Option<String>,
    pub lacks_provider: bool,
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
pub(crate) const REVIEW_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum cached `/api/vcs` records kept hot while active across worktrees and servers.
pub(crate) const VCS_CACHE_CAP: usize = 64;
/// Resident `SessionReview` entries kept hot; older inactive sessions drop off the UI thread.
pub(crate) const REVIEW_SESSIONS_CAP: usize = 4;
/// Total retained bytes allowed across inactive background `SessionReview` entries (`16 MiB`).
pub(crate) const REVIEW_SESSIONS_MAX_INACTIVE_BYTES: usize = 16 * 1024 * 1024;

pub(crate) fn meta_lines(meta: &[Arc<ReviewFileMeta>]) -> usize {
    meta.iter().fold(0usize, |acc, m| acc.saturating_add(m.additions as usize).saturating_add(m.deletions as usize))
}

pub(crate) fn diff_bytes(files: &[FileDiff]) -> usize { opencode_code_view::diff::state::files_bytes(files) }

pub struct ReviewPane {
    pub sessions: HashMap<String, SessionReview>,
    pub empty_diffs: DiffDocState,
    pub diff_mode: DiffMode,
    pub expand_mode: ExpandMode,
    pub refresh: Refresh,
    pub revision: u64,
    pub(crate) diff_fetch: Latest<FetchedDiffs>,
    pub(crate) vcs_fetch: Latest<(String, String, Option<FetchedVcs>)>,
    pub(crate) file_fetch: Latest<(String, String, Option<String>)>,
    pub(crate) file_fetch_session: Option<String>,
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
            diff_fetch: Latest::default(), vcs_fetch: Latest::default(), file_fetch: Latest::default(),
            file_fetch_session: None, asked: None, waiting: HashSet::new(), vcs_asked: None,
            vcs_cache: HashMap::new(), cache: HashMap::new(), cache_seq: 0, session_seq: 0,
            wake_due: std::cell::Cell::new(None),
        }
    }
}

impl ReviewPane {
    pub(crate) fn asked_covers(&self, sid: &str, mode: ChangeMode, rev: u64, scope: ReviewFetchScope) -> bool {
        self.asked.as_ref().is_some_and(|(id, m, r, s)| {
            id == sid && *m == mode && *r == rev && (*s == ReviewFetchScope::Full || *s == scope)
        })
    }

    /// Whether the data, the pending live request, or the wait for the session's folder already
    /// covers `sid` at `scope` (`SummaryOnly` or `Full`).
    pub fn has_read_scope(&self, sid: &str, mode: ChangeMode, scope: ReviewFetchScope) -> bool {
        self.sessions.get(sid).is_some_and(|sr| {
            sr.satisfies_read(mode, self.revision, scope) || (sr.mode == mode && self.waiting.contains(sid))
        }) || self.asked_covers(sid, mode, self.revision, scope)
    }

    /// Whether any session needs full diff hydration and no full diff fetch is already in flight.
    pub fn needs_rehydrate_check(&self) -> bool {
        let full_in_flight = self.diff_fetch.is_pending()
            && self.asked.as_ref().is_some_and(|(_, _, _, scope)| *scope == ReviewFetchScope::Full);
        !full_in_flight && self.sessions.values().any(SessionReview::needs_full_hydration)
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

    /// Removes session `id` and drops its heavy diff buffers off the UI thread.
    pub fn remove_session(&mut self, id: &str) {
        self.waiting.remove(id);
        if self.asked.as_ref().is_some_and(|(sid, ..)| sid == id) { self.asked = None; }
        if let Some(evicted) = self.sessions.remove(id) { evicted.drop_heavy_off_ui(); }
    }
}

/// Off-thread server work scheduled through [`ReviewHost::spawn_job`].
#[derive(Clone, Debug)]
pub enum ReviewJob {
    /// Lists an untracked folder's entries from `/api/vcs/diff?...&untracked=folders`.
    ReadFolder { session_id: String, path: String, mode: ChangeMode, generation: u64, url: String },
}

/// Result of a [`ReviewJob`], applied back on the UI thread via [`apply_reply`].
#[derive(Debug)]
pub enum ReviewReply {
    FolderLoaded { session_id: String, path: String, mode: ChangeMode, generation: u64, result: Result<Value, String> },
}

/// Object-safe host boundary for the Review changes engine, untracked folder loader,
/// and narrow Changes view.
pub trait ReviewHost: opencode_kernel::AppEnv {
    fn review(&self) -> &ReviewPane;
    fn review_mut(&mut self) -> &mut ReviewPane;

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
    fn trace_review_asked(&self, _sid: &str, _revision: u64) {}
    fn trace_review_landed(&self, _sid: &str, _revision: u64, _swap: Instant, _files: usize) {}
    fn on_review_changed(&mut self, _sid: &str) {}
}
