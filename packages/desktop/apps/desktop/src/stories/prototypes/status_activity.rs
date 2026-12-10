//! Prototypes/Status & Activity: dedicated micro-transition sandbox for status rollovers
//! (`Working <-> Thinking (+ headings) <-> Waiting for shell -> Copy`) and activity group
//! odometer/mode transitions (`Explored 1 file -> 2 files · 1 search -> Ran 1 command -> Edited 1 file`).

use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::stories::{Story, Trigger, replay, sid};

/// Tracks incremental interactive clicks (`1` read, `2` search, `3` command, `4` edit, `W`, `H`).
pub static LAB: opencode_kernel::Slot<LabState> = opencode_kernel::Slot::new();

#[derive(Default)]
pub struct LabState {
    pub step_idx: usize,
    pub tool_seq: usize,
    pub heading_idx: usize,
    pub thinking: bool,
    pub shell_open: Option<String>,
    pub ended: bool,
}

const HEADINGS: &[&str] = &[
    "**Auditing every transition**\n\nChecking unified Working <-> Thinking rollover.",
    "**Checking odometer & width glide**\n\nVerifying digit rolls vs mode transitions.",
    "**Verifying shell handoff**\n\nPreparing command execution and status rollover.",
];

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger::key('1', "+1 Read (Explored files)", |s, tx| emit_tool_step(s, tx, true, |cid, n| tool(cid, "read", &format!("src/file_{n}.rs"), "ok", &format!("file_{n}.rs")))),
    Trigger::key('2', "+1 Search (grep)", |s, tx| emit_tool_step(s, tx, true, |cid, n| tool(cid, "grep", &format!("sym_{n}"), "3 matches", &format!("sym_{n}")))),
    Trigger::key('3', "+1 Command (bash + Waiting for shell)", |s, tx| emit_tool_step(s, tx, false, |cid, n| json!({ "id": cid, "name": "bash", "input": { "command": format!("cargo test --case {n}") }, "title": "cargo test" }))),
    Trigger::key('4', "+1 Edit (mode -> Edited)", |s, tx| emit_tool_step(s, tx, true, |cid, n| tool(cid, "edit", &format!("src/mod_{n}.rs"), "updated", &format!("mod_{n}.rs")))),
    Trigger::key('w', "Toggle Thinking / Working", toggle_thinking),
    Trigger::key('h', "Next Thinking heading", next_heading),
    Trigger::key('c', "Finish turn (Working -> Copy)", finish_turn),
    Trigger::key('x', "Reset clean turn", reset_clean),
];

pub const VARIANTS: &[(&str, usize)] =
    &[("Full choreography", 0), ("Reads & searches (odometer)", 1), ("Mode switch (Explore -> Ran -> Edited)", 2), ("Working <-> Thinking <-> Shell", 3)];

/// The scripted turn's tool step and reply step.
const M1: &str = "msg_zzzzsa_1";
const M2: &str = "msg_zzzzsa_2";

type Ev = (f64, &'static str, Value);

fn msg_id(step: usize) -> String {
    format!("msg_zzzzsa_{step}")
}

/// `val` for step `m`.
fn on(m: &str, mut val: Value) -> Value {
    val["assistantMessageID"] = m.into();
    val
}

fn step_started() -> Value {
    json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } })
}

/// Tool call `id` of `name` on `arg` (its file path, grep pattern or shell command).
fn tool(id: &str, name: &str, arg: &str, output: &str, title: &str) -> Value {
    let key = match name {
        "grep" => "pattern",
        "bash" => "command",
        _ => "filePath",
    };
    json!({ "id": id, "name": name, "input": { key: arg }, "output": output, "title": title })
}

/// Schedules event `ty` of step `m` now.
fn emit(s: &mut App, ty: &str, m: &str, mut data: Value) {
    data["sessionID"] = sid(s).into();
    data["assistantMessageID"] = m.into();
    let now = *s.clock;
    s.schedule(now, ty, data);
    s.wake_at_playback();
}

fn ensure_running(s: &mut App, tx: &mut Play<App>) -> String {
    if s.kernel.slots.get(&LAB).ended {
        reset_clean(s, tx);
    }
    msg_id(s.kernel.slots.get(&LAB).step_idx.max(1))
}

fn reset_clean(s: &mut App, _: &mut Play<App>) {
    settle(s);
    let id = sid(s);
    let at = *s.clock + 0.02;
    let st = s.kernel.slots.get_mut(&LAB);
    st.step_idx += 1;
    let n = st.step_idx;
    (st.tool_seq, st.heading_idx, st.thinking, st.shell_open, st.ended) = (0, 0, false, None, false);
    let m = msg_id(n);
    s.schedule(at, "session.prompted", json!({ "sessionID": id, "messageID": format!("msg_zzzzsa_u{n}"), "text": "Interactive status & activity sandbox (press 1/2/3/4/W/H/C)" }));
    s.schedule(at + 0.03, "session.execution.started", json!({ "sessionID": id, "assistantMessageID": m }));
    let mut step = on(&m, step_started());
    step["sessionID"] = id.into();
    s.schedule(at + 0.05, "session.step.started", step);
    s.wake_at_playback();
}

