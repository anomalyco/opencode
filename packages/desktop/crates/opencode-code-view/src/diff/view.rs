//! Virtualized diff component [`DiffViewer`], shared by the Review panel and inline tool diffs.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use rune::{Color, El, GrowthSpec, ScrollSpec, Tx, col, el, memo, row};
use rune_kit::ScrollBar;
use rune_kit::diff::{DiffMode, FileStatus, LineKind, LineRef, Side};
use opencode_ui::palette::Pal;
use opencode_ui::style::INSTANT;

use super::state::{DiffDocState, DiffRow};
use crate::notes::LineNotes;
use crate::{CodeLook, DiffTints, EDGE_FADE, LINE_H};

pub(super) type Get<S> = Rc<dyn Fn(&S) -> &DiffDocState>;
pub(super) type GetMut<S> = Rc<dyn Fn(&mut S) -> &mut DiffDocState>;
pub(super) type HeaderBuilder = Rc<dyn Fn(&Pal, &str, FileStatus, usize, usize) -> El>;

#[allow(clippy::type_complexity)]
pub struct DiffViewer<S> {
    pub(super) key: String,
    pub(super) get: Get<S>,
    pub(super) get_mut: GetMut<S>,
    pub(super) sticky_headers: bool,
    pub(super) whole: bool,
    pub(super) on_visible_file: Option<Rc<dyn Fn(&mut S, usize)>>,
    pub(super) on_fetch_text: Option<Rc<dyn Fn(&mut S, usize)>>,
    pub(super) header_actions: Option<Rc<dyn Fn(&S, usize) -> El>>,
    pub(super) file_header: Option<HeaderBuilder>,
    pub(super) notes: Option<Rc<dyn LineNotes<S>>>,
}

