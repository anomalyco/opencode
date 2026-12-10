//! The storybook's Submit story (Timeline › Submit): a long prompt of three paragraphs sent from
//! the composer, the way Kit writes one. The composer collapses, the prompt rises into the
//! timeline, the timeline follows its end and the status line takes its place under the new
//! turn, all on one spring and from one frame. "Waiting on a subagent" sends while the last
//! turn's status line reads Waiting for subagent (a wider line than Working, which flies to the
//! new turn); "Idle" sends after a finished turn; "Busy" sends while a run works, landing as a
//! Pending steer; "Typing" types the prompt in first, the composer growing a line at a time;
//! "Dictated" drops it into the empty composer at once, as dictation does, the composer
//! growing seven lines in one glide, then sends it while the last turn waits on a subagent;
//! "Busy, before prose" sends it, then a short steer while its run works with no words yet,
//! which lands as Pending under the running turn's status line; "Scrolled up, near" and
//! "Scrolled up, far" submit while detached ~210 pt and ~2,200 pt above the tail; "Pending
//! steers" sends back-to-back steers, promotes a queued prompt, and delivers them.
//! Recorded headless with `--playground 'Timeline/Submit' --variant NAME --video out.mp4`.

use rune::{Play, TextEdit};
use serde_json::json;

use crate::App;
use crate::session::inbox::send::SubmitMode;
use crate::stories::fixture_ids::CHILD;
use crate::stories::{Story, Trigger, replay, scroll_key, sid};

const KEYS: &[Trigger] = &[replay(open), Trigger { key: 's', label: "Send", run: |s, tx| send(s, tx) }];

const VARIANTS: &[(&str, usize)] = &[
    ("Waiting on a subagent", 0),
    ("Idle", 1),
    ("Busy", 2),
    ("Typing", 3),
    ("Waiting on a subagent, plain", 4),
    ("Dictated", 5),
    ("Busy, before prose", 6),
    ("Scrolled up, near", 7),
    ("Scrolled up, far", 8),
    ("Pending steers", 9),
];

/// Three paragraphs, about eight lines in the composer.
const LONG: &str = "Sometimes on submission I see the Working indicator's text become transparent and really, really big, right as the message leaves the composer.

It's going to take up multiple lines, and I bet the pieces animate at different rates: the composer collapsing, the message rising and the timeline scrolling.

Can you find out whether today's dev already fixes it, and fix it if not?";

/// The steer "Busy, before prose" sends while the run has no words yet.
const STEER: &str = "Also check the hotel network case.";
const NEAR_PROMPT: &str = "Let's verify smooth scroll-to-bottom when submitting while scrolled a couple hundred points up.";
const STEER_ONE: &str = "Use the fake clock from test-utils";
const STEER_TWO: &str = "And cap the retry backoff at 30s";
const QUEUED_STEER: &str = "Then run guardrails before pushing";

fn pad_settled_history(s: &mut App, id: &str) {
    let Some(t) = s.transcripts.get_mut(id) else { return };
    for i in 0..14 {
        let uid = format!("msg_zzzzhist_u{i:02}");
        let aid = format!("msg_zzzzhist_a{i:02}");
        t.messages.push(opencode_kit::model::Message::User {
            id: uid,
            text: format!("Check module pass {} and confirm settled row layout.", i + 1).into(),
        });
        t.messages.extend(opencode_kit::model::parse_messages(&json!({
            "data": [{
                "id": aid,
                "type": "assistant",
                "model": { "id": "claude-opus-5-5", "providerID": "anthropic" },
                "time": { "created": 1700000100000_i64 + i * 2000, "completed": 1700000101200_i64 + i * 2000 },
                "content": [{
                    "type": "text",
                    "text": format!("Verified module pass {}: settled prose and copy footer remain completely still with zero re-fading when scrolling back to the latest message.", i + 1),
                }]
            }]
        })));
    }
}

