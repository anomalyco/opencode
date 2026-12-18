//! Review panel data model: server & fixture diff loading, off-main-thread patch parsing,
//! depth-first directory-first path sorting (`review/kinds.ts`), and file filtering.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::wire_error::WireError;
use rune_kit::diff::{DiffMode, FileDiff, FileStatus, parse, parse_folded, strip_ansi};
use rune_kit::{FileNode, FileTree, TreeModel};
use serde_json::Value;

/// Path normalization and review file filtering, owned by `opencode-search`.
pub use opencode_search::file_rank::{filter_review_files, normalize_path};
/// Percent-encoding helpers (`encode_uri_component` / `encode_fs_path`), owned by `opencode-search`.
pub use opencode_search::query::{encode_fs_path, percent_encode as encode_uri_component};

use crate::{DiffDocState, ExpandMode, PreparedDiffDoc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ChangeMode {
    #[default]
    Git,
    Branch,
    Turn,
}

impl ChangeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Git => opencode_i18n::t!("ui.sessionReview.title.git"),
            Self::Branch => opencode_i18n::t!("ui.sessionReview.title.branch"),
            Self::Turn => opencode_i18n::t!("ui.sessionReview.title.lastTurn"),
        }
    }

    pub fn empty_label(self) -> &'static str {
        match self {
            Self::Git => opencode_i18n::t!("plugin.review.empty.git"),
            Self::Branch => opencode_i18n::t!("plugin.review.empty.branch"),
            Self::Turn => opencode_i18n::t!("plugin.review.noChanges"),
        }
    }

    /// The contract's name for it (`DiffSource`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Branch => "branch",
            Self::Turn => "turn",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "git" => Some(Self::Git),
            "branch" => Some(Self::Branch),
            "turn" => Some(Self::Turn),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewFileMeta {
    pub path: String,
    pub status: FileStatus,
    pub additions: u32,
    pub deletions: u32,
    /// Its place in the server's list, the order the narrow Changes view keeps (`mobile.tsx`
    /// passes `review.diffs()` unsorted; only the wide tree sorts).
    pub listed: usize,
}

/// One reference root a review fetch asks: its display name (unique against the main root)
/// and the directory the server reads its diffs in.
#[derive(Clone, Debug)]
pub struct RefTarget {
    pub name: String,
    pub directory: String,
}

/// How a reference root's diff fetch went (a failed reference never fails the main root).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefFetchState {
    Ready { count: usize },
    Failed { why: String },
}

pub struct ReviewFetchSpec {
    pub session_id: String,
    pub directory: String,
    /// In a multi-root review the root's folder name (`@<prefix>/` is applied to every path of
    /// the parsed change list before the tree, list and full payloads are built, so tree paths,
    /// docs, focus and narrow anchors all agree). `None` keeps the bare main-root paths.
    pub prefix: Option<String>,
    /// Reference roots fetched alongside the main root (Git/Branch modes; empty in Turn) and
    /// merged into the same parsed change list under their `@<name>/` prefixes.
    pub refs: Vec<RefTarget>,
    pub mode: ChangeMode,
    pub revision: u64,
    pub diff_mode: DiffMode,
    pub expand_mode: ExpandMode,
    pub collapsed: HashSet<String>,
    pub active_path: Option<String>,
    pub find_query: Option<String>,
    pub narrow_open: Vec<String>,
}

/// Scope of a live review diff fetch: lightweight summary metadata or full diff hunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReviewFetchScope {
    SummaryOnly,
    Full,
}

/// Full worker-prepared diff payload, boxed inside [`PreparedDiffPayloads::Full`] so
/// `SummaryOnly` payloads do not carry the stack size of [`PreparedDiffDoc`].
pub struct PreparedFullPayloads {
    pub diffs: PreparedDiffDoc,
    pub narrow: Vec<(String, PreparedDiffDoc)>,
}

/// Whether a worker-prepared review carries only lightweight summary metadata or full diff hunks.
pub enum PreparedDiffPayloads {
    /// Summary-only load: zero `FileDiff`, `DiffDocState`, `PreparedDiff`, or `DiffSyntaxData`
    /// allocations.
    SummaryOnly,
    /// Full diff hydration ready to install onto `SessionReview`.
    Full(Box<PreparedFullPayloads>),
}

