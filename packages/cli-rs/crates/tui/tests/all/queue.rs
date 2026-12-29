//! Interact with queued prompts through the dock and message dialogs.

use crate::support::{self, Fake, Harness, Log, WAIT, deref_harness, user};

use std::sync::Arc;
use std::time::Duration;

use opencode_api::generated::V2Event;
use opencode_tui::Deps;
use serde_json::{Value, json};

const LOCATION: &str = "/project";

fn fake(messages: Vec<Value>, inbox: Vec<Value>, fail: bool) -> Fake {
    Fake::new(move |seen| {
        let base = "/api/session/ses_a";
        let path = seen.path.as_str();
        let in_inbox = path.starts_with(&format!("{base}/inbox/"));
        match (seen.method.as_str(), path) {
            ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
            ("GET", p) if p == base => (200, json!({ "data": session("ses_a") })),
            ("GET", p) if p == format!("{base}/message") => {
                let page: Vec<_> = messages.iter().rev().cloned().collect();
                (200, json!({ "data": page, "cursor": {} }))
            }
            ("GET", p) if p == format!("{base}/inbox") => (200, json!({ "data": inbox })),
            ("GET", p) if p.starts_with("/api/session/ses_") => {
                let other = p.trim_start_matches("/api/session/");
                match other.split_once('/') {
                    Some((_, "message")) => (200, json!({ "data": [], "cursor": {} })),
                    Some(_) => (200, json!({ "data": [] })),
                    None => (200, json!({ "data": session(other) })),
                }
            }
            ("PATCH" | "DELETE", _) if in_inbox && fail => {
                (409, json!({ "_tag": "SessionInboxConflict", "message": "already delivered" }))
            }
            ("PATCH" | "DELETE", _) if in_inbox => (204, Value::Null),
            ("POST", p) if p == format!("{base}/revert/stage") => {
                (200, json!({ "data": { "messageID": seen.body["messageID"] } }))
            }
            ("POST", p) if p == format!("{base}/fork") => (200, json!({ "data": session("ses_fork") })),
            ("GET", _) => support::base(seen, LOCATION),
            _ => support::not_found(),
        }
    })
}

fn session(id: &str) -> Value {
    json!({
        "id": id, "title": "Fix the parser", "projectID": "project", "cost": 0, "agent": "build",
        "model": { "providerID": "p", "id": "m" },
        "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        "time": { "created": 1_772_539_200_000_u64, "updated": 1_772_542_800_000_u64 },
        "location": { "directory": LOCATION },
    })
}

fn turns() -> Vec<Value> {
    vec![
        user("msg_01", 1_772_539_200_000, "Read the parser"),
        json!({
            "id": "msg_02", "type": "assistant", "agent": "build", "model": { "providerID": "p", "id": "m" },
            "time": { "created": 1_772_539_201_000_u64, "completed": 1_772_539_202_000_u64 }, "finish": "stop",
            "content": [{ "type": "text", "id": "t1", "text": "Fixed it." }],
        }),
    ]
}

fn pending(id: &str, text: &str, delivery: &str) -> Value {
    json!({
        "id": id, "sessionID": "ses_a", "time": { "created": 1_772_539_300_000_u64 }, "type": "user",
        "payload": { "text": text }, "delivery": delivery,
    })
}

fn queued() -> Vec<Value> {
    vec![pending("msg_05", "First queued\nquestion", "queue"), pending("msg_06", "Second queued", "queue")]
}

struct Kit {
    harness: Harness,
    seen: Log,
}

deref_harness!(Kit);

impl Kit {
    fn new(inbox: Vec<Value>) -> Self {
        Self::with(inbox, false)
    }

    fn with(inbox: Vec<Value>, fail: bool) -> Self {
        // The inbox is its own read: a key that needs the queue does nothing before the dock shows it.
        let queued = inbox.iter().filter(|item| item["delivery"] == "queue").count();
        let fake = fake(turns(), inbox, fail);
        let seen = fake.log();
        let deps = Deps { config: support::config(support::still()), ..support::deps(Arc::new(fake)) };
        let kit = Self { harness: support::mount(100, 30, deps), seen };
        kit.wait_for("Fixed it.");
        kit.wait_for("Model M");
        if queued > 0 {
            kit.wait_for(&format!("{queued} queued"));
        }
        kit
    }

