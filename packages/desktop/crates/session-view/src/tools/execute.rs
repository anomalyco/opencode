//! Execute: flat `Execute` block under `full_codemode` (`anomalyco/opencode#66509`, `#67434`,
//! `tool-renderer.tsx:2110-2460`, `message-part.css:1213-1240`, `timeline-next.css:71-81`) and
//! shared helpers for `ScriptTool` (`tools/codemode.rs`), `ExecuteDetails` (`tools/details.rs`),
//! and script change output rows (`tools/script.rs`).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use opencode_kit::model::{ToolPayload, ToolStatus};
use rune::{El, Tx, col, el, icon, row, text};
use serde_json::{Value, value::RawValue};

use super::console::{capped, console};
use super::plain::{linked, one_line_prefix, strip_ansi};
use super::{Call, Ctx, Display, Fold, Press, Trigger, body, output, sub_key, trigger};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{INSTANT, TOOL_CODE, UI, readable};

/// `--execute-line-trim`: `(var(--line-height-base) - var(--line-height-compact)) / 2`
/// = `(20 - 16) / 2 = 2 pt` (`timeline-next.css:74-77`, `opencode#67434`).
const LINE_TRIM: f32 = 2.0;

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

/// Whether `c` has non-empty cleaned script output without decompressing settled payloads.
pub(crate) fn has_script_output(c: &Call) -> bool {
    if has_error(c) {
        return false;
    }
    if *c.status == ToolStatus::Running {
        !script_output_cow(c).is_empty()
    } else {
        c.summary().has_clean_output()
    }
}

/// Whether `c`'s flat-execute `Output` disclosure row is currently expanded.
pub(crate) fn is_output_open<S: TimelineHost>(s: &S, id: &str) -> bool {
    s.expanded().contains(&sub_key(id, "output"))
}

/// What a script returned, shown as its Output row (`scriptOutputText`, `tool-renderer.tsx:1071`).
/// A failure shows on its failing row instead.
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
    let t = Trigger { title: opencode_i18n::t!("ui.tool.execute").into(), compact: true, ..Default::default() };
    let has_code = c.summary().input.has_code;
    let view_code = (has_code && *c.status != ToolStatus::Pending).then(|| view_code_button::<S>(p, cx.session, c.id).ml(4.0));
    let line = trigger(s, p, cx, c, d, t, Press::None, view_code);
    let root = col().w_full().hover_group_focus().hover_motion(INSTANT, INSTANT).child(line);
    if !opens {
        return root;
    }
    let mut list = col().key(calls_key(c.id)).w_full().gap(6.0).mb(-LINE_TRIM);
    if any_calls {
        let (presses, limit) = shown_calls(s, c.id);
        let plan = flat_calls_plan(c.id, c.payload, limit);
        let owner = error.as_ref().and_then(|_| plan.last_error);
        if plan.hidden > 0 {
            list = list.child(more_button::<S>(p, c.id, presses + 1, plan.hidden));
        }
        for (idx, fc) in plan.visible.iter().enumerate() {
            let n = plan.hidden + idx;
            let err = if Some(n) == owner { error.as_deref() } else { None };
            list = list.child(call_row(s, p, cx, c, n, Some(fc), err));
        }
        if let (true, Some(e)) = (owner.is_none_or(|o| o < plan.hidden), error.as_deref()) {
            list = list.child(call_row(s, p, cx, c, plan.total, None, Some(e)));
        }
    } else if let Some(e) = error.as_deref() {
        list = list.child(call_row(s, p, cx, c, 0, None, Some(e)));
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
    total: usize,
    hidden: usize,
    last_error: Option<usize>,
    visible: Box<[FlatCall]>,
}

impl FlatCallsPlan {
    fn retained_bytes(&self) -> usize {
        self.visible.iter().fold(std::mem::size_of::<Self>(), |acc, fc| {
            acc.saturating_add(std::mem::size_of::<FlatCall>())
                .saturating_add(fc.tool.len())
                .saturating_add(fc.args_summary.as_deref().map_or(0, str::len))
        })
    }
}

