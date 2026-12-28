//! Named `--scene` fixtures for the queued-prompt composer dock (`queue*`).

use opencode_kit::model::{
    CommentOrigin, Delivery, DiffSide, FileComment, InboxItem, NoteComment, PromptComment, Quote,
    parse_inbox_item,
};
use serde_json::{Value, json};

use crate::App;

/// The `queue*` scenes: the open session busy with `n` prompts queued, over the question dock
/// when `ask`.
pub(super) fn scene(s: &mut App, n: usize, ask: bool) {
    crate::scenes::busy_scene(s);
    let crate::Route::Session { id, .. } = (*s.route).clone() else { return };
    let words = ["Then write up what changed in the PR description", "And keep the retry budget as it is", "Bump the version and tag it"];
    for k in 0..n {
        let item = InboxItem { id: format!("msg_zzqueued{k}"), text: words[k % words.len()].into(), delivery: Delivery::Queue, files: Vec::new() };
        s.inboxes.entry(id.clone()).or_default().upsert(item);
    }
    if ask {
        let q = s.fixture_run.fixture["question"].clone();
        s.apply_event("form.created", &q);
    }
}

/// `queue-quotes` and `queue-quotes-more`: queued rows with the quote, note and file-comment
/// previews a live queue shows, plus their remaining quotes, comments and attachments.
fn quotes_scene(s: &mut App, more: bool) {
    crate::scenes::busy_scene(s);
    let crate::Route::Session { id, .. } = (*s.route).clone() else { return };
    seed_quotes(s, &id);
    if more {
        seed_more_quotes(s, &id);
    }
}

/// Four rows that fit the queue without scrolling: a long quote with a short comment, a browser
/// note with a long title, a deletion-only file comment with a second file comment, and a long
/// comment on a short quote with an extra quote and a path attachment.
pub(super) fn seed_quotes(s: &mut App, session: &str) {
    let rows = [
        inbox_row(
            "msg_zzquotes0",
            "",
            vec![Quote {
                text: "more hex capture stuff, live in dev (labs > screenshots + labs > screen recording, mostly macOS):\n- capture region with crosshair, window picker, and full display\n- save straight to clipboard or temp folder with instant preview\n- quick annotate toolbar with arrows, blur, and text before sharing"
                    .into(),
                comment: Some("it breaks on display 2".into()),
                source: None,
            }
            .into()],
            json!([]),
        ),
        inbox_row(
            "msg_zzquotes1",
            "",
            vec![NoteComment {
                origin: "browser".into(),
                label: "Page note".into(),
                title: Some(
                    "Hex Capture · Unified Settings Specification & Cross-Platform Backend Matrix — OpenCode Console (v4)"
                        .into(),
                ),
                subtitle: Some("http://localhost:3000/settings".into()),
                icon: Some("globe".into()),
                subject: "page `Hex Capture · Unified Settings Specification & Cross-Platform Backend Matrix — OpenCode Console (v4)`".into(),
                comment: "skip the Linux section".into(),
                ..Default::default()
            }
            .into()],
            json!([]),
        ),
        inbox_row(
            "msg_zzquotes2",
            "",
            vec![
                FileComment {
                    path: "packages/desktop/features/inbox/src/queue/view/row/parts.rs".into(),
                    lines: Some((66, 102)),
                    side: Some(DiffSide::Deletions),
                    end_side: None,
                    comment: "drop hardcoded min_w here".into(),
                    preview: None,
                    origin: Some(CommentOrigin::Review),
                    id: None,
                }
                .into(),
                FileComment {
                    path: "packages/desktop/apps/desktop/src/session/inbox/queue/story.rs".into(),
                    lines: None,
                    side: None,
                    end_side: None,
                    comment: "cover this in the story too".into(),
                    preview: None,
                    origin: Some(CommentOrigin::File),
                    id: None,
                }
                .into(),
            ],
            json!([]),
        ),
        inbox_row(
            "msg_zzquotes3",
            "",
            vec![
                Quote {
                    text: "mostly macOS".into(),
                    comment: Some(
                        "change this copy to mention that Windows works via Desktop Duplication and Wayland capture is still behind the flag"
                            .into(),
                    ),
                    source: None,
                }
                .into(),
                Quote {
                    text: "quick annotate toolbar with arrows, blur, and text".into(),
                    comment: None,
                    source: None,
                }
                .into(),
            ],
            json!([{ "path": "packages/desktop/features/inbox/src/queue/view/row/parts.rs", "name": "parts.rs", "mime": "text/rust" }]),
        ),
    ];
    for raw in &rows {
        upsert_quote(s, session, raw);
    }
}

