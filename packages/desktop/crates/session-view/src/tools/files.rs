//! Edit, Write and Patch, as a group shows them (`CurrentFileToolGroup` over the `patch`
//! renderer): consecutive file tools merge into one card of file rows (`FileAccordionGroup`),
//! a row per path they changed. A row (`accordion-trigger`) reads the file's icon, its muted
//! directory and name, then "Created", "Deleted" or its `+N -M`, and a grabber; pressed, the
//! change opens flush under it. Several changes to one path share a row: one net diff when each
//! starts where the last ended (`patchFileGroups`), else their diffs one after another. Files
//! start shut. With no file known yet, the first tool's title alone.

mod caches;
mod render;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge;

use std::cell::OnceCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

pub(super) use caches::cached_fallback_diff;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) use caches::{counts_cache_bytes, forget_sessions, open_diffs_cache_bytes, rest_trim};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use split_bridge::{
    counts_cache_bytes, fallback_view, forget_sessions, open_diffs_cache_bytes, rest_trim,
    script_changes,
};
use caches::{cached_chained_counts, cached_chained_diff, cached_edit_counts, cached_open_input_diff};

use opencode_ui::virtual_key::with_replaced_key;
use rune::{El, Span, col, el, icon, rich, row, text};
use rune_kit::diff::{FileDiff, LineKind, parse};

use crate::turn_diff::{TurnDiffFile, TurnDiffStatus};

use super::{Call, Ctx, TEXT_CONTEXT};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, UI, UI_MED, readable};

/// A file row's `+N -M` (`DiffChanges`, standard, `diff-changes.css:30-37`): 14 px mono, regular (400), 150% line-height.
const COUNTS: rune::TextStyle = rune::TextStyle::new(14.0, 400.0).mono().lh(21.0);
/// A row's path: 13 px regular at 150% (`accordion-trigger`).
const PATH: rune::TextStyle = UI.lh(19.5);
/// `--radius-lg`: the card's outer corners.
const RADIUS: f32 = 8.0;

/// Whether `c` joins a run of file tools: an edit, write or patch that didn't fail.
pub fn is_file_tool(c: &Call) -> bool {
    *c.status != opencode_kit::model::ToolStatus::Error && matches!(c.name, "edit" | "multiedit" | "write" | "patch" | "apply_patch")
}

/// Whether file tool `c` draws a bordered file card (0 pt vertical overhang) rather than its
/// fallback 28 pt pending trigger (cheap check without computing a diff).
pub fn draws_card(c: &Call) -> bool {
    c.summary().draws_card()
}

/// What a file's row says it did.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Add,
    Update,
    Delete,
}

impl Kind {
    fn from_status(status: Option<opencode_kit::model::FileChangeStatus>) -> Self {
        match status {
            Some(opencode_kit::model::FileChangeStatus::Added) => Self::Add,
            Some(opencode_kit::model::FileChangeStatus::Deleted) => Self::Delete,
            _ => Self::Update,
        }
    }
}

