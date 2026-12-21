//! Virtualized diff component [`DiffViewer`] backed by [`rune_kit::diff::DiffView`], plus
//! [`DiffRowRenderer`] for narrow Review's outer-scroll flattened virtual list.

use std::cell::RefCell;
use std::io::Write as _;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::UI;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, Drag, El, Icon, Key, Phase, SelectedText, TextStyle, Tx, col, el, icon, memo, rich, row, text};
use rune_kit::diff::{
    DiffHighlightProvider, DiffLabel, DiffLook, DiffMode, DiffRowKind, DiffRowMeta, DiffSelectEvent,
    DiffSelectPhase, DiffState, DiffView, EXPAND_STEP, Expand, FileDiff, FileStatus, FoldRow,
    LineKind, LineRange, LineRef, Side,
};
use rune_kit::syntax::SyntaxTheme;

use super::state::DiffDocState;
use crate::notes::{Handoff, LineNotes, diff_range};
use crate::{BAR_W, CodeLook, GAP_H, HEADER_H, LINE_H, NOTE_H, expand_tabs};

type Get<S> = Rc<dyn Fn(&S) -> &DiffDocState>;
type GetMut<S> = Rc<dyn Fn(&mut S) -> &mut DiffDocState>;
type FetchText<S> = Rc<dyn Fn(&mut S, usize)>;
type FileCounts<S> = Rc<dyn Fn(&S, usize, &FileDiff) -> (usize, usize)>;
type NotesWithPath<S> = Option<(Rc<dyn LineNotes<S>>, Rc<str>)>;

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
    key: String,
    get: Get<S>,
    get_mut: GetMut<S>,
    sticky_headers: bool,
    whole: bool,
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
    fn wire_notes(&self, root: El, root_key: &str) -> El;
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

    fn wire_notes(&self, root: El, root_key: &str) -> El {
        let Some(notes) = self.notes.clone() else { return root };
        let (n2, sel_get, sel_key) = (notes.clone(), self.get.clone(), root_key.to_owned());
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
    let total = doc.row_count();
    doc.overview.on_visible_rows_changed(rows, total)
}

#[inline(never)]
fn build_diff_inner(st: &DiffDocState, p: &Pal, key: String, opts: DiffBuildOpts, ops: &dyn DiffBuildOps) -> El {
    let k = kit(p);
    let (hide_hdr, root_key, has_notes) = (st.hide_file_headers, key.clone(), ops.has_notes());
    let (show_overview, sticky_cap) = (opts.overview && !opts.whole, opts.sticky_headers && !hide_hdr);
    let cfg = DiffViewConfig {
        key, look: diff_look(p, &k), syntax: p.syntax.syntax(SyntaxTheme::from_kit(&k), p.diff_add, p.diff_del),
        bar: crate::scroll_bar(p), hide_hdr, sticky_cap,
        whole: opts.whole && st.wrap() && st.row_count() <= MAX_WHOLE_ROWS,
        header_h: if hide_hdr { 0.0 } else { HEADER_H },
        viewport: show_overview.then(|| st.overview.viewport_handle()),
        gutters: has_notes.then(|| NoteGutters::for_doc(st)),
    };
    let root = ops.build_diff_view(cfg, p, &k);
    let root = if has_notes { ops.wire_notes(root, &root_key) } else { root };
    if !show_overview { return root; }
    let rail_pair = ops.build_rail(p, &root_key, sticky_cap);
    let host = with_prefixed_key(&root_key, "-overview-host", |hk| row().key(hk)).w_full().grow(1.0).min_h(0.0);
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
    let sticky = doc.sticky_file() == Some(f);
    doc.state.set_collapsed(f, !doc.state.collapsed(f));
    if doc.find_open() { doc.refind(); }
    if sticky { doc.state.scroll_to_file(f, tx); }
}

