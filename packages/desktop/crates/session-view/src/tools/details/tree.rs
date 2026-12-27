//! A JSON result laid out by shape: keys muted, strings unquoted and unescaped with their line
//! breaks kept, long strings as wrapped prose blocks, and each item of a top-level array as its
//! own block numbered in the gutter.

use std::borrow::Cow;
use std::fmt::Write;
use std::rc::Rc;

use opencode_ui::virtual_key::with_u64_key;
use rune::{Color, ColorSpan, Direction, El, GrowthSpec, col, row, text};
use serde_json::{Number, Value};

use super::lines::{GutterMark, LineLayout, VIRTUAL_LINES, display_cols, gutter_cell, wrap_line};
use super::{CODE_FONT, CODE_PL, CODE_PR, LINE_H, PAD_Y};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::readable;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Ink {
    Key,
    Str,
    Prose,
    Num,
    Punct,
}

enum TreePaint {
    Solid(Ink),
    Runs(Box<[(u32, u32, Ink)]>),
}

pub(super) struct TreeLine {
    indent: u16,
    mark: GutterMark,
    text: String,
    paint: TreePaint,
}

impl TreeLine {
    pub(super) fn heap_bytes(&self) -> usize {
        let paint_bytes = match &self.paint {
            TreePaint::Solid(_) => 0,
            TreePaint::Runs(runs) => runs.len().saturating_mul(std::mem::size_of::<(u32, u32, Ink)>()),
        };
        self.text.capacity().saturating_add(paint_bytes)
    }
}

const DEPTH_COLS: usize = 2;

struct Builder {
    cols: usize,
    out: Vec<TreeLine>,
    buf: String,
    segs: Vec<(u32, u32, Ink)>,
}

impl Builder {
    fn push_seg(&mut self, start: u32, end: u32, ink: Ink) {
        if start == end {
            return;
        }
        if let Some(last) = self.segs.last_mut() && last.2 == ink && last.1 == start {
            last.1 = end;
            return;
        }
        self.segs.push((start, end, ink));
    }

    fn begin_parts(&mut self, parts: &[(&str, Ink)]) {
        self.buf.clear();
        self.segs.clear();
        for (s, ink) in parts {
            let start = self.buf.len() as u32;
            self.buf.push_str(s);
            self.push_seg(start, self.buf.len() as u32, *ink);
        }
    }

    fn finish_line(&mut self, depth: usize, mark: &mut Option<GutterMark>) {
        let indent = depth * DEPTH_COLS;
        let pieces = wrap_line(&self.buf, self.cols.saturating_sub(indent).max(16));
        for (k, (s, e, hang)) in pieces.into_iter().enumerate() {
            let (s32, e32) = (s as u32, e as u32);
            let lo = self.segs.iter().position(|(_, b, _)| *b > s32).unwrap_or(self.segs.len());
            let hi = lo + self.segs[lo..].iter().take_while(|(a, _, _)| *a < e32).count();
            let paint = match &self.segs[lo..hi] {
                [] => TreePaint::Solid(Ink::Prose),
                [(a, b, only)] if *a <= s32 && *b >= e32 => TreePaint::Solid(*only),
                runs => TreePaint::Runs(
                    runs.iter()
                        .map(|(a, b, ink)| ((*a).max(s32) - s32, (*b).min(e32) - s32, *ink))
                        .collect(),
                ),
            };
            self.out.push(TreeLine {
                indent: (indent + usize::from(hang)) as u16,
                mark: if k == 0 { mark.take().unwrap_or(GutterMark::Blank) } else { GutterMark::Blank },
                text: self.buf[s..e].to_owned(),
                paint,
            });
        }
    }

    fn line(&mut self, depth: usize, mark: &mut Option<GutterMark>, parts: &[(&str, Ink)]) {
        self.begin_parts(parts);
        self.finish_line(depth, mark);
    }