impl<S: 'static> DiffViewer<S> {
    pub fn new(
        key: impl Into<String>,
        get: impl Fn(&S) -> &DiffDocState + 'static,
        get_mut: impl Fn(&mut S) -> &mut DiffDocState + 'static,
    ) -> Self {
        Self::from_parts(key.into(), Rc::new(get), Rc::new(get_mut))
    }

    fn from_parts(key: String, get: Get<S>, get_mut: GetMut<S>) -> Self {
        Self {
            key,
            get,
            get_mut,
            sticky_headers: true,
            whole: false,
            on_visible_file: None,
            on_fetch_text: None,
            header_actions: None,
            file_header: None,
            notes: None,
        }
    }

    /// Line comments on the diff's files (`enableLineSelection`, `enableGutterUtility`,
    /// annotations).
    pub fn notes(mut self, notes: Rc<dyn LineNotes<S>>) -> Self {
        self.notes = Some(notes);
        self
    }

    pub fn sticky_headers(mut self, enabled: bool) -> Self {
        self.sticky_headers = enabled;
        self
    }

    /// Every row built at its own height, the diff as tall as they come and not scrolling
    /// itself: a wrapping diff shown whole inside another scroll.
    pub fn whole(mut self, whole: bool) -> Self {
        self.whole = whole;
        self
    }

    pub fn on_visible_file(mut self, f: impl Fn(&mut S, usize) + 'static) -> Self {
        self.on_visible_file = Some(Rc::new(f));
        self
    }

    /// Called with a file whose whole text a fold waits for (`FoldEffect::FetchText`); the app
    /// loads it into `DiffDocState::attach_file_text`, or `text_failed`.
    pub fn on_fetch_text(mut self, f: impl Fn(&mut S, usize) + 'static) -> Self {
        self.on_fetch_text = Some(Rc::new(f));
        self
    }

    pub fn header_actions(mut self, f: impl Fn(&S, usize) -> El + 'static) -> Self {
        self.header_actions = Some(Rc::new(f));
        self
    }

    /// Overrides the per-file header chrome (`default_file_header` is used when not set).
    pub fn file_header(mut self, f: impl Fn(&Pal, &str, FileStatus, usize, usize) -> El + 'static) -> Self {
        self.file_header = Some(Rc::new(f));
        self
    }

    pub fn build(self, s: &S, p: &Pal) -> El {
        let st = (self.get)(s);
        // Desktop draws a diff's rows on `background-stronger` (session-ui's `--diffs-bg`), the
        // panel's own background showing past the last of them.
        let look = CodeLook::new(p);
        let wrap = st.wraps();
        let root_key = self.key.clone();
        let sticky_on = self.sticky_headers;
        let whole = self.whole && wrap;
        if !whole && st.scroll.needs_seed() {
            let scroll_path = format!("{root_key}/scroll-scroll-area/scroll");
            let rows_key = format!("{scroll_path}/rows");
            st.scroll.seed_from_layout(&scroll_path, &rows_key);
        }
        if !wrap && st.view_w.get() <= 0.0 {
            let sw = st.scroll.view_w();
            if sw > 0.0 {
                st.set_viewport([0.0, 0.0, sw, 0.0]);
            }
        }
        let bar = crate::scroll_bar(p);
        let v_over = !whole && st.scroll.v_overflows();
        let pad_r = if v_over { bar.strip() } else { 0.0 };
        let content_w = if wrap { 0.0 } else { content_width(&look, st) };
        let h_over = !wrap && st.scroll.h_overflows(content_w, pad_r);
        st.scroll.begin_build(content_w, pad_r, v_over, h_over);
        // Only attach `sticky_left(0.0)` to every visible gutter and chrome row when horizontal
        // scrolling can actually occur; omitting it when content fits keeps rows `PaintKeep`-clean.
        let sticky_x = !wrap && (h_over || !diff_is_ascii(st));
        let inner = Rc::new(Inner { look: Rc::new(look), pal: *p, d: self, sticky_x, key_prefix: None });
        let count = st.rows.len();
        let list = col().key("rows").w_full().selection_group(true).role("list").label_static(opencode_i18n::t!("rune.diff.label"));
        let list = if let Some(notes) = inner.d.notes.clone() {
            let get = inner.d.get.clone();
            crate::notes::observe(list, root_key.clone(), notes, move |s, f| Some(get(s).files().get(f)?.path()))
        } else {
            list
        };
        if whole {
            let root = col().key(root_key).w_full().fill(p.bg_base).child(list.children((0..count).map(|i| inner.row(s, i))));
            return match inner.d.notes.clone() {
                Some(notes) => root.on_pointer_move_local(move |s: &mut S, _, tx: &mut Tx| notes.pointer_moved(s, tx)),
                None => root,
            };
        }
        let mut list = list.growth(GrowthSpec::default()).pr(pad_r);
        if !wrap {
            list = list.min_w(content_w);
        }
        let build_inner = inner.clone();
        let rows_get = inner.d.get.clone();
        let rows_mut = inner.d.get_mut.clone();
        let vis_mut = inner.d.get_mut.clone();
        let on_file = inner.d.on_visible_file.clone();
        let list = list
            .on_layout_tx(move |s: &mut S, r, tx| {
                let st = rows_get(s);
                if st.scroll.on_rows_layout(r[2], r[3], !st.wraps()) {
                    rows_mut(s).bump_rev();
                } else {
                    tx.live_only();
                }
            })
            .virtual_rows(count, LINE_H, row_keys(inner.d.get.clone()), move |s: &S, i| {
                build_inner.row(s, i)
            })
            .virtual_rows_version((st.keys_rev, sticky_x, view_w(st).is_some()))
            .on_visible_rows(move |s: &mut S, rows| {
                let (reported, sticky_changed) = vis_mut(s).set_visible_rows(rows);
                if let (Some(f), Some(cb)) = (reported, &on_file) {
                    cb(s, f);
                    return true;
                }
                sticky_changed
            });
        let gutter_offset = if !wrap && st.mode() == DiffMode::Unified {
            let digits = (0..st.files().len()).map(|f| st.digits(f)).max().unwrap_or(3);
            inner.look.number_w(digits)
        } else {
            0.0
        };
        let view_get = inner.d.get.clone();
        let view_mut = inner.d.get_mut.clone();
        let mut root = wrap_diff_scroll(root_key, wrap, gutter_offset, p, bar, list, view_get, view_mut);
        if let Some(notes) = inner.d.notes.clone() {
            root = root.on_pointer_move_local(move |s: &mut S, _, tx: &mut Tx| notes.pointer_moved(s, tx));
        }
        if sticky_on && let Some(f) = st.sticky() {
            root = root.child(
                inner
                    .file_header(s, st, f, true)
                    .key("sticky")
                    .pin(Some(0.0), Some(0.0), Some(0.0), None),
            );
        }
        root
    }

    /// Borrows this viewer's row builder for an outer virtual list owning the scroll container.
    pub fn into_row_renderer(self, pal: &Pal, look: Rc<CodeLook>, key_prefix: impl Into<Rc<str>>) -> DiffRowRenderer<S> {
        let prefix: Rc<str> = key_prefix.into();
        let key_prefix = (!prefix.is_empty()).then_some(prefix);
        DiffRowRenderer(Inner { look, pal: *pal, d: self, sticky_x: false, key_prefix })
    }
}

