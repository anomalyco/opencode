//! Narrow Review outer-scroll flattened virtual row renderer [`DiffRowRenderer`].

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::style::UI;
use rune::{Drag, El, Icon, Key, Phase, Tx, col, el, icon, memo, rich, row, text};
use rune_kit::diff::{
    DiffHighlightProvider, DiffLabel, DiffRowKind, DiffRowMeta, EXPAND_STEP, Expand, FileDiff,
    FileStatus, LineKind, LineRange, LineRef, Side,
};

use super::super::state::{DiffDocState, state_ops};
use super::{
    Get, GetMut, diff_label, flat_offset, format_row_key_into, prefixed_row_key,
    state_row_key_into, style_narrow_code_text,
};
use crate::notes::{Handoff, LineNotes, diff_range};
use crate::{BAR_W, CodeLook, GAP_H, HEADER_H, LINE_H, NOTE_H, expand_tabs};

type NotesWithPath<S> = Option<(Rc<dyn LineNotes<S>>, Rc<str>)>;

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

pub struct DiffRowRenderer<S> {
    pub(super) viewer_key: String,
    pub(in super::super) pal: Pal,
    pub(super) look: Rc<CodeLook>,
    pub(in super::super) get: Get<S>,
    pub(super) get_mut: GetMut<S>,
    pub(super) notes: Option<Rc<dyn LineNotes<S>>>,
    pub(in super::super) key_prefix: Option<Rc<str>>,
    pub(super) cached_path: RefCell<Option<Rc<str>>>,
}

static EXPAND_ALL: Icon = Icon {
    name: "oc-narrow-expand-all",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M11.47 9.47a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0l-4-4a.75.75 0 1 1 1.06-1.06L8 12.94zM7.526 1.418a.75.75 0 0 1 1.004.052l4 4a.75.75 0 1 1-1.06 1.06L8 3.06 4.53 6.53a.75.75 0 1 1-1.06-1.06l4-4z"/>"#,
};

struct NarrowRowCfg<'a> { viewer_key: &'a str, pal: &'a Pal, look: &'a CodeLook, key_prefix: Option<&'a str>, a11y_active: bool }
struct NarrowLineCtx<'a> { meta: DiffRowMeta, raw: &'a str, idx: usize, gutter: f32, side: Side, line_no: Option<u32>, wrap: bool, selected: bool, annotated: bool }
enum NarrowKey { Ignore, Comment, Navigate }

trait NarrowRowOps {
    fn wire_gap(&self, file: usize, gap: usize, btn: El, words: El) -> (El, El);
    fn commented(&self, path: &str, side: Side, line: u32) -> bool;
    fn notes_version(&self, path: &str) -> Option<(u64, bool)>;
    fn plus_quiet_on(&self, path: &str) -> bool;
    fn has_annotations(&self, path: &str, meta: DiffRowMeta) -> bool;
    fn annotations(&self, path: &str, meta: DiffRowMeta) -> Vec<El>;
    fn share_path(&self, path: &str) -> Option<Rc<str>>;
    fn wire_drag(&self, el: El, file: usize, idx: usize, at: LineRef, path: Option<Rc<str>>) -> El;
    fn plus_button(&self, gutter: f32, label: &str, path: Rc<str>, side: Side, ln: u32) -> Option<El>;
    fn wire_line_key_and_height(&self, row_el: El, meta: DiffRowMeta, side: Side, line_no: Option<u32>, path: Option<Rc<str>>, measure_height: bool) -> El;
}

const _: Option<&dyn NarrowRowOps> = None;

struct NarrowRowHooks<'a, S: 'static> { r: &'a DiffRowRenderer<S>, s: &'a S }

