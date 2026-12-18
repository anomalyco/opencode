//! Per-session review state and hydration of summary and full diff payloads.

mod file_text;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use opencode_code_view::data::review::{
    PreparedDiffPayloads, PreparedFullPayloads, PreparedReview, ReviewFetchScope, ReviewFileMeta,
    build_change_tree, collapsed_folders, inline_prepared_sharing_text,
};
use opencode_code_view::diff::ACTIVE_FULL_TEXT_BYTES;
use opencode_code_view::prepared::drop_off_ui;
use opencode_code_view::{DiffDocState, ExpandMode, PreparedDiffDoc, SharedFileDiffs};
use rune::Tx;
use rune_kit::diff::{DiffMode, FileDiff, FileStatus};
use rune_kit::{FileNode, TreeModel};

pub(crate) use file_text::FileTextFailure;
use crate::{
    Anchor, AppliedPrepared, CachedReview, CachedVcs, ChangeMode, DiffWidthMode, RefState,
    REVIEW_CACHE_MAX_BYTES, REVIEW_CACHE_MAX_LINES, SharedSlice, diff_bytes, folders, meta_lines,
    mobile,
};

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
    pub(crate) server_base: String,
    pub payloads: DiffPayloads,
    pub diffs: DiffDocState,
    pub(crate) file_text_failures: FileTextFailure,
    /// Responsive rendered diff pane width band for this session (auto-unified below
    /// [`crate::SPLIT_MIN_PANE_W`] without mutating [`crate::ReviewPane::diff_mode`]).
    pub diff_width: DiffWidthMode,
    /// Last rendered diff pane width measured while a horizontal layout flight or divider drag
    /// was active, flushed once settled without dirtying `ReviewPane` mid-flight.
    pub deferred_pane_width: std::cell::Cell<Option<f32>>,
    /// Bit pattern of the last estimated diff pane width pre-seeded (or superseded by a real
    /// measured width) so unchanged estimates never override authoritative `on_layout_tx` widths.
    pub seeded_pane_width: std::cell::Cell<Option<u32>>,
    pub meta: SharedSlice<Arc<ReviewFileMeta>>,
    pub root_count: usize,
    /// Per-reference load state of the session's last fetch, keyed by reference alias (Asa Q2).
    pub ref_states: HashMap<String, RefState>,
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
    /// Monotonic revision bumped whenever `meta` changes.
    pub(crate) meta_rev: u64,
    /// Monotonic revision bumped whenever `tree` structure or expansion changes.
    pub(crate) tree_rev: u64,
    /// Cached visible-id and diff-tree hashes keyed by `(tree_rev, tree.visible_len())`.
    pub(crate) tree_version_cache: folders::TreeVersionCache,
    /// Single-slot cached result of Review sidebar path filtering, keyed by `(meta_rev, query)`.
    filtered_cache: std::cell::RefCell<Option<ReviewFilterCache>>,
    /// Moves with every change a reader can see: the plugin's renders read it.
    pub stamp: u64,
    pub(crate) last_used: u64,
}

struct ReviewFilterCache {
    meta_rev: u64,
    query: String,
    list: Rc<[String]>,
    version: u64,
}