fn close_thinking_if_open(s: &mut App, m: &str) {
    if std::mem::take(&mut s.kernel.slots.get_mut(&LAB).thinking) {
        emit(s, "session.reasoning.ended", m, json!({ "ordinal": 0 }));
    }
}

fn close_shell_if_open(s: &mut App, m: &str) {
    if let Some(cid) = s.kernel.slots.get_mut(&LAB).shell_open.take() {
        emit(s, "session.tool.success", m, tool(&cid, "bash", "cargo test", "ok", "cargo test"));
    }
}

/// The next tool call, built from its id and number; an unfinished one is the open shell.
fn emit_tool_step(s: &mut App, tx: &mut Play<App>, finish: bool, build: impl FnOnce(&str, usize) -> Value) {
    let m = ensure_running(s, tx);
    close_thinking_if_open(s, &m);
    close_shell_if_open(s, &m);
    let st = s.kernel.slots.get_mut(&LAB);
    st.tool_seq += 1;
    let seq = st.tool_seq;
    let cid = format!("call_sa_{seq}");
    if !finish {
        st.shell_open = Some(cid.clone());
    }
    let tool = build(&cid, seq);
    emit(s, "session.tool.input.started", &m, tool.clone());
    emit(s, "session.tool.called", &m, tool.clone());
    if finish {
        emit(s, "session.tool.success", &m, tool);
    }
}

fn toggle_thinking(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    if s.kernel.slots.get(&LAB).thinking {
        close_shell_if_open(s, &m);
        close_thinking_if_open(s, &m);
    } else {
        next_heading(s, tx);
    }
}

fn next_heading(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_shell_if_open(s, &m);
    let st = s.kernel.slots.get_mut(&LAB);
    let started = !std::mem::replace(&mut st.thinking, true);
    let heading = HEADINGS[st.heading_idx % HEADINGS.len()];
    st.heading_idx += 1;
    if started {
        emit(s, "session.reasoning.started", &m, json!({ "ordinal": 0 }));
    }
    let delta = if started { heading.to_owned() } else { format!("\n\n{heading}") };
    emit(s, "session.reasoning.delta", &m, json!({ "ordinal": 0, "delta": delta }));
}

fn finish_turn(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_thinking_if_open(s, &m);
    close_shell_if_open(s, &m);
    s.kernel.slots.get_mut(&LAB).ended = true;
    emit(s, "session.text.started", &m, json!({ "ordinal": 0 }));
    emit(s, "session.text.delta", &m, json!({ "ordinal": 0, "delta": "All transitions landed cleanly." }));
    emit(s, "session.text.ended", &m, json!({ "ordinal": 0 }));
    emit(s, "session.step.ended", &m, json!({ "finish": "stop" }));
    emit(s, "session.execution.succeeded", &m, json!({}));
}

fn settle(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
}

/// Step `M1`'s tools: `(start, duration, id, name, arg, output, title)`, each called 20 ms in.
fn tools(evs: &mut Vec<Ev>, list: &[(f64, f64, &str, &str, &str, &str, &str)]) {
    for &(t0, dur, id, name, arg, output, title) in list {
        let tool = tool(id, name, arg, output, title);
        evs.push((t0, "session.tool.input.started", on(M1, tool.clone())));
        evs.push((t0 + 0.02, "session.tool.called", on(M1, tool.clone())));
        evs.push((t0 + dur, "session.tool.success", on(M1, tool)));
    }
}

/// Thought `ordinal` of step `M1`: starts at `t0`, each delta lands at its time, ends at `end`.
fn think(evs: &mut Vec<Ev>, ordinal: u32, t0: f64, deltas: &[(f64, &str)], end: f64) {
    evs.push((t0, "session.reasoning.started", on(M1, json!({ "ordinal": ordinal }))));
    for &(at, delta) in deltas {
        evs.push((at, "session.reasoning.delta", on(M1, json!({ "ordinal": ordinal, "delta": delta }))));
    }
    evs.push((end, "session.reasoning.ended", on(M1, json!({ "ordinal": ordinal }))));
}

/// Step `m` stops and the turn succeeds at `t`.
fn done(evs: &mut Vec<Ev>, m: &str, t: f64) {
    evs.push((t, "session.step.ended", on(m, json!({ "finish": "stop" }))));
    evs.push((t, "session.execution.succeeded", on(m, json!({}))));
}

/// Step `M1` hands off to tools at `t0`; step `M2` replies with `text` until `end`, then the turn succeeds.
fn reply(evs: &mut Vec<Ev>, t0: f64, end: f64, text: &str) {
    evs.push((t0, "session.step.ended", on(M1, json!({ "finish": "tool-calls" }))));
    evs.push((t0 + 0.07, "session.step.started", on(M2, step_started())));
    evs.push((t0 + 0.13, "session.text.started", on(M2, json!({ "ordinal": 0 }))));
    evs.push((t0 + 0.17, "session.text.delta", on(M2, json!({ "ordinal": 0, "delta": text }))));
    evs.push((end, "session.text.ended", on(M2, json!({ "ordinal": 0 }))));
    done(evs, M2, end + 0.05);
}

