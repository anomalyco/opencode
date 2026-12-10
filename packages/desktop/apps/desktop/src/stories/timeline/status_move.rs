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

enum Words<'a> {
    Thought(&'a str),
    Reply(&'a str),
}

/// Stream one word per delta; only reply endings repeat the full text.
fn stream(emit: &mut dyn FnMut(f64, &str, Value), m: &str, ordinal: usize, words: Words<'_>, at: f64) -> f64 {
    let (text, started, delta, ended, gap) = match words {
        Words::Thought(text) => (text, "session.reasoning.started", "session.reasoning.delta", "session.reasoning.ended", 0.05),
        Words::Reply(text) => (text, "session.text.started", "session.text.delta", "session.text.ended", 0.04),
    };
    let mut part = json!({ "assistantMessageID": m, "ordinal": ordinal });
    emit(at, started, part.clone());
    let mut t = at + 0.04;
    for word in text.split_inclusive(' ') {
        emit(t, delta, json!({ "assistantMessageID": m, "ordinal": ordinal, "delta": word }));
        t += gap;
    }
    if let Words::Reply(text) = words {
        part["text"] = text.into();
    }
    emit(t, ended, part);
    t
}

fn events(emit: &mut dyn FnMut(f64, &str, Value)) {
    let model = json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } });
    emit(0.0, "session.execution.started", json!({ "assistantMessageID": M[0] }));
    let mut step = model;
    step["assistantMessageID"] = M[0].into();
    emit(0.05, "session.step.started", step.clone());
    // Thinking, with the thought's heading beside it, while a steer waits.
    let t = stream(emit, M[0], 0, Words::Thought("**Tracing the reconnect backoff**\n\nThe loop sleeps on a timer that resets on every message, which "), 0.2);
    let item = json!({ "type": "user", "delivery": "steer", "payload": { "text": "Use the fake clock from the test utils" } });
    emit(0.8, "session.inbox.enqueued", json!({ "inboxID": STEER, "item": item }));
    // The step ends on the thought; the steer lands and opens a new turn below.
    emit(t + 0.6, "session.step.ended", json!({ "assistantMessageID": M[0], "finish": "tool-calls" }));
    emit(t + 0.7, "session.inbox.delivered", json!({ "inboxID": STEER }));
    emit(t + 0.71, "session.prompted", json!({ "messageID": STEER, "text": "Use the fake clock from the test utils" }));
    step["assistantMessageID"] = M[1].into();
    emit(t + 0.8, "session.step.started", step);
    // Thinking and Working take turns in place.
    let t = stream(emit, M[1], 0, Words::Thought("**Finding the fake clock** in the test utils "), t + 2.2);
    let t = stream(emit, M[1], 1, Words::Reply("Found it in the shared test utils. "), t + 1.2);
    let t = stream(emit, M[1], 2, Words::Thought("**Wiring it through** "), t + 1.2);
    let t = stream(emit, M[1], 3, Words::Reply("Switching the backoff to the fake clock now."), t + 1.2);
    emit(t + 1.0, "session.step.ended", json!({ "assistantMessageID": M[1], "finish": "stop" }));
    emit(t + 1.0, "session.execution.succeeded", json!({}));
}

fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
    // Smooth timeline animates a delivered steer, which is when the line flies.
    s.settings.smooth_timeline = Some(true);
    let id = sid(s);
    s.running.insert(id.clone());
    let at = *s.clock + 0.3;
    events(&mut |t, ty, mut data| {
        data["sessionID"] = id.as_str().into();
        s.schedule(at + t, ty, data);
    });
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Status line move", KEYS),
]);