pub struct PreparedReview {
    pub payloads: PreparedDiffPayloads,
    pub meta: Vec<Arc<ReviewFileMeta>>,
    pub listed: Vec<String>,
    pub tree: TreeModel<FileNode<Arc<ReviewFileMeta>>>,
    pub folders: Vec<String>,
    pub count: usize,
    pub active_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedVcs {
    pub branch_current: Option<String>,
    pub branch_default: Option<String>,
    pub lacks_provider: bool,
}

pub struct FetchedDiffs {
    pub session_id: String,
    pub directory: String,
    pub server_base: String,
    pub mode: ChangeMode,
    pub revision: u64,
    /// The prepared diff state, or why it couldn't be read.
    pub changes: Result<PreparedReview, WireError>,
    pub branch_current: Option<String>,
    pub branch_default: Option<String>,
    pub no_git: bool,
    /// Each reference root's outcome, in the spec's `refs` order.
    pub refs: Vec<(String, RefFetchState)>,
}

/// The counted rows and the previewable files are different sets: Git returns one `dir/` row
/// for an untracked folder, not every file below it (`review/model.ts`, `untracked: "folders"`).
#[derive(Default)]
pub struct ChangeList {
    pub files: Vec<FileDiff>,
    pub meta: Vec<ReviewFileMeta>,
    pub folders: Vec<String>,
    pub count: usize,
    pub more: bool,
}

impl ChangeList {
    pub fn read(v: Value) -> Self {
        super::diff_json::read_value_rows(&v)
    }

    /// Streams `/api/vcs/diff` or `/api/session/:id/diff` JSON bytes directly into a
    /// [`ChangeList`] without building an intermediate `serde_json::Value` DOM. Unused fields
    /// (such as raw `before`/`after` bodies) are skipped with zero heap allocations, and each
    /// row's decoded patch string is dropped as soon as its [`FileDiff`] is built.
    pub fn read_json_bytes(bytes: &[u8]) -> Result<Self, String> {
        super::diff_json::read_json_bytes(bytes)
    }

    /// Streams `/api/vcs/diff` or `/api/session/:id/diff` JSON bytes into a summary-only
    /// [`ChangeList`] (`files` stays empty): skips `"patch"` string allocation/parsing while
    /// extracting `file`, `status`, `additions`, `deletions`, `folders`, `count`, and `more`
    /// (falling back to zero-allocation raw-slice `+`/`-` counting when explicit counts are omitted).
    pub fn read_json_bytes_summary_only(bytes: &[u8]) -> Result<Self, String> {
        super::diff_json::read_json_bytes_summary_only(bytes)
    }
}

/// Depth-first file order with directories before sibling files (`review/kinds.ts::sortReviewPaths`).
pub fn sort_review_paths(paths: &[String]) -> Vec<String> {
    opencode_search::file_rank::sort_review_paths_with(paths, rune::text::compare_names)
}

/// Depth-first input indices matching [`sort_review_paths`] for borrowed path slices.
pub(super) fn sort_review_indices<'a>(
    paths: impl ExactSizeIterator<Item = &'a str> + Clone,
) -> Vec<usize> {
    opencode_search::file_rank::sort_normalized_review_indices(paths, rune::text::compare_names)
}

