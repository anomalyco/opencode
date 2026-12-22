//! Outlined concrete view, row, and event-handler helpers for [`CodeViewer`](super::CodeViewer).

use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Drag, El, GrowthSpec, Key, KeyEvent, Phase, ScrollSpec, Transition, Tx, col, memo, row};
use rune_kit::ScrollBar;

use super::gutter::{StackKey, band_gutter_overlay, gutter_base, gutter_hitbox, line_may_break_vertically};
use super::super::pose::{PoseRoute, pilot_root};
use super::super::state::{CodeDocState, FileLineSelection};
use crate::notes::{Handoff, LineRange};
use crate::{CodeLook, EDGE_FADE, LINE_H, TraceHooks};

pub(super) struct CodeViewMeta {
    pub(super) look: CodeLook,
    pub(super) pal: Pal,
    pub(super) sticky_x: bool,
    pub(super) path: Rc<str>,
    pub(super) a11y_active: bool,
    pub(super) cursor_in_view: bool,
    pub(super) notes_version: u64,
    pub(super) quiet: bool,
    pub(super) pose_quiet: bool,
}

#[derive(Clone, Copy)]
pub(super) struct CodeTrace<'a> {
    pub(super) hooks: TraceHooks,
    pub(super) scroll_key: &'a str,
}

pub(super) trait CodeBuildOps {
    fn notes_meta(&self, path: &str) -> (u64, bool, bool);
    fn wire_rows_layout(&self, list: El) -> El;
    fn wire_list_focus(&self, list: El) -> El;
    fn observe_notes(&self, list: El, root_key: &str) -> El;
    fn wire_virtual_bands(&self, list: El, bands: usize, meta: CodeViewMeta) -> El;
    fn wire_visible_rows(&self, list: El) -> El;
    fn wire_scroll_layout(&self, scroll: El) -> El;
    fn wire_pointer_move(&self, root: El) -> El;
}

const _: Option<&dyn CodeBuildOps> = None;

pub(super) trait CodeRowOps {
    fn has_notes(&self) -> bool;
    fn has_annotations(&self, line: u32) -> bool;
    fn commented(&self, line: u32) -> bool;
    fn annotations(&self, line: u32) -> Vec<El>;
    fn wire_line_stop(&self, el: El, line: u32) -> El;
    fn wire_report_height(&self, el: El, line: u32) -> El;
    fn wire_gutter_drag(&self, gutter: El, line: u32) -> El;
    fn wire_code_tap(&self, code: El, line: u32) -> El;
    fn wire_row_hover(&self, line_el: El, line: u32) -> El;
    fn plus_button(&self, cell_w: f32, label: &str, line: u32) -> Option<El>;
}

const _: Option<&dyn CodeRowOps> = None;

struct LineRowArgs {
    n: u32,
    lid: u32,
    hl_hash: u64,
    matches: u64,
    selected: bool,
    show_plus: bool,
    omit_gutter_text: bool,
}

#[inline(never)]
pub(super) fn bump_rev(d: &mut CodeDocState) {
    d.rev = d.rev.wrapping_add(1);
}

#[inline(never)]
pub(super) fn on_rows_layout(st: &CodeDocState, r: [f32; 4], tx: &mut Tx) -> bool {
    if st.scroll.on_rows_layout(r[2], r[3], !st.wrap()) {
        return true;
    }
    tx.live_only();
    false
}

#[inline(never)]
pub(super) fn on_view_layout(st: &CodeDocState, r: [f32; 4], tx: &mut Tx) -> bool {
    if st.scroll.on_view_layout(r[2], r[3], !st.wrap()) {
        return true;
    }
    tx.live_only();
    false
}

#[inline(never)]
pub(super) fn on_list_focus(d: &mut CodeDocState, tx: &mut Tx) {
    let Some(to) = d.first_visible_line() else { return };
    d.cursor = to;
    d.rev = d.rev.wrapping_add(1);
    tx.focus(format!("cl{to}"), tx.focus_visible());
}