/// Reusable row renderer borrowed from [`DiffViewer`] for an outer virtual list.
pub struct DiffRowRenderer<S>(Inner<S>);

impl<S: 'static> DiffRowRenderer<S> {
    /// Builds row `i` with [`DiffViewer`]'s exact paint, annotations, selection, and key stop.
    pub fn row(&self, s: &S, i: usize) -> El { self.0.row(s, i) }
}

/// Flattened row count, stable key formatting, and conservative lower-bound unmeasured height.
pub fn row_count(st: &DiffDocState) -> usize { st.rows.len() }
pub fn row_key_into<'a>(st: &DiffDocState, i: usize, buf: &'a mut [u8; 32]) -> Option<&'a str> { st.row_key_at(i).map(|rk| rk.fmt_into(buf)) }
pub fn row_base_height(st: &DiffDocState, i: usize) -> f32 {
    match st.rows.get(i) { Some(DiffRow::File(_)) => crate::HEADER_H, Some(DiffRow::Note(_)) => crate::NOTE_H, Some(DiffRow::Gap { .. }) => crate::GAP_H, _ => LINE_H }
}

fn row_keys<S: 'static>(get: Get<S>) -> impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static {
    move |s, i| match get(s).row_key_string(i) {
        Some(k) => Cow::Owned(k),
        None => Cow::Owned(format!("df-stale-{i}")),
    }
}

#[derive(Clone, Copy)]
pub(super) struct CellData<'a> {
    pub(super) kind: LineKind,
    pub(super) old: Option<u32>,
    pub(super) new: Option<u32>,
    pub(super) text: &'a str,
    pub(super) changes: &'a [Range<usize>],
    pub(super) no_newline: bool,
}

impl CellData<'_> {
    pub(super) fn source(&self) -> (Side, u32) {
        match (self.kind, self.old, self.new) {
            (LineKind::Removed, Some(n), _) => (Side::Old, n),
            (_, _, Some(n)) => (Side::New, n),
            (_, Some(n), None) => (Side::Old, n),
            _ => (Side::New, 1),
        }
    }
}

pub(super) struct Inner<S> {
    pub(super) look: Rc<CodeLook>,
    pub(super) pal: Pal,
    pub(super) d: DiffViewer<S>,
    pub(super) sticky_x: bool,
    pub(super) key_prefix: Option<Rc<str>>,
}

pub(super) fn tints(look: &CodeLook, kind: LineKind) -> Option<&DiffTints> {
    match kind {
        LineKind::Added => Some(&look.add),
        LineKind::Removed => Some(&look.del),
        LineKind::Context => None,
    }
}

/// A row's fill, its number cell's too: Pierre draws the cell in the line's colour.
fn fill(look: &CodeLook, kind: LineKind, selected: bool) -> Color {
    match (selected, tints(look, kind)) {
        (true, _) => look.selected,
        (false, Some(t)) => t.line,
        (false, None) => look.bg,
    }
}

