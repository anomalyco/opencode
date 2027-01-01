//! Transcript messages, notices, errors, retries, and interaction with their rows.

use crate::support::{self, Fake, Harness, Log, WAIT, deref_harness, user};

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use opencode_api::generated::{SessionID, SessionMessageInfo, V2Event};
use opencode_local::cli_config::{Info, Session, Verbosity};
use opencode_tui::{Deps, Route};
use opencode_tui_ui::keymap::{Bind, KeymapLayer, TuiCommand};
use opentui::prelude::{Event, Modifiers, MouseButton, MouseEvent, MouseEventKind, Widget};
use opentui::testing::TestApp;
use serde_json::{Value, json};

const ID: &str = "ses_m";

/// Serves one session, its messages, its pending inbox items, and the revert clear.
fn fake(session: Value, messages: Vec<Value>, inbox: Vec<Value>) -> Fake {
    Fake::new(move |seen| {
        let path = format!("/api/session/{ID}");
        match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
            ("GET", p) if p == path => (200, json!({ "data": session })),
            ("GET", p) if p == format!("{path}/message") => {
                let page: Vec<_> = messages.iter().rev().cloned().collect();
                (200, json!({ "data": page, "cursor": {} }))
            }
            ("GET", p) if p.starts_with(&format!("{path}/message/")) => {
                let id = p.rsplit('/').next().unwrap_or_default();
                match messages.iter().find(|message| message["id"] == id) {
                    Some(message) => (200, json!({ "data": message })),
                    None => support::not_found(),
                }
            }
            ("GET", p) if p == format!("{path}/inbox") => (200, json!({ "data": inbox })),
            ("DELETE", p) if p == format!("{path}/revert") => (204, Value::Null),
            // A subagent's session, which a completion opens; one the server lacks would close again.
            ("GET", "/api/session/ses_child") => (
                200,
                json!({ "data": support::merge(support::session("ses_child", "Explore"), json!({ "parentID": ID })) }),
            ),
            _ => support::not_found(),
        }
    })
}

fn session(extra: Value) -> Value {
    support::merge(support::merge(support::session(ID, "Messages"), json!({ "agent": "build" })), extra)
}

fn assistant(id: &str, created: u64, content: Value) -> Value {
    json!({
        "id": id, "type": "assistant", "agent": "build",
        "model": { "providerID": "provider", "id": "model" },
        "time": { "created": created }, "content": content,
    })
}

struct Screen {
    harness: Harness,
    log: Log,
}

deref_harness!(Screen);

fn open(height: u16, session: Value, messages: Vec<Value>, inbox: Vec<Value>, info: Info) -> Screen {
    // A message that does not decode would drop its whole page.
    for message in &messages {
        if let Err(error) = serde_json::from_value::<SessionMessageInfo>(message.clone()) {
            panic!("{message} does not decode: {error}");
        }
    }
    let fake = fake(session, messages, inbox);
    let log = fake.log();
    let deps = Deps {
        config: support::config(Info { animations: Some(false), ..info }),
        route: Route::Session { id: opencode_api::generated::SessionID(ID.into()) },
        ..support::deps(Arc::new(fake))
    };
    Screen { harness: support::mount(80, height, deps), log }
}

impl Screen {
    fn apply(&self, kind: &str, seq: u64, data: Value) {
        self.tui.data.apply(vec![support::event(ID, kind, seq, data)]);
    }

    fn row(&self, text: &str) -> u16 {
        self.app
            .text()
            .lines()
            .position(|line| line.contains(text))
            .unwrap_or_else(|| panic!("{text:?} is not on screen")) as u16
    }
}

fn in_order(screen: &str, texts: &[&str]) {
    let positions: Vec<_> =
        texts.iter().map(|text| screen.find(text).unwrap_or_else(|| panic!("{text:?} missing:\n{screen}"))).collect();
    assert!(positions.is_sorted(), "{texts:?} out of order:\n{screen}");
}

#[test]
fn compactions_show_their_status_summary_and_queue() {
    let messages = vec![
        user("msg_1", 1000, "First question"),
        json!({
            "id": "msg_2", "type": "compaction", "status": "completed", "reason": "manual",
            "summary": "The user asked about **parsing**.", "time": { "created": 2000 },
            "tokens": { "input": 1200, "output": 300, "reasoning": 0, "cache": { "read": 50, "write": 0 } },
        }),
        json!({
            "id": "msg_3", "type": "compaction", "status": "running", "reason": "auto",
            "summary": "", "time": { "created": 2500 },
        }),
        user("msg_4", 3000, "Second question"),
        json!({
            "id": "msg_5", "type": "compaction", "status": "failed", "reason": "manual",
            "error": { "type": "provider", "message": "context too large" }, "time": { "created": 4000 },
        }),
        json!({
            "id": "msg_6", "type": "compaction", "status": "failed", "reason": "manual",
            "error": { "type": "aborted", "message": "aborted" }, "time": { "created": 5000 },
        }),
    ];
    let inbox = vec![json!({
        "id": "msg_9", "type": "compaction", "sessionID": ID, "time": { "created": 6000 },
        "payload": {}, "delivery": "queue",
    })];
    let h = open(40, session(json!({})), messages, inbox, folding("medium"));
    // With no config, the completed summary is folded.
    let screen = h.wait_for_all(&[
        "─ + Compaction · 1.3K in · 300 out ─",
        "─ ✗ Compaction ─",
        "   context too large",
        "─ Compaction · cancelled ─",
        "─ ⋯ Compaction ─",
        "─ ◇ Compaction queued ─",
    ]);
    // The running compaction waits for the turn, after the rest; the queued one comes last.
    in_order(&screen, &["1.3K in", "Second question", "✗ Compaction", "cancelled", "⋯ Compaction", "◇"]);
    assert!(!screen.contains("parsing"), "{screen}");
    assert!(support::lines(&h.log).contains(&format!("GET /api/session/{ID}/inbox")));
}

fn compaction(id: &str, created: u64, summary: &str) -> Value {
    json!({
        "id": id, "type": "compaction", "status": "completed", "reason": "auto", "summary": summary,
        "time": { "created": created },
    })
}

/// A shared `cli.json` may still turn off the TypeScript TUI's `compaction_fold` experiment; it changes nothing here.
fn folding(verbosity: &str) -> Info {
    let experimental = json!({ "compaction_fold": false, "session-find": true });
    support::decode(&json!({ "experimental": experimental, "session": { "verbosity": verbosity } }).to_string())
}

