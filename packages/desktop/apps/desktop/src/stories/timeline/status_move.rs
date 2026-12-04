//! The storybook's Status line move story (Timeline › Status line move): the status line under
//! a run changing place and words. Thinking with a thought's heading beside it, a steer that
//! lands and opens a new turn below (the line flies down and reads Working there), then
//! Thinking and Working taking turns in place. The line's text should keep its size all the
//! way down and sit still vertically as its words change. Recorded headless with
//! `--playground 'Timeline/Status line move' --video out.mp4`.

use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::stories::{Story, Trigger, replay, sid};

const KEYS: &[Trigger] = &[replay(open)];

const M: [&str; 2] = ["msg_zzzzmove_a", "msg_zzzzmove_b"];
const STEER: &str = "msg_zzzzmove_u1";

fn on(m: &str, more: Value) -> Value {
    let mut d = json!({ "assistantMessageID": m });
    if let (Some(dst), Some(src)) = (d.as_object_mut(), more.as_object()) {
        dst.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    d
}

/// A thought in step `m` from `at`, its words one every 50 ms; returns when it ends.
fn think(v: &mut Vec<(f64, &'static str, Value)>, m: &str, ordinal: usize, text: &str, at: f64) -> f64 {
    v.push((at, "session.reasoning.started", on(m, json!({ "ordinal": ordinal }))));
    let mut t = at + 0.04;
    for w in text.split_inclusive(' ') {
        v.push((t, "session.reasoning.delta", on(m, json!({ "ordinal": ordinal, "delta": w }))));
        t += 0.05;
    }
    v.push((t, "session.reasoning.ended", on(m, json!({ "ordinal": ordinal }))));
    t
}

/// Words in step `m`'s text part `ordinal` from `at`, one every 40 ms; returns when they end.
fn say(v: &mut Vec<(f64, &'static str, Value)>, m: &str, ordinal: usize, text: &'static str, at: f64) -> f64 {
    v.push((at, "session.text.started", on(m, json!({ "ordinal": ordinal }))));
    let mut t = at + 0.04;
    for w in text.split_inclusive(' ') {
        v.push((t, "session.text.delta", on(m, json!({ "ordinal": ordinal, "delta": w }))));
        t += 0.04;
    }
    v.push((t, "session.text.ended", on(m, json!({ "ordinal": ordinal, "text": text }))));
    t
}

fn events() -> Vec<(f64, &'static str, Value)> {
    let model = json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } });
    let mut v = vec![(0.0, "session.execution.started", on(M[0], json!({}))), (0.05, "session.step.started", on(M[0], model.clone()))];
    // Thinking, with the thought's heading beside it, while a steer waits.
    let t = think(&mut v, M[0], 0, "**Tracing the reconnect backoff**\n\nThe loop sleeps on a timer that resets on every message, which ", 0.2);
    let item = json!({ "type": "user", "delivery": "steer", "payload": { "text": "Use the fake clock from the test utils" } });
    v.push((0.8, "session.inbox.enqueued", json!({ "inboxID": STEER, "item": item })));
    // The step ends on the thought; the steer lands and opens a new turn below.
    v.push((t + 0.6, "session.step.ended", on(M[0], json!({ "finish": "tool-calls" }))));
    v.push((t + 0.7, "session.inbox.delivered", json!({ "inboxID": STEER })));
    v.push((t + 0.71, "session.prompted", json!({ "messageID": STEER, "text": "Use the fake clock from the test utils" })));
    v.push((t + 0.8, "session.step.started", on(M[1], model)));
    // Thinking and Working take turns in place.
    let t = think(&mut v, M[1], 0, "**Finding the fake clock** in the test utils ", t + 2.2);
    let t = say(&mut v, M[1], 1, "Found it in the shared test utils. ", t + 1.2);
    let t = think(&mut v, M[1], 2, "**Wiring it through** ", t + 1.2);
    let t = say(&mut v, M[1], 3, "Switching the backoff to the fake clock now.", t + 1.2);
    v.push((t + 1.0, "session.step.ended", on(M[1], json!({ "finish": "stop" }))));
    v.push((t + 1.0, "session.execution.succeeded", json!({})));
    v
}

fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
    // Smooth timeline animates a delivered steer, which is when the line flies.
    s.settings.smooth_timeline = Some(true);
    let id = sid(s);
    s.running.insert(id.clone());
    let at = *s.clock + 0.3;
    for (t, ty, mut d) in events() {
        d["sessionID"] = id.clone().into();
        s.schedule(at + t, ty, d);
    }
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Status line move", KEYS),
]);
