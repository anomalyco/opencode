//! Non-generic file-group and file-row builders outlined from [`super`].

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{El, Tx, col, el, icon};
use rune_kit::diff::FileDiff;
use rune_knobs::Knobs;

use super::super::{
    Call, Ctx, Display, Press, Trigger, busy, diff, fallback, session_relative, still, trigger,
    write_file_disclosure_key,
};
use super::{
    Entry, FileGroup, Item, Kind, RADIUS, RowShape, TailFoldState, diagnostics, file_trigger_face,
    prefetch_lazy_patches, wrap_file_item,
};
use crate::disclosure::Disclosures;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::{ChangedFile, ScriptFileFallback, TimelineHost};

pub(super) struct GroupSpec<'a, 's> {
    pub(super) first: &'s Call<'a>,
    pub(super) calls: &'s [Call<'a>],
    pub(super) open: bool,
    pub(super) split: (usize, bool),
    pub(super) edges: (bool, bool),
    pub(super) group: FileGroup<'s>,
}

struct ItemRowState<'a> {
    shown: &'a str,
    key: String,
    open: bool,
    closing: bool,
    tail_keep: Option<usize>,
    settling_tail: bool,
    rise: u64,
}

impl ItemRowState<'_> {
    fn show_body(&self) -> bool {
        self.open || self.closing
    }
}

fn item_row_state<'a>(
    s: &dyn FileOps,
    session: &str,
    group: &str,
    path: &'a str,
    default_open: bool,
) -> ItemRowState<'a> {
    let shown = s.session_relative(session, path);
    let mut key = String::new();
    write_file_disclosure_key(&mut key, group, shown);
    // Until pressed, `default_open` decides: Timeline detail's Edits, or shut in Changed files.
    let open = s.is_open(&key, default_open);
    let closing = !open && s.is_shutting(&key);
    let (tail_keep, settling_tail, rise) = if (open || closing) && s.has_timed_disclosures() {
        let expanded = s.expanded();
        let tail = expanded.opening_tail_range(&key).map(|(skip, _)| skip);
        let settling = open && expanded.is_settling_tail(&key);
        let rise = if open && tail.is_some() {
            expanded.opening_tail_until(&key).map_or(0, f64::to_bits)
        } else {
            0
        };
        (tail, settling, rise)
    } else {
        (None, false, 0)
    };
    ItemRowState { shown, key, open, closing, tail_keep, settling_tail, rise }
}

struct FileItemArgs<'a> {
    state: ItemRowState<'a>,
    row_key: String,
    default_open: bool,
    shape: RowShape,
    target: Option<ChangedFile>,
}

struct LazyFile {
    session: String,
    msg: String,
    path: String,
}

pub(super) struct ToggleArgs {
    key: String,
    default_open: bool,
    fold_row: String,
    hold: String,
    gap_card_prefix: String,
    close_hint: f32,
    lazy_load: Option<LazyFile>,
}

pub(super) struct FallbackViewArgs<'a> {
    session: &'a str,
    msg: &'a str,
    path: &'a str,
    kind: Kind,
    gap: (&'a str, u64),
    bottom_r: f32,
    request_load: bool,
    tail: diff::DiffTail<'a>,
}

/// Whether `path` is an absolute file outside the session's folder (the rows that do not get
/// the actions menu).
pub(super) fn is_external_file<S: TimelineHost>(s: &S, session: &str, path: &str) -> bool {
    if !opencode_kit::path::is_absolute(path) {
        return false;
    }
    let Some(dir) = s.session_directory(session) else { return true };
    dir.is_empty() || !opencode_kit::path::contains(dir, path)
}

/// The direct view-file button on a file row: opens the current file in the host's file viewer,
/// including files outside the session folder.
pub(super) fn view_file_button<S: TimelineHost>(p: &Pal, session: &str, path: &str, row_key: &str) -> El {
    let label = opencode_i18n::t!("rune.file.view");
    let (session, path) = (session.to_owned(), path.to_owned());
    el()
        .key(format!("view-file-{session}-{row_key}"))
        .role("button")
        .label(format!("{label}: {path}"))
        .help(label)
        .focusable(true)
        .focus_default(p)
        .size(24.0, 24.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&rune_theme_opencode::icons::OPEN_FILE, 16.0).color(p.icon_muted))
        .on_press(move |s: &mut S, tx: &mut rune::Tx| {
            tx.instant();
            s.open_script_file(&session, &path, tx);
        })
}