/// Returns `(start, end)` byte offsets of borrowed subslice `sub` inside `base`, verified safely
/// without `unsafe` via pointer distance and UTF-8 boundary slicing.
fn subslice_range(base: &str, sub: &str) -> Option<(u32, u32)> {
    let start = (sub.as_ptr() as usize).checked_sub(base.as_ptr() as usize)?;
    let end = start.checked_add(sub.len())?;
    let slice = base.get(start..end)?;
    if !std::ptr::eq(slice.as_ptr(), sub.as_ptr()) {
        return None;
    }
    Some((u32::try_from(start).ok()?, u32::try_from(end).ok()?))
}

fn build_flat_calls_plan(raw_meta: &str, limit: usize) -> FlatCallsPlan {
    #[derive(serde::Deserialize)]
    struct Meta<'a> {
        #[serde(borrow, default, rename = "toolCalls")]
        tool_calls: Vec<&'a RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct RawCall<'a> {
        #[serde(default)]
        tool: Value,
        #[serde(default)]
        status: Value,
        #[serde(borrow, default)]
        input: Option<&'a RawValue>,
    }
    let Ok(meta) = serde_json::from_str::<Meta<'_>>(raw_meta) else {
        return FlatCallsPlan::default();
    };
    let valid: Vec<_> = meta
        .tool_calls
        .into_iter()
        .filter_map(|rv| {
            let c = serde_json::from_str::<RawCall<'_>>(rv.get()).ok()?;
            let Value::String(tool) = c.tool else { return None };
            let status = match c.status {
                Value::String(s) => Some(s),
                _ => None,
            };
            Some((tool, status, c.input))
        })
        .collect();
    let total = valid.len();
    let hidden = total.saturating_sub(limit);
    let last_error = valid.iter().rposition(|(_, st, _)| st.as_deref() == Some("error"));
    let visible = valid
        .into_iter()
        .skip(hidden)
        .map(|(tool, status, raw_in)| {
            let input = raw_in.and_then(|rv| serde_json::from_str::<Value>(rv.get()).ok()).unwrap_or(Value::Null);
            let has_entries = input.as_object().is_some_and(|e| !e.is_empty());
            FlatCall {
                tool: tool.into_boxed_str(),
                args_summary: call_args_summary(&input).map(String::into_boxed_str),
                raw_input_range: has_entries
                    .then(|| raw_in.and_then(|rv| subslice_range(raw_meta, rv.get())))
                    .flatten(),
                running: status.as_deref() == Some("running"),
                failed: status.as_deref() == Some("error"),
                interrupted: status.as_deref() == Some("interrupted"),
            }
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    FlatCallsPlan { total, hidden, last_error, visible }
}

const FLAT_CALLS_CAP: usize = 8;
const FLAT_CALLS_MAX_BYTES: usize = 2 << 20;
type PlanKey = (Box<str>, u64, usize);

thread_local! {
    static FLAT_CALLS_CACHE: RefCell<VecDeque<(PlanKey, usize, Rc<FlatCallsPlan>)>> = const { RefCell::new(VecDeque::new()) };
    static FLAT_CALLS_REST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const FLAT_CALLS_MAINT_CAP: usize = 2;
const FLAT_CALLS_MAINT_BYTES: usize = 256 << 10;

fn rest_flat_calls_cache() {
    rest_trim(true);
}

pub(super) fn rest_trim(full_rest: bool) {
    super::byte_lru_rest_trim(&FLAT_CALLS_CACHE, full_rest, FLAT_CALLS_MAINT_CAP, FLAT_CALLS_MAINT_BYTES);
}

pub(super) fn flat_calls_cache_bytes() -> usize {
    super::byte_lru_cache_bytes(&FLAT_CALLS_CACHE)
}

fn flat_calls_plan(id: &str, payload: &ToolPayload, limit: usize) -> Rc<FlatCallsPlan> {
    let hash = payload.summary().metadata_hash;
    super::byte_lru_cache(
        &FLAT_CALLS_CACHE,
        &FLAT_CALLS_REST,
        rest_flat_calls_cache,
        FLAT_CALLS_CAP,
        FLAT_CALLS_MAX_BYTES,
        |(cid, h, lim)| *h == hash && *lim == limit && cid.as_ref() == id,
        || {
            let raw_meta = payload.raw_metadata();
            let plan = build_flat_calls_plan(&raw_meta, limit);
            let bytes = id.len().saturating_add(plan.retained_bytes());
            ((id.into(), hash, limit), bytes, Rc::new(plan))
        },
    )
}

/// How many of a script's latest calls show when it opens, and how many more each "+N more" adds.
const CALLS_SHOWN: usize = 10;
const CALLS_REVEALED: usize = 50;

/// How many "+N more" reveals are open on script `id`, and the resulting visible call count.
pub fn shown_calls<S: TimelineHost>(s: &S, id: &str) -> (usize, usize) {
    let presses = (1..).take_while(|k| s.expanded().contains(&sub_key(id, format!("more-{k}")))).count();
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
    let label = opencode_i18n::plural!("ui.common.moreCount", hidden);
    let reveal = crate::disclosure::toggle::<S>(sub_key(id, format!("more-{press}")), format!("tool-{id}"));
    let (list, last) = (calls_key(id), hidden <= CALLS_REVEALED);
    row()
        .key("calls-more")
        .role("button")
        .label(label.clone())
        .radius(4.0)
        .cursor(rune::Cursor::Pointer)
        .focus_default(p)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            reveal(s, tx);
            if last {
                tx.focus(list.clone(), tx.focus_visible());
            }
        })
        .child(text(label).font(TOOL_CODE).color(p.faint).group_color(p.text))
}

