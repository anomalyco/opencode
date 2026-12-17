//! Deferred history is never selectable, copyable console output or Markdown.
use opencode_kit::model::{Assistant, HistoryDetails, Message, Part, ReasoningText};
use rune::{El, Tx, row, text};

use crate::{TimelineHost, focus::FocusExt, palette::Pal, style::UI, tools::Call};

// The server keeps a message whole if any of its original parts contains
// the exact sentinel. Both the assistant marker and the sentinel are required.
const HINT: &str = "Expand to load details";

pub(crate) fn placeholder(c: &Call) -> bool {
    matches!(c.name, "shell" | "bash") && crate::tools::output_len(c) == HINT.len()
        && crate::tools::output(c) == HINT
}

/// Resolve against the current transcript, including any parts that joined a
/// Thought since its trigger was rendered. Hidden categories keep their saved
/// expansion preference without issuing reads.
pub enum Demand<'a> {
    Disclosure(&'a str),
    Open,
    Visible,
}

pub fn owners<'a, S: TimelineHost>(s: &'a S, session: &str, demand: Demand) -> Vec<&'a Assistant> {
    use crate::detail::{Category, Placement};
    use crate::turns::{Block, Step};
    let mut result = Vec::new();
    let Some(t) = s.transcript(session) else { return result };
    let detail = s.timeline_detail();
    let visible = |category| detail.placement(category) != Placement::Hidden;
    let thought_at = |key: &str| t.hot_index_of(key.strip_prefix("r-")?.rsplit_once('-')?.0);
    let requested = |category, prefix: &str| visible(category) && match demand {
        Demand::Disclosure(key) => key.starts_with(prefix),
        Demand::Open => detail.expanded(category) || s.expanded().iter().any(|key| {
            key.starts_with(prefix) && (category != Category::Thinking || thought_at(key).is_some())
        }),
        Demand::Visible => true,
    };
    let shell = requested(Category::Shell, "tool:");
    let thinking = requested(Category::Thinking, "r-");
    if !shell && !thinking { return result; }

    let shown = t.visible_len(s.session_revert(session));
    let messages = &t.messages[..shown];
    let target = if let Demand::Disclosure(key) = demand {
        if let Some(id) = key.strip_prefix("tool:") {
            return tool_owner(s, session, id).into_iter().collect();
        }
        let Some(at) = thought_at(key) else { return result };
        Some(at)
    } else {
        None
    };

    // Expanded defaults and disabling previews don't need to project any rows.
    let all = matches!(demand, Demand::Visible);
    let mut grouped = target.is_some();
    if target.is_none() {
        for m in messages {
            let Message::Assistant(a) = m else { continue };
            if !a.deferred() { continue; }
            if shell && a.parts.iter().any(|part| matches!(part, Part::Tool(c)
                if placeholder(&Call::from_payload(&c.id, &c.name, &c.status, &c.payload))
                && (all || s.expanded().get_prefixed("tool:", &c.id)
                    .map_or(detail.expanded(Category::Shell), |d| d.is_open()))))
            {
                result.push(a);
                continue;
            }
            if !thinking || !has_thought(a) { continue; }
            if all { result.push(a); }
            else { grouped = true; }
        }
    }
    if !grouped { return result; }

    // A switch, failed idle, changed-files row or interruption can split a turn
    // without a new prompt. Use exactly the spans the timeline rendered.
    let projection = crate::timeline::rows(s, t);
    for turn in projection.turns() {
        let span = turn.start..turn.end;
        if target.is_some_and(|at| !span.contains(&at)) { continue; }
        if !messages[span.clone()].iter().any(|m| matches!(m, Message::Assistant(a) if a.deferred() && has_thought(a))) { continue; }
        let blocks = crate::timeline::fold_span(s, t, messages, span, turn.live);
        for block in blocks {
            let (Block::Group { steps, .. } | Block::Thought { steps, .. }) = block else { continue };
            for run in steps.split(|step| !matches!(step, Step::Thought { .. })) {
                let Some(Step::Thought { msg, index, .. }) = run.first() else { continue };
                let open = crate::disclosure::with_thought_key(msg, *index, |key| match demand {
                    Demand::Disclosure(target) => key == target,
                    _ => crate::disclosure::is_open(s, key, detail.expanded(Category::Thinking)),
                });
                if !open { continue; }
                for step in run {
                    if let Step::Thought { msg, body, .. } = step && is_hint(body)
                        && let Some(Message::Assistant(a)) = t.hot_index_of(msg).and_then(|i| t.messages.get(i))
                        && a.deferred() && result.last().is_none_or(|old| old.id != a.id)
                    { result.push(a); }
                }
            }
        }
    }
    result
}

fn has_thought(a: &Assistant) -> bool {
    a.parts.iter().any(|p| matches!(p, Part::Reasoning { text, .. } if is_hint(text)))
}

fn is_hint(text: &ReasoningText) -> bool {
    text.len() == HINT.len() && text.as_cow() == HINT
}

fn owner<'a, S: TimelineHost>(s: &'a S, session: &str, matches: impl Fn(&Part) -> bool) -> Option<&'a Assistant> {
    let t = s.transcript(session)?;
    t.messages[..t.visible_len(s.session_revert(session))].iter().rev().find_map(|m| match m {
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
    owner(s, session, |part| matches!(part, Part::Tool(t) if t.id.as_ref() == id
        && placeholder(&Call::from_payload(&t.id, &t.name, &t.status, &t.payload))))
}

pub(crate) fn output<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, out: &str) -> Option<El> {
    if out != HINT { return None; }
    Some(status(s, p, session, tool_owner(s, session, id)?))
}

pub(crate) fn thought<S: TimelineHost>(s: &S, p: &Pal, body: &ReasoningText) -> Option<El> {
    if !is_hint(body) { return None; }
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
