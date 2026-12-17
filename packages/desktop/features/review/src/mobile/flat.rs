//! Flattened virtual sequence for the narrow Changes view: file triggers, file summaries, and open
//! wrapped diff/note rows share ONE `El::virtual_rows` list owned by the outer scroll container
//! (zero nested scrollbars, O(viewport) row builds, O(log F) prefix-sum lookup).

mod plan;

use std::cell::RefCell;
use std::rc::Rc;

use opencode_code_view::diff::view::{DiffRowRenderer, MAX_WHOLE_ROWS, row_count};
use opencode_code_view::notes::LineNotes;
use opencode_code_view::{CodeLook, DiffViewer, LINE_H};
use opencode_ui::palette::Pal;
use rune::{El, Tx, col, el, memo};

pub(super) use self::plan::NarrowPlan;
use self::plan::{
    FlatEntry, NarrowMode, diff_viewer_key, emit_flat_row_key, encode_file_key, estimate_flat_row,
    extract_narrow_selection, finish_virtual_list, on_expand_unwrapped, prepare_unwrapped_list,
    read_narrow_diff, read_narrow_diff_mut, unwrapped_diff_container, unwrapped_item_frame,
    unwrapped_more_button_face, unwrapped_open_button_face, unwrapped_row_limit,
    unwrapped_rows_base, unwrapped_window_footer, virtual_list_base, with_row_key,
    wrap_unwrapped_content,
};
use super::{list_container, summary, trigger};
use crate::{ReviewHost, SessionReview};