/// Only an unchanged, unselected row lights under the pointer: Pierre mixes a changed one's
/// fill toward itself, and session-ui sets a selected one's outright (`index.ts:210-216`).
fn hover(look: &CodeLook, row: El, kind: LineKind, selected: bool, quiet: bool) -> El {
    if selected || quiet || kind != LineKind::Context {
        return row;
    }
    row.hover(look.hover).hover_motion(INSTANT, INSTANT)
}

/// One unwrapped line's width: its number cell, then its code 1ch in from each side.
fn content_width(look: &CodeLook, st: &DiffDocState) -> f32 {
    let digits = (0..st.files().len()).map(|f| st.digits(f)).max().unwrap_or(3);
    look.number_w(digits) + (st.columns() + 2) as f32 * look.adv
}

/// Bounded ASCII check so `columns * adv` width guarantees no wide-glyph horizontal overflow.
fn diff_is_ascii(st: &DiffDocState) -> bool {
    const MAX_BYTES: usize = 65_536;
    let mut seen = 0usize;
    for (f, file) in st.files().iter().enumerate() {
        if st.has_full_text(f) {
            return false;
        }
        for hunk in &file.hunks {
            for line in &hunk.lines {
                seen += line.text.len();
                if seen > MAX_BYTES || !line.text.is_ascii() {
                    return false;
                }
            }
        }
    }
    true
}

pub(super) fn view_w(st: &DiffDocState) -> Option<f32> {
    let w = st.view_w.get();
    (w > 0.0 && !st.wraps()).then_some(w)
}

/// Pierre's gutter: one number column, in unified mode as in each half of a split row.
pub(super) fn gutter_w(look: &CodeLook, st: &DiffDocState, f: usize) -> f32 {
    look.number_w(st.digits(f))
}

#[allow(clippy::too_many_arguments)]
fn wrap_diff_scroll<S: 'static>(
    root_key: String,
    wrap: bool,
    gutter_offset: f32,
    p: &Pal,
    bar: rune_kit::ScrollBarStyle,
    list: El,
    get: Rc<dyn Fn(&S) -> &DiffDocState>,
    get_mut: Rc<dyn Fn(&mut S) -> &mut DiffDocState>,
) -> El {
    let scroll = col()
        .key("scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_layout_tx(move |s: &mut S, r, tx| {
            let st = get(s);
            let unwrapped = !st.wraps();
            let need_init = unwrapped && st.view_w.get() <= 0.0 && r[2].is_finite() && r[2] > 0.0;
            if st.scroll.on_view_layout(r[2], r[3], unwrapped) || need_init {
                if unwrapped && r[2].is_finite() && r[2] > 0.0 {
                    st.set_viewport([0.0, 0.0, r[2], 0.0]);
                }
                get_mut(s).bump_rev();
            } else {
                tx.live_only();
            }
        })
        .scroll(ScrollSpec { stick_bottom: false });
    let scroll = if wrap {
        scroll.child(list).scroll_bar_styled(bar)
    } else {
        let h_bar = if gutter_offset > 0.0 { bar.horizontal().track_offset(gutter_offset, 0.0) } else { bar.horizontal() };
        scroll.scroll_xy().scroll_edge_fade(EDGE_FADE).child(list).scroll_bars_xy_styled(bar, h_bar)
    };
    col()
        .key(root_key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.bg_base)
        .child(scroll)
}

fn cells(st: &DiffDocState, r: DiffRow) -> (Option<CellData<'_>>, Option<CellData<'_>>) {
    let of = |f: u32, h: u32, i: u32| {
        let l = &st.files()[f as usize].hunks[h as usize].lines[i as usize];
        CellData {
            kind: l.kind,
            old: l.old,
            new: l.new,
            text: &l.text,
            changes: &l.changes,
            no_newline: l.no_newline,
        }
    };
    match r {
        DiffRow::Ctx { f, old, new } => {
            let txt = st
                .side_line(f as usize, Side::New, new)
                .or_else(|| st.side_line(f as usize, Side::Old, old))
                .unwrap_or("");
            let c = CellData {
                kind: LineKind::Context,
                old: Some(old),
                new: Some(new),
                text: txt,
                changes: &[],
                no_newline: false,
            };
            (Some(c), None)
        }
        DiffRow::Line { f, h, i } => (Some(of(f, h, i)), None),
        DiffRow::Pair { f, h, del, add } => (Some(of(f, h, del)), Some(of(f, h, add))),
        _ => (None, None),
    }
}

