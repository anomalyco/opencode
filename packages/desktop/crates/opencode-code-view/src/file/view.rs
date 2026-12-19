//! Virtualized single-file viewer [`CodeViewer`], sharing [`CodeLook`] and syntax highlighting with [`DiffViewer`](crate::DiffViewer).

use std::ops::Range;
use std::rc::Rc;

use rune::{
    Anim, Color, Drag, El, GrowthSpec, Phase, ScrollSpec, Tx, col, memo, rich, row, text,
};
use rune_kit::ScrollBar;
use rune_kit::diff::Side;
use opencode_ui::palette::Pal;

mod gutter;

use gutter::{StackKey, band_gutter_overlay, gutter_base, gutter_hitbox, line_may_break_vertically};
use super::pose::PoseRoute;
use super::state::{CodeDocState, Content, FileLineSelection, FileMatch};
use crate::notes::{Handoff, LineNotes, LineRange};
use crate::{CodeLook, EDGE_FADE, LINE_H, TraceHooks, expand_tabs};

const INSTANT: Anim = Anim::INSTANT;
/// Hard UTF-8 byte ceiling shaped per visual line in `code_col_base` so multi-megabyte minified
/// single-line files never allocate ~80 MB in the text shaper. Oversized lines window around the
/// active Find match when present; full raw lines stay untouched in `SourceLines` for gutter line
/// selection copy, whole-line text `selection_copy`, and Find.
const MAX_SHAPED_LINE_BYTES: usize = 4096;
/// Line-count ceiling for exact bounded-window `content_width` measurement when a file contains
/// lines exceeding `MAX_SHAPED_LINE_BYTES`.
const EXACT_WIDTH_SCAN_MAX_LINES: usize = 512;

type Get<S> = Rc<dyn Fn(&S) -> &CodeDocState>;
type GetMut<S> = Rc<dyn Fn(&mut S) -> &mut CodeDocState>;

pub struct CodeViewer<S> {
    key: String,
    get: Get<S>,
    get_mut: GetMut<S>,
    notes: Option<Rc<dyn LineNotes<S>>>,
    trace: Option<TraceHooks>,
    pose: PoseRoute,
}