#[inline(never)]
fn build_file_header_el(
    pal: &Pal, doc: &DiffDocState, f: usize, collapsed: bool,
    counts: &dyn Fn(&FileDiff) -> (usize, usize), wire: &dyn Fn(El) -> El,
) -> El {
    let Some(file) = doc.files().get(f) else { return el() };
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
                    .drag_out(move |s: &S| (pg)(s).files().get(f).and_then(patch_drag))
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
        match st.only() {
            Some(file) => Self::Single { file, width: if file < st.files().len() { Self::probe_width(&st.state, file) } else { 0.0 } },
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
            let Some(path) = (sg)(s).files().get(ev.file).map(|f| f.path().to_owned()) else { return };
            sn.handoff(s, &path, select_event_handoff(ev), tx);
        })
        .comment_filter(move |_, _| !quiet)
        .on_comment(move |s: &mut S, range: LineRange, tx: &mut Tx| {
            if let Some(path) = (cg)(s).files().get(range.file).map(|f| f.path().to_owned()) { tx.instant(); cn.plus(s, &path, Some(range.start.side), range.start.line, tx); }
        })
        .marked_line(move |s: &S, f, side, line| (mg)(s).files().get(f).is_some_and(|file| mn.commented(s, file.path(), side, line)))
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
    let ann = match (doc.mode(), doc.state.single_column(file)) {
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
    let Some(file) = doc.files().get(meta.file) else { return row_el };
    let (old, new) = (meta.old_line.map_or_else(Vec::new, |n| notes.annotations(s, pal, file.path(), Side::Old, n)), meta.new_line.map_or_else(Vec::new, |n| notes.annotations(s, pal, file.path(), Side::New, n)));
    if old.is_empty() && new.is_empty() { return row_el; }
    wrap_notes_row(pal, doc, meta.file, gutters, (old, new), row_el)
}

fn extract_selection(doc: &DiffDocState, change: &rune::SelectionChange) -> Option<(String, crate::notes::LineRange, bool)> {
    let sel = change.selection().filter(|_| !change.dragging())?;
    let mut texts = sel.texts().iter().filter(|t| t.is_selected());
    let first = texts.next()?;
    let ((f, side, start), (ef, es, end)) = (decode_diff_selected(doc, first)?, decode_diff_selected(doc, texts.next_back().unwrap_or(first))?);
    if f != ef { return None; }
    let path = doc.files().get(f)?.path().to_owned();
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
        let new_ln = || doc.row_of_line(f, Side::Old, n).and_then(|r| doc.row_meta(r)?.new_line);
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
fn fmt_u32(mut n: u32, buf: &mut [u8; 16]) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("")
}

#[inline]
fn prefixed_row_key<'a>(prefix: Option<&str>, raw: &'a str, buf: &'a mut [u8; 96]) -> std::borrow::Cow<'a, str> {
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

fn flat_offset(doc: &DiffDocState) -> usize { usize::from(doc.hide_file_headers && doc.row_meta(0).is_some_and(|m| m.kind == DiffRowKind::FileHeader)) }
pub fn row_count(doc: &DiffDocState) -> usize { doc.row_count().saturating_sub(flat_offset(doc)) }
pub fn row_key_into<'a>(doc: &DiffDocState, i: usize, buf: &'a mut [u8; 32]) -> Option<&'a str> { state_row_key_into(doc, i + flat_offset(doc), buf) }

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
    format_row_key_into(doc.row_meta(state_idx)?, buf)
}

pub fn row_base_height(doc: &DiffDocState, i: usize) -> f32 {
    match doc.row_meta(i + flat_offset(doc)).map(|m| m.kind) { Some(DiffRowKind::FileHeader) => HEADER_H, Some(DiffRowKind::FileNote) => NOTE_H, Some(DiffRowKind::Gap(_)) => GAP_H, _ => LINE_H }
}