/// A runtime failure's message, without its "Error:" prefix; "Failed" when it says nothing.
pub fn error(c: &Call) -> Option<String> {
    has_error(c).then(|| {
        let out;
        let raw = match c
            .summary()
            .error()
            .filter(|e| !e.is_empty() && *c.status == ToolStatus::Error)
        {
            Some(e) => e,
            None => {
                out = output(c);
                &out
            }
        };
        let text = strip_ansi(raw);
        let text = text.trim_start().strip_prefix("Error:").unwrap_or(&text).trim().to_owned();
        if text.is_empty() { opencode_i18n::t!("ui.toolErrorCard.failed").to_owned() } else { text }
    })
}

/// Single-line non-selectable `[k=v, ...]` preview cap (512 chars > 4× the widest timeline column),
/// preventing huge inline arguments (e.g. `write.content`) from being copied and Parley-shaped on
/// a `.truncate_fade()` trigger line.
const CALL_ARGS_MAX_CHARS: usize = 512;

fn call_args_summary(input: &Value) -> Option<String> {
    let obj = input.as_object()?;
    let mut out = String::new();
    let mut used = 0usize;
    for (k, v) in obj {
        let val = match v {
            Value::String(s) => {
                let rem = CALL_ARGS_MAX_CHARS.saturating_sub(used + k.len() + 4).max(16);
                let (p, _) = one_line_prefix(s, rem.min(256));
                p
            }
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        if out.is_empty() {
            out.push('[');
        } else {
            out.push_str(", ");
            used += 2;
        }
        out.push_str(k);
        out.push('=');
        out.push_str(&val);
        used += k.len() + 1 + val.chars().count();
        if used >= CALL_ARGS_MAX_CHARS {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        out.push(']');
        Some(out)
    }
}

fn chevron(p: &Pal, open: bool) -> El {
    let glyph = if open { &rune_theme_opencode::icons::CHEVRON_DOWN } else { &rune_theme_opencode::icons::CHEVRON_RIGHT };
    icon(glyph, 12.0).color(p.icon_muted).group_color(p.text)
}

fn call_row<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, n: usize, call: Option<&FlatCall>, error: Option<&str>) -> El {
    let id = c.id;
    let failed = call.is_none_or(|fc| fc.failed);
    let raw_input_range = call.and_then(|fc| fc.raw_input_range);
    let opens = raw_input_range.is_some() || error.is_some();
    let k = sub_key(id, format!("call-{n}"));
    let open = opens && s.expanded().contains(&k);
    let warn_icon = || icon(&rune_theme_opencode::icons::OUTLINE_HEXAGONAL_WARNING, 14.0).color(p.danger).offset(0.0, 1.0);
    let mut line = row().key(format!("call-{n}")).w_full().gap(6.0).center_y();
    if let Some(fc) = call {
        let name = &*fc.tool;
        let name_font = UI.lh(20.0);
        let shown = if fc.running && cx.live {
            crate::working::shimmer(s, p, name, name_font)
        } else {
            let name_el = text(name.to_owned()).font(name_font).color(if fc.interrupted { p.faint } else { p.text });
            if fc.interrupted && opens { name_el.group_color(p.text) } else { name_el }
        };
        line = line.child(shown.key("name"));
    }
    if failed {
        line = line.child(el().key("warn").w(14.0).center().child(warn_icon()));
    }
    if !open {
        let summary = match call {
            Some(fc) => fc.args_summary.as_deref().map(str::to_owned),
            None => error.and_then(|e| e.lines().next()).map(str::to_owned),
        };
        if let Some(sum) = summary {
            let args_color = if call.is_none() {
                p.danger
            } else if call.is_some_and(|fc| fc.interrupted) {
                p.faint
            } else {
                p.muted
            };
            let args = text(sum).key("args").font(TOOL_CODE).color(args_color).truncate_fade().shrink().min_w(0.0);
            line = line.child(if opens && call.is_some() { args.group_color(p.text) } else { args });
        }
    }
    if error.is_some() {
        line = line.child(chevron(p, open));
    }
    if opens {
        line = line
            .role("button")
            .expanded(open)
            .radius(4.0)
            .cursor(rune::Cursor::Pointer)
            .focus_default(p)
            .hover_group_focus()
            .hover_motion(INSTANT, INSTANT)
            .on_press(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    }
    let mut item = col().key(format!("call-item-{n}")).w_full().child(line);
    if !open {
        return item;
    }
    let raw_meta = raw_input_range.map(|_| c.payload.raw_metadata());
    if let Some((start, end)) = raw_input_range
        && let Some(raw_in) = raw_meta.as_deref().and_then(|m| m.get(start as usize..end as usize))
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw_in)
        && !obj.is_empty()
    {
        let mut list = col().key("input").w_full().gap(2.0).pl(13.0);
        for (key, val) in &obj {
            let shown = val
                .as_str()
                .map_or_else(|| serde_json::to_string_pretty(val).unwrap_or_default(), str::to_owned);
            list = list.child(
                row().w_full().gap(6.0).child(text(format!("{key}:")).font(TOOL_CODE).color(p.muted))
                    .child(readable(p, text(shown).font(TOOL_CODE).color(p.text).wrap_anywhere()).shrink().min_w(0.0)),
            );
        }
        item = item.child(crate::disclosure::reveal(
            s.knobs(),
            row().key("input-box").w_full().mt(4.0).mb(2.0)
                .child(el().key("rule").w(0.5).self_stretch().fill(p.border))
                .child(capped(list).grow(1.0).min_w(0.0)),
        ));
    }
    if let Some(e) = error {
        item = item.child(crate::disclosure::reveal(
            s.knobs(),
            capped(col().key("error").w_full().mt(4.0).child(readable(p, linked::<S>(p, e, TOOL_CODE, p.danger)))),
        ));
    }
    item
}

fn output_row_header<S: TimelineHost>(p: &Pal, id: &str, lines: usize, open: bool, flat: bool) -> El {
    let k = sub_key(id, "output");
    let mut line = row()
        .key(if flat { format!("output-row-{id}") } else { "output-row".into() })
        .w_full()
        .gap(6.0)
        .center_y()
        .role("button")
        .expanded(open)
        .radius(4.0)
        .cursor(rune::Cursor::Pointer)
        .focus_default(p)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .on_press(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    if !flat {
        line = line.child(el().w(14.0).center().child(chevron(p, open)));
    }
    let name_font = if flat { UI.lh(20.0) } else { TOOL_CODE };
    let name_color = if flat { p.muted } else { p.text };
    line = line
        .child(text(opencode_i18n::t!("ui.tool.execute.output")).key("name").font(name_font).color(name_color))
        .child(text(opencode_i18n::plural!("ui.tool.execute.lines", lines)).key("args").font(TOOL_CODE).color(p.muted).group_color(p.text));
    col().key(if flat { format!("script-output-{id}") } else { "output-item".into() }).w_full().child(line)
}

fn output_row_for_call<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call, flat: bool) -> El {
    let k = sub_key(c.id, "output");
    let open = s.expanded().contains(&k);
    let shutting = crate::disclosure::is_shutting(s, &k);
    if !open
        && !shutting
        && *c.status != ToolStatus::Running
        && let Some(lines) = c.summary().clean_output_lines()
    {
        return output_row_header::<S>(p, c.id, lines, open, flat);
    }
    let out = script_output_cow(c);
    output_row(s, p, session, c.id, &out, flat)
}

/// Script output row (`ExecuteOutputRow`).
pub(crate) fn output_row<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, out: &str, flat: bool) -> El {
    let k = sub_key(id, "output");
    // Shutting, the chevron and the row flip at once, while the output stays mounted under the
    // row's clip: its height drops now so the fold springs from the press.
    let open = s.expanded().contains(&k);
    let shutting = crate::disclosure::is_shutting(s, &k);
    let lines = out.split('\n').count();
    let c = output_row_header::<S>(p, id, lines, open, flat);
    if !open && !shutting {
        return c;
    }
    let body = crate::disclosure::reveal(
        s.knobs(),
        col().key("output").w_full().pl(if flat { 0.0 } else { 20.0 }).mt(4.0).child(console(s, p, session, id, None, out)),
    );
    c.child(crate::disclosure::body_slot(body, shutting))
}

