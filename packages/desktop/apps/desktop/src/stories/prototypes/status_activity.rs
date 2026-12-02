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
    Trigger { key: '1', label: "+1 Read (Explored files)", run: add_read },
    Trigger { key: '2', label: "+1 Search (grep)", run: add_search },
    Trigger { key: '3', label: "+1 Command (bash + Waiting for shell)", run: add_command },
    Trigger { key: '4', label: "+1 Edit (mode -> Edited)", run: add_edit },
    Trigger { key: 'w', label: "Toggle Thinking / Working", run: toggle_thinking },
    Trigger { key: 'h', label: "Next Thinking heading", run: next_heading },
    Trigger { key: 'c', label: "Finish turn (Working -> Copy)", run: finish_turn },
    Trigger { key: 'x', label: "Reset clean turn", run: reset_clean },
];

pub const VARIANTS: &[(&str, usize)] = &[
    ("Full choreography", 0),
    ("Reads & searches (odometer)", 1),
    ("Mode switch (Explore -> Ran -> Edited)", 2),
    ("Working <-> Thinking <-> Shell", 3),
];

fn msg_id(step: usize) -> String {
    format!("msg_zzzzsa_{step}")
}

fn emit(s: &mut App, tx: &mut Play<App>, ty: &str, mut data: Value) {
    data["sessionID"] = sid(s).into();
    let now = *s.clock;
    s.schedule(now, ty, data);
    s.wake_at_playback();
    let _ = tx;
}

fn ensure_running(s: &mut App, tx: &mut Play<App>) -> String {
    let ended = s.kernel.slots.get(&LAB).ended;
    if ended {
        reset_clean(s, tx);
    }
    let st = s.kernel.slots.get(&LAB);
    msg_id(st.step_idx.max(1))
}