impl<S: 'static> CodeViewer<S> {
    pub fn new(
        key: impl Into<String>,
        get: impl Fn(&S) -> &CodeDocState + 'static,
        get_mut: impl Fn(&mut S) -> &mut CodeDocState + 'static,
    ) -> Self {
        Self::from_parts(key.into(), Rc::new(get), Rc::new(get_mut))
    }

    fn from_parts(key: String, get: Get<S>, get_mut: GetMut<S>) -> Self {
        Self {
            key,
            get,
            get_mut,
            notes: None,
            trace: None,
            pose: PoseRoute::Baseline,
        }
    }

    /// Line comments on the file (`enableLineSelection`, `enableGutterUtility`, annotations).
    pub fn notes(mut self, notes: Rc<dyn LineNotes<S>>) -> Self {
        self.notes = Some(notes);
        self
    }

    /// Optional view/row build instrumentation hooks.
    pub fn trace(mut self, hooks: TraceHooks) -> Self {
        self.trace = Some(hooks);
        self
    }

    /// Marks this viewer as the narrow Files source route of the `PoseOnly` scroll pilot, with
    /// the host's layer for it while the host certifies this file as the window's one owner.
    /// The layer attaches only while the document is eligible
    /// (`CodeDocState::pose_scroll_eligible`) and its line comments are quiet
    /// (`LineNotes::pose_quiet`); otherwise the view draws as before.
    pub fn pose_scroll(mut self, layer: Option<rune::present::RetainedLayerId>) -> Self {
        self.pose = PoseRoute::Pilot(layer);
        self
    }

    pub fn build(self, s: &S, p: &Pal) -> El {
        let st = (self.get)(s);
        let look = CodeLook::new(p);

        let root_key = self.key.clone();
        let scroll_key = format!("{root_key}-scroll");
        if let Some(t) = self.trace {
            (t.view)();
        }

        if let Some(view) = non_text_view(st, &look, p, &root_key) {
            return view;
        }

        let wrap = st.wrap();
        st.begin_build();
        let content_w = if wrap { 0.0 } else { content_width(&look, st) };
        let count = st.line_count();
        let key_get = self.get.clone();
        // Pierre's file starts at its first line (`--diffs-gap-block: 0`, session-ui
        // `pierre/index.ts:329`), and Desktop's file tab leaves 160 px of the panel under the last
        // (`gui-plugins/src/file/view.tsx:480`, `pb-40`).
        let bar = crate::scroll_bar(p);
        if st.scroll.needs_seed() {
            let rows_key = format!("{scroll_key}/rows");
            st.scroll.seed_from_layout(&scroll_key, &rows_key);
        }
        let v_over = st.scroll.v_overflows();
        let pad_r = if v_over { bar.strip() } else { 0.0 };
        // Track `overflow_w` for `sticky_x` invalidation while keeping `list.min_w(content_w)`
        // unchanged; omitting `sticky_left(0.0)` when content fits keeps lines `PaintKeep`-reusable.
        let wide_cols = st.wide_columns().min(MAX_SHAPED_LINE_BYTES as u32 * crate::TAB.max(2) + 2);
        let wide_w = look.number_w(st.digits()) + (wide_cols + 2) as f32 * look.adv;
        let overflow_w = if wrap { 0.0 } else { content_w.max(wide_w) };
        let sticky_x = !wrap && st.scroll.h_overflows(overflow_w, pad_r);
        st.scroll.begin_build(overflow_w, pad_r, v_over, sticky_x);
        let path: Rc<str> = Rc::from(st.path());
        let a11y_active = opencode_ui::style::a11y_active();
        let (notes_version, quiet, pose_quiet) = self.notes.as_deref().map_or((0, false, true), |n| {
            (n.version(s, &path), n.plus_quiet_on(s, &path), n.pose_quiet(s, &path))
        });
        let cursor_in_view = st.sync_cursor_in_view();
        let inner = Rc::new(Inner { look, pal: *p, v: self, sticky_x, path, a11y_active, cursor_in_view, notes_version, quiet, pose_quiet });
        let rows_get = inner.v.get.clone();
        let rows_mut = inner.v.get_mut.clone();
        let mut list = col()
            .key("rows")
            .w_full()
            .pb(160.0)
            .pr(pad_r)
            .growth(GrowthSpec::default())
            .selection_group(true)
            .role("list")
            .label_static(opencode_i18n::t!("rune.file.contents"))
            .on_layout_tx(move |s: &mut S, r, tx| {
                let st = rows_get(s);
                if st.scroll.on_rows_layout(r[2], r[3], !st.wrap()) {
                    let d = rows_mut(s);
                    d.rev = d.rev.wrapping_add(1);
                } else {
                    tx.live_only();
                }
            });
        if a11y_active {
            list = list.caret_browsing(true).tab_index(-1).no_focus_ring();
        }
        if count > 0 && !cursor_in_view {
            let fg = inner.v.get_mut.clone();
            list = list.focusable(true).tab_index(0).landmark_entry().no_focus_ring().on_focus_change(move |s: &mut S, focused, tx| {
                if !focused { tx.live_only(); return; }
                let d = fg(s);
                let Some(to) = d.first_visible_line() else { return };
                d.cursor = to;
                d.rev = d.rev.wrapping_add(1);
                tx.focus(format!("cl{to}"), tx.focus_visible());
            });
        }
        if !wrap {
            // `w_full()` fills the viewport when wider than `content_w`; `min_w(content_w)`
            // expands horizontally when narrower—no raw viewport width `layout_with` needed.
            list = list.min_w(content_w);
        }
        if let Some(notes) = inner.v.notes.clone() {
            let get = inner.v.get.clone();
            list = crate::notes::observe(list, root_key.clone(), notes, move |s, _| Some(get(s).path()));
        }
        let bands = count.div_ceil(crate::prepared::BAND_LINES as usize);
        let (build_inner, vis_get, vis_mut) = (inner.clone(), inner.v.get.clone(), inner.v.get_mut.clone());
        let list = list
            .virtual_rows_key_with(bands, LINE_H * crate::prepared::BAND_LINES as f32, move |s: &S, b, emit| key_get(s).emit_band_key(b, emit), move |s: &S, b| build_inner.band(s, b))
            .virtual_overscan(0.5, 0.25)
            .virtual_rows_version((st.keys_rev, sticky_x, a11y_active, st.web_syntax_version()))
            .on_visible_rows(move |s: &mut S, range| {
                if !vis_get(s).on_visible_bands(range) { return false; }
                let d = vis_mut(s);
                d.rev = d.rev.wrapping_add(1);
                true
            });

        let gutter_w = if wrap { 0.0 } else { inner.look.number_w(st.digits()) };
        let view_get = inner.v.get.clone();
        let view_mut = inner.v.get_mut.clone();
        let pose = inner.v.pose.certify(st, || inner.pose_quiet);
        let root = wrap_scroll(
            root_key, scroll_key, wrap, gutter_w, p, bar, list, view_get, view_mut, pose,
        );
        match inner.v.notes.clone() {
            Some(notes) => root.on_pointer_move_local(move |s: &mut S, _, tx: &mut Tx| notes.pointer_moved(s, tx)),
            None => root,
        }
    }
}