pub struct DiffRowRenderer<S> {
    viewer_key: String,
    pal: Pal,
    look: Rc<CodeLook>,
    get: Get<S>,
    get_mut: GetMut<S>,
    notes: Option<Rc<dyn LineNotes<S>>>,
    key_prefix: Option<Rc<str>>,
    cached_path: RefCell<Option<Rc<str>>>,
}

static EXPAND_ALL: Icon = Icon {
    name: "oc-narrow-expand-all",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M11.47 9.47a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0l-4-4a.75.75 0 1 1 1.06-1.06L8 12.94zM7.526 1.418a.75.75 0 0 1 1.004.052l4 4a.75.75 0 1 1-1.06 1.06L8 3.06 4.53 6.53a.75.75 0 1 1-1.06-1.06l4-4z"/>"#,
};

struct NarrowRowCfg<'a> { viewer_key: &'a str, pal: &'a Pal, look: &'a CodeLook, key_prefix: Option<&'a str> }
struct NarrowLineCtx { meta: DiffRowMeta, idx: usize, gutter: f32, side: Side, line_no: Option<u32>, selected: bool }
enum NarrowKey { Ignore, Comment, Navigate }

trait NarrowRowOps {
    fn wire_gap(&self, file: usize, gap: usize, btn: El, words: El) -> (El, El);
    fn commented(&self, path: &str, side: Side, line: u32) -> bool;
    fn notes_version(&self, path: &str) -> Option<(u64, bool)>;
    fn plus_quiet_on(&self, path: &str) -> bool;
    fn annotations(&self, path: &str, meta: DiffRowMeta) -> Vec<El>;
    fn share_path(&self, path: &str) -> Option<Rc<str>>;
    fn wire_drag(&self, el: El, file: usize, idx: usize, at: LineRef, path: Option<Rc<str>>) -> El;
    fn plus_button(&self, gutter: f32, label: &str, path: Rc<str>, side: Side, ln: u32) -> Option<El>;
    fn wire_line_key_and_height(&self, row_el: El, meta: DiffRowMeta, side: Side, line_no: Option<u32>, path: Option<Rc<str>>) -> El;
}

const _: Option<&dyn NarrowRowOps> = None;

struct NarrowRowHooks<'a, S: 'static> { r: &'a DiffRowRenderer<S>, s: &'a S }