/// One change a call made to a file: its patch (either already borrowed or resolved lazily from
/// `metadata.files[raw_index]` at most once per build), or a lazy `write`/`edit` input diff
/// materialized only when the card opens.
enum Source<'a> {
    Patch(&'a str),
    LazyPatch {
        call: Call<'a>,
        raw_index: usize,
        chainable: bool,
        patch: OnceCell<Option<String>>,
    },
    LazyInput(Call<'a>),
    LazyFile {
        msg: &'a str,
    },
}

impl<'a> Source<'a> {
    fn can_chain(&self) -> bool {
        match self {
            Source::Patch(p) => opencode_kit::model::is_chainable_patch(p),
            Source::LazyPatch { chainable, .. } => *chainable,
            Source::LazyInput(_) | Source::LazyFile { .. } => false,
        }
    }

    fn patch_cow(&self) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Source::Patch(p) => Some(std::borrow::Cow::Borrowed(p)),
            Source::LazyPatch { call, raw_index, patch, .. } => patch
                .get_or_init(|| call.payload.file_patch(*raw_index))
                .as_deref()
                .map(std::borrow::Cow::Borrowed),
            Source::LazyInput(_) | Source::LazyFile { .. } => None,
        }
    }

    fn diff(&self, path: &str, kind: Kind) -> std::rc::Rc<FileDiff> {
        match self {
            Source::Patch(_) | Source::LazyPatch { .. } => match self.patch_cow() {
                Some(p) => {
                    let mut h = rustc_hash::FxHasher::default();
                    (kind as u8, p.as_ref()).hash(&mut h);
                    cached_fallback_diff("patch", h.finish(), path, || {
                        super::diff::parse_patch(path, kind == Kind::Add, kind == Kind::Delete, &p)
                    })
                }
                None => std::rc::Rc::new(FileDiff::from_texts_with_context(path, "", "", TEXT_CONTEXT)),
            },
            Source::LazyInput(call) => cached_open_input_diff(call, path),
            Source::LazyFile { .. } => std::rc::Rc::new(FileDiff::from_texts_with_context(path, "", "", TEXT_CONTEXT)),
        }
    }

    /// The whole file before and after, when the patch holds all of it (Desktop's
    /// `completePatchContents`); only called after [`Self::can_chain`] confirmed full context.
    fn contents(&self) -> Option<(String, String)> {
        let fd = parse(&self.patch_cow()?).into_iter().next()?;
        let [h] = fd.hunks.as_slice() else { return None };
        if h.old_start + u32::from(h.old_count == 0) > 1 || h.new_start + u32::from(h.new_count == 0) > 1 {
            return None;
        }
        let (mut before_cap, mut after_cap) = (0usize, 0usize);
        for l in &h.lines {
            let line_len = l.text.len() + 1;
            if l.kind != LineKind::Added {
                before_cap += line_len;
            }
            if l.kind != LineKind::Removed {
                after_cap += line_len;
            }
        }
        let (mut before, mut after) = (String::with_capacity(before_cap), String::with_capacity(after_cap));
        for l in &h.lines {
            if l.kind != LineKind::Added {
                before.push_str(&l.text);
                before.push('\n');
            }
            if l.kind != LineKind::Removed {
                after.push_str(&l.text);
                after.push('\n');
            }
        }
        Some((before, after))
    }
}

/// One change to a path, as one call reported it.
struct Entry<'a> {
    call: Call<'a>,
    path: &'a str,
    kind: Kind,
    additions: u64,
    deletions: u64,
    source: Source<'a>,
    check_diagnostics: bool,
}

/// A row: a path and every change the run made to it.
struct Item<'a> {
    path: &'a str,
    entries: Vec<Entry<'a>>,
}

impl Item<'_> {
    fn kind(&self) -> Kind {
        match (self.entries.first().map(|e| e.kind), self.entries.last().map(|e| e.kind)) {
            (_, Some(Kind::Delete)) => Kind::Delete,
            (Some(Kind::Add), _) => Kind::Add,
            _ => Kind::Update,
        }
    }

    fn chain_digest(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        self.path.hash(&mut h);
        for e in &self.entries {
            (e.call.id, e.call.summary().metadata_hash, e.additions, e.deletions, e.kind as u8).hash(&mut h);
            match &e.source {
                Source::Patch(p) => (0u8, *p).hash(&mut h),
                Source::LazyPatch { raw_index, .. } => (1u8, *raw_index).hash(&mut h),
                Source::LazyInput(_) => 2u8.hash(&mut h),
                Source::LazyFile { msg } => (3u8, *msg).hash(&mut h),
            }
        }
        h.finish()
    }

    fn can_chain(&self) -> bool {
        self.entries.len() >= 2 && self.entries.iter().all(|e| e.source.can_chain())
    }

    /// Whether this row holds an unresolved `LazyPatch` whose decode is not gated on
    /// `cached_chained_diff` (chain-eligible rows stay lazy until `compute_chained` misses so
    /// cache hits never decompress metadata).
    fn needs_group_patch_prefetch(&self) -> bool {
        self.entries
            .iter()
            .any(|e| matches!(&e.source, Source::LazyPatch { patch, .. } if patch.get().is_none()))
            && !self.can_chain()
    }

    fn prefetch_lazy_patches(&self) {
        if self.entries.len() < 2 {
            return;
        }
        prefetch_lazy_patches(&[self]);
    }

    /// The net diff when each change starts where the one before ended (unmemoized compute).
    fn compute_chained(&self) -> Option<FileDiff> {
        if !self.can_chain() {
            return None;
        }
        self.prefetch_lazy_patches();
        let contents: Vec<(String, String)> = self.entries.iter().map(|e| e.source.contents()).collect::<Option<_>>()?;
        contents.windows(2).all(|w| w[0].1 == w[1].0).then(|| FileDiff::from_texts_with_context(self.path, &contents[0].0, &contents[contents.len() - 1].1, TEXT_CONTEXT))
    }

    /// Memoized net diff for open multi-edit cards, returning a stable `Rc<FileDiff>` so
    /// `diff_cache::prepare` hits Tier-1 `Weak<FileDiff>` without re-diffing or dual-hashing.
    fn chained(&self, session: &str) -> Option<Rc<FileDiff>> {
        if !self.can_chain() {
            return None;
        }
        let digest = self.chain_digest();
        cached_chained_diff(session, self.path, digest, || self.compute_chained())
    }

    fn counts(&self, chained: Option<&FileDiff>) -> (u64, u64) {
        match chained {
            Some(fd) => (fd.additions() as u64, fd.deletions() as u64),
            None => self.entries.iter().fold((0u64, 0u64), |(a, d), e| (a.saturating_add(e.additions), d.saturating_add(e.deletions))),
        }
    }

    fn collapsed_update_counts(&self) -> (u64, u64) {
        if !self.can_chain() {
            return self.counts(None);
        }
        let key = self.chain_digest();
        cached_chained_counts(key, || self.counts(self.compute_chained().as_ref()))
    }

    fn last_lazy_file_msg(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|e| match e.source {
            Source::LazyFile { msg } => Some(msg),
            _ => None,
        })
    }

    fn patch_diffs(&self, chained: Option<Rc<FileDiff>>) -> Vec<Rc<FileDiff>> {
        match chained {
            Some(fd) => vec![fd],
            None => {
                self.prefetch_lazy_patches();
                self.entries
                    .iter()
                    .filter(|e| !matches!(e.source, Source::LazyFile { .. }))
                    .map(|e| e.source.diff(e.path, e.kind))
                    .collect()
            }
        }
    }
}