impl<S: 'static> NarrowRowOps for NarrowRowHooks<'_, S> {
    fn wire_gap(&self, f: usize, gap: usize, btn: El, words: El) -> (El, El) {
        let (gm1, gm2, dir) = (self.r.get_mut.clone(), self.r.get_mut.clone(), if gap == 0 { Expand::Up } else { Expand::Down });
        (
            btn.on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); state_ops::request_expand(&mut (gm1)(s).state, f, gap, if tx.mods().shift { Expand::All } else { dir }); }),
            words.on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); state_ops::request_expand_around(&mut (gm2)(s).state, f, gap); }),
        )
    }
    fn commented(&self, path: &str, side: Side, line: u32) -> bool { self.r.notes.as_ref().is_some_and(|n| n.commented(self.s, path, side, line)) }
    fn notes_version(&self, path: &str) -> Option<(u64, bool)> { self.r.notes.as_ref().map(|n| (n.version(self.s, path), n.plus_quiet_on(self.s, path))) }
    fn plus_quiet_on(&self, path: &str) -> bool { self.r.notes.as_ref().is_some_and(|n| n.plus_quiet_on(self.s, path)) }
    fn has_annotations(&self, path: &str, meta: DiffRowMeta) -> bool {
        let Some(nc) = &self.r.notes else { return false };
        if nc.pose_quiet(self.s, path) { return false; }
        meta.old_line.is_some_and(|n| nc.has_annotations(self.s, &self.r.pal, path, Side::Old, n))
            || meta.new_line.is_some_and(|n| nc.has_annotations(self.s, &self.r.pal, path, Side::New, n))
    }
    fn annotations(&self, path: &str, meta: DiffRowMeta) -> Vec<El> {
        let Some(nc) = &self.r.notes else { return Vec::new() };
        meta.old_line.filter(|&n| nc.has_annotations(self.s, &self.r.pal, path, Side::Old, n))
            .into_iter().flat_map(|n| nc.annotations(self.s, &self.r.pal, path, Side::Old, n))
            .chain(meta.new_line.filter(|&n| nc.has_annotations(self.s, &self.r.pal, path, Side::New, n))
                .into_iter().flat_map(|n| nc.annotations(self.s, &self.r.pal, path, Side::New, n)))
            .collect()
    }
    fn share_path(&self, path: &str) -> Option<Rc<str>> { self.r.notes.is_some().then(|| share_path(&self.r.cached_path, path)) }
    fn wire_drag(&self, el: El, f: usize, idx: usize, at: LineRef, path: Option<Rc<str>>) -> El {
        bind_narrow_drag(el, self.r.get_mut.clone(), self.r.notes.clone().zip(path), f, idx, at)
    }
    fn plus_button(&self, gutter: f32, label: &str, path: Rc<str>, side: Side, ln: u32) -> Option<El> {
        let nc = self.r.notes.clone()?;
        Some(crate::notes::plus_button(&self.r.pal, gutter, label, move |s: &mut S, tx: &mut Tx| nc.plus(s, &path, Some(side), ln, tx)))
    }
    fn wire_line_key_and_height(&self, row_el: El, meta: DiffRowMeta, side: Side, line_no: Option<u32>, path: Option<Rc<str>>, measure_height: bool) -> El {
        let (gm_k, prefix_k, notes_k) = (self.r.get_mut.clone(), self.r.key_prefix.clone(), self.r.notes.clone().zip(path));
        let stopped = row_el.on_key(move |s: &mut S, ev: &rune::KeyEvent, tx: &mut Tx| match classify_narrow_key(ev) {
            NarrowKey::Ignore => false,
            NarrowKey::Comment => {
                if let (Some((nc, path_k)), Some(ln)) = (&notes_k, line_no) { nc.plus(s, path_k, Some(side), ln, tx); true } else { false }
            }
            NarrowKey::Navigate => narrow_line_key((gm_k)(s), prefix_k.as_deref(), &ev.key, tx),
        });
        if !measure_height { return stopped; }
        let gm_h = self.r.get_mut.clone();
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
        #[cfg(target_arch = "wasm32")]
        {
            return super::super::split_bridge::narrow_row(self, s, i);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.row_impl(s, i)
    }

    pub(in super::super) fn row_impl(&self, s: &S, i: usize) -> El {
        let cfg = NarrowRowCfg { viewer_key: &self.viewer_key, pal: &self.pal, look: &self.look, key_prefix: self.key_prefix.as_deref(), a11y_active: opencode_ui::style::a11y_active() };
        narrow_row_inner(&cfg, (self.get)(s), i, &NarrowRowHooks { r: self, s })
    }
}

