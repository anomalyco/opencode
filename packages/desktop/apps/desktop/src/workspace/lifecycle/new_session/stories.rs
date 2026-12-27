//! Composer › New session: the new-session page with a prompt typed, sent from `Route::Draft`.
//! The page clears on frame 0 (`Transition::none()`): the composer glides
//! down to its bottom dock, the prompt rises into place with Working under it, and the reply
//! streams in. The outgoing `location` footer and wordmark have no exit, so they never ghost
//! behind or above the flying composer.
//!
//! Variants:
//! - `Default`: single-line prompt sent at 0.6 s. At 120 fps the header icon, project,
//!   slash and title start three frames apart; watch the same sweep through the live acks.
//! - `Live server ack`: simulates a real live `StartAs` launch where SSE `session.created`,
//!   `session.inbox.enqueued`, and `session.execution.started` promote the pending start at +45 ms,
//!   the worker's `Incoming::Created` + `Incoming::PromptAccepted` + `session.updated` arrive
//!   at +85 ms while both the bubble and composer flights are mid-air, and a partial newest page
//!   with a phantom trailing `cursor.next` lands right after `session.step.started`.
//! - `Wide multiline`: 1,040 pt wide frame so the 880 pt multi-line draft composer morphs smoothly
//!   into the 720 pt single-line session dock across the +45 ms / +85 ms server acks.
//! - `Smooth timeline off`: verifies 1-frame instant settlement when Smooth Timeline is disabled.
//! - `Reduced motion`: Reduce Motion on, sent at 0.6 s: the page cuts on frame 0 and the composer,
//!   prompt and reply land without travel, leaving no stale footer or wordmark ink.
//! - `Rollback`: enters `Starting session` at 0.6 s and fails at 0.9 s, so the draft page returns
//!   whole with the words and no half-faded page or ghost layer behind it.
//!
//! R replays, S sends now, F fails the start and goes back.

use opencode_kit::client::Incoming;
use opencode_kit::model::{Message, SessionInfo};
use rune::{El, Play, Tx};
use serde_json::json;

use crate::palette::Pal;
use crate::stories::{Story, Trigger, frame, replay, stage};
use crate::{App, Route};

const TEXT: &str = "Find out why the sidebar flickers when the stream reconnects";
const MULTILINE_TEXT: &str = "Trace the new-session launch sequence across SSE session.created and the trailing worker Incoming::Created reply.\nMake sure the composer glides straight down to its dock without cross-fading a ghost duplicate.\nKeep Reduce Motion instant on frame 0.";

const VARIANTS: &[(&str, usize)] = &[
    ("Default", 0),
    ("Live server ack", 1),
    ("Wide multiline", 2),
    ("Smooth timeline off", 3),
    ("Reduced motion", 4),
    ("Rollback", 5),
];

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 's', label: "Send", run: |s, tx| send(s, tx) },
    Trigger { key: 'f', label: "Fail the start", run: |s, tx| fail(s, tx) },
];

fn open(s: &mut App, tx: &mut Play<App>) {
    let v = *s.fixture_run.variant;
    s.settings.smooth_timeline = Some(v != 3);
    s.settings.reduce_motion = if v == 4 {
        crate::appearance::ReduceMotion::On
    } else {
        crate::appearance::ReduceMotion::Off
    };
    s.apply_reduce_motion();
    s.new_session(tx);
    let body = if v == 2 { MULTILINE_TEXT } else { TEXT };
    *s.composer = rune::TextEdit::new(body);
    s.composer.focused = true;
    match v {
        1..=3 => {
            tx.after(0.30, |s, tx| send_with_live_acks(s, tx));
            tx.after(0.345, |s, tx| deliver_sse_promotion(s, tx));
            tx.after(0.385, |s, tx| deliver_worker_created_ack(s, tx));
            tx.after(1.11, |s, tx| deliver_step_started_partial_page(s, tx));
        }
        5 => {
            tx.after(0.6, |s, tx| send_pending_start(s, tx));
            tx.after(0.9, |s, tx| fail(s, tx));
        }
        _ => {
            tx.after(0.6, |s, tx| send(s, tx));
        }
    }
}

fn send(s: &mut App, tx: &mut Tx) {
    if matches!(*s.route, Route::Draft(_)) {
        s.send(tx);
    }
}

