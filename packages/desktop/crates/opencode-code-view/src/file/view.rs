//! Virtualized single-file viewer [`CodeViewer`], sharing [`CodeLook`] and syntax highlighting with [`DiffViewer`](crate::DiffViewer).

use std::ops::Range;
use std::rc::Rc;

use rune::{Color, Drag, El, KeyEvent, PointerEvent, Tx, col, rich, text};
use rune_kit::diff::Side;
use opencode_ui::palette::Pal;

mod build;
mod gutter;

use build::{CodeBuildOps, CodeRowOps, CodeTrace, CodeViewMeta};
use gutter::StackKey;
use super::pose::PoseRoute;
use super::state::{CodeDocState, Content, FileMatch};
use crate::notes::LineNotes;
use crate::{CodeLook, LINE_H, TraceHooks, expand_tabs};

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
    pub(super) key: String,
    pub(super) get: Get<S>,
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

    /// Marks this viewer as the narrow Files source route of the `PoseOnly` scroll pilot so it
    /// keeps the stationary root and stage wrapper.
    pub fn pose_scroll(mut self) -> Self {
        self.pose = PoseRoute::Pilot;
        self
    }

    #[inline]
    pub fn build(self, s: &S, p: &Pal) -> El {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::build_viewer(self, s, p);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.build_impl(s, p)
    }

    pub(super) fn build_impl(self, s: &S, p: &Pal) -> El {
        let st = (self.get)(s);
        let hooks = CodeBuildHooks {
            s,
            key: &self.key,
            get: &self.get,
            get_mut: &self.get_mut,
            notes: &self.notes,
            trace: self.trace,
        };
        build::build_code_view(st, p, &self.key, self.trace, self.pose, &hooks)
    }
}

struct CodeBuildHooks<'a, S: 'static> {
    s: &'a S,
    key: &'a str,
    get: &'a Get<S>,
    get_mut: &'a GetMut<S>,
    notes: &'a Option<Rc<dyn LineNotes<S>>>,
    trace: Option<TraceHooks>,
}

impl<S: 'static> CodeBuildOps for CodeBuildHooks<'_, S> {
    fn notes_meta(&self, path: &str) -> (u64, bool, bool) {
        self.notes.as_deref().map_or((0, false, true), |n| {
            (n.version(self.s, path), n.plus_quiet_on(self.s, path), n.pose_quiet(self.s, path))
        })
    }

    fn wire_rows_layout(&self, list: El) -> El {
        let (rows_get, rows_mut) = (self.get.clone(), self.get_mut.clone());
        list.on_layout_tx(move |s: &mut S, r, tx| {
            if build::on_rows_layout(rows_get(s), r, tx) {
                build::bump_rev(rows_mut(s));
            }
        })
    }

    fn wire_list_focus(&self, list: El) -> El {
        let fg = self.get_mut.clone();
        list.on_focus_change(move |s: &mut S, focused, tx| {
            if !focused {
                tx.live_only();
                return;
            }
            build::on_list_focus(fg(s), tx);
        })
    }

    fn observe_notes(&self, list: El, root_key: &str) -> El {
        let Some(notes) = self.notes.clone() else { return list };
        let get = self.get.clone();
        crate::notes::observe(list, root_key.to_owned(), notes, move |s, _| Some(get(s).path()))
    }

    fn wire_virtual_bands(&self, list: El, bands: usize, meta: CodeViewMeta) -> El {
        let key_get = self.get.clone();
        let build_inner = Rc::new(Inner {
            meta,
            trace_scroll_key: self.trace.is_some().then(|| format!("{}-scroll", self.key)),
            get: self.get.clone(),
            get_mut: self.get_mut.clone(),
            notes: self.notes.clone(),
            trace: self.trace,
        });
        list.virtual_rows_key_with(
            bands,
            LINE_H * crate::prepared::BAND_LINES as f32,
            move |s: &S, b, emit| key_get(s).emit_band_key(b, emit),
            move |s: &S, b| build_inner.band(s, b),
        )
    }

    fn wire_visible_rows(&self, list: El) -> El {
        let (vis_get, vis_mut) = (self.get.clone(), self.get_mut.clone());
        list.on_visible_rows(move |s: &mut S, range| {
            if !vis_get(s).on_visible_bands(range) {
                return false;
            }
            build::bump_rev(vis_mut(s));
            true
        })
    }

    fn wire_scroll_layout(&self, scroll: El) -> El {
        let (get, get_mut) = (self.get.clone(), self.get_mut.clone());
        scroll.on_layout_tx(move |s: &mut S, r, tx| {
            if build::on_view_layout(get(s), r, tx) {
                build::bump_rev(get_mut(s));
            }
        })
    }

    fn wire_pointer_move(&self, root: El) -> El {
        let Some(notes) = self.notes.clone() else {
            return root;
        };
        let (move_get, move_mut) = (self.get.clone(), self.get_mut.clone());
        let (leave_get, leave_mut) = (self.get.clone(), self.get_mut.clone());
        root.on_pointer_move_local(move |s: &mut S, ev: PointerEvent, tx: &mut Tx| {
            if let Some(next) = build::pending_pointer_hover(move_get(s), [ev.x, ev.y]) {
                build::apply_hovered_line(move_mut(s), next, tx);
            } else {
                tx.live_only();
            }
            tx.chain_step(|tx| notes.pointer_moved(s, tx));
        })
        .on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
            if inside || !build::on_root_hover_leave(leave_get(s)) {
                tx.live_only();
                return;
            }
            build::apply_hovered_line(leave_mut(s), None, tx);
        })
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