fn open(s: &mut App, _: &mut Play<App>) {
    crate::stories::scenes::open_scene(s);
    let v = *s.fixture_run.variant;
    let id = sid(s);
    let at = *s.clock + 0.15;
    let title = match v {
        1 => "Watch odometer roll: 1 -> 2 -> 3 -> 4 files · 1 -> 2 -> 3 searches",
        2 => "Watch mode switch: Explored -> Ran -> Edited (clean width glide)",
        3 => "Watch status rollover: Working <-> Thinking (+ headings) <-> Waiting for shell",
        _ => "Full choreography: Thinking headings, odometer rolls, mode switches, shell handoff",
    };
    let mut evs: Vec<Ev> = vec![
        (0.05, "session.prompted", json!({ "messageID": "msg_zzzzsa_u1", "text": title })),
        (0.10, "session.execution.started", on(M1, json!({}))),
        (0.12, "session.step.started", on(M1, step_started())),
    ];
    let (h1, h2) = (format!("\n\n{}", HEADINGS[1]), format!("\n\n{}", HEADINGS[2]));
    match v {
        1 => {
            // Reads & searches odometer focus
            for i in 1..=4 {
                tools(&mut evs, &[(0.35 + (i - 1) as f64 * 0.45, 0.25, &format!("r{i}"), "read", &format!("src/f{i}.rs"), "ok", &format!("f{i}.rs"))]);
            }
            for i in 1..=3 {
                tools(&mut evs, &[(2.25 + (i - 1) as f64 * 0.45, 0.25, &format!("g{i}"), "grep", &format!("p{i}"), "2 matches", &format!("p{i}"))]);
            }
            done(&mut evs, M1, 3.80);
        }
        2 => {
            // Mode switch: Explore -> Ran -> Edited
            tools(&mut evs, &[
                (0.35, 0.25, "r1", "read", "src/a.rs", "ok", "a.rs"),
                (0.85, 0.25, "r2", "read", "src/b.rs", "ok", "b.rs"),
                (1.35, 0.25, "g1", "grep", "odometer", "4 matches", "odometer"),
                (2.00, 0.65, "b1", "bash", "cargo test", "ok", "cargo test"),
                (2.95, 0.50, "b2", "bash", "cargo clippy", "ok", "cargo clippy"),
                (3.75, 0.35, "e1", "edit", "src/a.rs", "ok", "a.rs"),
                (4.35, 0.35, "e2", "edit", "src/b.rs", "ok", "b.rs"),
            ]);
            done(&mut evs, M1, 4.90);
        }
        3 => {
            // Working <-> Thinking (+ 3 headings) <-> Waiting for shell <-> Working
            think(&mut evs, 0, 0.45, &[(0.50, HEADINGS[0]), (1.20, &h1), (1.90, &h2)], 2.55);
            tools(&mut evs, &[(2.65, 0.90, "b1", "bash", "cargo test", "ok", "cargo test")]);
            think(&mut evs, 1, 4.15, &[(4.20, "**Double-checking results**\n\nAll assertions green.")], 4.95);
            reply(&mut evs, 5.05, 5.40, "Status rollover complete — handing off to Copy.");
        }
        _ => {
            // Full choreography
            think(&mut evs, 0, 0.40, &[(0.45, HEADINGS[0]), (1.10, &h1)], 1.70);
            tools(&mut evs, &[
                (1.80, 0.25, "r1", "read", "src/a.rs", "ok", "a.rs"),
                (2.25, 0.25, "r2", "read", "src/b.rs", "ok", "b.rs"),
                (2.70, 0.25, "r3", "read", "src/c.rs", "ok", "c.rs"),
                (3.15, 0.25, "g1", "grep", "odometer", "3 matches", "odometer"),
                (3.60, 0.25, "g2", "grep", "growth_card", "5 matches", "growth_card"),
                (4.15, 0.85, "b1", "bash", "cargo test -p rune-core growth", "20 passed", "cargo test"),
                (5.20, 0.35, "e1", "edit", "src/a.rs", "ok", "a.rs"),
            ]);
            reply(&mut evs, 5.65, 6.05, "Finished reading, searching, running tests, and editing — cleanly handing off Working -> Copy.");
        }
    }
    let st = s.kernel.slots.get_mut(&LAB);
    (st.step_idx, st.tool_seq, st.thinking, st.shell_open, st.ended) = (2, 10, false, None, true);
    for (t, ty, mut d) in evs {
        d["sessionID"] = id.clone().into();
        s.schedule(at + t, ty, d);
    }
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Prototypes/Status & Activity", scene: settle, knobs: &[], keys: KEYS, variants: VARIANTS },
]);