fn send_with_live_acks(s: &mut App, tx: &mut Tx) {
    let Route::Draft(draft) = (*s.route).clone() else { return };
    s.send(tx);
    let Route::Session { id, .. } = (*s.route).clone() else { return };
    // Hold playback's automatic fixture events until our explicit +45 ms / +85 ms server waves,
    // and register `Start::Creating` in `queue.starts` just as `begin_start` does on a live server.
    let prompt_id = s
        .transcripts
        .get(&id)
        .and_then(|t| t.messages.iter().find_map(|m| match m { Message::User { id, .. } => Some(id.clone()), _ => None }));
    let directory = s.session(&id).map(|i| i.directory.to_string()).unwrap_or_else(|| s.draft_dir().to_owned());
    let held = prompt_id.map(|id| super::machine::Held { id });
    let server = crate::servers::runtime::active(s).clone();
    let now = *s.clock;
    let _ = s.queue.starts.step(&id, super::machine::Event::BeginCreating { server, directory, draft: Some(draft), held, now });
}

fn send_pending_start(s: &mut App, tx: &mut Tx) {
    send_with_live_acks(s, tx);
    if let Route::Session { id, .. } = &*s.route {
        s.fixture_run.playback.retain(|e| e.2["sessionID"] != id.as_str());
    }
}

fn deliver_sse_promotion(s: &mut App, tx: &mut Tx) {
    let Route::Session { id, .. } = (*s.route).clone() else { return };
    let _ = s.live_event("session.created".into(), json!({ "sessionID": id }), tx);
    let _ = s.live_event("session.execution.started".into(), json!({ "sessionID": id, "eventCreated": *s.now_ms }), tx);
}

fn deliver_worker_created_ack(s: &mut App, tx: &mut Tx) {
    let Route::Session { id, .. } = (*s.route).clone() else { return };
    let prompt_id = s
        .transcripts
        .get(&id)
        .and_then(|t| t.messages.iter().find_map(|m| match m { Message::User { id, .. } => Some(id.clone()), _ => None }))
        .unwrap_or_default();
    let base = s.session(&id).cloned().unwrap_or_default();
    let ack_info = SessionInfo {
        id: id.as_str().into(),
        created: base.created,
        updated: base.updated,
        directory: base.directory,
        project: base.project,
        agent: base.agent,
        model: base.model,
        // Mirrors `start_as`: `POST /api/session` returned `SessionInfo` before execution started.
        ..Default::default()
    };
    let _ = crate::incoming::reply(s, Incoming::Created(ack_info, None), tx);
    if !prompt_id.is_empty() {
        let _ = crate::incoming::reply(s, Incoming::PromptAccepted { session: id.clone(), id: prompt_id }, tx);
    }
    let _ = s.live_event(
        "session.updated".into(),
        json!({ "sessionID": id, "info": { "id": id, "title": "New session launch motion" } }),
        tx,
    );
}

/// Simulates the partial newest-page wire response (`[user, assistant]` with a phantom trailing
/// `cursor.next`) that lands when `session.step.started` triggers a newest-page read.
fn deliver_step_started_partial_page(s: &mut App, tx: &mut Tx) {
    let Route::Session { id, .. } = (*s.route).clone() else { return };
    let (prompt_id, prompt_text, reply_id) = s.transcripts.get(&id).map_or_else(
        || ("msg_story_user".to_owned(), TEXT.to_owned(), "msg_story_reply".to_owned()),
        |t| {
            let user = t.messages.iter().find_map(|m| match m {
                Message::User { id, text } => Some((id.clone(), text.as_cow().into_owned())),
                _ => None,
            });
            let reply = t
                .messages
                .iter()
                .find_map(|m| matches!(m, Message::Assistant(_)).then(|| m.id().to_owned()));
            let (pid, ptext) = user.unwrap_or_else(|| ("msg_story_user".to_owned(), TEXT.to_owned()));
            (pid, ptext, reply.unwrap_or_else(|| "msg_story_reply".to_owned()))
        },
    );
    let now_ms = *s.now_ms;
    let payload = json!({
        "data": [
            { "id": prompt_id, "type": "user", "time": { "created": now_ms }, "text": prompt_text },
            { "id": reply_id, "type": "assistant", "time": { "created": now_ms + 10 }, "content": [] }
        ],
        "cursor": { "next": "cur_1" }
    });
    let Ok(bytes) = serde_json::to_vec(&payload) else { return };
    let Ok(wire) = opencode_kit::model::parse_wire_page(&bytes) else { return };
    let asked = crate::session_pages::LATEST;
    let cursor = crate::session_pages::effective_next_cursor(wire.next_cursor, wire.stubs.len(), asked, false);
    let page = crate::session_pages::Page {
        epoch: 0,
        explicit_open: true,
        key: s.page_key(&id),
        messages: wire.messages,
        cursor,
        stubs: wire.stubs,
        asked,
        history: false,
        read_of: Default::default(),
        images: Vec::new(),
        bytes: bytes.len(),
        read: Default::default(),
    };
    s.show_page(&page, tx);
}