#[inline(never)]
fn scan_max_cols(st: &CodeDocState) -> u32 {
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
}

fn content_width(look: &CodeLook, st: &CodeDocState) -> f32 {
    let raw_cols = st.columns();
    let cols = if raw_cols <= MAX_SHAPED_LINE_BYTES as u32 {
        raw_cols
    } else if st.line_count() <= EXACT_WIDTH_SCAN_MAX_LINES {
        match st.max_cols_cache.get() {
            Some((cid, epoch, cached)) if cid == st.content_id && epoch == st.pose_epoch => cached,
            _ => {
                let max_cols = scan_max_cols(st);
                st.max_cols_cache.set(Some((st.content_id, st.pose_epoch, max_cols)));
                max_cols
            }
        }
    } else {
        MAX_SHAPED_LINE_BYTES as u32 + 2
    };
    look.number_w(st.digits()) + (cols + 2) as f32 * look.adv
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
    meta: CodeViewMeta,
    trace_scroll_key: Option<String>,
    get: Get<S>,
    get_mut: GetMut<S>,
    notes: Option<Rc<dyn LineNotes<S>>>,
    trace: Option<TraceHooks>,
}

struct CodeRowHooks<'a, S: 'static> {
    inner: &'a Inner<S>,
    s: &'a S,
}

impl<S: 'static> CodeRowOps for CodeRowHooks<'_, S> {
    fn has_notes(&self) -> bool {
        self.inner.notes.is_some()
    }

    fn has_annotations(&self, n: u32) -> bool {
        self.inner
            .notes
            .as_ref()
            .is_some_and(|notes| notes.has_annotations(self.s, &self.inner.meta.pal, &self.inner.meta.path, Side::New, n))
    }

    fn commented(&self, n: u32) -> bool {
        self.inner
            .notes
            .as_ref()
            .is_some_and(|notes| notes.commented(self.s, &self.inner.meta.path, Side::New, n))
    }

    fn annotations(&self, n: u32) -> Vec<El> {
        self.inner
            .notes
            .as_ref()
            .map_or_else(Vec::new, |notes| notes.annotations(self.s, &self.inner.meta.pal, &self.inner.meta.path, Side::New, n))
    }

    fn wire_line_stop(&self, el: El, n: u32) -> El {
        let (get_mut, notes, path) = (self.inner.get_mut.clone(), self.inner.notes.clone(), self.inner.meta.path.clone());
        el.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if build::is_line_comment_key(ev) && let Some(notes) = &notes {
                notes.plus(s, &path, None, n, tx);
                return true;
            }
            build::on_line_key(get_mut(s), n, ev, tx)
        })
    }

    fn wire_report_height(&self, el: El, n: u32) -> El {
        let get_mut = self.inner.get_mut.clone();
        // `CodeDocState::heights` is only read by line-number drag gestures (`drag_to_offset`),
        // never during `view()`, so keep height updates `live_only`.
        crate::report_height(el, move |s: &mut S, h| {
            get_mut(s).heights.record(n, h);
            false
        })
    }

    fn wire_gutter_drag(&self, gutter: El, n: u32) -> El {
        let (get_mut, notes, drag_path) = (self.inner.get_mut.clone(), self.inner.notes.clone(), self.inner.meta.path.clone());
        gutter.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            tx.instant();
            let events = build::on_gutter_drag(get_mut(s), n, d, tx);
            let Some(notes) = &notes else { return };
            for ev in events.into_iter().flatten() {
                notes.handoff(s, &drag_path, ev, tx);
            }
        })
    }

    fn wire_code_tap(&self, code: El, n: u32) -> El {
        let (notes, get_mut, tap_path) = (self.inner.notes.clone(), self.inner.get_mut.clone(), self.inner.meta.path.clone());
        code.on_background_press(move |s: &mut S, tx: &mut Tx| {
            if !tx.touch_tap() {
                return;
            }
            let events = build::on_code_tap(get_mut(s), n);
            if let Some(notes) = &notes {
                for ev in events.into_iter().flatten() {
                    notes.handoff(s, &tap_path, ev, tx);
                }
            }
        })
    }

    fn wire_row_hover(&self, line_el: El, n: u32) -> El {
        let (hover_get, hover_mut) = (self.inner.get.clone(), self.inner.get_mut.clone());
        line_el.on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
            if !build::should_update_row_hover(hover_get(s), n, inside) {
                tx.live_only();
                return;
            }
            build::on_row_hover(hover_mut(s), n, inside, tx);
        })
    }

    fn plus_button(&self, cell_w: f32, label: &str, n: u32) -> Option<El> {
        let notes = self.inner.notes.clone()?;
        let path = self.inner.meta.path.clone();
        Some(crate::notes::plus_button(&self.inner.meta.pal, cell_w, label, move |s: &mut S, tx: &mut Tx| {
            notes.plus(s, &path, None, n, tx);
        }))
    }
}

impl<S: 'static> Inner<S> {
    #[inline]
    fn band(&self, s: &S, b: usize) -> El {
        let trace = self.trace.zip(self.trace_scroll_key.as_deref()).map(|(hooks, scroll_key)| CodeTrace { hooks, scroll_key });
        let ops = CodeRowHooks { inner: self, s };
        build::band_inner(&self.meta, (self.get)(s), b, trace, &ops)
    }
}
