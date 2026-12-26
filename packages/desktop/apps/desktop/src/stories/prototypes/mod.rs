//! Prototypes: motion stories for smooth timeline streaming, status rollovers, and activity labels.
//! The scripted-event helpers below are shared with the timeline stories that replay server events.

pub mod status_activity;
pub mod readability;
pub mod tables;
pub mod timeline_real;

use serde_json::{Value, json};

use crate::App;

/// One scripted event: seconds in, its type and its data.
pub(super) type Ev = (f64, &'static str, Value);

/// `val` for step `msg`.
pub(super) fn on(msg: &str, mut val: Value) -> Value {
    val["assistantMessageID"] = msg.into();
    val
}

/// A build step starting on `model`.
pub(super) fn step_started(model: &str) -> Value {
    json!({ "agent": "build", "model": { "id": model, "providerID": "anthropic" } })
}

/// Step `msg` stops and the turn succeeds at `t`.
fn push_turn_done(v: &mut Vec<Ev>, msg: &str, t: f64) {
    v.push((t, "session.step.ended", on(msg, json!({ "finish": "stop" }))));
    v.push((t, "session.execution.succeeded", on(msg, json!({}))));
}

/// Tool call `tool` of step `msg`: input from `t0`, called `call_dt` on and done `done_dt` on.
fn push_tool(v: &mut Vec<Ev>, msg: &str, t0: f64, call_dt: f64, done_dt: f64, tool: Value) {
    v.push((t0, "session.tool.input.started", on(msg, tool.clone())));
    v.push((t0 + call_dt, "session.tool.called", on(msg, tool.clone())));
    v.push((t0 + done_dt, "session.tool.success", on(msg, tool)));
}

/// Thought `ordinal` of step `msg`: starts at `t0`, each delta lands at its time, ends at `end`.
fn think(v: &mut Vec<Ev>, msg: &str, ordinal: u32, t0: f64, deltas: &[(f64, &str)], end: f64) {
    v.push((t0, "session.reasoning.started", on(msg, json!({ "ordinal": ordinal }))));
    for &(at, delta) in deltas {
        v.push((at, "session.reasoning.delta", on(msg, json!({ "ordinal": ordinal, "delta": delta }))));
    }
    v.push((end, "session.reasoning.ended", on(msg, json!({ "ordinal": ordinal }))));
}

/// Schedules `evs` on session `id`, `at` seconds in, and wakes playback.
pub(super) fn play<'a>(s: &mut App, id: &str, at: f64, evs: impl IntoIterator<Item = (f64, &'a str, Value)>) {
    for (t, ty, mut data) in evs {
        data["sessionID"] = id.into();
        s.schedule(at + t, ty, data);
    }
    s.wake_at_playback();
}

/// A prompt and its answer, one step of `body` from `model`, all in at once.
pub(super) fn finished_turn(s: &mut App, id: &str, (user, reply): (&str, &str), prompt: &str, model: &str, body: &str) {
    s.apply_event("session.user.created", &json!({ "sessionID": id, "userMessageID": user, "text": prompt }));
    for (ty, data) in [
        ("session.execution.started", json!({})),
        ("session.step.started", step_started(model)),
        ("session.text.started", json!({ "ordinal": 0 })),
        ("session.text.delta", json!({ "ordinal": 0, "delta": body })),
        ("session.text.ended", json!({ "ordinal": 0 })),
        ("session.step.succeeded", json!({})),
        ("session.execution.succeeded", json!({})),
    ] {
        let mut data = on(reply, data);
        data["sessionID"] = id.into();
        s.apply_event(ty, &data);
    }
}
