//! Edit, Write and Patch, as a group shows them (`CurrentFileToolGroup` over the `patch`
//! renderer): consecutive file tools merge into one card of file rows (`FileAccordionGroup`),
//! a row per path they changed. A row (`accordion-trigger`) reads the file's icon, its muted
//! directory and name, then "Created", "Deleted" or its `+N -M`, and a grabber; pressed, the
//! change opens flush under it. Several changes to one path share a row: one net diff when each
//! starts where the last ended (`patchFileGroups`), else their diffs one after another. Files
//! start shut. With no file known yet, the first tool's title alone.

use std::cell::{OnceCell, RefCell};
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

use rune::{El, Span, col, icon, rich, row, text};
use rune_kit::diff::{FileDiff, parse};

use crate::turn_diff::{TurnDiffFile, TurnDiffStatus};

use super::{Call, Ctx, Display, Press, TEXT_CONTEXT, Trigger, still, sub_key, trigger};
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
        let side = |keep: rune_kit::diff::LineKind| h.lines.iter().filter(|l| l.kind != keep).map(|l| format!("{}\n", l.text)).collect::<String>();
        Some((side(rune_kit::diff::LineKind::Added), side(rune_kit::diff::LineKind::Removed)))
    }
}

type CountsCache = VecDeque<((Box<str>, u64), Option<(u64, u64)>)>;
thread_local! {
    static EDIT_COUNTS: RefCell<CountsCache> = const { RefCell::new(VecDeque::new()) };
    static CHAINED_COUNTS: RefCell<VecDeque<(u64, (u64, u64))>> = const { RefCell::new(VecDeque::new()) };
}

fn cached_edit_counts(c: &Call, path: &str) -> Option<(u64, u64)> {
    let hash = c.summary().input.input_hash;
    super::fifo_cache(&EDIT_COUNTS, 64, |(id, h)| *h == hash && id.as_ref() == c.id, || {
        let inp = c.payload.input();
        let counts = match (inp["oldString"].as_str(), inp["newString"].as_str()) {
            (Some(old), Some(new)) => {
                let fd = FileDiff::from_texts_with_context(path, old, new, TEXT_CONTEXT);
                let (a, d) = (fd.additions() as u64, fd.deletions() as u64);
                (a + d > 0).then_some((a, d))
            }
            _ => None,
        };
        ((c.id.into(), hash), counts)
    })
}

const OPEN_DIFFS_CAP: usize = 8;
const OPEN_DIFFS_MAX_BYTES: usize = 4 << 20;
type OpenDiffKey = (Box<str>, u64, Box<str>);

