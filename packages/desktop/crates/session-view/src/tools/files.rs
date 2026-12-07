//! Edit, Write and Patch, as a group shows them (`CurrentFileToolGroup` over the `patch`
//! renderer): consecutive file tools merge into one card of file rows (`FileAccordionGroup`),
//! a row per path they changed. A row (`accordion-trigger`) reads the file's icon, its muted
//! directory and name, then "Created", "Deleted" or its `+N -M`, and a grabber; pressed, the
//! change opens flush under it. Several changes to one path share a row: one net diff when each
//! starts where the last ended (`patchFileGroups`), else their diffs one after another. Files
//! start shut. With no file known yet, the first tool's title alone.

use rune::{El, col, icon, row, rule, text};
use rune_kit::diff::{FileDiff, parse};
use serde_json::Value;

use super::{Call, Ctx, Display, Press, TEXT_CONTEXT, Trigger, field, path, still, sub_key, trigger};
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
    if let Some(files) = c.metadata["files"].as_array().filter(|f| !f.is_empty()) {
        return files.iter().any(|f| changed(c, f).is_some());
    }
    if path(c.input).is_none() {
        return false;
    }
    match c.name {
        "edit" | "multiedit" => c.input["oldString"].as_str().zip(c.input["newString"].as_str()).is_some_and(|(o, n)| o != n),
        "write" => field(c.input, "content").is_some(),
        _ => false,
    }
}

/// What a file's row says it did.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Add,
    Update,
    Delete,
}

/// One change a call made to a file: its patch, or the texts before and after (optionally carrying
/// the `FileDiff` already computed to read line counts when `metadata.files` was absent).
enum Source<'a> {
    Patch(&'a str),
    Texts(&'a str, &'a str, std::cell::Cell<Option<FileDiff>>),
}

impl Source<'_> {
    fn diff(&self, path: &str) -> FileDiff {
        match self {
            Source::Patch(p) => parse(p).into_iter().next().unwrap_or_else(|| FileDiff::from_texts_with_context(path, "", "", TEXT_CONTEXT)),
            Source::Texts(old, new, cached) => cached.take().unwrap_or_else(|| FileDiff::from_texts_with_context(path, old, new, TEXT_CONTEXT)),
        }
    }

    /// The whole file before and after, when the patch holds all of it (Desktop's
    /// `completePatchContents`): one hunk from the first line, from a producer that writes
    /// full context (a git diff, or a header ending in a tab).
    fn contents(&self) -> Option<(String, String)> {
        let Source::Patch(p) = self else { return None };
        let full = p.starts_with("diff --git ") || p.lines().any(|l| l.starts_with("--- ") && l.ends_with('\t'));
        let fd = parse(p).into_iter().next().filter(|_| full)?;
        let [h] = fd.hunks.as_slice() else { return None };
        if h.old_start + u32::from(h.old_count == 0) > 1 || h.new_start + u32::from(h.new_count == 0) > 1 {
            return None;
        }
        let side = |keep: rune_kit::diff::LineKind| h.lines.iter().filter(|l| l.kind != keep).map(|l| format!("{}\n", l.text)).collect::<String>();
        Some((side(rune_kit::diff::LineKind::Added), side(rune_kit::diff::LineKind::Removed)))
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
        if self.entries.len() < 2 {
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

    fn diffs(&self, chained: Option<FileDiff>) -> Vec<FileDiff> {
        match chained {
            Some(fd) => vec![fd],
            None => self.entries.iter().map(|e| e.source.diff(e.path)).collect(),
        }
    }
}

/// The changes call `c` made: its `metadata.files`, else the edit or write its input describes.
/// Only retains the fallback `FileDiff` when `keep_diff(path)` is true (the file card is open),
/// so closed file groups never hold all computed diffs live simultaneously.
fn entries<'a>(c: &Call<'a>, keep_diff: &impl Fn(&str) -> bool) -> Vec<Entry<'a>> {
    if let Some(files) = c.metadata["files"].as_array().filter(|f| !f.is_empty()) {
        // Entries that aren't changes show nothing, and still replace what the input says.
        return files.iter().filter_map(|f| changed(c, f)).collect();
    }
    let Some(path) = path(c.input) else { return Vec::new() };
    let entry = |source, additions, deletions| Entry { call: *c, path, kind: Kind::Update, additions, deletions, source };
    match c.name {
        "edit" | "multiedit" => {
            let (Some(old), Some(new)) = (c.input["oldString"].as_str(), c.input["newString"].as_str()) else { return Vec::new() };
            let fd = FileDiff::from_texts_with_context(path, old, new, TEXT_CONTEXT);
            let (a, d) = (fd.additions() as u64, fd.deletions() as u64);
            let cached = keep_diff(path).then_some(fd);
            if a + d == 0 { Vec::new() } else { vec![entry(Source::Texts(old, new, std::cell::Cell::new(cached)), a, d)] }
        }
        "write" => match field(c.input, "content") {
            Some(content) => vec![entry(Source::Texts("", content, std::cell::Cell::new(None)), (content.split('\n').count() - usize::from(content.ends_with('\n'))) as u64, 0)],
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// One of `metadata.files`, when it is a change (`changedFileDiff`).
fn changed<'a>(c: &Call<'a>, f: &'a Value) -> Option<Entry<'a>> {
    let (path, patch) = (f["file"].as_str()?, f["patch"].as_str()?);
    // A count is a whole number of lines: `1.0` counts (`rules::count`).
    let present = |k: &str| f.get(k).filter(|v| v.is_number()).map(crate::activity::rules::count);
    let (additions, deletions) = (present("additions")?, present("deletions")?);
    let kind = match f["status"].as_str()? {
        "added" => Kind::Add,
        "deleted" => Kind::Delete,
        "modified" => Kind::Update,
        _ => return None,
    };
    (additions > 0 || deletions > 0).then_some(Entry { call: *c, path, kind, additions, deletions, source: Source::Patch(patch) })
}

/// A run of file tools: one stacked accordion card of a row per changed path with shared outer
/// corners and 1 pt overlapped dividers (`accordion.css:15`), open as Timeline detail's Edits say.
/// Intentional Rune choice over official's New timeline separated cards (`timeline-next.css:85`).
pub fn group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call]) -> El {
    group_with(s, p, cx, calls, s.timeline_detail().expanded(crate::detail::Category::Edit), (usize::MAX, false), (true, true), false)
}

