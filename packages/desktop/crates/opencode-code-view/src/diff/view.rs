//! Virtualized diff component [`DiffViewer`] backed by [`rune_kit::diff::DiffView`], plus
//! [`DiffRowRenderer`] for narrow Review's outer-scroll flattened virtual list.

mod narrow;

use std::cell::RefCell;
use std::io::Write as _;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::{Pal, kit};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, El, SelectedText, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::diff::{
    DiffLabel, DiffLook, DiffMode, DiffRowKind, DiffRowMeta, DiffSelectEvent, DiffSelectPhase,
    DiffState, DiffView, FileDiff, FileStatus, FoldRow, LineRange, Side,
};
use rune_kit::syntax::SyntaxTheme;

pub use narrow::DiffRowRenderer;

use super::state::{DiffDocState, state_ops};
use crate::notes::{Handoff, LineNotes, diff_range};
use crate::{CodeLook, GAP_H, HEADER_H, LINE_H, NOTE_H};

type Get<S> = Rc<dyn Fn(&S) -> &DiffDocState>;
type GetMut<S> = Rc<dyn Fn(&mut S) -> &mut DiffDocState>;
type FetchText<S> = Rc<dyn Fn(&mut S, usize)>;
type FileCounts<S> = Rc<dyn Fn(&S, usize, &FileDiff) -> (usize, usize)>;

const STATUS_TY: TextStyle = TextStyle::new(11.0, 530.0).lh(11.0).tracking(-0.04).features("'tnum' 1, 'lnum' 1");
const NAME_TY: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04).features("'tnum' 1, 'lnum' 1");
const PATH_TY: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04).features("'tnum' 1, 'lnum' 1");
const COUNT_TY: TextStyle = TextStyle::new(11.0, 440.0).lh(11.0).tracking(0.05);
const CODE_FONT: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(LINE_H);

/// Maximum rows allowed for eager non-virtualized `whole(true)` layout; larger diffs stay
/// virtualized against a bounded scroll viewport so 5,000-line diffs never mount eagerly.
pub const MAX_WHOLE_ROWS: usize = 256;

/// Default per-file header chrome (`session-review-v2-file-header`, 33 tall with its bottom rule).
pub fn default_file_header(p: &Pal, path: &str, status: FileStatus, adds: usize, dels: usize) -> El {
    let (letter, color) = match status { FileStatus::Added => ("A", p.diff.add_text), FileStatus::Deleted => ("D", p.diff.del_text), _ => ("M", p.info) };
    let (dir, name) = opencode_kit::path::split(path);
    let title = row().key("title").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y()
        .child(el().key("status").size(16.0, 16.0).center().child(text(letter).font(STATUS_TY).color(color)))
        .child(icon(rune_theme_opencode::file_icons::file(path), 16.0).key("file-icon"))
        .child(text(name).key("name").font(NAME_TY).color(p.text))
        .children((!dir.is_empty()).then(|| text(dir).key("dir").font(PATH_TY).color(p.muted).shrink().min_w(0.0).truncate_fade()));
    let counts = row().key("counts").gap(8.0).center_y()
        .children((adds + dels > 0).then(|| rune::el::text_fmt(format_args!("+{adds}")).dir(rune::Direction::Ltr).key("adds").font(COUNT_TY).color(p.success)))
        .children((adds + dels > 0).then(|| rune::el::text_fmt(format_args!("-{dels}")).dir(rune::Direction::Ltr).key("dels").font(COUNT_TY).color(p.danger)));
    row().key("file-header").w_full().px(16.0).py(8.0).gap(8.0).center_y().fill(p.bg_base)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border).border_layout().child(title).child(counts)
}

pub struct DiffViewer<S> {
    pub(super) key: String,
    pub(super) get: Get<S>,
    get_mut: GetMut<S>,
    sticky_headers: bool,
    pub(super) whole: bool,
    overview: bool,
    on_fetch_text: Option<FetchText<S>>,
    file_counts: Option<FileCounts<S>>,
    notes: Option<Rc<dyn LineNotes<S>>>,
}