pub(super) fn parse_diff_fields(raw_file: &str, status_str: &str, patch: &str) -> Option<FileDiff> {
    let file = normalize_path(raw_file);
    if file.is_empty() {
        return None;
    }
    // Strip ANSI escapes (e.g. `color.ui=always` / `color.diff=always`) before bare-hunk and
    // full-context header checks; `strip_ansi` borrows without allocating when no ESC is present,
    // and passing the cleaned slice avoids a second allocation inside `parse` / `parse_folded`.
    let clean = strip_ansi(patch);
    let patch: &str = &clean;
    let trimmed = patch.trim_start();
    let fold_full = full_context_header(patch);
    let parse_one = |p: &str| {
        if fold_full {
            parse_folded(p, REVIEW_CONTEXT)
        } else {
            parse(p)
        }
        .into_iter()
        .next()
    };
    let parsed = if trimmed.starts_with("@@ ") {
        let old_hdr = if status_str == "added" { Cow::Borrowed("/dev/null") } else { Cow::Owned(format!("a/{file}")) };
        let new_hdr = if status_str == "deleted" { Cow::Borrowed("/dev/null") } else { Cow::Owned(format!("b/{file}")) };
        let full = format!("--- {old_hdr}\n+++ {new_hdr}\n{trimmed}");
        parse_one(&full)
    } else {
        // Any file header rune-kit reads: git's, or the `Index:` and `===` lines jsdiff writes
        // before its `---`/`+++` (the server's hg and capped patches, a tool's edit).
        parse_one(patch)
    };

    if let Some(mut fd) = parsed {
        match status_str {
            "added" => {
                fd.old_path = None;
                fd.new_path = Some(file);
                fd.status = FileStatus::Added;
            }
            "deleted" => {
                fd.old_path = Some(file);
                fd.new_path = None;
                fd.status = FileStatus::Deleted;
            }
            _ => {
                if fd.new_path.is_none() && fd.old_path.is_none() {
                    fd.old_path = Some(file.clone());
                    fd.new_path = Some(file);
                }
            }
        }
        return Some(fd);
    }

    let (old_p, new_p) = match status_str {
        "added" => (None, Some(file)),
        "deleted" => (Some(file), None),
        _ => (Some(file.clone()), Some(file)),
    };
    Some(FileDiff::between(old_p, new_p, "", ""))
}

/// Parses one `FileDiff.Info` JSON entry from `/api/vcs/diff` or `/api/session/:id/diff`.
pub fn parse_diff_entry(v: &Value) -> Option<FileDiff> {
    let raw_file = v["file"].as_str()?;
    let status_str = v["status"].as_str().unwrap_or("modified");
    let patch = v["patch"].as_str().unwrap_or("");
    parse_diff_fields(raw_file, status_str, patch)
}

/// Unchanged lines kept around each change when a whole-file patch folds, as Desktop's review
/// splits one (`hunkContext` in session-ui's `session-diff.ts`).
const REVIEW_CONTEXT: u32 = 4;

/// Whether the patch comes from a producer that writes full context (a git header, or jsdiff's
/// `---`/`+++` lines ending in a tab), so a single hunk from its first line is the whole file:
/// Desktop's `completePatch` test. Expects ANSI escapes to be stripped by the caller.
fn full_context_header(patch: &str) -> bool {
    let header = patch.find("\n@@ ").map_or(patch, |i| &patch[..i]);
    let tabbed = |l: &str, p: &str| l.starts_with(p) && l.trim_end_matches('\r').ends_with('\t');
    header.trim_start().starts_with("diff --git ")
        || header.lines().zip(header.lines().skip(1)).any(|(a, b)| tabbed(a, "--- ") && tabbed(b, "+++ "))
}

pub fn parse_diff_list(v: &Value) -> (Vec<FileDiff>, Vec<ReviewFileMeta>) {
    let list = super::diff_json::read_value_rows(v);
    (list.files, list.meta)
}

/// The changed files' paths in the order the server listed them (newest change first).
pub fn listed_paths(v: &Value) -> Vec<String> {
    let items = v["data"].as_array().or_else(|| v.as_array()).map_or(&[][..], Vec::as_slice);
    items
        .iter()
        .filter_map(|i| i["file"].as_str())
        .map(normalize_path)
        .filter(|p| !p.is_empty())
        .collect()
}

/// Builds the change tree with every folder open except those in `collapsed`, so a refetch keeps
/// the folders the user closed (`collapsed_folders` of the old tree).
pub fn build_change_tree(
    metas: &[Arc<ReviewFileMeta>],
    collapsed: &HashSet<String>,
) -> TreeModel<FileNode<Arc<ReviewFileMeta>>> {
    let mut tree = FileTree::new()
        .compact_folders(false)
        .build(metas.iter().map(|m| (m.path.as_str(), Arc::clone(m))));
    tree.expand_all();
    for id in collapsed {
        tree.set_expanded(id, false);
    }
    name_roots(&mut tree);
    if let Some(first) = metas.first() {
        tree.select(&first.path);
    }
    tree
}

