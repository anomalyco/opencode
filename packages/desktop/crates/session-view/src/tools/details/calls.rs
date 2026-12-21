//! The script's Code Mode calls (`metadata.toolCalls`): the one the header names (the only call,
//! or the one that failed), and the folded `Calls` list, each call opening on its input.

use std::fmt::Write;
use std::rc::Rc;

use opencode_ui::virtual_key::format_index_key;
use rune::{El, Tx, col, el, icon, row, text};
use serde_json::Value;

use super::super::plain::one_line_prefix;
use super::zone::SheetPal;
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::scroller::{Bar, native_bar, scroller};
use crate::style::{TOOL_CODE, UI, readable};

pub(super) const ROW_H: f32 = 28.0;
/// Lines up with the fold rows' labels: their padding, chevron and gap.
const PAD_X: f32 = 34.0;
const PAD_Y: f32 = 4.0;

pub(super) struct NamedCall {
    pub(super) tool: Box<str>,
    /// `[k=v, …]` of the scalar inputs, for the list.
    pub(super) summary: Option<Box<str>>,
    /// The first string input's first line, for the header.
    pub(super) title: Option<Box<str>>,
    pub(super) failed: bool,
    /// Each input as the list shows it open: strings verbatim, anything else as JSON.
    pub(super) input: Box<[(Box<str>, Box<str>)]>,
}

impl NamedCall {
    pub(super) fn heap_bytes(&self) -> usize {
        let base = self
            .tool
            .len()
            .saturating_add(self.summary.as_deref().map_or(0, str::len))
            .saturating_add(self.title.as_deref().map_or(0, str::len))
            .saturating_add(self.input.len().saturating_mul(std::mem::size_of::<(Box<str>, Box<str>)>()));
        self.input.iter().fold(base, |acc, (k, v)| acc.saturating_add(k.len()).saturating_add(v.len()))
    }
}

pub(super) fn parse(raw_meta: &str) -> Vec<NamedCall> {
    let Ok(meta) = serde_json::from_str::<Value>(raw_meta) else { return Vec::new() };
    let Some(calls) = meta["toolCalls"].as_array() else { return Vec::new() };
    calls
        .iter()
        .filter_map(|c| {
            let tool = c["tool"].as_str()?;
            let input = c["input"].as_object();
            let title = input
                .and_then(|o| o.values().find_map(|v| v.as_str()))
                .map(|s| one_line_prefix(s, 200).0.into_boxed_str());
            let shown = input
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| {
                            let val = v.as_str().map_or_else(|| serde_json::to_string_pretty(v).unwrap_or_default(), str::to_owned);
                            (k.as_str().into(), val.into_boxed_str())
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Some(NamedCall {
                tool: tool.into(),
                summary: super::super::execute::call_args_summary(&c["input"]).map(String::into_boxed_str),
                title,
                failed: c["status"].as_str() == Some("error"),
                input: shown.into_boxed_slice(),
            })
        })
        .collect()
}

/// The call worth naming in the header: the only one, or the last that failed.
pub(super) fn named(calls: &[NamedCall]) -> Option<&NamedCall> {
    match calls {
        [one] => Some(one),
        _ => calls.iter().rev().find(|c| c.failed),
    }
}

pub(super) fn natural_h(calls: &[NamedCall], is_open: &mut dyn FnMut(usize) -> bool) -> f32 {
    let open_rows: usize = calls
        .iter()
        .enumerate()
        .filter(|(n, c)| !c.input.is_empty() && is_open(*n))
        .map(|(_, c)| c.input.iter().map(|(_, v)| v.split('\n').count()).sum::<usize>())
        .sum();
    2.0 * PAD_Y + calls.len() as f32 * ROW_H + open_rows as f32 * TOOL_CODE.line_px()
}

pub(super) fn list<S: TimelineHost>(s: &S, p: &Pal, sp: &SheetPal, key_prefix: &str, calls: &[NamedCall], max_h: f32) -> El {
    let mut rows = col().key("rows").w_full().py(PAD_Y);
    let mut key_buf = [0u8; 32];
    let prefix_len = key_prefix.len();
    let mut open_key = String::with_capacity(prefix_len.saturating_add(20));
    open_key.push_str(key_prefix);
    let shared_prefix = Rc::<str>::from(key_prefix);
    for (n, c) in calls.iter().enumerate() {
        let (open, line) = if c.input.is_empty() {
            (false, call_face(p, n, c, false))
        } else {
            open_key.truncate(prefix_len);
            write!(&mut open_key, "{n}").ok();
            let open = s.expanded().contains(&open_key);
            let prefix = Rc::clone(&shared_prefix);
            let line = call_face(p, n, c, open).on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                let key = format!("{prefix}{n}");
                let expanded = s.expanded_mut();
                if !expanded.remove(&key) {
                    expanded.insert(key);
                }
            });
            (open, line)
        };
        rows = rows.child(
            col()
                .key(format_index_key(b"call-item-", n, &mut key_buf))
                .w_full()
                .child(line)
                .children(open.then(|| input_face(p, c))),
        );
    }
    let scrolled = scroller("execute-scroll-calls").bar(Bar::Styled(native_bar(p))).build::<S>(p, viewport_face(max_h), rows);
    col().key("calls").w_full().fill(sp.bg).child(scrolled)
}

/// One call's row: its tool, a warning glyph if it failed and, while closed, its input summary.
/// A call with input is a button; the caller attaches the toggle.
#[inline(never)]
fn call_face(p: &Pal, n: usize, c: &NamedCall, open: bool) -> El {
    let opens = !c.input.is_empty();
    let mut key_buf = [0u8; 32];
    let mut line = row()
        .key(format_index_key(b"call-", n, &mut key_buf))
        .w_full()
        .min_h(ROW_H)
        .px(PAD_X)
        .gap(6.0)
        .center_y();
    line = line.child(text(c.tool.to_string()).key("name").font(UI.lh(20.0)).color(if c.failed { p.danger } else { p.text }));
    if c.failed {
        line = line.child(el().key("warn").w(14.0).center().child(icon(&rune_theme_opencode::icons::OUTLINE_HEXAGONAL_WARNING, 14.0).color(p.danger).offset(0.0, 1.0)));
    }
    if !open && let Some(sum) = c.summary.as_deref() {
        let args = text(sum.to_owned()).key("args").font(TOOL_CODE).color(p.muted).truncate_fade().shrink().min_w(0.0);
        line = line.child(if opens { args.group_color(p.text) } else { args });
    }
    if opens {
        line = line.role("button").expanded(open).radius(4.0).focus_default(p).hover_group_focus();
    }
    line
}

#[inline(never)]
fn input_face(p: &Pal, c: &NamedCall) -> El {
    let mut fields = col().key("input").w_full().gap(2.0).pl(PAD_X + 13.0).pr(PAD_X).pb(6.0);
    for (k, v) in &c.input {
        fields = fields.child(
            row().w_full().gap(6.0)
                .child(text(format!("{k}:")).font(TOOL_CODE).color(p.muted))
                .child(readable(p, text(v.to_string()).font(TOOL_CODE).color(p.text).wrap_anywhere()).shrink().min_w(0.0)),
        );
    }
    fields
}

#[inline(never)]
fn viewport_face(max_h: f32) -> El {
    col()
        .w_full().max_h(max_h).shrink().min_h(0.0)
        .focusable(true).tab_index(-1).no_focus_ring().role("region")
        .label_static(opencode_i18n::t!("rune.execute.calls"))
}