//! Retained background-shell lookup, event-row disclosure tracking, and static `ConsoleOutput`
//! rendering shared by [`super`] and [`crate::activity::shell_event`].

use std::borrow::Cow;
use std::sync::Arc;

use opencode_kit::model::{Inbox, Message, Notice, NoticeKind, ShellFinished, Transcript};
use rune::{El, col, el, text};

use super::{
    Call, ConsoleFold, Part, RING, console_shell, exceeds_inline_console, follow, log, output,
    output_view_opt, section, section_text,
};
use crate::TimelineHost;
use crate::disclosure::Disclosure;
use crate::palette::Pal;
use crate::style::TOOL_CODE;

fn find_in_transcript<'a>(t: &'a Transcript, shell_id: &str) -> Option<&'a ShellFinished> {
    if shell_id.is_empty() {
        return None;
    }
    t.messages.iter().rev().find_map(|m| match m {
        Message::Notice(Notice { kind: NoticeKind::Finished(fin), .. })
            if !fin.subagent && fin.shell.as_deref() == Some(shell_id) =>
        {
            fin.shell_result.as_deref()
        }
        _ => None,
    })
}

fn find_in_inbox<'a>(inbox: &'a Inbox, shell_id: &str) -> Option<&'a ShellFinished> {
    if shell_id.is_empty() {
        return None;
    }
    inbox.waiting_notices().find_map(|n| match &n.kind {
        NoticeKind::Finished(fin) if !fin.subagent && fin.shell.as_deref() == Some(shell_id) => {
            fin.shell_result.as_deref()
        }
        _ => None,
    })
}

/// Inspects the retained [`ShellFinished`] for `shell_id` in `session`'s transcript or waiting
/// inbox without cloning its body unless `f` chooses to.
pub(crate) fn with_finished<S: TimelineHost, R>(
    s: &S,
    session: &str,
    shell_id: &str,
    f: impl FnOnce(&ShellFinished) -> R,
) -> Option<R> {
    if shell_id.is_empty() {
        return None;
    }
    let mut f = Some(f);
    if let Some(hit) = s
        .with_transcript(session, |t| {
            find_in_transcript(t, shell_id).and_then(|sr| f.take().map(|cb| cb(sr)))
        })
        .flatten()
    {
        return Some(hit);
    }
    let cb = f?;
    s.inbox_for(session).and_then(|ib| find_in_inbox(ib, shell_id)).map(cb)
}

fn finished_body<S: TimelineHost>(s: &S, session: &str, shell_id: &str) -> Option<String> {
    with_finished(s, session, shell_id, |sr| {
        sr.body.as_deref().filter(|b| !b.is_empty()).map(str::to_owned)
    })
    .flatten()
}

/// Whether the launch event disclosure (`c-ev-{id}`) or an expanded shell event list item
/// (`:item-`) is currently open, so `Followers` streams live `/api/shell/:id/output`.
pub(super) fn event_open<S: TimelineHost>(s: &S, c: &Call) -> bool {
    let exp = s.expanded();
    if exp.none_touched() {
        return false;
    }
    if exp.get_prefixed("c-ev-", c.id).is_some_and(Disclosure::is_open) {
        return true;
    }
    exp.iter().any(|k| k.contains(":item-") && (k.starts_with("c-ev-") || k.contains(":events:")))
}

/// Live shell buffer when non-empty, else retained [`ShellFinished`] body for `session` (so
/// grouped background shell cards keep their output after restart or past the server's exited
/// shell cache), else the call's stored tool result.
pub(super) fn current_output<'a, S: TimelineHost>(
    s: &'a S,
    session: Option<&str>,
    c: &Call<'a>,
) -> Cow<'a, str> {
    if let Some((id, _)) = follow(c, |_| false) {
        if let Some(live) = s.shell_output(id).filter(|o| !o.is_empty()) {
            return Cow::Borrowed(live);
        }
        if let Some(body) = session.and_then(|sid| finished_body(s, sid, id)) {
            return Cow::Owned(body);
        }
    }
    output(c)
}

pub(super) fn current_output_shared<'a, S: TimelineHost>(
    s: &'a S,
    session: Option<&str>,
    c: &Call<'a>,
) -> (Cow<'a, str>, Option<Arc<str>>) {
    if let Some((id, _)) = follow(c, |_| false) {
        if let Some(live) = s.shell_output(id).filter(|o| !o.is_empty()) {
            return (Cow::Borrowed(live), None);
        }
        if let Some(body) = session.and_then(|sid| finished_body(s, sid, id)) {
            return (Cow::Owned(body), None);
        }
    }
    (output(c), c.payload.output_arc(c.status))
}

pub(super) fn current_output_len<S: TimelineHost>(
    s: &S,
    session: Option<&str>,
    c: &Call<'_>,
) -> usize {
    if let Some((id, _)) = follow(c, |_| false) {
        if let Some(live) = s.shell_output(id).filter(|o| !o.is_empty()) {
            return live.len();
        }
        if let Some(len) = session.and_then(|sid| {
            with_finished(s, sid, id, |sr| {
                sr.body.as_deref().filter(|b| !b.is_empty()).map(str::len)
            })
            .flatten()
        }) {
            return len;
        }
    }
    crate::tools::output_len(c)
}

/// Reuses [`super::console`]'s card, hairline border, `MAX_H`-capped scroll viewport, and
/// hover-reveal copy buttons for an expanded background shell event row (`ConsoleFold::Static`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn shell_console<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    card_id: &str,
    command: Option<&str>,
    body: Option<&str>,
    empty_label: Option<&str>,
    copy_command: impl Fn(&mut S) -> Option<String> + 'static,
    copy_output: impl Fn(&mut S) -> Option<String> + 'static,
) -> El {
    let mut stack = col().key("bash-body").w_full();
    let mut has_cmd = false;
    if let Some(cmd) = command.filter(|c| !c.is_empty()) {
        has_cmd = true;
        let words = if exceeds_inline_console(cmd) {
            log::rows::<S>(p, cmd, TOOL_CODE, p.text, false, TOOL_CODE.line_px())
        } else {
            text(cmd.to_owned()).font(TOOL_CODE).color(p.text).wrap_anywhere()
        };
        let part = Part {
            name: "command",
            fill: p.bg_base,
            label: opencode_i18n::t!("ui.message.copy"),
            rule: false,
        };
        stack = stack.child(section(s, p, card_id, part, words, copy_command));
    }
    if let Some(raw) = body.filter(|b| !b.is_empty()) {
        let words = output_view_opt::<S>(p, session, None, raw, None, true);
        let part = Part {
            name: "result",
            fill: p.layer1,
            label: opencode_i18n::t!("ui.message.copyOutput"),
            rule: has_cmd,
        };
        stack = stack.child(section(s, p, card_id, part, words, copy_output));
    } else if let Some(note) = empty_label.filter(|n| !n.is_empty()) {
        let rule_h = if has_cmd { crate::scroller::border_width(RING) } else { 0.0 };
        let words = text(note.to_owned()).font(TOOL_CODE).color(p.faint).wrap_anywhere();
        let mut sec = col().key("result").w_full().fill(p.layer1).child(section_text(p, words, rule_h));
        if has_cmd {
            sec = sec.child(el().key("rule").absolute(0.0, 0.0).w_full().h(rule_h).fill(p.border));
        }
        stack = stack.child(sec);
    }
    console_shell(p, stack, ConsoleFold::Static, false)
}
