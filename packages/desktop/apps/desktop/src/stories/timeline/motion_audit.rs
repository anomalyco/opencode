//! The storybook's Timeline motion audit story (Timeline › Motion audit): one continuous session,
//! then eleven agent runs that stress how the timeline's tail moves, each played on the fixture
//! session from its rest, with Smooth timeline on and off ("plain"). Recorded headless with
//! `--playground 'Timeline/Motion audit' --variant NAME --video out.mp4 --trace out.jsonl --trace-all`.
//!
//! 0. Continuous session: one uninterrupted ~32 s session through every transition below in a
//!    natural order, never starting over: thoughts and shells rolling Ran 1, 2, 3 commands, a
//!    background subagent coming back, prose and a code block ending the turn, a follow-up, a
//!    steer that lands as its shell returns, a retry that clears, and a Stop mid-shell.
//! 1. Subagent completion: a background subagent comes back while a blocking shell call runs,
//!    waits under Working, and the step boundary delivers it into the transcript.
//! 2. Steer crossing Working: a steer waits under Working while a step finishes, then lands.
//! 3. Updates and tools: commentary, shell calls that fold into one group, and a report.
//! 4. Streaming and lane: words stream over Working, then a thought, then a long shell call
//!    with Move to background, which returns.
//! 5. Queued handoff: the turn ends with a queued prompt waiting, which starts the next.
//! 6. Stop: a run is stopped mid-stream while a tool runs.
//! 7. Subagent burst: three subagents come back back to back while the parent streams and runs
//!    a shell command.
//! 8. Thinking to tool group: an empty thought, a streaming thought and a trailing thought each
//!    become the tool group beside them.
//! 9. Turn actions step and turn end: two steps end a turn with a code footer, then a follow-up
//!    prompt ends its turn with a prose footer.
//! 10. Empty text: empty text parts around a tool call, then a fenced TypeScript block.
//! 11. Retry and interrupted: a retry countdown that clears, an aborted step's divider, and a
//!     step that fails with an error row.

use rune::{Play, TextEdit};
use serde_json::{Value, json};

use crate::App;
use crate::stories::{Story, Trigger, replay, sid};

const KEYS: &[Trigger] = &[replay(open)];

pub const VARIANTS: &[(&str, usize)] = &[
    ("Continuous session", 0), ("Continuous session, plain", 1),
    ("Subagent completion", 2), ("Subagent completion, plain", 3),
    ("Steer crossing Working", 4), ("Steer crossing Working, plain", 5),
    ("Updates and tools", 6), ("Updates and tools, plain", 7),
    ("Streaming and lane", 8), ("Streaming and lane, plain", 9),
    ("Queued handoff", 10), ("Queued handoff, plain", 11),
    ("Stop", 12), ("Stop, plain", 13),
    ("Subagent burst", 14), ("Subagent burst, plain", 15),
    ("Thinking to tool group", 16), ("Thinking to tool group, plain", 17),
    ("Turn actions step and turn end", 18), ("Turn actions step and turn end, plain", 19),
    ("Empty text", 20), ("Empty text, plain", 21),
    ("Retry and interrupted", 22), ("Retry and interrupted, plain", 23),
    ("User sends & queue", 24), ("User sends & queue, plain", 25),
    ("Big prompts & Pending", 26),
    ("Large transcript transitions", 28),
];