pub(super) trait FileOps: 'static {
    fn empty_group_trigger(&self, p: &Pal, cx: Ctx<'_>, first: &Call<'_>, pending: &Call<'_>, title: &'static str) -> El;
    fn knobs(&self) -> &Knobs;
    fn session_relative<'p>(&self, session: &str, path: &'p str) -> &'p str;
    fn expanded(&self) -> &Disclosures;
    fn expanded_mut(&mut self) -> &mut Disclosures;
    fn has_timed_disclosures(&self) -> bool;
    fn is_open(&self, key: &str, default_open: bool) -> bool;
    fn is_shutting(&self, key: &str) -> bool;
    fn set_in_row(&mut self, tx: &mut Tx, args: &ToggleArgs);
    fn open_file_diff(&mut self, tx: &mut Tx, args: &ToggleArgs);
    fn should_load_fallback(&self, session: &str, msg: &str, path: &str) -> bool;
    fn load_script_file(&mut self, session: &str, path: &str);
    fn unpin_script_file(&mut self, session: &str, path: &str);
    fn fallback_estimated_lines(&self, session: &str, msg: &str, path: &str, kind: Kind) -> usize;
    fn changed_file_actions(&self, p: &Pal, session: &str, file: ChangedFile, row_key: &str) -> Option<El>;
    fn can_view_file(&self, session: &str, path: &str) -> bool;
    fn view_file_button(&self, p: &Pal, session: &str, path: &str, row_key: &str) -> El;
    fn timeline_frame(&self) -> Option<&'static str>;
    fn diff_view(&self, p: &Pal, fd: Rc<FileDiff>, plain_add: bool, gap_prefix: &str, scope_r: (u64, f32), tail: diff::DiffTail<'_>) -> El;
    fn fallback_view(&self, p: &Pal, args: FallbackViewArgs<'_>) -> El;
    fn attach_toggle(&self, trigger: El, args: ToggleArgs) -> El;
    fn attach_growth_settled(&self, out: El, key: String, gap_card_prefix: String) -> El;
}

const _: Option<&dyn FileOps> = None;

impl<S: TimelineHost> FileOps for S {
    fn empty_group_trigger(&self, p: &Pal, cx: Ctx<'_>, first: &Call<'_>, pending: &Call<'_>, title: &'static str) -> El {
        let d = Display::of(self, cx, pending, false);
        still(trigger(self, p, cx, first, d, Trigger { title: title.into(), ..Default::default() }, Press::None, None))
    }
    fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
    fn session_relative<'p>(&self, session: &str, path: &'p str) -> &'p str { session_relative(self, session, path) }
    fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
    fn expanded_mut(&mut self) -> &mut Disclosures { <S as TimelineHost>::expanded_mut(self) }
    fn has_timed_disclosures(&self) -> bool { <S as TimelineHost>::expanded(self).has_timed() }
    fn is_open(&self, key: &str, default_open: bool) -> bool { crate::disclosure::is_open(self, key, default_open) }
    fn is_shutting(&self, key: &str) -> bool { crate::disclosure::is_shutting(self, key) }
    fn set_in_row(&mut self, tx: &mut Tx, args: &ToggleArgs) {
        crate::disclosure::set_in_row::<S>(
            args.key.clone(),
            args.default_open,
            args.fold_row.clone(),
            args.hold.clone(),
            args.close_hint,
        )(self, tx);
    }
    fn open_file_diff(&mut self, tx: &mut Tx, args: &ToggleArgs) {
        crate::disclosure::open_file_diff::<S>(
            self,
            tx,
            &args.key,
            args.default_open,
            &args.fold_row,
            &args.hold,
            args.close_hint,
        );
    }
    fn should_load_fallback(&self, session: &str, msg: &str, path: &str) -> bool {
        matches!(
            <S as TimelineHost>::script_file_fallback(self, session, msg, path, false),
            ScriptFileFallback::Unloaded | ScriptFileFallback::Missing | ScriptFileFallback::Failed
        )
    }
    fn load_script_file(&mut self, session: &str, path: &str) {
        <S as TimelineHost>::load_script_file(self, session, path);
    }
    fn unpin_script_file(&mut self, session: &str, path: &str) {
        <S as TimelineHost>::unpin_script_file(self, session, path);
    }
    fn fallback_estimated_lines(&self, session: &str, msg: &str, path: &str, kind: Kind) -> usize {
        fallback::estimated_lines(self, session, msg, path, kind)
    }
    fn changed_file_actions(&self, p: &Pal, session: &str, file: ChangedFile, row_key: &str) -> Option<El> {
        <S as TimelineHost>::changed_file_actions(self, p, session, file, row_key)
    }
    fn can_view_file(&self, session: &str, path: &str) -> bool {
        <S as TimelineHost>::can_open_script_file(self) && is_external_file(self, session, path)
    }
    fn view_file_button(&self, p: &Pal, session: &str, path: &str, row_key: &str) -> El {
        view_file_button::<S>(p, session, path, row_key)
    }
    fn timeline_frame(&self) -> Option<&'static str> { <S as TimelineHost>::timeline_frame(self) }
    fn diff_view(&self, p: &Pal, fd: Rc<FileDiff>, plain_add: bool, gap_prefix: &str, (scope, row_r): (u64, f32), tail: diff::DiffTail<'_>) -> El {
        diff::view_tail::<S>(self, p, fd, plain_add, gap_prefix, scope, row_r, tail)
    }
    fn fallback_view(&self, p: &Pal, a: FallbackViewArgs<'_>) -> El {
        fallback::view(self, p, a.session, a.msg, a.path, a.kind, a.gap, a.bottom_r, a.request_load, a.tail)
    }
    fn attach_toggle(&self, trigger: El, args: ToggleArgs) -> El {
        trigger.on_press(move |s: &mut S, tx: &mut Tx| run_file_toggle(s, &args, tx))
    }
    fn attach_growth_settled(&self, out: El, key: String, gap_card_prefix: String) -> El {
        out.on_growth_settled_tx(move |s: &mut S, tx: &mut Tx| {
            if crate::disclosure::settle_shut::<S>(s, tx, &key) {
                s.expanded_mut().retain(|gk| !diff::matches_card_gap(gk, &gap_card_prefix));
            }
        })
    }
}

