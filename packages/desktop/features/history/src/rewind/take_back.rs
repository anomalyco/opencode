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
use opencode_runtime::machines::take_back::{Effect, Event, Owner, State};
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

// Close the edit race in packages/app/src/session/revert.ts:takeBack. A parked
// composer or an in-progress IME/shell edit no longer belongs to this Stop.
fn clear_revision(host: &dyn RewindHost, session: &str) -> Option<u64> {
    if host.rewind().busy_on(host.rewind_server(), session)
        || host.inbox(session).is_some_and(|i| !i.items.is_empty() || i.compaction.is_some() || i.waiting_notices().next().is_some())
    {
        return None;
    }
    host.clear_draft_revision(session)
}

pub fn stopped(host: &mut dyn RewindHost, session: &str, attempt: Attempt) {
    forget(host, session);
    let Some(revision) = clear_revision(host, session) else { return };
    let Some(t) = host.transcript(session) else { return };
    let Some((id, _)) = unanswered(&t.messages) else { return };
    let previous = t.messages.iter().rev().skip_while(|m| m.id() != id).nth(1).map(|m| m.id().to_owned());
    let owner = Owner {
        server: host.rewind_server().to_owned(), session: session.to_owned(),
        message: id.to_owned(), previous, revision, attempt,
    };
    host.rewind_mut().taking.push(TakeBack { owner, state: State::Armed });
    if host.is_simulated() {
        acknowledged(host, session, attempt, true);
    }
}

fn find(host: &dyn RewindHost, session: &str, attempt: Option<Attempt>) -> Option<usize> {
    host.rewind().taking.iter().rposition(|tb| {
        tb.owner.session == session && tb.owner.server == host.rewind_server()
            && match attempt {
                Some(a) => tb.owner.attempt == a,
                None => !matches!(tb.state, State::HistoryOnly(_)),
            }
    })
}

pub fn acknowledged(host: &mut dyn RewindHost, session: &str, attempt: Attempt, interrupted: bool) {
    if let Some(i) = find(host, session, Some(attempt)) {
        step(host, i, Event::Acknowledged { interrupted });
    }
}

pub fn run_ended(host: &mut dyn RewindHost, session: &str) {
    if let Some(i) = find(host, session, None) {
        step(host, i, Event::RunEnded);
    }
}

pub fn settled(host: &mut dyn RewindHost, session: &str, attempt: u32, ok: bool) {
    let Some(i) = find(host, session, Some(Attempt(attempt))) else { return };
    let owner = &host.rewind().taking[i].owner;
    // Either transport can win: the prompt is still present, or the commit event
    // already cut the transcript exactly at the captured boundary.
    let owned = ok && clear_revision(host, session) == Some(owner.revision)
        && host.transcript(session).is_some_and(|t| {
            unanswered(&t.messages).is_some_and(|(id, _)| id == owner.message)
                || t.messages.last().map(Message::id) == owner.previous.as_deref()
        });
    step(host, i, Event::Settled { ok, owned });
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
    if !host.owns_draft(session) {
        return false;
    }
    let server = host.rewind_server();
    let key = format!("{server}\0{session}:{assistant_id}:{created_ms}");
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
                    if matches!(n.kind, NoticeKind::Idle(_) | NoticeKind::Restart | NoticeKind::Finished(_) | NoticeKind::Job { .. }) =>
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
            .rfind(|m| !matches!(m, Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_))))?;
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
    if let Some(i) = find(host, session, None) {
        step(host, i, Event::Forgotten);
    }
}

fn step(host: &mut dyn RewindHost, i: usize, event: Event<SavedDraft>) {
    let machine = &mut host.rewind_mut().taking[i];
    let session = machine.owner.session.clone();
    let effects = machine.step(event);
    if matches!(machine.state, State::Idle) {
        host.rewind_mut().taking.swap_remove(i);
    }
    for effect in effects {
        match effect {
            Effect::Check => {
                let owner = &host.rewind().taking[i].owner;
                let draft = host.transcript(&owner.session)
                    .and_then(|t| unanswered(&t.messages))
                    .filter(|(id, _)| *id == owner.message && clear_revision(host, &owner.session) == Some(owner.revision))
                    .map(|(id, text)| draft_from_message(host, id, &text));
                step(host, i, draft.map_or(Event::Forgotten, Event::Validated));
            }
            Effect::Commit => {
                let owner = &host.rewind().taking[i].owner;
                let (attempt, message) = (owner.attempt, owner.message.clone());
                commit(host, &session, attempt, message);
            }
            Effect::Restore(draft) => host.apply_draft(&session, draft),
            Effect::Remember(draft) => host.remember_prompt(&session, draft),
        }
    }
}

fn commit(host: &mut dyn RewindHost, session: &str, attempt: Attempt, message: String) {
    // The fixture and the storybook act as if the server agreed at once: the prompt and what
    // followed it leave, as a `session.revert.committed` event makes them.
    if host.is_simulated() {
        if let Some(at) = host
            .transcript(session)
            .and_then(|t| t.messages.iter().position(|m| m.id() == message))
        {
            host.truncate_transcript(session, at);
        }
        return settled(host, session, attempt.0, true);
    }
    let ticket = Ticket { kind: TicketKind::TakeBack, session: session.to_owned(), attempt: attempt.0 };
    let write = Write::TakeBack { session: session.to_owned(), message };
    if !host.send_write(Write::Tracked { ticket, write: Box::new(write) }) {
        settled(host, session, attempt.0, false);
    }
}