impl<S: 'static> DiffViewer<S> {
    pub fn new(key: impl Into<String>, get: impl Fn(&S) -> &DiffDocState + 'static, get_mut: impl Fn(&mut S) -> &mut DiffDocState + 'static) -> Self {
        Self { key: key.into(), get: Rc::new(get), get_mut: Rc::new(get_mut), sticky_headers: true, whole: false, overview: false, on_fetch_text: None, file_counts: None, notes: None }
    }

    pub fn notes(mut self, notes: Rc<dyn LineNotes<S>>) -> Self { self.notes = Some(notes); self }
    pub fn sticky_headers(mut self, enabled: bool) -> Self { self.sticky_headers = enabled; self }
    pub fn whole(mut self, whole: bool) -> Self { self.whole = whole; self }
    /// Enables the right-edge Review overview & hunk navigator rail (default `false`).
    pub fn overview(mut self, enabled: bool) -> Self { self.overview = enabled; self }
    pub fn on_fetch_text(mut self, f: impl Fn(&mut S, usize) + 'static) -> Self { self.on_fetch_text = Some(Rc::new(f)); self }
    pub fn file_counts(mut self, f: impl Fn(&S, usize, &FileDiff) -> (usize, usize) + 'static) -> Self { self.file_counts = Some(Rc::new(f)); self }

    #[inline]
    pub fn build(self, s: &S, p: &Pal) -> El {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::build_diff(self, s, p);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.build_impl(s, p)
    }

    pub(super) fn build_impl(self, s: &S, p: &Pal) -> El {
        let st = (self.get)(s);
        let opts = DiffBuildOpts { sticky_headers: self.sticky_headers, whole: self.whole, overview: self.overview };
        let hooks = DiffBuildHooks {
            s, get: &self.get, get_mut: &self.get_mut, on_fetch_text: &self.on_fetch_text,
            file_counts: &self.file_counts, notes: &self.notes,
        };
        build_diff_inner(st, p, self.key, opts, &hooks)
    }

    pub fn into_row_renderer(self, pal: &Pal, look: Rc<CodeLook>, key_prefix: impl Into<Rc<str>>) -> DiffRowRenderer<S> {
        let prefix: Rc<str> = key_prefix.into();
        DiffRowRenderer { viewer_key: self.key, pal: *pal, look, get: self.get, get_mut: self.get_mut, notes: self.notes, key_prefix: (!prefix.is_empty()).then_some(prefix), cached_path: RefCell::new(None) }
    }
}

struct DiffBuildOpts { sticky_headers: bool, whole: bool, overview: bool }
struct DiffViewConfig {
    key: String, look: DiffLook, syntax: SyntaxTheme, bar: rune_kit::ScrollBarStyle,
    hide_hdr: bool, sticky_cap: bool, whole: bool, header_h: f32,
    viewport: Option<Rc<super::overview::ViewportLive>>, gutters: Option<NoteGutters>,
}

trait DiffBuildOps {
    fn has_notes(&self) -> bool;
    fn build_diff_view(&self, cfg: DiffViewConfig, p: &Pal, k: &rune_kit::Kit) -> El;
    fn wire_notes(&self, root: El) -> El;
    fn build_rail(&self, p: &Pal, root_key: &str, sticky_cap: bool) -> Option<(El, Option<El>)>;
    fn wire_host_width(&self, host: El) -> El;
}

const _: Option<&dyn DiffBuildOps> = None;

struct DiffBuildHooks<'a, S: 'static> {
    s: &'a S, get: &'a Get<S>, get_mut: &'a GetMut<S>,
    on_fetch_text: &'a Option<FetchText<S>>, file_counts: &'a Option<FileCounts<S>>,
    notes: &'a Option<Rc<dyn LineNotes<S>>>,
}

impl<S: 'static> DiffBuildOps for DiffBuildHooks<'_, S> {
    fn has_notes(&self) -> bool { self.notes.is_some() }

    fn build_diff_view(&self, cfg: DiffViewConfig, p: &Pal, k: &rune_kit::Kit) -> El {
        let (sg, sm, mg) = (self.get.clone(), self.get_mut.clone(), self.get.clone());
        let mut dv = DiffView::new(move |s: &S| &(sg)(s).state, move |s: &mut S| &mut (sm)(s).state)
            .key(cfg.key).look(cfg.look).syntax_theme(cfg.syntax).code_font(CODE_FONT)
            .fold_row(FoldRow::LineInfo).labels(diff_label).sticky_headers(cfg.sticky_cap)
            .whole(cfg.whole).header_height(cfg.header_h).scroll_bar_styled(cfg.bar)
            .marks(move |s: &S, f, at| (mg)(s).find_marks(f, at));
        if !cfg.hide_hdr { dv = bind_file_header(dv, *p, self.get.clone(), self.get_mut.clone(), self.file_counts.clone()); }
        if let Some(cb) = self.on_fetch_text.clone() { dv = dv.on_fetch_text(move |s: &mut S, f, _| cb(s, f)); }
        if let Some(vp) = cfg.viewport {
            let gm_vis = self.get_mut.clone();
            dv = dv.on_scroll_offset(move |pos| vp.on_scroll(pos))
                .on_visible_rows(move |s: &mut S, rows| on_diff_visible_rows((gm_vis)(s), rows));
        }
        if let (Some(notes), Some(gutters)) = (self.notes.clone(), cfg.gutters) {
            dv = bind_notes_hooks(dv, self.s, *p, self.get.clone(), notes, gutters);
        }
        dv.build(self.s, k)
    }

    fn wire_notes(&self, root: El) -> El {
        let Some(notes) = self.notes.clone() else { return root };
        let (n2, sel_get, sel_key) = (notes.clone(), self.get.clone(), root.key_ref().unwrap_or("").to_owned());
        root.on_selection_change(move |s: &mut S, change, tx| {
            let sel = extract_selection((sel_get)(s), change);
            notes.text_selection(s, &sel_key, change.dragging(), sel.as_ref().map(|(p, r, b)| (p.as_str(), *r, *b)), tx);
        }).on_pointer_move_local(move |s: &mut S, _, tx: &mut Tx| n2.pointer_moved(s, tx))
    }

    fn build_rail(&self, p: &Pal, root_key: &str, sticky_cap: bool) -> Option<(El, Option<El>)> {
        super::overview::build_rail(self.s, p, root_key, sticky_cap, self.get, self.get_mut, self.notes.as_deref())
    }

    fn wire_host_width(&self, host: El) -> El {
        let gm_w = self.get_mut.clone();
        host.on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
            if !(gm_w)(s).overview.on_host_width(r[2]) { tx.live_only(); }
        })
    }
}