/// Batches unresolved `LazyPatch` entries that share a `ToolPayload` (2+ slots) across `items` so
/// each payload's compressed metadata is decompressed and streamed once. Singleton groups remain
/// lazy so rows whose patches are never read avoid decompression.
fn prefetch_lazy_patches(items: &[&Item<'_>]) {
    type Slot<'a> = (usize, &'a OnceCell<Option<String>>);
    type Group<'a> = (&'a opencode_kit::model::ToolPayload, Slot<'a>, Vec<Slot<'a>>);
    let mut first: Option<(usize, &opencode_kit::model::ToolPayload, Slot<'_>)> = None;
    let mut groups: rustc_hash::FxHashMap<usize, Group<'_>> = rustc_hash::FxHashMap::default();
    for item in items {
        for entry in &item.entries {
            let Source::LazyPatch { call, raw_index, patch, .. } = &entry.source else { continue };
            if patch.get().is_some() {
                continue;
            }
            // Key by inner `ToolPayload` address (via `summary()` inside its `Arc`) so cloned
            // handles to the same payload batch together without `unsafe`.
            let key = std::ptr::from_ref(call.payload.summary()).addr();
            let slot = (*raw_index, patch);
            if groups.is_empty() {
                match first.take() {
                    None => {
                        first = Some((key, call.payload, slot));
                        continue;
                    }
                    Some((fk, fp, fslot)) => {
                        groups.insert(fk, (fp, fslot, Vec::new()));
                    }
                }
            }
            groups.entry(key).and_modify(|g| g.2.push(slot)).or_insert((call.payload, slot, Vec::new()));
        }
    }
    for (payload, first_slot, rest) in groups.into_values() {
        if rest.is_empty() {
            continue;
        }
        let mut indices = Vec::with_capacity(1 + rest.len());
        indices.push(first_slot.0);
        indices.extend(rest.iter().map(|&(raw_index, _)| raw_index));
        let mut values = payload.file_patches_for(&indices).into_iter();
        if let Some(value) = values.next() {
            first_slot.1.get_or_init(|| value);
        }
        for ((_, patch), value) in rest.into_iter().zip(values) {
            patch.get_or_init(|| value);
        }
    }
}