#[inline(never)]
fn run_file_toggle(s: &mut dyn FileOps, args: &ToggleArgs, tx: &mut Tx) {
    let was_shutting = s.is_shutting(&args.key);
    let opening = !s.is_open(&args.key, args.default_open);
    if opening && !was_shutting {
        s.expanded_mut().retain(|gk| !diff::matches_card_gap(gk, &args.gap_card_prefix));
    }
    if opening {
        s.open_file_diff(tx, args);
    } else {
        s.set_in_row(tx, args);
    }
    if !opening && !s.is_shutting(&args.key) {
        s.expanded_mut().retain(|gk| !diff::matches_card_gap(gk, &args.gap_card_prefix));
    }
    if let Some(lazy) = &args.lazy_load {
        if opening {
            if s.should_load_fallback(&lazy.session, &lazy.msg, &lazy.path) {
                s.load_script_file(&lazy.session, &lazy.path);
            }
        } else {
            s.unpin_script_file(&lazy.session, &lazy.path);
        }
    }
}

const LINEAR_PATH_LIMIT: usize = 16;

#[inline(never)]
pub(super) fn group_entries_inner<'a>(
    s: &dyn FileOps,
    p: &Pal,
    cx: Ctx<'_>,
    entries: &mut dyn Iterator<Item = Entry<'a>>,
    spec: GroupSpec<'a, '_>,
) -> El {
    let mut items: Vec<Item<'a>> = Vec::new();
    let mut index_by_path: Option<HashMap<&'a str, usize>> = None;
    for e in entries {
        let existing = match &index_by_path {
            Some(map) => map.get(e.path).copied(),
            None => items.iter().position(|i| i.path == e.path),
        };
        match existing {
            Some(idx) => items[idx].entries.push(e),
            None => {
                let path = e.path;
                let idx = items.len();
                items.push(Item { path, entries: vec![e] });
                if let Some(map) = index_by_path.as_mut() {
                    map.entry(path).or_insert(idx);
                } else if items.len() > LINEAR_PATH_LIMIT {
                    let mut map = HashMap::with_capacity(items.len());
                    for (i, it) in items.iter().enumerate() {
                        map.entry(it.path).or_insert(i);
                    }
                    index_by_path = Some(map);
                }
            }
        }
    }
    if items.is_empty() {
        // Nothing changed yet: the first tool's title alone, its file count to come.
        let title = match spec.first.name {
            "edit" | "multiedit" => opencode_i18n::t!("ui.messagePart.title.edit"),
            "write" => opencode_i18n::t!("ui.messagePart.title.write"),
            _ => opencode_i18n::t!("ui.tool.patch"),
        };
        let pending = spec.calls.iter().find(|c| busy(c.status, cx.live)).unwrap_or(spec.first);
        return s.empty_group_trigger(p, cx, spec.first, pending, title);
    }
    // Consecutive file changes share one stacked accordion card with shared outer corners and
    // 1 pt overlapped dividers (`accordion.css:15`).
    let len = items.len();
    let (shown, closing) = spec.split;
    let shown = shown.min(len);
    let fold = crate::disclosure::fold(s.knobs());
    let edge = rune::StreamEdge { word_fade: 0.0, ..rune::edge::FEATHER };
    let growth = |c: El| c.transition(rune::Transition::none()).whole_rows().growth(rune::GrowthSpec { spring: fold, edge });
    let mut visible = growth(col().key("files-shown").w_full());
    let mut tail = col().key("files-tail").w_full();
    let mut has_tail = false;
    let first_id = spec.first.id;
    let is_script = matches!(spec.group, FileGroup::Script(_));
    // In a script patch group, each file opens by the id of its first change so a later
    // change to the same file keeps the row's disclosure state (`tool-renderer.tsx:1268`).
    let disc_group = |item: &Item<'a>| if is_script { item.entries[0].call.id } else { first_id };
    let mut row_states: Vec<ItemRowState<'a>> = Vec::new();
    if len >= 2 && items.iter().filter(|item| item.needs_group_patch_prefetch()).nth(1).is_some() {
        row_states.reserve_exact(len);
        let mut first_prefetch: Option<&Item<'a>> = None;
        let mut prefetch: Vec<&Item<'a>> = Vec::new();
        for item in &items {
            let state = item_row_state(s, cx.session, disc_group(item), item.path, spec.open);
            if state.show_body() && item.needs_group_patch_prefetch() {
                if prefetch.is_empty() {
                    match first_prefetch.take() {
                        Some(prev) => {
                            prefetch.push(prev);
                            prefetch.push(item);
                        }
                        None => first_prefetch = Some(item),
                    }
                } else {
                    prefetch.push(item);
                }
            }
            row_states.push(state);
        }
        if !prefetch.is_empty() {
            prefetch_lazy_patches(&prefetch);
        }
    }
    let mut row_states = row_states.into_iter();
    let mut keyed: Vec<&'a str> = Vec::new();
    let mut keyed_set: Option<HashSet<&'a str>> = None;
    for (i, item) in items.iter().enumerate() {
        let owner = item.entries[0].call;
        let seen = if let Some(set) = keyed_set.as_mut() {
            !set.insert(owner.id)
        } else if keyed.contains(&owner.id) {
            true
        } else {
            keyed.push(owner.id);
            if keyed.len() > LINEAR_PATH_LIMIT {
                keyed_set = Some(keyed.drain(..).collect());
            }
            false
        };
        // The first row a call shows carries its key, so opening the call from the host keeps it in view.
        let row_key = if seen { format!("file-{first_id}-{i}") } else { format!("tool-{}", owner.id) };
        let state = row_states
            .next()
            .unwrap_or_else(|| item_row_state(s, cx.session, disc_group(item), item.path, spec.open));
        let shape = RowShape {
            first: i == 0 && spec.edges.0,
            last: (i + 1 == len && spec.edges.1) || (closing && i + 1 == shown),
            overlap: i > 0 || !spec.edges.0,
        };
        let (file, err_row) = file_item_inner(
            s,
            p,
            cx,
            item,
            FileItemArgs { state, row_key, default_open: spec.open, shape, target: spec.group.action_target(item) },
        );
        if i < shown {
            visible = visible.child(file).children(err_row);
        } else {
            tail = tail.child(file).children(err_row);
            has_tail = true;
        }
    }
    // Outer column has no flex gap before `body_slot`, so a zero-height closing tail never
    // leaves an extra gap that would jolt away when `Shutting` expires.
    let mut card = col().key("files").w_full().child(visible);
    if has_tail {
        card = card.child(crate::disclosure::body_slot(growth(tail), closing));
    }
    card
}

