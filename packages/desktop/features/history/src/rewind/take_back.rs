//! Stop before the model has answered takes the prompt back into the composer, as Desktop's
//! does (opencode#65505: `packages/app/src/session/composer/adapter.ts:57-70`,
//! `session/revert.ts:289-309`). Each session's is a [`TakeBack`] machine
//! (`opencode_runtime::machines::take_back`); this carries out what it asks.
//!
//! Desktop waits for the run to settle and then reads the session's messages. Here the run's own
//! end on the event stream is that moment: every event before it has been applied, so what the
//! prompt was answered with is all there. The commit still waits on the server first.

use opencode_kit::client::{Ticket, TicketKind, Write};
use opencode_kit::model::{Message, NoticeKind, Part};
use opencode_runtime::machines::take_back::{Effect, Event, Prompt};
use rune::machine::Attempt;
use serde_json::Value;

use super::{RewindHost, SavedDraft, draft_from_message};

pub type TakeBack = opencode_runtime::machines::take_back::TakeBack<SavedDraft>;

/// The latest prompt (its id and text), unless the model has already answered it with text or a
/// tool call, or something else has run since: a shell command, a compaction and a synthetic
/// prompt each start a run of their own (`session-domain.ts:7-27` `selectUnansweredPrompt`).
pub fn unanswered(messages: &[Message]) -> Option<(&str, std::borrow::Cow<'_, str>)> {
    let at = messages.iter().rposition(|m| matches!(m, Message::User { .. }))?;
    let Message::User { id, text } = &messages[at] else { return None };
    let answered = messages[at + 1..].iter().any(|m| match m {
        Message::Note { .. } | Message::Compaction(_) => true,
        // The synthetic messages the transcript keeps: a restart, and a background shell's,
        // subagent's or script's report.
        Message::Notice(n) => matches!(n.kind, NoticeKind::Restart | NoticeKind::Finished(_) | NoticeKind::Job { .. }),
        Message::Assistant(a) => a.parts.iter().any(|p| match p {
            Part::Tool(_) => true,
            Part::Text { text } => !text.is_blank(),
            Part::Reasoning { .. } => false,
        }),
        Message::User { .. } => false,
    });
    (!answered).then(|| (id.as_str(), text.as_cow()))
}

/// Stop was asked for in `session`: it takes the prompt back only from an empty composer with
/// nothing queued or pending, since a draft or a waiting prompt means the user has moved on
/// (`adapter.ts:61-64`).
pub fn stopped(host: &mut dyn RewindHost, session: &str) {
    let waiting = host.inbox(session).is_some_and(|i| !i.items.is_empty() || i.compaction.is_some());
    let clear = !waiting && host.capture_draft(session).is_empty();
    step(host, session, Event::Stopped { clear });
    // The fixture and the storybook answer as a server whose run the stop interrupted.
    if host.is_simulated() {
        step(host, session, Event::Acknowledged { interrupted: true });
    }
}

/// The server answered `session`'s interrupt.
pub fn acknowledged(host: &mut dyn RewindHost, session: &str, interrupted: bool) {
    if host.rewind().taking.contains_key(session) {
        step(host, session, Event::Acknowledged { interrupted });
    }
}

/// `session`'s run ended.
pub fn run_ended(host: &mut dyn RewindHost, session: &str) {
    if !host.rewind().taking.contains_key(session) {
        return;
    }
    let found = host.transcript(session).and_then(|t| unanswered(&t.messages)).map(|(id, text)| (id.to_owned(), text.into_owned()));
    let unanswered = found.map(|(message, text)| {
        let draft = draft_from_message(host, &message, &text);
        Prompt { message, draft }
    });
    step(host, session, Event::RunEnded { unanswered });
}

/// `Incoming::Settled` for a take-back's ticket.
pub fn settled(host: &mut dyn RewindHost, session: &str, attempt: u32, ok: bool) {
    step(host, session, Event::Settled { attempt: Attempt(attempt), ok });
}

/// Window in which a refused step loaded from history is still fresh enough to restore its prompt
/// (`recentFailure` in `packages/app/src/session/composer/go-limit-tray.tsx:87-99`, `opencode#69590`).
const RECENT_FAILURE_MS: i64 = 60_000;