/// Shows root folder rows (`@<root>` ids) by their bare root name; the node id keeps the `@`
/// path for tree operations (expand, select, focus). Call after `insert_folder_nodes` too, which
/// adds folder-only roots (`@consul` placeholder rows) that the metas never created.
pub fn name_roots(tree: &mut TreeModel<FileNode<Arc<ReviewFileMeta>>>) {
    let roots: Vec<String> = tree.children(None).filter(|id| id.starts_with('@')).map(str::to_owned).collect();
    for id in roots {
        let name = id.trim_start_matches('@').to_owned();
        if !name.contains('/') && let Some(node) = tree.get_mut(&id) {
            node.name = name;
        }
    }
}

/// Prefixes every path of `parsed` (metas, diff file sides, untracked folder placeholders) with
/// `@<prefix>/` through the kit format.
fn prefix_change_list(parsed: &mut ChangeList, prefix: &str) {
    let join = |path: &str| opencode_kit::references::format_reference_path(prefix, path);
    for meta in &mut parsed.meta {
        meta.path = join(&meta.path);
    }
    for file in &mut parsed.files {
        if let Some(path) = &file.old_path {
            file.old_path = Some(join(path));
        }
        if let Some(path) = &file.new_path {
            file.new_path = Some(join(path));
        }
    }
    for folder in &mut parsed.folders {
        *folder = join(folder);
    }
}

/// Appends `other`'s already-prefixed `ChangeList` after `main`'s: metas re-indexed so their
/// `listed` order follows the main root's, files and folder placeholders appended, counts summed.
fn merge_change_list(main: &mut ChangeList, mut other: ChangeList) {
    let base = main.meta.iter().map(|m| m.listed).max().map_or(0, |m| m + 1);
    for (index, mut meta) in other.meta.drain(..).enumerate() {
        meta.listed = base + index;
        main.meta.push(meta);
    }
    main.files.append(&mut other.files);
    main.folders.append(&mut other.folders);
    main.count += other.count;
}

/// Reads one review change list (main root or a reference root) at `url` in `scope`.
async fn fetch_change_list(server: &Server, url: &str, scope: ReviewFetchScope) -> Result<ChangeList, WireError> {
    match scope {
        ReviewFetchScope::SummaryOnly => {
            server.get_json_within_with(url, REVIEW_DIFF_TIMEOUT, ChangeList::read_json_bytes_summary_only).await
        }
        ReviewFetchScope::Full => server.get_json_within_with(url, REVIEW_DIFF_TIMEOUT, ChangeList::read_json_bytes).await,
    }
}

/// Inserts untracked folder placeholders into `tree` and re-sorts folders before sibling files.
pub fn insert_folder_nodes<'a, T>(
    tree: &mut TreeModel<FileNode<T>>,
    folders: impl IntoIterator<Item = &'a str>,
) {
    let mut any = false;
    for path in folders {
        any = true;
        if tree.get(path).is_some() {
            continue;
        }
        let mut parent = None;
        for end in path.match_indices('/').map(|(i, _)| i).chain(std::iter::once(path.len())) {
            let id = &path[..end];
            let name = id.rsplit('/').next().unwrap_or(id);
            tree.insert(
                parent,
                id,
                FileNode { dir: true, path: id.to_owned(), name: name.to_owned(), data: None },
            );
            parent = Some(id);
        }
    }
    if any {
        tree.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| rune::text::compare_names(&a.name, &b.name)));
    }
}

pub fn collapsed_folders<T>(tree: &TreeModel<T>) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut stack: Vec<String> = tree.children(None).map(str::to_owned).collect();
    while let Some(id) = stack.pop() {
        if tree.has_children(&id) {
            if !tree.is_expanded(&id) {
                out.insert(id.clone());
            }
            stack.extend(tree.children(Some(&id)).map(str::to_owned));
        }
    }
    out
}

/// Prepares inline single-file diffs off the UI thread for each open narrow-review path.
pub fn prepare_narrow_paths(paths: &[String], files: &[FileDiff]) -> Vec<(String, PreparedDiffDoc)> {
    paths
        .iter()
        .filter_map(|path| {
            files
                .iter()
                .find(|f| f.path() == path)
                .map(|f| (path.clone(), DiffDocState::inline_prepared(f.clone())))
        })
        .collect()
}