/// One row inside a stacked file accordion, and under it the change while open, and the file's
/// errors.
#[inline(never)]
fn file_item_inner(
    s: &dyn FileOps,
    p: &Pal,
    cx: Ctx<'_>,
    item: &Item<'_>,
    args: FileItemArgs<'_>,
) -> (El, Option<El>) {
    let FileItemArgs { state, row_key, default_open, shape, target } = args;
    let show_body = state.show_body();
    let ItemRowState { shown, key: k, open, closing, tail_keep, settling_tail, rise } = state;
    let rising_bottom = tail_keep.is_some() || settling_tail;
    let rising_tail = open && tail_keep.is_some();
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
    let bottom = if shape.last && end && !show_body { RADIUS } else { 0.0 };
    let kind = item.kind();
    let (chained, counts) = if show_body {
        let ch = item.chained(cx.session);
        let cnt = if kind == Kind::Update { item.counts(ch.as_deref()) } else { (0, 0) };
        (ch, cnt)
    } else {
        (None, if kind == Kind::Update { item.collapsed_update_counts() } else { (0, 0) })
    };
    let diffs = show_body.then(|| item.patch_diffs(chained));
    let fallback_msg = item.last_lazy_file_msg();
    let gap_card_prefix = diff::card_gap_prefix(cx.session, &k);
    let close_hint = if open {
        let ds = diffs.as_deref().unwrap_or(&[]);
        let mut lines: usize = ds.iter().flat_map(|fd| &fd.hunks).map(|h| h.lines.len() + 1).sum();
        lines = lines.saturating_add(diff::open_gap_lines(s.expanded(), &gap_card_prefix));
        if let Some(msg) = fallback_msg {
            let fb_kind = if ds.is_empty() { kind } else { Kind::Update };
            lines = lines.saturating_add(s.fallback_estimated_lines(cx.session, msg, item.path, fb_kind));
        }
        lines as f32 * diff::ROW
    } else {
        0.0
    };
    // Matches the contiguous keyed suffix of `trigger` inside `header` so Rune's sticky-header
    // hold (`fold_hidden_above`) and `recall::Marks::is_header_stuck` share one key.
    let sticky_key = format!("head/{row_key}");
    // Each file item folds on its own `files-shown` / `files-tail` growth stack so Rune delegates
    // the height delta via `nested_deficits` without re-animating the parent group or clipping
    // sibling file rows.
    let toggle_args = ToggleArgs {
        key: k.clone(),
        default_open,
        fold_row: row_key.clone(),
        hold: sticky_key.clone(),
        gap_card_prefix: gap_card_prefix.clone(),
        close_hint,
        lazy_load: item.last_lazy_file_msg().map(|m| LazyFile {
            session: cx.session.to_owned(),
            msg: m.to_owned(),
            path: item.path.to_owned(),
        }),
    };
    let can_view = target.is_some() && s.can_view_file(cx.session, item.path);
    let actions = target.and_then(|file| s.changed_file_actions(p, cx.session, file, &row_key));
    let view = can_view.then(|| s.view_file_button(p, cx.session, item.path, &row_key));
    let slots = usize::from(view.is_some()) + usize::from(actions.is_some());
    let trigger = s.attach_toggle(
        file_trigger_face(p, shown, row_key, open, top, bottom, (kind, counts), slots),
        toggle_args,
    );
    let views = diffs.map(|diffs| {
        let corner = if shape.last && end { RADIUS } else { 0.0 };
        let inner = (corner - 1.0).max(0.0);
        let has_patches = !diffs.is_empty();
        let diff_count = diffs.len();
        let plain_add = kind == Kind::Add;
        let tail_base = diff::DiffTail {
            keep: tail_keep,
            settling: settling_tail,
            active: open && !closing,
            session: cx.session,
            disc_key: &k,
            rise,
        };
        let (fb_tail_keep, diff_keeps): (Option<usize>, Option<Vec<Option<usize>>>) = if let Some(mut rem) = tail_keep
            && (diff_count > 1 || fallback_msg.is_some())
        {
            let fb_keep = if let Some(msg) = fallback_msg {
                let fb_kind = if has_patches { Kind::Update } else { kind };
                let fb_est = s.fallback_estimated_lines(cx.session, msg, item.path, fb_kind).max(1);
                let take = rem;
                rem = rem.saturating_sub(fb_est);
                Some(take)
            } else {
                None
            };
            let mut keeps = vec![None; diff_count];
            for di in (0..diff_count).rev() {
                if rem == 0 { break; }
                keeps[di] = Some(rem);
                rem = rem.saturating_sub(diff::item_count(&diffs[di]));
            }
            (fb_keep, Some(keeps))
        } else {
            (tail_keep, None)
        };
        let mut views = col()
            .key("views")
            .w_full()
            .children(diffs.into_iter().enumerate().filter_map(|(di, fd)| {
                let keep = match &diff_keeps {
                    Some(ks) => Some(ks[di]?),
                    None => tail_keep,
                };
                let mut sh = std::collections::hash_map::DefaultHasher::new();
                (s.timeline_frame(), cx.session, &k, di).hash(&mut sh);
                let gap_prefix = diff::diff_gap_prefix(cx.session, &k, di);
                let row_r = if fallback_msg.is_none() && di + 1 == diff_count { inner } else { 0.0 };
                Some(s.diff_view(p, fd, plain_add, &gap_prefix, (sh.finish(), row_r), diff::DiffTail { keep, ..tail_base }))
            }));
        if let Some(msg) = fallback_msg {
            let fb_kind = if has_patches { Kind::Update } else { kind };
            let mut sh = std::collections::hash_map::DefaultHasher::new();
            (s.timeline_frame(), cx.session, &k, diff_count).hash(&mut sh);
            let fb_prefix = diff::fallback_gap_prefix(cx.session, &k);
            views = views.child(s.fallback_view(
                p,
                FallbackViewArgs {
                    session: cx.session,
                    msg,
                    path: item.path,
                    kind: fb_kind,
                    gap: (&fb_prefix, sh.finish()),
                    bottom_r: inner,
                    request_load: !closing,
                    tail: diff::DiffTail { keep: fb_tail_keep, ..tail_base },
                },
            ));
        }
        views
    });
    let tail_state = TailFoldState {
        rising_bottom,
        rising_tail,
        settling_tail,
        feather: s.knobs().get(&crate::disclosure::FOLD_FEATHER),
    };
    let (out, err_row) = wrap_file_item(p, shown, &sticky_key, cx.sticky, show_body, closing, shape, trigger, view, actions, views, errors, crate::disclosure::fold(s.knobs()), tail_state);
    let out = if closing { s.attach_growth_settled(out, k, gap_card_prefix) } else { out };
    (out, err_row)
}
