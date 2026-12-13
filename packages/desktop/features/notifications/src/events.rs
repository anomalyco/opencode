//! Decide which session events post a notification and claim each one across windows.

use serde_json::Value;

use crate::{COORDINATOR, Kind, Note, NotificationsHost, actions};

/// What `ty` posts, if anything: the kind, its title, the session a click opens and the body.
fn decide(host: &dyn NotificationsHost, ty: &str, data: &Value, sid: &str, running_child: bool) -> Option<(Kind, &'static str, String, String)> {
    // A muted session, or one under a muted root, posts nothing (`notification.tsx`'s `muted`).
    if host.is_session_silenced(sid) {
        return None;
    }
    let prefs = host.notification_prefs();
    match ty {
        "session.execution.succeeded" if prefs.agent => {
            if running_child || !host.is_root_session(sid) {
                return None;
            }
            let title = host.tab_title(sid)?;
            Some((Kind::Agent, Kind::Agent.title(), sid.to_owned(), if title.is_empty() { sid.to_owned() } else { title }))
        }
        "session.execution.failed" if prefs.errors => {
            if !host.is_root_session(sid) {
                return None;
            }
            let title = host.tab_title(sid)?;
            let body = if title.is_empty() {
                opencode_i18n::t!("notification.session.error.fallbackDescription").to_owned()
            } else {
                title
            };
            Some((Kind::Error, Kind::Error.title(), sid.to_owned(), body))
        }
        "permission.asked" | "form.created" => {
            let (kind, title, asker) = request(ty, data, sid)?;
            // `notification.tsx:430-433` (`opencode#67687`): `metadata.required === true` notifies even under auto-approve.
            let required = data["metadata"]["required"].as_bool() == Some(true);
            if host.is_session_silenced(&asker) || !prefs.get(kind) || (ty == "permission.asked" && !required && host.auto_accepts_permission(&asker)) {
                return None;
            }
            // The asking session's own tab, else its root's: a subagent's request waits there.
            let target = if host.tab_title(&asker).is_some() {
                asker.clone()
            } else {
                host.root_session_id(&asker).to_owned()
            };
            host.tab_title(&target)?;
            let body = host.session_title(&asker).filter(|t| !t.is_empty()).unwrap_or(asker);
            Some((kind, title, target, body))
        }
        _ => None,
    }
}

/// A request's kind, title and asking session (Desktop's `handleRequest`): a permission, or a
/// form that is a question, an MCP server's elicitation or a web search provider's permission.
fn request(ty: &str, data: &Value, sid: &str) -> Option<(Kind, &'static str, String)> {
    let form = if data["form"].is_object() { &data["form"] } else { data };
    let session = form["sessionID"].as_str().or(data["sessionID"].as_str()).unwrap_or(sid).to_owned();
    if ty == "permission.asked" {
        return Some((Kind::Permission, Kind::Permission.title(), session));
    }
    match form["metadata"]["kind"].as_str()? {
        "question" => Some((Kind::Question, Kind::Question.title(), session)),
        "mcp-elicitation" => Some((Kind::Question, opencode_i18n::t!("notification.elicitation.title"), session)),
        "websearch.provider" => Some((Kind::Permission, Kind::Permission.title(), session)),
        _ => None,
    }
}

/// Posts the notification event `(ty, data)` for session `sid` calls for, if any: each window with
/// the session's tab decides, and the first to decide posts it, once for the event.
///
/// `claim` receives whether this window decided to post and returns `true` when this window won
/// the per-event claim across windows (e.g. `StreamEvent::take(&e.notice, want)`).
pub fn notify_event(host: &mut dyn NotificationsHost, ty: &str, data: &Value, sid: &str, running_child: bool, claim: &mut dyn FnMut(bool) -> bool) -> bool {
    crate::ensure_sink(host);
    if !host.notifier().shows() {
        return false;
    }
    let decided = decide(host, ty, data, sid, running_child);
    if !claim(decided.is_some()) {
        return false;
    }
    let Some((kind, title, session, body)) = decided else {
        return false;
    };
    if matches!(ty, "permission.asked" | "form.created") {
        let id = if data["form"].is_object() { &data["form"]["id"] } else { &data["id"] };
        let id = id.as_str().unwrap_or("");
        let server = host.active_server_key().as_str().to_owned();
        if id.is_empty() || !COORDINATOR.with_borrow_mut(|c| c.claim(&server, id)) {
            return false;
        }
    }
    // A request's toast says what it asks and carries its answers; a run's is per session.
    let (id, body, ask) = match actions::ask(ty, data) {
        Some(ask) => (format!("req-{}", ask.request()), actions::body(&body, &ask), Some(ask)),
        None => (format!("run-{session}"), body, None),
    };
    // The click opens the session on its own server (`openNotificationSession`).
    let server = host.active_server_key().as_str().to_owned();
    let window = host.window_id().to_owned();
    let focused = host.is_window_focused();
    let note = Note { id, kind, title, body, session, ask, window };
    host.notifier_mut().post(note, &server, focused);
    true
}