/// Completed compactions start folded below High. A click opens or closes its own, and the command the lowest one.
#[test]
fn each_completed_compaction_folds_on_its_own() {
    let failed = json!({
        "id": "msg_3", "type": "compaction", "status": "failed", "reason": "auto",
        "error": { "type": "provider", "message": "context too large" }, "time": { "created": 3000 },
    });
    let messages =
        vec![compaction("msg_1", 1000, "First summary"), compaction("msg_2", 2000, "Second summary"), failed];
    for (verbosity, start) in [("low", false), ("medium", false), ("high", true)] {
        let h = open(30, session(json!({})), messages.clone(), Vec::new(), folding(verbosity));
        h.wait_for_all(&["─ ✗ Compaction ─", "   context too large"]);
        let shown = || ["First summary", "Second summary"].map(|summary| h.app.text().contains(summary));
        assert_eq!(shown(), [start; 2], "{verbosity}");
        let (x, y) = h.find(if start { "─ − Compaction ─" } else { "─ + Compaction ─" });
        h.app.click(x, y);
        assert_eq!(shown(), [!start, start], "{verbosity}");
        h.dispatch("session.compaction.toggle");
        assert_eq!(shown(), [!start; 2], "{verbosity}");
    }
}

/// The last compaction opens with its line at the top of the view, also after Find left the view at the end. Further
/// down, the first line shows a copy of it, with the rule on both sides; a click on the copy or the command closes the
/// summary, back at the end. The same goes for a session shorter than the view. After a jump that left space below the
/// rows, the line stays in place. A short summary opens with the view still at the end.
#[test]
fn a_long_compaction_opens_from_its_start_and_closes_from_inside() {
    let mut messages: Vec<Value> = (0..20).map(|index| user(&format!("msg_{index:02}"), index, "Prompt")).collect();
    let summary: String = (0..40).map(|index| format!("Step {index}.\n\n")).collect();
    messages.push(compaction("msg_99", 99, &summary));
    for prompts in [3, 20] {
        let h = open(24, session(json!({})), messages[20 - prompts..].to_vec(), Vec::new(), folding("low"));
        h.wait_for("─ + Compaction ─");
        let folded = h.find("─ + Compaction ─");
        h.leader("f");
        h.app.type_text("prompt");
        h.wait_for(&format!("1 of {prompts}"));
        h.app.press("up");
        h.wait_for(&format!("{prompts} of {prompts}"));
        h.app.press("escape");
        h.wait("the view at the end", || h.app.text().contains("─ + Compaction ─"));
        for command in [false, true] {
            h.app.click(folded.0, folded.1);
            // The view moves in the frame after the one that lays the summary out.
            h.app.render();
            let line = h.find("─ − Compaction ─");
            assert!(h.row("Step 0.") == line.1 + 2 && !h.app.text().contains("Prompt"), "{}", h.app.text());
            (0..3).for_each(|_| h.app.scroll(30, 10, true));
            assert!(h.find("─ − Compaction ─") == line && !h.app.text().contains("Step 0."), "{}", h.app.text());
            match command {
                true => h.dispatch("session.compaction.toggle"),
                false => h.app.click(line.0, line.1),
            }
            assert_eq!(h.find("─ + Compaction ─"), folded, "{}", h.app.text());
        }
        h.dispatch("session.messages_last_user");
        h.wait("the last prompt on top", || h.row("Prompt") == 2);
        let (x, y) = h.find("─ + Compaction ─");
        h.app.click(x, y);
        h.app.render();
        assert_eq!(h.find("─ − Compaction ─"), (x, y), "{}", h.app.text());
    }
    messages[20] = compaction("msg_99", 99, "Short summary");
    let h = open(24, session(json!({})), messages, Vec::new(), folding("low"));
    h.wait_for("─ + Compaction ─");
    let (x, y) = h.find("─ + Compaction ─");
    h.app.click(x, y);
    h.app.render();
    let screen = h.app.text();
    assert!(screen.contains("Short summary") && !screen.contains("Jump to latest"), "{screen}");
}

/// A reader inside a summary that folds with the settings is left at its line, also when the session shows again later.
/// One at the end stays there, here with only the gap below the summary on the first line.
#[test]
fn a_summary_that_folds_around_the_reader_leaves_its_line_on_top() {
    let mut messages: Vec<Value> = (0..20).map(|index| user(&format!("msg_{index:02}"), index, "Prompt")).collect();
    let summary: String = (0..40).map(|index| format!("Step {index}.\n\n")).collect();
    messages[10] = compaction("msg_10", 10, &summary);
    let fold = |h: &Screen| {
        opencode_tui::dialogs::settings::update(&h.tui, |draft| {
            opencode_tui::dialogs::settings::set_path(draft, &["session", "verbosity"], json!("low"))
        });
    };
    for away in [false, true] {
        let h = open(24, session(json!({})), messages.clone(), Vec::new(), folding("high"));
        h.wait_for("Prompt");
        h.wait("the summary's middle", || {
            h.app.scroll(30, 10, false);
            h.app.text().contains("Step 20.")
        });
        if away {
            h.tui.navigate(Route::Home);
            h.app.render();
        }
        fold(&h);
        if away {
            h.tui.navigate(support::session_route(ID));
        }
        h.wait_for_all(&["─ + Compaction ─", "Jump to latest"]);
        assert_eq!(h.row("─ + Compaction ─"), 1, "{}", h.app.text());
    }
    messages.drain(15..);
    let h = open(24, session(json!({})), messages, Vec::new(), folding("high"));
    let end = h.wait_for("Prompt");
    fold(&h);
    h.app.render();
    assert_eq!(h.app.render().text(), end);
}

