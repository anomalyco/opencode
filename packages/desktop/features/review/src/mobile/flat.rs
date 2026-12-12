//! Flattened virtual sequence for the narrow Changes view: file triggers, file summaries, and open
//! wrapped diff/note rows share ONE `El::virtual_rows` list owned by the outer scroll container
//! (zero nested scrollbars, O(viewport) row builds, O(log F) prefix-sum lookup).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_code_view::diff::view::{
    DiffRowRenderer, MAX_WHOLE_ROWS, row_base_height, row_count, row_key_into,
};
use opencode_code_view::notes::{LineNotes, LineRange};
use opencode_code_view::{CodeLook, DiffDocState, DiffViewer, EDGE_FADE, LINE_H};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::{INSTANT, UI_MED, UI_SMALL};
use rune::{Color, El, GrowthSpec, SelectedText, Tx, col, el, memo, row, text};
use rune_kit::diff::Side;

use super::{list_container, summary, summary_height, trigger, trigger_height};
use crate::{ReviewHost, SessionReview};

/// Explicit presentation mode for the narrow Changes list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NarrowMode {
    /// Wrapped diffs (default): flatten headers, summaries, and open diff/note rows into one
    /// `El::virtual_rows` owned directly by `narrow-review-scroll-{id}`.
    FlatVirtual,
    /// Unwrapped diffs (`Settings › Wrap lines` off): each open diff keeps its own horizontal
    /// scroll (`scroll_xy`) inside the outer vertical scroll so wide lines pan without moving
    /// headers or summaries.
    UnwrappedAccordion,
}

impl NarrowMode {
    fn for_session(wrap_lines: bool, sr: &SessionReview) -> Self {
        if wrap_lines && sr.narrow.open_diffs().iter().all(|(_, d)| d.wrap()) {
            Self::FlatVirtual
        } else {
            Self::UnwrappedAccordion
        }
    }
}

struct FileSlot {
    meta_idx: usize,
    open_idx: Option<usize>,
    start_row: usize,
    diff_rows: usize,
    encoded: Rc<str>,
}

enum FlatEntry {
    Trigger {
        file_pos: usize,
        meta_idx: usize,
        open: bool,
        last: bool,
        prev_open: bool,
    },
    Summary {
        file_pos: usize,
        meta_idx: usize,
    },
    DiffRow {
        file_pos: usize,
        meta_idx: usize,
        open_idx: usize,
        row_idx: usize,
    },
}

struct NarrowPlan {
    slots: Vec<FileSlot>,
    total_rows: usize,
    open_count: usize,
    keys_version: u64,
}

impl NarrowPlan {
    fn build(sr: &SessionReview, touch: bool) -> Self {
        let mut order: Vec<usize> = (0..sr.meta.len()).collect();
        order.sort_unstable_by_key(|&i| (sr.meta[i].listed, i));
        let open_diffs = sr.narrow.open_diffs();
        let open_map: Option<HashMap<&str, usize>> = (open_diffs.len() > 8)
            .then(|| open_diffs.iter().enumerate().map(|(i, (p, _))| (p.as_str(), i)).collect());
        let mut slots = Vec::with_capacity(order.len());
        let mut cursor = 0usize;
        let mut hasher = DefaultHasher::new();
        (order.len(), touch).hash(&mut hasher);
        for meta_idx in order {
            let path = sr.meta[meta_idx].path.as_str();
            let open_idx = match &open_map {
                Some(map) => map.get(path).copied(),
                None => open_diffs.iter().position(|(p, _)| p == path),
            };
            let (diff_rows, doc_keys_rev) = match open_idx.and_then(|oi| open_diffs.get(oi)) {
                Some((_, doc)) => (row_count(doc), doc.keys_rev()),
                None => (0, 0),
            };
            let encoded: Rc<str> = encode_file_key(path).into();
            (encoded.as_ref(), open_idx.is_some(), diff_rows, doc_keys_rev).hash(&mut hasher);
            slots.push(FileSlot { meta_idx, open_idx, start_row: cursor, diff_rows, encoded });
            cursor = cursor.saturating_add(if open_idx.is_some() { 2usize.saturating_add(diff_rows) } else { 1 });
        }
        Self { slots, total_rows: cursor, open_count: open_diffs.len(), keys_version: hasher.finish() }
    }