impl<S: 'static> NarrowRowOps for NarrowRowHooks<'_, S> {
    fn wire_gap(&self, f: usize, gap: usize, btn: El, words: El) -> (El, El) {
        let (gm1, gm2, dir) = (self.r.get_mut.clone(), self.r.get_mut.clone(), if gap == 0 { Expand::Up } else { Expand::Down });
        (
            btn.on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); (gm1)(s).state.request_expand(f, gap, if tx.mods().shift { Expand::All } else { dir }); }),
            words.on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); (gm2)(s).state.request_expand_around(f, gap); }),
        )
    }
    fn commented(&self, path: &str, side: Side, line: u32) -> bool { self.r.notes.as_ref().is_some_and(|n| n.commented(self.s, path, side, line)) }
    fn notes_version(&self, path: &str) -> Option<(u64, bool)> { self.r.notes.as_ref().map(|n| (n.version(self.s, path), n.plus_quiet_on(self.s, path))) }
    fn plus_quiet_on(&self, path: &str) -> bool { self.r.notes.as_ref().is_some_and(|n| n.plus_quiet_on(self.s, path)) }
    fn annotations(&self, path: &str, meta: DiffRowMeta) -> Vec<El> {
        let Some(nc) = &self.r.notes else { return Vec::new() };
        meta.old_line.into_iter().flat_map(|n| nc.annotations(self.s, &self.r.pal, path, Side::Old, n))
            .chain(meta.new_line.into_iter().flat_map(|n| nc.annotations(self.s, &self.r.pal, path, Side::New, n))).collect()
    }
    fn share_path(&self, path: &str) -> Option<Rc<str>> { self.r.notes.is_some().then(|| share_path(&self.r.cached_path, path)) }
    fn wire_drag(&self, el: El, f: usize, idx: usize, at: LineRef, path: Option<Rc<str>>) -> El {
        bind_narrow_drag(el, self.r.get_mut.clone(), self.r.notes.clone().zip(path), f, idx, at)
    }
    fn plus_button(&self, gutter: f32, label: &str, path: Rc<str>, side: Side, ln: u32) -> Option<El> {
        let nc = self.r.notes.clone()?;
        Some(crate::notes::plus_button(&self.r.pal, gutter, label, move |s: &mut S, tx: &mut Tx| nc.plus(s, &path, Some(side), ln, tx)))
    }
    fn wire_line_key_and_height(&self, row_el: El, meta: DiffRowMeta, side: Side, line_no: Option<u32>, path: Option<Rc<str>>) -> El {
        let (gm_h, gm_k, prefix_k, notes_k) = (self.r.get_mut.clone(), self.r.get_mut.clone(), self.r.key_prefix.clone(), self.r.notes.clone().zip(path));
        let stopped = row_el.on_key(move |s: &mut S, ev: &rune::KeyEvent, tx: &mut Tx| match classify_narrow_key(ev) {
            NarrowKey::Ignore => false,
            NarrowKey::Comment => {
                if let (Some((nc, path_k)), Some(ln)) = (&notes_k, line_no) { nc.plus(s, path_k, Some(side), ln, tx); true } else { false }
            }
            NarrowKey::Navigate => narrow_line_key((gm_k)(s), prefix_k.as_deref(), &ev.key, tx),
        });
        crate::report_height(stopped, move |s: &mut S, h| { record_narrow_height((gm_h)(s), meta, h); false })
    }
}

#[inline(never)]
fn share_path(cache: &RefCell<Option<Rc<str>>>, path: &str) -> Rc<str> {
    let mut slot = cache.borrow_mut();
    if let Some(existing) = slot.as_ref() && existing.as_ref() == path { return Rc::clone(existing); }
    let rc: Rc<str> = Rc::from(path);
    *slot = Some(Rc::clone(&rc));
    rc
}

#[inline(never)]
fn classify_narrow_key(ev: &rune::KeyEvent) -> NarrowKey {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift { return NarrowKey::Ignore; }
    if ev.key == Key::Enter || matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("c")) { return NarrowKey::Comment; }
    NarrowKey::Navigate
}

#[inline(never)]
fn record_narrow_height(doc: &DiffDocState, meta: DiffRowMeta, h: f32) {
    let mut buf = [0u8; 32];
    doc.heights.record(format_row_key_into(meta, &mut buf).unwrap_or("df-stale"), h);
}

impl<S: 'static> DiffRowRenderer<S> {
    #[inline]
    pub fn row(&self, s: &S, i: usize) -> El {
        let cfg = NarrowRowCfg { viewer_key: &self.viewer_key, pal: &self.pal, look: &self.look, key_prefix: self.key_prefix.as_deref() };
        narrow_row_inner(&cfg, (self.get)(s), i, &NarrowRowHooks { r: self, s })
    }
}