#[inline(never)]
pub(super) fn is_line_comment_key(ev: &KeyEvent) -> bool {
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    plain && (ev.key == Key::Enter || matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("c")))
}

#[inline(never)]
pub(super) fn on_line_key(st: &mut CodeDocState, n: u32, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // A line focused by a press is not the cursor's line yet, so it is not the viewer's
    // Tab stop: Tab would leave from the old cursor line's place (Shift+Tab from a
    // pressed line 2 landed on line 1). The cursor comes here first, then the key again.
    if ev.key == Key::Tab && st.cursor != n {
        st.cursor = n;
        tx.send_key(ev.clone());
        return true;
    }
    st.cursor = n;
    st.line_key(ev, tx)
}

#[inline(never)]
pub(super) fn on_gutter_drag(st: &mut CodeDocState, n: u32, d: &Drag, tx: &Tx) -> [Option<Handoff>; 2] {
    let before = st.selection();
    let unselect = st.unselecting();
    let ended = match d.phase {
        Phase::Down => {
            st.press_line(n, tx.mods().shift);
            false
        }
        Phase::Move => {
            st.drag_to_offset(n, d.y);
            false
        }
        Phase::Up if d.cancelled() => {
            st.cancel_line();
            false
        }
        Phase::Up => {
            st.release_line();
            true
        }
    };
    let after = st.selection().map(file_range);
    if let (true, Some(line)) = (ended, unselect) {
        return [Some(Handoff::Unselected(file_range(line))), None];
    }
    let changed = (before.map(file_range) != after).then_some(Handoff::Selected(after));
    let done = ended.then_some(Handoff::Ended(after));
    [changed, done]
}

#[inline(never)]
pub(super) fn on_code_tap(st: &mut CodeDocState, n: u32) -> [Option<Handoff>; 2] {
    let before = st.selection().map(file_range);
    st.click_code(n);
    let after = st.selection().map(file_range);
    [(before != after).then_some(Handoff::Selected(after)), Some(Handoff::Ended(after))]
}

#[inline(never)]
pub(super) fn on_row_hover(st: &mut CodeDocState, n: u32, inside: bool, tx: &mut Tx) {
    if st.set_hovered_line(n, inside) {
        tx.instant();
    } else {
        tx.live_only();
    }
}