fn lazy_patch_entry<'a>(c: Call<'a>, f: &'a opencode_kit::model::ToolFileSummary) -> Option<Entry<'a>> {
    if !f.patch_card { return None; }
    Some(Entry {
        call: c, path: &f.file, kind: Kind::from_status(f.status),
        additions: f.additions, deletions: f.deletions,
        source: Source::LazyPatch { call: c, raw_index: f.raw_index, chainable: f.chainable_patch, patch: OnceCell::new() },
        check_diagnostics: true,
    })
}

fn script_entry<'a>(c: Call<'a>, msg: &'a str, f: &'a opencode_kit::model::ToolFileSummary) -> Entry<'a> {
    let source = if f.is_card() {
        Source::LazyPatch { call: c, raw_index: f.raw_index, chainable: f.chainable_patch, patch: OnceCell::new() }
    } else {
        Source::LazyFile { msg }
    };
    Entry {
        call: c, path: &f.file, kind: Kind::from_status(f.status),
        additions: f.additions, deletions: f.deletions,
        source,
        check_diagnostics: false,
    }
}

/// Raw `(path, additions, deletions, chainable)` entries for conservative card height estimation.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn raw_entries<'a>(c: &Call<'a>) -> impl Iterator<Item = (&'a str, u64, u64, bool)> {
    entries(c).into_iter().map(|e| (e.path, e.additions, e.deletions, e.source.can_chain()))
}

/// Raw `(path, additions, deletions, chainable)` entries for conservative card height estimation
/// without adding an eager split-wasm edge into [`entries`] or `caches::cached_edit_counts`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn raw_entries<'a>(c: &Call<'a>) -> impl Iterator<Item = (&'a str, u64, u64, bool)> {
    let sum = c.summary();
    if sum.files_len().is_some_and(|n| n > 0) {
        return sum
            .files()
            .iter()
            .filter(|f| f.patch_card)
            .map(|f| {
                let path: &'a str = &f.file;
                (path, f.additions, f.deletions, f.chainable_patch)
            })
            .collect::<Vec<_>>()
            .into_iter();
    }
    if !sum.input.input_draws_card {
        return Vec::new().into_iter();
    }
    let Some(p) = sum.input.path() else { return Vec::new().into_iter() };
    let counts = if c.name == "write" {
        sum.input.write_lines().map(|lines| (lines, 0))
    } else if matches!(c.name, "edit" | "multiedit") {
        split_bridge::cached_edit_counts(c, p)
    } else {
        None
    };
    counts.map(|(a, d)| (p, a, d, false)).into_iter().collect::<Vec<_>>().into_iter()
}

/// The changes call `c` made: its `metadata.files` (from [`opencode_kit::model::ToolFileSummary`]
/// when available so collapsed file rows never materialize `c.payload.metadata()`), else the edit
/// or write its input describes (caching edit line counts by `input_hash` so pending/running rows
/// never re-parse `c.payload.input()` per frame).
fn entries<'a>(c: &Call<'a>) -> Vec<Entry<'a>> {
    let sum = c.summary();
    if sum.files_len().is_some_and(|n| n > 0) {
        return sum.files().iter().filter_map(|f| lazy_patch_entry(*c, f)).collect();
    }
    if !sum.input.input_draws_card {
        return Vec::new();
    }
    let Some(p) = sum.input.path() else { return Vec::new() };
    let counts = if c.name == "write" {
        sum.input.write_lines().map(|lines| (lines, 0))
    } else if matches!(c.name, "edit" | "multiedit") {
        cached_edit_counts(c, p)
    } else {
        None
    };
    counts
        .map(|(additions, deletions)| Entry {
            call: *c,
            path: p,
            kind: Kind::Update,
            additions,
            deletions,
            source: Source::LazyInput(*c),
            check_diagnostics: true,
        })
        .into_iter()
        .collect()
}

/// One typed `FileDiff.Info` entry, when it is a change (`changedFileDiff`).
fn changed<'a>(c: &Call<'a>, f: &'a TurnDiffFile) -> Option<Entry<'a>> {
    if !f.is_changed() {
        return None;
    }
    let (path, patch) = (f.file.as_deref()?, f.patch()?);
    let (additions, deletions) = (f.additions_count()?, f.deletions_count()?);
    let kind = match f.status? {
        TurnDiffStatus::Added => Kind::Add,
        TurnDiffStatus::Deleted => Kind::Delete,
        TurnDiffStatus::Modified => Kind::Update,
        TurnDiffStatus::Other => return None,
    };
    Some(Entry {
        call: *c,
        path,
        kind,
        additions,
        deletions,
        source: Source::Patch(patch),
        check_diagnostics: true,
    })
}