    fn resolve(&self, flat_idx: usize) -> Option<FlatEntry> {
        if self.slots.is_empty() || flat_idx >= self.total_rows {
            return None;
        }
        let file_pos = self.slots.partition_point(|s| s.start_row <= flat_idx).saturating_sub(1);
        let slot = self.slots.get(file_pos)?;
        let local = flat_idx - slot.start_row;
        let open = slot.open_idx.is_some();
        match local {
            0 => Some(FlatEntry::Trigger {
                file_pos,
                meta_idx: slot.meta_idx,
                open,
                last: file_pos + 1 == self.slots.len() && !open,
                prev_open: file_pos > 0 && self.slots[file_pos - 1].open_idx.is_some(),
            }),
            1 if open => Some(FlatEntry::Summary { file_pos, meta_idx: slot.meta_idx }),
            n if open && n - 2 < slot.diff_rows => Some(FlatEntry::DiffRow {
                file_pos,
                meta_idx: slot.meta_idx,
                open_idx: slot.open_idx?,
                row_idx: n - 2,
            }),
            _ => None,
        }
    }
}

/// Injective `/`- and `:`-free key encoding for file paths so virtual row keys stay collision-free
/// and never require Rune element-path segment escaping (`~` -> `~0`, `/` -> `~1`, `:` -> `~2`).
fn encode_file_key(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    let mut start = 0usize;
    for (i, b) in path.bytes().enumerate() {
        let esc = match b {
            b'~' => "~0",
            b'/' => "~1",
            b':' => "~2",
            _ => continue,
        };
        out.push_str(&path[start..i]);
        out.push_str(esc);
        start = i + 1;
    }
    out.push_str(&path[start..]);
    out
}

fn decode_file_key(encoded: &str) -> Option<String> {
    if !encoded.as_bytes().contains(&b'~') {
        return Some(encoded.to_owned());
    }
    let bytes = encoded.as_bytes();
    let mut out = String::with_capacity(encoded.len());
    let mut i = 0usize;
    let mut start = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'~' {
            let ch = match *bytes.get(i + 1)? {
                b'0' => '~',
                b'1' => '/',
                b'2' => ':',
                _ => return None,
            };
            out.push_str(&encoded[start..i]);
            out.push(ch);
            i += 2;
            start = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&encoded[start..]);
    Some(out)
}

fn narrow_doc<'a>(sr: &'a SessionReview, path: &str, open_idx: usize) -> Option<&'a DiffDocState> {
    sr.narrow
        .open_diffs()
        .get(open_idx)
        .filter(|(p, _)| p == path)
        .map(|(_, d)| d)
        .or_else(|| sr.narrow.diff(path))
}

fn format_row_key(kind: char, encoded: &str, suffix: Option<&str>) -> String {
    let extra = suffix.map_or(0, |s| 1 + s.len());
    let mut out = String::with_capacity(5 + encoded.len() + extra);
    out.push_str("nr:");
    out.push(kind);
    out.push(':');
    out.push_str(encoded);
    if let Some(s) = suffix {
        out.push(':');
        out.push_str(s);
    }
    out
}

fn decode_narrow_text(t: &SelectedText) -> Option<(&str, Option<Side>, u32)> {
    let key = t.key()?;
    let mut parts = key.strip_prefix("source:")?.split(':');
    let _file = parts.next()?.parse::<usize>().ok()?;
    let side = match parts.next()? {
        "file" => None,
        "old" => Some(Side::Old),
        "new" => Some(Side::New),
        _ => return None,
    };
    let line = parts.next()?.parse::<u32>().ok()?;
    let encoded = t
        .path()
        .rsplit('/')
        .find_map(|seg| seg.strip_prefix("nr:d:")?.split_once(':').map(|(enc, _)| enc))?;
    Some((encoded, side, line))
}

