//! Prototypes/Timeline (real): realistic full-width OpenCode timeline simulator & transition showcase.
//!
//! Plays real multi-block agent turns through the shipping OpenCode timeline, scroll view,
//! Markdown renderer, C^2 `GrowTrack`, smooth horizontal streaming table resize, and still-frame
//! `Working -> Copy` handoff choreography.

use opencode_kit::model::Message;
use rune::Play;
use rune_knobs::{Group, Knob};
use serde_json::{Value, json};
use session_view::disclosure::{FOLD_FEATHER, FOLD_MOTION};
use session_view::experiments::{FEATHER, PACER, WORD_FADE_S};
use session_view::knobs::ROW_GROWTH;
use session_view::turns::{self, Block};

use crate::App;
use crate::stories::{Story, Trigger, replay, sid};

/// Simulated server batch flush interval in ms (0 = unbatched per-word, 32 = fast flush, 100 = legacy).
pub const SIM_BATCH_MS: Knob = Knob::new("Server batch ms", 0.0, 160.0, 100.0)
    .step(4.0)
    .about("Simulated server delta batch interval in ms");

/// Simulated model output speed in tokens per second (roughly 0.75 words/tok).
pub const SIM_TOK_S: Knob = Knob::new("Model tok/s", 10.0, 240.0, 65.0)
    .step(5.0)
    .about("Simulated model throughput in tokens per second");

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'g', label: "Replay keeping current knobs", run: open_with_knobs },
    Trigger { key: 'p', label: "Toggle Drip / Off pacer", run: cycle_pacer },
    Trigger { key: 'b', label: "Toggle 100ms / 32ms batch", run: toggle_batch },
    Trigger { key: 't', label: "Toggle tool disclosure (0.20s)", run: toggle_last_tool_group },
    Trigger { key: 's', label: "Toggle sidebar (0.20s)", run: |s, tx| { s.toggle_sidebar(tx); } },
    Trigger { key: 'f', label: "Toggle right panel (0.20s)", run: |s, tx| { s.toggle_side_region(tx); } },
    Trigger { key: 'd', label: "Toggle bottom dock (0.20s)", run: toggle_bottom_demo },
];

pub const VARIANTS: &[(&str, usize)] = &[
    ("Smooth 65 tok/s (100ms batch)", 0),
    ("Fast 180 tok/s (32ms batch)", 1),
    ("Slow 18 tok/s (100ms batch)", 2),
    ("Bursty + stalls (100ms batch)", 3),
    ("Table column resize (live)", 4),
    ("All transitions (end-to-end)", 5),
    ("Ultra-fast 5s multi-tool (220 tok/s)", 6),
];

const PROSE_TURN_1: &str = concat!(
    "I traced the streaming jitter down to **three compounding causes** in the render and transport pipeline:\n\n",
    "1. **Server delta coalescing** held ephemeral text chunks for `100 ms` before pushing them over SSE, while the client pacer bypassed pacing under `512 B`, dumping bursts straight into layout.\n",
    "2. **Global Knuth-Plass line balancing** (`set_pretty_wrap(true)`) ran on streaming paragraphs without `wrap_greedy()`, causing the final word on a line to jump onto the next line and snap back a frame later.\n",
    "3. **Per-line fold springs** reset their velocity on every wrap instead of carrying a continuous climb across lines, making `Working` and the bottom edge stutter.\n\n",
    "### Measured frame budget\n\n",
    "| Regime | Batch | Work ms | Feather | Smoothness |\n",
    "| --- | --- | --- | --- | --- |\n",
    "| Slow (18 tok/s) | 100 ms | 2.1 ms | Steady 24 pt | Zero word jumps |\n",
    "| Medium (65 tok/s) | 100 ms | 2.4 ms | Steady 24 pt | Continuous climb |\n",
    "| Fast (180 tok/s) | 32 ms | 2.8 ms | Steady 24 pt | Locked 120 fps |\n\n",
    "Here is the leaky-bucket release step in [`line_reveal.rs`](https://example.com/line_reveal.rs) that turns bursty SSE arrivals into a calm per-frame flow:\n\n",
    "```rust\n",
    "let backlog = (arrived as f64 - cursor).max(0.0);\n",
    "let tau = (ema_batch_dt * 1.15).clamp(0.055, 0.140);\n",
    "let v_target = (backlog / tau).max(60.0);\n",
    "rate += (v_target - rate) * (1.0 - (-dt / smooth_tau).exp());\n",
    "cursor = (cursor + rate * dt).min(arrived as f64);\n",
    "```\n\n",
    "Once the stream finishes, `GrowTrack` lands smoothly onto the final pixel and triggers the still-frame `Working -> Copy` handoff with zero layout shift."
);