/// A run of file tools: one stacked accordion card of a row per changed path with shared outer
/// corners and 1 pt overlapped dividers (`accordion.css:15`), open as Timeline detail's Edits say.
/// Intentional Rune choice over official's New timeline separated cards (`timeline-next.css:85`).
pub fn group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call]) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { group_impl(s, p, cx, calls) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::group(s, p, cx, calls) }
}

fn group_impl<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call]) -> El {
    let Some(first) = calls.first() else { return col() };
    let open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    group_entries(s, p, cx, calls.iter().flat_map(entries), render::GroupSpec { first, calls, open, split: (usize::MAX, false), edges: (true, true), group: FileGroup::Tools })
}

/// Consecutive diff-bearing script file changes (`ScriptChangeGroup`, `tool-renderer.tsx:1245`,
/// `opencode#66751`): stacked rows with 1 pt overlapped dividers (`accordion.css:15`), shared
/// outer corners controlled by `edges` `(first_in_card, last_in_card)` so sibling non-diff
/// [`counts_row_summary`] entries join the same card, and per-file disclosure keyed by each path's
/// first change id.
pub(super) fn stacked_script_changes<'a, S: TimelineHost>(
    s: &S, p: &Pal, cx: Ctx, items: &[(Call<'a>, &'a str, &'a opencode_kit::model::ToolFileSummary)], edges: (bool, bool),
    deleted: &std::collections::BTreeSet<&str>,
) -> El {
    let Some((first, _, _)) = items.first() else { return col() };
    let calls: Vec<Call<'a>> = items.iter().map(|(c, _, _)| *c).collect();
    let entries = items.iter().map(|&(c, msg, f)| script_entry(c, msg, f));
    let open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    group_entries(s, p, cx, entries, render::GroupSpec { first, calls: &calls, open, split: (usize::MAX, false), edges, group: FileGroup::Script(deleted) })
}

/// Like [`group`] with each file shut until pressed directly over a borrowed slice of compact
/// typed [`TurnDiffFile`] entries (for `turn_diff`), avoiding `serde_json::Value` retention.
pub fn shut_files<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, call_id: &str, files: &[TurnDiffFile], shown: usize, closing: bool) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { shut_files_impl(s, p, cx, call_id, files, shown, closing) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::shut_files(s, p, cx, call_id, files, shown, closing) }
}

fn shut_files_impl<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, call_id: &str, files: &[TurnDiffFile], shown: usize, closing: bool) -> El {
    if !files.iter().any(TurnDiffFile::is_changed) {
        return col();
    }
    let empty = opencode_kit::model::ToolPayload::default();
    let call = Call::from_payload(call_id, "patch", &opencode_kit::model::ToolStatus::Completed, &empty);
    let single = [call];
    group_entries(s, p, cx, files.iter().filter_map(|f| changed(&call, f)), render::GroupSpec { first: &call, calls: &single, open: false, split: (shown, closing), edges: (true, true), group: FileGroup::Turn })
}

/// Outer-corner and border-overlap shape for one row in a stacked file accordion.
#[derive(Clone, Copy)]
pub(super) struct RowShape {
    pub(super) first: bool,
    pub(super) last: bool,
    pub(super) overlap: bool,
}

#[derive(Clone, Copy)]
enum FileGroup<'a> {
    Tools,
    Script(&'a std::collections::BTreeSet<&'a str>),
    Turn,
}

impl FileGroup<'_> {
    fn action_target(self, item: &Item<'_>) -> Option<crate::ChangedFile> {
        use crate::ChangedFile;
        if item.kind() == Kind::Delete {
            return None;
        }
        match self {
            Self::Turn => Some(ChangedFile::Turn(item.path.to_owned())),
            Self::Script(deleted) if deleted.contains(item.path) => None,
            Self::Tools | Self::Script(_) => Some(ChangedFile::Edit {
                path: item.path.to_owned(),
                call: item.entries.last()?.call.id.to_owned(),
            }),
        }
    }
}

#[inline]
fn group_entries<'a, S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx,
    mut entries: impl Iterator<Item = Entry<'a>>,
    spec: render::GroupSpec<'a, '_>,
) -> El {
    render::group_entries_inner(s, p, cx, &mut entries, spec)
}