/// View code: a 20 pt ghost icon button (`timeline-next.css:557`, `script.tsx:66-76`) revealed
/// whenever the enclosing `Script` / `Execute` row is hovered, with top tooltip placement.
pub(super) fn view_code_button<S: TimelineHost>(p: &Pal, session: &str, id: &str) -> El {
    let open = super::details::key(session, id);
    crate::style::hover_reveal(
        row()
            .key("view-code")
            .role("button")
            .label_static(opencode_i18n::t!("ui.tool.execute.viewCode"))
            .help(opencode_i18n::t!("ui.tool.execute.viewCode"))
            .help_above()
            .size(20.0, 20.0)
            .center()
            .radius(5.0)
            .focus_default(p)
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .on_press(move |s: &mut S, _: &mut Tx| {
                let expanded = s.expanded_mut();
                expanded.retain(|k| !k.starts_with("execute-details:"));
                expanded.insert(open.clone());
            })
            .child(icon(&rune_theme_opencode::icons::CODE_SLASH, 14.0).color(p.text)),
    )
}

const VIEWABLE_KEPT: usize = 4;
/// `(source, session)`, transcript version, and the viewable `execute` call ids: frozen
/// `Box<str>` ids in an `FxHashSet` (call ids come from the app's own server).
type ViewableEntry = ((u64, String), u64, rustc_hash::FxHashSet<Box<str>>);