#[inline(never)]
fn narrow_row_inner(cfg: &NarrowRowCfg<'_>, doc: &DiffDocState, i: usize, ops: &dyn NarrowRowOps) -> El {
    let idx = i + flat_offset(doc);
    let (Some(meta), mut buf) = (state_ops::row_meta(&doc.state, idx), [0u8; 32]) else { return el() };
    let Some(file) = state_ops::files(&doc.state).get(meta.file) else { return el() };
    let raw = format_row_key_into(meta, &mut buf).unwrap_or("df-stale");
    let mut key_buf = [0u8; 96];
    let key = prefixed_row_key(cfg.key_prefix, raw, &mut key_buf);
    let (gutter, locale) = (cfg.look.number_w(file.last_line().max(1).ilog10().saturating_add(1).max(3)), opencode_i18n::locale().id());
    match meta.kind {
        DiffRowKind::FileHeader => el(),
        DiffRowKind::FileNote => memo(&key, (cfg.viewer_key, cfg.look.version, locale, state_ops::rev(&doc.state)), || narrow_note(cfg.look, file, gutter)),
        DiffRowKind::Gap(gap) => {
            let hidden = state_ops::hidden(&doc.state, meta.file, gap).unwrap_or(0);
            memo(&key, (cfg.viewer_key, cfg.look.version, locale, state_ops::rev(&doc.state), hidden), || {
                build_narrow_gap(cfg.pal, cfg.look, hidden, state_ops::can_expand(&doc.state, meta.file), gutter, &|b, w| ops.wire_gap(meta.file, gap, b, w))
            })
        }
        DiffRowKind::Line => {
            let (path, (side, line_no)) = (file.path(), match (meta.old_line, meta.new_line) { (Some(o), None) => (Side::Old, Some(o)), (_, n) => (Side::New, n) });
            let wrap = state_ops::wrap(&doc.state);
            let sel = row_in_selection(doc, meta.file, idx);
            let commented = line_no.is_some_and(|ln| ops.commented(path, side, ln));
            let nver = ops.notes_version(path);
            let annotated = nver.is_some() && ops.has_annotations(path, meta);
            let hl_ver = line_no.map_or(0, |n| doc.syntax.line_version(meta.file, LineRef::new(side, n)));
            memo(&key, (cfg.viewer_key, cfg.look.version, locale, state_ops::rev(&doc.state), (wrap, cfg.a11y_active, sel, commented, annotated), nver, hl_ver), || {
                build_narrow_line_inner(cfg, doc, path, NarrowLineCtx { meta, raw, idx, gutter, side, line_no, wrap, selected: sel || commented, annotated }, ops)
            })
        }
    }
}

fn narrow_note(l: &CodeLook, file: &FileDiff, gutter: f32) -> El {
    let lbl = if file.binary { DiffLabel::BinaryFile } else if matches!(file.status, FileStatus::Renamed | FileStatus::Copied) { DiffLabel::MovedWithoutChanges } else if file.old_mode != file.new_mode { DiffLabel::ModeChanged } else if matches!(file.status, FileStatus::Added | FileStatus::Deleted) { DiffLabel::EmptyFile } else { DiffLabel::NoChanges };
    let msg = diff_label(lbl).unwrap_or_default();
    let content = text(msg.as_str()).font(l.mono_small).color(l.muted);
    row().w_full().h(NOTE_H).center_y().pl(gutter + l.adv).fill(l.bg).role("note").label(msg).child(content)
}

type WireGap<'a> = &'a dyn Fn(El, El) -> (El, El);

#[inline(never)]
fn build_narrow_gap(p: &Pal, l: &CodeLook, hidden: u32, expandable: bool, gutter: f32, wire: WireGap<'_>) -> El {
    let label = if hidden == 1 { "1 unmodified line".to_owned() } else { format!("{hidden} unmodified lines") };
    let (ty, mut inner) = (UI.lh(GAP_H), row().key("inner").h(GAP_H).center_y().gap(l.adv));
    if hidden > 0 && expandable {
        let btn = row().key("expand").w(gutter).h(GAP_H).center().fill(p.diff.separator).role("button")
            .label(opencode_i18n::t!("rune.diff.showHidden", count = hidden.min(EXPAND_STEP))).child(icon(&EXPAND_ALL, 16.0).color(p.faint));
        let words = text(label.as_str()).key("words").font(ty).color(p.faint).role("button").label(label.as_str());
        let (btn, words) = wire(btn, words);
        inner = inner.child(btn).child(words);
    } else {
        inner = inner.pl(l.adv).child(text(label.as_str()).font(ty).color(p.faint));
    }
    row().w_full().h(GAP_H).fill(p.diff.separator).role("group").label(label).child(inner)
}

