//! Execute: flat `Execute` block under `full_codemode` (`anomalyco/opencode#66509`, `#67434`,
//! `tool-renderer.tsx:2110-2460`, `message-part.css:1213-1240`, `timeline-next.css:71-81`) and
//! shared helpers for `ScriptTool` (`tools/codemode.rs`), `ExecuteDetails` (`tools/details.rs`),
//! and script change output rows (`tools/script.rs`).

use opencode_kit::model::ToolStatus;
use rune::{El, Tx, col, el, icon, row, text};
use serde_json::Value;

use super::console::{capped, console};
use super::plain::{linked, one_line_prefix, strip_ansi};
use super::{Call, Ctx, Display, Fold, Press, Trigger, body, field, output, sub_key, trigger};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{INSTANT, TOOL_CODE, UI, readable};

/// `--execute-line-trim`: `(var(--line-height-base) - var(--line-height-compact)) / 2`
/// = `(20 - 16) / 2 = 2 pt` (`timeline-next.css:74-77`, `opencode#67434`).
const LINE_TRIM: f32 = 2.0;

/// Borrowed counterpart of [`script_output_text`]: skips allocating when output has no ANSI
/// escapes or `\r` line endings, avoiding multi-megabyte transient copies for collapsed rows.
fn script_output_cow<'a>(c: &Call<'a>) -> std::borrow::Cow<'a, str> {
    if has_error(c) {
        return std::borrow::Cow::Borrowed("");
    }
    let raw = output(c);
    if raw.trim().is_empty() {
        return std::borrow::Cow::Borrowed("");
    }
    match super::plain::clean(raw) {
        std::borrow::Cow::Borrowed(s) => {
            let trimmed = s.trim();
            if trimmed == "undefined" { std::borrow::Cow::Borrowed("") } else { std::borrow::Cow::Borrowed(trimmed) }
        }
        std::borrow::Cow::Owned(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed == "undefined" {
                std::borrow::Cow::Borrowed("")
            } else if trimmed.len() == s.len() {
                std::borrow::Cow::Owned(s)
            } else {
                std::borrow::Cow::Owned(trimmed.to_owned())
            }
        }
    }
}

/// What a script returned, shown as its Output row (`scriptOutputText`, `tool-renderer.tsx:1071`).
/// A failure shows on its failing row instead.
pub fn script_output_text(c: &Call) -> String {
    script_output_cow(c).into_owned()
}

/// Whether a flat `execute` block under `full_codemode` renders rows below its title line.
pub(super) fn shows_flat_body(c: &Call, after_changes: bool) -> bool {
    let any_calls = c.metadata["toolCalls"].as_array().is_some_and(|a| a.iter().any(|v| v["tool"].is_string()));
    let has_err = has_error(c);
    let has_out = !has_err && !after_changes && !script_output_cow(c).is_empty();
    any_calls || has_err || has_out
}