fn observe_narrow_selection<H: ReviewHost + 'static>(
    rows: El,
    viewer: String,
    notes: Rc<dyn LineNotes<H>>,
) -> El {
    rows.on_selection_change(move |s: &mut H, change, tx| {
        let selected = change.selection().filter(|_| !change.dragging()).and_then(|sel| {
            let mut texts = sel.texts().iter().filter(|t| t.is_selected());
            let first = texts.next()?;
            let last = texts.next_back().unwrap_or(first);
            let (enc, side, start) = decode_narrow_text(first)?;
            let (end_enc, end_side, end) = decode_narrow_text(last)?;
            if enc != end_enc {
                return None;
            }
            let path = decode_file_key(enc)?;
            Some((
                path,
                LineRange { start, end, side, end_side: end_side.filter(|_| side != end_side) },
                sel.backward(),
            ))
        });
        notes.text_selection(
            s,
            &viewer,
            change.dragging(),
            selected.as_ref().map(|(p, r, b)| (p.as_str(), *r, *b)),
            tx,
        );
    })
}

/// The accordion, edge to edge: 1 px `border-base` rules between rows, none at its ends. Files
/// keep the server's order, as Desktop's narrow list does.
pub(super) fn list<H: ReviewHost + 'static>(
    s: &H,
    p: &Pal,
    id: &str,
    sr: &SessionReview,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    match NarrowMode::for_session(s.wrap_lines(), sr) {
        NarrowMode::FlatVirtual => list_virtual(p, id, sr, notes),
        NarrowMode::UnwrappedAccordion => list_unwrapped(s, p, id, sr, notes),
    }
}

fn list_virtual<H: ReviewHost + 'static>(
    p: &Pal,
    id: &str,
    sr: &SessionReview,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    let scroll_key = format!("narrow-review-scroll-{id}");
    let touch = opencode_ui::style::touch_controls();
    let plan = Rc::new(NarrowPlan::build(sr, touch));
    let look = Rc::new(CodeLook::new(p));
    let pal = *p;
    let total_rows = plan.total_rows;
    let keys_version = plan.keys_version;
    let renderers = Rc::new(RendererCache::<H>::new(plan.open_count));

    let key_fn = row_keys::<H>(Rc::clone(&plan), id.to_owned(), touch);

    let est_plan = Rc::clone(&plan);
    let est_sid = id.to_owned();
    let estimate_fn = move |s: &H, flat_idx: usize| -> f32 {
        match est_plan.resolve(flat_idx) {
            Some(FlatEntry::Trigger { .. }) => trigger_height(touch),
            Some(FlatEntry::Summary { .. }) => summary_height(touch),
            Some(FlatEntry::DiffRow { meta_idx, open_idx, row_idx, .. }) => s
                .review()
                .sessions
                .get(&est_sid)
                .and_then(|sr| {
                    let path = &sr.meta.get(meta_idx)?.path;
                    let doc = narrow_doc(sr, path, open_idx)?;
                    Some(row_base_height(doc, row_idx))
                })
                .unwrap_or(LINE_H),
            None => LINE_H,
        }
    };

    let build_plan = Rc::clone(&plan);
    let build_sid = id.to_owned();
    let build_notes = notes.clone();
    let build_fn = move |s: &H, flat_idx: usize| -> El {
        let Some(sr) = s.review().sessions.get(&build_sid) else {
            return el();
        };
        let Some(entry) = build_plan.resolve(flat_idx) else {
            return el();
        };
        match entry {
            FlatEntry::Trigger { file_pos, meta_idx, open, last, prev_open } => {
                let Some(m) = sr.meta.get(meta_idx) else { return el() };
                let density = if touch { "t" } else { "m" };
                let row_key = format_row_key('h', &build_plan.slots[file_pos].encoded, Some(density));
                memo(
                    &row_key,
                    (build_sid.as_str(), look.version, m.path.as_str(), m.additions, m.deletions, open, last, prev_open, touch),
                    || trigger::<H>(&pal, &build_sid, m, open, last, prev_open, touch),
                )
            }
            FlatEntry::Summary { file_pos, meta_idx } => {
                let Some(m) = sr.meta.get(meta_idx) else { return el() };
                let density = if touch { "t" } else { "m" };
                let row_key = format_row_key('s', &build_plan.slots[file_pos].encoded, Some(density));
                memo(
                    &row_key,
                    (build_sid.as_str(), look.version, opencode_i18n::locale().id(), m.path.as_str(), m.status, m.additions, m.deletions, touch),
                    || summary::<H>(&pal, m, touch),
                )
            }
            FlatEntry::DiffRow { file_pos, meta_idx, open_idx, row_idx } => {
                let Some(m) = sr.meta.get(meta_idx) else { return el() };
                let enc = &build_plan.slots[file_pos].encoded;
                let renderer = renderers.get_or_init(open_idx, || {
                    make_row_renderer::<H>(&pal, Rc::clone(&look), &build_sid, &m.path, enc, build_notes.clone())
                });
                renderer.row(s, row_idx)
            }
        }
    };

    let list = col()
        .key("narrow-review-list")
        .w_full()
        .growth(GrowthSpec::default())
        .selection_group(true)
        .role("list")
        .label_static(opencode_i18n::t!("rune.diff.label"));
    let list = match notes.clone() {
        Some(n) => observe_narrow_selection(list, scroll_key.clone(), n),
        None => list,
    };
    let list = list
        .virtual_rows(total_rows, LINE_H, key_fn, build_fn)
        .virtual_overscan(0.5, 0.25)
        .virtual_rows_version(keys_version)
        .virtual_row_estimates(estimate_fn)
        .virtual_row_estimates_version(keys_version);
    let scroll = list_container(p, scroll_key, list);
    match notes {
        Some(n) => scroll.on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| n.pointer_moved(s, tx)),
        None => scroll,
    }
}