fn row_content_hash(st: &DiffDocState, r: DiffRow) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    let f = r.file();
    (st.files()[f].path(), st.digits(f), st.mode(), st.wraps(), st.single_column(f)).hash(&mut h);
    let (a, b) = cells(st, r);
    for c in [a, b] {
        match c {
            None => 0u8.hash(&mut h),
            Some(c) => {
                let (src_side, n) = c.source();
                let text = if c.kind == LineKind::Context && st.mode() == DiffMode::Split {
                    st.side_line(f, src_side, n).unwrap_or(c.text)
                } else {
                    c.text
                };
                (
                    1u8,
                    c.kind,
                    c.old,
                    c.new,
                    text,
                    c.no_newline,
                    c.changes,
                    st.highlight_hash(f, src_side, n),
                    st.find_line(f, src_side, n),
                )
                    .hash(&mut h);
            }
        }
    }
    h.finish()
}

fn line_stop_meta(st: &DiffDocState, i: usize) -> (String, Option<(Side, u32)>) {
    let r = st.rows[i];
    let (a, b) = cells(st, r);
    let said = |c: &CellData<'_>| {
        let code = c.text.trim();
        match (c.kind, c.old, c.new) {
            (LineKind::Added, _, Some(n)) => opencode_i18n::t!("rune.a11y.diff.added", line = n, code = code),
            (LineKind::Removed, Some(n), _) => opencode_i18n::t!("rune.a11y.diff.removed", line = n, code = code),
            (_, _, n) => opencode_i18n::t!("rune.a11y.diff.line", line = n.or(c.old).unwrap_or(0), code = code),
        }
    };
    let label = [a.as_ref().map(said), b.as_ref().map(said)].into_iter().flatten().collect::<Vec<_>>().join("; ");
    // The line a comment goes on: the new side's, else the old one's.
    let at = b.or(a).and_then(|c| if c.kind == LineKind::Removed { c.old.map(|n| (Side::Old, n)) } else { c.new.map(|n| (Side::New, n)) });
    (label, at)
}

fn annotation_wrap(pal: &Pal, st: &DiffDocState, f: usize, gutter: f32, line: El, old: Vec<El>, new: Vec<El>) -> El {
    let annotation = match (st.mode(), st.single_column(f)) {
        (DiffMode::Split, None) => {
            let half = |k: &str, items: Vec<El>| {
                row()
                    .key(k.to_owned())
                    .w_frac(0.5)
                    .min_w(0.0)
                    .items_stretch()
                    .child(el().key("buffer").w(gutter))
                    .child(crate::notes::annotation_slots(items))
            };
            row()
                .key("annotation")
                .w_full()
                .items_stretch()
                .fill(crate::notes::comment_bg(pal))
                .child(half("old", old))
                .child(half("new", new))
        }
        _ => crate::notes::annotation_row(pal, gutter, old.into_iter().chain(new).collect()),
    };
    col().w_full().child(line.key("line")).child(annotation)
}