/// Flat `Execute` block used in the New timeline when `full_codemode` is enabled
/// (`tool-display.tsx:84`, `tool-renderer.tsx:2155-2167`, `opencode#67434`): static muted
/// title locked open over flush-left calls in the UI sans face, with `Output` moving after the
/// script's file changes when `after_changes` is true.
pub fn execute<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call, after_changes: bool) -> El {
    let raw_calls = c.metadata["toolCalls"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let any_calls = raw_calls.iter().any(|v| v["tool"].is_string());
    let error = error(c);
    let out = if error.is_some() || after_changes { std::borrow::Cow::Borrowed("") } else { script_output_cow(c) };
    let output_here = !out.is_empty();
    let opens = any_calls || error.is_some() || output_here;
    let mut d = Display::of(s, cx, c, opens);
    d.fold = if opens { Fold::Expanded } else { Fold::Collapsed };
    let t = Trigger { title: opencode_i18n::t!("ui.tool.execute").into(), compact: true, ..Default::default() };
    let code = field(c.input, "code").map(str::trim_end).filter(|code| !code.is_empty());
    let view_code = code.filter(|_| *c.status != ToolStatus::Pending).map(|_| view_code_button::<S>(p, cx.session, c.id).ml(4.0));
    let line = trigger(s, p, cx, c, d, t, Press::None, view_code);
    let root = col().w_full().hover_group_focus().hover_motion(INSTANT, INSTANT).child(line);
    if !opens {
        return root;
    }
    let (presses, limit) = shown_calls(s, c.id);
    let total = if any_calls { raw_calls.iter().filter(|v| v["tool"].is_string()).count() } else { 0 };
    let hidden = total.saturating_sub(limit);
    let owner = error.as_ref().and_then(|_| {
        raw_calls
            .iter()
            .rev()
            .filter(|v| v["tool"].is_string())
            .enumerate()
            .find(|(_, v)| v["status"] == "error")
            .map(|(from_end, _)| total - 1 - from_end)
    });
    let mut list = col().key(calls_key(c.id)).w_full().gap(6.0).mb(-LINE_TRIM);
    if hidden > 0 {
        list = list.child(more_button::<S>(p, c.id, presses + 1, hidden));
    }
    for (n, call) in raw_calls.iter().filter(|v| v["tool"].is_string()).enumerate().skip(hidden) {
        let err = if Some(n) == owner { error.as_deref() } else { None };
        list = list.child(call_row(s, p, cx, c.id, n, Some(call), err));
    }
    if let (true, Some(e)) = (owner.is_none_or(|o| o < hidden), error.as_deref()) {
        list = list.child(call_row(s, p, cx, c.id, total, None, Some(e)));
    }
    if output_here {
        list = list.child(output_row(s, p, cx.session, c.id, &out, true));
    }
    // Flat: 6 pt trigger bottom overhang + 2 pt = 8 pt `--execute-title-gap` (`timeline-next.css:503`).
    root.child(body(list, false, 2.0))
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
    *c.status == ToolStatus::Error || c.metadata["error"] == Value::Bool(true)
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
        .on_press_tx(move |s: &mut S, tx: &mut Tx| {
            reveal(s, tx);
            if last {
                tx.focus(list.clone(), tx.focus_visible());
            }
        })
        .child(text(label).font(TOOL_CODE).color(p.faint).group_color(p.text))
}

/// A runtime failure's message, without its "Error:" prefix; "Failed" when it says nothing.
pub fn error(c: &Call) -> Option<String> {
    let failed = *c.status == ToolStatus::Error || c.metadata["error"] == Value::Bool(true);
    failed.then(|| {
        let raw = opencode_kit::model::tool_error(c.metadata).filter(|e| !e.is_empty() && *c.status == ToolStatus::Error).unwrap_or(output(c));
        let text = strip_ansi(raw);
        let text = text.trim_start().strip_prefix("Error:").unwrap_or(&text).trim().to_owned();
        if text.is_empty() { opencode_i18n::t!("ui.toolErrorCard.failed").to_owned() } else { text }
    })
}

/// Single-line non-selectable `[k=v, ...]` preview cap (512 chars > 4× the widest timeline column),
/// preventing huge inline arguments (e.g. `write.content`) from being copied and Parley-shaped on
/// a `.truncate_fade()` trigger line.
const CALL_ARGS_MAX_CHARS: usize = 512;

fn call_args_summary(call: &Value) -> Option<String> {
    let obj = call["input"].as_object()?;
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

fn call_row<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, id: &str, n: usize, call: Option<&Value>, error: Option<&str>) -> El {
    let failed = call.is_none_or(|c| c["status"] == "error");
    let entries = call.and_then(|c| c["input"].as_object());
    let opens = entries.is_some_and(|e| !e.is_empty()) || error.is_some();
    let k = sub_key(id, format!("call-{n}"));
    let open = opens && s.expanded().contains(&k);
    let warn_icon = || icon(&rune_theme_opencode::icons::OUTLINE_HEXAGONAL_WARNING, 14.0).color(p.danger).offset(0.0, 1.0);
    let mut line = row().key(format!("call-{n}")).w_full().gap(6.0).center_y();
    if let Some(c) = call {
        let name = c["tool"].as_str().unwrap_or("");
        let running = c["status"] == "running";
        let name_font = UI.lh(20.0);
        let shown = if running && cx.live {
            crate::working::shimmer(s, p, name, name_font)
        } else {
            text(name.to_owned()).font(name_font).color(p.text)
        };
        line = line.child(shown.key("name"));
    }
    if failed {
        line = line.child(el().key("warn").w(14.0).center().child(warn_icon()));
    }
    let summary = match call {
        Some(c) => call_args_summary(c),
        None => error.and_then(|e| e.lines().next()).map(str::to_owned),
    };
    if let Some(sum) = summary.filter(|_| !open) {
        let args = text(sum).key("args").font(TOOL_CODE).color(if call.is_some() { p.muted } else { p.danger }).truncate_fade().shrink().min_w(0.0);
        line = line.child(if opens && call.is_some() { args.group_color(p.text) } else { args });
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
            .on_press_tx(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    }
    let mut item = col().key(format!("call-item-{n}")).w_full().child(line);
    if !open {
        return item;
    }
    if let Some(entries) = entries.filter(|e| !e.is_empty()) {
        let mut list = col().key("input").w_full().gap(2.0).pl(13.0);
        for (key, value) in entries {
            let value = value.as_str().map_or_else(|| serde_json::to_string_pretty(value).unwrap_or_default(), str::to_owned);
            list = list.child(
                row().w_full().gap(6.0).child(text(format!("{key}:")).font(TOOL_CODE).color(p.muted))
                    .child(readable(p, text(value).font(TOOL_CODE).color(p.text).wrap_anywhere()).shrink().min_w(0.0)),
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

/// Script output row (`ExecuteOutputRow`).
pub(crate) fn output_row<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, out: &str, flat: bool) -> El {
    let k = sub_key(id, "output");
    // Shutting, the chevron and the row flip at once, while the output stays mounted under the
    // row's clip: its height drops now so the fold springs from the press.
    let open = s.expanded().contains(&k);
    let shutting = crate::disclosure::is_shutting(s, &k);
    let lines = out.split('\n').count();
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
        .on_press_tx(crate::disclosure::toggle::<S>(k, format!("tool-{id}")));
    if !flat {
        line = line.child(el().w(14.0).center().child(chevron(p, open)));
    }
    let name_font = if flat { UI.lh(20.0) } else { TOOL_CODE };
    let name_color = if flat { p.muted } else { p.text };
    line = line
        .child(text(opencode_i18n::t!("ui.tool.execute.output")).key("name").font(name_font).color(name_color))
        .child(text(opencode_i18n::plural!("ui.tool.execute.lines", lines)).key("args").font(TOOL_CODE).color(p.muted).group_color(p.text));
    let c = col().key(if flat { format!("script-output-{id}") } else { "output-item".into() }).w_full().child(line);
    if !open && !shutting {
        return c;
    }
    let body = crate::disclosure::reveal(
        s.knobs(),
        col().key("output").w_full().pl(if flat { 0.0 } else { 20.0 }).mt(4.0).child(console(s, p, session, id, None, out)),
    );
    c.child(if shutting { crate::disclosure::closing_holder(body) } else { body })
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
            .on_press_tx(move |s: &mut S, _: &mut Tx| {
                let expanded = s.expanded_mut();
                expanded.retain(|k| !k.starts_with("execute-details:"));
                expanded.insert(open.clone());
            })
            .child(icon(&rune_theme_opencode::icons::CODE_SLASH, 14.0).color(p.text)),
    )
}