/// Prepares one single-file inline narrow diff reusing an already-extracted `Side::New` `Arc<str>`
/// from the main review `DiffSyntaxData` when available, preserving expandable context (`Sources`
/// / `attached_texts`) and exact `sole_side` metrics without duplicating the full-file string body.
pub fn inline_prepared_sharing_text(file: FileDiff, shared: Option<Arc<str>>) -> PreparedDiffDoc {
    let Some(shared) = shared else {
        return DiffDocState::inline_prepared(file);
    };
    let mut syntax = crate::diff::highlight::DiffSyntaxData::empty();
    syntax.attach_prepared_single(Arc::clone(&shared));
    let mut prepared = rune_kit::diff::PreparedDiff::with_options(
        vec![file],
        DiffMode::Unified,
        true,
        None,
    )
    .with_attached_texts(std::iter::once((0, shared)));
    prepared.strip_sources();
    syntax.prewarm(prepared.files(), None);
    PreparedDiffDoc {
        prepared,
        expand_mode: ExpandMode::Collapse,
        hide_file_headers: true,
        syntax,
        find_query: None,
    }
}

/// Reads branch metadata and provider presence for `directory` (`/api/vcs`), independent of
/// `/api/vcs/diff` so review diffs never wait on VCS metadata (`packages/client/src/solid/data.ts:1596`,
/// `packages/gui-plugins/src/review/model.ts:183, 241-253`).
pub async fn fetch_live_vcs(server: &Server, directory: &str) -> Option<FetchedVcs> {
    if directory.is_empty() {
        return None;
    }
    let loc = format!("location%5Bdirectory%5D={}", encode_uri_component(directory));
    let vcs = server
        .get_json_with(&format!("/api/vcs?{loc}"), opencode_kit::project::VcsHeadInfo::parse_json_bytes)
        .await
        .ok()?;
    let (branch_current, branch_default, provider) = (vcs.branch_current, vcs.branch_default, vcs.provider);
    // Before the server's first read of the repository `/api/vcs` has neither: the project list
    // or resolved `/api/location` `project.vcs` says whether the folder (including a cold Git
    // worktree outside `project.canonical`) has version control
    // (`packages/gui-plugins/src/review/model.ts:229-231`).
    let scope = server.project_scope();
    let cached_vcs = opencode_kit::project::with_project_scope(scope, || {
        opencode_kit::project::directory_vcs(directory)
    });
    let known_vcs = match cached_vcs {
        Some(v) => Some(v),
        None if provider.is_some() || branch_current.is_some() => Some(true),
        None => {
            // Never hold `with_project_scope` across `server.get_json_with`, which awaits on `wasm32`.
            server
                .get_json_with(&format!("/api/location?{loc}"), opencode_kit::project::parse_location_vcs_bytes)
                .await
                .ok()
                .map(|loc_vcs| opencode_kit::project::with_project_scope(scope, || {
                    let has_vcs = loc_vcs.vcs.as_deref().is_some_and(|v| !v.is_empty())
                        || loc_vcs
                            .canonical
                            .as_deref()
                            .and_then(opencode_kit::project::directory_vcs)
                            .unwrap_or(false)
                        || loc_vcs
                            .id
                            .as_deref()
                            .is_some_and(opencode_kit::project::project_git);
                    opencode_kit::project::record_directory_vcs(directory, has_vcs);
                    has_vcs
                }))
        }
    };
    let lacks_provider = provider.is_none()
        && branch_current.is_none()
        && known_vcs != Some(true);
    Some(FetchedVcs { branch_current, branch_default, lacks_provider })
}

/// Matches `REVIEW_DIFF_TIMEOUT_MS = 30_000` (`packages/gui-plugins/src/review/model.ts`).
const REVIEW_DIFF_TIMEOUT: Duration = Duration::from_secs(30);

/// Explicit full-file unified diff context requested from `/api/vcs/diff` and
/// `/api/session/:id/diff`. Well below Windows Git's 32-bit `long` `2 * ctxlen` overflow while
/// still producing a single whole-file hunk starting at line 1 so `full_context_header` and
/// `parse_folded` preserve `Sources::Both`, expandable gaps, "Show all lines", and syntax
/// highlighting.
pub const FULL_DIFF_CONTEXT: u32 = 1_000_000;