#[inline(never)]
fn build_narrow_line_inner(cfg: &NarrowRowCfg<'_>, doc: &DiffDocState, path: &str, ctx: NarrowLineCtx<'_>, ops: &dyn NarrowRowOps) -> El {
    let NarrowLineCtx { meta, raw, idx, gutter, side, line_no, wrap, selected, annotated } = ctx;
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
    let raw_ct = if let Some(cspans) = fast_spans {
        if cspans.is_empty() { text(line_text) } else { text(line_text).color_spans_shared(cspans) }
    } else {
        let hl = line_no.map_or_else(Default::default, |n| state_ops::line_highlights(&doc.state, meta.file, LineRef::new(side, n), line_text));
        if !has_word_bgs && let Some(cspans) = l.color_spans(line_text.len(), &hl.runs, &[], None) {
            let (shown, cspans) = crate::expand_tabs_color_cow(line_text, cspans);
            if cspans.is_empty() { text(shown) } else { text(shown).color_spans_shared(Rc::from(cspans)) }
        } else {
            let bgs: Vec<_> = tint.map_or_else(Vec::new, |t| changes.iter().cloned().map(|rg| (rg, t.word)).collect());
            let (shown, spans) = expand_tabs(line_text, l.spans(line_text.len(), &hl.runs, &bgs, tint.map(|t| (t.word, t.word_text))));
            rich(shown, spans)
        }
    };
    let mut ct = style_narrow_code_text(raw_ct, l);
    if cfg.a11y_active
        && kind != LineKind::Context
        && let Some(ln) = line_no
        && let Some(ch) = line_text.chars().next()
    {
        let mut prefix = match kind {
            LineKind::Added => opencode_i18n::t!("rune.a11y.diff.added", line = ln, code = ""),
            LineKind::Removed => opencode_i18n::t!("rune.a11y.diff.removed", line = ln, code = ""),
            LineKind::Context => unreachable!(),
        };
        prefix.push(if ch == '\t' { ' ' } else { ch });
        ct = ct.a11y_replace(0..if ch == '\t' { 1 } else { ch.len_utf8() }, prefix);
    }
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
    let items = if annotated { ops.annotations(path, meta) } else { Vec::new() };
    let has_items = !items.is_empty();
    let row_el = if has_items {
        col().w_full().child(line_el.key("line")).child(crate::notes::annotation_row(cfg.pal, gutter, items))
    } else {
        line_el
    };
    let mut stopped = row_el.focusable(true).tab_index(-1).focus_fill(l.hover).no_focus_ring().role("listitem");
    if cfg.a11y_active {
        let a11y = match (kind, line_no) {
            (LineKind::Added, Some(n)) => opencode_i18n::t!("rune.a11y.diff.added", line = n, code = line_text.trim()),
            (LineKind::Removed, Some(n)) => opencode_i18n::t!("rune.a11y.diff.removed", line = n, code = line_text.trim()),
            (_, n) => opencode_i18n::t!("rune.a11y.diff.line", line = n.unwrap_or(0), code = line_text.trim()),
        };
        stopped = stopped.label(a11y);
    }
    let needs_height = wrap || has_items || no_nl || crate::file::view::line_may_break_vertically(line_text, crate::file::view::MAX_SHAPED_LINE_BYTES);
    if !needs_height && !doc.heights.is_empty() {
        doc.heights.record(raw, LINE_H);
    }
    ops.wire_line_key_and_height(stopped, meta, side, line_no, path_rc, needs_height)
}

fn resolve_narrow_line_key(doc: &DiffDocState, foc: &str, buf: &mut [u8; 32]) -> Option<usize> {
    let is_match = |r: usize, buf: &mut [u8; 32]| {
        state_ops::row_meta(&doc.state, r).is_some_and(|m| m.kind == DiffRowKind::Line)
            && state_row_key_into(doc, r, buf) == Some(foc)
    };
    if foc.len() < buf.len() {
        let rest = foc.strip_prefix("df")?;
        let (fs, suf) = rest.split_once('.')?;
        let (file, (&tag, num)) = (fs.parse::<usize>().ok()?, suf.as_bytes().split_first()?);
        if file >= state_ops::files(&doc.state).len() {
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
                if state_ops::is_file_monotonic(&doc.state, file) {
                    let side = if tag == b'n' { Side::New } else { Side::Old };
                    return state_ops::row_of_line(&doc.state, file, side, line).filter(|&r| is_match(r, buf));
                }
            }
            _ => return None,
        }
    }
    (0..state_ops::row_count(&doc.state)).find(|&r| is_match(r, buf))
}