#[inline(never)]
fn narrow_row_inner(cfg: &NarrowRowCfg<'_>, doc: &DiffDocState, i: usize, ops: &dyn NarrowRowOps) -> El {
    let idx = i + flat_offset(doc);
    let (Some(meta), mut buf) = (doc.row_meta(idx), [0u8; 32]) else { return el() };
    let Some(file) = doc.files().get(meta.file) else { return el() };
    let raw = format_row_key_into(meta, &mut buf).unwrap_or("df-stale");
    let mut key_buf = [0u8; 96];
    let key = prefixed_row_key(cfg.key_prefix, raw, &mut key_buf);
    let (gutter, locale) = (cfg.look.number_w(file.last_line().max(1).ilog10().saturating_add(1).max(3)), opencode_i18n::locale().id());
    match meta.kind {
        DiffRowKind::FileHeader => el(),
        DiffRowKind::FileNote => memo(&key, (cfg.viewer_key, cfg.look.version, locale, doc.rev()), || narrow_note(cfg.look, file, gutter)),
        DiffRowKind::Gap(gap) => {
            let hidden = doc.hidden(meta.file, gap).unwrap_or(0);
            memo(&key, (cfg.viewer_key, cfg.look.version, locale, doc.rev(), hidden), || {
                build_narrow_gap(cfg.pal, cfg.look, hidden, doc.can_expand(meta.file), gutter, &|b, w| ops.wire_gap(meta.file, gap, b, w))
            })
        }
        DiffRowKind::Line => {
            let (path, (side, line_no)) = (file.path(), match (meta.old_line, meta.new_line) { (Some(o), None) => (Side::Old, Some(o)), (_, n) => (Side::New, n) });
            let sel = row_in_selection(doc, meta.file, idx);
            let commented = line_no.is_some_and(|ln| ops.commented(path, side, ln));
            let nver = ops.notes_version(path);
            let hl_ver = line_no.map_or(0, |n| doc.syntax.line_version(meta.file, LineRef::new(side, n)));
            memo(&key, (cfg.viewer_key, cfg.look.version, locale, doc.rev(), doc.wrap(), sel, commented, nver, hl_ver), || {
                build_narrow_line_inner(cfg, doc, path, NarrowLineCtx { meta, idx, gutter, side, line_no, selected: sel || commented }, ops)
            })
        }
    }
}

fn narrow_note(l: &CodeLook, file: &FileDiff, gutter: f32) -> El {
    let lbl = if file.binary { DiffLabel::BinaryFile } else if matches!(file.status, FileStatus::Renamed | FileStatus::Copied) { DiffLabel::MovedWithoutChanges } else if file.old_mode != file.new_mode { DiffLabel::ModeChanged } else if matches!(file.status, FileStatus::Added | FileStatus::Deleted) { DiffLabel::EmptyFile } else { DiffLabel::NoChanges };
    let msg = diff_label(lbl).unwrap_or_default();
    row().w_full().h(NOTE_H).center_y().pl(gutter + l.adv).fill(l.bg).role("note").label(msg.clone()).child(text(msg).font(l.mono_small).color(l.muted))
}

type WireGap<'a> = &'a dyn Fn(El, El) -> (El, El);

#[inline(never)]
fn build_narrow_gap(p: &Pal, l: &CodeLook, hidden: u32, expandable: bool, gutter: f32, wire: WireGap<'_>) -> El {
    let label = if hidden == 1 { "1 unmodified line".to_owned() } else { format!("{hidden} unmodified lines") };
    let (ty, mut inner) = (UI.lh(GAP_H), row().key("inner").h(GAP_H).center_y().gap(l.adv));
    if hidden > 0 && expandable {
        let btn = row().key("expand").w(gutter).h(GAP_H).center().fill(p.diff.separator).role("button")
            .label(opencode_i18n::t!("rune.diff.showHidden", count = hidden.min(EXPAND_STEP))).child(icon(&EXPAND_ALL, 16.0).color(p.faint));
        let words = text(label.clone()).key("words").font(ty).color(p.faint).role("button").label(label.clone());
        let (btn, words) = wire(btn, words);
        inner = inner.child(btn).child(words);
    } else {
        inner = inner.pl(l.adv).child(text(label.clone()).font(ty).color(p.faint));
    }
    row().w_full().h(GAP_H).fill(p.diff.separator).role("group").label(label).child(inner)
}