/// Three more rows that push the queue into scrolling: a long quote with a one-word comment, a
/// quote without a comment, and a quote and comment both long.
pub(super) fn seed_more_quotes(s: &mut App, session: &str) {
    let rows = [
        inbox_row(
            "msg_zzquotes4",
            "",
            vec![Quote {
                text: "The queue row should keep its preview when a prompt has both a quote and a comment, and its counts should shrink before the quoted text truncates"
                    .into(),
                comment: Some("why?".into()),
                source: None,
            }
            .into()],
            json!([]),
        ),
        inbox_row(
            "msg_zzquotes5",
            "",
            vec![Quote { text: "Keep the retry budget as it is".into(), comment: None, source: None }.into()],
            json!([]),
        ),
        inbox_row(
            "msg_zzquotes6",
            "",
            vec![Quote {
                text: "A quoted range can span several paragraphs of a long assistant reply, including a bullet list, a code block and a closing line that together run well past the width of a single queue row"
                    .into(),
                comment: Some(
                    "Rewrite this to describe the shared row instead of repeating every capture mode, and keep it short enough to scan in the queue"
                        .into(),
                ),
                source: None,
            }
            .into()],
            json!([]),
        ),
    ];
    for raw in &rows {
        upsert_quote(s, session, raw);
    }
}

fn inbox_row(id: &str, display: &str, comments: Vec<PromptComment>, attachments: Value) -> Value {
    let text = opencode_kit::quote::model_text(display, &comments);
    let comments: Vec<Value> = comments.iter().map(PromptComment::json).collect();
    json!({
        "id": id,
        "type": "user",
        "delivery": "queue",
        "payload": {
            "text": text,
            "metadata": {
                "displayText": display,
                "comments": comments,
                "attachments": attachments,
            },
        },
    })
}

fn upsert_quote(s: &mut App, session: &str, raw: &Value) {
    let Some(item) = parse_inbox_item(raw) else { return };
    s.inboxes.entry(session.to_owned()).or_default().upsert(item);
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    // Busy with prompts queued above the composer or above the question dock;
    // `queue-question-morph` answers the question at 1.5 s and asks again at 2.5 s.
    ("queue", |s| scene(s, 1, false)),
    ("queue-3", |s| scene(s, 3, false)),
    // Queued rows carrying quote, browser note and file-comment previews and their counts;
    // `queue-quotes` keeps the four main cases in view, `queue-quotes-more` adds three scrolling rows.
    ("queue-quotes", |s| quotes_scene(s, false)),
    ("queue-quotes-more", |s| quotes_scene(s, true)),
    // SCALE's queue sizes (harness/scale `queued_prompts`): a long queue over the composer.
    ("queue-5", |s| scene(s, 5, false)),
    ("queue-25", |s| scene(s, 25, false)),
    ("queue-50", |s| scene(s, 50, false)),
    ("queue-question", |s| scene(s, 1, true)),
    ("queue-question-3", |s| scene(s, 3, true)),
    ("queue-question-morph", |s| {
        scene(s, 1, true);
        let q = s.fixture_run.fixture["question"].clone();
        let replied = serde_json::json!({ "id": q["id"], "sessionID": q["sessionID"] });
        *s.fixture_run.playback = [(1.5, "form.replied".into(), replied), (2.5, "form.created".into(), q)].into();
    }),
]);