/// Fetches and prepares only lightweight summary metadata (`meta`, `listed`, `tree`, `folders`,
/// `count`) without decoding patches or allocating `Vec<FileDiff>`, `DiffDocState`,
/// `PreparedDiff`, or `DiffSyntaxData`.
pub async fn fetch_live_summary_only(server: &Server, spec: ReviewFetchSpec) -> FetchedDiffs {
    fetch_live_review(server, spec, ReviewFetchScope::SummaryOnly).await
}

/// Fetches and prepares only the diff list (`/api/vcs/diff` or `/api/session/:id/diff`),
/// without blocking on `/api/vcs` or materializing an intermediate `serde_json::Value` DOM.
pub async fn fetch_live_diff_only(server: &Server, spec: ReviewFetchSpec) -> FetchedDiffs {
    fetch_live_review(server, spec, ReviewFetchScope::Full).await
}

async fn fetch_live_review(server: &Server, spec: ReviewFetchSpec, scope: ReviewFetchScope) -> FetchedDiffs {
    let ctx = match scope {
        ReviewFetchScope::SummaryOnly => 0,
        ReviewFetchScope::Full => FULL_DIFF_CONTEXT,
    };
    let diff_url = |directory: &str| {
        let loc = format!("location%5Bdirectory%5D={}", encode_uri_component(directory));
        match spec.mode {
            ChangeMode::Turn => format!("/api/session/{}/diff?context={ctx}", encode_uri_component(&spec.session_id)),
            ChangeMode::Branch => format!("/api/vcs/diff?{loc}&mode=branch&untracked=folders&context={ctx}"),
            ChangeMode::Git => format!("/api/vcs/diff?{loc}&mode=working&untracked=folders&context={ctx}"),
        }
    };
    let raw_diff = fetch_change_list(server, &diff_url(&spec.directory), scope).await;
    // Reference roots: each is read in the same mode and scope and merged under its `@name/`
    // prefix; a failed reference records its own state and never fails the main root.
    let mut ref_lists = Vec::with_capacity(spec.refs.len());
    let mut ref_states = Vec::with_capacity(spec.refs.len());
    for target in &spec.refs {
        match fetch_change_list(server, &diff_url(&target.directory), scope).await {
            Ok(parsed) => {
                let count = parsed.count;
                // A reference root with no changed files stays out of the diff tree: this is the
                // changes view, and a root holding only untracked-folder placeholders is noise
                // (the main root is always shown).
                if !parsed.meta.is_empty() {
                    ref_lists.push((target.name.clone(), parsed));
                }
                ref_states.push((target.name.clone(), RefFetchState::Ready { count }));
            }
            Err(error) => {
                let why = error.message().unwrap_or("failed").to_owned();
                ref_states.push((target.name.clone(), RefFetchState::Failed { why }));
            }
        }
    }

    let changes = raw_diff.map(|mut parsed| {
        if let Some(prefix) = &spec.prefix {
            prefix_change_list(&mut parsed, prefix);
        }
        for (name, mut ref_parsed) in ref_lists {
            prefix_change_list(&mut ref_parsed, &name);
            merge_change_list(&mut parsed, ref_parsed);
        }
        let meta: Vec<Arc<ReviewFileMeta>> = parsed.meta.into_iter().map(Arc::new).collect();
        let mut by_server: Vec<_> = meta.iter().collect();
        by_server.sort_unstable_by_key(|m| m.listed);
        let listed: Vec<String> = by_server.into_iter().map(|m| m.path.clone()).collect();
        // Only changed files shape the tree: untracked-folder placeholders (`.codegraph/`,
        // whole directory structure rows) stay out of the changes view — `parsed.folders` is
        // still kept on the prepared review for the listings that back folder expansion.
        let mut tree = build_change_tree(&meta, &spec.collapsed);
        name_roots(&mut tree);
        // The main root's folder is always shown, even with no changes, so a multi-root tree
        // keeps its anchor when only the references differ.
        if let Some(prefix) = &spec.prefix {
            let root_id = format!("@{prefix}");
            if tree.get(&root_id).is_none() {
                insert_folder_nodes(&mut tree, [root_id.as_str()]);
                name_roots(&mut tree);
            }
        }
        let active_path = spec
            .active_path
            .filter(|p| tree.get(p).is_some_and(|n| !n.dir))
            .or_else(|| listed.first().cloned());
        if let Some(p) = &active_path {
            tree.select(p);
        }
        let payloads = match scope {
            ReviewFetchScope::SummaryOnly => PreparedDiffPayloads::SummaryOnly,
            ReviewFetchScope::Full => {
                // Clone only the open narrow `FileDiff`s before `diffs` strips `Sources` (cloning
                // `Sources::Both` bumps `Arc<Source>` refcounts without copying file bodies), then
                // share `diffs.syntax`'s extracted `Side::New` `Arc<str>` so narrow accordions
                // preserve expandable context and exact `sole_side` metrics at 1x text RAM.
                let narrow_files: Vec<(String, usize, FileDiff)> = spec
                    .narrow_open
                    .iter()
                    .filter_map(|path| {
                        parsed
                            .files
                            .iter()
                            .enumerate()
                            .find(|(_, f)| f.path() == path)
                            .map(|(idx, f)| (path.clone(), idx, f.clone()))
                    })
                    .collect();
                let deferred_cap = match spec.mode {
                    ChangeMode::Git => crate::diff::highlight::MAX_DEFERRED_FULL_TEXT_BYTES,
                    ChangeMode::Branch | ChangeMode::Turn => crate::diff::highlight::MAX_FULL_TEXT_BYTES,
                };
                let diffs = DiffDocState::prepared_with_deferred_cap(
                    parsed.files,
                    spec.diff_mode,
                    spec.expand_mode,
                    active_path.as_deref(),
                    spec.find_query,
                    deferred_cap,
                );
                let narrow = narrow_files
                    .into_iter()
                    .map(|(path, idx, file)| {
                        let shared = diffs.syntax.source_text(idx).cloned();
                        (path, inline_prepared_sharing_text(file, shared))
                    })
                    .collect();
                PreparedDiffPayloads::Full(Box::new(PreparedFullPayloads { diffs, narrow }))
            }
        };
        PreparedReview {
            payloads,
            meta,
            listed,
            tree,
            folders: parsed.folders,
            count: parsed.count,
            active_path,
        }
    });

    FetchedDiffs {
        session_id: spec.session_id,
        directory: spec.directory,
        server_base: server.base.clone(),
        mode: spec.mode,
        revision: spec.revision,
        changes,
        branch_current: None,
        branch_default: None,
        no_git: false,
        refs: ref_states,
    }
}

