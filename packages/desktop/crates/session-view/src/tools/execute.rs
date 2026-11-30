//! Execute helpers shared by `ScriptTool` (`tools/codemode.rs`), `ExecuteDetails` (`tools/details.rs`),
//! and script change output rows (`tools/script.rs`).

use opencode_kit::model::ToolStatus;
use rune::{El, Tx, col, el, icon, row, text};
use serde_json::Value;

use super::console::console;
use super::plain::strip_ansi;
use super::{Call, output, sub_key};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{INSTANT, TOOL_CODE, UI};

/// What a script returned, shown as its Output row (`scriptOutputText`, `tool-renderer.tsx:1071`).
/// A failure shows on its failing row instead.
pub fn script_output_text(c: &Call) -> String {
    if error(c).is_some() {
        return String::new();
    }
    strip_ansi(output(c)).replace("\r\n", "\n").replace('\r', "\n").trim().to_owned()
}

/// How many of a script's latest calls show when it opens, and how many more each "+N more" adds.
const CALLS_SHOWN: usize = 10;
const CALLS_REVEALED: usize = 50;

/// How many "+N more" reveals are open on script `id`, and the resulting visible call count.
pub fn shown_calls<S: TimelineHost>(s: &S, id: &str) -> (usize, usize) {
    let presses = (1..).take_while(|k| s.expanded().contains(&sub_key(id, format!("more-{k}")))).count();
    (presses, CALLS_SHOWN + presses * CALLS_REVEALED)
}

/// Whether Code Mode reported at least one nested call, without allocating.
pub fn has_calls(metadata: &Value) -> bool {
    metadata["toolCalls"].as_array().is_some_and(|a| a.iter().any(|v| v["tool"].is_string()))
}

/// Whether an `execute` call failed, without allocating or stripping ANSI.
pub fn has_error(c: &Call) -> bool {
    *c.status == ToolStatus::Error || c.metadata["error"] == Value::Bool(true)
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

fn chevron(p: &Pal, open: bool) -> El {
    let glyph = if open { &rune_theme_opencode::icons::CHEVRON_DOWN } else { &rune_theme_opencode::icons::CHEVRON_RIGHT };
    icon(glyph, 12.0).color(p.icon_muted).group_color(p.text)
}

/// Script output row (`ExecuteOutputRow`).
pub(crate) fn output_row<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, out: &str, flat: bool) -> El {
    let k = sub_key(id, "output");
    let open = s.expanded().contains(&k);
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
    if open {
        c.child(crate::disclosure::reveal(
            s.knobs(),
            col().key("output").w_full().pl(if flat { 0.0 } else { 20.0 }).mt(4.0).child(console(s, p, session, id, None, out)),
        ))
    } else {
        c
    }
}

/// View code: a 24 pt ghost icon button that opens the script and its result in a dialog.
pub(super) fn view_code_button<S: TimelineHost>(p: &Pal, session: &str, id: &str) -> El {
    let open = super::details::key(session, id);
    row()
        .key("view-code")
        .role("button")
        .label_static(opencode_i18n::t!("ui.tool.execute.viewCode"))
        .help(opencode_i18n::t!("ui.tool.execute.viewCode"))
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .on_press_tx(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.expanded_mut().insert(open.clone());
        })
        .child(crate::style::hover_reveal(icon(&rune_theme_opencode::icons::CODE_SLASH, 14.0).color(p.text)))
}
