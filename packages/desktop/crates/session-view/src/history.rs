//! Deferred history is never selectable, copyable console output or Markdown.
use opencode_kit::model::{Assistant, HistoryDetails, Message, Part, ReasoningText};
use rune::{El, Tx, row, text};

use crate::{TimelineHost, focus::FocusExt, palette::Pal, style::UI, tools::Call};

// Only a marked assistant can own a placeholder. Ordinary output with these
// words is still real content, including after the full message arrives.
const HINT: &str = "Expand to load details";

pub(crate) fn placeholder(c: &Call) -> bool {
    matches!(c.name, "shell" | "bash") && crate::tools::output_len(c) == HINT.len()
        && crate::tools::output(c) == HINT
}

fn owner<'a, S: TimelineHost>(s: &'a S, session: &str, matches: impl Fn(&Part) -> bool) -> Option<&'a Assistant> {
    s.transcript(session)?.messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) if a.deferred() && a.parts.iter().any(&matches) => Some(a),
        _ => None,
    })
}

pub(crate) fn trigger<S: TimelineHost>(session: &str, c: &Call, line: El) -> El {
    if !placeholder(c) { return line; }
    let (session, key) = (session.to_owned(), crate::tools::key(c.id));
    line.on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
        s.hover_detail(&session, &key, inside, tx);
    })
}

pub(crate) fn tool_owner<'a, S: TimelineHost>(s: &'a S, session: &str, id: &str) -> Option<&'a Assistant> {
    owner(s, session, |part| matches!(part, Part::Tool(t) if t.id.as_ref() == id))
}

pub(crate) fn output<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, out: &str) -> Option<El> {
    if out != HINT { return None; }
    Some(status(s, p, session, tool_owner(s, session, id)?))
}

pub(crate) fn thought<S: TimelineHost>(s: &S, p: &Pal, body: &ReasoningText) -> Option<El> {
    if body.len() != HINT.len() || body.as_cow() != HINT { return None; }
    let session = s.displayed_session_id()?;
    let a = owner(s, session, |part| matches!(part, Part::Reasoning { text, .. } if std::ptr::eq(text, body)))?;
    Some(status(s, p, session, a))
}

fn status<S: TimelineHost>(s: &S, p: &Pal, session: &str, a: &Assistant) -> El {
    if a.details() == HistoryDetails::Failed {
        let (session, message) = (session.to_owned(), a.id.clone());
        let retry = opencode_i18n::t!("ui.sessionTurn.diffs.retry");
        return row().gap(8.0)
            .child(text(opencode_i18n::t!("rune.session.detailsFailed")).font(UI).color(p.muted))
            .child(text(retry).key("retry-detail").role("button").label_static(retry)
                .font(UI).color(p.accent).radius(4.0).focusable(true).focus_default(p)
                .on_press(move |s: &mut S, _: &mut Tx| s.retry_detail(&session, &message)));
    }
    let loading = opencode_i18n::t!("rune.web.loading");
    crate::working::shimmer(s, p, loading, UI).role("status").label_static(loading)
}