pub async fn fetch_live_file_text(server: &Server, directory: &str, path: &str) -> Option<String> {
    let encoded = encode_fs_path(path);
    let url = format!(
        "/api/fs/read/{encoded}?location%5Bdirectory%5D={}",
        encode_uri_component(directory)
    );
    let bytes = server.get_bytes(&url).await.ok()?;
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// A fixture's changes for mode: the parsed files, their facts, the paths as listed, the
/// branches, and the fixture's file texts.
#[allow(clippy::type_complexity)]
pub fn load_fixture_diffs(
    fixture: &Value,
    session_id: &str,
    mode: ChangeMode,
) -> (Vec<FileDiff>, Vec<ReviewFileMeta>, Vec<String>, Option<String>, Option<String>, HashMap<String, String>) {
    let branch_cur = fixture["vcs"]["branch"]["current"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| Some("fix/reconnect-watchdog".to_owned()));
    let branch_def = fixture["vcs"]["branch"]["default"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| Some("main".to_owned()));

    let key = mode.name();
    let diff_val = fixture["diffs"]
        .get(session_id)
        .and_then(|s| s.get(key).or_else(|| s.get("git")))
        .or_else(|| fixture["diffs"].get(key))
        .or_else(|| fixture["diffs"].get("default"));

    let (files, meta) = match diff_val {
        Some(v) => parse_diff_list(v),
        None => (Vec::new(), Vec::new()),
    };
    let listed = diff_val.map(listed_paths).unwrap_or_default();

    let mut texts = HashMap::new();
    if let Some(obj) = fixture["file_contents"].as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                texts.insert(normalize_path(k), s.to_owned());
            }
        }
    }
    (files, meta, listed, branch_cur, branch_def, texts)
}