fn non_text_view(st: &CodeDocState, look: &CodeLook, p: &Pal, root_key: &str) -> Option<El> {
    match st.content() {
        Content::Loading => Some(
            col()
                .key(root_key.to_owned())
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(p.bg_base)
                .center()
                .child(text(opencode_i18n::t!("rune.file.loading")).font(look.label).color(look.muted)),
        ),
        // A read that failed says so, and why, rather than "not found" (`files::FilePayload::Failed`).
        Content::Failed { what, why } => Some(
            col()
                .key(root_key.to_owned())
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(p.bg_base)
                .center()
                .gap(4.0)
                .px(24.0)
                .child(text(what.clone()).key("file-read-failed").font(look.label).color(p.text))
                .child(text(why.clone()).font(look.label).color(look.muted).wrap().max_w(448.0).align(rune::Align::Center)),
        ),
        Content::Missing => {
            let name = opencode_kit::path::basename(st.path());
            Some(
                col()
                    .key(root_key.to_owned())
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .fill(p.bg_base)
                    .center()
                    .child(text(opencode_i18n::t!("plugin.file.tab.notFound", name = name)).font(look.label).color(look.muted)),
            )
        }
        Content::Binary { size } => Some(
            col()
                .key(root_key.to_owned())
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(p.bg_base)
                .center()
                .child(
                    text(opencode_i18n::t!("rune.file.binary", size = *size))
                        .font(look.label)
                        .color(look.muted),
                ),
        ),
        Content::Text { .. } => None,
    }
}

/// UTF-8 byte window `start..end` (at most `MAX_SHAPED_LINE_BYTES`) shaped for line `raw`,
/// centered around the active Find match (or first match) when a match lies past byte 4,096.
fn shaped_line_window(raw: &str, line_matches: (&[FileMatch], Option<usize>)) -> (usize, usize) {
    if raw.len() <= MAX_SHAPED_LINE_BYTES {
        return (0, raw.len());
    }
    let (matches, active) = line_matches;
    let anchor = active
        .and_then(|idx| matches.get(idx))
        .or_else(|| matches.first())
        .map(|m| (m.start as usize).min(raw.len()));
    let half = MAX_SHAPED_LINE_BYTES / 2;
    let raw_start = match anchor {
        Some(at) if at >= half => at.saturating_sub(half).min(raw.len().saturating_sub(MAX_SHAPED_LINE_BYTES)),
        _ => 0,
    };
    let start = raw.ceil_char_boundary(raw_start);
    let end = raw.floor_char_boundary(start.saturating_add(MAX_SHAPED_LINE_BYTES).min(raw.len()));
    let end = if end > start { end } else { raw.ceil_char_boundary((start + 1).min(raw.len())) };
    (start, end)
}