#[inline(never)]
fn build_narrow_line_inner(cfg: &NarrowRowCfg<'_>, doc: &DiffDocState, path: &str, ctx: NarrowLineCtx, ops: &dyn NarrowRowOps) -> El {
    let NarrowLineCtx { meta, idx, gutter, side, line_no, selected } = ctx;
    let ((kind, line_text, changes, no_nl), l) = (resolve_unified_line(doc, meta, side, line_no), cfg.look);
    let tint = match kind { LineKind::Added => Some(&l.add), LineKind::Removed => Some(&l.del), LineKind::Context => None };
    let (bg, fg) = (if selected { l.selected } else { tint.map_or(l.bg, |t| t.line) }, if selected { l.selected_number } else { tint.map_or(l.faint, |t| t.number) });
    let path_rc = ops.share_path(path);
    let mut num_buf = [0u8; 16];
    let mut num = row().key("nn").w(gutter).min_h(LINE_H).self_stretch().pr(l.adv).justify_end().items_start()
        .children(tint.map(|t| el().key("bar").absolute(0.0, 0.0).w(BAR_W).h_full().fill(t.bar)))
        .children(line_no.map(|n| text(fmt_u32(n, &mut num_buf)).font(l.mono).color(fg)));
    if let Some(at) = line_no.map(|n| LineRef::new(side, n)) { num = ops.wire_drag(num, meta.file, idx, at, path_rc.clone()); }
    let has_word_bgs = tint.is_some() && !changes.is_empty();
    let fast_spans = (!has_word_bgs && !line_text.contains('\t')).then(|| match line_no {
        Some(n) => {
            let ch = doc.syntax.chunk_of(meta.file, side, n);
            l.chunk_color_spans(ch.as_deref(), (n.saturating_sub(1) % crate::CHUNK_LINES) as usize, line_text.len())
        }
        None => Some(crate::highlight::empty_color_spans()),
    }).flatten();
    let mut ct = if let Some(cspans) = fast_spans {
        if cspans.is_empty() { text(line_text) } else { text(line_text).color_spans_shared(cspans) }
    } else {
        let hl = line_no.map_or_else(Default::default, |n| doc.line_highlights(meta.file, LineRef::new(side, n), line_text));
        if !has_word_bgs && let Some(cspans) = l.color_spans(line_text.len(), &hl.runs, &[], None) {
            let (shown, cspans) = crate::expand_tabs_color_cow(line_text, cspans);
            if cspans.is_empty() { text(shown) } else { text(shown).color_spans_shared(Rc::from(cspans)) }
        } else {
            let bgs: Vec<_> = tint.map_or_else(Vec::new, |t| changes.iter().cloned().map(|rg| (rg, t.word)).collect());
            let (shown, spans) = expand_tabs(line_text, l.spans(line_text.len(), &hl.runs, &bgs, tint.map(|t| (t.word, t.word_text))));
            rich(shown, spans)
        }
    }.font(l.mono).color(l.plain).span_radius(3.0).selectable(true).selection_color(l.selection);
    let wrap = doc.wrap();
    ct = if wrap { ct.w_full().wrap_anywhere() } else { ct.single_line() };
    if let Some(n) = line_no { ct = ct.key(crate::notes::text_key(meta.file, Some(side), n)); }
    let mut code = col().key("code").grow(1.0).px(l.adv).child(ct).children(no_nl.then(|| text(opencode_i18n::t!("rune.diff.noNewline")).font(l.mono).color(l.plain).opacity(0.6).key("eof")));
    if wrap { code = code.min_w(0.0); }
    let mut line_el = row().w_full().min_h(LINE_H).items_start().fill(bg).child(num).child(code);
    if let (Some(ln), Some(po)) = (line_no, path_rc.as_ref()) && !ops.plus_quiet_on(path) {
        let comment_label = format!("{}: {path}:{ln}", opencode_i18n::t!("ui.lineComment.add"));
        line_el = line_el.hover_group().children(ops.plus_button(gutter, &comment_label, Rc::clone(po), side, ln));
    }
    if !selected && kind == LineKind::Context { line_el = line_el.hover(l.hover); }
    let row_el = if path_rc.is_some() {
        let items = ops.annotations(path, meta);
        if items.is_empty() { line_el } else { col().w_full().child(line_el.key("line")).child(crate::notes::annotation_row(cfg.pal, gutter, items)) }
    } else {
        line_el
    };
    let a11y = match (kind, line_no) {
        (LineKind::Added, Some(n)) => opencode_i18n::t!("rune.a11y.diff.added", line = n, code = line_text.trim()),
        (LineKind::Removed, Some(n)) => opencode_i18n::t!("rune.a11y.diff.removed", line = n, code = line_text.trim()),
        (_, n) => opencode_i18n::t!("rune.a11y.diff.line", line = n.unwrap_or(0), code = line_text.trim()),
    };
    let stopped = row_el.focusable(true).tab_index(-1).focus_fill(l.hover).no_focus_ring().role("listitem").label(a11y);
    ops.wire_line_key_and_height(stopped, meta, side, line_no, path_rc)
}

