//! Non-generic trigger types, card/row layout chrome, and zero-allocation disclosure key probes
//! outlined from [`super`], [`super::execute`], and [`super::lists`].

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash};

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, TextStyle, col, el, icon, row, text};
use rune_knobs::Knobs;
use rune_theme_opencode::icons;

use super::Call;
use crate::disclosure::{Disclosure, Disclosures};
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{TOOL_CODE, UI};

/// `--execute-line-trim`: `(var(--line-height-base) - var(--line-height-compact)) / 2`
/// = `(20 - 16) / 2 = 2 pt` (`timeline-next.css:74-77`, `opencode#67434`).
const EXECUTE_LINE_TRIM: f32 = 2.0;

struct StackKey {
    buf: [u8; 160],
    len: usize,
    overflow: bool,
}

impl StackKey {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0u8; 160],
            len: 0,
            overflow: false,
        }
    }

    #[inline]
    fn as_str(&self) -> Option<&str> {
        if self.overflow {
            return None;
        }
        std::str::from_utf8(&self.buf[..self.len]).ok()
    }
}

impl std::fmt::Write for StackKey {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if self.overflow {
            return Err(std::fmt::Error);
        }
        let bytes = s.as_bytes();
        let Some(end) = self.len.checked_add(bytes.len()) else {
            self.overflow = true;
            return Err(std::fmt::Error);
        };
        let Some(dst) = self.buf.get_mut(self.len..end) else {
            self.overflow = true;
            return Err(std::fmt::Error);
        };
        dst.copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

/// Formats `args` into a 160-byte stack buffer for probe-only `&str` lookups, falling back to a
/// heap `String` only when the formatted key exceeds 160 bytes.
#[inline]
fn with_stack_fmt<R>(args: std::fmt::Arguments<'_>, f: impl FnOnce(&str) -> R) -> R {
    let mut buf = StackKey::new();
    if std::fmt::write(&mut buf, args).is_ok()
        && let Some(s) = buf.as_str()
    {
        return f(s);
    }
    let owned = std::fmt::format(args);
    f(&owned)
}

/// Whether `expanded` holds an open disclosure for `tool:{id}/{kind}-{n}`, matching
/// `super::sub_key(id, format!("{kind}-{n}"))` without heap allocation up to 160 bytes.
#[inline(never)]
pub(super) fn sub_key_open_indexed(expanded: &Disclosures, id: &str, kind: &str, n: usize) -> bool {
    if expanded.none_touched() {
        return false;
    }
    with_stack_fmt(format_args!("tool:{id}/{kind}-{n}"), |key| {
        expanded.contains(key)
    })
}

/// How many consecutive `more-1`, `more-2`, … reveals are open on script `id`.
#[inline(never)]
pub(super) fn shown_call_presses(expanded: &Disclosures, id: &str) -> usize {
    if expanded.none_touched() {
        return 0;
    }
    (1usize..)
        .take_while(|&k| sub_key_open_indexed(expanded, id, "more", k))
        .count()
}

/// Single allocation-free lookup of `(open, shutting)` for `tool:{id}/output`.
#[inline(never)]
pub(super) fn output_disclosure_state(expanded: &Disclosures, id: &str) -> (bool, bool) {
    let state = expanded.get_parts("tool:", id, "/output");
    let open = state.as_ref().is_some_and(Disclosure::open);
    let shutting = matches!(state, Some(Disclosure::Shutting { .. }));
    (open, shutting)
}

/// A trigger's words: Desktop's `TriggerTitle`.
#[derive(Default)]
pub struct Trigger {
    /// Shimmers while the call runs.
    pub title: Cow<'static, str>,
    /// Desktop's compact tools (shell, execute): a medium title, 6 pt gaps and a 16 pt arrow
    /// box. The rest set their title in the regular weight inside a group, 8 pt from the words
    /// after it.
    pub compact: bool,
    pub subtitle: Option<String>,
    pub console_command: bool,
    pub args: Vec<String>,
    /// "(3 matches)" after a dot, from a search's count.
    pub matches: Option<String>,
    /// The subtitle in the code font (a shell's command).
    pub code: bool,
    /// A link in the subtitle's place (a fetch's URL).
    pub link: Option<El>,
    /// A tag at the end of the line, and whether it reads as a failure: how a command ended when
    /// it did not succeed (`timeline-next/tools/shell.tsx`'s `shellOutcome`).
    pub tag: Option<(String, bool)>,
}

/// What a trigger does when pressed.
pub enum Press {
    /// Nothing: the call has nothing more to show.
    None,
    /// Opens and closes the call (or part of it) kept open under this key.
    Toggle(String),
}

#[inline(never)]
pub(super) fn shell_message_failed(c: &Call) -> bool {
    let (st, exit) = (c.summary().meta_status(), c.summary().exit());
    matches!(st, Some("timeout" | "killed"))
        || (st == Some("exited") && exit.is_some_and(|e| e != 0))
}

#[inline(never)]
pub(super) fn shell_message_frame(shell: El, open: bool, error: Option<(f32, El)>) -> El {
    let call = col().key("shell-message");
    let call = if open {
        call.self_start()
    } else {
        call.w_full()
    }
    .child(shell);
    match error {
        Some((wide, card)) => call.min_w(wide).child(card),
        None => call,
    }
}

#[inline(never)]
pub(super) fn hash_call_identity(h: &mut DefaultHasher, c: &Call, action_version: u64) {
    (
        c.id,
        c.name,
        std::mem::discriminant(c.status),
        action_version,
    )
        .hash(h);
    (c.summary().input.input_hash, c.summary().metadata_hash).hash(h);
}

#[inline]
pub(super) fn memo_tool(id: &str, version: u64, build: impl FnOnce() -> El) -> El {
    with_prefixed_key("tm-", id, |key| rune::memo(key, version, || wrap_full_col(build())))
}

#[inline(never)]
fn wrap_full_col(child: El) -> El {
    col().w_full().child(child)
}

#[inline(never)]
pub(super) fn static_title(p: &Pal, label: &str, font: TextStyle) -> El {
    text(label.to_owned())
        .key("title")
        .font(font)
        .color(p.muted)
}

#[inline(never)]
pub(super) fn finish_trigger_actions(
    button: El,
    slots: [Option<El>; 3],
    decorated: bool,
) -> (El, bool) {
    let actions: Vec<El> = slots.into_iter().flatten().collect();
    super::chrome::finish_trigger_line(button, actions, decorated)
}

#[inline(never)]
pub(crate) fn action_line(line: El, button: El, actions: Vec<El>) -> El {
    if actions.is_empty() {
        line.child(button.grow(1.0))
    } else {
        line.justify_between()
            .child(button)
            .child(row().key("actions").gap(2.0).center_y().children(actions))
    }
}

/// A tool with nothing to open: its trigger line, the hover group its buttons follow.
#[inline(never)]
pub fn still(line: El) -> El {
    col()
        .w_full()
        .hover_group_focus()
        .child(line)
}

/// What an open call shows, under its trigger: `rail` insets it 12, as Desktop insets a tool's
/// content; a shell's console and a file's diff run full width.
#[inline(never)]
pub fn body(content: El, rail: bool, gap: f32) -> El {
    let b = col().key("body").w_full().pt(gap).child(content);
    if rail { b.pl(12.0) } else { b }
}

fn chevron(p: &Pal, open: bool) -> El {
    let glyph = if open {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    icon(glyph, 12.0).color(p.icon_muted).group_color(p.text)
}

#[inline(never)]
pub(super) fn execute_calls_list(id: &str) -> El {
    with_prefixed_key("calls-", id, |key| col().key(key)).w_full().gap(6.0).mb(-EXECUTE_LINE_TRIM)
}

#[inline(never)]
pub(super) fn execute_more_face(p: &Pal, hidden: usize) -> El {
    let label = opencode_i18n::plural!("ui.common.moreCount", hidden);
    row()
        .key("calls-more")
        .role("button")
        .label(label.clone())
        .radius(4.0)
        .focus_default(p)
        .hover_group_focus()
        .child(
            text(label)
                .font(TOOL_CODE)
                .color(p.faint)
                .group_color(p.text),
        )
}

#[inline(never)]
pub(super) fn execute_report_frame(words: El, logs: Option<El>) -> El {
    match logs {
        Some(logs) => col()
            .w_full()
            .gap(8.0)
            .child(words.key("cause"))
            .child(logs.key("logs")),
        None => words,
    }
}

/// Explicit accessible name for an expandable Code Mode call trigger so shimmering,
/// expanded/collapsed toggles, and the failure warning icon never drop spoken context.
#[inline(never)]
pub(super) fn call_button_label(name: &str, args: Option<&str>, failed: bool) -> String {
    let mut label = if failed {
        opencode_i18n::t!("rune.tool.failed", tool = name)
    } else {
        name.to_owned()
    };
    if let Some(sum) = args.map(str::trim).filter(|s| !s.is_empty()) {
        if !label.is_empty() {
            label.push(' ');
        }
        label.push_str(sum);
    }
    label
}

#[inline(never)]
pub(super) fn execute_call_line(
    p: &Pal,
    n: usize,
    name: &str,
    args_summary: Option<&str>,
    shimmer: Option<El>,
    flags: [bool; 4],
) -> El {
    let [opens, open, failed, interrupted] = flags;
    let shown = shimmer.unwrap_or_else(|| {
        let name_el = text(name.to_owned())
            .font(UI.lh(20.0))
            .color(if interrupted { p.faint } else { p.text });
        if interrupted && opens {
            name_el.group_color(p.text)
        } else {
            name_el
        }
    });
    let mut line = with_stack_fmt(format_args!("call-{n}"), |k| row().key(k))
        .w_full()
        .gap(6.0)
        .center_y()
        .child(shown.key("name"));
    if failed {
        let warn = icon(&icons::OUTLINE_HEXAGONAL_WARNING, 14.0)
            .color(p.danger)
            .offset(0.0, 1.0);
        line = line.child(el().key("warn").w(14.0).center().child(warn));
    }
    if !open && let Some(sum) = args_summary {
        let ink = if interrupted { p.faint } else { p.muted };
        let args = text(sum.to_owned())
            .key("args")
            .font(TOOL_CODE)
            .color(ink)
            .truncate_fade()
            .shrink()
            .min_w(0.0);
        line = line.child(if opens {
            args.group_color(p.text)
        } else {
            args
        });
    }
    if opens {
        line = line
            .role("button")
            .label(call_button_label(name, args_summary, failed))
            .expanded(open)
            .radius(4.0)
            .focus_default(p)
            .hover_group_focus();
    }
    line
}

#[inline(never)]
pub(super) fn execute_call_item(n: usize, line: El, body: Option<El>) -> El {
    let item = with_stack_fmt(format_args!("call-item-{n}"), |k| col().key(k))
        .w_full()
        .child(line);
    match body {
        Some(b) => item.child(b),
        None => item,
    }
}

#[inline(never)]
pub(super) fn execute_output_line(p: &Pal, id: &str, lines: usize, open: bool, flat: bool) -> El {
    let title = opencode_i18n::t!("ui.tool.execute.output");
    let count = opencode_i18n::plural!("ui.tool.execute.lines", lines);
    let mut line = if flat {
        with_prefixed_key("output-row-", id, |key| row().key(key))
    } else {
        row().key("output-row")
    }
        .w_full()
        .gap(6.0)
        .center_y()
        .role("button")
        .label(format!("{title} {count}"))
        .expanded(open)
        .radius(4.0)
        .focus_default(p)
        .hover_group_focus();
    if !flat {
        line = line.child(el().w(14.0).center().child(chevron(p, open)));
    }
    let name_font = if flat { UI.lh(20.0) } else { TOOL_CODE };
    let name_color = if flat { p.muted } else { p.text };
    line.child(
        text(title)
            .key("name")
            .font(name_font)
            .color(name_color),
    )
    .child(
        text(count)
            .key("args")
            .font(TOOL_CODE)
            .color(p.muted)
            .group_color(p.text),
    )
}

#[inline(never)]
pub(super) fn execute_output_item(id: &str, flat: bool, line: El) -> El {
    if flat {
        with_prefixed_key("script-output-", id, |key| col().key(key)).w_full().child(line)
    } else {
        col().key("output-item").w_full().child(line)
    }
}

#[inline(never)]
pub(super) fn execute_output_body(
    knobs: &Knobs,
    header: El,
    content: El,
    flat: bool,
    shutting: bool,
) -> El {
    let body = crate::disclosure::reveal(
        knobs,
        col()
            .key("output")
            .w_full()
            .pl(if flat { 0.0 } else { 20.0 })
            .mt(4.0)
            .child(content),
    );
    header.child(crate::disclosure::body_slot(body, shutting))
}

#[inline(never)]
pub(super) fn execute_view_code_face(p: &Pal) -> El {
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
        .child(icon(&icons::CODE_SLASH, 14.0).color(p.text))
}