fn recall_step_failure(host: &mut dyn RewindHost, session: &str, ty: &str, assistant_id: &str, created_ms: i64) -> bool {
    if !matches!(ty, "provider.free-limit" | "provider.go-limit" | "provider.go-access" | "provider.go-active") || assistant_id.is_empty() {
        return false;
    }
    let end = host
        .transcript(session)
        .and_then(|t| t.messages.iter().position(|m| matches!(m, Message::Assistant(a) if a.id == assistant_id)));
    // The history may not hold the refused step yet; `recall_recent_limit` tries again once it does.
    let Some(end) = end else {
        return false;
    };
    let key = format!("{session}:{assistant_id}:{created_ms}");
    {
        let recalled = &mut host.rewind_mut().recalled;
        if recalled.contains(&key) {
            return false;
        }
        if recalled.len() >= 256 {
            recalled.clear();
        }
        recalled.insert(key);
    }
    let current = host.capture_draft(session);
    if !current.entry.text.is_empty()
        || !current.entry.pills.is_empty()
        || !current.files.is_empty()
        || !current.dehydrated.is_empty()
        || !current.paths.is_empty()
        || !current.context.is_empty()
        || !current.quotes.is_empty()
    {
        return false;
    }
    let found = host.transcript(session).and_then(|t| {
        for item in t.messages.get(..end)?.iter().rev() {
            match item {
                Message::Note { .. } | Message::Compaction(_) => return None,
                Message::Notice(n)
                    if matches!(n.kind, NoticeKind::Idle | NoticeKind::Restart | NoticeKind::Finished(_) | NoticeKind::Job { .. }) =>
                {
                    return None;
                }
                Message::User { id, text } => {
                    let pending = host.inbox(session).is_some_and(|i| i.items.iter().any(|x| x.id == *id));
                    if !pending {
                        return Some((id.clone(), text.as_cow().into_owned()));
                    }
                }
                Message::Assistant(_) | Message::Notice(_) => {}
            }
        }
        None
    });
    let Some((id, text)) = found else {
        return false;
    };
    let draft = draft_from_message(host, &id, &text);
    host.exit_shell();
    host.apply_draft(session, draft);
    true
}

/// When `session.step.failed` reports a free allowance, Go usage limit, Go standing, or Go-active
/// free-limit refusal (`provider.free-limit`, `provider.go-limit`, `provider.go-access`,
/// `provider.go-active`; `region.tsx:258-290`, `opencode#68522`, `#69590`, `#69823`), puts the
/// failed turn's user prompt back in the composer without
/// rewinding the session, provided the user has not started typing something else.
pub fn recall_on_limit(host: &mut dyn RewindHost, session: &str, data: &Value) -> bool {
    let Some(ty) = data["error"]["type"].as_str() else {
        return false;
    };
    let Some(assistant_id) = data["assistantMessageID"].as_str().filter(|id| !id.is_empty()) else {
        return false;
    };
    let created_ms = data["eventCreated"].as_i64().unwrap_or_else(|| host.now_ms());
    recall_step_failure(host, session, ty, assistant_id, created_ms)
}

/// Recalls the failed turn's user prompt from `session`'s history while its refusal is fresh
/// (`<= 60 s`), for a new session whose first prompt was refused before the session view
/// listened for it (`region.tsx:294-300`, `opencode#69590`).
pub fn recall_recent_limit(host: &mut dyn RewindHost, session: &str) -> bool {
    let now_ms = host.now_ms();
    let recent = host.transcript(session).and_then(|t| {
        let last = t
            .messages
            .iter()
            .rfind(|m| !matches!(m, Message::Notice(n) if matches!(n.kind, NoticeKind::Idle)))?;
        let Message::Assistant(a) = last else { return None };
        let failure = a.failure()?;
        let completed = a.completed.get()?;
        if now_ms.saturating_sub(completed) > RECENT_FAILURE_MS {
            return None;
        }
        Some((failure.kind.clone(), a.id.clone(), completed))
    });
    let Some((ty, assistant_id, completed)) = recent else {
        return false;
    };
    recall_step_failure(host, session, &ty, &assistant_id, completed)
}

/// A prompt went to `session`, a run started in it, or its stop failed: nothing is taken back.
pub fn forget(host: &mut dyn RewindHost, session: &str) {
    if host.rewind().taking.contains_key(session) {
        step(host, session, Event::Forgotten);
    }
}

fn step(host: &mut dyn RewindHost, session: &str, event: Event<SavedDraft>) {
    let effects = host.rewind_mut().taking.entry(session.to_owned()).or_default().step(event);
    for effect in effects {
        match effect {
            Effect::Commit { attempt, message } => commit(host, session, attempt, message),
            // `revert.ts` `restore`: the prompt replaces the draft.
            Effect::Restore { prompt } => {
                host.exit_shell();
                host.apply_draft(session, prompt.draft);
            }
        }
    }
}

fn commit(host: &mut dyn RewindHost, session: &str, attempt: Attempt, message: String) {
    // The fixture and the storybook act as if the server agreed at once: the prompt and what
    // followed it leave, as a `session.revert.committed` event makes them.
    if host.is_simulated() {
        if let Some(t) = host.transcript_mut(session)
            && let Some(at) = t.messages.iter().position(|m| m.id() == message)
        {
            t.messages.truncate(at);
        }
        return step(host, session, Event::Settled { attempt, ok: true });
    }
    let ticket = Ticket { kind: TicketKind::TakeBack, session: session.to_owned(), attempt: attempt.0 };
    let write = Write::TakeBack { session: session.to_owned(), message };
    if !host.send_write(Write::Tracked { ticket, write: Box::new(write) }) {
        step(host, session, Event::Settled { attempt, ok: false });
    }
}