fn row_keys<H: ReviewHost + 'static>(
    plan: Rc<NarrowPlan>,
    sid: String,
    touch: bool,
) -> impl for<'a> Fn(&'a H, usize) -> Cow<'a, str> + 'static {
    let density = if touch { "t" } else { "m" };
    move |s, flat_idx| {
        let Some(entry) = plan.resolve(flat_idx) else {
            return Cow::Owned(format!("nr-stale-{flat_idx}"));
        };
        match entry {
            FlatEntry::Trigger { file_pos, .. } => {
                Cow::Owned(format_row_key('h', &plan.slots[file_pos].encoded, Some(density)))
            }
            FlatEntry::Summary { file_pos, .. } => {
                Cow::Owned(format_row_key('s', &plan.slots[file_pos].encoded, Some(density)))
            }
            FlatEntry::DiffRow { file_pos, meta_idx, open_idx, row_idx } => {
                let enc = &plan.slots[file_pos].encoded;
                let mut buf = [0u8; 32];
                let suffix = s.review().sessions.get(&sid).and_then(|sr| {
                    let path = &sr.meta.get(meta_idx)?.path;
                    let doc = narrow_doc(sr, path, open_idx)?;
                    row_key_into(doc, row_idx, &mut buf)
                });
                match suffix {
                    Some(k) => Cow::Owned(format_row_key('d', enc, Some(k))),
                    None => Cow::Owned(format!("nr:d:{enc}:stale-{row_idx}")),
                }
            }
        }
    }
}

type RendererSlots<H> = Vec<Option<Rc<DiffRowRenderer<H>>>>;

struct RendererCache<H>(RefCell<RendererSlots<H>>);

impl<H> RendererCache<H> {
    fn new(len: usize) -> Self {
        Self(RefCell::new(vec![None; len]))
    }

    fn get_or_init(&self, idx: usize, init: impl FnOnce() -> DiffRowRenderer<H>) -> Rc<DiffRowRenderer<H>> {
        let mut slots = self.0.borrow_mut();
        if let Some(Some(existing)) = slots.get(idx) {
            return Rc::clone(existing);
        }
        let created = Rc::new(init());
        if let Some(cell) = slots.get_mut(idx) {
            *cell = Some(Rc::clone(&created));
        }
        created
    }
}