fn scroll_to_detached(s: &mut App, tx: &mut rune::Tx, y: f32, far: bool) {
    let id = sid(s);
    let sk = scroll_key(s);
    s.timeline_fx.ends.set_at_end(&id, false);
    if far {
        s.timeline_fx.ends.set_far(&id, true);
    }
    tx.instant();
    tx.release_stick_bottom(sk.clone());
    tx.scroll_to_y(sk, y);
}

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    let v = *s.fixture_run.variant;
    s.settings.smooth_timeline = Some(v != 4);
    s.running.remove(CHILD);
    match v {
        0 | 4 | 5 => {
            s.running.insert(CHILD.into());
        }
        2 => {
            let id = sid(s);
            s.running.insert(id);
        }
        _ => {}
    }
    match v {
        3 => {
            *s.composer = TextEdit::new("");
            // A word at a time, every 30 ms, then sent.
            let words: Vec<usize> = LONG.match_indices(' ').map(|(i, _)| i).chain([LONG.len()]).collect();
            let n = words.len();
            for (k, end) in words.into_iter().enumerate() {
                tx.after(0.4 + k as f64 * 0.03, move |s, _| *s.composer = TextEdit::new(&LONG[..end]));
            }
            tx.after(0.4 + n as f64 * 0.03 + 0.8, |s, tx| send(s, tx));
        }
        5 => {
            *s.composer = TextEdit::new("");
            tx.after(0.4, |s, _| *s.composer = TextEdit::new(LONG));
            tx.after(1.6, |s, tx| send(s, tx));
        }
        6 => {
            *s.composer = TextEdit::new(LONG);
            tx.after(0.8, |s, tx| send(s, tx));
            tx.after(1.9, |s, tx| {
                *s.composer = TextEdit::new(STEER);
                s.submit(false, tx);
            });
        }
        7 => {
            s.fixture_run.fixture["reply"] = json!([]);
            *s.composer = TextEdit::new(NEAR_PROMPT);
            // Settled max is ~1,586 pt; y = 1,376 pt detaches 210 pt above the tail (tail still in overscan).
            tx.after(0.12, |s, tx| scroll_to_detached(s, tx, 1376.0, false));
            tx.after(0.65, |s, tx| s.submit(false, tx));
        }
        8 => {
            let id = sid(s);
            s.fixture_run.fixture["reply"] = json!([]);
            pad_settled_history(s, &id);
            *s.composer = TextEdit::new(LONG);
            // Padded settled max is ~3,660 pt; y = 1,460 pt detaches ~2,200 pt above the culled tail.
            tx.after(0.12, |s, tx| scroll_to_detached(s, tx, 1460.0, true));
            tx.after(0.65, |s, tx| send(s, tx));
        }
        9 => {
            let id = sid(s);
            s.fixture_run.fixture["reply"] = json!([]);
            if let Some(t) = s.transcripts.get_mut(&id) {
                t.messages.truncate(2);
            }
            s.running.insert(id.clone());
            *s.composer = TextEdit::new(STEER_ONE);
            tx.after(0.45, |s, tx| s.submit_mode(SubmitMode::Default, tx));
            tx.after(1.15, |s, tx| {
                tx.animated();
                tx.follow_edge();
                *s.composer = TextEdit::new(STEER_TWO);
            });
            tx.after(1.45, |s, tx| s.submit_mode(SubmitMode::Default, tx));
            tx.after(2.15, |s, tx| {
                tx.animated();
                tx.follow_edge();
                *s.composer = TextEdit::new(QUEUED_STEER);
            });
            tx.after(2.40, |s, tx| s.submit_mode(SubmitMode::Alternate, tx));
            tx.after(2.90, |s, tx| s.submit_mode(SubmitMode::Alternate, tx));
            let id_deliver = id;
            tx.after(3.65, move |s, _| {
                let at = *s.clock;
                let steers: Vec<(String, String)> = s
                    .inboxes
                    .get(&id_deliver)
                    .map(|i| i.steering().map(|x| (x.id.clone(), x.text.clone())).collect())
                    .unwrap_or_default();
                for (item_id, text) in steers {
                    s.schedule(at, "session.user.message", json!({ "sessionID": id_deliver, "messageID": item_id, "text": text }));
                    s.schedule(at + 0.02, "session.inbox.delivered", json!({ "sessionID": id_deliver, "inboxID": item_id }));
                }
                s.wake_at_playback();
            });
        }
        _ => {
            *s.composer = TextEdit::new(LONG);
            tx.after(0.8, |s, tx| send(s, tx));
        }
    }
}

fn send(s: &mut App, tx: &mut rune::Tx) {
    if s.composer.text.is_empty() {
        *s.composer = TextEdit::new(LONG);
    }
    s.submit(false, tx);
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Submit", KEYS).variants(VARIANTS),
]);