#[inline(never)]
fn on_diff_visible_rows(doc: &DiffDocState, rows: Range<usize>) -> bool {
    let total = state_ops::row_count(&doc.state);
    doc.overview.on_visible_rows_changed(rows, total)
}

#[inline(never)]
fn build_diff_inner(st: &DiffDocState, p: &Pal, key: String, opts: DiffBuildOpts, ops: &dyn DiffBuildOps) -> El {
    let k = kit(p);
    let (hide_hdr, has_notes) = (st.hide_file_headers, ops.has_notes());
    let (show_overview, sticky_cap) = (opts.overview && !opts.whole, opts.sticky_headers && !hide_hdr);
    let cfg = DiffViewConfig {
        key, look: diff_look(p, &k), syntax: p.syntax.syntax(SyntaxTheme::from_kit(&k), p.diff_add, p.diff_del),
        bar: crate::scroll_bar(p), hide_hdr, sticky_cap,
        whole: opts.whole && state_ops::wrap(&st.state) && state_ops::row_count(&st.state) <= MAX_WHOLE_ROWS,
        header_h: if hide_hdr { 0.0 } else { HEADER_H },
        viewport: show_overview.then(|| st.overview.viewport_handle()),
        gutters: has_notes.then(|| NoteGutters::for_doc(st)),
    };
    let root = ops.build_diff_view(cfg, p, &k);
    let root = if has_notes { ops.wire_notes(root) } else { root };
    if !show_overview { return root; }
    // `DiffView::build_root` assigns `cfg.key` onto `root`; borrow it back instead of cloning `key`.
    let root_key = root.key_ref().unwrap_or("");
    let rail_pair = ops.build_rail(p, root_key, sticky_cap);
    let host = with_prefixed_key(root_key, "-overview-host", |hk| row().key(hk)).w_full().grow(1.0).min_h(0.0);
    let host = ops.wire_host_width(host).child(root.grow(1.0).min_w(0.0));
    match rail_pair { Some((rail, tooltip)) => host.child(rail).children(tooltip), None => host }
}

