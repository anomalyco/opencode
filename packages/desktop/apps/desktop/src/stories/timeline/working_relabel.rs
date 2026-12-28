//! The storybook's Working relabel story (Timeline › Working relabel): a run whose status line
//! changes words over and over, Working to "Waiting for shell" and back as shell calls come and
//! go, so the sweep of light can be watched crossing every change. It should run on without a
//! gap or a sideways jump. Recorded headless with
//! `--playground 'Timeline/Working relabel' --video out.mp4` (add `--reduced-motion` for the
//! still label).

use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::stories::{Story, Trigger, replay, sid};

const KEYS: &[Trigger] = &[replay(open)];

const STEP: &str = "msg_zzzzrelabel_a";

/// Shell calls as (start, how long), in seconds from the run's start: some short, some long,
/// with Working between them for longer than the line's settle (`working::Steady`).
const CALLS: &[(f64, f64)] = &[(1.2, 1.1), (3.1, 0.7), (4.6, 1.6), (7.0, 0.5), (8.3, 1.3)];

/// How long the run lasts.
const RUN: f64 = 11.0;

fn on(more: Value) -> Value {
    let mut d = json!({ "assistantMessageID": STEP });
    if let (Some(dst), Some(src)) = (d.as_object_mut(), more.as_object()) {
        dst.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    d
}

fn events() -> Vec<(f64, &'static str, Value)> {
    let mut v = vec![
        (0.0, "session.execution.started", on(json!({}))),
        (0.05, "session.step.started", on(json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))),
    ];
    for (i, &(at, dur)) in CALLS.iter().enumerate() {
        let tool = json!({ "id": format!("call_zzzzrelabel_{i}"), "name": "shell", "input": { "command": "cargo test -p session-view" } });
        v.push((at, "session.tool.input.started", on(tool.clone())));
        v.push((at + 0.02, "session.tool.called", on(tool.clone())));
        v.push((at + dur, "session.tool.success", on(tool)));
    }
    v.push((RUN, "session.step.ended", on(json!({ "finish": "stop" }))));
    v.push((RUN, "session.execution.succeeded", json!({})));
    v
}

fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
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
    Story::session("Timeline/Working relabel", KEYS),
]);
