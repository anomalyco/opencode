//! The storybook's Command count story (Timeline › Command count): a run whose tool group's
//! "Ran N commands" grows one call at a time, so its count rolls (`opencode_ui::odometer`) and
//! its noun's plural fades in rather than jumping. Variants: plain shells; Code Mode scripts whose
//! nested shells arrive as progress (`full_codemode`); scripts counted one command each; and
//! shells with an edit landing in front ("Edited a.rs · Ran 3 commands"). R replays.

use std::cell::Cell;

use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::stories::{Story, Trigger, replay, sid};

const KEYS: &[Trigger] = &[replay(open)];

const VARIANTS: &[(&str, usize)] = &[("Shells", 0), ("Code Mode", 1), ("Scripts", 2), ("Edit joins", 3)];

thread_local! {
    /// Bumped on each replay so every run's message and call ids are new: the label caches
    /// (`opencode_ui::inline`, the group's seen set) outlive the stage, and a reused id would
    /// replay last run's plural fade or car wipe.
    static RUN: Cell<u64> = const { Cell::new(0) };
}

/// This run's message id.
fn msg() -> String {
    format!("msg_zzzzcount_{}", RUN.get())
}

/// This run's id for call `name`.
fn id(name: &str) -> String {
    format!("call_zzzzcount_{}_{name}", RUN.get())
}
const CMDS: [&str; 5] = ["gh pr list", "gh run list", "git status -sb", "cargo metadata --no-deps", "ls target"];

type Ev = (f64, &'static str, Value);

fn on(more: Value) -> Value {
    let mut d = json!({ "assistantMessageID": msg() });
    if let (Some(dst), Some(src)) = (d.as_object_mut(), more.as_object()) {
        dst.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    d
}

/// Tool `name` called with `input` at `at`, succeeding with `metadata` after `dur`.
fn call(v: &mut Vec<Ev>, id: String, name: &str, input: Value, metadata: Value, at: f64, dur: f64) {
    let tool = json!({ "id": id, "name": name, "input": input });
    v.push((at, "session.tool.called", on(tool.clone())));
    let mut ok = tool;
    ok["metadata"] = metadata;
    v.push((at + dur, "session.tool.success", on(ok)));
}

fn shells(v: &mut Vec<Ev>, from: f64) -> f64 {
    let mut t = from;
    for (k, c) in CMDS.iter().enumerate() {
        call(v, id(&format!("s{k}")), "shell", json!({ "command": c }), json!({ "exit": 0 }), t, 0.3);
        t += 0.7;
    }
    t
}

/// One script whose nested shells report one at a time while it runs.
fn code_mode(v: &mut Vec<Ev>, from: f64) -> f64 {
    let id = id("x0");
    let code = "for (const c of cmds) await tools.shell({ command: c })";
    v.push((from, "session.tool.called", on(json!({ "id": id, "name": "execute", "input": { "code": code } }))));
    let mut calls = Vec::new();
    let mut t = from + 0.4;
    for c in CMDS {
        calls.push(json!({ "tool": "shell", "status": "completed", "input": { "command": c } }));
        v.push((t, "session.tool.progress", on(json!({ "id": id, "metadata": { "toolCalls": calls.clone() } }))));
        t += 0.7;
    }
    let done = json!({ "id": id, "name": "execute", "input": { "code": code }, "metadata": { "toolCalls": calls } });
    v.push((t, "session.tool.success", on(done)));
    t
}

/// Scripts with no nested calls reported: each counts as one command.
fn scripts(v: &mut Vec<Ev>, from: f64) -> f64 {
    let mut t = from;
    for (k, c) in CMDS.iter().enumerate() {
        let code = format!("await tools.shell({{ command: {c:?} }})");
        call(v, id(&format!("e{k}")), "execute", json!({ "code": code }), json!({}), t, 0.3);
        t += 0.7;
    }
    t
}

fn edit_joins(v: &mut Vec<Ev>, from: f64) -> f64 {
    let mut t = from;
    for (k, c) in CMDS[..3].iter().enumerate() {
        call(v, id(&format!("s{k}")), "shell", json!({ "command": c }), json!({ "exit": 0 }), t, 0.3);
        t += 0.7;
    }
    let input = json!({ "filePath": "src/net/backoff.ts", "oldString": "attempt = 0", "newString": "attempt = 0 // healthy minute" });
    call(v, id("ed"), "edit", input, json!({ "files": [{ "file": "src/net/backoff.ts" }] }), t, 0.3);
    t += 0.7;
    call(v, id("s3"), "shell", json!({ "command": CMDS[3] }), json!({ "exit": 0 }), t, 0.3);
    t + 0.7
}

fn settle(s: &mut App) {
    crate::stories::stage(s, crate::stories::session_view);
    s.finish_stream();
}

fn open(s: &mut App, tx: &mut Play<App>) {
    if s.fixture_run.fixture["stream"]["played"] != true {
        s.finish_stream();
    }
    RUN.set(RUN.get() + 1);
    let v = *s.fixture_run.variant;
    s.settings.smooth_timeline = Some(true);
    let id = sid(s);
    let dir = s.session(&id).map(|i| i.directory.clone()).filter(|d| !d.is_empty());
    crate::session::meta::flags::set_fixture(s, dir, "full_codemode", v == 1);
    s.running.insert(id.clone());
    let mut evs = Vec::new();
    evs.push((0.1, "session.step.started", on(json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
    let end = match v {
        1 => code_mode(&mut evs, 0.4),
        2 => scripts(&mut evs, 0.4),
        3 => edit_joins(&mut evs, 0.4),
        _ => shells(&mut evs, 0.4),
    };
    evs.push((end + 0.3, "session.step.ended", on(json!({ "finish": "stop" }))));
    evs.push((end + 0.3, "session.execution.succeeded", json!({})));
    let at = *s.clock + 0.3;
    s.schedule(at, "session.execution.started", json!({ "sessionID": id, "assistantMessageID": msg() }));
    for (t, ty, mut d) in evs {
        d["sessionID"] = id.clone().into();
        s.schedule(at + t, ty, d);
    }
    s.wake_at_playback();
    let _ = tx;
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { scene: settle, ..Story::session("Timeline/Command count", KEYS) }.variants(VARIANTS),
]);
