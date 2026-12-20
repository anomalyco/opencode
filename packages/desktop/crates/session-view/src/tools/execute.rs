//! Execute: flat `Execute` block under `full_codemode` (`anomalyco/opencode#66509`, `#67434`,
//! `tool-renderer.tsx:2110-2460`, `message-part.css:1213-1240`, `timeline-next.css:71-81`) and
//! shared helpers for `ScriptTool` (`tools/codemode.rs`), `ExecuteDetails` (`tools/details.rs`),
//! and script change output rows (`tools/script.rs`).

mod plan;
mod viewable;

use plan::flat_calls_plan;
pub(super) use plan::{call_args_summary, flat_calls_cache_bytes, rest_trim};
pub(crate) use viewable::enter_viewable_pass;
pub(super) use viewable::{can_view_code, forget_viewable_sessions, viewable_cache_bytes, viewable_rest_trim};

use std::borrow::Cow;
use std::sync::Arc;

use opencode_kit::json::lenient::{KeyStr, map_visitor};
use opencode_kit::model::ToolStatus;
use rune::{El, Tx, col, el, row, text};
use serde_json::{Value, value::RawValue};

use super::console::{capped, console};
use super::{Call, Ctx, Display, Fold, Press, Trigger, body, output, still, sub_key, trigger, trigger_inner};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{TOOL_CODE, UI, readable};

fn clean_script_output_cow(raw: &str) -> Cow<'_, str> {
    if raw.trim().is_empty() {
        return Cow::Borrowed("");
    }
    match super::plain::clean(raw) {
        Cow::Borrowed(s) => {
            let trimmed = s.trim();
            if trimmed == "undefined" { Cow::Borrowed("") } else { Cow::Borrowed(trimmed) }
        }
        Cow::Owned(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed == "undefined" {
                Cow::Borrowed("")
            } else if trimmed.len() == s.len() {
                Cow::Owned(s)
            } else {
                Cow::Owned(trimmed.to_owned())
            }
        }
    }
}

fn script_output_cow<'a>(c: &Call<'a>) -> Cow<'a, str> {
    if has_error(c) {
        return Cow::Borrowed("");
    }
    match output(c) {
        Cow::Borrowed(raw) => clean_script_output_cow(raw),
        Cow::Owned(raw) => {
            let cleaned = match clean_script_output_cow(&raw) {
                Cow::Borrowed("") => return Cow::Borrowed(""),
                Cow::Borrowed(s) if s.len() == raw.len() => None,
                Cow::Borrowed(s) => Some(s.to_owned()),
                Cow::Owned(s) => Some(s),
            };
            Cow::Owned(cleaned.unwrap_or(raw))
        }
    }
}

/// Whether `c` has non-empty cleaned script output without decompressing settled payloads or
/// re-scanning running payloads whose summary was computed from `meta_output`.
pub(crate) fn has_script_output(c: &Call) -> bool {
    if has_error(c) {
        return false;
    }
    if *c.status == ToolStatus::Running && c.payload.has_content_output() {
        !script_output_cow(c).is_empty()
    } else {
        c.summary().has_clean_output()
    }
}

/// Whether `c`'s flat-execute `Output` disclosure row is currently expanded.
pub(crate) fn is_output_open<S: TimelineHost>(s: &S, id: &str) -> bool {
    trigger_inner::output_disclosure_state(s.expanded(), id).0
}

/// What a script returned, shown as its Output row (`scriptOutputText`, `tool-renderer.tsx:1071`).
/// A failure has its own report above the calls.
pub fn script_output_text(c: &Call) -> String {
    script_output_cow(c).into_owned()
}

fn flat_output_prefix_str(raw: &str, max_bytes: usize, truncated: bool) -> Cow<'_, str> {
    let trimmed = raw.trim_start();
    let slice = &trimmed[..trimmed.floor_char_boundary(trimmed.len().min(max_bytes))];
    let cleaned = clean_script_output_cow(slice);
    if cleaned == "undefined" && (truncated || trimmed.len() > slice.len()) {
        return Cow::Borrowed("undefined…");
    }
    cleaned
}

