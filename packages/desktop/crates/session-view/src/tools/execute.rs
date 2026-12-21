//! Execute: flat `Execute` block under `full_codemode` (`anomalyco/opencode#66509`, `#67434`,
//! `tool-renderer.tsx:2110-2460`, `message-part.css:1213-1240`, `timeline-next.css:71-81`) and
//! shared helpers for `ScriptTool` (`tools/codemode.rs`), `ExecuteDetails` (`tools/details.rs`),
//! and script change output rows (`tools/script.rs`).

mod plan;
mod viewable;

use plan::flat_calls_plan;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) use plan::{call_args_summary, flat_calls_cache_bytes, rest_trim};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) use viewable::enter_viewable_pass;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) use viewable::{can_view_code, forget_viewable_sessions, viewable_cache_bytes, viewable_rest_trim};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::{CodemodeLoadState, has_request, register_host, set_load_state, take_requests};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) use split_bridge::enter_viewable_pass;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use split_bridge::{
    call_args_summary, can_view_code, flat_calls_cache_bytes, forget_viewable_sessions,
    install_split_hooks, request_load, rest_trim, unloaded_row, viewable_cache_bytes,
    viewable_rest_trim,
};

use std::borrow::Cow;
use std::sync::Arc;

use opencode_kit::json::lenient::{KeyStr, map_visitor};
use opencode_kit::model::ToolStatus;
use rune::{El, Tx, col, el, row, text};
use serde_json::value::RawValue;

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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { execute_impl(s, p, cx, c, after_changes) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::execute(s, p, cx, c, after_changes) }
}

fn execute_impl<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, after_changes: bool) -> El {
    let any_calls = c.summary().execute().is_some_and(|e| e.has_any_tool_str);
    let error = error(c);
    let output_here = error.is_none() && !after_changes && has_script_output(c);
    let opens = any_calls || error.is_some() || output_here;
    let mut d = Display::of(s, cx, c, opens);
    d.fold = if opens { Fold::Expanded } else { Fold::Collapsed };
    let tag = error.as_ref().map(|_| (opencode_i18n::t!("ui.toolErrorCard.failed").to_owned(), true));
    let t = Trigger { title: opencode_i18n::t!("ui.tool.execute").into(), compact: true, tag, ..Default::default() };
    let has_code = c.summary().input.has_code;
    let view_code = (has_code && *c.status != ToolStatus::Pending).then(|| view_code_button_impl::<S>(p, cx.session, c.id).ml(4.0));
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
        list = list.child(output_row_for_call_impl(s, p, cx.session, c, true));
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

/// Single-pass 2-space pretty-printer for validated JSON containers; preserves raw tokens verbatim.
fn pretty_format_json(raw: &str) -> String {
    let push_nl = |out: &mut String, d: usize| { out.push('\n'); for _ in 0..d { out.push_str("  "); } };
    let (bytes, mut out) = (raw.as_bytes(), String::with_capacity(raw.len() + raw.len() / 4));
    let (mut i, mut depth, mut after_open) = (0usize, 0usize, false);
    while let Some(&b) = bytes.get(i) {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') { i += 1; continue; }
        if matches!(b, b'}' | b']') {
            depth = depth.saturating_sub(1);
            if !after_open { push_nl(&mut out, depth); }
            after_open = false;
            out.push(char::from(b));
            i += 1;
            continue;
        }
        if after_open { push_nl(&mut out, depth); after_open = false; }
        let start = i;
        i += 1;
        match b {
            b'{' | b'[' => { out.push(char::from(b)); depth += 1; after_open = true; }
            b',' => { out.push(','); push_nl(&mut out, depth); }
            b':' => out.push_str(": "),
            b'"' => {
                let mut esc = false;
                while let Some(&c) = bytes.get(i) {
                    i += 1;
                    if esc { esc = false; } else if c == b'\\' { esc = true; } else if c == b'"' { break; }
                }
                out.push_str(&raw[start..i]);
            }
            _ => {
                while bytes.get(i).is_some_and(|&c| {
                    !matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' | b'{' | b'}' | b'[' | b']' | b'"')
                }) { i += 1; }
                out.push_str(&raw[start..i]);
            }
        }
    }
    out
}

fn format_raw_input_value(raw: &str) -> Cow<'_, str> {
    let raw = raw.trim();
    if raw.starts_with('"') {
        return serde_json::from_str::<KeyStr<'_>>(raw).map_or(Cow::Borrowed(""), |k| k.0);
    }
    if !raw.starts_with(['{', '[']) || matches!(raw, "{}" | "[]") {
        return Cow::Borrowed(raw);
    }
    Cow::Owned(pretty_format_json(raw))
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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { output_row_header_impl::<S>(p, id, lines, open, flat) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::output_row_header::<S>(p, id, lines, open, flat) }
}