#[inline(never)]
pub(super) fn build_code_view(
    st: &CodeDocState,
    p: &Pal,
    root_key: &str,
    trace: Option<TraceHooks>,
    pose: PoseRoute,
    ops: &dyn CodeBuildOps,
) -> El {
    let look = CodeLook::new(p);
    if let Some(t) = trace {
        (t.view)();
    }
    if let Some(view) = super::non_text_view(st, &look, p, root_key) {
        return view;
    }

    let wrap = st.wrap();
    st.begin_build();
    let content_w = if wrap { 0.0 } else { super::content_width(&look, st) };
    let count = st.line_count();
    // Pierre's file starts at its first line (`--diffs-gap-block: 0`, session-ui
    // `pierre/index.ts:329`), and Desktop's file tab leaves 160 px of the panel under the last
    // (`gui-plugins/src/file/view.tsx:480`, `pb-40`).
    let bar = crate::scroll_bar(p);
    if st.scroll.needs_seed() {
        with_prefixed_key(root_key, "-scroll", |scroll_key| {
            with_prefixed_key(root_key, "-scroll/rows", |rows_key| {
                st.scroll.seed_from_layout(scroll_key, rows_key);
            });
        });
    }
    let v_over = st.scroll.v_overflows();
    let pad_r = if v_over { bar.strip() } else { 0.0 };
    // Track `overflow_w` for `sticky_x` invalidation while keeping `list.min_w(content_w)`
    // unchanged; omitting `sticky_left(0.0)` when content fits keeps lines `PaintKeep`-reusable.
    let wide_cols = st.wide_columns().min(super::MAX_SHAPED_LINE_BYTES as u32 * crate::TAB.max(2) + 2);
    let wide_w = look.number_w(st.digits()) + (wide_cols + 2) as f32 * look.adv;
    let overflow_w = if wrap { 0.0 } else { content_w.max(wide_w) };
    let sticky_x = !wrap && st.scroll.h_overflows(overflow_w, pad_r);
    st.scroll.begin_build(overflow_w, pad_r, v_over, sticky_x);
    let path = st.path_rc();
    let a11y_active = opencode_ui::style::a11y_active();
    let (notes_version, quiet, pose_quiet) = ops.notes_meta(&path);
    let cursor_in_view = st.sync_cursor_in_view();
    let gutter_w = if wrap { 0.0 } else { look.number_w(st.digits()) };
    let meta = CodeViewMeta {
        look,
        pal: *p,
        sticky_x,
        path,
        a11y_active,
        cursor_in_view,
        notes_version,
        quiet,
        pose_quiet,
    };

    let list = col()
        .key("rows")
        .w_full()
        .pb(160.0)
        .pr(pad_r)
        .growth(GrowthSpec::default())
        .selection_group(true)
        .role("list")
        .label_static(opencode_i18n::t!("rune.file.contents"));
    let mut list = ops.wire_rows_layout(list);
    if a11y_active {
        list = list.caret_browsing(true).tab_index(-1).no_focus_ring();
    }
    if count > 0 && !cursor_in_view {
        list = ops.wire_list_focus(
            list.focusable(true).tab_index(0).landmark_entry().no_focus_ring(),
        );
    }
    if !wrap {
        // `w_full()` fills the viewport when wider than `content_w`; `min_w(content_w)`
        // expands horizontally when narrower—no raw viewport width `layout_with` needed.
        list = list.min_w(content_w);
    }
    let list = ops.observe_notes(list, root_key);
    let bands = count.div_ceil(crate::prepared::BAND_LINES as usize);
    let list = ops
        .wire_virtual_bands(list, bands, meta)
        .virtual_overscan(0.5, 0.25)
        .virtual_rows_version((st.keys_rev, sticky_x, a11y_active, st.web_syntax_version()));
    let list = ops.wire_visible_rows(list);

    let scroll = with_prefixed_key(root_key, "-scroll", |k| col().key(k))
        .w_full()
        .grow(1.0)
        .min_h(0.0);
    let scroll = ops.wire_scroll_layout(scroll).scroll(ScrollSpec { stick_bottom: false });
    let scroll = if wrap {
        scroll.child(list).scroll_bar_styled(bar)
    } else {
        scroll
            .scroll_xy()
            .scroll_edge_fade(EDGE_FADE)
            .child(list)
            .scroll_bars_xy_styled(bar, bar.horizontal().track_offset(gutter_w, 0.0))
    };
    let root = if pose == PoseRoute::Pilot {
        pilot_root(root_key.to_owned(), p.bg_base, scroll)
    } else {
        // The rows on `background-stronger`, the panel's own background under them.
        col().key(root_key).w_full().grow(1.0).min_h(0.0).fill(p.bg_base).child(scroll)
    };
    ops.wire_pointer_move(root)
}