fn resolve_narrow_line_key(doc: &DiffDocState, foc: &str, buf: &mut [u8; 32]) -> Option<usize> {
    let is_match = |r: usize, buf: &mut [u8; 32]| {
        doc.row_meta(r).is_some_and(|m| m.kind == DiffRowKind::Line)
            && state_row_key_into(doc, r, buf) == Some(foc)
    };
    if foc.len() < buf.len() {
        let rest = foc.strip_prefix("df")?;
        let (fs, suf) = rest.split_once('.')?;
        let (file, (&tag, num)) = (fs.parse::<usize>().ok()?, suf.as_bytes().split_first()?);
        if file >= doc.files().len() {
            return None;
        }
        let num = std::str::from_utf8(num).ok()?;
        match tag {
            b'r' => {
                let r = num.parse::<usize>().ok()?;
                return is_match(r, buf).then_some(r);
            }
            b'c' | b'o' | b'n' => {
                let line = num.parse::<u32>().ok()?;
                if doc.is_file_monotonic(file) {
                    let side = if tag == b'n' { Side::New } else { Side::Old };
                    return doc.row_of_line(file, side, line).filter(|&r| is_match(r, buf));
                }
            }
            _ => return None,
        }
    }
    (0..doc.row_count()).find(|&r| is_match(r, buf))
}

fn narrow_line_key(doc: &DiffDocState, prefix: Option<&str>, key: &Key, tx: &mut Tx) -> bool {
    let Some(foc) = tx.focused().and_then(|k| match prefix { Some(p) => k.strip_prefix(p), None => Some(k) }) else { return false };
    let (mut buf, n) = ([0u8; 32], doc.row_count());
    let Some(at) = resolve_narrow_line_key(doc, foc, &mut buf) else { return false };
    let is_line = |r: usize| doc.row_meta(r).is_some_and(|m| m.kind == DiffRowKind::Line);
    let to = match key {
        Key::Down => (at + 1..n).find(|&r| is_line(r)),
        Key::Up => (0..at).rev().find(|&r| is_line(r)),
        Key::Home => (0..n).find(|&r| is_line(r)),
        Key::End => (0..n).rev().find(|&r| is_line(r)),
        Key::PageDown => (at + 1..n).filter(|&r| is_line(r)).take(20).last(),
        Key::PageUp => (0..at).rev().filter(|&r| is_line(r)).take(20).last(),
        _ => return false,
    };
    if let Some(to) = to && let Some(rk) = state_row_key_into(doc, to, &mut buf) {
        let target = prefix.map_or_else(|| rk.to_owned(), |p| [p, rk].concat());
        tx.instant(); tx.scroll_into_view(target.clone()); tx.focus(target, true);
    }
    true
}

