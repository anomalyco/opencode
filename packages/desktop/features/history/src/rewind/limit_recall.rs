//! Recall of a prompt refused by a usage or Go limit (`session.step.failed`);
//! `region.tsx:258-290`, `opencode#68522`, `#69590`, `#69823`. Puts the failed turn's user
//! prompt back in the composer without rewinding the session, provided the user has not started
//! typing something else.

use opencode_kit::model::{Message, NoticeKind};
use serde_json::Value;

use super::{RewindHost, draft_from_message};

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