fn file_header_label(path: &str, status: FileStatus, adds: usize, dels: usize, collapsed: bool) -> String {
    let action = if collapsed { opencode_i18n::t!("rune.diff.expandFile") } else { opencode_i18n::t!("rune.diff.collapseFile") };
    let state = match status {
        FileStatus::Added => opencode_i18n::t!("ui.sessionReview.change.added"),
        FileStatus::Deleted => opencode_i18n::t!("ui.patch.action.deleted"),
        FileStatus::Renamed => opencode_i18n::t!("ui.patch.action.moved"),
        FileStatus::Copied => opencode_i18n::t!("common.copied"),
        FileStatus::Modified => opencode_i18n::t!("ui.sessionReview.change.modified"),
    };
    if adds > 0 || dels > 0 { format!("{path}, {state}, +{adds}, -{dels}, {action}") } else { format!("{path}, {state}, {action}") }
}

#[inline(never)]
fn toggle_file_collapsed(doc: &mut DiffDocState, f: usize, tx: &mut Tx) {
    tx.instant();
    let sticky = state_ops::sticky_file(&doc.state) == Some(f);
    let next = !state_ops::collapsed(&doc.state, f);
    state_ops::set_collapsed(&mut doc.state, f, next);
    if doc.find_open() { doc.refind(); }
    if sticky { state_ops::scroll_to_file(&mut doc.state, f, tx); }
}

#[inline(never)]
fn build_file_header_el(
    pal: &Pal, doc: &DiffDocState, f: usize, collapsed: bool,
    counts: &dyn Fn(&FileDiff) -> (usize, usize), wire: &dyn Fn(El) -> El,
) -> El {
    let Some(file) = state_ops::files(&doc.state).get(f) else { return el() };
    let (adds, dels) = counts(file);
    let lbl = file_header_label(file.path(), file.status, adds, dels, collapsed);
    wire(default_file_header(pal, file.path(), file.status, adds, dels).role("button").label(lbl).expanded(!collapsed))
}

fn bind_file_header<S: 'static>(dv: DiffView<S>, pal: Pal, get: Get<S>, get_mut: GetMut<S>, file_counts: Option<FileCounts<S>>) -> DiffView<S> {
    dv.file_header(move |s: &S, f, collapsed| {
        build_file_header_el(
            &pal, (get)(s), f, collapsed,
            &|file| file_counts.as_ref().map_or_else(|| (file.additions(), file.deletions()), |counts| counts(s, f, file)),
            &|header| {
                let (pm, pg) = (get_mut.clone(), get.clone());
                header.on_press(move |s: &mut S, tx: &mut Tx| toggle_file_collapsed((pm)(s), f, tx))
                    .drag_out(move |s: &S| state_ops::files(&(pg)(s).state).get(f).and_then(patch_drag))
            },
        )
    })
}

enum NoteGutters {
    Single { file: usize, width: f32 },
    Lazy,
}

impl NoteGutters {
    fn probe_width(state: &DiffState, file: usize) -> f32 {
        thread_local! {
            static PROBE: DiffView<DiffState> =
                DiffView::new(|s: &DiffState| s, |s: &mut DiffState| s).code_font(CODE_FONT);
        }
        PROBE.with(|dv| dv.annotation_gutter_w(state, file))
    }

    fn for_doc(st: &DiffDocState) -> Self {
        match state_ops::only(&st.state) {
            Some(file) => Self::Single { file, width: if file < state_ops::files(&st.state).len() { Self::probe_width(&st.state, file) } else { 0.0 } },
            None => Self::Lazy,
        }
    }

    fn width(&self, state: &DiffState, file: usize) -> f32 {
        match self {
            Self::Single { file: active, width } => if *active == file { *width } else { 0.0 },
            Self::Lazy => Self::probe_width(state, file),
        }
    }
}

fn bind_notes_hooks<S: 'static>(dv: DiffView<S>, s: &S, pal: Pal, get: Get<S>, notes: Rc<dyn LineNotes<S>>, gutters: NoteGutters) -> DiffView<S> {
    let quiet = notes.plus_quiet(s);
    let (sg, sn, cg, cn, mg, mn) = (get.clone(), notes.clone(), get.clone(), notes.clone(), get.clone(), notes.clone());
    dv.touch_select_code(true)
        .on_select_event(move |s: &mut S, ev: DiffSelectEvent, tx: &mut Tx| {
            let Some(path) = state_ops::files(&(sg)(s).state).get(ev.file).map(|f| f.path().to_owned()) else { return };
            sn.handoff(s, &path, select_event_handoff(ev), tx);
        })
        .comment_filter(move |_, _| !quiet)
        .on_comment(move |s: &mut S, range: LineRange, tx: &mut Tx| {
            if let Some(path) = state_ops::files(&(cg)(s).state).get(range.file).map(|f| f.path().to_owned()) { tx.instant(); cn.plus(s, &path, Some(range.start.side), range.start.line, tx); }
        })
        .marked_line(move |s: &S, f, side, line| state_ops::files(&(mg)(s).state).get(f).is_some_and(|file| mn.commented(s, file.path(), side, line)))
        .decorate_row(move |s: &S, meta: DiffRowMeta, row_el: El| {
            decorate_notes_row::<S>(s, &pal, (get)(s), notes.as_ref(), meta, &gutters, row_el)
        })
}

