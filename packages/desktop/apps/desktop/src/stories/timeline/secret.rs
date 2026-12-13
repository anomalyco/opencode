//! Offline `request_secret` cards and the subagent fallback dock. The story's replies stay local.

use rune::Play;
use serde_json::json;

use crate::App;
use crate::stories::{Story, Trigger, emit, fixture_ids, replay, sid};

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    Story::session("Timeline/Secret request", KEYS).variants(&[
        ("Dotenv", 0), ("Command", 1), ("Subagent", 2), ("Saved", 3), ("Declined", 4), ("Sensitive field", 5),
    ]),
]);

const KEYS: &[Trigger] = &[replay(open)];
const STEP: &str = "msg_story_secret";
const CALL: &str = "call_story_secret";
const FORM: &str = "frm_story_secret";
const NAME: &str = "DEMO_TOKEN";
const REASON: &str = "Connect the demo project";

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    tx.after(0.3, |s, tx| {
        let variant = *s.fixture_run.variant;
        let session = if variant == 2 { fixture_ids::CHILD.to_owned() } else { sid(s) };
        let (input, destination) = if matches!(variant, 1 | 2) {
            (json!({"type":"command", "command":"demo-store put DEMO_TOKEN"}), "demo-store put DEMO_TOKEN")
        } else {
            (json!({"type":"dotenv", "file":".env.demo"}), ".env.demo")
        };
        if !matches!(variant, 2 | 5) {
            emit(s, "session.step.started", json!({"assistantMessageID": STEP}), tx);
            emit(s, "session.tool.called", json!({
                "assistantMessageID": STEP, "id": CALL, "name": "request_secret",
                "input": {"name": NAME, "reason": REASON, "destination": input},
            }), tx);
        }
        if variant == 3 {
            emit(s, "session.tool.success", json!({
                "assistantMessageID": STEP, "id": CALL, "metadata": {"name": NAME, "destination": destination},
            }), tx);
        } else if variant == 4 {
            emit(s, "session.tool.failed", json!({
                "assistantMessageID": STEP, "id": CALL, "metadata": {"name": NAME, "cancelled": true},
                "error": {"type": "unknown", "message": "The user dismissed the request; nothing was saved."},
            }), tx);
        } else {
            let metadata = if variant == 5 { json!({}) } else { json!({
                "kind": "env-secret", "tool": {"id": CALL, "messageID": STEP}, "name": NAME,
                "reason": REASON, "destination": {"type": input["type"], "label": destination},
            }) };
            emit(s, "form.created", json!({
                "id": FORM, "sessionID": session, "title": "Provide DEMO_TOKEN", "metadata": metadata,
                "fields": [{"key": "value", "type": "string", "title": NAME, "description": REASON,
                    "experimental": {"sensitive": true}, "required": true}],
            }), tx);
            return;
        }
        emit(s, "session.step.ended", json!({"assistantMessageID": STEP}), tx);
    });
}