    fn line_num(&mut self, depth: usize, mark: &mut Option<GutterMark>, prefix: &[(&str, Ink)], n: &Number) {
        self.begin_parts(prefix);
        let start = self.buf.len() as u32;
        if write!(&mut self.buf, "{n}").is_ok() {
            self.push_seg(start, self.buf.len() as u32, Ink::Num);
        }
        self.finish_line(depth, mark);
    }

    fn walk(&mut self, v: &Value, depth: usize, mark: &mut Option<GutterMark>, key: Option<&str>) {
        match v {
            Value::Object(map) if map.is_empty() => self.scalar(depth, mark, key, "{}", Ink::Punct),
            Value::Array(arr) if arr.is_empty() => self.scalar(depth, mark, key, "[]", Ink::Punct),
            Value::Object(map) => {
                let inner = if let Some(k) = key {
                    self.line(depth, mark, &[(k, Ink::Key), (":", Ink::Key)]);
                    depth + 1
                } else {
                    depth
                };
                for (k, cv) in map {
                    self.walk(cv, inner, mark, Some(k));
                }
            }
            Value::Array(arr) => {
                if let Some(k) = key {
                    self.line(depth, mark, &[(k, Ink::Key), (":", Ink::Key)]);
                }
                for (i, item) in arr.iter().enumerate() {
                    if depth == 0 && key.is_none() {
                        let mut m = Some(GutterMark::Number(i));
                        self.walk(item, 0, &mut m, None);
                    } else {
                        let mut m = mark.take();
                        self.bullet(item, depth + 1, &mut m);
                    }
                }
            }
            Value::String(s) => {
                let s = unix_breaks(s);
                let avail = self.cols.saturating_sub(depth * DEPTH_COLS + key.map_or(0, |k| k.len() + 2));
                if s.contains('\n') || display_cols(&s) > avail {
                    let inner = if let Some(k) = key {
                        self.line(depth, mark, &[(k, Ink::Key), (":", Ink::Key)]);
                        depth + 1
                    } else {
                        depth
                    };
                    for ln in s.split('\n') {
                        self.line(inner, mark, &[(ln, Ink::Prose)]);
                    }
                } else {
                    self.scalar(depth, mark, key, &s, Ink::Str);
                }
            }
            Value::Number(n) => match key {
                Some(k) => self.line_num(depth, mark, &[(k, Ink::Key), (":", Ink::Key), (" ", Ink::Punct)], n),
                None => self.line_num(depth, mark, &[], n),
            },
            Value::Bool(b) => self.scalar(depth, mark, key, if *b { "true" } else { "false" }, Ink::Num),
            Value::Null => self.scalar(depth, mark, key, "null", Ink::Num),
        }
    }

    fn bullet(&mut self, v: &Value, depth: usize, mark: &mut Option<GutterMark>) {
        match v {
            Value::Object(_) | Value::Array(_) => {
                self.line(depth, mark, &[("-", Ink::Punct)]);
                self.walk(v, depth + 1, mark, None);
            }
            Value::String(s) => {
                let s = unix_breaks(s);
                if !s.contains('\n') && display_cols(&s) + 2 <= self.cols.saturating_sub(depth * DEPTH_COLS) {
                    self.line(depth, mark, &[("- ", Ink::Punct), (&s, Ink::Str)]);
                    return;
                }
                let mut first = true;
                for ln in s.split('\n') {
                    let lead = if first { "- " } else { "  " };
                    first = false;
                    self.line(depth, mark, &[(lead, Ink::Punct), (ln, Ink::Prose)]);
                }
            }
            Value::Number(n) => self.line_num(depth, mark, &[("- ", Ink::Punct)], n),
            Value::Bool(b) => self.line(depth, mark, &[("- ", Ink::Punct), (if *b { "true" } else { "false" }, Ink::Num)]),
            Value::Null => self.line(depth, mark, &[("- ", Ink::Punct), ("null", Ink::Num)]),
        }
    }

