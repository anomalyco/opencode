//! Decide which session events post a notification and claim each one across windows.

use serde_json::Value;

use crate::{Ask, COORDINATOR, Kind, Note, NotificationsHost, actions, preview};

struct Decided {
    kind: Kind,
    title: &'static str,
    session: String,
    route_session: Option<String>,
    body: String,
}

fn apply_request_privacy(session_body: String, ask: Ask, previews: bool) -> (String, Ask) {
    if previews {
        let body = actions::body(&session_body, &ask);
        return (body, ask);
    }
    // Without previews, hide request details and downgrade both permissions and questions to
    // click-to-open banners so OS toasts never offer blind approval or leak choice labels.
    let ask = match ask {
        Ask::Permission { request, .. } | Ask::Question { request, .. } | Ask::Form { request } => {
            Ask::Form { request }
        }
    };
    (session_body, ask)
}

/// What `ty` posts, if anything: the kind, its title, the session a click opens and the body.
fn decide(host: &dyn NotificationsHost, ty: &str, data: &Value, sid: &str, running_child: bool) -> Option<Decided> {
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
            let detail = prefs
                .previews
                .then(|| host.session_reply_text(sid))
                .flatten()
                .and_then(|raw| preview::summarize_markdown(&raw));
            let body = preview::join_title_detail(&title, detail.as_deref(), || sid.to_owned());
            Some(Decided { kind: Kind::Agent, title: Kind::Agent.title(), session: sid.to_owned(), route_session: None, body })
        }
        "session.execution.failed" if prefs.errors => {
            if !host.is_root_session(sid) {
                return None;
            }
            let title = host.tab_title(sid)?;
            let detail = if prefs.previews {
                data["error"]["message"]
                    .as_str()
                    .or_else(|| data["error"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .and_then(preview::summarize_plain)
                    .or_else(|| {
                        host.session_error_text(sid)
                            .and_then(|raw| preview::summarize_plain(&raw))
                    })
            } else {
                None
            };
            let body = preview::join_title_detail(&title, detail.as_deref(), || {
                opencode_i18n::t!("notification.session.error.fallbackDescription").to_owned()
            });
            Some(Decided { kind: Kind::Error, title: Kind::Error.title(), session: sid.to_owned(), route_session: None, body })
        }
        "permission.asked" | "form.created" => {
            let req_id = if data["form"].is_object() { &data["form"]["id"] } else { &data["id"] };
            let req_id = req_id.as_str().unwrap_or("");
            if req_id.is_empty() || !host.has_pending_request(req_id) {
                return None;
            }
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
            let body = host.session_title(&asker).filter(|t| !t.is_empty()).unwrap_or_else(|| asker.clone());
            let route_session = (asker != target).then_some(asker);
            Some(Decided { kind, title, session: target, route_session, body })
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
    let (kind, title) = form_kind_notice(form["metadata"]["kind"].as_str()?)?;
    Some((kind, title, session))
}

fn form_kind_notice(kind: &str) -> Option<(Kind, &'static str)> {
    match kind {
        "question" => Some((Kind::Question, Kind::Question.title())),
        "mcp-elicitation" => Some((Kind::Question, opencode_i18n::t!("notification.elicitation.title"))),
        "websearch.provider" => Some((Kind::Permission, Kind::Permission.title())),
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
    let decided = decided.filter(|note| !host.is_session_focused(&note.session));
    if !claim(decided.is_some()) {
        return false;
    }
    let Some(Decided { kind, title, session, route_session, body }) = decided else {
        return false;
    };
    // The click opens the session on its own server (`openNotificationSession`).
    let server = host.active_server_key().as_str().to_owned();
    if matches!(ty, "permission.asked" | "form.created") {
        let id = if data["form"].is_object() { &data["form"]["id"] } else { &data["id"] };
        let id = id.as_str().unwrap_or("");
        if id.is_empty() || !COORDINATOR.with_borrow_mut(|c| c.claim(&server, id)) {
            return false;
        }
    }
    // A request's toast says what it asks and carries its answers; a run's is per session.
    let previews = host.notification_prefs().previews;
    let (id, body, ask) = match actions::ask(ty, data) {
        Some(ask) => {
            let id = crate::note_os_id("req", &server, ask.request());
            let (body, ask) = apply_request_privacy(body, ask, previews);
            (id, body, Some(ask))
        }
        None => (crate::note_os_id("run", &server, &session), body, None),
    };
    let window = host.window_id().to_owned();
    let note = Note { id, kind, title, body, session, route_session, ask, window };
    host.notifier_mut().post(note, &server);
    true
}

/// Posts at most one reconciled notification for a session that finished or failed during a gap
/// resync, honoring preferences, silence, root-session checks, and session focus.
pub fn notify_resync_session(host: &mut dyn NotificationsHost, sid: &str, failed: bool) -> bool {
    crate::ensure_sink(host);
    if !host.notifier().shows() || host.is_session_focused(sid) {
        return false;
    }
    if host.is_session_silenced(sid) || !host.is_root_session(sid) {
        return false;
    }
    let prefs = host.notification_prefs();
    // Gap resync runs before background transcript reload lands, so stay title-only to avoid
    // surfacing a stale pre-gap or prior-turn reply/error from the cached transcript.
    let (kind, title, body) = if failed {
        if !prefs.errors {
            return false;
        }
        let Some(tab_title) = host.tab_title(sid) else { return false };
        let body = if tab_title.is_empty() {
            opencode_i18n::t!("notification.session.error.fallbackDescription").to_owned()
        } else {
            tab_title
        };
        (Kind::Error, Kind::Error.title(), body)
    } else {
        if !prefs.agent {
            return false;
        }
        let Some(tab_title) = host.tab_title(sid) else { return false };
        let body = if tab_title.is_empty() { sid.to_owned() } else { tab_title };
        (Kind::Agent, Kind::Agent.title(), body)
    };
    let server = host.active_server_key().as_str().to_owned();
    let window = host.window_id().to_owned();
    let note = Note {
        id: crate::note_os_id("run", &server, sid),
        kind,
        title,
        body,
        session: sid.to_owned(),
        route_session: None,
        ask: None,
        window,
    };
    host.notifier_mut().post(note, &server);
    true
}

/// Posts at most one reconciled notification for a still-pending permission or form request that
/// arrived during a gap resync, claiming it in [`COORDINATOR`] so duplicate toasts never fire.
pub fn notify_resync_request(host: &mut dyn NotificationsHost, pending: &opencode_kit::model::Pending) -> bool {
    crate::ensure_sink(host);
    if !host.notifier().shows() {
        return false;
    }
    let req_id = pending.id();
    if req_id.is_empty() || !host.has_pending_request(req_id) {
        return false;
    }
    let prefs = host.notification_prefs();
    let (kind, title, asker) = match pending {
        opencode_kit::model::Pending::Permission { session, required, .. } => {
            if host.is_session_silenced(session)
                || !prefs.get(Kind::Permission)
                || (!*required && host.auto_accepts_permission(session))
            {
                return false;
            }
            (Kind::Permission, Kind::Permission.title(), session.as_str())
        }
        opencode_kit::model::Pending::Form { session, kind, .. } => {
            let Some((kind, title)) = kind.as_deref().and_then(form_kind_notice) else {
                return false;
            };
            if host.is_session_silenced(session) || !prefs.get(kind) {
                return false;
            }
            (kind, title, session.as_str())
        }
    };
    let target = if host.tab_title(asker).is_some() {
        asker.to_owned()
    } else {
        host.root_session_id(asker).to_owned()
    };
    if host.tab_title(&target).is_none() || host.is_session_focused(&target) {
        return false;
    }
    let server = host.active_server_key().as_str().to_owned();
    if !COORDINATOR.with_borrow_mut(|c| c.claim(&server, req_id)) {
        return false;
    }
    let session_body = host.session_title(asker).filter(|t| !t.is_empty()).unwrap_or_else(|| asker.to_owned());
    let (body, ask) = apply_request_privacy(session_body, actions::ask_from_pending(pending), prefs.previews);
    let route_session = (asker != target.as_str()).then(|| asker.to_owned());
    let window = host.window_id().to_owned();
    let note = Note {
        id: crate::note_os_id("req", &server, req_id),
        kind,
        title,
        body,
        session: target,
        route_session,
        ask: Some(ask),
        window,
    };
    host.notifier_mut().post(note, &server);
    true
}