fn narrow_line_key(doc: &DiffDocState, prefix: Option<&str>, key: &Key, tx: &mut Tx) -> bool {
    let Some(foc) = tx.focused().and_then(|k| match prefix { Some(p) => k.strip_prefix(p), None => Some(k) }) else { return false };
    let (mut buf, n) = ([0u8; 32], state_ops::row_count(&doc.state));
    let Some(at) = resolve_narrow_line_key(doc, foc, &mut buf) else { return false };
    let is_line = |r: usize| state_ops::row_meta(&doc.state, r).is_some_and(|m| m.kind == DiffRowKind::Line);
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
    let (max_r, mut buf) = (state_ops::row_count(&doc.state).saturating_sub(1), [0u8; 32]);
    let mut r = from.min(max_r);
    let est = |i: usize, buf: &mut [u8; 32]| {
        if !doc.heights.is_empty() && let Some(k) = state_row_key_into(doc, i, buf) && let Some(h) = doc.heights.get(k) { return h; }
        match state_ops::row_meta(&doc.state, i).map(|m| m.kind) { Some(DiffRowKind::FileHeader) => HEADER_H, Some(DiffRowKind::FileNote) => NOTE_H, Some(DiffRowKind::Gap(_)) => GAP_H, _ => LINE_H }
    };
    while y < 0.0 && r > 0 { r -= 1; y += est(r, &mut buf); }
    while r < max_r { let h = est(r, &mut buf); if y < h { break; } y -= h; r += 1; }
    r
}

#[inline(never)]
fn on_narrow_drag(doc: &mut DiffDocState, f: usize, idx: usize, at: LineRef, d: &Drag, tx: &mut Tx) -> Option<Handoff> {
    tx.instant();
    let next = match d.phase {
        Phase::Down => Some(if tx.mods().shift && let Some(p) = state_ops::selection(&doc.state).filter(|r| r.file == f) { LineRange { file: f, start: p.start, end: at } } else { LineRange::line(f, at) }),
        Phase::Move => state_ops::row_meta(&doc.state, narrow_row_from(doc, idx, d.y)).filter(|m| m.file == f)
            .and_then(|m| Some((m, m.new_line.or(m.old_line)?, state_ops::selection(&doc.state)?)))
            .map(|(m, ln, cur)| LineRange { file: f, start: cur.start, end: LineRef::new(if m.new_line.is_some() { Side::New } else { Side::Old }, ln) }),
        Phase::Up => None,
    };
    if let Some(sel) = next { state_ops::set_selection(&mut doc.state, Some(sel)); Some(Handoff::Selected(Some(diff_range(sel)))) }
    else if matches!(d.phase, Phase::Up) && !d.cancelled() { Some(Handoff::Ended(state_ops::selection(&doc.state).map(diff_range))) }
    else { None }
}

fn bind_narrow_drag<S: 'static>(el: El, gm: GetMut<S>, notes: NotesWithPath<S>, f: usize, idx: usize, at: LineRef) -> El {
    el.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
        let handoff = on_narrow_drag((gm)(s), f, idx, at, d, tx);
        if let (Some((n, path)), Some(h)) = (&notes, handoff) { n.handoff(s, path, h, tx); }
    })
}

fn row_in_selection(doc: &DiffDocState, file: usize, idx: usize) -> bool {
    state_ops::selection(&doc.state).filter(|r| r.file == file).and_then(|r| {
        let (a, b) = (state_ops::row_of_line(&doc.state, r.file, r.start.side, r.start.line)?, state_ops::row_of_line(&doc.state, r.file, r.end.side, r.end.line)?);
        Some((a.min(b)..=a.max(b)).contains(&idx))
    }).unwrap_or(false)
}

fn resolve_unified_line<'a>(doc: &'a DiffDocState, m: DiffRowMeta, side: Side, line_no: Option<u32>) -> (LineKind, &'a str, &'a [Range<usize>], bool) {
    let Some(n) = line_no else { return (LineKind::Context, "", &[], false) };
    let (file, n64) = (&state_ops::files(&doc.state)[m.file], u64::from(n));
    let h = file.hunks.partition_point(|hk| hk.end_u64(side) <= n64);
    let in_hk = |hk: &'a rune_kit::diff::Hunk| hk.lines.iter().find(|l| l.number(side) == Some(n));
    let found = file.hunks.get(h).filter(|hk| hk.first_u64(side) <= n64).and_then(in_hk)
        .or_else(|| (!state_ops::is_file_monotonic(&doc.state, m.file)).then(|| file.hunks.iter().find_map(in_hk)).flatten());
    match found {
        Some(l) => (l.kind, &l.text, &l.changes, l.no_newline),
        None => (LineKind::Context, state_ops::line_text(&doc.state, m.file, LineRef::new(side, n)).unwrap_or(""), &[], false),
    }
}