fn make_row_renderer<H: ReviewHost + 'static>(
    p: &Pal,
    look: Rc<CodeLook>,
    id: &str,
    path: &str,
    encoded: &str,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> DiffRowRenderer<H> {
    let (get_sid, get_path, mut_sid, mut_path) =
        (id.to_owned(), path.to_owned(), id.to_owned(), path.to_owned());
    let mut viewer = DiffViewer::new(
        format!("narrow-review-diff-{id}-{}", path.replace(['/', '\\', ':'], "_")),
        move |s: &H| {
            let review = s.review();
            review
                .sessions
                .get(&get_sid)
                .and_then(|sr| sr.narrow.diff(&get_path))
                .unwrap_or(&review.empty_diffs)
        },
        move |s: &mut H| {
            let review = s.review_mut();
            match review.sessions.get_mut(&mut_sid).and_then(|sr| sr.narrow.diff_mut(&mut_path)) {
                Some(d) => d,
                None => &mut review.empty_diffs,
            }
        },
    )
    .sticky_headers(false);
    if let Some(notes) = notes {
        viewer = viewer.notes(notes);
    }
    viewer.into_row_renderer(p, look, format!("nr:d:{encoded}:"))
}

thread_local! {
    static UNWRAPPED_ROW_LIMITS: RefCell<HashMap<(String, String), usize>> = RefCell::new(HashMap::new());
    static UNWRAPPED_LIMITS_REST: Cell<bool> = const { Cell::new(false) };
}

fn ensure_unwrapped_limits_rest_hook() {
    UNWRAPPED_LIMITS_REST.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(|| {
                let _ = UNWRAPPED_ROW_LIMITS.try_with(|cell| {
                    if let Ok(mut map) = cell.try_borrow_mut() {
                        map.clear();
                        map.shrink_to_fit();
                    }
                });
            });
        }
    });
}

fn prune_unwrapped_limits(sid: &str, sr: &SessionReview) {
    let _ = UNWRAPPED_ROW_LIMITS.try_with(|cell| {
        if let Ok(mut map) = cell.try_borrow_mut() {
            map.retain(|(s, p), _| s != sid || sr.narrow.is_open(p));
        }
    });
}

fn unwrapped_row_limit(sid: &str, path: &str) -> usize {
    ensure_unwrapped_limits_rest_hook();
    UNWRAPPED_ROW_LIMITS.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|map| map.get(&(sid.to_owned(), path.to_owned())).copied())
            .unwrap_or(MAX_WHOLE_ROWS)
            .max(MAX_WHOLE_ROWS)
    })
}

fn expand_unwrapped_row_limit(sid: &str, path: &str, total: usize) {
    ensure_unwrapped_limits_rest_hook();
    let _ = UNWRAPPED_ROW_LIMITS.try_with(|cell| {
        if let Ok(mut map) = cell.try_borrow_mut() {
            let entry = map.entry((sid.to_owned(), path.to_owned())).or_insert(MAX_WHOLE_ROWS);
            *entry = entry.saturating_add(MAX_WHOLE_ROWS).min(total);
        }
    });
}

fn list_unwrapped<H: ReviewHost + 'static>(
    s: &H,
    p: &Pal,
    id: &str,
    sr: &SessionReview,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    prune_unwrapped_limits(id, sr);
    let scroll_key = format!("narrow-review-scroll-{id}");
    let look = Rc::new(CodeLook::new(p));
    let touch = opencode_ui::style::touch_controls();
    let n = sr.meta.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by_key(|&i| (sr.meta[i].listed, i));
    let items = order.into_iter().enumerate().fold(col().key("narrow-review-list").w_full(), |list, (i, meta_idx)| {
        let m = &sr.meta[meta_idx];
        let open = sr.narrow.is_open(&m.path);
        let item = col()
            .key(format!("narrow-review-item-{}", m.path))
            .w_full()
            .child(trigger::<H>(p, id, m, open, i + 1 == n && !open, false, touch));
        let item = if open {
            item.child(summary::<H>(p, m, touch))
                .child(unwrapped_diff(s, p, &look, id, &m.path, i + 1 == n, touch, notes.clone()))
        } else {
            item
        };
        list.child(item)
    });
    let scroll = list_container(p, scroll_key, items);
    match notes {
        Some(n) => scroll.on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| n.pointer_moved(s, tx)),
        None => scroll,
    }
}

