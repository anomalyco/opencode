//! The storybook's Stop story (Timeline › Stop): a run streams its answer under Working. S
//! stops it as the composer's Stop does: on the press Stop's square shrinks into Send's arrow
//! and Interrupted rises into Working's place, the words already on their way still land, and
//! a moment later the server ends the step as interrupted. Its "Retry, steer waiting" variant
//! is a step the server is retrying beside Working, after a notice, with a steer sent under it:
//! Stop interrupts it, Interrupted takes Working's place, and the steer the server runs next
//! lands as a prompt with Working under it.

use rune::Play;
use serde_json::json;

use crate::App;
use crate::stories::{Trigger, emit, replay, sid};

pub const KEYS: &[Trigger] = &[replay(open), Trigger { key: 's', label: "Stop (Esc)", run: |s, _| s.stop() }];

const VARIANTS: &[(&str, usize)] = &[("Streaming", 0), ("Retry, steer waiting", 1)];

/// The reported state: a finished parent with six detached helpers still working.
pub fn background(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    s.running.clear();
    let parent = sid(s);
    let from = s.session(&parent).cloned().unwrap_or_default();
    s.sessions.retain(|i| !i.id.starts_with("ses_stop_background_"));
    for k in 0..6 {
        let id = format!("ses_stop_background_{k}");
        s.sessions.push(opencode_kit::model::SessionInfo {
            id: id.as_str().into(), parent: opencode_kit::model::intern_parent(&parent), title: format!("Background helper {}", k + 1).into_boxed_str(),
            agent: opencode_kit::model::intern_agent_opt("general"), ..from.clone()
        });
        s.running.insert(id);
    }
}

const BG_VARIANTS: &[(&str, usize)] = &[("Six helpers", 0), ("Transitions", 1)];

fn add_helper(s: &mut App, parent: &str, k: usize) {
    let from = s.session(parent).cloned().unwrap_or_default();
    let id = format!("ses_stop_background_{k}");
    if !s.sessions.iter().any(|i| i.id == id) {
        s.sessions.push(opencode_kit::model::SessionInfo {
            id: id.as_str().into(),
            parent: opencode_kit::model::intern_parent(parent),
            title: format!("Background helper {}", k + 1).into_boxed_str(),
            agent: opencode_kit::model::intern_agent_opt("general"),
            ..from
        });
    }
    s.running.insert(id);
}

fn bg_open(s: &mut App, tx: &mut Play<App>) {
    if *s.fixture_run.variant == 0 {
        background(s);
        return;
    }
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    s.running.clear();
    s.sessions.retain(|i| !i.id.starts_with("ses_stop_background_"));
    let parent = sid(s);
    add_helper(s, &parent, 0);
    let p1 = parent.clone();
    tx.after(0.8, move |s, tx| { tx.animated(); add_helper(s, &p1, 1); });
    let p2 = parent.clone();
    tx.after(1.6, move |s, tx| {
        tx.animated();
        let data = json!({ "info": { "id": "sh_story_1", "status": "running", "command": "cargo test", "metadata": { "sessionID": p2 }, "time": { "started": 1000 } } });
        crate::subagents::shells::event(s, "shell.created", &data);
    });
    tx.after(2.4, |s, tx| { tx.animated(); s.running.remove("ses_stop_background_1"); });
    tx.after(3.2, |s, tx| { tx.animated(); s.running.remove("ses_stop_background_0"); });
}

const BACKGROUND: &[Trigger] = &[replay(bg_open)];

const REPLY: &str = "msg_zzzzstorystop";
const RETRY_PROMPT: &str = "msg_zzzzstorystop_u1";
const RETRY_STEP: &str = "msg_zzzzstorystop_r1";
const RETRY_STEER: &str = "Has the provider been slow all morning, or only since the deploy?";
const HOT: &str = "gemini-3-pro is currently experiencing high demand, spikes in demand are usually temporary, please try again in a few minutes or pick another model.";

/// A step the server retries beside Working, after a notice, and a steer sent under it.
fn retrying(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    let id = sid(s);
    s.running.insert(id);
    s.composer.focused = true;
    emit(s, "session.prompted", json!({ "messageID": RETRY_PROMPT, "text": "Read the meeting transcript and suggest what to borrow from it." }), tx);
    let model = |id: &str| json!({ "id": id, "providerID": "google", "variant": "" });
    emit(s, "session.model.selected", json!({ "eventID": "evt_storystopnotice", "model": model("gemini-3-pro"), "previous": model("gemini-3-flash") }), tx);
    emit(s, "session.execution.started", json!({ "assistantMessageID": RETRY_STEP }), tx);
    emit(s, "session.step.started", json!({ "assistantMessageID": RETRY_STEP, "agent": "build", "model": { "id": "gemini-3-pro", "providerID": "google" } }), tx);
    let at = *s.now_ms + 60_000;
    emit(s, "session.retry.scheduled", json!({ "assistantMessageID": RETRY_STEP, "attempt": 2, "at": at, "error": { "type": "provider", "message": HOT } }), tx);
    tx.after(0.6, |s, tx| {
        *s.composer = rune::TextEdit::new(RETRY_STEER);
        s.submit(false, tx);
    });
}

fn open(s: &mut App, tx: &mut Play<App>) {
    if *s.fixture_run.variant == 1 {
        return retrying(s, tx);
    }
    s.finish_stream();
    let id = sid(s);
    s.running.insert(id.clone());
    s.composer.focused = true;
    emit(s, "session.execution.started", json!({ "assistantMessageID": REPLY }), tx);
    emit(s, "session.step.started", json!({ "assistantMessageID": REPLY, "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }), tx);
    emit(s, "session.text.started", json!({ "assistantMessageID": REPLY, "ordinal": 0 }), tx);
    let words = "Reading the reconnect loop first, then the backoff it sleeps on, then the tests that wait on real timers and how long each of them takes to run on a busy machine.";
    for (k, w) in words.split_inclusive(' ').enumerate() {
        s.schedule(*s.clock + 0.2 + k as f64 * 0.12, "session.text.delta", json!({ "sessionID": id, "assistantMessageID": REPLY, "ordinal": 0, "delta": w }));
    }
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Timeline/Stop", KEYS).variants(VARIANTS),
    crate::stories::Story::session("Composer/Background helpers", BACKGROUND).variants(BG_VARIANTS),
]);

rune_register::register!(crate::stories::scenes::SCENE_LIST: crate::stories::scenes::Scene = [("stop-background", background)]);