/// As the server's refusal would: the session goes and the words come back.
fn fail(s: &mut App, tx: &mut Tx) {
    let Route::Session { id, .. } = (*s.route).clone() else { return };
    let Some(Message::User { id: prompt, text }) = s.transcripts.get(&id).and_then(|t| t.messages.iter().find(|m| matches!(m, Message::User { .. }))).cloned() else { return };
    s.fixture_run.playback.retain(|e| e.2["sessionID"] != id.as_str());
    if !s.queue.starts.has_rollback(&id) {
        let directory = s.draft_dir().to_owned();
        let draft = s.queue.starts.launch_token(&id).map(str::to_owned);
        let server = crate::servers::runtime::active(s).clone();
        let now = *s.clock;
        let _ = s.queue.starts.step(
            &id,
            super::machine::Event::BeginCreating {
                server,
                directory,
                draft,
                held: Some(super::machine::Held { id: prompt.clone() }),
                now,
            },
        );
    }
    s.unsent.note(crate::send_failed::Sent::new(&id, &prompt, crate::prompt_history::Entry::of(&rune::TextEdit::new(text.as_cow().as_ref())), vec![], vec![], false));
    let _ = crate::incoming::reply(
        s,
        Incoming::SendFailed {
            session: id,
            id: prompt,
            error: opencode_kit::wire_error::WireError::new("POST", "/api/session", opencode_kit::wire_error::WireKind::Unreachable("Connection refused".into())),
        },
        tx,
    );
}

fn view(s: &App, p: &Pal) -> El {
    let wide = *s.fixture_run.variant == 2;
    let draft_w = if wide { 1040.0 } else { 820.0 };
    let page = match &*s.route {
        Route::Session { id, .. } => crate::view::session_page(s, p, id),
        _ => crate::view::draft_page(s, p, (draft_w, 0.0)),
    };
    let mut stage_frame = frame(p, "story-new-session").h_full().max_h(680.0);
    if wide {
        stage_frame = stage_frame.max_w(1040.0);
    }
    crate::view::draft_handoff(s, stage_frame).child(page)
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Composer/New session", scene: |s| stage(s, view), knobs: &[], keys: KEYS, variants: VARIANTS },
]);

/// The `start-*` scenes: a session just sent from the new-session page, held in one of its
/// start's phases, its status line under the prompt (Desktop's `PreparingSession`).
fn start_scene(s: &mut App, worktree: bool) {
    crate::scenes::open_scene(s);
    let directory = match &*s.route {
        Route::Session { id, .. } => s.session(id).map(|i| i.directory.clone()).unwrap_or_default(),
        _ => String::new(),
    };
    let (id, prompt) = ("ses_zzzzstartscene".to_owned(), "msg_zzzzstartscene".to_owned());
    s.sessions.insert(0, SessionInfo { id: id.as_str().into(), directory: opencode_kit::model::intern_directory(&directory), ..Default::default() });
    s.transcripts.insert(id.clone(), opencode_kit::model::Transcript::new(id.clone(), vec![Message::User { id: prompt.clone(), text: TEXT.into() }]));
    *s.route = Route::here(id.clone());
    let start = if worktree {
        super::machine::Start::Worktree { attempt: rune::machine::Attempt(1), draft: None, project_directory: directory, held: Some(super::machine::Held { id: prompt }), due: f64::INFINITY }
    } else {
        super::machine::Start::Creating { directory, draft: None, created: false, held: None, reconcile: super::machine::Reconcile::Idle, due: f64::INFINITY }
    };
    let server = crate::servers::runtime::active(s).clone();
    s.queue.starts.starts.insert(id, (server, start));
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("start-worktree", |s| start_scene(s, true)),
    ("start-session", |s| start_scene(s, false)),
]);