fn content_width(look: &CodeLook, st: &CodeDocState) -> f32 {
    let raw_cols = st.columns();
    let cols = if raw_cols <= MAX_SHAPED_LINE_BYTES as u32 {
        raw_cols
    } else if st.line_count() <= EXACT_WIDTH_SCAN_MAX_LINES {
        let mut max_cols = 0u32;
        for i in 0..st.line_count() {
            let n = (i + 1) as u32;
            let raw = st.line(n).unwrap_or("");
            if raw.len() <= MAX_SHAPED_LINE_BYTES {
                if raw.len().saturating_mul(crate::TAB as usize) > max_cols as usize {
                    max_cols = max_cols.max(crate::visual_columns(raw));
                }
            } else {
                let (s, e) = shaped_line_window(raw, st.line_matches(n));
                let ellipses = u32::from(s > 0) + u32::from(e < raw.len());
                max_cols = max_cols.max(crate::visual_columns(&raw[s..e]).saturating_add(ellipses));
            }
        }
        max_cols
    } else {
        MAX_SHAPED_LINE_BYTES as u32 + 2
    };
    look.number_w(st.digits()) + (cols + 2) as f32 * look.adv
}

#[allow(clippy::too_many_arguments)]
fn wrap_scroll<S: 'static>(
    root_key: String,
    scroll_key: String,
    wrap: bool,
    gutter_w: f32,
    p: &Pal,
    bar: rune_kit::ScrollBarStyle,
    list: El,
    get: Rc<dyn Fn(&S) -> &CodeDocState>,
    get_mut: Rc<dyn Fn(&mut S) -> &mut CodeDocState>,
    pose: PoseRoute,
) -> El {
    let scroll = col()
        .key(scroll_key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_layout_tx(move |s: &mut S, r, tx| {
            let st = get(s);
            if st.scroll.on_view_layout(r[2], r[3], !st.wrap()) {
                let d = get_mut(s);
                d.rev = d.rev.wrapping_add(1);
            } else {
                tx.live_only();
            }
        })
        .scroll(ScrollSpec { stick_bottom: false });
    let scroll = if wrap {
        // `El::retained_layer` goes on before `scroll_bar_styled` registers the native scroll
        // chrome, as Files HTML's certified view does.
        let scroll = scroll.child(list);
        let scroll = match pose.spec().filter(|_| opencode_ui::scroller::use_legacy_retained_layer()) {
            Some(spec) => scroll.retained_layer(spec),
            None => scroll,
        };
        scroll.scroll_bar_styled(bar)
    } else {
        scroll
            .scroll_xy()
            .scroll_edge_fade(EDGE_FADE)
            .child(list)
            .scroll_bars_xy_styled(bar, bar.horizontal().track_offset(gutter_w, 0.0))
    };
    if let PoseRoute::Pilot(_) = pose {
        return super::pose::pilot_root(root_key, p.bg_base, scroll);
    }
    // The rows on `background-stronger`, the panel's own background under them.
    col().key(root_key).w_full().grow(1.0).min_h(0.0).fill(p.bg_base).child(scroll)
}

fn row_matches_hash(st: &CodeDocState, n: u32) -> u64 {
    let (matches, active) = st.line_matches(n);
    if matches.is_empty() {
        return 0;
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    (matches, active).hash(&mut h);
    let out = h.finish();
    if out == 0 { 1 } else { out }
}

const PREINTERNED_LINE_KEYS: usize = 1024;

fn line_key_rc(n: u32) -> Rc<str> {
    let idx = n as usize;
    if idx == 0 || idx > PREINTERNED_LINE_KEYS {
        return Rc::from(StackKey::line(n).as_str());
    }
    thread_local! {
        static CACHE: Box<[Rc<str>]> = (1..=PREINTERNED_LINE_KEYS as u32)
            .map(|i| Rc::from(StackKey::line(i).as_str()))
            .collect();
    }
    CACHE.with(|table| Rc::clone(&table[idx - 1]))
}

fn wrap_ellipses<T>(
    shown: &str,
    lead: bool,
    trail: bool,
    spans: &mut T,
    on_lead: impl FnOnce(&mut T, u32),
    on_trail: impl FnOnce(&mut T, usize, usize),
) -> String {
    let ell = '…'.len_utf8();
    let mut buf = String::with_capacity(shown.len() + usize::from(lead) * ell + usize::from(trail) * ell);
    if lead {
        buf.push('…');
        on_lead(spans, ell as u32);
    }
    buf.push_str(shown);
    if trail {
        let a = buf.len();
        buf.push('…');
        on_trail(spans, a, buf.len());
    }
    buf
}

fn code_col_base(l: &CodeLook, st: &CodeDocState, n: u32) -> El {
    let raw = st.line(n).unwrap_or("");
    let (line_matches, active_match) = st.line_matches(n);
    let (win_start, win_end) = shaped_line_window(raw, (line_matches, active_match));
    let lead_ell = win_start > 0;
    let trail_ell = win_end < raw.len();
    let truncated = lead_ell || trail_ell;
    let shaped = &raw[win_start..win_end];
    let cap = shaped.len();
    let src_key = StackKey::source_file(n);
    let has_visible_matches = if truncated {
        line_matches
            .iter()
            .any(|m| (m.start as usize).max(win_start) < (m.end as usize).min(win_end))
    } else {
        !line_matches.is_empty()
    };
    let fast_spans = (!truncated && !has_visible_matches && !shaped.contains('\t')).then(|| {
        let chunk = st.chunk_of_pooled(n);
        let off = (n.saturating_sub(1) % crate::CHUNK_LINES) as usize;
        l.chunk_color_spans(chunk.as_deref(), off, cap)
    }).flatten();
    let mut code_txt = if let Some(cspans) = fast_spans {
        if cspans.is_empty() { text(shaped) } else { text(shaped).color_spans_shared(cspans) }
    } else {
        let mut hl = st.highlights(n);
        if truncated {
            hl.retain_mut(|(r, _)| {
                let (a, b) = (r.start.max(win_start), r.end.min(win_end));
                if a < b { *r = (a - win_start)..(b - win_start); true } else { false }
            });
        }
        if !has_visible_matches && let Some(cspans) = l.color_spans(cap, &hl, &[], None) {
            let (shown, mut cspans) = crate::expand_tabs_color_cow(shaped, cspans);
            if truncated {
                let buf = wrap_ellipses(&shown, lead_ell, trail_ell, &mut cspans, |out, shift| {
                    for sp in out.iter_mut() { sp.start = sp.start.saturating_add(shift); sp.end = sp.end.saturating_add(shift); }
                    out.insert(0, rune::ColorSpan::new(0, shift, l.faint));
                }, |out, a, b| out.push(rune::ColorSpan::new(a as u32, b as u32, l.faint)));
                text(buf).color_spans_shared(Rc::from(cspans))
            } else if cspans.is_empty() { text(shown) } else { text(shown).color_spans_shared(Rc::from(cspans)) }
        } else {
            let match_bgs: Vec<(Range<usize>, Color)> = line_matches
                .iter()
                .enumerate()
                .filter_map(|(idx, m)| {
                    let (ms, me) = (m.start as usize, m.end as usize);
                    let a = if truncated { ms.max(win_start) } else { ms };
                    let b = if truncated { me.min(win_end) } else { me };
                    let bg = if active_match == Some(idx) {
                        l.active_match_bg
                    } else {
                        l.match_bg
                    };
                    (a < b).then(|| ((a - win_start)..(b - win_start), bg))
                })
                .collect();
            let (shown, mut spans) = expand_tabs(shaped, l.spans(cap, &hl, &match_bgs, None));
            let buf = if truncated {
                wrap_ellipses(&shown, lead_ell, trail_ell, &mut spans, |out, shift| {
                    for sp in out.iter_mut() { sp.start = sp.start.saturating_add(shift); sp.end = sp.end.saturating_add(shift); }
                    out.insert(0, rune::Span { color: Some(l.faint), ..rune::Span::new(0, shift as usize) });
                }, |out, a, b| out.push(rune::Span { color: Some(l.faint), ..rune::Span::new(a, b) }))
            } else { shown };
            rich(buf, spans)
        }
    };
    code_txt = code_txt
        .font(l.mono)
        .color(l.plain)
        .selectable(true)
        .selection_color(l.selection)
        .key(src_key.as_str());
    code_txt = if st.wrap() { code_txt.w_full().wrap_anywhere() } else { code_txt.single_line() };
    let mut cell = col().grow(1.0).min_w(0.0).px(l.adv).child(code_txt);
    if truncated {
        // Whole-line text selection (e.g. triple-click + Copy) copies the full raw line via O(1)
        // `Arc`-shared `SourceLines`; gutter selection also copies the full raw line.
        let source = st.source.clone();
        cell = cell.selection_copy(move |sel| {
            let whole = sel.texts().iter().any(rune::SelectedText::is_selected)
                && sel.texts().iter().all(|t| t.is_whole() || t.is_empty());
            whole.then(|| source.line(n).unwrap_or("").to_owned())
        });
    }
    cell
}

struct Inner<S> {
    look: CodeLook,
    pal: Pal,
    v: CodeViewer<S>,
    sticky_x: bool,
    path: Rc<str>,
    a11y_active: bool,
    cursor_in_view: bool,
    notes_version: u64,
    quiet: bool,
    pose_quiet: bool,
}

impl<S: 'static> Inner<S> {
    /// Line `n` as the keyboard and a screen reader meet it: the view's one Tab stop is the
    /// cursor's line, Up and Down move it (`CodeDocState::line_key`), each line says its number
    /// and its code, and Return or C opens a comment on it, as the `+` does under the pointer.
    /// No ring in the viewer (`packages/session-ui/src/components/file.css`): the keyboard's line
    /// shows as the pointer's does, by its fill.
    fn line_stop(&self, st: &CodeDocState, n: u32, cursor: bool, el: El) -> El {
        let get_mut = self.v.get_mut.clone();
        let notes = self.v.notes.clone();
        let path = self.path.clone();
        let mut stopped = el.focusable(true).tab_index(if cursor { 0 } else { -1 }).focus_fill(self.look.hover).no_focus_ring().role("listitem");
        if cursor { stopped = stopped.landmark_entry(); }
        if self.a11y_active {
            stopped = stopped.label(opencode_i18n::t!(
                "rune.a11y.diff.line",
                line = n,
                code = st.line(n).unwrap_or("").trim()
            ));
        }
        stopped.on_key(move |s: &mut S, ev: &rune::KeyEvent, tx: &mut Tx| {
            let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
            let comment = plain && (ev.key == rune::Key::Enter || matches!(&ev.key, rune::Key::Text(t) if t.eq_ignore_ascii_case("c")));
            if comment && let Some(notes) = &notes {
                notes.plus(s, &path, None, n, tx);
                return true;
            }
            let st = get_mut(s);
            // A line focused by a press is not the cursor's line yet, so it is not the viewer's
            // Tab stop: Tab would leave from the old cursor line's place (Shift+Tab from a
            // pressed line 2 landed on line 1). The cursor comes here first, then the key again.
            if ev.key == rune::Key::Tab && st.cursor != n {
                st.cursor = n;
                tx.send_key(ev.clone());
                return true;
            }
            st.cursor = n;
            st.line_key(ev, tx)
        })
    }

    fn band(&self, s: &S, b: usize) -> El {
        let st = (self.v.get)(s);
        let first = b * crate::prepared::BAND_LINES as usize;
        let last = ((b + 1) * crate::prepared::BAND_LINES as usize).min(st.line_count());
        let band_len = last.saturating_sub(first);
        if band_len == 0 {
            return col().w_full();
        }
        let mut can_coalesce = !st.wrap() && band_len > 1 && band_len <= 32;
        if can_coalesce {
            for i in first..last {
                if line_may_break_vertically(st.line((i + 1) as u32).unwrap_or(""), MAX_SHAPED_LINE_BYTES) {
                    can_coalesce = false;
                    break;
                }
            }
        }
        if can_coalesce && !self.pose_quiet && let Some(notes) = &self.v.notes {
            for i in first..last {
                if notes.has_annotations(s, &self.pal, &self.path, Side::New, (i + 1) as u32) {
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
                let commented = self
                    .v
                    .notes
                    .as_ref()
                    .is_some_and(|notes| notes.commented(s, &self.path, Side::New, n));
                if st.selection().is_some_and(|sel| sel.contains(n)) || commented {
                    sel_mask |= 1u32 << (i - first);
                }
            }
            out = out.child(self.row(s, i, coalesce_gutter));
        }
        if coalesce_gutter {
            out = out.child(band_gutter_overlay(
                &self.look,
                st.digits(),
                (first + 1) as u32,
                last as u32,
                sel_mask,
                self.sticky_x,
            ));
        }
        out
    }

    fn row(&self, s: &S, i: usize, omit_gutter_text: bool) -> El {
        let st = (self.v.get)(s);
        let n = (i + 1) as u32;
        st.note_mounted_row(n);
        if let Some(t) = self.v.trace
            && (t.on)()
        {
            (t.row)(&format!("{}-scroll", self.v.key), n);
        }
        // A commented line shows as selected (`[data-comment-selected]`, session-ui
        // `pierre/index.ts:180-196`).
        // Per-file `(notes_version, quiet)` come from `CodeViewer::build`; per-line flags run here.
        let (notes_version, quiet) = (self.notes_version, self.quiet);
        let commented = self.v.notes.as_ref().is_some_and(|notes| notes.commented(s, &self.path, Side::New, n));
        let selected = st.selection().is_some_and(|sel| sel.contains(n)) || commented;
        // Find lights rows by what each holds, so a key rebuilds only rows whose matches moved.
        let matches = row_matches_hash(st, n);
        let lid = st.line_id(n);
        let hl_hash = st.highlight_hash(n);
        let row_memo_key = StackKey::row(lid);
        let cursor = st.clamped_cursor() == n;
        let tab_stop = cursor && self.cursor_in_view;
        let hovered = st.hovered_line() == Some(n);
        memo(
            row_memo_key.as_str(),
            (
                self.look.version,
                &*self.path,
                st.digits(),
                n,
                hl_hash,
                matches,
                notes_version,
                (st.wrap(), self.sticky_x, self.a11y_active, selected, quiet, cursor, tab_stop, hovered, omit_gutter_text),
            ),
            || {
                let line_key = line_key_rc(n);
                let items = self.v.notes.as_ref().map_or_else(Vec::new, |notes| notes.annotations(s, &self.pal, &self.path, Side::New, n));
                let show_plus = hovered || cursor || commented || !items.is_empty();
                let line = self.line_row(st, n, hl_hash, matches, selected, quiet, show_plus, omit_gutter_text);
                let line = self.line_stop(st, n, tab_stop, line).key(line_key);
                let wrap_row = col().w_full().child(line);
                let needs_height = !omit_gutter_text
                    && (st.wrap()
                        || !items.is_empty()
                        || line_may_break_vertically(
                            st.line(n).unwrap_or(""),
                            MAX_SHAPED_LINE_BYTES,
                        ));
                let wrap_row = if items.is_empty() {
                    wrap_row
                } else {
                    wrap_row.child(crate::notes::annotation_row(&self.pal, self.look.number_w(st.digits()), items))
                };
                if needs_height {
                    let get_mut = self.v.get_mut.clone();
                    // `CodeDocState::heights` is only read by line-number drag gestures (`drag_to_offset`),
                    // never during `view()`, so keep height updates `live_only`.
                    crate::report_height(wrap_row, move |s: &mut S, h| {
                        let _ = get_mut(s).heights.record(n, h);
                        false
                    })
                } else {
                    st.heights.remove(n);
                    wrap_row
                }
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn line_row(
        &self,
        st: &CodeDocState,
        n: u32,
        hl_hash: u64,
        matches: u64,
        selected: bool,
        quiet: bool,
        show_plus: bool,
        omit_gutter_text: bool,
    ) -> El {
        let l = &self.look;
        let fill = if selected { l.selected } else { l.bg };
        let num_color = if selected { l.selected_number } else { l.faint };
        let get_mut = self.v.get_mut.clone();
        let notes = self.v.notes.clone();
        let drag_path = self.path.clone();
        let gutter = if omit_gutter_text {
            gutter_hitbox(l, st, fill, self.sticky_x)
        } else {
            gutter_base(l, st, n, fill, num_color, self.sticky_x)
        }
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            tx.instant();
            let st = get_mut(s);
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
            let Some(notes) = &notes else { return };
            if let (true, Some(line)) = (ended, unselect) {
                return notes.handoff(s, &drag_path, Handoff::Unselected(file_range(line)), tx);
            }
            if before.map(file_range) != after {
                notes.handoff(s, &drag_path, Handoff::Selected(after), tx);
            }
            if ended {
                notes.handoff(s, &drag_path, Handoff::Ended(after), tx);
            }
        });

        let code_col = memo(
            "code",
            (l.version, &*self.path, st.wrap(), n, hl_hash, matches),
            || {
                let notes = self.v.notes.clone();
                let get_mut = self.v.get_mut.clone();
                let tap_path = self.path.clone();
                code_col_base(l, st, n).on_background_press(move |s: &mut S, tx: &mut Tx| {
                    if !tx.touch_tap() {
                        return;
                    }
                    let st = get_mut(s);
                    let before = st.selection().map(file_range);
                    st.click_code(n);
                    let after = st.selection().map(file_range);
                    if let Some(notes) = &notes {
                        if before != after {
                            notes.handoff(s, &tap_path, Handoff::Selected(after), tx);
                        }
                        notes.handoff(s, &tap_path, Handoff::Ended(after), tx);
                    }
                })
            },
        );

        let mut line = row()
            .w_full()
            .min_h(LINE_H)
            .items_start()
            .fill(fill)
            .role("listitem")
            .child(gutter)
            // The pointer's click, not a control: the keyboard selects and comments by the line's row.
            .child(code_col);
        if let Some(notes) = self.v.notes.as_ref().filter(|_| !quiet) {
            let hover_mut = self.v.get_mut.clone();
            line = line.hover_group().on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
                if hover_mut(s).set_hovered_line(n, inside) {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            });
            if show_plus {
                let notes = notes.clone();
                let path = self.path.clone();
                line = line.child(crate::notes::plus_button(
                    &self.pal,
                    l.number_w(st.digits()),
                    opencode_i18n::t!("ui.lineComment.submit"),
                    move |s: &mut S, tx: &mut Tx| {
                        notes.plus(s, &path, None, n, tx);
                    },
                ));
            }
        }
        // A selected line keeps its fill under the pointer, as session-ui sets it outright; and
        // a line redrawn under a still pointer has lost its hover until it moves.
        if selected || quiet {
            return line;
        }
        line.hover(l.hover).hover_motion(INSTANT, INSTANT)
    }
}

/// A file view's selected lines as a comment's (a file's lines have no side).
fn file_range(sel: FileLineSelection) -> LineRange {
    LineRange { start: sel.start, end: sel.end, side: None, end_side: None }
}