/// Bounded prefix of `c`'s cleaned flat-execute output (empty on error or `"undefined"`),
/// streaming only the leading bytes from compressed payloads when estimating open heights.
pub(crate) fn flat_output_prefix<'a>(c: &Call<'a>, max_bytes: usize) -> Cow<'a, str> {
    if has_error(c) {
        return Cow::Borrowed("");
    }
    let full_len = super::output_len(c);
    let read_bytes = max_bytes.saturating_add(64);
    match super::output_prefix(c, read_bytes) {
        Cow::Borrowed(raw) => flat_output_prefix_str(raw, max_bytes, full_len > raw.len()),
        Cow::Owned(raw) => match flat_output_prefix_str(&raw, max_bytes, full_len > raw.len()) {
            Cow::Borrowed("") => Cow::Borrowed(""),
            Cow::Borrowed("undefined…") => Cow::Borrowed("undefined…"),
            Cow::Borrowed(s) => Cow::Owned(s.to_owned()),
            Cow::Owned(s) => Cow::Owned(s),
        },
    }
}

/// Whether a flat `execute` block under `full_codemode` renders rows below its title line.
pub(super) fn shows_flat_body(c: &Call, after_changes: bool) -> bool {
    if c.summary().execute().is_some_and(|e| e.has_any_tool_str) || has_error(c) {
        return true;
    }
    !after_changes && has_script_output(c)
}

/// Flat `Execute` block used in the New timeline when `full_codemode` is enabled
/// (`tool-display.tsx:84`, `tool-renderer.tsx:2155-2167`, `opencode#67434`): static muted
/// title locked open over flush-left calls in the UI sans face, with `Output` moving after the
/// script's file changes when `after_changes` is true.
pub fn execute<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, after_changes: bool) -> El {
    let any_calls = c.summary().execute().is_some_and(|e| e.has_any_tool_str);
    let error = error(c);
    let output_here = error.is_none() && !after_changes && has_script_output(c);
    let opens = any_calls || error.is_some() || output_here;
    let mut d = Display::of(s, cx, c, opens);
    d.fold = if opens { Fold::Expanded } else { Fold::Collapsed };
    let tag = error.as_ref().map(|_| (opencode_i18n::t!("ui.toolErrorCard.failed").to_owned(), true));
    let t = Trigger { title: opencode_i18n::t!("ui.tool.execute").into(), compact: true, tag, ..Default::default() };
    let has_code = c.summary().input.has_code;
    let view_code = (has_code && *c.status != ToolStatus::Pending).then(|| view_code_button::<S>(p, cx.session, c.id).ml(4.0));
    let line = trigger(s, p, cx, c, d, t, Press::None, view_code);
    let root = still(line);
    if !opens {
        return root;
    }
    let mut list = trigger_inner::execute_calls_list(c.id);
    if let Some(e) = error.as_deref() {
        list = list.child(error_report::<S>(p, e));
    }
    if any_calls {
        let (presses, limit) = shown_calls(s, c.id);
        let plan = flat_calls_plan(c.id, c.payload, limit);
        if plan.hidden > 0 {
            list = list.child(more_button::<S>(p, c.id, presses + 1, plan.hidden));
        }
        for (idx, fc) in plan.visible.iter().enumerate() {
            list = list.child(call_row(s, p, cx, c, plan.hidden + idx, fc));
        }
    }
    if output_here {
        list = list.child(output_row_for_call(s, p, cx.session, c, true));
    }
    // Flat: 6 pt trigger bottom overhang + 2 pt = 8 pt `--execute-title-gap` (`timeline-next.css:503`).
    root.child(body(list, false, 2.0))
}

struct FlatCall {
    tool: Box<str>,
    args_summary: Option<Box<str>>,
    /// Verbatim UTF-8 byte range inside `ToolPayload::raw_metadata()` for a non-empty JSON input
    /// object, avoiding duplicating raw input JSON slices onto the heap inside `FLAT_CALLS_CACHE`.
    raw_input_range: Option<(u32, u32)>,
    running: bool,
    failed: bool,
    interrupted: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FlatCall>() <= 48);