    fn scalar(&mut self, depth: usize, mark: &mut Option<GutterMark>, key: Option<&str>, val: &str, ink: Ink) {
        match key {
            Some(k) => self.line(depth, mark, &[(k, Ink::Key), (":", Ink::Key), (" ", Ink::Punct), (val, ink)]),
            None => self.line(depth, mark, &[(val, ink)]),
        }
    }
}

/// `s` with `\r\n` and lone `\r` read as `\n`, as [`super::find`] reads text output. A `\r` left in
/// a row (Windows output inside a JSON string) shapes as a second line in a one-line row, so the
/// text slips off the row grid and overlaps its neighbours.
fn unix_breaks(s: &str) -> Cow<'_, str> {
    if !s.contains('\r') {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n"))
}

/// The tree's visual rows for `v`, wrapped at `cols` columns.
pub(super) fn build_tree(v: &Value, cols: usize) -> Vec<TreeLine> {
    let mut b = Builder { cols, out: Vec::new(), buf: String::new(), segs: Vec::new() };
    let mut mark = None;
    b.walk(v, 0, &mut mark, None);
    b.out
}

fn ink(p: &Pal, i: Ink) -> Color {
    match i {
        Ink::Key => p.muted,
        Ink::Str => p.syntax.string,
        Ink::Prose => p.text,
        Ink::Num => p.syntax.constant,
        Ink::Punct => p.faint,
    }
}

pub(super) fn build_tree_lines<S: TimelineHost>(p: &Pal, lines: &Rc<[TreeLine]>, layout: LineLayout, a11y_label: Option<&'static str>) -> (El, f32) {
    let mut list = col().key("rows").dir(Direction::Ltr).w_full().min_w(layout.dialog_w).py(PAD_Y).selection_group(true);
    if let Some(label) = a11y_label { list = list.caret_browsing(true).tab_index(-1).no_focus_ring().label_static(label); }
    if lines.len() <= VIRTUAL_LINES {
        return (static_rows(p, lines, layout, list), layout.dialog_w);

    }
    let (lines, pal) = (Rc::clone(lines), *p);
    // The lines are rebuilt with the prepared details, so their address tells one build from the next.
    let version = (Rc::as_ptr(&lines).addr(), lines.len(), pal.theme, pal.generation, pal.dark, layout.gutter_w.to_bits());
    let el = list
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            lines.len(),
            LINE_H,
            |_: &S, idx, emit| opencode_ui::virtual_key::emit_index_key("l-", idx, emit),
            move |_: &S, idx| tree_row(&pal, &lines[idx], layout),
        )
        .virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25);
    (el, layout.dialog_w)
}

#[inline(never)]
fn static_rows(p: &Pal, lines: &[TreeLine], layout: LineLayout, list: El) -> El {
    lines.iter().enumerate().fold(list, |list, (idx, l)| {
        let item = tree_row(p, l, layout);
        list.child(with_u64_key("l-", idx as u64, |k| item.key(k)))
    })
}

#[inline(never)]
fn tree_row(p: &Pal, l: &TreeLine, layout: LineLayout) -> El {
    let base = text(&l.text).font(CODE_FONT).nowrap();
    let content = match &l.paint {
        TreePaint::Solid(only) => base.color(ink(p, *only)),
        TreePaint::Runs(runs) => {
            let cspans: Rc<[ColorSpan]> = runs
                .iter()
                .map(|(a, b, i)| ColorSpan::new(*a, *b, ink(p, *i)))
                .collect();
            base.color(p.text).color_spans_shared(cspans)
        }
    };
    row()
        .w_full().h(LINE_H).items_start()
        .children(gutter_cell(layout, l.mark))
        .child(
            row().key("c").h(LINE_H).pl(CODE_PL + layout.ch * f32::from(l.indent)).pr(CODE_PR).center_y()
                .child(readable(p, content)),
        )
}