#[inline(never)]
fn select_event_handoff(ev: DiffSelectEvent) -> Handoff {
    match ev.phase {
        DiffSelectPhase::Active(r) => Handoff::Selected(r.map(diff_range)),
        DiffSelectPhase::Ended(r) => Handoff::Ended(r.map(diff_range)),
        DiffSelectPhase::SingleLineReclick(r) => Handoff::Unselected(diff_range(r)),
    }
}

#[inline(never)]
fn wrap_notes_row(pal: &Pal, doc: &DiffDocState, file: usize, gutters: &NoteGutters, items: (Vec<El>, Vec<El>), row_el: El) -> El {
    let ((old, new), gutter) = (items, gutters.width(&doc.state, file));
    let ann = match (state_ops::mode(&doc.state), state_ops::single_column(&doc.state, file)) {
        (DiffMode::Split, None) => {
            let half = |k: &str, list: Vec<El>| row().key(k).w_frac(0.5).min_w(0.0).items_stretch().child(el().key("buffer").w(gutter)).child(crate::notes::annotation_slots(list));
            row().key("annotation").w_full().items_stretch().fill(crate::notes::comment_bg(pal)).child(half("old", old)).child(half("new", new))
        }
        _ => crate::notes::annotation_row(pal, gutter, old.into_iter().chain(new).collect()),
    };
    col().w_full().child(row_el.key("line")).child(DiffView::<DiffState>::sticky_annotation(&doc.state, ann))
}

fn decorate_notes_row<S: 'static>(s: &S, pal: &Pal, doc: &DiffDocState, notes: &dyn LineNotes<S>, meta: DiffRowMeta, gutters: &NoteGutters, row_el: El) -> El {
    if meta.kind != DiffRowKind::Line { return row_el; }
    let Some(file) = state_ops::files(&doc.state).get(meta.file) else { return row_el };
    let path = file.path();
    if notes.pose_quiet(s, path) { return row_el; }
    let old_line = meta.old_line.filter(|&n| notes.has_annotations(s, pal, path, Side::Old, n));
    let new_line = meta.new_line.filter(|&n| notes.has_annotations(s, pal, path, Side::New, n));
    if old_line.is_none() && new_line.is_none() { return row_el; }
    let old = old_line.map_or_else(Vec::new, |n| notes.annotations(s, pal, path, Side::Old, n));
    let new = new_line.map_or_else(Vec::new, |n| notes.annotations(s, pal, path, Side::New, n));
    if old.is_empty() && new.is_empty() { return row_el; }
    wrap_notes_row(pal, doc, meta.file, gutters, (old, new), row_el)
}

fn extract_selection(doc: &DiffDocState, change: &rune::SelectionChange) -> Option<(String, crate::notes::LineRange, bool)> {
    let sel = change.selection().filter(|_| !change.dragging())?;
    let mut texts = sel.texts().iter().filter(|t| t.is_selected());
    let first = texts.next()?;
    let ((f, side, start), (ef, es, end)) = (decode_diff_selected(doc, first)?, decode_diff_selected(doc, texts.next_back().unwrap_or(first))?);
    if f != ef { return None; }
    let path = state_ops::files(&doc.state).get(f)?.path().to_owned();
    Some((path, crate::notes::LineRange { start, end, side: Some(side), end_side: (es != side).then_some(es) }, sel.backward()))
}