impl<S: 'static> Inner<S> {
    fn row(&self, s: &S, i: usize) -> El {
        let st = (self.d.get)(s);
        let Some(&r) = st.rows.get(i) else {
            return el();
        };
        let mut key_buf = [0u8; 32];
        let raw_key = st.row_key(r).fmt_into(&mut key_buf);
        let memo_key: Cow<'_, str> = match &self.key_prefix {
            Some(prefix) => Cow::Owned(format!("{prefix}{raw_key}")),
            None => Cow::Borrowed(raw_key),
        };
        let key = memo_key.as_ref();
        match r {
            DiffRow::File(f) if self.d.header_actions.is_none() => {
                let fu = f as usize;
                let file = &st.files()[fu];
                memo(
                    key,
                    (
                        self.d.key.as_str(),
                        self.look.version,
                        file.path(),
                        file.status,
                        file.additions(),
                        file.deletions(),
                        st.collapsed(fu),
                        (view_w(st).is_some(), self.sticky_x),
                    ),
                    || self.file_header(s, st, fu, false),
                )
            }
            DiffRow::File(f) => self.file_header(s, st, f as usize, false),
            DiffRow::Note(f) => {
                let fu = f as usize;
                let file = &st.files()[fu];
                memo(
                    key,
                    (
                        self.d.key.as_str(),
                        self.look.version,
                        file.path(),
                        st.digits(fu),
                        file.binary,
                        file.status,
                        &file.old_mode,
                        &file.new_mode,
                        (self.sticky_x && view_w(st).is_some(), self.sticky_x),
                    ),
                    || super::chrome::note_row(&self.look, st, fu, self.sticky_x),
                )
            }
            DiffRow::Gap { f, gap } => {
                let (fu, gu) = (f as usize, gap as usize);
                memo(
                    key,
                    (
                        self.d.key.as_str(),
                        self.look.version,
                        st.files()[fu].path(),
                        st.digits(fu),
                        st.hidden(fu, gu),
                        gu == 0,
                        gu == st.files()[fu].hunks.len(),
                        st.has_full_text(fu) || self.d.on_fetch_text.is_some(),
                        (self.sticky_x && view_w(st).is_some(), self.sticky_x),
                    ),
                    || self.gap_row(st, fu, gu),
                )
            }
            _ => {
                let notes = self.d.notes.as_ref().map(|n| {
                    let path = st.files()[r.file()].path();
                    let lines = [Side::Old, Side::New].map(|side| st.row_line(r, side).map(|n| (side, n)));
                    let commented = lines.map(|l| l.is_some_and(|(side, line)| n.commented(s, path, side, line)));
                    (n.version(s, path), commented)
                });
                let quiet = self.d.notes.as_ref().is_some_and(|n| n.plus_quiet(s));
                let version = (
                    self.d.key.as_str(),
                    self.look.version,
                    self.sticky_x,
                    row_content_hash(st, r),
                    st.row_selected(i),
                    st.copy_side(),
                    st.selection().map(|sel| sel.start.side),
                    notes,
                    quiet,
                );
                let commented = notes.map_or([false; 2], |(_, c)| c);
                let get_mut = self.d.get_mut.clone();
                let cursor = st.cursor_row() == Some(i);
                let height_key = raw_key.to_owned();
                memo(key, (version, cursor), || {
                    let line = self.line_row(st, i, commented, quiet);
                    let row = self.line_stop(st, i, cursor, self.with_annotations(s, st, i, line));
                    crate::report_height(row, move |s: &mut S, h| {
                        let doc = get_mut(s);
                        doc.heights.record(&height_key, h) && !doc.wraps()
                    })
                })
            }
        }
    }

    /// Line row `i` as the keyboard and a screen reader meet it: one Tab stop for the whole diff
    /// (the cursor's line; the rest are reached by Up and Down, `DiffDocState::line_key`), named
    /// by what it is and says (added, removed, or a line of context, its number and its code), and
    /// Return or C opens a comment on it, as the `+` beside it does under the pointer. No ring in
    /// the viewer (`packages/session-ui/src/components/file.css`): the keyboard's line shows as
    /// the pointer's does, by its fill.
    fn line_stop(&self, st: &DiffDocState, i: usize, cursor: bool, el: El) -> El {
        let f = st.rows[i].file();
        let row_key = st.row_key(st.rows[i]);
        let (label, at) = line_stop_meta(st, i);
        let get_mut = self.d.get_mut.clone();
        let notes = self.d.notes.clone();
        let key_prefix = self.key_prefix.clone();
        let path = st.files()[f].path().to_owned();
        // Diff viewer takes focus on click for keyboard scroll/commenting and draws no ring,
        // without being a Tab stop (`packages/session-ui/src/components/file.tsx:904`, `opencode#65785`).
        let _ = cursor;
        el.focusable(true)
            .tab_index(-1)
            .focus_fill(self.look.hover)
            .no_focus_ring()
            .role("listitem")
            .label(label)
            .on_key(move |s: &mut S, ev: &rune::KeyEvent, tx: &mut Tx| {
                let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
                let comment = plain && (ev.key == rune::Key::Enter || matches!(&ev.key, rune::Key::Text(t) if t.eq_ignore_ascii_case("c")));
                if comment && let (Some(notes), Some((side, n))) = (&notes, at) {
                    notes.plus(s, &path, Some(side), n, tx);
                    return true;
                }
                let st = get_mut(s);
                // As in the file viewer: a line focused by a press becomes the cursor's line before
                // Tab leaves it, so Tab goes from this line, not from the old cursor line.
                if ev.key == rune::Key::Tab
                    && let Some(cur) = st.find_row_key(row_key).and_then(|r| u32::try_from(r).ok())
                    && st.cursor != Some(cur)
                {
                    st.cursor = Some(cur);
                    tx.send_key(ev.clone());
                    return true;
                }
                match &key_prefix {
                    Some(prefix) => line_key_prefixed(st, prefix, ev, tx),
                    None => st.line_key(ev, tx),
                }
            })
    }

    /// Row `i` with the annotations under its lines: one row across, or in a split diff a half
    /// under each side, the side without any empty (Pierre's annotation row and its buffer).
    fn with_annotations(&self, s: &S, st: &DiffDocState, i: usize, line: El) -> El {
        let Some(notes) = &self.d.notes else { return line };
        let r = st.rows[i];
        let f = r.file();
        let path = st.files()[f].path();
        let items = |side: Side| st.row_line(r, side).map_or_else(Vec::new, |n| notes.annotations(s, &self.pal, path, side, n));
        let (old, new) = (items(Side::Old), items(Side::New));
        if old.is_empty() && new.is_empty() {
            return line;
        }
        annotation_wrap(&self.pal, st, f, gutter_w(&self.look, st, f), line, old, new)
    }

    fn line_row(&self, st: &DiffDocState, i: usize, commented: [bool; 2], quiet: bool) -> El {
        let r = st.rows[i];
        let f = r.file();
        let (a, b) = cells(st, r);
        let Some(a) = a else { return col() };
        // A commented line shows as selected, both halves of its row in a split diff
        // (markCommentedDiffLines, session-ui pierre/commented-lines.ts).
        let selected = st.row_selected(i) || commented.contains(&true);
        match st.mode() {
            DiffMode::Unified => self.unified_line(st, i, f, a, selected, quiet),
            DiffMode::Split => {
                let (old, new) = match (b, a.kind) {
                    (Some(b), _) => (Some(a), Some(b)),
                    (None, LineKind::Removed) => (Some(a), None),
                    (None, LineKind::Added) => (None, Some(a)),
                    (None, LineKind::Context) => (Some(a), Some(a)),
                };
                self.split_line(st, i, f, old, new, selected, quiet)
            }
        }
    }

    /// A unified row: Pierre's one number column, a removed line's old number and any other's
    /// new one, then the code.
    fn unified_line(&self, st: &DiffDocState, i: usize, f: usize, c: CellData<'_>, selected: bool, quiet: bool) -> El {
        let digits = st.digits(f);
        let copy = match c.kind {
            LineKind::Context => true,
            LineKind::Added => st.copy_side() == Side::New,
            LineKind::Removed => st.copy_side() == Side::Old,
        };
        let (side, n) = if c.kind == LineKind::Removed { (Side::Old, c.old) } else { (Side::New, c.new) };
        let mut gutter = row()
            .key("gutter")
            .self_stretch()
            .items_stretch()
            .child(self.number_cell(st, i, f, n, side, c.kind, selected, digits).key("nn"));
        // Keep the opaque fill on all unwrapped gutters so row hover never flips across resize;
        // only attach `sticky_left(0.0)` when horizontal scrolling can actually occur.
        if !st.wraps() {
            gutter = gutter.fill(fill(&self.look, c.kind, selected));
            if self.sticky_x {
                gutter = gutter.sticky_left(0.0);
            }
        }
        let line = row()
            .w_full()
            .min_h(LINE_H)
            .items_start()
            .fill(fill(&self.look, c.kind, selected))
            .role("listitem")
            .child(gutter)
            .child(self.code_cell(st, f, &c, copy, side, n.map(|n| LineRef::new(side, n))).key("code"));
        let line = self.plus(st, f, n, side, quiet, line);
        hover(&self.look, line, c.kind, selected, quiet)
    }

    #[allow(clippy::too_many_arguments)]
    fn split_line<'a>(
        &self,
        st: &'a DiffDocState,
        i: usize,
        f: usize,
        old: Option<CellData<'a>>,
        new: Option<CellData<'a>>,
        selected: bool,
        quiet: bool,
    ) -> El {
        let digits = st.digits(f);
        let single = st.single_column(f);
        let half = |side: Side, c: Option<CellData<'a>>| -> El {
            let l: &CodeLook = &self.look;
            let k = if side == Side::Old { "old" } else { "new" };
            let mut h = row()
                .key(k)
                .w_frac(if single.is_some() { 1.0 } else { 0.5 })
                .min_w(0.0)
                .min_h(LINE_H)
                .items_start()
                .self_stretch();
            // Session-ui's `--diffs-bg-context-gutter` where a side has no line
            // (`[data-content-buffer]`, `index.ts:175-178`).
            let Some(mut cell) = c else {
                return h.fill(l.empty_bg);
            };
            let kind = cell.kind;
            // Pierre selects rows: both sides of a split row light (`[data-selected-line]`).
            let n = if side == Side::Old { cell.old } else { cell.new };
            if kind == LineKind::Context {
                cell.text = st.side_line(f, side, n.unwrap_or(1)).unwrap_or(cell.text);
            }
            let copy = st.copy_side() == side;
            h = h
                .fill(fill(l, kind, selected))
                .child(self.number_cell(st, i, f, n, side, kind, selected, digits).key("n"))
                .child(self.code_cell(st, f, &cell, copy, side, n.map(|n| LineRef::new(side, n))).key("code"));
            let h = self.plus(st, f, n, side, quiet, h);
            hover(l, h, kind, selected, quiet)
        };
        // Two halves side by side, nothing between: session-ui takes away the 1 px of diff
        // background Pierre puts between them (`index.ts:167-173`). Desktop's review draws an
        // added or deleted file's one side as a single column.
        let line = row().w_full().min_h(LINE_H).items_stretch();
        match single {
            Some(Side::Old) => line.child(half(Side::Old, old)),
            Some(Side::New) => line.child(half(Side::New, new)),
            None => line.child(half(Side::Old, old)).child(half(Side::New, new)),
        }
    }
}