fn append_change_summary(out: &mut String, kind: Kind, (add, del): (u64, u64)) {
    let mut push = |part: &str| {
        if !part.is_empty() {
            if !out.is_empty() { out.push(' '); }
            out.push_str(part);
        }
    };
    match kind {
        Kind::Add => push(opencode_i18n::t!("ui.patch.action.created")),
        Kind::Delete => push(opencode_i18n::t!("ui.patch.action.deleted")),
        Kind::Update => {
            if add > 0 { push(&format!("+{add}")); }
            if del > 0 { push(&format!("-{del}")); }
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn file_trigger_face(p: &Pal, shown: &str, row_key: String, open: bool, top: f32, bottom: f32, change: (Kind, (u64, u64)), action_slots: usize) -> El {
    let (name, words) = path_name_and_label(p, shown);
    let mut label = shown.to_owned();
    append_change_summary(&mut label, change.0, change.1);
    let change = change_badge(p, change.0, change.1);
    // `apply-patch-file-info` (`patch.tsx:77-105`, `timeline-next.css:89-105`): the change counts
    // follow the file's name, and the grabber sits 4 pt closer to the right edge so its arrows
    // balance the file icon on the left.
    let info = row()
        .key("info")
        .h_full()
        .gap(8.0)
        .center_y()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(icon(rune_theme_opencode::file_icons::file(name), 16.0).key("icon").color(p.text))
        .child(words)
        .children(change);
    // Keep the action buttons and disclosure separate tab stops. Reserve each 24 pt button and
    // its 6 pt gap beside the grabber without changing the height of a sticky header.
    let marks = row()
        .key("marks")
        .pl(30.0 * action_slots as f32)
        .h_full()
        .center_y()
        .child(icon(&rune_theme_opencode::icons::CHEVRON_GRABBER_VERTICAL, 16.0).key("grabber").mr(-4.0).color(p.text));
    // The row eases its hover in and out over 0.15 s (`accordion.css`: `transition:
    // background-color 0.15s ease`).
    row()
        .key(row_key)
        .role("button")
        .label(label)
        .expanded(open)
        .w_full()
        .h(32.0)
        .px(12.0)
        .gap(20.0)
        .center_y()
        .focus_default(p)
        .fill(p.bg_base)
        // Half the usual hover overlay, so the header only hints that it toggles (`timeline-next.css:116-117`).
        .hover(p.hover.alpha(p.hover.a * 0.5))
        .border(1.0, p.border)
        .border_layout()
        .corners([top, top, bottom, bottom])
        .instant_changes()
        .hover_group_focus()
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .child(info)
        .child(marks)
}

#[derive(Clone, Copy, Default)]
pub(super) struct TailFoldState {
    pub(super) rising_bottom: bool,
    pub(super) rising_tail: bool,
    pub(super) settling_tail: bool,
    pub(super) feather: f32,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn wrap_file_item(p: &Pal, shown: &str, sticky_key: &str, sticky: f32, show_body: bool, closing: bool, shape: RowShape, trigger: El, view: Option<El>, actions: Option<El>, views: Option<El>, errors: Option<El>, fold: rune::Spring, tail: TailFoldState) -> (El, Option<El>) {
    // Only attach `sticky_top` (and track it for `sticky_fade`) while open or closing; a
    // closed row stays short so `PoseOnly` scrolling is never blocked by a collapsed file card.
    let view_right = if actions.is_some() { 61.0 } else { 31.0 };
    let mut header = row().key("head").w_full().fill(p.bg_base)
        .child(trigger)
        .children(view.map(|button| button.pin(None, Some(4.0), Some(view_right), None)))
        .children(actions.map(|button| button.pin(None, Some(4.0), Some(31.0), None)));
    let mut head_anchor = None;
    if show_body {
        header = header.sticky_top(sticky);
        (head_anchor, header) = crate::recall::track_sticky_header(sticky_key, sticky, header);
    }
    // A key holds no `/`, which separates the parts of a path.
    let mut out = with_replaced_key("item-", shown, b"/\\", b':', |k| col().key(k)).w_full();
    if shape.overlap {
        // Stacked accordion items overlap by 1 pt so adjacent borders stay 1 pt (`accordion.css:15`).
        out = out.mt(-1.0); // motion-check: ok
    }
    out = out.children(head_anchor).child(header);
    if let Some(views) = views {
        let corner = if shape.last && errors.is_none() { RADIUS } else { 0.0 };
        let inner_tail = col().key("tail").w_full();
        let inner_tail = if tail.rising_bottom { inner_tail.ride_bottom(f32::NEG_INFINITY) } else { inner_tail };
        let inner_tail = if tail.settling_tail { inner_tail.instant_changes() } else { inner_tail };
        let body = col().key("body").w_full().child(inner_tail.child(readable(p, views)));
        let top_feather = if tail.rising_tail && !tail.settling_tail { tail.feather } else { 0.0 };
        let section = stacked_section(p, "content", p.layer1, corner, body, corner > 0.0, top_feather)
            .transition(rune::Transition::none());
        let section = if closing { section.inert() } else { section };
        out = out.child(crate::disclosure::body_slot(section, closing));
    }
    // Keep diagnostics as a sibling row in `files-shown` / `files-tail` so they ride smoothly
    // beneath a collapsing diff instead of overlapping it or blocking `fold_hidden_above`.
    let err_row = errors.map(|errors| {
        let err_r = if shape.last { RADIUS } else { 0.0 };
        let err_inner = (err_r - 1.0).max(0.0);
        let errors = if err_inner > 0.0 { errors.corners([0.0, 0.0, err_inner, err_inner]) } else { errors };
        with_replaced_key("err-", shown, b"/\\", b':', |ek| stacked_section(p, ek, p.bg_base, err_r, errors, false, 0.0))
    });
    let fold = if tail.settling_tail { rune::Spring::NONE } else { fold };
    let out = out.fold_glide(fold).fold_feather(0.0);
    (if closing { out.clip_soft(0.0) } else { out }, err_row)
}

// Axis-aligned `clip_soft(0.0)` keeps multi-hundred-line diffs off ancestor `clip_corners`, while
// bottom-most leaf rows round themselves to `corner - 1` so the outer corner area stays transparent
// over highlighted timeline rows (`row_build.rs:119`).
fn stacked_section(p: &Pal, key: &str, fill: rune::Color, corner: f32, body: El, clamp_bottom: bool, top_feather: f32) -> El {
    let mut out = col().key(key).w_full().mt(-1.0).fill(fill).corners([0.0, 0.0, corner, corner]).clip_soft(0.0); // motion-check: ok
    let clip_body = |el: El| if top_feather > 0.0 { el.clip_fade_linear(0.0, top_feather, 0.0, 0.0) } else { el.clip_soft(0.0) };
    if corner > 0.0 {
        let mut inner = clip_body(body);
        let mut border = el().key("border").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .corners([0.0, 0.0, corner, corner]).border(1.0, p.border).a11y_hidden();
        if clamp_bottom {
            out = out.growth_card(0.0, 0.0);
            inner = inner.growth_card(1.0, 0.0);
            border = border.growth_card(0.0, 0.0);
        }
        out = out.padding(1.0).child(inner).child(border);
    } else {
        out = out.border(1.0, p.border).border_layout().child(clip_body(body));
    }
    out
}

fn path_name_and_label<'a>(p: &Pal, shown: &'a str) -> (&'a str, El) {
    let (dir, name) = match shown.rfind(['/', '\\']) {
        Some(at) => (&shown[..=at], &shown[at + 1..]),
        None => ("", shown),
    };
    (name, file_path_label(p, shown, dir, name))
}

/// A file row's path, reading left to right beside its icon: `dir/` muted and `name` bright.
///
/// One head-elided `rich` text element keeps `name` flush against `dir/` and prevents Taffy from
/// shrinking `name` proportionally beside `+N -M` while directory segments remain visible. Root
/// files with no directory fade their trailing edge instead.
fn file_path_label(p: &Pal, shown: &str, dir: &str, name: &str) -> El {
    let label = if dir.is_empty() {
        text(name.to_owned()).font(PATH).color(p.text).truncate_fade()
    } else {
        let spans = if name.is_empty() {
            Vec::new()
        } else {
            vec![Span::new(dir.len(), shown.len()).color(p.text)]
        };
        rich(shown.to_owned(), spans).font(PATH).color(p.muted).truncate_head()
    };
    label.key("name").dir(rune::Direction::Ltr).shrink().min_w(0.0)
}

/// "Created", "Deleted" (13 px medium) or `+N` / `-M`, showing only the side that changed
/// (`[data-component="diff-changes"] [data-empty] { display: none }`, `timeline-next.css:99-101`).
fn change_badge(p: &Pal, kind: Kind, counts: (u64, u64)) -> Option<El> {
    let word = |w: &'static str, c| Some(text(w).key("change").font(UI_MED.lh(19.5)).color(c));
    match kind {
        Kind::Add => word(opencode_i18n::t!("ui.patch.action.created"), p.diff.add_icon),
        Kind::Delete => word(opencode_i18n::t!("ui.patch.action.deleted"), p.diff.del_icon),
        Kind::Update => {
            let (a, d) = counts;
            (a > 0 || d > 0).then(|| {
                row()
                    .key("change")
                    .dir(rune::Direction::Ltr)
                    .gap(8.0)
                    .center_y()
                    .children((a > 0).then(|| rune::el::text_fmt(format_args!("+{a}")).dir(rune::Direction::Ltr).font(COUNTS).color(p.diff.add_text)))
                    .children((d > 0).then(|| rune::el::text_fmt(format_args!("-{d}")).dir(rune::Direction::Ltr).font(COUNTS).color(p.diff.del_text)))
            })
        }
    }
}

/// A script's change without a diff to show (`ScriptChanges`' `file-counts`, `timeline-next.css:54-65`,
/// `opencode#67341`): 32 pt bordered row matching the file accordion header without a chevron,
/// stacking into the same card via `shape` with `+N -M` / "Created" / "Deleted" beside the name.
pub(super) fn counts_row_summary<S: TimelineHost>(
    s: &S, p: &Pal, cx: Ctx, key: String, file: &opencode_kit::model::ToolFileSummary, shape: RowShape,
) -> El {
    let shown = super::session_relative(s, cx.session, &file.file);
    let (name, words) = path_name_and_label(p, shown);
    // Intentionally match `file_item`'s 13 px medium sans "Created"/"Deleted" badge rather than
    // official `ScriptChangeCounts` (`tool-renderer.tsx:1312-1320`), which reused the 14 px mono
    // `diff-changes-*` classes for the words and mismatched adjacent diff rows in the same card.
    let change = change_badge(p, Kind::from_status(file.status), (file.additions, file.deletions));
    let (top, bottom) = (if shape.first { RADIUS } else { 0.0 }, if shape.last { RADIUS } else { 0.0 });
    let out = row()
        .key(key).w_full().h(32.0).px(12.0).gap(8.0).center_y()
        .corners([top, top, bottom, bottom]).fill(p.bg_base).border(1.0, p.border).border_layout()
        .role("group").label(shown.to_owned())
        .child(icon(rune_theme_opencode::file_icons::file(name), 16.0).key("icon").color(p.text).a11y_hidden())
        .child(words)
        .children(change);
    if shape.overlap { out.mt(-1.0) } else { out } // motion-check: ok
}


/// A file's errors after the change (severity 1, the first three), as Desktop's
/// `DiagnosticsDisplay` lists them (`[data-component="diagnostics"]`): 13/19.5 mono in
/// `state-fg-danger` on `state-bg-danger`, 8 by 12 in (the enclosing `errors` frame already
/// paints the 1 pt `border-base` top edge overlapping the header or diff above).
fn diagnostics(p: &Pal, diags: &[opencode_kit::model::ToolDiagnosticSummary], file: &str) -> Option<El> {
    let mut iter = diags.iter().filter(|d| d.file.as_ref() == file).take(3).peekable();
    iter.peek()?;
    let font = rune::TextStyle::new(13.0, 400.0).mono().lh(19.5);
    let label = rune::TextStyle::new(13.0, 530.0).mono().lh(19.5).tracking(-0.5);
    let mut box_ = with_replaced_key("diagnostics-", file, b"/\\", b':', |k| col().key(k))
        .w_full()
        .gap(4.0)
        .px(12.0)
        .py(8.0)
        .fill(p.danger_bg);
    for d in iter {
        box_ = box_.child(
            row().w_full().gap(6.0)
                .child(text("ERROR").font(label).color(p.danger))
                .child(rune::el::text_fmt(format_args!("[{}:{}]", d.line + 1, d.character + 1)).font(font).color(p.danger))
                .child(readable(p, text(d.message.to_string()).font(font).color(p.danger).wrap_anywhere().max_lines(3)).shrink().min_w(0.0)),
        );
    }
    Some(box_)
}