#[inline(never)]
pub(super) fn band_inner(
    meta: &CodeViewMeta,
    st: &CodeDocState,
    b: usize,
    trace: Option<CodeTrace<'_>>,
    ops: &dyn CodeRowOps,
) -> El {
    let first = b * crate::prepared::BAND_LINES as usize;
    let last = ((b + 1) * crate::prepared::BAND_LINES as usize).min(st.line_count());
    let band_len = last.saturating_sub(first);
    if band_len == 0 {
        return col().w_full();
    }
    let has_notes = ops.has_notes();
    let mut can_coalesce = !st.wrap() && band_len > 1 && band_len <= 32;
    if can_coalesce {
        for i in first..last {
            if line_may_break_vertically(st.line((i + 1) as u32).unwrap_or(""), super::MAX_SHAPED_LINE_BYTES) {
                can_coalesce = false;
                break;
            }
        }
    }
    if can_coalesce && !meta.pose_quiet && has_notes {
        for i in first..last {
            if ops.has_annotations((i + 1) as u32) {
                can_coalesce = false;
                break;
            }
        }
    }
    let coalesce_gutter = can_coalesce;
    let mut sel_mask = 0u32;
    let mut out = col().w_full();
    for i in first..last {
        if coalesce_gutter {
            let n = (i + 1) as u32;
            let commented = has_notes && ops.commented(n);
            if st.selection().is_some_and(|sel| sel.contains(n)) || commented {
                sel_mask |= 1u32 << (i - first);
            }
        }
        out = out.child(row_inner(meta, st, i, coalesce_gutter, trace, ops));
    }
    if coalesce_gutter {
        out = out.child(band_gutter_overlay(
            &meta.look,
            st.digits(),
            (first + 1) as u32,
            last as u32,
            sel_mask,
            meta.sticky_x,
        ));
    }
    out
}

fn row_inner(
    meta: &CodeViewMeta,
    st: &CodeDocState,
    i: usize,
    omit_gutter_text: bool,
    trace: Option<CodeTrace<'_>>,
    ops: &dyn CodeRowOps,
) -> El {
    let n = (i + 1) as u32;
    st.note_mounted_row(n);
    if let Some(t) = trace
        && (t.hooks.on)()
    {
        (t.hooks.row)(t.scroll_key, n);
    }
    // A commented line shows as selected (`[data-comment-selected]`, session-ui
    // `pierre/index.ts:180-196`).
    // Per-file `(notes_version, quiet)` come from `CodeViewer::build`; per-line flags run here.
    let (notes_version, quiet) = (meta.notes_version, meta.quiet);
    let has_notes = ops.has_notes();
    let annotated = !omit_gutter_text && has_notes && !meta.pose_quiet && ops.has_annotations(n);
    let needs_height = !omit_gutter_text
        && (st.wrap()
            || annotated
            || line_may_break_vertically(
                st.line(n).unwrap_or(""),
                super::MAX_SHAPED_LINE_BYTES,
            ));
    let commented = has_notes && ops.commented(n);
    let selected = st.selection().is_some_and(|sel| sel.contains(n)) || commented;
    // Find lights rows by what each holds, so a key rebuilds only rows whose matches moved.
    let matches = super::row_matches_hash(st, n);
    let lid = st.line_id(n);
    let hl_hash = st.highlight_hash(n);
    // `memo` stamps its id onto the returned root `El`. Fixed-height unannotated rows memoize
    // directly under `"cl{n}"` (skipping the wrapper `col()` while preserving `cl{n}` focus/scroll
    // keys). Rows that measure height or carry annotations stay wrapped under `"cr{lid}"` so
    // `line` keeps `"cl{n}"` beside `annotation_row` and in-place edits allocate a fresh `NodeId`
    // (re-firing `on_layout_tx` after `retain_heights_prefix` even when rect/scale stay unchanged).
    let row_memo_key = if needs_height { StackKey::row(lid) } else { StackKey::line(n) };
    let cursor = st.clamped_cursor() == n;
    let tab_stop = cursor && meta.cursor_in_view;
    let hovered = st.hovered_line() == Some(n);
    memo(
        row_memo_key.as_str(),
        (
            meta.look.version,
            &*meta.path,
            st.digits(),
            lid,
            n,
            hl_hash,
            matches,
            notes_version,
            (
                st.wrap(),
                meta.sticky_x,
                meta.a11y_active,
                selected,
                quiet,
                cursor,
                tab_stop,
                hovered,
                omit_gutter_text,
                annotated,
            ),
        ),
        || {
            let items = if annotated { ops.annotations(n) } else { Vec::new() };
            let show_plus = hovered || cursor || commented || !items.is_empty();
            let line = line_row_inner(
                meta,
                st,
                LineRowArgs { n, lid, hl_hash, matches, selected, show_plus, omit_gutter_text },
                ops,
            );
            let line = line_stop_inner(meta, st, n, tab_stop, line, ops);
            let line = if has_notes && (!needs_height || annotated) {
                line.transition(Transition::none())
            } else {
                line
            };
            if needs_height {
                let line_key = super::line_key_rc(n);
                let mut wrap_row = col().w_full();
                if annotated {
                    wrap_row = wrap_row.transition(Transition::none()).focus_return(&*line_key);
                }
                wrap_row = wrap_row.child(line.key(line_key));
                if !items.is_empty() {
                    let gutter_w = meta.look.number_w(st.digits());
                    wrap_row = wrap_row.child(crate::notes::annotation_row(&meta.pal, gutter_w, items));
                }
                ops.wire_report_height(wrap_row, n)
            } else {
                st.heights.remove(n);
                line
            }
        },
    )
}