fn reset_clean(s: &mut App, tx: &mut Play<App>) {
    settle(s);
    let id = sid(s);
    let at = *s.clock + 0.02;
    let st = s.kernel.slots.get_mut(&LAB);
    st.step_idx += 1;
    let m = msg_id(st.step_idx);
    st.tool_seq = 0;
    st.heading_idx = 0;
    st.thinking = false;
    st.shell_open = None;
    st.ended = false;
    let u = format!("msg_zzzzsa_u{}", st.step_idx);
    s.schedule(at, "session.prompted", json!({ "sessionID": id, "messageID": u, "text": "Interactive status & activity sandbox (press 1/2/3/4/W/H/C)" }));
    s.schedule(at + 0.03, "session.execution.started", json!({ "sessionID": id, "assistantMessageID": m }));
    s.schedule(at + 0.05, "session.step.started", json!({ "sessionID": id, "assistantMessageID": m, "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }));
    s.wake_at_playback();
    let _ = tx;
}

fn close_thinking_if_open(s: &mut App, tx: &mut Play<App>, m: &str) {
    if s.kernel.slots.get(&LAB).thinking {
        s.kernel.slots.get_mut(&LAB).thinking = false;
        emit(s, tx, "session.reasoning.ended", json!({ "assistantMessageID": m, "ordinal": 0 }));
    }
}

fn close_shell_if_open(s: &mut App, tx: &mut Play<App>, m: &str) {
    if let Some(cid) = s.kernel.slots.get_mut(&LAB).shell_open.take() {
        emit(s, tx, "session.tool.success", json!({ "assistantMessageID": m, "id": cid, "name": "bash", "input": { "command": "cargo test" }, "output": "ok", "title": "cargo test" }));
    }
}

fn add_read(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_thinking_if_open(s, tx, &m);
    close_shell_if_open(s, tx, &m);
    let seq = {
        let st = s.kernel.slots.get_mut(&LAB);
        st.tool_seq += 1;
        st.tool_seq
    };
    let tool = json!({ "assistantMessageID": m, "id": format!("call_sa_{seq}"), "name": "read", "input": { "filePath": format!("src/file_{seq}.rs") }, "output": "ok", "title": format!("file_{seq}.rs") });
    emit(s, tx, "session.tool.input.started", tool.clone());
    emit(s, tx, "session.tool.called", tool.clone());
    emit(s, tx, "session.tool.success", tool);
}

fn add_search(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_thinking_if_open(s, tx, &m);
    close_shell_if_open(s, tx, &m);
    let seq = {
        let st = s.kernel.slots.get_mut(&LAB);
        st.tool_seq += 1;
        st.tool_seq
    };
    let tool = json!({ "assistantMessageID": m, "id": format!("call_sa_{seq}"), "name": "grep", "input": { "pattern": format!("sym_{seq}") }, "output": "3 matches", "title": format!("sym_{seq}") });
    emit(s, tx, "session.tool.input.started", tool.clone());
    emit(s, tx, "session.tool.called", tool.clone());
    emit(s, tx, "session.tool.success", tool);
}

fn add_command(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_thinking_if_open(s, tx, &m);
    close_shell_if_open(s, tx, &m);
    let seq = {
        let st = s.kernel.slots.get_mut(&LAB);
        st.tool_seq += 1;
        st.tool_seq
    };
    let cid = format!("call_sa_{seq}");
    s.kernel.slots.get_mut(&LAB).shell_open = Some(cid.clone());
    let tool = json!({ "assistantMessageID": m, "id": cid, "name": "bash", "input": { "command": format!("cargo test --case {seq}") }, "title": "cargo test" });
    emit(s, tx, "session.tool.input.started", tool.clone());
    emit(s, tx, "session.tool.called", tool);
}

fn add_edit(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_thinking_if_open(s, tx, &m);
    close_shell_if_open(s, tx, &m);
    let seq = {
        let st = s.kernel.slots.get_mut(&LAB);
        st.tool_seq += 1;
        st.tool_seq
    };
    let tool = json!({ "assistantMessageID": m, "id": format!("call_sa_{seq}"), "name": "edit", "input": { "filePath": format!("src/mod_{seq}.rs") }, "output": "updated", "title": format!("mod_{seq}.rs") });
    emit(s, tx, "session.tool.input.started", tool.clone());
    emit(s, tx, "session.tool.called", tool.clone());
    emit(s, tx, "session.tool.success", tool);
}

fn toggle_thinking(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_shell_if_open(s, tx, &m);
    let was = s.kernel.slots.get(&LAB).thinking;
    if was {
        close_thinking_if_open(s, tx, &m);
    } else {
        let idx = {
            let st = s.kernel.slots.get_mut(&LAB);
            st.thinking = true;
            let i = st.heading_idx % HEADINGS.len();
            st.heading_idx += 1;
            i
        };
        emit(s, tx, "session.reasoning.started", json!({ "assistantMessageID": m, "ordinal": 0 }));
        emit(s, tx, "session.reasoning.delta", json!({ "assistantMessageID": m, "ordinal": 0, "delta": HEADINGS[idx] }));
    }
}

fn next_heading(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_shell_if_open(s, tx, &m);
    let (started, idx) = {
        let st = s.kernel.slots.get_mut(&LAB);
        let started = !st.thinking;
        st.thinking = true;
        let i = st.heading_idx % HEADINGS.len();
        st.heading_idx += 1;
        (started, i)
    };
    if started {
        emit(s, tx, "session.reasoning.started", json!({ "assistantMessageID": m, "ordinal": 0 }));
    }
    let delta = if started { HEADINGS[idx].to_owned() } else { format!("\n\n{}", HEADINGS[idx]) };
    emit(s, tx, "session.reasoning.delta", json!({ "assistantMessageID": m, "ordinal": 0, "delta": delta }));
}

fn finish_turn(s: &mut App, tx: &mut Play<App>) {
    let m = ensure_running(s, tx);
    close_thinking_if_open(s, tx, &m);
    close_shell_if_open(s, tx, &m);
    s.kernel.slots.get_mut(&LAB).ended = true;
    emit(s, tx, "session.text.started", json!({ "assistantMessageID": m, "ordinal": 0 }));
    emit(s, tx, "session.text.delta", json!({ "assistantMessageID": m, "ordinal": 0, "delta": "All transitions landed cleanly." }));
    emit(s, tx, "session.text.ended", json!({ "assistantMessageID": m, "ordinal": 0 }));
    emit(s, tx, "session.step.ended", json!({ "assistantMessageID": m, "finish": "stop" }));
    emit(s, tx, "session.execution.succeeded", json!({ "assistantMessageID": m }));
}

fn settle(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
}

fn open(s: &mut App, _tx: &mut Play<App>) {
    crate::stories::scenes::open_scene(s);
    let v = *s.fixture_run.variant;
    let id = sid(s);
    let at = *s.clock + 0.15;
    let m1 = "msg_zzzzsa_1";
    let m2 = "msg_zzzzsa_2";
    let on = |msg: &'static str, mut val: Value| {
        val["sessionID"] = id.clone().into();
        val["assistantMessageID"] = msg.into();
        val
    };
    let mut evs: Vec<(f64, &'static str, Value)> = Vec::new();
    let title = match v {
        1 => "Watch odometer roll: 1 -> 2 -> 3 -> 4 files · 1 -> 2 -> 3 searches",
        2 => "Watch mode switch: Explored -> Ran -> Edited (clean width glide)",
        3 => "Watch status rollover: Working <-> Thinking (+ headings) <-> Waiting for shell",
        _ => "Full choreography: Thinking headings, odometer rolls, mode switches, shell handoff",
    };
    evs.push((0.05, "session.prompted", json!({ "sessionID": id, "messageID": "msg_zzzzsa_u1", "text": title })));
    evs.push((0.10, "session.execution.started", on(m1, json!({}))));
    evs.push((0.12, "session.step.started", on(m1, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));

    let push_tool = |evs: &mut Vec<(f64, &'static str, Value)>, t0: f64, dur: f64, tool: Value| {
        evs.push((t0, "session.tool.input.started", on(m1, tool.clone())));
        evs.push((t0 + 0.02, "session.tool.called", on(m1, tool.clone())));
        evs.push((t0 + dur, "session.tool.success", on(m1, tool)));
    };

    match v {
        1 => {
            // Reads & searches odometer focus
            for i in 1..=4 {
                push_tool(&mut evs, 0.35 + (i - 1) as f64 * 0.45, 0.25, json!({ "id": format!("r{i}"), "name": "read", "input": { "filePath": format!("src/f{i}.rs") }, "output": "ok", "title": format!("f{i}.rs") }));
            }
            for i in 1..=3 {
                push_tool(&mut evs, 2.25 + (i - 1) as f64 * 0.45, 0.25, json!({ "id": format!("g{i}"), "name": "grep", "input": { "pattern": format!("p{i}") }, "output": "2 matches", "title": format!("p{i}") }));
            }
            evs.push((3.80, "session.step.ended", on(m1, json!({ "finish": "stop" }))));
            evs.push((3.80, "session.execution.succeeded", on(m1, json!({}))));
        }
        2 => {
            // Mode switch: Explore -> Ran -> Edited
            push_tool(&mut evs, 0.35, 0.25, json!({ "id": "r1", "name": "read", "input": { "filePath": "src/a.rs" }, "output": "ok", "title": "a.rs" }));
            push_tool(&mut evs, 0.85, 0.25, json!({ "id": "r2", "name": "read", "input": { "filePath": "src/b.rs" }, "output": "ok", "title": "b.rs" }));
            push_tool(&mut evs, 1.35, 0.25, json!({ "id": "g1", "name": "grep", "input": { "pattern": "odometer" }, "output": "4 matches", "title": "odometer" }));
            push_tool(&mut evs, 2.00, 0.65, json!({ "id": "b1", "name": "bash", "input": { "command": "cargo test" }, "output": "ok", "title": "cargo test" }));
            push_tool(&mut evs, 2.95, 0.50, json!({ "id": "b2", "name": "bash", "input": { "command": "cargo clippy" }, "output": "ok", "title": "cargo clippy" }));
            push_tool(&mut evs, 3.75, 0.35, json!({ "id": "e1", "name": "edit", "input": { "filePath": "src/a.rs" }, "output": "ok", "title": "a.rs" }));
            push_tool(&mut evs, 4.35, 0.35, json!({ "id": "e2", "name": "edit", "input": { "filePath": "src/b.rs" }, "output": "ok", "title": "b.rs" }));
            evs.push((4.90, "session.step.ended", on(m1, json!({ "finish": "stop" }))));
            evs.push((4.90, "session.execution.succeeded", on(m1, json!({}))));
        }
        3 => {
            // Working <-> Thinking (+ 3 headings) <-> Waiting for shell <-> Working
            evs.push((0.45, "session.reasoning.started", on(m1, json!({ "ordinal": 0 }))));
            evs.push((0.50, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": HEADINGS[0] }))));
            evs.push((1.20, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": format!("\n\n{}", HEADINGS[1]) }))));
            evs.push((1.90, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": format!("\n\n{}", HEADINGS[2]) }))));
            evs.push((2.55, "session.reasoning.ended", on(m1, json!({ "ordinal": 0 }))));
            push_tool(&mut evs, 2.65, 0.90, json!({ "id": "b1", "name": "bash", "input": { "command": "cargo test" }, "output": "ok", "title": "cargo test" }));
            evs.push((4.15, "session.reasoning.started", on(m1, json!({ "ordinal": 1 }))));
            evs.push((4.20, "session.reasoning.delta", on(m1, json!({ "ordinal": 1, "delta": "**Double-checking results**\n\nAll assertions green." }))));
            evs.push((4.95, "session.reasoning.ended", on(m1, json!({ "ordinal": 1 }))));
            evs.push((5.05, "session.step.ended", on(m1, json!({ "finish": "tool-calls" }))));
            evs.push((5.12, "session.step.started", on(m2, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
            evs.push((5.18, "session.text.started", on(m2, json!({ "ordinal": 0 }))));
            evs.push((5.22, "session.text.delta", on(m2, json!({ "ordinal": 0, "delta": "Status rollover complete — handing off to Copy." }))));
            evs.push((5.40, "session.text.ended", on(m2, json!({ "ordinal": 0 }))));
            evs.push((5.45, "session.step.ended", on(m2, json!({ "finish": "stop" }))));
            evs.push((5.45, "session.execution.succeeded", on(m2, json!({}))));
        }
        _ => {
            // Full choreography
            evs.push((0.40, "session.reasoning.started", on(m1, json!({ "ordinal": 0 }))));
            evs.push((0.45, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": HEADINGS[0] }))));
            evs.push((1.10, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": format!("\n\n{}", HEADINGS[1]) }))));
            evs.push((1.70, "session.reasoning.ended", on(m1, json!({ "ordinal": 0 }))));
            push_tool(&mut evs, 1.80, 0.25, json!({ "id": "r1", "name": "read", "input": { "filePath": "src/a.rs" }, "output": "ok", "title": "a.rs" }));
            push_tool(&mut evs, 2.25, 0.25, json!({ "id": "r2", "name": "read", "input": { "filePath": "src/b.rs" }, "output": "ok", "title": "b.rs" }));
            push_tool(&mut evs, 2.70, 0.25, json!({ "id": "r3", "name": "read", "input": { "filePath": "src/c.rs" }, "output": "ok", "title": "c.rs" }));
            push_tool(&mut evs, 3.15, 0.25, json!({ "id": "g1", "name": "grep", "input": { "pattern": "odometer" }, "output": "3 matches", "title": "odometer" }));
            push_tool(&mut evs, 3.60, 0.25, json!({ "id": "g2", "name": "grep", "input": { "pattern": "growth_card" }, "output": "5 matches", "title": "growth_card" }));
            push_tool(&mut evs, 4.15, 0.85, json!({ "id": "b1", "name": "bash", "input": { "command": "cargo test -p rune-core growth" }, "output": "20 passed", "title": "cargo test" }));
            push_tool(&mut evs, 5.20, 0.35, json!({ "id": "e1", "name": "edit", "input": { "filePath": "src/a.rs" }, "output": "ok", "title": "a.rs" }));
            evs.push((5.65, "session.step.ended", on(m1, json!({ "finish": "tool-calls" }))));
            evs.push((5.72, "session.step.started", on(m2, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
            evs.push((5.78, "session.text.started", on(m2, json!({ "ordinal": 0 }))));
            evs.push((5.82, "session.text.delta", on(m2, json!({ "ordinal": 0, "delta": "Finished reading, searching, running tests, and editing — cleanly handing off Working -> Copy." }))));
            evs.push((6.05, "session.text.ended", on(m2, json!({ "ordinal": 0 }))));
            evs.push((6.10, "session.step.ended", on(m2, json!({ "finish": "stop" }))));
            evs.push((6.10, "session.execution.succeeded", on(m2, json!({}))));
        }
    }
    let st = s.kernel.slots.get_mut(&LAB);
    st.step_idx = 2;
    st.tool_seq = 10;
    st.thinking = false;
    st.shell_open = None;
    st.ended = true;
    for (t, ty, d) in evs {
        s.schedule(at + t, ty, d);
    }
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Prototypes/Status & Activity", scene: settle, knobs: &[], keys: KEYS, variants: &[] }
        .variants(VARIANTS),
]);
