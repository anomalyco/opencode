//! Headless preview scenes and shared fixture error builders for the OpenCode Go usage-limit &
//! subscription-standing tray.

use serde_json::{Value, json};

use crate::{App, Route};

use super::GO_LIMIT;

const GO_ACCESS_MSG: &str = "An active OpenCode Go subscription is required.";
const GO_CONSOLE_URL: &str = "https://opencode.ai/console/wrk_go";

fn go_action(kind: &str, path: &str) -> Value {
    json!({ "kind": kind, "url": format!("{GO_CONSOLE_URL}{path}") })
}

/// Fixture `provider.go-access` (`403`) step error payload with structured Go notice metadata.
pub(crate) fn go_access_error(
    reason: &str,
    product: Option<&str>,
    resumes_at: Option<&str>,
    action: (&str, &str),
) -> Value {
    let mut meta = json!({ "workspace": "wrk_go", "reason": reason, "action": go_action(action.0, action.1) });
    if let Some(p) = product {
        meta["product"] = json!(p);
    }
    if let Some(at) = resumes_at {
        meta["resumesAt"] = json!(at);
    }
    let body = json!({ "error": { "type": "permission_error", "message": GO_ACCESS_MSG }, "metadata": meta }).to_string();
    json!({ "type": "provider.go-access", "message": GO_ACCESS_MSG, "status": 403, "response": { "body": body } })
}

/// Fixture `provider.go-limit` (`429`) step error payload with structured Go notice metadata.
pub(crate) fn go_limit_error(
    limit_name: &str,
    message: &str,
    action: Option<(&str, &str)>,
    secondary: Option<(&str, &str)>,
) -> Value {
    let mut meta = json!({ "workspace": "wrk_go", "limitName": limit_name, "product": "go" });
    if let Some((kind, path)) = action {
        meta["action"] = go_action(kind, path);
    }
    if let Some((kind, path)) = secondary {
        meta["secondary"] = go_action(kind, path);
    }
    let body = json!({
        "type": "error",
        "error": { "type": "GoUsageLimitError", "message": "OpenCode Go usage limit reached" },
        "metadata": meta,
    })
    .to_string();
    json!({ "type": "provider.go-limit", "message": message, "status": 429, "retryAfterMs": 3_600_000, "response": { "body": body } })
}

fn seed_scene(s: &mut App, error: Value) {
    s.kernel.slots.get_mut(&GO_LIMIT).handled.clear();
    crate::scenes::open_settled(s);
    let Route::Session { id, .. } = (*s.route).clone() else { return };
    let now = *s.now_ms;
    s.apply_event("session.prompted", &json!({ "sessionID": id, "messageID": "msg_go_scene_user", "text": "Refactor the parser", "eventCreated": now }));
    s.apply_event("session.step.started", &json!({ "sessionID": id, "assistantMessageID": "msg_go_scene", "eventCreated": now + 1 }));
    s.apply_event("session.step.failed", &json!({ "sessionID": id, "assistantMessageID": "msg_go_scene", "eventCreated": now + 2, "error": error }));
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("go-limit", |s| {
        let body = json!({ "metadata": { "workspace": "wrk_go", "limitName": "5 hour" } }).to_string();
        seed_scene(s, json!({ "type": "provider.go-limit", "message": "OpenCode Go 5 hour usage limit reached.", "status": 429, "retryAfterMs": 3_600_000, "response": { "body": body } }));
    }),
    ("go-notices-ended", |s| seed_scene(s, go_access_error("ended", None, None, ("renew", "/go?comeback=1")))),
    ("go-notices-limit", |s| seed_scene(s, go_limit_error("5 hour", "OpenCode Go 5 hour usage limit reached.", Some(("extra_usage", "/go?use_balance=1")), Some(("upgrade", "/go?upgrade=1"))))),
    ("go-notices-lapsed", |s| seed_scene(s, go_access_error("lapsed", None, None, ("pay", "/go?pay=next-month")))),
    ("go-notices-member", |s| seed_scene(s, go_limit_error("monthly", "OpenCode Go monthly usage limit reached.", None, None))),
    ("go-notices-balance", |s| {
        let body = json!({
            "type": "error",
            "error": { "type": "CreditsError", "message": "Your OpenCode Go limit is used up." },
            "metadata": { "workspace": "wrk_go", "source": "go_balance", "action": go_action("add_balance", "/billing?credits=1") },
        })
        .to_string();
        seed_scene(s, json!({ "type": "provider.quota", "message": "Your OpenCode Go limit is used up.", "status": 402, "response": { "body": body } }));
    }),
    ("go-notices-active", |s| {
        let body = json!({
            "type": "error",
            "error": {
                "type": "FreeLimitGoActiveError",
                "message": "Free usage limit reached. This workspace has OpenCode Go: switch to an OpenCode Go model to keep going.",
            },
            "metadata": { "workspace": "wrk_go", "reason": "go_active" },
        })
        .to_string();
        seed_scene(s, json!({
            "type": "provider.go-active",
            "message": "Free usage limit reached. Switch to an OpenCode Go model to keep going.",
            "status": 429,
            "response": { "body": body },
        }));
    }),
]);