fn diff_look(p: &Pal, k: &rune_kit::Kit) -> DiffLook {
    let d = &p.diff;
    DiffLook::from_kit(k).bg(p.code_bg).text(p.syntax.parameter).muted(p.muted).faint(p.faint)
        .border(p.border).header(p.bg_base).hover(d.hover)
        .added(d.add_row, d.add_row, d.add_word).added_bar(d.add_bar).added_number(d.add_bar).added_count(p.success)
        .removed(d.del_row, d.del_row, d.del_word).removed_bar(d.del_bar).removed_number(d.del_bar).removed_count(p.danger)
        .separator(d.separator).empty(d.empty).selected(d.selected, d.selected).selection(p.timeline_selection).accent(p.interactive, Color::WHITE)
}

fn diff_label(label: DiffLabel<'_>) -> Option<String> {
    Some(match label {
        DiffLabel::List => opencode_i18n::t!("rune.diff.label").to_owned(),
        DiffLabel::Line { kind, number, text } => match kind {
            rune_kit::diff::LineKind::Added => opencode_i18n::t!("rune.a11y.diff.added", line = number, code = text),
            rune_kit::diff::LineKind::Removed => opencode_i18n::t!("rune.a11y.diff.removed", line = number, code = text),
            rune_kit::diff::LineKind::Context => opencode_i18n::t!("rune.a11y.diff.line", line = number, code = text),
        },
        // `DiffLabel::CommentLine` is a unit variant in `rune-kit-core` (no file/line payload).
        DiffLabel::CommentLine => opencode_i18n::t!("ui.lineComment.add").to_owned(),
        DiffLabel::NoNewlineAtEndOfFile => opencode_i18n::t!("rune.diff.noNewline").to_owned(),
        DiffLabel::ShowHiddenLines(n) => opencode_i18n::t!("rune.diff.showHidden", count = n),
        DiffLabel::ShowMoreLinesAbove(n) => opencode_i18n::t!("rune.diff.showAbove", count = n),
        DiffLabel::ShowMoreLinesBelow(n) => opencode_i18n::t!("rune.diff.showBelow", count = n),
        DiffLabel::ExpandFile => opencode_i18n::t!("rune.diff.expandFile").to_owned(),
        DiffLabel::CollapseFile => opencode_i18n::t!("rune.diff.collapseFile").to_owned(),
        DiffLabel::BinaryFile => opencode_i18n::t!("rune.diff.binary").to_owned(),
        DiffLabel::MovedWithoutChanges => opencode_i18n::t!("rune.diff.moved").to_owned(),
        DiffLabel::ModeChanged => opencode_i18n::t!("rune.diff.modeChanged").to_owned(),
        DiffLabel::EmptyFile => opencode_i18n::t!("rune.diff.empty").to_owned(),
        DiffLabel::NoChanges => opencode_i18n::t!("plugin.review.noChanges").to_owned(),
        _ => return None,
    })
}