    /// A single click where `text` starts: the clock moves past the double-click window first, which would
    /// select a word. Hit testing uses the last frame, so the click waits for a frame that nothing changed
    /// after (a late response can rebuild the widget under `text`).
    fn click(&self, text: &str) {
        self.app.advance(Duration::from_secs(1));
        let mut at = None;
        let settled = self.app.wait_until(WAIT, || {
            at = support::at(&self.app.text(), text);
            self.app.advance(Duration::ZERO);
            at.is_some() && !self.app.needs_frame()
        });
        let (x, y) = at.unwrap_or_else(|| panic!("{text:?} never showed:\n{}", self.app.text()));
        assert!(settled, "the screen never settled:\n{}", self.app.text());
        self.app.click(x, y);
    }

    fn writes(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|seen| seen.method != "GET" && !(seen.path.starts_with("/api/rpc/") && seen.path.ends_with("/get")))
            .map(|seen| format!("{} {} {}", seen.method, seen.path, seen.body))
            .collect()
    }

    fn wait_writes(&self, count: usize) -> Vec<String> {
        let found = self.app.wait_until(WAIT, || self.writes().len() >= count);
        assert!(found, "expected {count} writes: {:?}", self.writes());
        self.app.advance(Duration::from_millis(20));
        self.writes()
    }

    fn prompt_text(&self) -> String {
        self.tui.textarea.borrow().as_ref().map(|textarea| textarea.text()).unwrap_or_default()
    }
}

#[test]
fn the_dock_shows_the_queue_and_the_transcript_hides_it() {
    let kit = Kit::new(queued());
    let screen = kit.wait_for("2 queued · First queued question");
    assert!(!screen.contains("Second queued"), "{screen}");
    // The dock sits above the prompt, and nothing else shows the queued prompts.
    let dock = screen.lines().position(|line| line.contains("2 queued")).unwrap();
    let prompt = screen.lines().position(|line| line.contains("╹▀")).unwrap();
    assert!(dock < prompt, "{screen}");
    assert_eq!(screen.matches("First queued").count(), 1, "{screen}");

    let kit = Kit::new(vec![]);
    let screen = kit.app.text();
    assert!(!screen.contains("queued"), "{screen}");
    kit.app.press("ctrl+x");
    kit.app.press("q");
    kit.app.advance(Duration::from_millis(20));
    assert!(!kit.app.text().contains("Search queued prompts"), "{}", kit.app.text());
}

#[test]
fn a_click_on_the_dock_opens_the_dialog_and_delete_closes_after_the_last() {
    let kit = Kit::new(queued());
    kit.click("2 queued");
    kit.wait_for("Search queued prompts");
    kit.app.press("ctrl+d");
    assert_eq!(kit.wait_writes(1), ["DELETE /api/session/ses_a/inbox/msg_05 null"]);
    // Not the last prompt: the dialog stays.
    assert!(kit.app.text().contains("Search queued prompts"), "{}", kit.app.text());

    let kit = Kit::new(vec![pending("msg_05", "Only one", "queue")]);
    kit.click("1 queued");
    kit.wait_for("Search queued prompts");
    kit.app.press("ctrl+d");
    kit.wait_writes(1);
    kit.wait_gone("Search queued prompts");
}

#[test]
fn undo_takes_a_queued_prompt_back_into_the_composer() {
    let kit = Kit::new(queued());
    kit.app.type_text("draft");
    kit.app.press("ctrl+x");
    kit.app.press("q");
    kit.wait_for("Search queued prompts");
    kit.app.press("ctrl+u");
    assert_eq!(kit.wait_writes(1), ["DELETE /api/session/ses_a/inbox/msg_05 null"]);
    kit.wait_gone("Search queued prompts");
    assert_eq!(kit.prompt_text(), "draft\n\nFirst queued\nquestion");
}

#[test]
fn undo_waits_for_shell_mode_to_end() {
    let kit = Kit::new(queued());
    kit.app.type_text("!ls");
    kit.app.press("ctrl+x");
    kit.app.press("q");
    kit.wait_for("Search queued prompts");
    kit.app.press("ctrl+u");
    kit.wait_for("Leave shell mode before undoing a queued prompt");
    assert!(kit.writes().is_empty(), "{:?}", kit.writes());
}

#[test]
fn a_failed_steer_keeps_the_dialog_and_toasts() {
    let kit = Kit::with(queued(), true);
    kit.app.press("ctrl+x");
    kit.app.press("q");
    kit.wait_for("Search queued prompts");
    kit.app.press("enter");
    kit.wait_for("Failed to steer pending prompt");
    assert!(kit.app.text().contains("Search queued prompts"), "{}", kit.app.text());
}