impl Default for SessionReview {
    fn default() -> Self {
        Self {
            mode: ChangeMode::Git, server_base: String::new(), payloads: DiffPayloads::Empty, diffs: DiffDocState::default(),
            diff_width: DiffWidthMode::Wide, deferred_pane_width: std::cell::Cell::new(None),
            seeded_pane_width: std::cell::Cell::new(None),
            meta: SharedSlice::default(), root_count: 0, ref_states: HashMap::new(),
            generation: 0, folders: HashMap::new(), listed: SharedSlice::default(),
            tree: TreeModel::new().key("review-tree"), active_path: None,
            highlighted_filter_path: None, load: Load::Loading { focus: None },
            pending_focus: None, branch_current: None, branch_default: None,
            narrow: mobile::NarrowReview::default(),
            meta_rev: 0, tree_rev: 0,
            tree_version_cache: std::cell::Cell::new(None),
            filtered_cache: std::cell::RefCell::new(None),
            stamp: 0, last_used: 0, file_text_failures: FileTextFailure::default(),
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

fn hydrate_unchanged_narrow(
    live_narrow: &mut mobile::NarrowReview,
    live_diffs: &DiffDocState,
    diffs: &PreparedDiffDoc,
    prepared_narrow: &[(String, PreparedDiffDoc)],
) -> bool {
    let missing: Vec<(String, Arc<str>)> = live_narrow
        .open_diffs()
        .iter()
        .filter(|(_, doc)| {
            !doc.can_expand(0)
                && doc
                    .files()
                    .first()
                    .is_some_and(|f| f.status != FileStatus::Deleted && !f.binary && !f.hunks.is_empty())
        })
        .filter_map(|(path, _)| {
            let idx = live_diffs.files().iter().position(|f| f.path() == path.as_str())?;
            let text = live_diffs
                .state
                .attached_text(idx)
                .or_else(|| {
                    prepared_narrow
                        .iter()
                        .find(|(p, _)| p.as_str() == path.as_str())
                        .and_then(|(_, d)| d.source_text(0))
                })
                .or_else(|| diffs.source_text(idx))?;
            Some((path.clone(), Arc::clone(text)))
        })
        .collect();
    let mut updated = false;
    for (path, text) in missing {
        if let Some(doc) = live_narrow.diff_mut(&path)
            && doc.state.attached_text(0).is_none()
        {
            updated |= doc.attach_file_text(&path, &text);
        }
    }
    updated
}

fn reconcile_narrow(
    live_narrow: &mobile::NarrowReview,
    had_meta: bool,
    narrow: Vec<(String, PreparedDiffDoc)>,
    incoming: &PreparedDiffDoc,
) -> mobile::NarrowReview {
    let live_open = live_narrow.open_paths();
    if !had_meta && live_open.is_empty() {
        return mobile::NarrowReview::from_prepared(narrow);
    }
    let files = incoming.files();
    let desired: Vec<String> = live_open
        .into_iter()
        .filter(|path| files.iter().any(|f| f.path() == path.as_str()))
        .collect();
    if desired.len() == narrow.len() && desired.iter().zip(&narrow).all(|(a, (b, _))| a == b) {
        return mobile::NarrowReview::from_prepared(narrow);
    }
    let mut available = HashMap::with_capacity(narrow.len());
    let mut unused = Vec::new();
    for (path, doc) in narrow {
        if let Some(prev) = available.insert(path, doc) {
            unused.push(prev);
        }
    }
    let mut merged = Vec::with_capacity(desired.len());
    for path in desired {
        if let Some(doc) = available.remove(&path) {
            merged.push((path, doc));
        } else if let Some((idx, file)) = files.iter().enumerate().find(|(_, f)| f.path() == path.as_str()) {
            merged.push((path, inline_prepared_sharing_text(file.clone(), incoming.source_text(idx).cloned())));
        }
    }
    unused.extend(available.into_values());
    if !unused.is_empty() {
        drop_off_ui(unused);
    }
    mobile::NarrowReview::from_prepared(merged)
}

impl SessionReview {
    /// Effective diff layout style for this session given the user's saved `preferred` mode.
    pub const fn effective_diff_mode(&self, preferred: DiffMode) -> DiffMode {
        self.diff_width.effective(preferred)
    }

    pub fn totals(&self) -> (u32, u32) {
        self.meta.iter().fold((0, 0), |(a, d), m| (a + m.additions, d + m.deletions))
    }

    /// Marks `self.tree` as structurally or visibly mutated so cached visible-row versions refresh.
    pub fn bump_tree_rev(&mut self) {
        self.tree_rev = self.tree_rev.wrapping_add(1);
        self.tree_version_cache.set(None);
    }

    /// Reveals `path` in `self.tree` and bumps `tree_rev` whenever visibility changes.
    pub fn reveal_in_tree(&mut self, path: &str, tx: &mut Tx) -> bool {
        let changed = self.tree.reveal(path, tx);
        if changed {
            self.bump_tree_rev();
        }
        changed
    }

    pub(crate) fn bump_meta_rev(&mut self) {
        self.meta_rev = self.meta_rev.wrapping_add(1);
        *self.filtered_cache.get_mut() = None;
    }

    /// Cached hash of `self.tree`'s visible row ids in order, invalidated automatically whenever
    /// `tree_rev` or `self.tree.visible_len()` changes.
    pub fn tree_visible_ids_version(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let rev = self.tree_rev;
        let len = self.tree.visible_len();
        let cached = self.tree_version_cache.get().filter(|c| c.rev == rev && c.visible_len == len);
        if let Some(ver) = cached.and_then(|c| c.visible_ids) { return ver; }
        let mut h = DefaultHasher::new();
        for i in 0..len {
            self.tree.visible_id(i).hash(&mut h);
        }
        let ver = h.finish();
        self.tree_version_cache.set(Some(folders::CachedTreeVersions {
            rev, visible_len: len, visible_ids: Some(ver), snapshot: cached.and_then(|c| c.snapshot),
        }));
        ver
    }

    /// Cached case-insensitive ASCII substring filter over `self.meta` paths and its version hash,
    /// filtering `&self.meta` in place without allocating an intermediate `Vec<String>`.
    pub fn filtered_paths_cached(&self, query: &str) -> (Rc<[String]>, u64) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let q = query.trim();
        let rev = self.meta_rev;
        if let Some(hit) = self
            .filtered_cache
            .borrow()
            .as_ref()
            .filter(|c| c.meta_rev == rev && c.query == q)
        {
            return (Rc::clone(&hit.list), hit.version);
        }
        let list: Rc<[String]> = opencode_code_view::data::review::filter_review_files(
            self.meta.iter().map(|m| m.path.as_str()),
            q,
        )
        .into();
        let mut h = DefaultHasher::new();
        list.hash(&mut h);
        let version = h.finish();
        *self.filtered_cache.borrow_mut() = Some(ReviewFilterCache {
            meta_rev: rev,
            query: q.to_owned(),
            list: Rc::clone(&list),
            version,
        });
        (list, version)
    }

    /// Shows `path` in the preview, alone (Desktop's `SessionReviewFilePreviewV2`), and selects it
    /// in the tree, trimming inactive attached full-file texts and chunks above the single-file
    /// active budget. Switching to a different file while a change list is loaded clears any
    /// older deferred focus target so an in-flight refresh does not snap back.
    pub fn show(&mut self, path: &str) {
        if self.active_path.as_deref() != Some(path) && !self.listed.is_empty() {
            self.clear_deferred_focus();
        }
        self.show_inner(path);
    }

    fn clear_deferred_focus(&mut self) {
        self.pending_focus = None;
        if let Load::Loading { focus } = &mut self.load { *focus = None; }
    }

    fn show_inner(&mut self, path: &str) {
        if self.mode != ChangeMode::Git {
            self.diffs.set_can_reload_working_tree(false);
        }
        if self.active_path.as_deref() != Some(path) || self.diffs.only().is_none() {
            let next_only = self.diffs.file_index(path);
            if self.diffs.only() != next_only { self.file_text_failures.clear(); }
            self.active_path = Some(path.to_owned());
            self.diffs.show_only(next_only);
            self.tree.select(path);
            self.stamp += 1;
        } else {
            self.diffs.trim_inactive_full_texts(ACTIVE_FULL_TEXT_BYTES);
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        diff_bytes(self.diffs.files()).saturating_add(self.diffs.full_text_bytes())
            .saturating_add(self.narrow.retained_bytes()).saturating_add(self.file_text_failures.estimated_bytes())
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

    /// Binds this entry to `server_base`, clearing retained state when switching servers or
    /// moving from loaded fixture state (`""`) to a live server. Returns `true` if cleared.
    pub(crate) fn bind_server(&mut self, server_base: &str) -> bool {
        if self.server_base == server_base {
            return false;
        }
        let had_state = !self.server_base.is_empty()
            || self.load.loaded_revision().is_some()
            || !self.diffs.files().is_empty()
            || !self.meta.is_empty();
        if had_state {
            self.clear_for_mode_switch();
            self.generation += 1;
            self.branch_current = None; self.branch_default = None;
        }
        self.diff_width = DiffWidthMode::Wide;
        self.deferred_pane_width.set(None); self.seeded_pane_width.set(None);
        self.file_text_failures.clear();
        self.server_base.clear(); self.server_base.push_str(server_base);
        had_state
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
        self.file_text_failures.clear();
        self.payloads.step(DiffPayloadsEvent::Clear);
        self.load.restart();
        self.bump_meta_rev();
        self.bump_tree_rev();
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
        let resolved_active = self.resolve_active_path(&prepared.tree, &prepared.listed, prepared.active_path.as_deref());
        let unchanged = self.payloads.is_full()
            && !self.narrow.wraps_otherwise(wrap)
            && self.matches_summary(&prepared, &resolved_active, mode, no_git, (&branch_current, &branch_default))
            && diffs.matches_state(&self.diffs, diff_mode, expand_mode);
        let can_reload = cacheable && mode == ChangeMode::Git;
        if unchanged {
            self.diffs.set_can_reload_working_tree(can_reload);
            let bytes = if lines_ok { diff_bytes(self.diffs.files()) } else { usize::MAX };
            let within_budget = lines_ok && bytes <= REVIEW_CACHE_MAX_BYTES;
            if self.load.loaded_revision() != Some((mode, revision)) { self.file_text_failures.clear_failures(); }
            let load_focus = self.load.landed(mode, revision, no_git);
            let focus = self.pending_focus.take().or(load_focus);
            let cache = (within_budget && !skip_unchanged_cache).then(|| CachedReview {
                files: self.diffs.shared_files(),
                meta: self.meta.clone(), listed: self.listed.clone(),
                folders: std::mem::take(&mut prepared.folders),
                count: prepared.count, bytes, no_git, branch_current, branch_default, seq: 0,
            });
            let changed = hydrate_unchanged_narrow(&mut self.narrow, &self.diffs, &diffs, &narrow);
            if changed {
                self.file_text_failures.clear_failures();
                self.stamp += 1;
            }
            drop_off_ui((prepared, diffs, narrow));
            return AppliedPrepared { changed, within_budget, reopen: Vec::new(), cache, focus };
        }
        self.branch_current.clone_from(&branch_current);
        self.branch_default.clone_from(&branch_default);
        let reopen: Vec<String> = prepared.folders.iter().filter(|p| self.tree.is_expanded(p)).cloned().collect();
        self.generation += 1;
        self.file_text_failures.clear();
        let mut next_narrow = reconcile_narrow(&self.narrow, !self.meta.is_empty(), narrow, &diffs);
        next_narrow.set_wrap(wrap);
        next_narrow.set_expand_mode(expand_mode);
        let mut next_diffs = diffs.into_state_reusing(existing_cache.map(|c| &c.files));
        next_diffs.carry_find_from(&self.diffs);
        next_diffs.set_mode(diff_mode);
        next_diffs.set_expand_mode(expand_mode);
        let want_only = resolved_active.as_deref().and_then(|p| next_diffs.file_index(p));
        if next_diffs.only() != want_only {
            next_diffs.show_only(want_only);
        }
        next_diffs.set_can_reload_working_tree(can_reload);
        next_diffs.trim_inactive_full_texts(ACTIVE_FULL_TEXT_BYTES);
        let bytes = if lines_ok { diff_bytes(next_diffs.files()) } else { usize::MAX };
        let within_budget = lines_ok && bytes <= REVIEW_CACHE_MAX_BYTES;
        let folders_list = if within_budget { prepared.folders.clone() } else { Vec::new() };
        let old_folders = std::mem::replace(&mut self.folders, prepared.folders.into_iter().map(|p| (p, folders::Listing::default())).collect());
        self.root_count = prepared.count;
        let old_meta = std::mem::replace(&mut self.meta, SharedSlice::from(prepared.meta));
        let old_listed = std::mem::replace(&mut self.listed, SharedSlice::from(prepared.listed));
        self.reconcile_tree(&mut prepared.tree, resolved_active.as_deref());
        let old_tree = std::mem::replace(&mut self.tree, prepared.tree);
        let old_diffs = std::mem::replace(&mut self.diffs, next_diffs);
        let old_narrow = std::mem::replace(&mut self.narrow, next_narrow);
        self.active_path = resolved_active;
        self.payloads.step(DiffPayloadsEvent::LandFull);
        self.bump_meta_rev();
        self.bump_tree_rev();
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
        mut prepared: PreparedReview,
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
        let resolved_active = self.resolve_active_path(&prepared.tree, &prepared.listed, prepared.active_path.as_deref());
        if self.payloads.is_summary_only()
            && self.matches_summary(&prepared, &resolved_active, mode, no_git, (&branch_current, &branch_default))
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
        self.file_text_failures.clear();
        let old_diffs = self.take_diffs_preserving_find();
        let _ = self.narrow.release_heavy_diffs();
        let old_folders = std::mem::replace(&mut self.folders, prepared.folders.into_iter().map(|p| (p, folders::Listing::default())).collect());
        self.root_count = prepared.count;
        let old_meta = std::mem::replace(&mut self.meta, SharedSlice::from(prepared.meta));
        let old_listed = std::mem::replace(&mut self.listed, SharedSlice::from(prepared.listed));
        for path in self.narrow.open_paths() {
            if !self.listed.contains(&path) {
                self.narrow.toggle(&self.diffs, &path, ExpandMode::Collapse);
            }
        }
        self.reconcile_tree(&mut prepared.tree, resolved_active.as_deref());
        let old_tree = std::mem::replace(&mut self.tree, prepared.tree);
        self.active_path = resolved_active;
        self.payloads.step(DiffPayloadsEvent::LandSummary);
        self.bump_meta_rev();
        self.bump_tree_rev();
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

    fn resolve_active_path(&self, tree: &TreeModel<FileNode<Arc<ReviewFileMeta>>>, listed: &[String], prepared_active: Option<&str>) -> Option<String> {
        let is_file = |p: &&str| tree.get(*p).is_some_and(|n| !n.dir);
        self.active_path.as_deref().filter(is_file).or_else(|| prepared_active.filter(is_file)).map(str::to_owned).or_else(|| listed.first().cloned())
    }

    fn reconcile_tree(&self, tree: &mut TreeModel<FileNode<Arc<ReviewFileMeta>>>, resolved_active: Option<&str>) {
        if !self.tree.is_empty() {
            let live_collapsed = collapsed_folders(&self.tree);
            tree.expand_all();
            for id in &live_collapsed { tree.set_expanded(id, false); }
        }
        match resolved_active { Some(path) => tree.select(path), None => tree.clear_selection() }
    }

    fn matches_summary(
        &self,
        prepared: &PreparedReview,
        resolved_active: &Option<String>,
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
            && self.root_count == prepared.count && self.active_path == *resolved_active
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
        let can_reload = self.mode == ChangeMode::Git;
        self.land_shared(Rc::clone(&cached.files), cached.meta.clone(), cached.listed.clone(), diff_mode, expand_mode, wrap, can_reload, Vec::new());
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
        self.file_text_failures.clear();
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
        self.bump_meta_rev();
        self.bump_tree_rev();
        self.stamp += 1;
    }

    /// Appends newly expanded folder diffs while keeping existing attached full-file texts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_files(&mut self, accepted: Vec<FileDiff>, meta: SharedSlice<Arc<ReviewFileMeta>>, listed: Vec<String>, diff_mode: DiffMode, expand_mode: ExpandMode, wrap: bool) {
        let diff_texts = mobile::attached_diff_texts(&self.diffs, None);
        let mut files = self.diffs.take_files();
        files.extend(accepted);
        files.shrink_to_fit();
        let can_reload = self.mode == ChangeMode::Git;
        self.land_shared(Rc::new(files), meta, SharedSlice::from(listed), diff_mode, expand_mode, wrap, can_reload, diff_texts);
    }

    /// Takes a new list of changes: the tree keeps the folders the user closed, the preview keeps
    /// its file while it still changed, else shows the server's first (Desktop's `activeFile`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn land(&mut self, mut files: Vec<FileDiff>, meta: impl Into<SharedSlice<Arc<ReviewFileMeta>>>, listed: Vec<String>, diff_mode: DiffMode, expand_mode: ExpandMode, wrap: bool, live: bool) {
        files.shrink_to_fit();
        let can_reload = live && self.mode == ChangeMode::Git;
        self.land_shared(Rc::new(files), meta.into(), SharedSlice::from(listed), diff_mode, expand_mode, wrap, can_reload, Vec::new());
    }

    #[allow(clippy::too_many_arguments)]
    fn land_shared(&mut self, files: SharedFileDiffs, meta: SharedSlice<Arc<ReviewFileMeta>>, listed: SharedSlice<String>, diff_mode: DiffMode, expand_mode: ExpandMode, wrap: bool, can_reload: bool, diff_texts: Vec<(String, Arc<str>)>) {
        let prev = self.active_path.take();
        let old_meta = std::mem::replace(&mut self.meta, meta);
        let next_tree = build_change_tree(&self.meta, &collapsed_folders(&self.tree));
        let old_tree = std::mem::replace(&mut self.tree, next_tree);
        self.add_folder_nodes();
        let diff_texts = if diff_texts.is_empty() { mobile::attached_diff_texts(&self.diffs, Some(files.as_slice())) } else { diff_texts };
        let narrow_texts = self.narrow.attached_texts_for(files.as_slice());
        self.diffs.set_mode(diff_mode);
        self.diffs.set_shared_files(files);
        self.file_text_failures.clear();
        for (path, text) in &diff_texts {
            self.diffs.attach_file_text(path, text);
        }
        let mut next_narrow = mobile::NarrowReview::from_doc(&self.narrow.open_paths(), &self.diffs, expand_mode);
        next_narrow.attach_preserved(&narrow_texts);
        let old_narrow = std::mem::replace(&mut self.narrow, next_narrow);
        self.narrow.set_wrap(wrap);
        self.diffs.set_expand_mode(expand_mode);
        self.diffs.set_can_reload_working_tree(can_reload);
        let old_listed = std::mem::replace(&mut self.listed, listed);
        if !old_meta.is_empty() || !old_listed.is_empty() || !old_narrow.open_diffs().is_empty() {
            drop_off_ui((old_meta, old_listed, old_tree, old_narrow.into_send_drop()));
        }
        self.payloads.step(DiffPayloadsEvent::LandFull);
        self.bump_meta_rev();
        self.bump_tree_rev();
        let next = prev.filter(|p| self.tree.get(p).is_some_and(|n| !n.dir)).or_else(|| self.listed.first().cloned());
        match next {
            Some(path) => self.show_inner(&path),
            None => {
                self.diffs.show_only(None);
                self.stamp += 1;
            }
        }
        self.stamp += 1;
    }
}