#[test]
fn shell_skill_notice_and_switch_messages_render_as_one_line_each() {
    let output: Vec<String> = (1..=15).map(|line| format!("out {line}")).collect();
    let messages = vec![
        json!({
            "id": "msg_1", "type": "shell", "shellID": "shl_1", "command": "seq 15",
            "status": "exited", "exit": 0, "time": { "created": 1000, "completed": 1100 },
            "output": { "output": output.join("\n"), "cursor": 0, "size": 0, "truncated": false },
        }),
        json!({
            "id": "msg_2", "type": "shell", "shellID": "shl_2", "command": "false",
            "status": "exited", "exit": 1, "time": { "created": 1200, "completed": 1300 },
            "output": { "output": "", "cursor": 0, "size": 0, "truncated": false },
        }),
        json!({ "id": "msg_3", "type": "skill", "skill": "skl_1", "name": "rust", "text": "", "time": { "created": 1400 } }),
        json!({ "id": "msg_4", "type": "agent-switched", "agent": "plan", "previous": "build", "time": { "created": 1500 } }),
        json!({ "id": "msg_5", "type": "model-switched", "model": { "providerID": "openai", "id": "gpt-5" }, "time": { "created": 1600 } }),
        json!({ "id": "msg_6", "type": "location-switched", "location": { "directory": "/elsewhere" }, "time": { "created": 1700 } }),
        json!({ "id": "msg_7", "type": "system", "text": "", "time": { "created": 1800 } }),
        json!({
            "id": "msg_8", "type": "synthetic", "text": "", "time": { "created": 1900 },
            "description": "Review   the\ndiff",
            "metadata": { "source": "subagent", "state": "completed", "agent": "explore", "childID": "ses_child" },
        }),
        json!({
            "id": "msg_9", "type": "synthetic", "text": "", "time": { "created": 2000 },
            "description": "ran every test of the workspace twice over, then once more under load, slowly",
            "metadata": { "source": "shell", "state": "completed" },
        }),
    ];
    let h = open(50, session(json!({})), messages, Vec::new(), folding("medium"));
    let screen = h.wait_for("Explore: Review");
    // A long completion summary is cut to the row.
    let finished = screen.lines().find(|line| line.contains("Shell finished")).unwrap_or_default();
    assert!(finished.trim_end().ends_with('…') && !screen.contains("slowly"), "{screen}");
    assert!(screen.contains("┃  $ seq 15"), "{screen}");
    assert!(screen.contains("┃  (8 earlier lines)"), "{screen}");
    assert!(screen.contains("┃  out 15"), "{screen}");
    assert!(!screen.contains("out 8\n"), "{screen}");
    assert!(screen.contains("┃  Command exited with code 1"), "{screen}");
    assert!(screen.contains("   → Skill rust"), "{screen}");
    assert!(screen.contains("   Switched agent from Build to Plan"), "{screen}");
    assert!(screen.contains("   Switched model to openai/gpt-5"), "{screen}");
    assert!(screen.contains("   ↳ Moved to /elsewhere"), "{screen}");
    assert!(screen.contains("   ◈ Instructions updated"), "{screen}");
    assert!(screen.contains("   ✓ Explore: Review   the"), "{screen}");

    h.app.click(10, h.row("$ seq 15"));
    let open = h.wait_for("out 1\n");
    assert!(open.contains("out 6"), "{open}");
    assert!(!open.contains("earlier lines"), "{open}");

    h.app.click(8, h.row("Explore: Review"));
    assert!(h.app.wait_until(WAIT, || matches!(
        &*h.tui.route(),
        Route::Session { id } if id.0 == "ses_child"
    )));
}