#[derive(Default)]
struct FlatCallsPlan {
    hidden: usize,
    visible: Box<[FlatCall]>,
}

/// How many of a script's latest calls show when it opens, and how many more each "+N more" adds.
const CALLS_SHOWN: usize = 10;
const CALLS_REVEALED: usize = 50;

/// How many "+N more" reveals are open on script `id`, and the resulting visible call count.
pub fn shown_calls<S: TimelineHost>(s: &S, id: &str) -> (usize, usize) {
    let presses = trigger_inner::shown_call_presses(s.expanded(), id);
    (presses, CALLS_SHOWN + presses * CALLS_REVEALED)
}

/// Whether an `execute` call failed, without allocating or stripping ANSI.
pub fn has_error(c: &Call) -> bool {
    *c.status == ToolStatus::Error || c.summary().meta_error == Some(true)
}

fn calls_key(id: &str) -> String {
    format!("calls-{id}")
}

fn more_button<S: TimelineHost>(p: &Pal, id: &str, press: usize, hidden: usize) -> El {
    let reveal = crate::disclosure::toggle::<S>(sub_key(id, format_args!("more-{press}")), format!("tool-{id}"));
    let (list, last) = (calls_key(id), hidden <= CALLS_REVEALED);
    trigger_inner::execute_more_face(p, hidden)
        .cursor(rune::Cursor::Pointer)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            reveal(s, tx);
            if last {
                tx.focus(list.clone(), tx.focus_visible());
            }
        })
}

/// A runtime failure's message, without its "Error:" prefix; "Failed" when it says nothing.
pub fn error(c: &Call) -> Option<String> {
    c.script_failed().then(|| {
        crate::turns::codemode::script_runtime_error_payload(c.status, c.payload)
            .unwrap_or_else(|| opencode_i18n::t!("ui.toolErrorCard.failed").to_owned())
    })
}

type RawInputEntry<'a> = (Cow<'a, str>, &'a RawValue);

struct RawInputEntries<'a>(Option<Vec<RawInputEntry<'a>>>);

map_visitor!('de, RawInputEntries<'de>, RawInputEntries(None), |map| {
    let mut out: Vec<RawInputEntry<'de>> = Vec::new();
    while let Some((KeyStr(key), val)) = map.next_entry::<KeyStr<'de>, &'de RawValue>()? {
        if let Some(slot) = out.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = val;
        } else {
            out.push((key, val));
        }
    }
    Ok(RawInputEntries(Some(out)))
});

fn format_raw_input_value(raw: &str) -> String {
    if raw.starts_with('"') {
        return serde_json::from_str::<String>(raw).unwrap_or_default();
    }
    if matches!(raw, "null" | "true" | "false") {
        return raw.to_owned();
    }
    serde_json::from_str::<Value>(raw)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_default()
}

/// Keep the report above the calls, even when its failing call is outside the visible page.
pub(super) fn error_report<S: TimelineHost>(p: &Pal, message: &str) -> El {
    capped(report::<S>(p, message)).scroll_edge_fade(24.0)
}

pub(super) fn report<S: TimelineHost>(p: &Pal, message: &str) -> El {
    let (cause, rest) = super::details::sections(message);
    let words = super::log::error::<S>(p, cause);
    let logs = rest.map(|l| super::log::visible::<S>(p, l, TOOL_CODE, p.muted, true, 20.0));
    trigger_inner::execute_report_frame(words, logs)
}