const PROSE_TURN_2: &str = concat!(
    "Second turn to test **bottom-pinned scrolling** once the conversation overflows the viewport:\n\n",
    "- The pinned scroll viewport tracks the exact `GrowTrack` bottom edge every frame with zero overshoot and zero jitter.\n",
    "- Newly wrapped lines enter smoothly through the GPU smoothstep bottom feather while previously revealed ink stays at 100% contrast.\n",
    "- Opening a tool disclosure or side panel glides on a single `0.20 s` critically damped spring without fighting the scroll anchor.\n\n",
    "Every frame stays under `3 ms` CPU work on Retina displays so scrolling and streaming share one calm 120 fps rhythm."
);

const TABLE_RESIZE_PROSE: &str = concat!(
    "Watch the table columns widen smoothly on a `0.20 s` horizontal spring as progressively longer cells stream in:\n\n",
    "| Key | Val | Note |\n",
    "| --- | --- | --- |\n",
    "| a | 1 | ok |\n",
    "| alpha-beta | 12.4 ms | short metric |\n",
    "| streaming_table_column_glide | 200.0 ms (spring) | wider description that shifts columns smoothly |\n",
    "| gpu_smoothstep_feather | 24.0 pt | zero Mach-band crease on bottom edge |\n",
    "| still_frame_copy_handoff | 160 ms total | 90 ms Working out, 60..160 ms Copy in |\n\n",
    "Notice the column borders and cells glide horizontally without snapping or bouncing vertical row heights."
);

const CODE_ENDING_PROSE: &str = concat!(
    "Verified the `Working -> Copy` handoff under a closing fenced code block (`44 pt` lane height settled while climbing):\n\n",
    "```rust\n",
    "pub fn ends_with_code(src: &str) -> bool {\n",
    "    last_code && fence.is_none()\n",
    "}\n",
    "```"
);

const INTERRUPTED_PROSE: &str = "Streaming partial response right before the user hits Escape so Working hands off cleanly to Copy and trailing Interrupted...";

const FLASH_STEP_1: &str = "I'll take a look at the project.";
const FLASH_STEP_2: &str = "The parser only accepts a single `number+unit` pair, but the tests expect compound forms like `1h30m`. Fixing it:";
const FLASH_STEP_3: &str = "Both tests pass now.";
const FLASH_FINAL: &str = concat!(
    "The bug (`src/duration.ts`): `parseDuration` matched the input against `^(\\d+)([hms])$`, which only allows one `number+unit` pair, so `\"1h30m\"` and `\"1h2m3s\"` fell into the `invalid duration` throw.\n\n",
    "**The fix:** validate the whole string with `^(\\d+[hms])+$`, then sum every `(\\d+)([hms])` group. Single units (`45s`, `2h`) still work, and anything else — trailing junk like `1hx30m`, or empty input — is still rejected with the same error."
);

/// Splits `text` into realistic word/punctuation tokens preserving whitespace and newlines.
fn tokenize(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        if bytes[i] == b'\n' {
            i += 1;
        } else {
            while i < bytes.len() && bytes[i] != b' ' && bytes[i] != b'\n' {
                i += 1;
            }
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
        }
        out.push(&text[start..i]);
    }
    out
}

