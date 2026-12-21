//! A JSON result laid out by shape: keys muted, strings unquoted and unescaped with their line
//! breaks kept, long strings as wrapped prose blocks, and each item of a top-level array as its
//! own block numbered in the gutter.

use std::borrow::Cow;
use std::rc::Rc;

use opencode_ui::virtual_key::with_u64_key;
use rune::{Color, Direction, El, GrowthSpec, Span, col, row, text};
use serde_json::Value;

use super::lines::{GutterMark, LineLayout, VIRTUAL_LINES, display_cols, gutter_cell, wrap_line};
use super::{CODE_FONT, CODE_PL, CODE_PR, LINE_H, PAD_Y};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::readable;

#[derive(Clone, Copy)]
pub(super) enum Ink {
    Key,
    Str,
    Prose,
    Num,
    Punct,
}

pub(super) struct TreeLine {
    indent: u16,
    mark: GutterMark,
    text: String,
    segs: Vec<(u32, u32, Ink)>,
}

impl TreeLine {
    pub(super) fn heap_bytes(&self) -> usize {
        self.text
            .capacity()
            .saturating_add(self.segs.capacity().saturating_mul(std::mem::size_of::<(u32, u32, Ink)>()))
    }
}

const DEPTH_COLS: usize = 2;

struct Builder {
    cols: usize,
    out: Vec<TreeLine>,
}

impl Builder {
    fn line(&mut self, depth: usize, mark: &mut Option<GutterMark>, parts: &[(&str, Ink)]) {
        let indent = depth * DEPTH_COLS;
        let mut buf = String::new();
        let mut segs = Vec::with_capacity(parts.len());
        for (s, ink) in parts {
            let start = buf.len() as u32;
            buf.push_str(s);
            segs.push((start, buf.len() as u32, *ink));
        }
        let pieces = wrap_line(&buf, self.cols.saturating_sub(indent).max(16));
        for (k, (s, e, hang)) in pieces.into_iter().enumerate() {
            let (s32, e32) = (s as u32, e as u32);
            let sub = segs
                .iter()
                .filter(|(a, b, _)| *b > s32 && *a < e32)
                .map(|(a, b, ink)| ((*a).max(s32) - s32, (*b).min(e32) - s32, *ink))
                .collect();
            self.out.push(TreeLine {
                indent: (indent + usize::from(hang)) as u16,
                mark: if k == 0 { mark.take().unwrap_or(GutterMark::Blank) } else { GutterMark::Blank },
                text: buf[s..e].to_owned(),
                segs: sub,
            });
        }
    }

    fn walk(&mut self, v: &Value, depth: usize, mark: &mut Option<GutterMark>, key: Option<&str>) {
        let label = key.map(|k| format!("{k}:"));
        let head = |ink: Ink| label.as_deref().map(|l| (l, ink));
        match v {
            Value::Object(map) if map.is_empty() => self.scalar(depth, mark, head(Ink::Key), "{}", Ink::Punct),
            Value::Array(arr) if arr.is_empty() => self.scalar(depth, mark, head(Ink::Key), "[]", Ink::Punct),
            Value::Object(map) => {
                let inner = if let Some((l, ink)) = head(Ink::Key) {
                    self.line(depth, mark, &[(l, ink)]);
                    depth + 1
                } else {
                    depth
                };
                for (k, cv) in map {
                    self.walk(cv, inner, mark, Some(k));
                }
            }
            Value::Array(arr) => {
                if let Some((l, ink)) = head(Ink::Key) {
                    self.line(depth, mark, &[(l, ink)]);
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
                let avail = self.cols.saturating_sub(depth * DEPTH_COLS + label.as_ref().map_or(0, |l| l.len() + 1));
                if s.contains('\n') || display_cols(&s) > avail {
                    let inner = if let Some((l, ink)) = head(Ink::Key) {
                        self.line(depth, mark, &[(l, ink)]);
                        depth + 1
                    } else {
                        depth
                    };
                    for ln in s.split('\n') {
                        self.line(inner, mark, &[(ln, Ink::Prose)]);
                    }
                } else {
                    self.scalar(depth, mark, head(Ink::Key), &s, Ink::Str);
                }
            }
            Value::Number(n) => self.scalar(depth, mark, head(Ink::Key), &n.to_string(), Ink::Num),
            Value::Bool(b) => self.scalar(depth, mark, head(Ink::Key), if *b { "true" } else { "false" }, Ink::Num),
            Value::Null => self.scalar(depth, mark, head(Ink::Key), "null", Ink::Num),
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
            _ => {
                let s = v.to_string();
                self.line(depth, mark, &[("- ", Ink::Punct), (&s, Ink::Num)]);
            }
        }
    }

    fn scalar(&mut self, depth: usize, mark: &mut Option<GutterMark>, key: Option<(&str, Ink)>, val: &str, ink: Ink) {
        match key {
            Some((k, kink)) => self.line(depth, mark, &[(k, kink), (" ", Ink::Punct), (val, ink)]),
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
    let mut b = Builder { cols, out: Vec::new() };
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
    let spans: Vec<Span> = l
        .segs
        .iter()
        .map(|(a, b, i)| {
            let mut sp = Span::new(*a as usize, *b as usize);
            sp.color = Some(ink(p, *i));
            sp
        })
        .collect();
    row()
        .w_full().h(LINE_H).items_start()
        .children(gutter_cell(layout, l.mark))
        .child(
            row().key("c").h(LINE_H).pl(CODE_PL + layout.ch * f32::from(l.indent)).pr(CODE_PR).center_y()
                .child(readable(p, text(l.text.clone()).font(CODE_FONT).color(p.text).spans(spans).nowrap())),
        )
}