#[inline(never)]
fn call_input_box(p: &Pal, knobs: &rune_knobs::Knobs, c: &Call, range: (u32, u32)) -> Option<El> {
    let raw_meta = c.payload.raw_metadata();
    let raw_in = raw_meta.get(range.0 as usize..range.1 as usize)?;
    let Ok(RawInputEntries(Some(entries))) = serde_json::from_str::<RawInputEntries<'_>>(raw_in) else {
        return None;
    };
    if entries.is_empty() {
        return None;
    }
    let mut list = col().key("input").w_full().gap(2.0).pl(13.0);
    for (key, raw_val) in entries {
        let shown = format_raw_input_value(raw_val.get());
        list = list.child(
            row().w_full().gap(6.0).child(rune::el::text_fmt(format_args!("{key}:")).font(TOOL_CODE).color(p.muted))
                .child(readable(p, text(shown).font(TOOL_CODE).color(p.text).wrap_anywhere()).shrink().min_w(0.0)),
        );
    }
    Some(crate::disclosure::reveal(
        knobs,
        row().key("input-box").w_full().mt(4.0).mb(2.0)
            .child(el().key("rule").w(0.5).self_stretch().fill(p.border))
            .child(capped(list).grow(1.0).min_w(0.0)),
    ))
}

fn call_row<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, n: usize, fc: &FlatCall) -> El {
    let id = c.id;
    let opens = fc.raw_input_range.is_some();
    let open = opens && trigger_inner::sub_key_open_indexed(s.expanded(), id, "call", n);
    let name = &*fc.tool;
    let shimmer = (fc.running && cx.live).then(|| crate::working::shimmer(s, p, name, UI.lh(20.0)));
    let mut line = trigger_inner::execute_call_line(
        p,
        n,
        name,
        fc.args_summary.as_deref(),
        shimmer,
        [opens, open, fc.failed, fc.interrupted],
    );
    if opens {
        let k = sub_key(id, format_args!("call-{n}"));
        line = line
            .cursor(rune::Cursor::Pointer)
            .on_press(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    }
    let input = if open { fc.raw_input_range.and_then(|range| call_input_box(p, s.knobs(), c, range)) } else { None };
    trigger_inner::execute_call_item(n, line, input)
}

pub(super) fn output_row_header<S: TimelineHost>(p: &Pal, id: &str, lines: usize, open: bool, flat: bool) -> El {
    let k = sub_key(id, "output");
    let line = trigger_inner::execute_output_line(p, id, lines, open, flat)
        .cursor(rune::Cursor::Pointer)
        .on_press(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    trigger_inner::execute_output_item(id, flat, line)
}

pub(super) fn output_row_for_call<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call, flat: bool) -> El {
    let (open, shutting) = trigger_inner::output_disclosure_state(s.expanded(), c.id);
    if !open
        && !shutting
        && (*c.status != ToolStatus::Running || !c.payload.has_content_output())
        && let Some(lines) = c.summary().clean_output_lines()
    {
        return output_row_header::<S>(p, c.id, lines, open, flat);
    }
    let out = script_output_cow(c);
    let shared = ((open || shutting) && matches!(out, Cow::Borrowed(_)))
        .then(|| c.payload.output_arc(c.status))
        .flatten();
    output_row(s, p, session, c.id, &out, shared, [flat, open, shutting])
}

/// Script output row (`ExecuteOutputRow`).
fn output_row<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, out: &str, shared: Option<Arc<str>>, flags: [bool; 3]) -> El {
    let [flat, open, shutting] = flags;
    // Shutting, the chevron and the row flip at once, while the output stays mounted under the
    // row's clip: its height drops now so the fold springs from the press.
    let lines = out.split('\n').count();
    let header = output_row_header::<S>(p, id, lines, open, flat);
    if !open && !shutting {
        return header;
    }
    let content = console(s, p, session, id, None, out, shared);
    trigger_inner::execute_output_body(s.knobs(), header, content, flat, shutting)
}

/// View code: a 20 pt ghost icon button (`timeline-next.css:557`, `script.tsx:66-76`) revealed
/// whenever the enclosing `Script` / `Execute` row is hovered, with top tooltip placement.
pub(super) fn view_code_button<S: TimelineHost>(p: &Pal, session: &str, id: &str) -> El {
    let open = super::details::key(session, id);
    let button = trigger_inner::execute_view_code_face(p).on_press(move |s: &mut S, _: &mut Tx| {
        let expanded = s.expanded_mut();
        expanded.retain(|k| !k.starts_with("execute-details:"));
        expanded.insert(open.clone());
    });
    crate::style::hover_reveal(button)
}