fn output_row_header_impl<S: TimelineHost>(p: &Pal, id: &str, lines: usize, open: bool, flat: bool) -> El {
    let k = sub_key(id, "output");
    let line = trigger_inner::execute_output_line(p, id, lines, open, flat)
        .cursor(rune::Cursor::Pointer)
        .on_press(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    trigger_inner::execute_output_item(id, flat, line)
}

pub(super) fn output_row_for_call<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call, flat: bool) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { output_row_for_call_impl(s, p, session, c, flat) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::output_row_for_call(s, p, session, c, flat) }
}

fn output_row_for_call_impl<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call, flat: bool) -> El {
    let (open, shutting) = trigger_inner::output_disclosure_state(s.expanded(), c.id);
    if !open
        && !shutting
        && (*c.status != ToolStatus::Running || !c.payload.has_content_output())
        && let Some(lines) = c.summary().clean_output_lines()
    {
        return output_row_header_impl::<S>(p, c.id, lines, open, flat);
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
    let header = output_row_header_impl::<S>(p, id, lines, open, flat);
    if !open && !shutting {
        return header;
    }
    let content = console(s, p, session, id, None, out, shared);
    trigger_inner::execute_output_body(s.knobs(), header, content, flat, shutting)
}

/// View code: a 20 pt ghost icon button (`timeline-next.css:557`, `script.tsx:66-76`) revealed
/// whenever the enclosing `Script` / `Execute` row is hovered, with top tooltip placement.
pub(super) fn view_code_button<S: TimelineHost>(p: &Pal, session: &str, id: &str) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { view_code_button_impl::<S>(p, session, id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::view_code_button::<S>(p, session, id) }
}

fn view_code_button_impl<S: TimelineHost>(p: &Pal, session: &str, id: &str) -> El {
    let open = super::details::key(session, id);
    let button = trigger_inner::execute_view_code_face(p).on_press(move |s: &mut S, _: &mut Tx| {
        let expanded = s.expanded_mut();
        expanded.retain(|k| !k.starts_with("execute-details:"));
        expanded.insert(open.clone());
    });
    crate::style::hover_reveal(button)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::any::Any;
    use std::cell::Cell;
    use std::rc::Rc;

    use opencode_kit::model::{Part, ToolStatus, Transcript};
    use opencode_ui::virtual_key::with_prefixed_key;
    use rune::{El, Tracked, Tx, row, text};
    use serde_json::Value;

    use super::{execute_impl, output_row_for_call_impl, output_row_header_impl, plan, view_code_button_impl, viewable};
    use crate::TimelineHost;
    use crate::focus::FocusExt;
    use crate::palette::Pal;
    use crate::style::UI;
    use crate::tools::{Call, Ctx, details, still};

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum CodemodeLoadState {
        #[default]
        Idle,
        Loading,
        Ready,
        Failed { stale: bool },
    }

    /// Scoped guard mirroring `viewable::ViewablePass` without linking `viewable.rs` into `main.wasm`.
    #[must_use]
    pub(crate) struct ViewablePass(Option<fn()>);

    impl Drop for ViewablePass {
        fn drop(&mut self) {
            if let Some(exit) = self.0 {
                exit();
            }
        }
    }

    #[derive(Clone, Copy)]
    struct SplitHooks {
        execute: fn(&dyn Any, &Pal, Ctx<'_>, &Call<'_>, bool) -> El,
        output_row_header: fn(&Pal, &str, usize, bool, bool) -> El,
        output_row_for_call: fn(&dyn Any, &Pal, &str, &Call<'_>, bool) -> El,
        view_code_button: fn(&Pal, &str, &str) -> El,
        call_args_summary: fn(&Value) -> Option<String>,
        flat_calls_cache_bytes: fn() -> usize,
        rest_trim: fn(bool),
        enter_viewable: fn(),
        exit_viewable: fn(),
        can_view_code: fn(&dyn Any, &str, &str) -> bool,
        forget_viewable_sessions: fn(&[String]),
        viewable_cache_bytes: fn() -> usize,
        viewable_rest_trim: fn(Option<&[&str]>),
    }

    thread_local! {
        static HOOKS: Cell<Option<SplitHooks>> = const { Cell::new(None) };
        static READY_GEN: Tracked<()> = Tracked::new(());
        static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        static LOAD_STATE: Cell<CodemodeLoadState> = const { Cell::new(CodemodeLoadState::Idle) };
        static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
        static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
        static DETAILS_MISSED: Cell<bool> = const { Cell::new(false) };
    }

    pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) {
        HOST_WAKE.set(Some(wake));
        HOST_RELOAD.set(Some(reload));
    }

    pub fn set_load_state(next: CodemodeLoadState) {
        if LOAD_STATE.replace(next) != next {
            MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
            READY_GEN.with(Tracked::touch);
        }
    }

    #[inline]
    pub fn has_request() -> bool {
        LOAD_REQ.get() || RETRY_REQ.get()
    }

    pub fn take_requests() -> (bool, bool) {
        (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
    }

    #[inline]
    fn subscribe_ready() {
        READY_GEN.with(|cell| Tracked::token(cell).record());
        MEMO_GEN.with(rune::memo::track_generation);
    }

    pub(in crate::tools) fn request_load() {
        if LOAD_STATE.get() == CodemodeLoadState::Idle
            && !LOAD_REQ.replace(true)
            && let Some(wake) = HOST_WAKE.get()
        {
            wake();
        }
    }

    fn request_retry() {
        if !matches!(LOAD_STATE.get(), CodemodeLoadState::Failed { stale: false }) {
            return;
        }
        RETRY_REQ.set(true);
        LOAD_REQ.set(true);
        set_load_state(CodemodeLoadState::Loading);
        if let Some(wake) = HOST_WAKE.get() {
            wake();
        }
    }

    fn execute_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, cx: Ctx<'_>, c: &Call<'_>, after_changes: bool) -> El {
        h.downcast_ref::<S>().map_or_else(rune::el, |s| execute_impl(s, p, cx, c, after_changes))
    }

    fn output_row_for_call_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, session: &str, c: &Call<'_>, flat: bool) -> El {
        h.downcast_ref::<S>().map_or_else(rune::el, |s| output_row_for_call_impl(s, p, session, c, flat))
    }

    fn can_view_code_hook<S: TimelineHost>(h: &dyn Any, session: &str, id: &str) -> bool {
        h.downcast_ref::<S>().is_some_and(|s| viewable::can_view_code(s, session, id))
    }

    fn enter_viewable_hook() {
        std::mem::forget(viewable::enter_viewable_pass());
    }

    fn exit_viewable_hook() {
        let _guard = viewable::ViewablePass;
    }

    pub(in crate::tools) fn install_split_hooks<S: TimelineHost>() -> bool {
        HOOKS.set(Some(SplitHooks {
            execute: execute_hook::<S>,
            output_row_header: output_row_header_impl::<S>,
            output_row_for_call: output_row_for_call_hook::<S>,
            view_code_button: view_code_button_impl::<S>,
            call_args_summary: plan::call_args_summary,
            flat_calls_cache_bytes: plan::flat_calls_cache_bytes,
            rest_trim: plan::rest_trim,
            enter_viewable: enter_viewable_hook,
            exit_viewable: exit_viewable_hook,
            can_view_code: can_view_code_hook::<S>,
            forget_viewable_sessions: viewable::forget_viewable_sessions,
            viewable_cache_bytes: viewable::viewable_cache_bytes,
            viewable_rest_trim: viewable::viewable_rest_trim,
        }));
        let details_missed = DETAILS_MISSED.replace(false);
        if details_missed {
            details::clear_on_rest();
        }
        details_missed
    }

    pub(super) fn execute<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx<'_>, c: &Call<'_>, after_changes: bool) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.execute)(s, p, cx, c, after_changes);
        }
        request_load();
        unloaded_row::<S>(p, "cm-exec-", c.id, opencode_i18n::t!("ui.tool.execute"), 28.0)
    }

    pub(super) fn output_row_header<S: TimelineHost>(p: &Pal, id: &str, lines: usize, open: bool, flat: bool) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.output_row_header)(p, id, lines, open, flat);
        }
        request_load();
        unloaded_row::<S>(p, "cm-out-", id, opencode_i18n::t!("ui.tool.execute.output"), 20.0)
    }

    pub(super) fn output_row_for_call<S: TimelineHost>(s: &S, p: &Pal, session: &str, c: &Call<'_>, flat: bool) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.output_row_for_call)(s, p, session, c, flat);
        }
        request_load();
        unloaded_row::<S>(p, "cm-out-", c.id, opencode_i18n::t!("ui.tool.execute.output"), 20.0)
    }

    pub(super) fn view_code_button<S: TimelineHost>(p: &Pal, session: &str, id: &str) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.view_code_button)(p, session, id);
        }
        if let CodemodeLoadState::Failed { stale } = LOAD_STATE.get() {
            let inputs = (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), opencode_i18n::direction() as u8, stale);
            let inner = with_prefixed_key("cm-vc-", id, |key| {
                rune::region_with(key, inputs, || {
                    subscribe_ready();
                    recovery_button::<S>(p, stale)
                })
            });
            return row().center_y().child(inner);
        }
        subscribe_ready();
        request_load();
        rune::el()
    }

    pub(in crate::tools) fn call_args_summary(input: &Value) -> Option<String> {
        if let Some(h) = HOOKS.get() {
            return (h.call_args_summary)(input);
        }
        DETAILS_MISSED.set(true);
        subscribe_ready();
        request_load();
        None
    }

    pub(in crate::tools) fn flat_calls_cache_bytes() -> usize {
        HOOKS.get().map_or(0, |h| (h.flat_calls_cache_bytes)())
    }

    pub(in crate::tools) fn rest_trim(full_rest: bool) {
        if let Some(h) = HOOKS.get() {
            (h.rest_trim)(full_rest);
        }
    }

    pub(crate) fn enter_viewable_pass() -> ViewablePass {
        match HOOKS.get() {
            Some(h) => {
                (h.enter_viewable)();
                ViewablePass(Some(h.exit_viewable))
            }
            None => ViewablePass(None),
        }
    }

    fn has_viewable_execute(transcript: &Transcript, id: &str) -> bool {
        details::assistant_parts(transcript).any(|part| {
            matches!(
                part,
                Part::Tool(t)
                    if &*t.id == id && t.name == "execute" && t.status != ToolStatus::Pending && t.payload.summary().input.has_code
            )
        })
    }

    pub(in crate::tools) fn can_view_code<S: TimelineHost>(s: &S, session: &str, id: &str) -> bool {
        if let Some(h) = HOOKS.get() {
            return (h.can_view_code)(s, session, id);
        }
        subscribe_ready();
        if matches!(LOAD_STATE.get(), CodemodeLoadState::Failed { .. }) {
            return s.with_transcript(session, |transcript| has_viewable_execute(transcript, id)).unwrap_or(false);
        }
        request_load();
        false
    }

    pub(in crate::tools) fn forget_viewable_sessions(ids: &[String]) {
        if let Some(h) = HOOKS.get() {
            (h.forget_viewable_sessions)(ids);
        }
    }

    pub(in crate::tools) fn viewable_cache_bytes() -> usize {
        HOOKS.get().map_or(0, |h| (h.viewable_cache_bytes)())
    }

    pub(in crate::tools) fn viewable_rest_trim(keep_sessions: Option<&[&str]>) {
        if let Some(h) = HOOKS.get() {
            (h.viewable_rest_trim)(keep_sessions);
        }
    }

    /// Compact single-line placeholder rendered while `codemode_tools` downloads or after failure.
    /// Subscribes inside `rune::region_with` because enclosing tool/row `rune::memo` scopes pause
    /// `Tracked` recording; the nested region propagates the dependency outward to `tm-{id}`,
    /// `memo_row`, and the virtual list's `Deferred` record so rows repaint immediately once loaded.
    pub(in crate::tools) fn unloaded_row<S: TimelineHost>(
        p: &Pal,
        prefix: &'static str,
        id: &str,
        label: &'static str,
        height: f32,
    ) -> El {
        let state = LOAD_STATE.get();
        let inputs = (
            p.theme,
            p.generation,
            p.dark,
            opencode_i18n::locale().id(),
            opencode_i18n::direction() as u8,
            label,
            height.to_bits(),
            state,
        );
        let inner = with_prefixed_key(prefix, id, |key| {
            rune::region_with(key, inputs, || {
                subscribe_ready();
                unloaded_row_face::<S>(p, label, height, state)
            })
        });
        still(inner)
    }

    fn recovery_button<S: TimelineHost>(p: &Pal, stale: bool) -> El {
        let action_label = if stale { opencode_i18n::t!("rune.plugins.reload") } else { opencode_i18n::t!("common.retry") };
        row()
            .role("button")
            .label_static(action_label)
            .h(20.0)
            .px(6.0)
            .center()
            .radius(4.0)
            .hover(p.hover)
            .press(p.pressed)
            .focus_default(p)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                if stale {
                    if let Some(reload) = HOST_RELOAD.get() {
                        reload(s);
                    }
                } else {
                    request_retry();
                }
            })
            .child(text(action_label).font(UI).color(p.text))
    }

    fn unloaded_row_face<S: TimelineHost>(p: &Pal, label: &'static str, height: f32, state: CodemodeLoadState) -> El {
        let base = row()
            .w_full()
            .h(height)
            .gap(6.0)
            .center_y()
            .child(text(label).key("title").font(UI).color(p.muted));
        match state {
            CodemodeLoadState::Failed { stale } => base.child(recovery_button::<S>(p, stale).key("action")),
            CodemodeLoadState::Idle | CodemodeLoadState::Loading | CodemodeLoadState::Ready => {
                base.child(text(opencode_i18n::t!("common.loading")).key("status").font(UI).color(p.faint))
            }
        }
    }
}