fn narrow_row_from(doc: &DiffDocState, from: usize, mut y: f32) -> usize {
    let (max_r, mut buf) = (doc.row_count().saturating_sub(1), [0u8; 32]);
    let mut r = from.min(max_r);
    let est = |i: usize, buf: &mut [u8; 32]| {
        if !doc.heights.is_empty() && let Some(k) = state_row_key_into(doc, i, buf) && let Some(h) = doc.heights.get(k) { return h; }
        match doc.row_meta(i).map(|m| m.kind) { Some(DiffRowKind::FileHeader) => HEADER_H, Some(DiffRowKind::FileNote) => NOTE_H, Some(DiffRowKind::Gap(_)) => GAP_H, _ => LINE_H }
    };
    while y < 0.0 && r > 0 { r -= 1; y += est(r, &mut buf); }
    while r < max_r { let h = est(r, &mut buf); if y < h { break; } y -= h; r += 1; }
    r
}

#[inline(never)]
fn on_narrow_drag(doc: &mut DiffDocState, f: usize, idx: usize, at: LineRef, d: &Drag, tx: &mut Tx) -> Option<Handoff> {
    tx.instant();
    let next = match d.phase {
        Phase::Down => Some(if tx.mods().shift && let Some(p) = doc.selection().filter(|r| r.file == f) { LineRange { file: f, start: p.start, end: at } } else { LineRange::line(f, at) }),
        Phase::Move => doc.row_meta(narrow_row_from(doc, idx, d.y)).filter(|m| m.file == f)
            .and_then(|m| Some((m, m.new_line.or(m.old_line)?, doc.selection()?)))
            .map(|(m, ln, cur)| LineRange { file: f, start: cur.start, end: LineRef::new(if m.new_line.is_some() { Side::New } else { Side::Old }, ln) }),
        Phase::Up => None,
    };
    if let Some(sel) = next { doc.state.set_selection(Some(sel)); Some(Handoff::Selected(Some(diff_range(sel)))) }
    else if matches!(d.phase, Phase::Up) && !d.cancelled() { Some(Handoff::Ended(doc.selection().map(diff_range))) }
    else { None }
}

fn bind_narrow_drag<S: 'static>(el: El, gm: GetMut<S>, notes: NotesWithPath<S>, f: usize, idx: usize, at: LineRef) -> El {
    el.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
        let handoff = on_narrow_drag((gm)(s), f, idx, at, d, tx);
        if let (Some((n, path)), Some(h)) = (&notes, handoff) { n.handoff(s, path, h, tx); }
    })
}

fn row_in_selection(doc: &DiffDocState, file: usize, idx: usize) -> bool {
    doc.selection().filter(|r| r.file == file).and_then(|r| {
        let (a, b) = (doc.row_of_line(r.file, r.start.side, r.start.line)?, doc.row_of_line(r.file, r.end.side, r.end.line)?);
        Some((a.min(b)..=a.max(b)).contains(&idx))
    }).unwrap_or(false)
}

fn resolve_unified_line<'a>(doc: &'a DiffDocState, m: DiffRowMeta, side: Side, line_no: Option<u32>) -> (LineKind, &'a str, &'a [Range<usize>], bool) {
    let Some(n) = line_no else { return (LineKind::Context, "", &[], false) };
    let (file, n64) = (&doc.files()[m.file], u64::from(n));
    let h = file.hunks.partition_point(|hk| hk.end_u64(side) <= n64);
    let in_hk = |hk: &'a rune_kit::diff::Hunk| hk.lines.iter().find(|l| l.number(side) == Some(n));
    let found = file.hunks.get(h).filter(|hk| hk.first_u64(side) <= n64).and_then(in_hk)
        .or_else(|| (!doc.is_file_monotonic(m.file)).then(|| file.hunks.iter().find_map(in_hk)).flatten());
    match found {
        Some(l) => (l.kind, &l.text, &l.changes, l.no_newline),
        None => (LineKind::Context, doc.line_text(m.file, LineRef::new(side, n)).unwrap_or(""), &[], false),
    }
}