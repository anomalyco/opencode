//! Composer › Queue row width: a busy session with three queued prompts whose words test where a
//! row's text ends. The first fits the row at rest but not beside the hovered actions, the second
//! runs past the row, and the third carries two attachments after its words.
//!
//! Composer › Queue row sending: the same rows with the first one held as it is while the server
//! has not answered a change to it: its words faint, the ring in place of its actions.

use std::sync::Arc;

use opencode_kit::model::{Attachment, Delivery, InboxItem};
use opencode_kit::wire_error::{WireError, WireKind};
use rune::Play;
use serde_json::json;

use super::{QueueHost, base_rows, launch_row_steer, machine, row_key, rows};
use crate::App;
use crate::stories::{Trigger, emit, replay, sid};

const ROWS: [(&str, usize); 3] = [
    ("Then write up what changed in the PR description and link both follow-up issues in it too", 0),
    ("Reminder: timer set 30m ago for Sun, Nov 15 at 9:13 PM. Next: a rolling review of the queue, the composer and the timeline rows, then a summary", 0),
    ("Compare these two screenshots and tell me which spacing reads better", 2),
];

const KEYS: &[Trigger] = &[replay(open)];
const SENDING_KEYS: &[Trigger] = &[replay(open_sending)];

fn open(s: &mut App, _: &mut Play<App>) {
    s.finish_stream();
    let id = sid(s);
    s.running.insert(id.clone());
    s.queue_ops_mut().remove(&id);
    let inbox = s.inboxes.entry(id).or_default();
    for (k, (text, files)) in ROWS.into_iter().enumerate() {
        let files = (0..files).map(|n| Attachment { mime: "image/png".into(), name: format!("shot-{n}.png"), bytes: Arc::from(Vec::new()), media: None }).collect();
        inbox.upsert(InboxItem { id: format!("msg_zzwidth{k}"), text: text.into(), delivery: Delivery::Queue, files });
    }
}

/// The first row's Undo is asked for and its write never leaves, as if the server held it, so the
/// row stays pending. (A fixture run answers a change in the step that asks for it.)
fn open_sending(s: &mut App, tx: &mut Play<App>) {
    open(s, tx);
    let id = sid(s);
    hold_undo(s, &id, "msg_zzwidth0", ROWS[0].0);
}

/// Asks for the Undo of `session`'s queued prompt `id` and drops the write the machine hands back.
fn hold_undo(s: &mut App, session: &str, id: &str, text: &str) {
    let (current, base, now) = (rows(&*s, session), base_rows(&*s, session), *s.clock);
    let undo = machine::Event::UndoRequested { id: id.into(), text: text.into(), files: Vec::new(), shell: false, now };
    let _ = s.queue_ops_mut().entry(session.to_owned()).or_default().step(undo, &current, &base);
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Composer/Queue row width", KEYS),
    crate::stories::Story::session("Composer/Queue row sending", SENDING_KEYS),
]);

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    // The `queue-3` scene with its first row held while its change is sent (a story's stage is
    // empty in a run without the storybook, so this is the one a headless release run can open).
    ("queue-sending", |s| {
        super::scene(s, 3, false);
        let crate::Route::Session { id, .. } = (*s.route).clone() else { return };
        hold_undo(s, &id, "msg_zzqueued0", "Then write up what changed in the PR description");
    }),
]);

// Timeline › Pending to queue: a steered prompt at the tail moves back to the tray. The bubble's
// words fly down into the row that mounts in the same commit while the tray opens, the Pending
// footer leaves, and the other Pending corners reproject; the reply and the server's echo only
// confirm the pose. "Delayed ack" holds the reply and sends the echo first, "Refused" answers
// with a 403 (the bubble comes back), "Round trip" steers the row back into the timeline, and
// "Reduce motion" cuts straight to the final pose.

const PENDING: &str = "msg_zzflypending";
const PENDING_TEXT: &str = "Also check the retry budget before you write the summary up";

const FLY_VARIANTS: &[(&str, usize)] = &[
    ("Move to queue", 0),
    ("Delayed ack", 1),
    ("Refused", 2),
    ("Round trip", 3),
    ("Reduce motion", 4),
];

fn open_fly(s: &mut App, tx: &mut Play<App>) {
    crate::scenes::busy_scene(s);
    let v = *s.fixture_run.variant;
    let id = sid(s);
    s.settings.smooth_timeline = Some(true);
    s.settings.reduce_motion = if v == 4 {
        crate::appearance::ReduceMotion::On
    } else {
        crate::appearance::ReduceMotion::Off
    };
    s.apply_reduce_motion();
    s.timeline_fx.ends.set_at_end(&id, true);
    s.set_hold_queue_replies(matches!(v, 1 | 2));
    s.inboxes.entry(id.clone()).or_default().upsert(InboxItem {
        id: PENDING.into(),
        text: PENDING_TEXT.into(),
        delivery: Delivery::Steer,
        files: Vec::new(),
    });
    tx.after(0.9, |s, tx| {
        let id = sid(s);
        s.queue_pending(&id, PENDING, tx);
    });
    match v {
        // The server's echo lands before the write's reply: one row, one flight, no second takeoff.
        1 => {
            tx.after(2.0, |s, tx| {
                emit(s, "session.inbox.delivery.changed", json!({ "inboxID": PENDING, "delivery": "queue" }), &mut *tx);
            });
            tx.after(2.9, |s, tx| settle_fly(s, true, tx));
        }
        2 => tx.after(2.0, |s, tx| settle_fly(s, false, tx)),
        // Back up the way it came, then down again, as one round trip.
        3 => {
            tx.after(2.2, |s, tx| {
                let id = sid(s);
                let Some(row) = rows(&*s, &id).into_iter().find(|r| r.id == PENDING) else { return };
                let from = row_key(s.queue_ops().get(&id), &row);
                let target = row.steer_target_key();
                launch_row_steer(s, &id, &from, PENDING, &target, tx);
                s.steer_queued(&id, PENDING);
            });
            tx.after(3.8, |s, tx| {
                let id = sid(s);
                s.queue_pending(&id, PENDING, tx);
            });
        }
        _ => {}
    }
}

fn settle_fly(s: &mut App, ok: bool, tx: &mut Play<App>) {
    let id = sid(s);
    let Some(attempt) = s.queue_ops().get(&id).and_then(|q| q.running()).map(|(a, _)| a.0) else { return };
    let result = if ok {
        Ok(())
    } else {
        Err(Some(WireError::new(
            "POST",
            "/api/session/inbox",
            WireKind::Status { status: 403, tag: None, message: None },
        )))
    };
    s.queue_settled(&id, attempt, result, Some(&mut *tx));
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Timeline/Pending to queue", &[replay(open_fly)]).variants(FLY_VARIANTS),
]);