/// Consecutive diff-bearing script file changes (`ScriptChangeGroup`, `tool-renderer.tsx:1245`,
/// `opencode#66751`): stacked rows with 1 pt overlapped dividers (`accordion.css:15`), shared
/// outer corners controlled by `edges` `(first_in_card, last_in_card)` so sibling non-diff
/// [`counts_row`] entries join the same card, and per-file disclosure keyed by each path's first
/// change id.
pub(super) fn stacked_group_edges<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call], edges: (bool, bool)) -> El {
    group_with(s, p, cx, calls, s.timeline_detail().expanded(crate::detail::Category::Edit), (usize::MAX, false), edges, true)
}

/// [`group`] with each file shut until pressed, whatever Timeline detail says, as Changed files
/// lists them (its `fileOpen` is only what was pressed). Only the first `shown` files lay out;
/// `closing` mounts the rest under a wrapper of no height, so a list springing shut falls from
/// N files to `shown` rather than to none.
pub fn shut_group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, calls: &[Call], shown: usize, closing: bool) -> El {
    group_with(s, p, cx, calls, false, (shown, closing), (true, true), false)
}

/// Like [`shut_group`] directly over a borrowed slice of `FileDiff.Info` JSON objects (for
/// `turn_diff`), avoiding cloning the slice into a synthetic `serde_json::Value` each frame.
pub fn shut_files<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, call_id: &str, files: &[Value], shown: usize, closing: bool) -> El {
    let call = Call {
        id: call_id,
        name: "patch",
        status: &opencode_kit::model::ToolStatus::Completed,
        input: &Value::Null,
        metadata: &Value::Null,
    };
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
fn group_with<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx,
    calls: &[Call],
    open: bool,
    split: (usize, bool),
    edges: (bool, bool),
    per_item_key: bool,
) -> El {
    let Some(first) = calls.first() else { return col() };
    let keep_diff = |key_id: &str, file_path: &str| {
        if !open && s.expanded().none_touched() {
            return false;
        }
        let shown = super::session_relative(s, cx.session, file_path);
        let k = sub_key(key_id, format!("file:{shown}"));
        crate::disclosure::is_open(s, &k, open)
    };
    group_entries(
        s,
        p,
        cx,
        first,
        calls,
        calls.iter().flat_map(|c| {
            let key_id = if per_item_key { c.id } else { first.id };
            entries(c, &|fp| keep_diff(key_id, fp))
        }),
        open,
        split,
        edges,
        per_item_key,
    )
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
    let owner = item.entries[0].call;
    let errors = diagnostics(p, owner.metadata, path(owner.input).unwrap_or(item.path));
    // The card's bottom corners round whichever section ends it: the errors, the change or the row.
    let end = errors.is_none();
    let top = if shape.first { RADIUS } else { 0.0 };
    let bottom = if shape.last && end && !open { RADIUS } else { 0.0 };
    let (dir, name) = match shown.rfind(['/', '\\']) {
        Some(at) => (&shown[..=at], &shown[at + 1..]),
        None => ("", shown),
    };
    // A path reads left to right in any window, beside its icon: `src/util/` keeps its slash
    // last and `format.ts` stays after it.
    let mut words = row().key("name").dir(rune::Direction::Ltr).shrink().min_w(0.0).center_y();
    if !dir.is_empty() {
        words = words.child(text(dir.to_owned()).key("dir").font(PATH).color(p.muted).truncate_head().shrink().min_w(0.0));
    }
    words = words.child(text(name.to_owned()).key("file").font(PATH).color(p.text).truncate_fade().shrink().min_w(0.0));
    let mut chained = if open || item.kind() == Kind::Update { item.chained() } else { None };
    let change = change(p, item, chained.as_ref());
    if !open {
        chained = None;
    }
    // File diffs open and close without animating their parent group's fold glide
    // (`packages/session-ui/src/timeline-next/tools/patch.tsx` `FileAccordionItem`,
    // `packages/ui/src/data-display/accordion/accordion.css`).
    let toggle = || crate::disclosure::set_instant::<S>(k.clone(), default_open, row_key.clone());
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
        .on_press_tx(toggle())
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
        let diffs = item.diffs(chained);
        let plain_add = item.kind() == Kind::Add;
        let views = col().key("views").w_full().children(diffs.into_iter().map(|fd| super::diff::view::<S>(p, fd, plain_add)));
        // Flush under the row, 1 pt up so a uniform 1 pt border overlaps the header's bottom
        // border cleanly and paints continuous rounded bottom corners (non-uniform `border_sides`
        // with `clip_corners` cuts off curved corners). Inner body clips to `corner - 1` so diff
        // lines stay inside the border without clipping the border stroke. No reveal transition:
        // official mounts the diff directly (`patch.tsx:157-167`, `accordion.css`) without
        // re-animating sibling rows or the enclosing group.
        let inner = (corner - 1.0).max(0.0);
        let body = col()
            .key("body")
            .w_full()
            .child(rule(0.5, p.border_muted).key("hairline"))
            .child(readable(p, views));
        let body = if inner > 0.0 {
            body.corners([0.0, 0.0, inner, inner]).clip_corners([0.0, 0.0, inner, inner])
        } else {
            body.clip_soft(0.0)
        };
        let content = col()
            .key("content")
            .w_full()
            .mt(-1.0)
            .border(1.0, p.border)
            .border_layout()
            .fill(p.layer1)
            .corners([0.0, 0.0, corner, corner])
            .transition(rune::Transition::none())
            .child(body);
        out = out.child(content);
    }
    if let Some(errors) = errors {
        // An intentional Rune extra: Desktop lists a file's errors under a lone edit or write but
        // never in a group's file card. Here they close the file's part of the card, 1 pt up so a
        // uniform 1 pt border overlaps the row or change above and keeps rounded bottom corners.
        let err_r = if shape.last { RADIUS } else { 0.0 };
        let inner = (err_r - 1.0).max(0.0);
        let err_inner = if inner > 0.0 {
            errors.corners([0.0, 0.0, inner, inner]).clip_corners([0.0, 0.0, inner, inner])
        } else {
            errors.clip_soft(0.0)
        };
        out = out.child(
            col()
                .key("errors")
                .w_full()
                .mt(-1.0)
                .border(1.0, p.border)
                .border_layout()
                .fill(p.bg_base)
                .corners([0.0, 0.0, err_r, err_r])
                .child(err_inner),
        );
    }
    out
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