/// Emits `session.text.delta` events batched at `batch_ms` intervals (simulating the server's
/// `deltaBatchInterval` flush) with optional model stalls when `bursty` is true.
fn stream_batched(
    out: &mut Vec<(f64, &'static str, Value)>,
    msg: &'static str,
    text: &str,
    start_t: f64,
    tok_per_sec: f64,
    batch_ms: f64,
    bursty: bool,
) -> f64 {
    let words = tokenize(text);
    let sec_per_word = (1.0 / (tok_per_sec * 0.75).max(1.0)).clamp(0.004, 0.25);
    let batch_s = (batch_ms / 1000.0).max(0.0);

    let mut t = start_t;
    let mut next_flush = start_t + batch_s;
    let mut buf = String::new();
    let mut seed: u32 = 42;
    let mut rand = || {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        f64::from(seed >> 16) / 65_536.0
    };

    out.push((start_t, "session.text.started", json!({ "assistantMessageID": msg, "ordinal": 0 })));
    for (idx, w) in words.iter().enumerate() {
        if bursty && idx > 0 && idx % 14 == 0 {
            t += 0.24 + rand() * 0.42;
        } else if bursty {
            t += sec_per_word * (0.35 + rand() * 0.9);
        } else {
            t += sec_per_word;
        }
        buf.push_str(w);
        if batch_s <= 0.001 || t >= next_flush {
            out.push((t, "session.text.delta", json!({ "assistantMessageID": msg, "ordinal": 0, "delta": std::mem::take(&mut buf) })));
            next_flush = t + batch_s;
        }
    }
    if !buf.is_empty() {
        out.push((t + batch_s * 0.5, "session.text.delta", json!({ "assistantMessageID": msg, "ordinal": 0, "delta": buf })));
        t += batch_s * 0.5;
    }
    out.push((t + 0.02, "session.text.ended", json!({ "assistantMessageID": msg, "ordinal": 0 })));
    t + 0.02
}

fn script(tok_per_sec: f64, batch_ms: f64, bursty: bool, two_turns: bool) -> Vec<(f64, &'static str, Value)> {
    let mut v: Vec<(f64, &'static str, Value)> = Vec::new();
    let m1 = "msg_zzzzsim_1";
    let m2 = "msg_zzzzsim_2";
    let m3 = "msg_zzzzsim_3";
    let on = |msg: &'static str, mut val: Value| {
        val["assistantMessageID"] = msg.into();
        val
    };

    v.push((0.05, "session.prompted", json!({ "messageID": "msg_zzzzsim_u1", "text": "Diagnose the streaming stutter and show the smooth leaky-bucket fix" })));
    v.push((0.10, "session.execution.started", on(m1, json!({}))));
    v.push((0.12, "session.step.started", on(m1, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
    v.push((0.35, "session.reasoning.started", on(m1, json!({ "ordinal": 0 }))));
    v.push((0.40, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": "**Inspecting streaming pipeline**\n\nChecking server batch coalescing and growth stack physics." }))));
    v.push((0.95, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": "\n\n**Verifying table column springs**\n\nChecking horizontal resize springs and bottom borders." }))));
    v.push((1.40, "session.reasoning.ended", on(m1, json!({ "ordinal": 0 }))));

    for (i, tool) in [
        json!({ "id": "call_sim_1", "name": "read", "input": { "filePath": "crates/session-view/src/line_reveal.rs" }, "output": "ok", "title": "line_reveal.rs" }),
        json!({ "id": "call_sim_2", "name": "read", "input": { "filePath": "crates/rune-core/src/growth.rs" }, "output": "ok", "title": "growth.rs" }),
        json!({ "id": "call_sim_3", "name": "read", "input": { "filePath": "crates/rune-kit/src/markdown/table.rs" }, "output": "ok", "title": "table.rs" }),
        json!({ "id": "call_sim_4", "name": "grep", "input": { "pattern": "wrap_greedy" }, "output": "4 matches", "title": "wrap_greedy" }),
        json!({ "id": "call_sim_5", "name": "grep", "input": { "pattern": "growth_card" }, "output": "6 matches", "title": "growth_card" }),
    ].into_iter().enumerate() {
        let t0 = 1.48 + i as f64 * 0.28;
        v.push((t0, "session.tool.input.started", on(m1, tool.clone())));
        v.push((t0 + 0.02, "session.tool.called", on(m1, tool.clone())));
        v.push((t0 + 0.20, "session.tool.success", on(m1, tool)));
    }
    v.push((2.92, "session.step.ended", on(m1, json!({ "finish": "tool-calls" }))));

    v.push((3.00, "session.step.started", on(m2, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
    let t1 = stream_batched(&mut v, m2, PROSE_TURN_1, 3.04, tok_per_sec, batch_ms, bursty);
    v.push((t1 + 0.08, "session.step.ended", on(m2, json!({ "finish": "stop" }))));
    v.push((t1 + 0.08, "session.execution.succeeded", on(m2, json!({}))));

    if two_turns {
        let p2 = t1 + 0.90;
        v.push((p2, "session.prompted", json!({ "messageID": "msg_zzzzsim_u2", "text": "Verify bottom-pinned overflow scrolling and the 0.20 s disclosures" })));
        v.push((p2 + 0.04, "session.execution.started", on(m3, json!({}))));
        v.push((p2 + 0.08, "session.step.started", on(m3, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
        let t2 = stream_batched(&mut v, m3, PROSE_TURN_2, p2 + 0.14, tok_per_sec, batch_ms, bursty);
        v.push((t2 + 0.08, "session.step.ended", on(m3, json!({ "finish": "stop" }))));
        v.push((t2 + 0.08, "session.execution.succeeded", on(m3, json!({}))));
    }
    v
}

/// Variant 4: dedicated streaming table where columns progressively widen across rows.
fn table_resize_script(tok_per_sec: f64, batch_ms: f64) -> Vec<(f64, &'static str, Value)> {
    let mut v = Vec::new();
    let m1 = "msg_zzzzsim_tbl1";
    let on = |msg: &'static str, mut val: Value| {
        val["assistantMessageID"] = msg.into();
        val
    };
    v.push((0.05, "session.prompted", json!({ "messageID": "msg_zzzzsim_utbl", "text": "Stream a table whose columns progressively widen as rows arrive" })));
    v.push((0.12, "session.execution.started", on(m1, json!({}))));
    v.push((0.15, "session.step.started", on(m1, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
    let t1 = stream_batched(&mut v, m1, TABLE_RESIZE_PROSE, 0.22, tok_per_sec, batch_ms, false);
    v.push((t1 + 0.08, "session.step.ended", on(m1, json!({ "finish": "stop" }))));
    v.push((t1 + 0.08, "session.execution.succeeded", on(m1, json!({}))));
    v
}

/// Variant 5: complete end-to-end showcase of every timeline transition in one choreographed run.
fn all_transitions_script(tok_per_sec: f64, batch_ms: f64) -> Vec<(f64, &'static str, Value)> {
    let mut v = Vec::new();
    let on = |msg: &'static str, mut val: Value| {
        val["assistantMessageID"] = msg.into();
        val
    };
    // Turn 1: Working fade-in -> Thinking + heading -> bash (WordMorph "Waiting for shell") ->
    // prose + live table column glide + closed code-block ending -> still-frame Working -> Copy
    let m1 = "msg_zzzztr_1";
    let m2 = "msg_zzzztr_2";
    v.push((0.05, "session.prompted", json!({ "messageID": "msg_zzzztr_u1", "text": "Walk through every timeline transition: Thinking, shell morph, table glide, code landing" })));
    v.push((0.10, "session.execution.started", on(m1, json!({}))));
    v.push((0.12, "session.step.started", on(m1, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
    v.push((0.35, "session.reasoning.started", on(m1, json!({ "ordinal": 0 }))));
    v.push((0.40, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": "**Auditing every transition**\n\nChecking unified Working <-> Thinking rollover." }))));
    v.push((0.95, "session.reasoning.delta", on(m1, json!({ "ordinal": 0, "delta": "\n\n**Checking odometer & table borders**\n\nVerifying rolling counts and rounded card frames." }))));
    v.push((1.40, "session.reasoning.ended", on(m1, json!({ "ordinal": 0 }))));
    for (i, tool) in [
        json!({ "id": "call_tr_r1", "name": "read", "input": { "filePath": "crates/session-view/src/working.rs" }, "output": "ok", "title": "working.rs" }),
        json!({ "id": "call_tr_r2", "name": "read", "input": { "filePath": "crates/session-view/src/turns/view.rs" }, "output": "ok", "title": "view.rs" }),
        json!({ "id": "call_tr_g1", "name": "grep", "input": { "pattern": "odometer" }, "output": "3 matches", "title": "odometer" }),
    ].into_iter().enumerate() {
        let t0 = 1.46 + i as f64 * 0.28;
        v.push((t0, "session.tool.input.started", on(m1, tool.clone())));
        v.push((t0 + 0.02, "session.tool.called", on(m1, tool.clone())));
        v.push((t0 + 0.20, "session.tool.success", on(m1, tool)));
    }
    let bash = json!({ "id": "call_tr_bash", "name": "bash", "input": { "command": "cargo test -p rune-core growth" }, "output": "20 passed; 0 failed", "title": "cargo test" });
    v.push((2.32, "session.tool.input.started", on(m1, bash.clone())));
    v.push((2.34, "session.tool.called", on(m1, bash.clone())));
    v.push((2.95, "session.tool.success", on(m1, bash)));
    v.push((3.02, "session.step.ended", on(m1, json!({ "finish": "tool-calls" }))));

    v.push((3.10, "session.step.started", on(m2, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
    let t1 = stream_batched(&mut v, m2, CODE_ENDING_PROSE, 3.16, tok_per_sec, batch_ms, false);
    v.push((t1 + 0.06, "session.step.ended", on(m2, json!({ "finish": "stop" }))));
    v.push((t1 + 0.06, "session.execution.succeeded", on(m2, json!({}))));

    // Turn 2: Stopped (Esc / Interrupted) turn -> Working exits 90 ms, Copy + Interrupted enter 60..160 ms
    let p2 = t1 + 0.90;
    let m3 = "msg_zzzztr_3";
    v.push((p2, "session.prompted", json!({ "messageID": "msg_zzzztr_u2", "text": "Show an interrupted turn (Esc)" })));
    v.push((p2 + 0.05, "session.execution.started", on(m3, json!({}))));
    v.push((p2 + 0.08, "session.step.started", on(m3, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
    let t2 = stream_batched(&mut v, m3, INTERRUPTED_PROSE, p2 + 0.14, tok_per_sec, batch_ms, false);
    v.push((t2 + 0.04, "session.step.ended", on(m3, json!({ "finish": "aborted" }))));
    v.push((t2 + 0.04, "session.execution.aborted", on(m3, json!({}))));

    // Turn 3: Tool-only turn (no prose reply) -> Working exits and empty 36 pt lane collapses cleanly
    let p3 = t2 + 0.85;
    let m4 = "msg_zzzztr_4";
    let read_only = json!({ "id": "call_tr_read", "name": "read", "input": { "filePath": "crates/session-view/src/working.rs" }, "output": "ok", "title": "working.rs" });
    v.push((p3, "session.prompted", json!({ "messageID": "msg_zzzztr_u3", "text": "Run a tool-only turn so the empty status lane collapses cleanly" })));
    v.push((p3 + 0.05, "session.execution.started", on(m4, json!({}))));
    v.push((p3 + 0.08, "session.step.started", on(m4, json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }))));
    v.push((p3 + 0.14, "session.tool.input.started", on(m4, read_only.clone())));
    v.push((p3 + 0.16, "session.tool.called", on(m4, read_only.clone())));
    v.push((p3 + 0.55, "session.tool.success", on(m4, read_only)));
    v.push((p3 + 0.62, "session.step.ended", on(m4, json!({ "finish": "stop" }))));
    v.push((p3 + 0.62, "session.execution.succeeded", on(m4, json!({}))));
    v
}

/// Variant 6: ultra-fast 5 s multi-tool turn (1-line commentary -> grouped reads/shells -> inline-code fix).
fn flash_multi_tool_script(tok_per_sec: f64, batch_ms: f64) -> Vec<(f64, &'static str, Value)> {
    let mut v = Vec::new();
    let on = |msg: &'static str, mut val: Value| {
        val["assistantMessageID"] = msg.into();
        val
    };
    let (m1, m2, m3, m4) = ("msg_zzzzfl_1", "msg_zzzzfl_2", "msg_zzzzfl_3", "msg_zzzzfl_4");
    let model = json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } });
    v.push((0.05, "session.prompted", json!({ "messageID": "msg_zzzzfl_u1", "text": "here's a failing test in src/demo-bug - can you find and fix it?" })));
    v.push((0.10, "session.execution.started", on(m1, json!({}))));
    v.push((0.12, "session.step.started", on(m1, model.clone())));
    let mut t = stream_batched(&mut v, m1, FLASH_STEP_1, 0.22, tok_per_sec, batch_ms, false);
    for (i, file) in ["package.json", "src/duration.ts", "src/index.ts", "test/duration.test.ts", "tsconfig.json", "README.md"].into_iter().enumerate() {
        let id = format!("call_fl_r{i}");
        let tool = json!({ "id": id, "name": "read", "input": { "filePath": file }, "output": "ok", "title": file });
        let t0 = t + 0.02 + i as f64 * 0.07;
        v.push((t0, "session.tool.input.started", on(m1, tool.clone())));
        v.push((t0 + 0.01, "session.tool.called", on(m1, tool.clone())));
        v.push((t0 + 0.05, "session.tool.success", on(m1, tool)));
    }
    t += 0.50;
    let sh1 = json!({ "id": "call_fl_sh1", "name": "bash", "input": { "command": "bun test" }, "output": "1 fail", "title": "bun test" });
    v.push((t, "session.tool.input.started", on(m1, sh1.clone())));
    v.push((t + 0.01, "session.tool.called", on(m1, sh1.clone())));
    v.push((t + 0.16, "session.tool.success", on(m1, sh1)));
    v.push((t + 0.18, "session.step.ended", on(m1, json!({ "finish": "tool-calls" }))));

    t += 0.22;
    v.push((t, "session.step.started", on(m2, model.clone())));
    t = stream_batched(&mut v, m2, FLASH_STEP_2, t + 0.02, tok_per_sec, batch_ms, false);
    let ed = json!({ "id": "call_fl_ed1", "name": "edit", "input": { "filePath": "src/duration.ts" }, "output": "edited", "title": "duration.ts" });
    v.push((t + 0.02, "session.tool.input.started", on(m2, ed.clone())));
    v.push((t + 0.03, "session.tool.called", on(m2, ed.clone())));
    v.push((t + 0.10, "session.tool.success", on(m2, ed)));
    let sh2 = json!({ "id": "call_fl_sh2", "name": "bash", "input": { "command": "bun test" }, "output": "2 pass", "title": "bun test" });
    v.push((t + 0.12, "session.tool.input.started", on(m2, sh2.clone())));
    v.push((t + 0.13, "session.tool.called", on(m2, sh2.clone())));
    v.push((t + 0.26, "session.tool.success", on(m2, sh2)));
    v.push((t + 0.28, "session.step.ended", on(m2, json!({ "finish": "tool-calls" }))));

    t += 0.32;
    v.push((t, "session.step.started", on(m3, model.clone())));
    t = stream_batched(&mut v, m3, FLASH_STEP_3, t + 0.02, tok_per_sec, batch_ms, false);
    v.push((t + 0.04, "session.step.ended", on(m3, json!({ "finish": "tool-calls" }))));

    t += 0.08;
    v.push((t, "session.step.started", on(m4, model)));
    t = stream_batched(&mut v, m4, FLASH_FINAL, t + 0.02, tok_per_sec, batch_ms, false);
    v.push((t + 0.06, "session.step.ended", on(m4, json!({ "finish": "stop" }))));
    v.push((t + 0.06, "session.execution.succeeded", on(m4, json!({}))));
    v
}

fn settle(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
}

fn open_with_knobs(s: &mut App, tx: &mut Play<App>) {
    open_inner(s, tx, false);
}

fn open(s: &mut App, tx: &mut Play<App>) {
    open_inner(s, tx, true);
}

fn open_inner(s: &mut App, tx: &mut Play<App>, apply_variant_defaults: bool) {
    if s.fixture_run.fixture["stream"]["played"] != true {
        s.finish_stream();
    }
    let v = *s.fixture_run.variant;
    let (def_tok, def_batch, bursty, two_turns) = match v {
        1 => (180.0, 32.0, false, true),
        2 => (18.0, 100.0, false, false),
        3 => (65.0, 100.0, true, false),
        4 => (65.0, 32.0, false, false),
        5 => (95.0, 32.0, false, false),
        6 => (220.0, 24.0, false, false),
        _ => (65.0, 100.0, false, true),
    };
    if apply_variant_defaults {
        s.diag.knobs.set(&PACER, 0.0);
        s.diag.knobs.set(&SIM_TOK_S, def_tok as f32);
        s.diag.knobs.set(&SIM_BATCH_MS, def_batch as f32);
    }
    let tok_s = f64::from(s.diag.knobs.get(&SIM_TOK_S)).max(10.0);
    let batch_ms = f64::from(s.diag.knobs.get(&SIM_BATCH_MS)).max(0.0);

    let id = sid(s);
    let at = *s.clock + 0.15;
    let events = match v {
        4 => table_resize_script(tok_s, batch_ms),
        5 => all_transitions_script(tok_s, batch_ms),
        6 => flash_multi_tool_script(tok_s, batch_ms),
        _ => script(tok_s, batch_ms, bursty, two_turns),
    };
    for (t, ty, mut d) in events {
        d["sessionID"] = id.clone().into();
        s.schedule(at + t, ty, d);
    }
    // Variant 5 also exercises the 0.20 s disclosure & shell springs after the timeline turns finish.
    if v == 5 {
        s.settings.tab_layout = crate::settings::TabLayout::Vertical;
        *s.sidebar_open = true;
        tx.after(7.8, toggle_last_tool_group);
        tx.after(8.5, toggle_last_tool_group);
        tx.after(9.2, |s, tx| { s.toggle_sidebar(tx); });
        tx.after(9.9, |s, tx| { s.toggle_sidebar(tx); });
        tx.after(10.6, |s, tx| { s.toggle_side_region(tx); });
        tx.after(11.3, |s, tx| { s.toggle_side_region(tx); });
    }
    s.wake_at_playback();
}

fn toggle_last_tool_group(s: &mut App, tx: &mut Play<App>) {
    let Some(t) = s.transcripts.get(&sid(s)) else { return };
    let mut steps = Vec::new();
    for m in &t.messages {
        match m {
            Message::Assistant(a) => steps.push(a),
            _ => steps.clear(),
        }
    }
    let key = turns::fold(&steps, false).into_iter().rev().find_map(|b| match b {
        Block::Group { key, .. } => Some(key),
        _ => None,
    });
    if let Some(k) = key {
        let trigger = format!("{k}/trigger");
        session_view::disclosure::press_fold(s, tx, &k, &k, &trigger, 0.0);
    }
}

fn toggle_bottom_demo(s: &mut App, tx: &mut Play<App>) {
    tx.animated();
    let id = sid(s);
    if !s.bottom_open() {
        s.open_side_tab_for_session(&id, crate::review::REVIEW_KEY, Some(crate::panels::SessionPane::Bottom), false, false);
    } else {
        s.toggle_bottom_region(&mut rune::Tx::default());
    }
}

fn cycle_pacer(s: &mut App, _: &mut Play<App>) {
    let cur = s.diag.knobs.get(&PACER).round() as usize;
    s.diag.knobs.set(&PACER, ((cur + 1) % 2) as f32);
}

fn toggle_batch(s: &mut App, tx: &mut Play<App>) {
    let cur = s.diag.knobs.get(&SIM_BATCH_MS);
    let next = if cur > 50.0 { 32.0 } else if cur > 5.0 { 0.0 } else { 100.0 };
    s.diag.knobs.set(&SIM_BATCH_MS, next);
    open_with_knobs(s, tx);
}

const SIM_GROUP: Group = Group::new(
    "Timeline simulator",
    "real-timeline",
    &[PACER, FEATHER, WORD_FADE_S, ROW_GROWTH, SIM_TOK_S, SIM_BATCH_MS, FOLD_MOTION, FOLD_FEATHER],
)
.under("Prototypes");

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Prototypes/Timeline (real)", scene: settle, knobs: &[], keys: KEYS, variants: &[] }
        .knobs(&[SIM_GROUP, session_view::experiments::GROUP])
        .variants(VARIANTS),
]);