fn decode_diff_selected(doc: &DiffDocState, t: &SelectedText) -> Option<(usize, Side, u32)> {
    let mut split_side = None;
    for seg in t.path().rsplit('/') {
        if seg == "old" { split_side = Some(Side::Old); continue; }
        if seg == "new" { split_side = Some(Side::New); continue; }
        let Some(rest) = seg.strip_prefix("df") else { continue };
        let (fs, suf) = rest.split_once('#').map_or(rest, |(b, _)| b).split_once('.')?;
        let (f, (&tag, num)) = (fs.parse::<usize>().ok()?, suf.as_bytes().split_first()?);
        let n: u32 = std::str::from_utf8(num).ok()?.parse().ok()?;
        let new_ln = || state_ops::row_of_line(&doc.state, f, Side::Old, n).and_then(|r| state_ops::row_meta(&doc.state, r)?.new_line);
        return match (tag, split_side) {
            (b'o', Some(Side::New)) => Some((f, Side::New, new_ln()?)),
            (b'o', _) => Some((f, Side::Old, n)),
            (b'n', _) => Some((f, Side::New, n)),
            (b'c', Some(Side::Old)) => Some((f, Side::Old, n)),
            (b'c', _) => Some((f, Side::New, new_ln().unwrap_or(n))),
            _ => None,
        };
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn patch_drag(file: &FileDiff) -> Option<rune::DragItem> {
    let (patch, name) = (file.patch(), std::path::Path::new(file.path()).file_name()?.to_string_lossy().into_owned());
    let dir = std::env::temp_dir().join("opencode-drag");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{name}.patch"));
    std::fs::write(&path, patch.as_bytes()).ok()?;
    Some(rune::DragItem::new().file(path).text(patch))
}

#[cfg(target_arch = "wasm32")]
fn patch_drag(file: &FileDiff) -> Option<rune::DragItem> { Some(rune::DragItem::new().text(file.patch())) }

// --- Narrow Review outer-scroll flattened virtual row renderer ---

#[inline]
pub(super) fn prefixed_row_key<'a>(prefix: Option<&str>, raw: &'a str, buf: &'a mut [u8; 96]) -> std::borrow::Cow<'a, str> {
    let Some(p) = prefix else { return std::borrow::Cow::Borrowed(raw) };
    let (pb, rb) = (p.as_bytes(), raw.as_bytes());
    if let Some(len) = pb.len().checked_add(rb.len()) && len <= buf.len() {
        buf[..pb.len()].copy_from_slice(pb);
        buf[pb.len()..len].copy_from_slice(rb);
        if let Ok(s) = std::str::from_utf8(&buf[..len]) {
            return std::borrow::Cow::Borrowed(s);
        }
    }
    std::borrow::Cow::Owned([p, raw].concat())
}

fn flat_offset(doc: &DiffDocState) -> usize { usize::from(doc.hide_file_headers && state_ops::row_meta(&doc.state, 0).is_some_and(|m| m.kind == DiffRowKind::FileHeader)) }
#[inline]
pub fn row_count(doc: &DiffDocState) -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        return super::split_bridge::row_count(doc);
    }
    #[cfg(not(target_arch = "wasm32"))]
    row_count_impl(doc)
}
pub(super) fn row_count_impl(doc: &DiffDocState) -> usize { state_ops::row_count(&doc.state).saturating_sub(flat_offset(doc)) }
#[inline]
pub fn row_key_into<'a>(doc: &DiffDocState, i: usize, buf: &'a mut [u8; 32]) -> Option<&'a str> {
    #[cfg(target_arch = "wasm32")]
    {
        return super::split_bridge::row_key_into(doc, i, buf);
    }
    #[cfg(not(target_arch = "wasm32"))]
    row_key_into_impl(doc, i, buf)
}
pub(super) fn row_key_into_impl<'a>(doc: &DiffDocState, i: usize, buf: &'a mut [u8; 32]) -> Option<&'a str> { state_row_key_into(doc, i + flat_offset(doc), buf) }

fn format_row_key_into(m: DiffRowMeta, buf: &mut [u8; 32]) -> Option<&str> {
    let written = {
        let mut cur: &mut [u8] = buf;
        drop(match m.kind {
            DiffRowKind::FileHeader => write!(cur, "df{}", m.file),
            DiffRowKind::FileNote => write!(cur, "df{}.note", m.file),
            DiffRowKind::Gap(g) => write!(cur, "df{}.g{g}", m.file),
            DiffRowKind::Line => match (m.old_line, m.new_line) {
                (Some(o), Some(_)) => write!(cur, "df{}.c{o}", m.file),
                (Some(o), None) => write!(cur, "df{}.o{o}", m.file),
                (None, Some(n)) => write!(cur, "df{}.n{n}", m.file),
                (None, None) => write!(cur, "df{}.r{}", m.file, m.index),
            },
        });
        32 - cur.len()
    };
    std::str::from_utf8(&buf[..written]).ok()
}

fn state_row_key_into<'a>(doc: &DiffDocState, state_idx: usize, buf: &'a mut [u8; 32]) -> Option<&'a str> {
    format_row_key_into(state_ops::row_meta(&doc.state, state_idx)?, buf)
}

#[inline]
pub fn row_base_height(doc: &DiffDocState, i: usize) -> f32 {
    #[cfg(target_arch = "wasm32")]
    {
        return super::split_bridge::row_base_height(doc, i);
    }
    #[cfg(not(target_arch = "wasm32"))]
    row_base_height_impl(doc, i)
}
pub(super) fn row_base_height_impl(doc: &DiffDocState, i: usize) -> f32 {
    match state_ops::row_meta(&doc.state, i + flat_offset(doc)).map(|m| m.kind) { Some(DiffRowKind::FileHeader) => HEADER_H, Some(DiffRowKind::FileNote) => NOTE_H, Some(DiffRowKind::Gap(_)) => GAP_H, _ => LINE_H }
}

fn style_narrow_code_text(ct: El, l: &CodeLook) -> El {
    ct.font(l.mono).color(l.plain).span_radius(3.0).selectable(true).selection_color(l.selection)
}