type Ev = (f64, &'static str, Value);

const M: [&str; 4] = ["msg_zzzzaudit_a", "msg_zzzzaudit_b", "msg_zzzzaudit_c", "msg_zzzzaudit_d"];

fn on(id: &str, more: Value) -> Value {
    let mut d = json!({ "assistantMessageID": id });
    if let (Some(dst), Some(src)) = (d.as_object_mut(), more.as_object()) {
        dst.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    d
}

fn begin(v: &mut Vec<Ev>, m: &str, at: f64) {
    v.push((at, "session.step.started", on(m, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
}

fn end(v: &mut Vec<Ev>, m: &str, at: f64, finish: &str) {
    v.push((at, "session.step.ended", on(m, json!({ "finish": finish }))));
}

fn done(v: &mut Vec<Ev>, m: &str, at: f64) {
    end(v, m, at, "stop");
    v.push((at, "session.execution.succeeded", json!({})));
}

/// A shell call in step `m` from `at` that returns after `dur` seconds.
fn shell(v: &mut Vec<Ev>, m: &str, call: &str, cmd: &str, at: f64, dur: f64) {
    let tool = json!({ "id": call, "name": "shell", "input": { "command": cmd } });
    v.push((at, "session.tool.input.started", on(m, tool.clone())));
    v.push((at + 0.02, "session.tool.called", on(m, tool.clone())));
    v.push((at + dur, "session.tool.success", on(m, tool)));
}

/// A background subagent started from step `m`.
fn spawn(v: &mut Vec<Ev>, m: &str, call: &str, what: &str, at: f64) {
    let input = json!({ "agent": "general", "description": what, "prompt": what, "background": true });
    let tool = json!({ "id": call, "name": "subagent", "input": input });
    v.push((at, "session.tool.called", on(m, tool.clone())));
    let mut ok = tool;
    ok["metadata"] = json!({ "sessionID": format!("ses_zzzzaudit_{call}"), "status": "running" });
    v.push((at + 0.1, "session.tool.success", on(m, ok)));
}

/// Words streamed into step `m` from `at`, one every `every` seconds; returns when they end.
fn words(v: &mut Vec<Ev>, m: &str, text: &'static str, at: f64, every: f64) -> f64 {
    let t = para(v, m, 0, text, at, every);
    v.push((t, "session.text.ended", on(m, json!({ "ordinal": 0, "text": text }))));
    t
}

fn think(v: &mut Vec<Ev>, m: &str, text: &str, at: f64, dur: f64) {
    v.push((at, "session.reasoning.started", on(m, json!({ "ordinal": 0 }))));
    v.push((at + 0.05, "session.reasoning.delta", on(m, json!({ "ordinal": 0, "delta": text }))));
    v.push((at + dur, "session.reasoning.ended", on(m, json!({ "ordinal": 0 }))));
}

/// Words streamed into step `m`'s text part `ordinal` from `at`, one every `every`; returns
/// when they end, leaving the part open for more (a code block, say).
fn para(v: &mut Vec<Ev>, m: &str, ordinal: usize, text: &'static str, at: f64, every: f64) -> f64 {
    v.push((at, "session.text.started", on(m, json!({ "ordinal": ordinal }))));
    let mut t = at + 0.05;
    for w in text.split_inclusive(' ') {
        v.push((t, "session.text.delta", on(m, json!({ "ordinal": ordinal, "delta": w }))));
        t += every;
    }
    t
}

/// A thought streamed into step `m` from `at`, one word every `every` seconds; returns when
/// it ends.
fn think_words(v: &mut Vec<Ev>, m: &str, ordinal: usize, text: &'static str, at: f64, every: f64) -> f64 {
    v.push((at, "session.reasoning.started", on(m, json!({ "ordinal": ordinal }))));
    let mut t = at + 0.04;
    for w in text.split_inclusive(' ') {
        v.push((t, "session.reasoning.delta", on(m, json!({ "ordinal": ordinal, "delta": w }))));
        t += every;
    }
    v.push((t, "session.reasoning.ended", on(m, json!({ "ordinal": ordinal }))));
    t
}

/// Lines of `code` streamed into step `m`'s text part `ordinal` from `at`; returns when the
/// last line lands.
fn stream_code(v: &mut Vec<Ev>, m: &str, ordinal: usize, code: &[&'static str], at: f64, every: f64) -> f64 {
    let mut t = at;
    for line in code {
        v.push((t, "session.text.delta", on(m, json!({ "ordinal": ordinal, "delta": line }))));
        t += every;
    }
    t
}

/// A subagent's report admitted to the inbox: it waits under Working until delivered.
fn report(v: &mut Vec<Ev>, id: &str, what: &str, at: f64) {
    let payload = json!({ "description": what, "metadata": { "source": "subagent", "state": "completed", "agent": "general", "childID": format!("ses_zzzzaudit_{id}") } });
    v.push((at, "session.inbox.enqueued", json!({ "inboxID": id, "item": { "type": "synthetic", "delivery": "steer", "payload": payload } })));
}

fn deliver(v: &mut Vec<Ev>, id: &str, at: f64) {
    v.push((at, "session.inbox.delivered", json!({ "inboxID": id })));
}

/// A prompt admitted while the run works (`delivery` steer or queue) at `at`, landing at `lands`.
fn prompt(v: &mut Vec<Ev>, id: &str, text: &str, delivery: &str, at: f64, lands: f64) {
    let item = json!({ "type": "user", "delivery": delivery, "payload": { "text": text } });
    v.push((at, "session.inbox.enqueued", json!({ "inboxID": id, "item": item })));
    v.push((lands, "session.inbox.delivered", json!({ "inboxID": id })));
    v.push((lands + 0.01, "session.prompted", json!({ "messageID": id, "text": text })));
}

/// 1. The recording that opened the audit: words, Ran 3 commands, a report, a blocking call with its hint, and a
/// second report that waits under Working until the step ends.
fn subagent_completion() -> Vec<Ev> {
    let mut v = Vec::new();
    begin(&mut v, M[0], 0.1);
    words(&mut v, M[0], "Launching the remaining API-design lenses in the background while I check the build.", 0.2, 0.025);
    spawn(&mut v, M[0], "call_zzzzaudit_s1", "API-Design Lens 5 (Orthogonality)", 0.8);
    spawn(&mut v, M[0], "call_zzzzaudit_s2", "API-Design Lens 2 (Functional Core)", 0.9);
    end(&mut v, M[0], 1.1, "tool-calls");
    begin(&mut v, M[1], 1.2);
    shell(&mut v, M[1], "call_zzzzaudit_c1", "gh pr list --json", 1.25, 0.25);
    shell(&mut v, M[1], "call_zzzzaudit_c2", "gh run list", 1.55, 0.25);
    shell(&mut v, M[1], "call_zzzzaudit_c3", "ps axo pid,command", 1.85, 0.25);
    report(&mut v, "msg_zzzzaudit_n1", "API-Design Lens 5 (Orthogonality)", 2.0);
    end(&mut v, M[1], 2.2, "tool-calls");
    deliver(&mut v, "msg_zzzzaudit_n1", 2.21);
    begin(&mut v, M[2], 2.3);
    shell(&mut v, M[2], "call_zzzzaudit_c4", "cargo test -p opencode-desktop", 2.4, 4.0);
    report(&mut v, "msg_zzzzaudit_n2", "API-Design Lens 2 (Functional Core)", 4.0);
    end(&mut v, M[2], 6.45, "tool-calls");
    deliver(&mut v, "msg_zzzzaudit_n2", 6.46);
    begin(&mut v, M[3], 6.6);
    think(&mut v, M[3], "Lens 2 is back; fold its findings in.", 6.65, 0.8);
    let t = words(&mut v, M[3], "Lens 2 landed: two survivors, both in the reconnect path.", 7.6, 0.04);
    done(&mut v, M[3], t + 0.1);
    v
}

/// 2. A steer waits under Working while a tool runs, then lands as the step ends.
fn steer_crossing() -> Vec<Ev> {
    let mut v = Vec::new();
    begin(&mut v, M[0], 0.1);
    words(&mut v, M[0], "Reading the reconnect loop and the backoff it sleeps on.", 0.2, 0.03);
    shell(&mut v, M[0], "call_zzzzaudit_c1", "rg -n backoff src/", 2.0, 2.5);
    prompt(&mut v, "msg_zzzzaudit_u1", "Use the fake clock from the test utils, not a new one", "steer", 2.6, 4.7);
    end(&mut v, M[0], 4.6, "tool-calls");
    begin(&mut v, M[1], 4.9);
    let t = words(&mut v, M[1], "Switching to the fake clock from the test utils.", 5.0, 0.04);
    done(&mut v, M[1], t + 0.1);
    v
}

/// 3. Commentary, five quick shell calls that fold into one group, and a report among them.
fn updates_and_tools() -> Vec<Ev> {
    let mut v = Vec::new();
    begin(&mut v, M[0], 0.1);
    words(&mut v, M[0], "Checking the workers first.", 0.2, 0.03);
    let calls = ["call_zzzzaudit_c1", "call_zzzzaudit_c2", "call_zzzzaudit_c3", "call_zzzzaudit_c4", "call_zzzzaudit_c5"];
    let cmds = ["gh pr list", "gh run list", "git status -sb", "cargo metadata --no-deps", "ls target"];
    let mut t = 0.6;
    for k in 0..5 {
        shell(&mut v, M[0], calls[k], cmds[k], t, 0.3);
        t += 0.45;
    }
    report(&mut v, "msg_zzzzaudit_n1", "Subagent health sweep", 1.5);
    end(&mut v, M[0], t, "tool-calls");
    deliver(&mut v, "msg_zzzzaudit_n1", t + 0.01);
    begin(&mut v, M[1], t + 0.1);
    let t2 = words(&mut v, M[1], "All five workers answer. Running one more check on the build cache.", t + 0.2, 0.03);
    shell(&mut v, M[1], "call_zzzzaudit_c6", "cargo tree --depth 1", t2 + 0.1, 0.4);
    shell(&mut v, M[1], "call_zzzzaudit_c7", "du -sh target", t2 + 0.6, 0.4);
    end(&mut v, M[1], t2 + 1.1, "tool-calls");
    begin(&mut v, M[2], t2 + 1.2);
    let t3 = words(&mut v, M[2], "Done.", t2 + 1.3, 0.05);
    done(&mut v, M[2], t3 + 0.1);
    v
}

/// 4. Words stream over Working, a thought, a long shell call that shows Move to background
/// and returns, then more words.
fn streaming_lane() -> Vec<Ev> {
    let mut v = Vec::new();
    begin(&mut v, M[0], 0.1);
    let t = words(&mut v, M[0], "The backoff resets on every message, so a flapping server never waits longer than the first delay. I'll keep the last success time and reset only after a healthy minute, so a server that drops every few seconds backs off properly.", 0.2, 0.06);
    think(&mut v, M[0], "Run the suite before touching the timer.", t + 0.1, 0.6);
    shell(&mut v, M[0], "call_zzzzaudit_c1", "cargo test -p opencode-kit reconnect", t + 0.8, 3.2);
    end(&mut v, M[0], t + 4.1, "tool-calls");
    begin(&mut v, M[1], t + 4.2);
    let t2 = words(&mut v, M[1], "Suite passes; the change is in.", t + 4.3, 0.05);
    done(&mut v, M[1], t2 + 0.1);
    v
}

/// 5. A queued prompt waits in the dock; the turn ends, and it starts the next one.
fn queued_handoff() -> Vec<Ev> {
    let mut v = Vec::new();
    let text = "Then write up what changed in the PR description";
    begin(&mut v, M[0], 0.1);
    let t = words(&mut v, M[0], "Writing the patch for the reconnect path now.", 0.2, 0.04);
    v.push((0.9, "session.inbox.enqueued", json!({ "inboxID": "msg_zzzzaudit_q1", "item": { "type": "user", "delivery": "queue", "payload": { "text": text } } })));
    shell(&mut v, M[0], "call_zzzzaudit_c1", "cargo check -p opencode-kit", t + 0.1, 0.8);
    end(&mut v, M[0], t + 1.0, "tool-calls");
    begin(&mut v, M[1], t + 1.1);
    let t2 = words(&mut v, M[1], "Patched and checked.", t + 1.2, 0.05);
    done(&mut v, M[1], t2 + 0.1);
    let d = t2 + 0.6;
    deliver(&mut v, "msg_zzzzaudit_q1", d);
    v.push((d + 0.01, "session.prompted", json!({ "messageID": "msg_zzzzaudit_q1", "text": text })));
    v.push((d + 0.05, "session.execution.started", json!({ "assistantMessageID": M[2] })));
    begin(&mut v, M[2], d + 0.1);
    let t3 = words(&mut v, M[2], "Here's the PR description: the backoff now resets only after a healthy minute.", d + 0.4, 0.04);
    done(&mut v, M[2], t3 + 0.1);
    v
}

/// 6. A run stopped mid-stream while a tool runs (Stop pressed at 2.9 s).
fn stop_run() -> Vec<Ev> {
    let mut v = Vec::new();
    begin(&mut v, M[0], 0.1);
    words(&mut v, M[0], "Reading the reconnect loop first, then the backoff it sleeps on, then the tests that wait on real timers and how long each takes on a busy machine.", 0.2, 0.08);
    shell(&mut v, M[0], "call_zzzzaudit_c1", "cargo test -p opencode-kit", 2.2, 9.0);
    v
}

/// 7. The parent streams and runs a shell call while three subagents come back back to back.
fn burst() -> Vec<Ev> {
    let mut v = Vec::new();
    begin(&mut v, M[0], 0.1);
    spawn(&mut v, M[0], "call_zzzzaudit_s1", "Audit lens A", 0.2);
    spawn(&mut v, M[0], "call_zzzzaudit_s2", "Audit lens B", 0.3);
    spawn(&mut v, M[0], "call_zzzzaudit_s3", "Audit lens C", 0.4);
    end(&mut v, M[0], 0.6, "tool-calls");
    begin(&mut v, M[1], 0.7);
    let t = words(&mut v, M[1], "While the lenses run I'll read the projection code: spans start at prompts the turn before them can't run past, so a long transcript only re-projects what changed.", 0.8, 0.05);
    report(&mut v, "msg_zzzzaudit_n1", "Audit lens A", 1.6);
    report(&mut v, "msg_zzzzaudit_n2", "Audit lens B", 1.9);
    report(&mut v, "msg_zzzzaudit_n3", "Audit lens C", 2.2);
    shell(&mut v, M[1], "call_zzzzaudit_c1", "rg -n space_at crates/", t + 0.1, 1.2);
    end(&mut v, M[1], t + 1.4, "tool-calls");
    deliver(&mut v, "msg_zzzzaudit_n1", t + 1.41);
    deliver(&mut v, "msg_zzzzaudit_n2", t + 1.42);
    deliver(&mut v, "msg_zzzzaudit_n3", t + 1.43);
    begin(&mut v, M[2], t + 1.5);
    let t2 = words(&mut v, M[2], "All three lenses are back.", t + 1.6, 0.05);
    done(&mut v, M[2], t2 + 0.1);
    v
}

/// 8. An empty thought, then a streaming one, then a trailing one: each becomes the shell group
/// beside it instead of bouncing above or below it.
fn thinking_to_tool_group() -> Vec<Ev> {
    let mut v = Vec::new();
    begin(&mut v, M[0], 0.1);
    // (a) Nothing thought: Thinking shows, and the first call takes its place.
    v.push((0.2, "session.reasoning.started", on(M[0], json!({ "ordinal": 0 }))));
    v.push((0.5, "session.reasoning.ended", on(M[0], json!({ "ordinal": 0 }))));
    shell(&mut v, M[0], "call_zzzzaudit_c1", "git status -sb", 0.6, 0.4);
    // (b) A thought streams, then its call folds it into the group above it.
    let t = think_words(&mut v, M[0], 1, "Read the diff before rerunning the suite.", 1.15, 0.05);
    shell(&mut v, M[0], "call_zzzzaudit_c2", "git diff --stat", t + 0.15, 0.45);
    // (c) A trailing thought after the group, and the next call folds it in too.
    let t2 = think_words(&mut v, M[0], 2, "The cache is stale.", t + 1.05, 0.05);
    shell(&mut v, M[0], "call_zzzzaudit_c3", "cargo test -p opencode-kit", t2 + 0.15, 0.5);
    end(&mut v, M[0], t2 + 0.8, "tool-calls");
    begin(&mut v, M[1], t2 + 0.9);
    let t3 = words(&mut v, M[1], "Two files changed; the suite passes.", t2 + 1.0, 0.04);
    done(&mut v, M[1], t3 + 0.1);
    v
}

/// 9. A turn of two steps ends with the code footer, then a follow-up prompt's turn ends with
/// the prose footer.
fn turn_actions_and_end() -> Vec<Ev> {
    let mut v = Vec::new();
    // The fence opens on a line of its own: "Here is the patch:" streams without a newline.
    let rust = ["\n```rust\n", "fn backoff(attempt: u32) -> Duration {\n", "    Duration::from_millis(250 << attempt.min(6))\n", "}\n", "```\n"];
    begin(&mut v, M[0], 0.1);
    let t = words(&mut v, M[0], "The loop retries without a cap, so a flapping server backs off forever.", 0.2, 0.03);
    end(&mut v, M[0], t + 0.1, "stop");
    begin(&mut v, M[1], t + 0.25);
    let t2 = para(&mut v, M[1], 0, "Here is the patch:", t + 0.3, 0.04);
    let t3 = stream_code(&mut v, M[1], 0, &rust, t2 + 0.15, 0.12);
    let body = "Here is the patch:\n```rust\nfn backoff(attempt: u32) -> Duration {\n    Duration::from_millis(250 << attempt.min(6))\n}\n```\n";
    v.push((t3, "session.text.ended", on(M[1], json!({ "ordinal": 0, "text": body }))));
    done(&mut v, M[1], t3 + 0.15);
    // A follow-up prompt starts the next turn: the finished reply takes its prose footer.
    let p = t3 + 1.2;
    v.push((p, "session.prompted", json!({ "messageID": "msg_zzzzaudit_u2", "text": "Now cap the wait at ten seconds" })));
    v.push((p, "session.execution.started", json!({ "assistantMessageID": M[2] })));
    begin(&mut v, M[2], p + 0.1);
    let t4 = words(&mut v, M[2], "Capped: the wait stops at ten seconds and retries at that pace.", p + 0.2, 0.04);
    done(&mut v, M[2], t4 + 0.1);
    v
}

/// 10. Empty text parts around a tool call, then a fenced TypeScript block.
fn empty_text() -> Vec<Ev> {
    let mut v = Vec::new();
    let ts = ["```ts\n", "const wait = Math.min(10_000, 250 * 2 ** attempt);\n", "```\n"];
    v.push((0.1, "session.prompted", json!({ "messageID": "msg_zzzzaudit_u1", "text": "Check the build before the tests" })));
    v.push((0.1, "session.execution.started", json!({ "assistantMessageID": M[0] })));
    begin(&mut v, M[0], 0.2);
    v.push((0.25, "session.text.started", on(M[0], json!({ "ordinal": 0 }))));
    v.push((0.5, "session.text.ended", on(M[0], json!({ "ordinal": 0, "text": "" }))));
    shell(&mut v, M[0], "call_zzzzaudit_c1", "cargo check -p opencode-kit", 0.6, 0.5);
    v.push((1.25, "session.text.started", on(M[0], json!({ "ordinal": 1 }))));
    let t = stream_code(&mut v, M[0], 1, &ts, 1.45, 0.1);
    v.push((t, "session.text.ended", on(M[0], json!({ "ordinal": 1, "text": "```ts\nconst wait = Math.min(10_000, 250 * 2 ** attempt);\n```\n" }))));
    done(&mut v, M[0], t + 0.15);
    v
}

/// 11. A retry countdown that clears, an aborted step under its Interrupted divider, then a step
/// that fails with an error row.
fn retry_and_interrupted(base_ms: f64) -> Vec<Ev> {
    let mut v = Vec::new();
    begin(&mut v, M[0], 0.1);
    let t = words(&mut v, M[0], "Reading the reconnect loop and the backoff it sleeps on.", 0.2, 0.03);
    v.push((t + 0.2, "session.retry.scheduled", on(M[0], json!({ "attempt": 1, "at": (base_ms + (t + 0.2) * 1000.0 + 6000.0).round() as i64, "error": { "type": "provider", "message": "Rate limit exceeded: Too many requests, please slow down." } }))));
    // The next attempt starts: the countdown clears.
    begin(&mut v, M[0], t + 1.4);
    // It is interrupted, and the step after it sits under the Interrupted divider.
    v.push((t + 1.8, "session.step.failed", on(M[0], json!({ "error": { "type": "aborted", "message": "Step interrupted" } }))));
    begin(&mut v, M[1], t + 2.3);
    // That one fails with an error row.
    v.push((t + 2.9, "session.step.failed", on(M[1], json!({ "error": { "type": "provider", "message": "Rate limit exceeded: Too many requests, please slow down." } }))));
    v.push((t + 3.0, "session.execution.failed", json!({})));
    v
}

/// The continuous session's messages, in the order they arrive: turn 1's three steps, the
/// follow-up prompt, turn 2's step, the steer, turn 3's step, and the subagent's report.
const C: [&str; 8] = ["msg_zzzzcont_01", "msg_zzzzcont_02", "msg_zzzzcont_03", "msg_zzzzcont_04", "msg_zzzzcont_05", "msg_zzzzcont_06", "msg_zzzzcont_07", "msg_zzzzcont_02n"];

/// When Stop is pressed in the continuous session, mid-shell.
const STOP: f64 = 29.2;

/// 0. One uninterrupted session from rest (`base_ms`: the epoch at its start), each transition
/// in its natural place: thoughts and shells (Ran 1, 2, 3 commands), a background subagent that
/// reports back while a shell runs, prose and a code block ending turn 1, a follow-up prompt and
/// its shell, a steer that lands as that shell returns and opens turn 3, a retry that clears,
/// and a Stop while turn 3's shell runs.
fn continuous(base_ms: f64) -> Vec<Ev> {
    let mut v = Vec::new();
    // Turn 1: Thinking, a shell, Thinking, a shell, Thinking, a shell.
    begin(&mut v, C[0], 0.1);
    let t = think_words(&mut v, C[0], 0, "Check the tree before touching the backoff.", 0.2, 0.05);
    shell(&mut v, C[0], "call_zzzzcont_c1", "git status -sb", t + 0.15, 0.6);
    let t = think_words(&mut v, C[0], 1, "Two files changed; read the diff.", t + 1.0, 0.05);
    shell(&mut v, C[0], "call_zzzzcont_c2", "git diff --stat", t + 0.15, 0.6);
    let t = think_words(&mut v, C[0], 2, "Run the reconnect suite.", t + 1.0, 0.05);
    shell(&mut v, C[0], "call_zzzzcont_c3", "cargo test -p opencode-kit reconnect", t + 0.15, 0.7);
    // A background subagent, words over a shell, and its report landing above that shell.
    spawn(&mut v, C[0], "call_zzzzcont_s1", "Audit the reconnect path", 4.5);
    end(&mut v, C[0], 4.7, "tool-calls");
    begin(&mut v, C[1], 4.8);
    let t = words(&mut v, C[1], "While the audit runs I'll read the timer the backoff sleeps on, since a reset there would explain the flapping.", 4.9, 0.045);
    shell(&mut v, C[1], "call_zzzzcont_c4", "rg -n 'sleep|reset' src/reconnect", t + 0.1, 2.1);
    report(&mut v, C[7], "Audit the reconnect path", t + 1.2);
    end(&mut v, C[1], t + 2.4, "tool-calls");
    deliver(&mut v, C[7], t + 2.41);
    // The last step of turn 1: prose, then a TypeScript block, and the turn ends.
    begin(&mut v, C[2], 9.5);
    let lead = "The backoff resets on every message. The fix keeps the last success time:";
    let ts = ["\n```ts\n", "if (now - lastSuccess > 60_000) {\n", "  attempt = 0\n", "}\n", "```\n"];
    let t = para(&mut v, C[2], 0, lead, 9.6, 0.05);
    let t = stream_code(&mut v, C[2], 0, &ts, t + 0.15, 0.25);
    let body = format!("{lead}{}", ts.concat());
    v.push((t, "session.text.ended", on(C[2], json!({ "ordinal": 0, "text": body }))));
    done(&mut v, C[2], t + 0.15);
    // Turn 2: a follow-up prompt, and a long shell with Move to background.
    v.push((14.0, "session.prompted", json!({ "messageID": C[3], "text": "Now add a test for a flapping server" })));
    v.push((14.0, "session.execution.started", json!({ "assistantMessageID": C[4] })));
    begin(&mut v, C[4], 14.1);
    let t = words(&mut v, C[4], "Writing the test against the fake clock.", 14.2, 0.05);
    shell(&mut v, C[4], "call_zzzzcont_c5", "cargo test -p opencode-kit flapping", t + 0.2, 21.0 - t - 0.2);
    // A steer waits under turn 2's tail, and lands once its shell returns, opening turn 3.
    prompt(&mut v, C[5], "Use the fake clock from the test utils", "steer", 18.0, 21.35);
    end(&mut v, C[4], 21.3, "tool-calls");
    // Turn 3: words, a retry that counts down and clears, more words, then a shell Stop ends.
    begin(&mut v, C[6], 21.5);
    let t = words(&mut v, C[6], "Switching to the fake clock from the test utils.", 21.6, 0.05);
    let retry = t + 0.3;
    v.push((retry, "session.retry.scheduled", on(C[6], json!({ "attempt": 1, "at": (base_ms + retry * 1000.0 + 6000.0).round() as i64, "error": { "type": "provider", "message": "Rate limit exceeded: Too many requests, please slow down." } }))));
    begin(&mut v, C[6], retry + 2.6);
    let tool = json!({ "id": "call_zzzzcont_c6", "name": "shell", "input": { "command": "cargo test -p opencode-kit" } });
    v.push((26.5, "session.tool.input.started", on(C[6], tool.clone())));
    v.push((26.52, "session.tool.called", on(C[6], tool)));
    v
}

/// The story's world before its first frame: the fixture's stream already played, so the
/// recording starts from a settled transcript instead of flushing it in at once.
fn settle(s: &mut App) {
    crate::stories::stage(s, crate::stories::session_view);
    s.finish_stream();
}

fn open(s: &mut App, tx: &mut Play<App>) {
    // `settle` played the stream; a replay in the same world doesn't again.
    if s.fixture_run.fixture["stream"]["played"] != true {
        s.finish_stream();
    }
    let v = *s.fixture_run.variant;
    s.settings.smooth_timeline = Some(v % 2 == 0);
    let id = sid(s);
    if v == 28 {
        large_history(s, &id);
    }
    if v / 2 == 12 {
        return open_sends_gauntlet(s, tx, id);
    }
    if v == 26 {
        return open_big_prompts_gauntlet(s, tx, id);
    }
    s.running.insert(id.clone());
    let base_ms = *s.now_ms as f64 + 300.0;
    let events = match v / 2 {
        0 => continuous(base_ms),
        2 => steer_crossing(),
        3 => updates_and_tools(),
        4 => streaming_lane(),
        5 => queued_handoff(),
        6 => stop_run(),
        7 => burst(),
        8 => thinking_to_tool_group(),
        14 => thinking_to_tool_group(),
        9 => turn_actions_and_end(),
        10 => empty_text(),
        11 => retry_and_interrupted(base_ms),
        1 | _ => subagent_completion(),
    };
    let first = if v / 2 == 0 { C[0] } else { M[0] };
    let at = *s.clock + 0.3;
    s.schedule(at, "session.execution.started", json!({ "sessionID": id, "assistantMessageID": first }));
    for (t, ty, mut d) in events {
        d["sessionID"] = id.clone().into();
        s.schedule(at + t, ty, d);
    }
    // Stop is pressed mid-shell: 2.9 s into Stop, 29.2 s into the continuous session.
    match v / 2 {
        0 => tx.after(0.3 + STOP, |s, _| { s.stop(); }),
        6 => tx.after(3.2, |s, _| { s.stop(); }),
        _ => {}
    }
    s.wake_at_playback();
}

/// Many separate groups in one turn: rebuilding a visible group must not re-fold all 1,500
/// Code Mode steps. Plain shell output doesn't exercise inner-call normalization/cloning.
fn large_history(s: &mut App, id: &str) {
    let content = "// fixture source line\n".repeat(256);
    let Some(t) = s.transcripts.get_mut(id) else { return };
    t.messages.clear();
    t.messages.push(opencode_kit::model::Message::User {
        id: "msg_large_000000".into(), text: "Inspect the workspace".into(),
    });
    for i in 0..1500 {
        t.messages.extend(opencode_kit::model::parse_messages(&json!({"data": [{
            "id": format!("msg_large_{:06}", i + 1), "type": "assistant",
            "time": {"created": 1700000000000_i64 + i, "completed": 1700000000001_i64 + i},
            "content": [{"type": "tool", "id": format!("call_large_{i}"), "name": "execute",
                "state": {"status": "completed", "input": {"code": "return await tools.shell({command: \"git status\"})"},
                    "metadata": {"toolCalls": [
                        {"tool": "shell", "status": "completed", "input": {"command": "git status"}},
                        {"tool": "read", "status": "completed", "input": {"path": format!("src/module_{i}.rs")}},
                        {"tool": "write", "status": "completed", "input": {"path": format!("src/module_{i}.rs"), "content": content}}
                    ]}}}, {"type": "text", "text": "Checked the module."}]
        }]})));
    }
}

/// Drives real composer sends, stacked steers (joined bubble edges), queued prompts, promote-to-steer,
/// queue-to-timeline delivery handoff, and multi-line prompts so every composer-to-timeline flight
/// and joined-edge transition can be inspected at 60 fps.
fn open_sends_gauntlet(s: &mut App, tx: &mut Play<App>, id: String) {
    use crate::session::inbox::send::SubmitMode;
    // Clear the fixture's auto-reply script so we control exact turn/delivery timings deterministically.
    s.fixture_run.fixture["reply"] = json!([]);
    s.running.remove(&id);

    let type_and_send = |tx: &mut Play<App>, t_type: f64, t_send: f64, msg: &'static str, mode: SubmitMode| {
        tx.after(t_type, move |s, tx| { tx.animated(); tx.follow_edge(); *s.composer = TextEdit::new(msg); });
        tx.after(t_send, move |s, tx| { tx.animated(); s.submit_mode(mode, tx); });
    };

    // 1. Idle short send (t=0.6s) -> flies from composer into timeline; run starts at 0.7s.
    type_and_send(tx, 0.2, 0.6, "Can we add a quick retry test?", SubmitMode::Default);
    let id1 = id.clone();
    tx.after(0.75, move |s, _| {
        let at = *s.clock;
        s.running.insert(id1.clone());
        s.schedule(at, "session.execution.started", json!({ "sessionID": id1, "assistantMessageID": M[0] }));
        s.wake_at_playback();
    });

    // 2. Steer #1 while busy (t=1.8s) -> flies from composer, stacks under User #1 (joined edges!)
    type_and_send(tx, 1.3, 1.8, "Make sure it uses the fake clock", SubmitMode::Default);

    // 3. Steer #2 while busy (t=3.0s) -> triple-stacked joined user bubbles!
    type_and_send(tx, 2.5, 3.0, "And cap backoff at 30s", SubmitMode::Default);

    // 4. Queue #1 while busy (t=4.4s) -> launches from composer into Queue tray above composer!
    type_and_send(tx, 3.9, 4.4, "Then update the changelog", SubmitMode::Alternate);

    // 5. Queue #2 while busy (t=5.8s) -> Queue tray grows for 2nd queued row!
    type_and_send(tx, 5.3, 5.8, "Also run the full suite before PR", SubmitMode::Alternate);

    // 6. Assistant replies to Turn 1 & delivers the waiting steers (t=6.8s..9.4s)
    let id2 = id.clone();
    tx.after(6.8, move |s, _| {
        let at = *s.clock;
        let mut evs = Vec::new();
        begin(&mut evs, M[0], 0.0);
        let t = words(&mut evs, M[0], "Adding the fake-clock backoff test with a 30s cap.", 0.1, 0.06);
        evs.push((t + 0.15, "session.step.ended", on(M[0], json!({ "reason": "stop" }))));
        // Deliver both steers simultaneously at the turn boundary (joined pair crossing into the transcript!)
        let steers: Vec<String> = s.inboxes.get(&id2).map(|i| i.steering().map(|x| x.id.clone()).collect()).unwrap_or_default();
        for sid_item in steers {
            evs.push((t + 0.45, "session.inbox.delivered", json!({ "inboxID": sid_item })));
        }
        for (dt, ty, mut d) in evs {
            d["sessionID"] = id2.clone().into();
            s.schedule(at + dt, ty, d);
        }
        s.wake_at_playback();
    });

    // 7. Promote Queue #1 to Steer while empty composer (t=10.2s) -> leaves Queue tray, lands in timeline!
    tx.after(10.2, |s, tx| { tx.animated(); s.submit_mode(SubmitMode::Alternate, tx); });

    // 8. Assistant finishes Turn 1 & Queue #2 hands off from Queue tray -> Timeline (t=11.4s..13.8s)
    let id3 = id.clone();
    tx.after(11.4, move |s, _| {
        let at = *s.clock;
        let mut evs = Vec::new();
        begin(&mut evs, M[1], 0.0);
        let t = words(&mut evs, M[1], "Done. Changelog updated and tests pass.", 0.1, 0.05);
        evs.push((t + 0.15, "session.step.ended", on(M[1], json!({ "reason": "stop" }))));
        // Deliver promoted steer + remaining queued item!
        let remaining: Vec<String> = s.inboxes.get(&id3).map(|i| i.steering().chain(i.queued()).map(|x| x.id.clone()).collect()).unwrap_or_default();
        for (k, item_id) in remaining.into_iter().enumerate() {
            evs.push((t + 0.4 + k as f64 * 0.55, "session.inbox.delivered", json!({ "inboxID": item_id })));
        }
        evs.push((t + 1.5, "session.execution.succeeded", json!({})));
        for (dt, ty, mut d) in evs {
            d["sessionID"] = id3.clone().into();
            s.schedule(at + dt, ty, d);
        }
        s.wake_at_playback();
    });

    // 9. Idle multi-line 3-line send (t=14.6s -> 15.2s) -> composer grows taller, then launches bubble!
    type_and_send(
        tx,
        14.6,
        15.2,
        "Now let's also check multi-line prompts:\n1. Does the bubble fly cleanly from a taller composer?\n2. Do joined corners morph smoothly on the next send?",
        SubmitMode::Default,
    );

    // 10. Immediate back-to-back follow-up user send (t=16.5s -> 17.0s) -> joins bottom edge of multi-line bubble!
    type_and_send(tx, 16.5, 17.0, "One more quick note right underneath it", SubmitMode::Default);

    // 11. Final assistant reply streams under the joined pair (t=17.8s..19.4s)
    let id4 = id.clone();
    tx.after(17.8, move |s, _| {
        let at = *s.clock;
        let mut evs = Vec::new();
        begin(&mut evs, M[2], 0.0);
        let t = words(&mut evs, M[2], "All checked and verified.", 0.1, 0.05);
        evs.push((t + 0.15, "session.step.ended", on(M[2], json!({ "reason": "stop" }))));
        evs.push((t + 0.25, "session.execution.succeeded", json!({})));
        for (dt, ty, mut d) in evs {
            d["sessionID"] = id4.clone().into();
            s.schedule(at + dt, ty, d);
        }
        s.wake_at_playback();
    });
}

/// Exercises short-session stacked steers (Pending moving DOWN), a 5-line wrapped paragraph
/// (composer width vs bubble 82% width), and a 14-line scrolled prompt (past COMPOSER_MAX_H).
fn open_big_prompts_gauntlet(s: &mut App, tx: &mut Play<App>, id: String) {
    use crate::session::inbox::send::SubmitMode;
    s.fixture_run.fixture["reply"] = json!([]);
    if let Some(t) = s.transcripts.get_mut(&id) {
        t.messages.truncate(2);
    }
    s.running.insert(id.clone());

    let type_and_send = |tx: &mut Play<App>, t_type: f64, t_send: f64, msg: &'static str| {
        tx.after(t_type, move |s, tx| { tx.animated(); tx.follow_edge(); *s.composer = TextEdit::new(msg); });
        tx.after(t_send, move |s, tx| { tx.animated(); s.submit_mode(SubmitMode::Default, tx); });
    };

    type_and_send(tx, 0.2, 0.5, "oh");
    type_and_send(tx, 1.1, 1.4, "oh");
    type_and_send(tx, 2.0, 2.3, "nice");

    let id1 = id.clone();
    tx.after(3.0, move |s, _| {
        let at = *s.clock;
        let steers: Vec<String> = s.inboxes.get(&id1).map(|i| i.steering().map(|x| x.id.clone()).collect()).unwrap_or_default();
        for (k, item_id) in steers.into_iter().enumerate() {
            s.schedule(at + k as f64 * 0.05, "session.inbox.delivered", json!({ "sessionID": id1, "inboxID": item_id }));
        }
        s.schedule(at + 0.3, "session.execution.succeeded", json!({ "sessionID": id1 }));
        s.wake_at_playback();
    });

    type_and_send(
        tx,
        3.8,
        4.4,
        "I want every single transition in the composer and timeline to feel completely continuous and physical without any crossfade, snap, pop, or awkward text re-wrapping when I hit enter on a longer thought. Even when the paragraph spans four or five lines across the full width of the editor and narrows down into the right-aligned user bubble, the takeoff should feel calm, anchored, and cohesive from start to finish.",
    );

    type_and_send(
        tx,
        5.5,
        6.2,
        "Here is a really big multi-paragraph prompt that overflows the composer height cap:

1. First, inspect how the scroll container clips the top of the editor when more than eight lines are typed.
2. Second, notice how the slot-clipped launch lifts the visible text out of editor-scroll without painting over the toolbar.
3. Third, check what happens on the exact frame Enter is pressed:
   - Does the composer collapse smoothly?
   - Does the new user bubble fly out of the composer, or does it awkwardly crossfade in?
   - How does fold.rs clamp the bubble to 8 visible lines with Read more?
4. Fourth, check whether Pending ever collides with a flying bubble.
5. Fifth, check whether Pending moves smoothly downward on a short timeline.
6. Sixth, verify the subagent capsule rolls digits, fades plural suffixes, and glides smoothly.
7. Seventh, inspect every frame at 60 fps with full trace telemetry.
8. Eighth, make sure zero regressions land anywhere.
9. Ninth, polish until it is genuinely 100% bulletproof.",
    );
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { scene: settle, ..Story::session("Timeline/Motion audit", KEYS) }.variants(VARIANTS),
]);