fn unwrapped_diff_container(p: &Pal, last: bool, body: Option<El>) -> El {
    col()
        .key("content")
        .w_full()
        .fill(p.layer1)
        .border_sides([0.0, 0.0, if last { 0.0 } else { 1.0 }, 0.0], if last { Color::TRANSPARENT } else { p.border })
        .children(body)
}

/// An unwrapped file's unified diff, scrolling strictly sideways (`El::scroll_x`) inside the
/// outer vertical `narrow-review-scroll` so touch swipes never trap in a nested vertical scroller,
/// windowed at `MAX_WHOLE_ROWS` (`256`) with progressive "Show more" / "Open file" controls so
/// 5,000-row diffs never mount eagerly.
#[allow(clippy::too_many_arguments)]
fn unwrapped_diff<H: ReviewHost + 'static>(
    s: &H,
    p: &Pal,
    look: &Rc<CodeLook>,
    id: &str,
    path: &str,
    last: bool,
    touch: bool,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    let doc = s.review().sessions.get(id).and_then(|sr| sr.narrow.diff(path));
    let body = doc.map(|d| {
        let total = row_count(d);
        let shown = unwrapped_row_limit(id, path).min(total);
        let encoded = encode_file_key(path);
        let renderer = make_row_renderer::<H>(p, Rc::clone(look), id, path, &encoded, notes.clone());
        let rows = col()
            .key("rows")
            .w_full()
            .selection_group(true)
            .role("list")
            .label_static(opencode_i18n::t!("rune.diff.label"))
            .children((0..shown).map(|i| renderer.row(s, i)));
        let rows = match notes {
            Some(n) => observe_narrow_selection(rows, format!("narrow-review-scroll-{id}"), n),
            None => rows,
        };
        let content = if d.wrap() {
            rows
        } else {
            // Horizontal-only viewport (`ScrollAxes::X`): vertical touch/trackpad gestures pass
            // straight through to the outer `narrow-review-scroll` without trapping.
            el().key(format!("narrow-review-diff-x-{}", path.replace(['/', '\\', ':'], "_")))
                .w_full()
                .scroll_x()
                .scroll_edge_fade(EDGE_FADE)
                .child(rows)
        };
        let remaining = total.saturating_sub(shown);
        if remaining == 0 {
            return content;
        }
        let step = remaining.min(MAX_WHOLE_ROWS);
        let (sid_more, path_more, path_open) = (id.to_owned(), path.to_owned(), path.to_owned());
        let btn_h = if touch { 44.0 } else { 26.0 };
        let more_label = opencode_i18n::t!("rune.diff.showBelow", count = step);
        let open_label = opencode_i18n::t!("ui.sessionReview.openFile");
        let more_btn = row()
            .key("show-more")
            .role("button")
            .label(more_label.clone())
            .focusable(true)
            .focus_default(p)
            .min_h(btn_h)
            .px(10.0)
            .center()
            .radius(5.0)
            .fill(p.layer2)
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .on_press(move |s: &mut H, tx: &mut Tx| {
                expand_unwrapped_row_limit(&sid_more, &path_more, total);
                if let Some(sr) = s.review_mut().sessions.get_mut(&sid_more) {
                    sr.stamp = sr.stamp.wrapping_add(1);
                }
                s.on_review_changed(&sid_more);
                tx.instant();
            })
            .child(text(more_label).font(UI_MED).color(p.text));
        let open_btn = row()
            .key("open-full-diff")
            .role("button")
            .label_static(open_label)
            .focusable(true)
            .focus_default(p)
            .min_h(btn_h)
            .px(10.0)
            .center()
            .radius(5.0)
            .fill(p.layer2)
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .on_press(move |s: &mut H, tx: &mut Tx| super::open_file(s, &path_open, tx))
            .child(text(open_label).font(UI_MED).color(p.text));
        let footer = row()
            .key("window-footer")
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .fill(p.bg_base)
            .border_sides([0.5, 0.0, 0.0, 0.0], p.border)
            .border_layout()
            .child(text(opencode_i18n::t!("rune.terminal.paste.more", count = remaining)).font(UI_SMALL).color(p.muted))
            .child(el().grow(1.0))
            .child(more_btn)
            .child(open_btn);
        col().w_full().child(content).child(footer)
    });
    unwrapped_diff_container(p, last, body)
}