thread_local! {
    static OPEN_DIFFS: RefCell<VecDeque<(OpenDiffKey, usize, std::rc::Rc<FileDiff>)>> = const { RefCell::new(VecDeque::new()) };
    static OPEN_DIFFS_REST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const OPEN_DIFFS_MAINT_CAP: usize = 2;
const OPEN_DIFFS_MAINT_BYTES: usize = 512 << 10;

fn rest_open_diffs() { rest_trim(true); }

pub(super) fn rest_trim(full_rest: bool) {
    super::byte_lru_rest_trim(&OPEN_DIFFS, full_rest, OPEN_DIFFS_MAINT_CAP, OPEN_DIFFS_MAINT_BYTES);
    if full_rest {
        EDIT_COUNTS.with(|c| if let Ok(mut v) = c.try_borrow_mut() { v.clear(); v.shrink_to_fit(); });
        CHAINED_COUNTS.with(|c| if let Ok(mut v) = c.try_borrow_mut() { v.clear(); v.shrink_to_fit(); });
    }
}

pub(super) fn counts_cache_bytes() -> usize {
    let edit = EDIT_COUNTS.with(|c| c.try_borrow().map_or(0, |v| {
        v.iter().fold(v.capacity().saturating_mul(std::mem::size_of::<((Box<str>, u64), Option<(u64, u64)>)>()), |a, ((id, _), _)| a.saturating_add(id.len()))
    }));
    let chained = CHAINED_COUNTS.with(|c| c.try_borrow().map_or(0, |v| v.capacity().saturating_mul(std::mem::size_of::<(u64, (u64, u64))>())));
    edit.saturating_add(chained)
}

pub(super) fn open_diffs_cache_bytes() -> usize {
    super::byte_lru_cache_bytes(&OPEN_DIFFS)
}

fn file_diff_bytes(fd: &FileDiff) -> usize {
    let hunks = fd.hunks.iter().fold(0usize, |acc, hk| {
        let lines = hk.lines.iter().fold(0usize, |a, l| {
            a.saturating_add(std::mem::size_of_val(l))
                .saturating_add(l.text.len())
                .saturating_add(l.changes.len().saturating_mul(std::mem::size_of::<std::ops::Range<usize>>()))
        });
        acc.saturating_add(std::mem::size_of_val(hk)).saturating_add(hk.section.len()).saturating_add(lines)
    });
    let side_bytes = |side: rune_kit::diff::Side| {
        fd.text(side).map_or(0, |t| {
            let lines = t.as_bytes().iter().filter(|&&b| b == b'\n').count()
                + usize::from(!t.is_empty() && !t.ends_with('\n'));
            t.len().saturating_add(lines.saturating_mul(std::mem::size_of::<(u32, u32)>()))
        })
    };
    std::mem::size_of_val(fd)
        .saturating_add(hunks)
        .saturating_add(fd.old_path.as_ref().map_or(0, String::len))
        .saturating_add(fd.new_path.as_ref().map_or(0, String::len))
        .saturating_add(side_bytes(rune_kit::diff::Side::Old))
        .saturating_add(side_bytes(rune_kit::diff::Side::New))
}

pub(super) fn cached_fallback_diff(
    tag: &str,
    hash: u64,
    path: &str,
    build: impl FnOnce() -> FileDiff,
) -> std::rc::Rc<FileDiff> {
    super::byte_lru_cache(
        &OPEN_DIFFS,
        &OPEN_DIFFS_REST,
        rest_open_diffs,
        OPEN_DIFFS_CAP,
        OPEN_DIFFS_MAX_BYTES,
        |(id, h, p)| *h == hash && id.as_ref() == tag && p.as_ref() == path,
        || {
            let fd = build();
            let bytes = tag.len().saturating_add(path.len()).saturating_add(file_diff_bytes(&fd));
            ((tag.into(), hash, path.into()), bytes, std::rc::Rc::new(fd))
        },
    )
}

fn cached_open_input_diff(c: &Call, path: &str) -> std::rc::Rc<FileDiff> {
    let hash = c.summary().input.input_hash;
    super::byte_lru_cache(
        &OPEN_DIFFS,
        &OPEN_DIFFS_REST,
        rest_open_diffs,
        OPEN_DIFFS_CAP,
        OPEN_DIFFS_MAX_BYTES,
        |(id, h, p)| *h == hash && id.as_ref() == c.id && p.as_ref() == path,
        || {
            let inp = c.payload.input();
            let (old, new) = if c.name == "write" {
                ("", inp["content"].as_str().unwrap_or(""))
            } else {
                (inp["oldString"].as_str().unwrap_or(""), inp["newString"].as_str().unwrap_or(""))
            };
            let fd = FileDiff::from_texts_with_context(path, old, new, TEXT_CONTEXT);
            let bytes = c.id.len().saturating_add(path.len()).saturating_add(file_diff_bytes(&fd));
            ((c.id.into(), hash, path.into()), bytes, std::rc::Rc::new(fd))
        },
    )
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

    /// The net diff when each change starts where the one before ended.
    fn chained(&self) -> Option<FileDiff> {
        if self.entries.len() < 2 || !self.entries.iter().all(|e| e.source.can_chain()) {
            return None;
        }
        let contents: Vec<(String, String)> = self.entries.iter().map(|e| e.source.contents()).collect::<Option<_>>()?;
        contents.windows(2).all(|w| w[0].1 == w[1].0).then(|| FileDiff::from_texts_with_context(self.path, &contents[0].0, &contents[contents.len() - 1].1, TEXT_CONTEXT))
    }

    fn counts(&self, chained: Option<&FileDiff>) -> (u64, u64) {
        match chained {
            Some(fd) => (fd.additions() as u64, fd.deletions() as u64),
            None => self.entries.iter().fold((0u64, 0u64), |(a, d), e| (a.saturating_add(e.additions), d.saturating_add(e.deletions))),
        }
    }

    fn collapsed_update_counts(&self) -> (u64, u64) {
        if self.entries.len() < 2 || !self.entries.iter().all(|e| e.source.can_chain()) {
            return self.counts(None);
        }
        let mut h = std::hash::DefaultHasher::new();
        self.path.hash(&mut h);
        for e in &self.entries {
            (e.call.id, e.call.summary().metadata_hash, e.additions, e.deletions).hash(&mut h);
        }
        let key = h.finish();
        super::fifo_cache(&CHAINED_COUNTS, 16, |k| *k == key, || (key, self.counts(self.chained().as_ref())))
    }

    fn last_lazy_file_msg(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|e| match e.source {
            Source::LazyFile { msg } => Some(msg),
            _ => None,
        })
    }

    fn patch_diffs(&self, chained: Option<FileDiff>) -> Vec<std::rc::Rc<FileDiff>> {
        match chained {
            Some(fd) => vec![std::rc::Rc::new(fd)],
            None => self
                .entries
                .iter()
                .filter(|e| !matches!(e.source, Source::LazyFile { .. }))
                .map(|e| e.source.diff(e.path, e.kind))
                .collect(),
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
pub(super) fn raw_entries<'a>(c: &Call<'a>) -> impl Iterator<Item = (&'a str, u64, u64, bool)> {
    entries(c).into_iter().map(|e| (e.path, e.additions, e.deletions, e.source.can_chain()))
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
    let (path, patch) = (f.file.as_deref()?, f.patch.as_deref()?);
    let (additions, deletions) = (f.additions_count()?, f.deletions_count()?);
    let kind = match f.status? {
        TurnDiffStatus::Added => Kind::Add,
        TurnDiffStatus::Deleted => Kind::Delete,
        TurnDiffStatus::Modified => Kind::Update,
        TurnDiffStatus::Other => return None,
    };
    (additions > 0 || deletions > 0).then_some(Entry {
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
    let Some(first) = calls.first() else { return col() };
    let open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    group_entries(s, p, cx, first, calls, calls.iter().flat_map(entries), open, (usize::MAX, false), (true, true), false)
}

/// Consecutive diff-bearing script file changes (`ScriptChangeGroup`, `tool-renderer.tsx:1245`,
/// `opencode#66751`): stacked rows with 1 pt overlapped dividers (`accordion.css:15`), shared
/// outer corners controlled by `edges` `(first_in_card, last_in_card)` so sibling non-diff
/// [`counts_row_summary`] entries join the same card, and per-file disclosure keyed by each path's
/// first change id.
pub(super) fn stacked_script_changes<'a, S: TimelineHost>(
    s: &S, p: &Pal, cx: Ctx, items: &[(Call<'a>, &'a str, &'a opencode_kit::model::ToolFileSummary)], edges: (bool, bool),
) -> El {
    let Some((first, _, _)) = items.first() else { return col() };
    let calls: Vec<Call<'a>> = items.iter().map(|(c, _, _)| *c).collect();
    let entries = items.iter().map(|&(c, msg, f)| script_entry(c, msg, f));
    let open = s.timeline_detail().expanded(crate::detail::Category::Edit);
    group_entries(s, p, cx, first, &calls, entries, open, (usize::MAX, false), edges, true)
}

/// Like [`group`] with each file shut until pressed directly over a borrowed slice of compact
/// typed [`TurnDiffFile`] entries (for `turn_diff`), avoiding `serde_json::Value` retention.
pub fn shut_files<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, call_id: &str, files: &[TurnDiffFile], shown: usize, closing: bool) -> El {
    let empty = opencode_kit::model::ToolPayload::default();
    let call = Call::from_payload(call_id, "patch", &opencode_kit::model::ToolStatus::Completed, &empty);
    let single = [call];
    group_entries(s, p, cx, &call, &single, files.iter().filter_map(|f| changed(&call, f)), false, (shown, closing), (true, true), false)
}

/// Outer-corner and border-overlap shape for one row in a stacked file accordion.
#[derive(Clone, Copy)]
pub(super) struct RowShape {
    pub(super) first: bool,
    pub(super) last: bool,
    pub(super) overlap: bool,
}

#[allow(clippy::too_many_arguments)]
fn group_entries<'a, S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx,
    first: &Call<'a>,
    calls: &[Call<'a>],
    entries: impl Iterator<Item = Entry<'a>>,
    open: bool,
    split: (usize, bool),
    edges: (bool, bool),
    per_item_key: bool,
) -> El {
    let mut items: Vec<Item<'a>> = Vec::new();
    for e in entries {
        match items.iter_mut().find(|i| i.path == e.path) {
            Some(i) => i.entries.push(e),
            None => items.push(Item { path: e.path, entries: vec![e] }),
        }
    }
    if items.is_empty() {
        // Nothing changed yet: the first tool's title alone, its file count to come.
        let title = match first.name {
            "edit" | "multiedit" => opencode_i18n::t!("ui.messagePart.title.edit"),
            "write" => opencode_i18n::t!("ui.messagePart.title.write"),
            _ => opencode_i18n::t!("ui.tool.patch"),
        };
        let pending = calls.iter().find(|c| super::busy(c.status, cx.live)).unwrap_or(first);
        let d = Display::of(s, cx, pending, false);
        return still(trigger(s, p, cx, first, d, Trigger { title: title.into(), ..Default::default() }, Press::None, None));
    }
    // Consecutive file changes share one stacked accordion card with shared outer corners and
    // 1 pt overlapped dividers (`accordion.css:15`).
    let len = items.len();
    let (shown, closing) = split;
    let shown = shown.min(len);
    let mut visible = col().key("files-shown").w_full();
    let mut tail = col().key("files-tail").w_full();
    let mut has_tail = false;
    let mut keyed: Vec<&str> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let owner = item.entries[0].call;
        // The first row a call shows carries its key, so opening the call from the host keeps it in view.
        let row_key = if keyed.contains(&owner.id) { format!("file-{}-{i}", first.id) } else { format!("tool-{}", owner.id) };
        keyed.push(owner.id);
        // In a script patch group, each file opens by the id of its first change so a later
        // change to the same file keeps the row's disclosure state (`tool-renderer.tsx:1268`).
        let disc_group = if per_item_key { owner.id } else { first.id };
        let shape = RowShape {
            first: i == 0 && edges.0,
            last: (i + 1 == len && edges.1) || (closing && i + 1 == shown),
            overlap: i > 0 || !edges.0,
        };
        let file = file_item(s, p, cx, disc_group, item, row_key, open, shape);
        if i < shown {
            visible = visible.child(file);
        } else {
            tail = tail.child(file);
            has_tail = true;
        }
    }
    // Outer column has no flex gap before `body_slot`, so a zero-height closing tail never
    // leaves an extra gap that would jolt away when `Shutting` expires.
    let mut card = col().key("files").w_full().child(visible);
    if has_tail {
        card = card.child(crate::disclosure::body_slot(tail, closing));
    }
    card
}

/// One row inside a stacked file accordion, and under it the change while open, and the file's
/// errors.
#[allow(clippy::too_many_arguments)]
fn file_item<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, group: &str, item: &Item, row_key: String, default_open: bool, shape: RowShape) -> El {
    let shown = super::session_relative(s, cx.session, item.path);
    let k = sub_key(group, format!("file:{shown}"));
    // Until pressed, `default_open` decides: Timeline detail's Edits, or shut in Changed files.
    let open = crate::disclosure::is_open(s, &k, default_open);
    let first_entry = &item.entries[0];
    let owner = first_entry.call;
    let owner_sum = owner.summary();
    let diag_file = owner_sum.input.path().unwrap_or(item.path);
    let errors = first_entry
        .check_diagnostics
        .then(|| diagnostics(p, owner_sum.diagnostics(), diag_file))
        .flatten();
    // The card's bottom corners round whichever section ends it: the errors, the change or the row.
    let end = errors.is_none();
    let top = if shape.first { RADIUS } else { 0.0 };
    let bottom = if shape.last && end && !open { RADIUS } else { 0.0 };
    let (name, words) = path_name_and_label(p, shown);
    let kind = item.kind();
    let (chained, counts) = if open {
        let ch = item.chained();
        let cnt = if kind == Kind::Update { item.counts(ch.as_ref()) } else { (0, 0) };
        (ch, cnt)
    } else {
        (None, if kind == Kind::Update { item.collapsed_update_counts() } else { (0, 0) })
    };
    let change = change_badge(p, kind, counts);
    // File diffs open and close without animating their parent group's fold glide
    // (`packages/session-ui/src/timeline-next/tools/patch.tsx` `FileAccordionItem`,
    // `packages/ui/src/data-display/accordion/accordion.css`).
    let on_toggle = {
        let (key, hold) = (k.clone(), row_key.clone());
        let gap_card_prefix = super::diff::card_gap_prefix(cx.session, &k);
        let lazy_load = item.last_lazy_file_msg().map(|m| (cx.session.to_owned(), m.to_owned(), item.path.to_owned()));
        move |s: &mut S, tx: &mut rune::Tx| {
            let opening = !crate::disclosure::is_open(s, &key, default_open);
            crate::disclosure::set_instant::<S>(key.clone(), default_open, hold.clone())(s, tx);
            if !opening {
                s.expanded_mut().retain(|gk| !super::diff::matches_card_gap(gk, &gap_card_prefix));
            }
            if let Some((session, msg, path)) = &lazy_load {
                if opening {
                    if matches!(
                        s.script_file_fallback(session, msg, path, false),
                        crate::ScriptFileFallback::Unloaded
                            | crate::ScriptFileFallback::Missing
                            | crate::ScriptFileFallback::Failed
                    ) {
                        s.load_script_file(session, path);
                    }
                } else {
                    s.unpin_script_file(session, path);
                }
            }
        }
    };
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
    let marks = row()
        .key("marks")
        .h_full()
        .center_y()
        .child(icon(&rune_theme_opencode::icons::CHEVRON_GRABBER_VERTICAL, 16.0).key("grabber").mr(-4.0).color(p.text));
    // The row eases its hover in and out over 0.15 s (`accordion.css`: `transition:
    // background-color 0.15s ease`).
    let trigger = row()
        .key(row_key.clone())
        .role("button")
        .label(shown.to_owned())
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
        .hover_group_focus()
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .on_press(on_toggle)
        .child(info)
        .child(marks);
    // The row sticks over its change as the timeline scrolls, under an open group's label
    // (`sticky-accordion-header`, `message-part.css:1330-1332`), until the change's end takes it
    // away. Square and on `bg-base` behind the row (`[data-scope="apply-patch"]
    // [data-slot="accordion-header"]`), so the lines scrolling under it don't show at its
    // rounded corners.
    // Only attach `sticky_top` when the item has content below the header; a closed row has
    // height equal to `header` so it can never stick, and omitting `sticky` keeps it `PaintKeep`-clean.
    let mut header = row().key("head").w_full().fill(p.bg_base);
    if open || errors.is_some() {
        header = header.sticky_top(cx.sticky);
    }
    let header = header.child(trigger);
    // A key holds no `/`, which separates the parts of a path.
    let mut out = col().key(format!("item-{}", shown.replace(['/', '\\'], ":"))).w_full();
    if shape.overlap {
        // Stacked accordion items overlap by 1 pt so adjacent borders stay 1 pt (`accordion.css:15`).
        out = out.mt(-1.0);
    }
    out = out.child(header);
    if open {
        let corner = if shape.last && end { RADIUS } else { 0.0 };
        let diffs = item.patch_diffs(chained);
        let has_patches = !diffs.is_empty();
        let diff_count = diffs.len();
        let plain_add = kind == Kind::Add;
        let mut views = col()
            .key("views")
            .w_full()
            .children(diffs.into_iter().enumerate().map(|(di, fd)| {
                let mut sh = std::collections::hash_map::DefaultHasher::new();
                (s.timeline_frame(), cx.session, &k, di).hash(&mut sh);
                let gap_prefix = super::diff::diff_gap_prefix(cx.session, &k, di);
                super::diff::view::<S>(s, p, fd, plain_add, &gap_prefix, sh.finish())
            }));
        if let Some(msg) = item.last_lazy_file_msg() {
            let fb_kind = if has_patches { Kind::Update } else { kind };
            let mut sh = std::collections::hash_map::DefaultHasher::new();
            (s.timeline_frame(), cx.session, &k, diff_count).hash(&mut sh);
            let fb_prefix = super::diff::fallback_gap_prefix(cx.session, &k);
            views = views.child(super::fallback::view(s, p, cx.session, msg, item.path, fb_kind, (&fb_prefix, sh.finish())));
        }
        // Flush under the row, 1 pt up so a uniform 1 pt border overlaps the header's bottom
        // border cleanly and paints continuous rounded bottom corners (non-uniform `border_sides`
        // with `clip_corners` cuts off curved corners). Inner body clips to `corner - 1` so diff
        // lines stay inside the border without clipping the border stroke. No reveal transition:
        // official mounts the diff directly (`patch.tsx:157-167`, `accordion.css`) without
        // re-animating sibling rows or the enclosing group.
        let body = col().key("body").w_full().child(readable(p, views));
        out = out.child(stacked_section(p, "content", p.layer1, corner, body).transition(rune::Transition::none()));
    }
    if let Some(errors) = errors {
        // An intentional Rune extra: Desktop lists a file's errors under a lone edit or write but
        // never in a group's file card. Here they close the file's part of the card, 1 pt up so a
        // uniform 1 pt border overlaps the row or change above and keeps rounded bottom corners.
        let err_r = if shape.last { RADIUS } else { 0.0 };
        out = out.child(stacked_section(p, "errors", p.bg_base, err_r, errors));
    }
    out
}

fn stacked_section(p: &Pal, key: &'static str, fill: rune::Color, corner: f32, body: El) -> El {
    let inner = (corner - 1.0).max(0.0);
    let body = if inner > 0.0 {
        body.corners([0.0, 0.0, inner, inner]).clip_corners([0.0, 0.0, inner, inner])
    } else {
        body.clip_soft(0.0)
    };
    col()
        .key(key)
        .w_full()
        .mt(-1.0)
        .border(1.0, p.border)
        .border_layout()
        .fill(fill)
        .corners([0.0, 0.0, corner, corner])
        .child(body)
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
                    .children((a > 0).then(|| text(format!("+{a}")).dir(rune::Direction::Ltr).font(COUNTS).color(p.diff.add_text)))
                    .children((d > 0).then(|| text(format!("-{d}")).dir(rune::Direction::Ltr).font(COUNTS).color(p.diff.del_text)))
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
    if shape.overlap { out.mt(-1.0) } else { out }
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
    let mut box_ = col()
        .key(format!("diagnostics-{}", file.replace(['/', '\\'], ":")))
        .w_full()
        .gap(4.0)
        .px(12.0)
        .py(8.0)
        .fill(p.danger_bg);
    for d in iter {
        let at = format!("[{}:{}]", d.line + 1, d.character + 1);
        box_ = box_.child(
            row().w_full().gap(6.0)
                .child(text("ERROR").font(label).color(p.danger))
                .child(text(at).font(font).color(p.danger))
                .child(readable(p, text(d.message.to_string()).font(font).color(p.danger).wrap_anywhere().max_lines(3)).shrink().min_w(0.0)),
        );
    }
    Some(box_)
}