#[test]
fn errors_notices_and_retries_follow_the_footer_rules() {
    let failed = |id: &str, created: u64, error: Value| {
        let mut message = assistant(id, created, json!([]));
        message["error"] = error;
        message["time"]["completed"] = json!(created + 100);
        message
    };
    let mut retrying = assistant("msg_6", 6000, json!([]));
    retrying["retry"] = json!({
        "attempt": 2, "at": 1000,
        "error": { "type": "provider", "message": "overloaded" },
    });
    let messages = vec![
        user("msg_1", 1000, "Go"),
        failed("msg_2", 2000, json!({ "type": "provider", "message": "bad request" })),
        json!({
            "id": "msg_3", "type": "idle", "outcome": "failed", "time": { "created": 2500 },
            "error": { "type": "execution", "message": "the runner crashed" },
        }),
        failed(
            "msg_4",
            3000,
            json!({ "type": "provider.free-limit", "message": "free limit", "retryAfterMs": 3_700_000 }),
        ),
        failed(
            "msg_5",
            4000,
            json!({
                "type": "provider.budget-limit", "message": "budget",
                "response": { "body": r#"{"error":{"resetsAt" : "2026-01-15T12:00:00Z","limitName":"weekly"}}"# },
            }),
        ),
        retrying,
    ];
    let h = open(50, session(json!({})), messages, Vec::new(), Info::default());
    let screen = h.wait_for("Retry due");
    assert!(screen.contains("   Error: bad request"), "{screen}");
    assert!(screen.contains("   Error: the runner crashed"), "{screen}");
    // The free limit names no time, as Console jitters its retry-after; a usage limit resets when the refusal names.
    let words = screen.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(words.contains("You've used today's free messages."), "{screen}");
    assert!(!words.contains("reset at"), "{screen}");
    assert!(screen.contains("   Upgrade to OpenCode Go → opencode.ai/go"), "{screen}");
    assert!(screen.contains("   Sign in → /connect → OpenCode · Switch model → /models"), "{screen}");
    let (x, y) = h.find("opencode.ai/go");
    assert_eq!(
        opencode_tui::features::links::link_at(h.app.app(), x, y).as_deref(),
        Some("https://opencode.ai/go?utm_source=opencode-tui&utm_medium=app&utm_campaign=free-limit-notice"),
    );
    // A usage limit is a bordered notice with the model-list key.
    assert!(screen.contains("  ┃ Usage limit reached"), "{screen}");
    assert!(screen.contains("  ┃ Resets "), "{screen}");
    assert!(words.contains("Paid models are paused. Switch to a free model"), "{screen}");
    assert!(screen.contains("   ⚠ Retry due · attempt 2 · overloaded"), "{screen}");
    in_order(&screen, &["bad request", "runner crashed", "free messages", "Usage limit", "Retry due"]);
}

#[test]
fn a_go_limit_notice_names_its_window_and_every_step_console_offers() {
    let failed = |id: &str, created: u64, error: Value| {
        let mut message = assistant(id, created, json!([]));
        message["error"] = error;
        message["time"]["completed"] = json!(created + 100);
        message
    };
    let messages = vec![
        user("msg_1", 1000, "Go"),
        failed(
            "msg_2",
            2000,
            json!({
                "type": "provider.go-limit", "message": "weekly limit reached", "status": 429,
                "response": { "body": r#"{"metadata":{"workspace":"wrk_1","limitName":"weekly","product":"go","resetsAt":"2026-01-15T12:00:00Z","action":{"kind":"extra_usage","url":"https://opencode.ai/console/wrk_1/go"},"secondary":{"kind":"upgrade","url":"https://opencode.ai/upgrade"}}}"# },
            }),
        ),
    ];
    let h = open(40, session(json!({})), messages, Vec::new(), Info::default());
    let screen = h.wait_for("OpenCode Go weekly limit reached");
    // The notice's left border sits between wrapped lines, so take it out before matching across them.
    let words = screen.replace('┃', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(screen.contains("  ┃ OpenCode Go weekly limit reached"), "{screen}");
    assert!(words.contains("Resets "), "{screen}");
    assert!(words.contains("Switch to a free model with"), "{screen}");
    assert!(!screen.contains("An owner or admin"), "{screen}");
    assert!(screen.contains("Turn on Use balance:"), "{screen}");
    assert!(screen.contains("https://opencode.ai/console/wrk_1/go"), "{screen}");
    assert!(screen.contains("Upgrade to Go Plus:"), "{screen}");
    assert!(screen.contains("https://opencode.ai/upgrade"), "{screen}");
}

#[test]
fn go_access_notices_follow_the_reason_and_stay_plain_without_a_step() {
    let failed = |id: &str, created: u64, error: Value| {
        let mut message = assistant(id, created, json!([]));
        message["error"] = error;
        message["time"]["completed"] = json!(created + 100);
        message
    };
    let messages = vec![
        user("msg_1", 1000, "Go"),
        failed(
            "msg_2",
            2000,
            json!({
                "type": "provider.go-access", "message": "refused", "status": 403,
                "response": { "body": r#"{"metadata":{"reason":"ended","product":"go","workspace":"wrk_1","action":{"kind":"renew","url":"https://opencode.ai/console/wrk_1/go"}}}"# },
            }),
        ),
        failed(
            "msg_3",
            3000,
            json!({
                "type": "provider.go-access", "message": "refused", "status": 403,
                "response": { "body": r#"{"metadata":{"reason":"lapsed","product":"go-teams","action":{"kind":"pay","url":"https://opencode.ai/console/wrk_1/go"},"secondary":{"kind":"update_payment","url":"https://opencode.ai/console/wrk_1/billing"}}}"# },
            }),
        ),
        failed(
            "msg_4",
            4000,
            json!({
                "type": "provider.go-access", "message": "refused", "status": 403,
                "response": { "body": r#"{"metadata":{"reason":"paused","product":"go","workspace":"wrk_1","resumesAt":"2026-01-15T12:00:00Z","action":{"kind":"resume","url":"https://opencode.ai/console/wrk_1/go"}}}"# },
            }),
        ),
        failed(
            "msg_5",
            5000,
            json!({
                "type": "provider.go-access", "message": "Access ended without a step", "status": 403,
                "response": { "body": r#"{"metadata":{"reason":"ended","product":"go"}}"# },
            }),
        ),
    ];
    let h = open(80, session(json!({})), messages, Vec::new(), Info::default());
    let screen = h.wait_for("Access ended without a step");
    let words = screen.replace('┃', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    // Ended: what is unchanged, and the step that brings Go back.
    assert!(screen.contains("  ┃ OpenCode Go has ended"), "{screen}");
    assert!(words.contains("Your sessions and settings are unchanged. Switch to a free model with"), "{screen}");
    assert!(screen.contains("Renew Go:"), "{screen}");
    // Lapsed: Go Teams' next month, and the primary step that says how it comes back.
    assert!(screen.contains("  ┃ OpenCode Go Teams is waiting for its renewal"), "{screen}");
    assert!(
        words.contains("Go Teams comes back as soon as next month is paid. Switch to a free model with"),
        "{screen}"
    );
    assert!(screen.contains("Pay for next month:"), "{screen}");
    assert!(screen.contains("Update payment method:"), "{screen}");
    assert!(screen.contains("https://opencode.ai/console/wrk_1/billing"), "{screen}");
    // Paused: when it resumes on its own.
    assert!(screen.contains("  ┃ OpenCode Go is paused until "), "{screen}");
    assert!(words.contains("It resumes on its own then. Switch to a free model with"), "{screen}");
    assert!(screen.contains("Resume Go:"), "{screen}");
    // No step offered: the plain error line, since Console says only what a member could do.
    assert!(screen.contains("   Error: Access ended without a step"), "{screen}");
}

#[test]
fn a_402_from_another_provider_stays_a_plain_error() {
    let mut message = assistant("msg_2", 2000, json!([]));
    message["error"] = json!({
        "type": "provider", "message": "payment required", "status": 402,
        "response": { "body": r#"{"metadata":{"source":"balance","workspace":"wrk_1","action":{"kind":"add_balance","url":"https://opencode.ai/console/wrk_1/usage"}}}"# },
    });
    message["time"]["completed"] = json!(2100);
    let h = open(40, session(json!({})), vec![user("msg_1", 1000, "Go"), message], Vec::new(), Info::default());
    let screen = h.wait_for("Error: payment required");
    assert!(screen.contains("   Error: payment required"), "{screen}");
    assert!(!screen.contains("Your balance is empty"), "{screen}");
    assert!(!screen.contains("Add balance"), "{screen}");
}

#[test]
fn console_402_and_go_limit_fallbacks_mention_balance() {
    let failed = |id: &str, created: u64, error: Value| {
        support::merge(
            assistant(id, created, json!([])),
            json!({ "model": { "providerID": "opencode", "id": "paid" }, "error": error, "time": { "created": created, "completed": created + 1 } }),
        )
    };
    let go = failed(
        "msg_2",
        2,
        json!({ "type": "provider.go-limit", "message": "limit", "status": 429, "response": { "body": r#"{"error":{"limitName":"5 hour"}}"# } }),
    );
    let pay = failed("msg_3", 4, json!({ "type": "provider.error", "message": "Payment required", "status": 402 }));
    let ses =
        support::merge(support::catalog_session(), json!({ "model": { "providerID": "opencode", "id": "paid" } }));
    let limits = json!({ "workspace": { "id": "wrk_1", "name": "Acme", "usageURL": "https://opencode.ai/wrk_1/activity/overview" }, "budgets": [] });
    let provider = json!([{ "id": "opencode", "integrationID": "opencode", "name": "OpenCode", "activation": "auto", "package": "opencode" }]);
    let h = crate::prompt::Setup::serving(
        crate::prompt::session_route(),
        vec![
            ("/api/session", json!({ "data": [ses.clone()], "cursor": {} })),
            ("/api/session/ses_a", json!({ "data": ses })),
            ("/api/session/ses_a/message", json!({ "data": [pay, go, user("msg_1", 1, "Go")], "cursor": {} })),
            ("/api/provider", support::list("/project", provider)),
            ("/api/model", support::list("/project", json!([support::model("opencode", "paid", "Paid")]))),
            ("/api/experimental/usage/limits", support::list("/project", limits)),
        ],
        110,
    );
    h.app.resize(110, 40);
    let screen = h.wait_for("Acme is out of balance");
    let words = screen.replace('┃', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(words.contains("OpenCode Go 5-hour usage limit reached"), "{screen}");
    assert!(words.contains("Or turn on Use balance on your Go page to keep going now:"), "{screen}");
    assert!(words.contains("adds balance in OpenCode Console. Switch to a free model with"), "{screen}");
    assert!(words.contains("Add balance in OpenCode Console: https://opencode.ai/console"), "{screen}");
    opencode_tui::dialogs::usage::show(&h.tui.local);
    let usage = h.wait_for("No limits apply to your models");
    assert!(usage.contains("runs out of balance."), "{usage}");
}

#[test]
fn the_revert_banner_counts_reverted_prompts_and_a_click_clears_it() {
    let messages = vec![
        user("msg_1", 1000, "Keep this"),
        user("msg_2", 2000, "Undo this"),
        assistant("msg_3", 3000, json!([{ "type": "text", "text": "Edited the file" }])),
        user("msg_4", 4000, "And this"),
    ];
    let revert = json!({ "revert": {
        "messageID": "msg_2",
        "files": [
            { "file": "src/parser.rs", "patch": "", "additions": 4, "deletions": 2, "status": "modified" },
            { "file": "src/new.rs", "patch": "", "additions": 10, "deletions": 0, "status": "added" },
        ],
    }});
    let h = open(30, session(revert), messages, Vec::new(), Info::default());
    // Wait for messages as well as the session before checking the revert count.
    let screen = h.wait_for("┃  2 messages reverted");
    assert!(screen.contains("┃  M src/parser.rs +4 -2"), "{screen}");
    assert!(screen.contains("┃  A src/new.rs +10"), "{screen}");
    assert!(screen.contains("or /redo to restore"), "{screen}");
    assert!(screen.contains("Keep this"), "{screen}");
    assert!(!screen.contains("Undo this"), "{screen}");

    h.app.click(10, h.row("messages reverted"));
    assert!(
        h.app.wait_until(WAIT, || { support::lines(&h.log).contains(&format!("DELETE /api/session/{ID}/revert")) })
    );
}

#[test]
fn a_staged_revert_at_a_queued_prompt_keeps_the_reply_delivered_before_it() {
    // msg_3 was queued during the first turn, so it keeps an ID older than msg_4, the reply delivered ahead of it.
    let messages = vec![
        user("msg_1", 1000, "First prompt"),
        assistant("msg_2", 2000, json!([{ "type": "text", "text": "Ran a command" }])),
        assistant("msg_4", 4000, json!([{ "type": "text", "text": "First answer" }])),
        user("msg_3", 4500, "Queued prompt"),
        assistant("msg_5", 5000, json!([{ "type": "text", "text": "Queued answer" }])),
    ];
    let h = open(30, session(json!({ "revert": { "messageID": "msg_3" } })), messages, Vec::new(), Info::default());
    let screen = h.wait_for("┃  1 message reverted");
    assert!(screen.contains("First answer"), "{screen}");
    assert!(!screen.contains("Queued prompt"), "{screen}");
    assert!(!screen.contains("Queued answer"), "{screen}");
}
#[test]
fn a_theme_switch_restyles_these_rows_in_place() {
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
    let image = |name: &str, data: &str| json!({ "data": data, "mime": "image/png", "name": name, "source": { "type": "inline" } });
    let mut pictures = user("msg_00", 500, "Look at these");
    pictures["files"] =
        json!([image("a.png", png), image("b.png", "bm90IGFuIGltYWdl"), image("c.png", png), image("d.png", png)]);
    let output: Vec<String> = (1..=15).map(|line| format!("out {line}")).collect();
    let failed = |id: &str, created: u64, error: Value| {
        let mut message = assistant(id, created, json!([]));
        message["error"] = error;
        message["time"]["completed"] = json!(created + 100);
        message
    };
    let messages = vec![
        pictures,
        json!({
            "id": "msg_01", "type": "compaction", "status": "completed", "reason": "manual",
            "summary": "The user asked about **parsing**.", "time": { "created": 1000 },
            "tokens": { "input": 1200, "output": 300, "reasoning": 0, "cache": { "read": 50, "write": 0 } },
        }),
        json!({
            "id": "msg_02", "type": "compaction", "status": "failed", "reason": "manual",
            "error": { "type": "provider", "message": "context too large" }, "time": { "created": 1100 },
        }),
        json!({
            "id": "msg_03", "type": "shell", "shellID": "shl_1", "command": "seq 15",
            "status": "exited", "exit": 1, "time": { "created": 1200, "completed": 1300 },
            "output": { "output": output.join("\n"), "cursor": 0, "size": 0, "truncated": false },
        }),
        json!({ "id": "msg_04", "type": "skill", "skill": "skl_1", "name": "rust", "text": "", "time": { "created": 1400 } }),
        json!({ "id": "msg_05", "type": "agent-switched", "agent": "plan", "previous": "build", "time": { "created": 1500 } }),
        json!({ "id": "msg_06", "type": "location-switched", "location": { "directory": "/elsewhere" }, "time": { "created": 1600 } }),
        json!({
            "id": "msg_07", "type": "synthetic", "text": "", "time": { "created": 1700 },
            "description": "Review the diff",
            "metadata": { "source": "subagent", "state": "completed", "agent": "explore", "childID": "ses_child" },
        }),
        user("msg_08", 1800, "Go"),
        failed("msg_09", 2000, json!({ "type": "provider", "message": "bad request" })),
        json!({
            "id": "msg_10", "type": "idle", "outcome": "failed", "time": { "created": 2500 },
            "error": { "type": "execution", "message": "the runner crashed" },
        }),
        failed("msg_11", 3000, json!({ "type": "provider.free-limit", "message": "free limit" })),
        failed("msg_12", 4000, json!({ "type": "provider.budget-limit", "message": "budget" })),
        user("msg_13", 5000, "Build it"),
        assistant(
            "msg_14",
            6000,
            json!([{
                "type": "tool", "id": "call_1", "name": "bash",
                "state": { "status": "running", "input": { "command": "make" }, "metadata": {} },
                "time": { "created": 6000, "ran": 6000 },
            }]),
        ),
        user("msg_15", 7000, "Undo this"),
    ];
    let inbox = vec![json!({
        "id": "msg_99", "type": "compaction", "sessionID": ID, "time": { "created": 8000 },
        "payload": {}, "delivery": "queue",
    })];
    let revert = json!({ "revert": {
        "messageID": "msg_15",
        "files": [{ "file": "src/parser.rs", "patch": "", "additions": 4, "deletions": 2, "status": "modified" }],
    }});
    let on = Info { session: Some(Session { image_preview: Some(true), ..Session::default() }), ..Info::default() };
    support::assert_restyles_in_place(
        || open(160, session(revert.clone()), messages.clone(), inbox.clone(), on.clone()),
        |h| {
            h.wait_for_all(&["$ seq 15", "Compaction queued", "1 message reverted", "+1 more", "to the background"]);
            h.app.click(10, h.row("$ seq 15"));
            let (x, y) = h.find("+ Compaction");
            h.app.click(x, y);
        },
        |screen| screen.contains("out 1\n") && screen.contains("Usage limit reached") && screen.contains("parsing"),
    );
}

/// Switch themes between a store update and its next UI flush.
#[test]
fn a_theme_switch_before_the_sync_restyles_against_the_messages_the_store_holds() {
    let messages = vec![
        user("msg_1", 1000, "Keep this"),
        assistant("msg_2", 2000, json!([{ "type": "text", "text": "Edited the file" }])),
        user("msg_3", 3000, "Undo this"),
    ];
    let h = open(30, session(json!({})), messages, Vec::new(), Info::default());
    h.wait_for("Undo this");
    h.apply("session.revert.staged", 1, json!({ "sessionID": ID, "revert": { "messageID": "msg_3" } }));
    assert!(h.tui.theme.borrow_mut().set("tokyonight"));
    h.tui.theme_changed();
    // The restyle shows the banner at once; the rows follow at the sync.
    h.wait("the reverted rows", || {
        let screen = h.app.text();
        screen.contains("1 message reverted") && !screen.contains("Undo this")
    });
}

#[test]
fn a_long_running_shell_call_shows_the_background_hint() {
    let messages = vec![
        user("msg_1", 1000, "Build it"),
        assistant(
            "msg_2",
            2000,
            json!([{
                "type": "tool", "id": "call_0", "name": "execute",
                "state": { "status": "running", "input": { "code": "return 1" }, "metadata": {} },
                "time": { "created": 2000, "ran": 2000 },
            }, {
                "type": "tool", "id": "call_1", "name": "bash",
                "state": { "status": "running", "input": { "command": "make" }, "metadata": {} },
                "time": { "created": 2000, "ran": 2000 },
            }, {
                "type": "tool", "id": "call_2", "name": "execute",
                "state": { "status": "running", "input": { "code": "return 2" }, "metadata": { "background": true } },
                "time": { "created": 2000, "ran": 2000 },
            }]),
        ),
    ];
    let h = open(30, session(json!({})), messages, Vec::new(), Info::default());
    let screen = h.wait_for("to move running work to the background");
    assert!(screen.contains("   Press ctrl+b to move running work to the background"), "{screen}");
    // A script running as a job can move too; one that isn't a job can't.
    for id in ["call_1", "call_2"] {
        assert!(h.app.text().contains("to move running work to the background"));
        h.apply(
            "session.tool.success",
            1,
            json!({
                "sessionID": ID, "assistantMessageID": "msg_2", "id": id,
                "executed": true, "content": [{ "type": "text", "text": "done" }],
            }),
        );
    }
    assert!(h.app.wait_until(WAIT, || { !h.app.text().contains("background") }));
}

/// A transcript whose last turn runs a shell, after `filler` prompts, mounted with the app's own options: a click moves
/// no focus, so the prompt keeps it for `session.background`.
fn hinted(session: Value, filler: usize) -> Screen {
    let tool = json!({
        "type": "tool", "id": "call_1", "name": "bash", "time": { "created": 2000, "ran": 2000 },
        "state": { "status": "running", "input": { "command": "make" }, "metadata": {} },
    });
    let mut messages: Vec<Value> =
        (0..filler).map(|n| user(&format!("msg_0{n:02}"), 100 + n as u64, "Earlier")).collect();
    messages.extend([user("msg_1", 1000, "Build it"), assistant("msg_2", 2000, json!([tool]))]);
    let fake = fake(session, messages, Vec::new());
    let log = fake.log();
    let deps = Deps {
        config: support::config(Info { animations: Some(false), ..Info::default() }),
        route: Route::Session { id: SessionID(ID.into()) },
        ..support::deps(Arc::new(fake))
    };
    let options = opentui::AppOptions { capture_stderr: false, ..opencode_tui::app::options() };
    let harness = support::mount_on(TestApp::with_options(80, 30, options), deps, opencode_tui::Args::default());
    harness.wait_for_all(&["Messages", "Press ctrl+b"]);
    Screen { harness, log }
}

impl Screen {
    fn running(&self) {
        self.tui.data.set_status(&SessionID(ID.into()), opencode_store::SessionStatus::Running);
        self.wait_for("esc interrupt");
    }

    fn posts(&self) -> usize {
        let path = format!("/api/session/{ID}/background");
        self.log.lock().unwrap().iter().filter(|seen| seen.path == path).count()
    }

    /// Counts `session.background`'s dispatches, ahead of the commands that run it.
    fn dispatches(&self) -> (Rc<Cell<u32>>, opentui::keymap::Disposer) {
        let count = Rc::new(Cell::new(0));
        let counted = count.clone();
        // No key of its own: it counts what the session's bindings and the hint dispatch.
        let spy = TuiCommand::new("session.background", move |_, _| {
            counted.set(counted.get() + 1);
            false
        })
        .bind(Bind::Off);
        (count, self.tui.keymap.layer(KeymapLayer::global(vec![spy]).priority(10)).unwrap())
    }
}

#[test]
fn a_click_on_the_background_hint_moves_the_running_work() {
    let h = hinted(session(json!({})), 0);
    h.running();
    let (x, y) = h.find("Press ctrl+b");
    h.app.hover(x + 10, y);
    assert_eq!(h.app.mouse_pointer(), opentui::prelude::MousePointer::POINTER);
    h.app.click(x + 10, y);
    h.wait("the click moved nothing", || h.posts() == 1);
}

/// TS's prompt command keeps the key while a completion shows (`auto()?.visible`).
#[test]
fn a_click_on_the_background_hint_waits_for_an_open_completion() {
    let h = hinted(session(json!({})), 0);
    h.running();
    h.app.type_text("/");
    h.wait_for("/compact");
    let (x, y) = h.find("Press ctrl+b");
    h.app.click(x + 10, y);
    h.app.press("escape");
    h.wait_gone("/compact");
    assert_eq!(h.posts(), 0, "a click with the completion open moved the work");
    h.app.advance(std::time::Duration::from_millis(600));
    h.app.click(x + 10, y);
    h.wait("the click moved nothing", || h.posts() == 1);
    assert_eq!(h.posts(), 1);
}

/// A read-only child has no prompt; the session route's command moves the work (TS's route `session.background`).
#[test]
fn a_click_on_the_background_hint_of_a_read_only_child_moves_the_work() {
    let h = hinted(session(json!({ "parentID": "ses_parent" })), 0);
    // Running, so the prompt's command would take the click if it stayed enabled without its prompt.
    h.tui.data.set_status(&SessionID(ID.into()), opencode_store::SessionStatus::Running);
    h.wait_for("⠋");
    let (x, y) = h.find("Press ctrl+b");
    assert!(!h.textarea().is_shown(), "the child shows a prompt:\n{}", h.app.text());
    h.app.click(x + 10, y);
    h.wait("the click moved nothing", || h.posts() == 1);
}

/// Ctrl+B in a session is `session.background` even while idle, as in TS (recorded: `abc`, Ctrl+B, `X` leaves
/// `abcX` and posts); an open completion takes the base bindings away, so it moves the cursor (`/co` → `/cYo`).
#[test]
fn ctrl_b_moves_the_work_but_not_past_an_open_completion() {
    let h = hinted(session(json!({})), 0);
    let (dispatched, _spy) = h.dispatches();
    h.app.type_text("abc");
    h.app.press("ctrl+b");
    h.app.type_text("X");
    assert_eq!(h.textarea().text(), "abcX");
    assert_eq!(dispatched.get(), 1);
    h.wait("Ctrl+B moved nothing", || h.posts() == 1);
    h.textarea().set_text("");
    h.app.type_text("/co");
    h.wait_for("/compact");
    h.app.press("ctrl+b");
    h.app.type_text("Y");
    assert_eq!(h.textarea().text(), "/cYo");
    assert_eq!(dispatched.get(), 1, "Ctrl+B with the completion open ran session.background");
}

/// A release after the wheel moved the hint away from the pressed cell is no click on it.
#[test]
fn a_click_on_the_background_hint_needs_the_release_on_the_hint() {
    let h = hinted(session(json!({})), 20);
    h.running();
    let (dispatched, _spy) = h.dispatches();
    let (x, y) = h.find("Press ctrl+b");
    h.app.event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        x: x + 10,
        y,
        modifiers: Modifiers::NONE,
    }));
    h.app.scroll(x + 10, y, false);
    let row = h.app.text().lines().position(|line| line.contains("Press ctrl+b"));
    assert_ne!(row, Some(y as usize), "the wheel did not move the hint:\n{}", h.app.text());
    h.app.mouse(MouseEventKind::Up(MouseButton::Left), x + 10, y);
    assert_eq!(dispatched.get(), 0, "a release off the hint ran session.background");
    // Back at the bottom, the same cell is a click on the hint again.
    h.app.scroll(x + 10, y, true);
    h.wait("the wheel did not bring the hint back", || {
        h.app.text().lines().nth(y as usize).is_some_and(|line| line.contains("Press ctrl+b"))
    });
    h.app.advance(std::time::Duration::from_millis(600));
    h.app.click(x + 10, y);
    assert_eq!(dispatched.get(), 1);
}

#[test]
fn image_previews_show_three_and_count_the_rest() {
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
    let image = |name: &str, data: &str| json!({ "data": data, "mime": "image/png", "name": name, "source": { "type": "inline" } });
    let mut message = user("msg_1", 1000, "Look at these");
    message["files"] =
        json!([image("a.png", png), image("b.png", "bm90IGFuIGltYWdl"), image("c.png", png), image("d.png", png),]);
    let on = Info { session: Some(Session { image_preview: Some(true), ..Session::default() }), ..Info::default() };
    let h = open(24, session(json!({})), vec![message.clone()], Vec::new(), on);
    let screen = h.wait_for("+1 more");
    assert!(screen.contains("No preview"), "{screen}");
    in_order(&screen, &["No preview", "+1 more", "Look at these"]);

    // Off by default: only the chips.
    let h = open(24, session(json!({})), vec![message], Vec::new(), Info::default());
    let screen = h.wait_for("Look at these");
    assert!(!screen.contains("more"), "{screen}");
    assert!(screen.contains("file  a.png"), "{screen}");
}

// #63577: with previews off the store keeps no tool-result image bytes; turning previews on reads them back.
#[test]
fn tool_result_images_are_dropped_while_previews_are_off_and_restored_when_turned_on() {
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
    let uri = format!("data:image/png;base64,{png}");
    let shot = |name: &str| json!({ "type": "file", "uri": uri, "mime": "image/png", "name": name });
    let tool = json!({
        "type": "tool", "id": "call_1", "name": "screenshot", "time": { "created": 2000, "ran": 2000 },
        "state": { "status": "completed", "input": {}, "content": [shot("a.png"), shot("b.png"), shot("c.png"), shot("d.png")] },
    });
    let messages = vec![user("msg_1", 1000, "Take screenshots"), assistant("msg_2", 2000, json!([tool]))];
    let verbose = Session { verbosity: Some(Verbosity::High), ..Session::default() };
    let h = open(30, session(json!({})), messages, Vec::new(), Info { session: Some(verbose), ..Info::default() });
    h.wait_for("Take screenshots");
    let stored = || {
        h.tui.data.read(|state| {
            let message = serde_json::to_value(state.message(&opencode_api::generated::SessionID(ID.into()), "msg_2"));
            message.unwrap()["content"][0]["state"]["content"][0]["uri"].as_str().unwrap_or_default().to_owned()
        })
    };
    assert_eq!(stored(), "data:image/png;base64,");
    assert!(!h.app.text().contains("more"), "{}", h.app.text());

    opencode_tui::dialogs::settings::update(&h.tui, |draft| {
        opencode_tui::dialogs::settings::set_path(draft, &["session", "image_preview"], json!(true))
    });
    let screen = h.wait_for("+1 more");
    assert_eq!(stored(), uri);
    assert!(!screen.contains("No preview"), "{screen}");
}

#[test]
fn a_live_free_limit_stop_restores_the_prompt_and_offers_go() {
    let messages = vec![user("msg_1", 1000, "Write the tests"), assistant("msg_2", 2000, json!([]))];
    let h = open(30, session(json!({})), messages, Vec::new(), Info::default());
    h.wait_for("Write the tests");
    h.apply(
        "session.step.failed",
        1,
        json!({
            "sessionID": ID, "assistantMessageID": "msg_2",
            "error": { "type": "provider.free-limit", "message": "free limit", "retryAfterMs": 3_700_000 },
        }),
    );
    let screen = h.wait_for("Free limit reached");
    assert!(screen.contains("You've used today's free messages."), "{screen}");
    assert!(!screen.contains("Resets at"), "{screen}");
    let prompt = h.tui.textarea.borrow().clone().expect("the prompt is focused");
    assert_eq!(prompt.text(), "Write the tests");
}

#[test]
fn a_wrapped_url_in_a_prompt_opens_in_full_from_any_row_without_the_message_dialog() {
    let capture = opencode_tui::features::links::testing::capture();
    let url =
        "https://example.com/some/really/long/path/segment/that/keeps/going/and/going/index.html?query=value&other=1";
    let messages = vec![user("msg_1", 1000, &format!("Read {url}. Then reply"))];
    let h = open(30, session(json!({})), messages, Vec::new(), Info::default());
    let screen = h.wait_for("Then reply");
    let (head, tail) = (h.row("https://example"), h.row("other=1"));
    assert!(tail > head, "{screen}");
    let column = |row: u16, text: &str| {
        let line = screen.lines().nth(usize::from(row)).unwrap();
        line[..line.find(text).unwrap()].chars().count() as u16
    };
    let link = |x: u16, y: u16| opencode_tui::features::links::link_at(h.app.app(), x, y);
    assert_eq!(link(column(head, "https://example"), head).as_deref(), Some(url));
    assert_eq!(link(column(tail, "other=1"), tail).as_deref(), Some(url));
    // Punctuation after the URL is plain text.
    assert_eq!(link(column(tail, ". Then"), tail), None);

    h.app.click(column(tail, "other=1"), tail);
    assert_eq!(*capture.0.opened.borrow(), [url]);
    assert!(!h.tui.dialogs.is_open(), "{}", h.app.text());

    h.app.advance(std::time::Duration::from_millis(600));
    h.app.click(column(tail, "Then reply") + 2, tail);
    assert!(h.tui.dialogs.is_open(), "{}", h.app.text());
    assert_eq!(capture.0.opened.borrow().len(), 1);
}

/// An open group's rows follow its calls in order as one comes, changes in
/// place, waits on a permission request after the group, and comes back to its place (`GroupView::children`).
#[test]
fn an_open_groups_rows_follow_its_calls_in_place() {
    let read = |id: &str, path: &str| {
        json!({
            "type": "tool", "id": id, "name": "read", "time": { "created": 2000, "ran": 2000 },
            "state": { "status": "completed", "input": { "path": path }, "content": [] },
        })
    };
    let reads = json!([read("call_a", "/project/alpha.rs"), read("call_b", "/project/beta.rs")]);
    let messages = vec![user("msg_1", 1000, "Look"), assistant("msg_2", 2000, reads)];
    let h = open(30, session(json!({})), messages, Vec::new(), folding("high"));
    h.wait_for("Exploring: 2 reads");
    h.leader("d");
    in_order(&h.wait_for("beta.rs"), &["alpha.rs", "beta.rs"]);
    let call = |seq: u64, kind: &str, data: Value| {
        h.apply(
            kind,
            seq,
            support::merge(json!({ "sessionID": ID, "assistantMessageID": "msg_2", "id": "call_c" }), data),
        );
    };
    call(1, "session.tool.input.started", json!({ "name": "read" }));
    call(2, "session.tool.called", json!({ "input": { "path": "/project/gamma.rs" }, "executed": true }));
    in_order(&h.wait_for("gamma.rs"), &["alpha.rs", "beta.rs", "gamma.rs"]);
    call(
        3,
        "session.tool.success",
        json!({ "executed": true, "content": [{ "type": "text", "text": "fn main() {}" }] }),
    );
    h.app.render();
    in_order(&h.app.text(), &["alpha.rs", "beta.rs", "gamma.rs"]);

    let event = |value: Value| h.tui.data.apply(vec![serde_json::from_value::<V2Event>(value).unwrap()]);
    event(json!({
        "id": "evt_ask", "created": 10, "type": "permission.asked",
        "data": {
            "id": "per_1", "sessionID": ID, "action": "read", "resources": ["*"], "save": [],
            "source": { "type": "tool", "messageID": "msg_2", "id": "call_a" },
        },
    }));
    let waits = |screen: &str| screen.find("gamma.rs") < screen.find("alpha.rs");
    assert!(h.app.wait_until(WAIT, || waits(&h.app.text())), "{}", h.app.text());
    in_order(&h.app.text(), &["beta.rs", "gamma.rs", "alpha.rs"]);
    event(json!({
        "id": "evt_reply", "created": 11, "type": "permission.replied",
        "data": { "sessionID": ID, "requestID": "per_1", "reply": "once" },
    }));
    assert!(h.app.wait_until(WAIT, || !waits(&h.app.text())), "{}", h.app.text());
    in_order(&h.app.text(), &["alpha.rs", "beta.rs", "gamma.rs"]);
}

#[test]
fn side_thread_notice_hides_copied_history_and_stops_paging() {
    use opencode_tui::routes::session::messages::list::{has_more_history, side_thread_notice_index};
    let page = vec![
        user("msg_4", 4, "Own question"),
        json!({ "id": "msg_3", "type": "synthetic", "text": "<side-thread/>", "description": "/btw side thread", "metadata": { "notice": "side-thread" }, "time": { "created": 3 } }),
        json!({ "id": "msg_2", "type": "synthetic", "text": "Note", "description": "copied note", "time": { "created": 2 } }),
        user("msg_1", 1, "Copied earlier"),
    ];
    let pending = json!([{
        "id": "msg_5", "sessionID": ID, "type": "synthetic", "delivery": "steer", "time": { "created": 5 },
        "payload": { "text": "<side-thread/>", "description": "pending notice", "metadata": { "notice": "side-thread" } },
    }]);
    let fake = Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
        ("GET", "/api/session/ses_m") => (200, json!({ "data": session(json!({})) })),
        ("GET", "/api/session/ses_m/message") => (200, json!({ "data": page, "cursor": { "next": "older" } })),
        ("GET", "/api/session/ses_m/inbox") => (200, json!({ "data": pending })),
        _ => support::not_found(),
    });
    let log = fake.log();
    let deps = Deps {
        config: support::config(Info { animations: Some(false), ..Info::default() }),
        route: Route::Session { id: SessionID(ID.into()) },
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 30, deps);
    h.wait_for("Own question");
    assert!(h.app.wait_until(WAIT, || h.tui.data.read(|s| !s.pending(&SessionID(ID.into())).is_empty())));
    let screen = h.app.render().text();
    for hidden in ["Copied earlier", "copied note", "/btw side thread", "pending notice"] {
        assert!(!screen.contains(hidden), "leaked {hidden}:\n{screen}");
    }
    let sid = SessionID(ID.into());
    assert!(h.tui.data.read(|s| {
        side_thread_notice_index(s.messages(&sid)) == Some(2) && s.has_more_messages(&sid) && !has_more_history(s, &sid)
    }));
    assert_eq!(log.lock().unwrap().iter().filter(|r| r.path == "/api/session/ses_m/message").count(), 1);
}