fn line_key_prefixed(st: &mut DiffDocState, prefix: &str, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift { return false; }
    let Some(at) = tx.focused().and_then(|k| k.strip_prefix(prefix)).and_then(super::nav::RowKey::parse).and_then(|rk| st.find_row_key(rk)).filter(|&r| st.is_line(r)) else {
        return false;
    };
    let to = match ev.key {
        rune::Key::Down => (at + 1..st.rows.len()).find(|&r| st.is_line(r)),
        rune::Key::Up => (0..at).rev().find(|&r| st.is_line(r)),
        rune::Key::Home => (0..st.rows.len()).find(|&r| st.is_line(r)),
        rune::Key::End => (0..st.rows.len()).rev().find(|&r| st.is_line(r)),
        rune::Key::PageDown => (at + 1..st.rows.len()).filter(|&r| st.is_line(r)).take(20).last(),
        rune::Key::PageUp => (0..at).rev().filter(|&r| st.is_line(r)).take(20).last(),
        _ => return false,
    };
    if let Some(to) = to && let Some(key) = st.row_key_string(to) {
        let target = format!("{prefix}{key}");
        tx.instant();
        st.cursor = Some(to as u32);
        tx.scroll_into_view(target.clone());
        tx.focus(target, true);
    }
    true
}