fn change(p: &Pal, item: &Item, chained: Option<&FileDiff>) -> Option<El> {
    let kind = item.kind();
    let counts = if kind == Kind::Update { item.counts(chained) } else { (0, 0) };
    change_badge(p, kind, counts)
}

/// A script's change without a diff to show (`ScriptChanges`' `file-counts`, `timeline-next.css:54-65`,
/// `opencode#67341`): 32 pt bordered row matching the file accordion header without a chevron,
/// stacking into the same card via `shape` with `+N -M` / "Created" / "Deleted" beside the name.
pub(super) fn counts_row<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, key: String, file: &Value, shape: RowShape) -> El {
    let path = file["file"].as_str().unwrap_or("");
    let shown = super::session_relative(s, cx.session, path);
    let (dir, name) = match shown.rfind(['/', '\\']) {
        Some(at) => (&shown[..=at], &shown[at + 1..]),
        None => ("", shown),
    };
    let mut words = row().key("name").dir(rune::Direction::Ltr).shrink().min_w(0.0).center_y();
    if !dir.is_empty() {
        words = words.child(text(dir.to_owned()).key("dir").font(PATH).color(p.muted).truncate_head().shrink().min_w(0.0));
    }
    words = words.child(text(name.to_owned()).key("file").font(PATH).color(p.text).truncate_fade().shrink().min_w(0.0));
    // Intentionally match `file_item`'s 13 px medium sans "Created"/"Deleted" badge rather than
    // official `ScriptChangeCounts` (`tool-renderer.tsx:1312-1320`), which reused the 14 px mono
    // `diff-changes-*` classes for the words and mismatched adjacent diff rows in the same card.
    let kind = match file["status"].as_str() {
        Some("added") => Kind::Add,
        Some("deleted") => Kind::Delete,
        _ => Kind::Update,
    };
    let counts = (crate::activity::rules::count(&file["additions"]), crate::activity::rules::count(&file["deletions"]));
    let change = change_badge(p, kind, counts);
    let top = if shape.first { RADIUS } else { 0.0 };
    let bottom = if shape.last { RADIUS } else { 0.0 };
    let mut out = row()
        .key(key)
        .w_full()
        .h(32.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .corners([top, top, bottom, bottom])
        .fill(p.bg_base)
        .border(1.0, p.border)
        .border_layout()
        .role("group")
        .label(shown.to_owned())
        .child(icon(rune_theme_opencode::file_icons::file(name), 16.0).key("icon").color(p.text).a11y_hidden())
        .child(words)
        .children(change);
    if shape.overlap {
        out = out.mt(-1.0);
    }
    out
}

/// A file's errors after the change (severity 1, the first three), as Desktop's
/// `DiagnosticsDisplay` lists them (`[data-component="diagnostics"]`): 13/19.5 mono in
/// `state-fg-danger` on `state-bg-danger`, 8 by 12 in, under a 0.5 pt `state-border-danger`
/// divider.
fn diagnostics(p: &Pal, metadata: &Value, file: &str) -> Option<El> {
    let list: Vec<&Value> = metadata["diagnostics"][file].as_array()?.iter().filter(|d| d["severity"] == 1).take(3).collect();
    if list.is_empty() {
        return None;
    }
    let font = rune::TextStyle::new(13.0, 400.0).mono().lh(19.5);
    let label = rune::TextStyle::new(13.0, 530.0).mono().lh(19.5).tracking(-0.5);
    let mut box_ = col()
        .key(format!("diagnostics-{}", file.replace(['/', '\\'], ":")))
        .w_full()
        .gap(4.0)
        .px(12.0)
        .py(8.0)
        .fill(p.danger_bg)
        .border_sides([0.5, 0.0, 0.0, 0.0], p.danger_border)
        .border_layout();
    for d in list {
        let start = &d["range"]["start"];
        let at = format!("[{}:{}]", start["line"].as_u64().unwrap_or(0) + 1, start["character"].as_u64().unwrap_or(0) + 1);
        box_ = box_.child(
            row().w_full().gap(6.0)
                .child(text("ERROR").font(label).color(p.danger))
                .child(text(at).font(font).color(p.danger))
                .child(readable(p, text(d["message"].as_str().unwrap_or("").to_owned()).font(font).color(p.danger).wrap_anywhere().max_lines(3)).shrink().min_w(0.0)),
        );
    }
    Some(box_)
}