#[test]
fn a_pending_steer_moves_to_the_queue_or_is_deleted() {
    let kit = Kit::new(vec![pending("msg_05", "Steer this", "steer")]);
    let screen = kit.wait_for("Steer this");
    assert!(!screen.contains("queued"), "{screen}");
    kit.click("Steer this");
    let screen = kit.wait_for("Pending steer");
    assert!(screen.contains("Move to queue"), "{screen}");
    assert!(screen.contains("Delete"), "{screen}");
    kit.app.press("enter");
    assert_eq!(kit.wait_writes(1), [r#"PATCH /api/session/ses_a/inbox/msg_05 {"delivery":"queue"}"#]);
    kit.wait_gone("Pending steer");

    let kit = Kit::new(vec![pending("msg_05", "Steer this", "steer")]);
    kit.click("Steer this");
    kit.wait_for("Pending steer");
    kit.app.press("down");
    kit.app.press("enter");
    assert_eq!(kit.wait_writes(1), ["DELETE /api/session/ses_a/inbox/msg_05 null"]);
}

#[test]
fn message_actions_revert_and_fork() {
    let kit = Kit::new(vec![]);
    kit.click("Read the parser");
    let screen = kit.wait_for("Search actions");
    for option in ["Jump to", "Revert", "Revert (keep files)", "Copy", "Fork"] {
        assert!(screen.contains(option), "{option}: {screen}");
    }
    kit.app.press("enter");
    kit.wait_gone("Search actions");
    assert!(kit.writes().is_empty(), "{:?}", kit.writes());

    kit.click("Read the parser");
    kit.wait_for("Search actions");
    kit.app.press("down");
    kit.app.press("enter");
    assert_eq!(kit.wait_writes(1), [r#"POST /api/session/ses_a/revert/stage {"messageID":"msg_01"}"#]);
    let found = kit.app.wait_until(WAIT, || kit.prompt_text() == "Read the parser");
    assert!(found, "{:?}", kit.prompt_text());

    let kit = Kit::new(vec![]);
    kit.click("Read the parser");
    kit.wait_for("Search actions");
    // Typing filters the actions in the title row's search box (#65903).
    kit.app.type_text("fork");
    kit.wait_gone("Revert");
    kit.app.press("enter");
    assert_eq!(kit.wait_writes(1), [r#"POST /api/session/ses_a/fork {"before":"msg_01"}"#]);
    kit.wait_for("Forked session");
}

#[test]
fn message_actions_revert_keep_files() {
    let kit = Kit::new(vec![]);
    kit.click("Read the parser");
    let screen = kit.wait_for("Search actions");
    assert!(screen.contains("undo messages only"), "{screen}");
    kit.app.type_text("keep files");
    kit.wait_gone("Jump to");
    kit.app.press("enter");
    let writes = kit.wait_writes(1);
    assert_eq!(writes.len(), 1, "{writes:?}");
    let (head, body) = writes[0].split_once(" {").unwrap();
    assert_eq!(head, "POST /api/session/ses_a/revert/stage");
    let body: Value = serde_json::from_str(&format!("{{{body}")).unwrap();
    assert_eq!(body, json!({ "messageID": "msg_01", "files": false }));
    let found = kit.app.wait_until(WAIT, || kit.prompt_text() == "Read the parser");
    assert!(found, "{:?}", kit.prompt_text());

    // A pending file revert updates the open menu, warns on select, and sends no request.
    let kit = Kit::new(vec![]);
    kit.click("Read the parser");
    kit.wait_for("undo messages only");
    let event: V2Event = serde_json::from_value(json!({
        "id": "evt_revert_1", "created": 10_000_001, "type": "session.revert.staged",
        "durable": { "aggregateID": "ses_a", "seq": 1, "version": 1 },
        "data": {
            "sessionID": "ses_a",
            "revert": {
                "messageID": "msg_03",
                "snapshot": "snap_1",
                "files": [{ "file": "a.ts", "status": "modified", "additions": 1, "deletions": 1, "patch": "" }],
            },
        },
    }))
    .unwrap();
    kit.tui.data.apply(vec![event]);
    kit.wait_for("file revert pending");
    kit.app.type_text("keep files");
    kit.wait_gone("Jump to");
    kit.app.press("enter");
    kit.wait_gone("Search actions");
    kit.wait_for("Send a message or run /redo first.");
    assert!(kit.writes().is_empty(), "{:?}", kit.writes());
    assert!(kit.prompt_text().is_empty(), "{:?}", kit.prompt_text());
}

#[test]
fn the_timeline_opens_the_message_actions() {
    let kit = Kit::new(vec![]);
    kit.app.press("ctrl+x");
    kit.app.press("g");
    kit.wait_for("Search timeline");
    kit.app.press("enter");
    kit.wait_for("Search actions");
}