thread_local! {
    static VIEWABLE: RefCell<Vec<ViewableEntry>> = const { RefCell::new(Vec::new()) };
    static VIEWABLE_REST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn is_viewable_execute(part: &opencode_kit::model::Part) -> Option<&str> {
    match part {
        opencode_kit::model::Part::Tool(t)
            if t.name == "execute" && t.status != ToolStatus::Pending && t.payload.summary().input.has_code =>
        {
            Some(&t.id)
        }
        _ => None,
    }
}

pub(super) fn viewable_rest_trim(keep_sessions: Option<&[&str]>) {
    VIEWABLE.with(|cell| {
        let Ok(mut c) = cell.try_borrow_mut() else { return };
        match keep_sessions {
            Some([]) => c.clear(),
            Some(ids) => {
                c.retain_mut(|((_, sid), _, set)| {
                    let keep = ids.contains(&sid.as_str());
                    if keep && set.capacity() > set.len().max(16).saturating_mul(2) {
                        set.shrink_to(set.len());
                    }
                    keep
                });
            }
            None => {
                if c.len() > VIEWABLE_KEPT {
                    let drop_n = c.len() - VIEWABLE_KEPT;
                    c.drain(..drop_n);
                }
            }
        }
        c.shrink_to_fit();
    });
}

pub(super) fn forget_viewable_sessions(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    VIEWABLE.with(|cell| {
        let Ok(mut c) = cell.try_borrow_mut() else { return };
        let before = c.len();
        c.retain(|((_, sid), _, _)| !ids.iter().any(|id| id == sid));
        if c.len() < before {
            c.shrink_to_fit();
        }
    });
}

pub(super) fn viewable_cache_bytes() -> usize {
    VIEWABLE.with(|cell| {
        cell.try_borrow().map_or(0, |v| {
            v.iter().fold(v.capacity().saturating_mul(std::mem::size_of::<ViewableEntry>()), |acc, ((_, sid), _, set)| {
                let set_bytes = set
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Box<str>>() + 1)
                    .saturating_add(set.iter().fold(0usize, |a, s| a.saturating_add(s.len())));
                acc.saturating_add(sid.capacity()).saturating_add(set_bytes)
            })
        })
    })
}