fn observe_narrow_selection<H: ReviewHost + 'static>(
    rows: El,
    viewer: String,
    notes: Rc<dyn LineNotes<H>>,
) -> El {
    rows.on_selection_change(move |s: &mut H, change, tx| {
        let selected = extract_narrow_selection(change);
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
    let plan = sr.narrow.plan(sr, touch);
    let look = Rc::new(CodeLook::new(p));
    let pal = *p;
    let total_rows = plan.total_rows;
    let keys_version = plan.keys_version;
    let renderers = Rc::new(RendererCache::<H>::new(plan.open_count));

    let key_plan = Rc::clone(&plan);
    let key_sid = id.to_owned();
    let density = if touch { "t" } else { "m" };
    let est_plan = Rc::clone(&plan);
    let est_sid = id.to_owned();
    let estimate_fn = move |s: &H, flat_idx: usize| -> f32 {
        estimate_flat_row(s, &est_plan, &est_sid, touch, flat_idx)
    };

    let build_plan = Rc::clone(&plan);
    let build_sid = id.to_owned();
    let build_notes = notes.clone();
    let build_fn = move |s: &H, flat_idx: usize| -> El {
        let live_base = s.live_server().map(|srv| srv.base.as_str());
        let Some(sr) = s.review().session_for(&build_sid, live_base) else {
            return el();
        };
        let Some(entry) = build_plan.resolve(flat_idx) else {
            return el();
        };
        match entry {
            FlatEntry::Trigger {
                file_pos,
                meta_idx,
                open,
                last,
                prev_open,
            } => {
                let Some(m) = sr.meta.get(meta_idx) else {
                    return el();
                };
                let density = if touch { "t" } else { "m" };
                with_row_key(
                    b"nr:h:",
                    &build_plan.slots[file_pos].encoded,
                    Some(density),
                    |row_key| {
                        memo(
                            row_key,
                            (
                                build_sid.as_str(),
                                look.version,
                                m.path.as_str(),
                                m.additions,
                                m.deletions,
                                open,
                                last,
                                prev_open,
                                touch,
                            ),
                            || trigger::<H>(&pal, &build_sid, m, open, last, prev_open, touch),
                        )
                    },
                )
            }
            FlatEntry::Summary { file_pos, meta_idx } => {
                let Some(m) = sr.meta.get(meta_idx) else {
                    return el();
                };
                let density = if touch { "t" } else { "m" };
                with_row_key(
                    b"nr:s:",
                    &build_plan.slots[file_pos].encoded,
                    Some(density),
                    |row_key| {
                        memo(
                            row_key,
                            (
                                build_sid.as_str(),
                                look.version,
                                opencode_i18n::locale().id(),
                                m.path.as_str(),
                                m.status,
                                m.additions,
                                m.deletions,
                                touch,
                            ),
                            || summary::<H>(&pal, m, touch),
                        )
                    },
                )
            }
            FlatEntry::DiffRow {
                file_pos,
                meta_idx,
                open_idx,
                row_idx,
            } => {
                let Some(m) = sr.meta.get(meta_idx) else {
                    return el();
                };
                let enc = &build_plan.slots[file_pos].encoded;
                let renderer = renderers.get_or_init(open_idx, || {
                    make_row_renderer::<H>(
                        &pal,
                        Rc::clone(&look),
                        &build_sid,
                        &m.path,
                        enc,
                        build_notes.clone(),
                    )
                });
                renderer.row(s, row_idx)
            }
        }
    };

    let list = match notes.clone() {
        Some(n) => observe_narrow_selection(virtual_list_base(), scroll_key.clone(), n),
        None => virtual_list_base(),
    };
    let list = list
        .virtual_rows_key_with(
            total_rows,
            LINE_H,
            move |s: &H, flat_idx, emit| {
                emit_flat_row_key(s, &key_plan, &key_sid, density, flat_idx, emit);
            },
            build_fn,
        )
        .virtual_row_estimates(estimate_fn);
    let scroll = finish_virtual_list(p, scroll_key, list, keys_version);
    match notes {
        Some(n) => {
            scroll.on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| n.pointer_moved(s, tx))
        }
        None => scroll,
    }
}

type RendererSlots<H> = Vec<Option<Rc<DiffRowRenderer<H>>>>;

struct RendererCache<H>(RefCell<RendererSlots<H>>);

impl<H> RendererCache<H> {
    fn new(len: usize) -> Self {
        Self(RefCell::new(vec![None; len]))
    }

    fn get_or_init(
        &self,
        idx: usize,
        init: impl FnOnce() -> DiffRowRenderer<H>,
    ) -> Rc<DiffRowRenderer<H>> {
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
    let (get_sid, get_path, mut_sid, mut_path) = (
        id.to_owned(),
        path.to_owned(),
        id.to_owned(),
        path.to_owned(),
    );
    let mut viewer = DiffViewer::new(
        diff_viewer_key(id, path),
        move |s: &H| read_narrow_diff(s, &get_sid, &get_path),
        move |s: &mut H| read_narrow_diff_mut(s, &mut_sid, &mut_path),
    )
    .sticky_headers(false);
    if let Some(notes) = notes {
        viewer = viewer.notes(notes);
    }
    viewer.into_row_renderer(p, look, format!("nr:d:{encoded}:"))
}

fn list_unwrapped<H: ReviewHost + 'static>(
    s: &H,
    p: &Pal,
    id: &str,
    sr: &SessionReview,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    let (scroll_key, touch, order) = prepare_unwrapped_list(id, sr);
    let look = Rc::new(CodeLook::new(p));
    let n = sr.meta.len();
    let items = order.into_iter().enumerate().fold(
        col().key("narrow-review-list").w_full(),
        |list, (i, meta_idx)| {
            let m = &sr.meta[meta_idx];
            let open = sr.narrow.is_open(&m.path);
            let trig = trigger::<H>(p, id, m, open, i + 1 == n && !open, false, touch);
            let open_children = open.then(|| {
                (
                    summary::<H>(p, m, touch),
                    unwrapped_diff(s, p, &look, id, &m.path, i + 1 == n, touch, notes.clone()),
                )
            });
            list.child(unwrapped_item_frame(&m.path, trig, open_children))
        },
    );
    let scroll = list_container(p, scroll_key, items);
    match notes {
        Some(n) => {
            scroll.on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| n.pointer_moved(s, tx))
        }
        None => scroll,
    }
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
    let live_base = s.live_server().map(|srv| srv.base.as_str());
    let doc = s.review().session_for(id, live_base).and_then(|sr| sr.narrow.diff(path));
    let body = doc.map(|d| {
        let total = row_count(d);
        let shown = unwrapped_row_limit(id, path).min(total);
        let encoded = encode_file_key(path);
        let renderer =
            make_row_renderer::<H>(p, Rc::clone(look), id, path, &encoded, notes.clone());
        let rows = unwrapped_rows_base().children((0..shown).map(|i| renderer.row(s, i)));
        let rows = match notes {
            Some(n) => observe_narrow_selection(rows, format!("narrow-review-scroll-{id}"), n),
            None => rows,
        };
        let content = wrap_unwrapped_content(path, d.wrap(), rows);
        let remaining = total.saturating_sub(shown);
        if remaining == 0 {
            return content;
        }
        let step = remaining.min(MAX_WHOLE_ROWS);
        let (sid_more, path_more, path_open) = (id.to_owned(), path.to_owned(), path.to_owned());
        let more_btn =
            unwrapped_more_button_face(p, step, touch).on_press(move |s: &mut H, tx: &mut Tx| {
                on_expand_unwrapped(s, &sid_more, &path_more, total, tx)
            });
        let open_btn = unwrapped_open_button_face(p, touch)
            .on_press(move |s: &mut H, tx: &mut Tx| super::open_file(s, &path_open, tx));
        unwrapped_window_footer(p, content, remaining, more_btn, open_btn)
    });
    unwrapped_diff_container(p, last, body)
}