/// Line `n` as the keyboard and a screen reader meet it: the view's one Tab stop is the
/// cursor's line, Up and Down move it (`CodeDocState::line_key`), each line says its number
/// and its code, and Return or C opens a comment on it, as the `+` does under the pointer.
/// No ring in the viewer (`packages/session-ui/src/components/file.css`): the keyboard's line
/// shows as the pointer's does, by its fill.
fn line_stop_inner(
    meta: &CodeViewMeta,
    st: &CodeDocState,
    n: u32,
    cursor: bool,
    el: El,
    ops: &dyn CodeRowOps,
) -> El {
    let mut stopped = el
        .focusable(true)
        .tab_index(if cursor { 0 } else { -1 })
        .focus_fill(meta.look.hover)
        .no_focus_ring()
        .role("listitem");
    if cursor {
        stopped = stopped.landmark_entry();
    }
    if meta.a11y_active {
        stopped = stopped.label(opencode_i18n::t!(
            "rune.a11y.diff.line",
            line = n,
            code = st.line(n).unwrap_or("").trim()
        ));
    }
    ops.wire_line_stop(stopped, n)
}

fn line_row_inner(meta: &CodeViewMeta, st: &CodeDocState, args: LineRowArgs, ops: &dyn CodeRowOps) -> El {
    let l = &meta.look;
    let fill = if args.selected { l.selected } else { l.bg };
    let num_color = if args.selected { l.selected_number } else { l.faint };
    let gutter = if args.omit_gutter_text {
        gutter_hitbox(l, st, fill, meta.sticky_x)
    } else {
        gutter_base(l, st, args.n, fill, num_color, meta.sticky_x)
    };
    let gutter = ops.wire_gutter_drag(gutter, args.n);

    let code_col = memo(
        "code",
        (l.version, &*meta.path, st.wrap(), args.lid, args.n, args.hl_hash, args.matches),
        || ops.wire_code_tap(super::code_col_base(l, st, args.n), args.n),
    );

    let mut line = row()
        .w_full()
        .min_h(LINE_H)
        .items_start()
        .fill(fill)
        .child(gutter)
        // The pointer's click, not a control: the keyboard selects and comments by the line's row.
        .child(code_col);
    if !meta.quiet && ops.has_notes() {
        line = ops.wire_row_hover(line.hover_group(), args.n);
        if args.show_plus {
            line = line.children(ops.plus_button(
                l.number_w(st.digits()),
                opencode_i18n::t!("ui.lineComment.submit"),
                args.n,
            ));
        }
    }
    // A selected line keeps its fill under the pointer, as session-ui sets it outright; and
    // a line redrawn under a still pointer has lost its hover until it moves.
    if args.selected || meta.quiet {
        return line;
    }
    line.hover(l.hover)
}

/// A file view's selected lines as a comment's (a file's lines have no side).
fn file_range(sel: FileLineSelection) -> LineRange {
    LineRange { start: sel.start, end: sel.end, side: None, end_side: None }
}