/// Whether parent `execute` call `id` has finished streaming non-empty code (`canViewExecuteCode`,
/// `packages/session-ui/src/timeline-next/tools/script.tsx:52-56`, `opencode#67515`).
/// Indexed once per `(source_id, session, transcript_version)` so groups with dozens of flattened
/// Code Mode calls pay `O(1)` per lookup instead of `O(calls × messages)`.
pub(super) fn can_view_code<S: TimelineHost>(s: &S, session: &str, id: &str) -> bool {
    const KEPT: usize = VIEWABLE_KEPT;
    VIEWABLE_REST.with(|d| {
        if !d.get() {
            d.set(true);
            rune::register_thread_rest_hook(|| viewable_rest_trim(None));
        }
    });
    let source = s.transcript_source_id();
    let Some(ver) = s.transcript_version(session).filter(|_| source != 0) else {
        return s.with_transcript(session, |t| super::details::assistant_parts(t).any(|p| is_viewable_execute(p) == Some(id))).unwrap_or(false);
    };
    if let Some(hit) = VIEWABLE.with_borrow_mut(|cache| {
        let pos = cache.iter().position(|((src, sid), _, _)| *src == source && sid == session)?;
        if cache[pos].1 == ver {
            let hit = cache[pos].2.contains(id);
            // Most recent last: one in-place rotation instead of a `remove` + `push` pair.
            cache[pos..].rotate_left(1);
            return Some(hit);
        }
        cache.remove(pos);
        None
    }) {
        return hit;
    }
    let Some(ids) = s.with_transcript(session, |t| {
        super::details::assistant_parts(t).filter_map(is_viewable_execute).map(Box::<str>::from).collect::<rustc_hash::FxHashSet<_>>()
    }) else {
        return false;
    };
    let hit = ids.contains(id);
    VIEWABLE.with_borrow_mut(|cache| {
        cache.retain(|((src, sid), _, _)| !(*src == source && sid == session));
        if cache.len() >= KEPT {
            cache.remove(0);
        }
        cache.push(((source, session.to_owned()), ver, ids));
    });
    hit
}
