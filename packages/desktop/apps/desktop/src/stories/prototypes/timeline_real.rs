//! Prototypes/Timeline (real): realistic full-width OpenCode timeline simulator & transition showcase.
//!
//! Plays real multi-block agent turns through the shipping OpenCode timeline, scroll view,
//! Markdown renderer, C^2 `GrowTrack`, smooth horizontal streaming table resize, and still-frame
//! `Working -> Copy` handoff choreography.

use rune::Play;
use rune_knobs::{Group, Knob};
use serde_json::json;
use session_view::disclosure::{FOLD_FEATHER, FOLD_MOTION};
use session_view::experiments::{FEATHER, PACER, WORD_FADE_S};
use session_view::knobs::ROW_GROWTH;

use crate::App;
use crate::stories::{Story, Trigger, last_tool_group_key, replay, sid};

use super::{Ev, on, play, push_tool, push_turn_done, step_started, think};

/// Simulated server batch flush interval in ms (0 = unbatched per-word, 32 = fast flush, 100 = legacy).
pub const SIM_BATCH_MS: Knob = Knob::new("Server batch ms", 0.0, 160.0, 100.0)
    .step(4.0)
    .about("Simulated server delta batch interval in ms");

/// Simulated model output speed in tokens per second (roughly 0.75 words/tok).
pub const SIM_TOK_S: Knob = Knob::new("Model tok/s", 10.0, 240.0, 65.0)
    .step(5.0)
    .about("Simulated model throughput in tokens per second");

const KEYS: &[Trigger] = &[
    replay(|s, tx| open(s, tx, true)),
    Trigger::key('i', "Print reply scan totals", |_, _| {
        eprintln!("Reply discovery: {:?}", session_view::timeline::take_reply_scans());
    }),
    Trigger::key('g', "Replay keeping current knobs", |s, tx| open(s, tx, false)),
    Trigger::key('p', "Toggle Drip / Off pacer", cycle_pacer),
    Trigger::key('b', "Toggle 100ms / 32ms batch", toggle_batch),
    Trigger::key('t', "Toggle tool disclosure (0.20s)", toggle_last_tool_group),
    Trigger::key('s', "Toggle sidebar (0.20s)", |s, tx| { s.toggle_sidebar(tx); }),
    Trigger::key('f', "Toggle right panel (0.20s)", |s, tx| { s.toggle_side_region(tx); }),
    Trigger::key('d', "Toggle bottom dock (0.20s)", toggle_bottom_demo),
];

pub const VARIANTS: &[(&str, usize)] = &[
    ("Smooth 65 tok/s (100ms batch)", 0), ("Fast 180 tok/s (32ms batch)", 1), ("Slow 18 tok/s (100ms batch)", 2), ("Bursty + stalls (100ms batch)", 3),
    ("Table column resize (live)", 4), ("All transitions (end-to-end)", 5), ("Ultra-fast 5s multi-tool (220 tok/s)", 6),
    ("Reply only", 7), ("Reply in one delta", 8), ("Transitions without toggles", 9),
    ("Transitions with disclosure", 10), ("Transitions with shell", 11), ("Reply corrected at end", 12),
    ("Mermaid: stream → settle", 13), ("Mermaid: close and end together", 14),
    ("Mermaid: unclosed at EOF", 15), ("Mermaid: two fences", 16),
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
fn stream_batched(out: &mut Vec<Ev>, msg: &'static str, text: &str, start_t: f64, tok_per_sec: f64, batch_ms: f64, bursty: bool) -> f64 {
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

    out.push((start_t, "session.text.started", on(msg, json!({ "ordinal": 0 }))));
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
            out.push((t, "session.text.delta", on(msg, json!({ "ordinal": 0, "delta": std::mem::take(&mut buf) }))));
            next_flush = t + batch_s;
        }
    }
    if !buf.is_empty() {
        t += batch_s * 0.5;
        out.push((t, "session.text.delta", on(msg, json!({ "ordinal": 0, "delta": buf }))));
    }
    out.push((t + 0.02, "session.text.ended", on(msg, json!({ "ordinal": 0 }))));
    t + 0.02
}

fn push_step_started(v: &mut Vec<Ev>, msg: &'static str, t: f64) {
    v.push((t, "session.step.started", on(msg, step_started("claude-opus-5-5"))));
}

fn push_turn_start(v: &mut Vec<Ev>, user_id: &str, text: &str, msg: &'static str, timing: (f64, f64, f64)) {
    v.push((timing.0, "session.prompted", json!({ "messageID": user_id, "text": text })));
    v.push((timing.0 + timing.1, "session.execution.started", on(msg, json!({}))));
    push_step_started(v, msg, timing.0 + timing.2);
}

fn script(tok_per_sec: f64, batch_ms: f64, bursty: bool, two_turns: bool) -> Vec<Ev> {
    let mut v = Vec::new();
    let (m1, m2, m3) = ("msg_zzzzsim_1", "msg_zzzzsim_2", "msg_zzzzsim_3");

    push_turn_start(&mut v, "msg_zzzzsim_u1", "Diagnose the streaming stutter and show the smooth leaky-bucket fix", m1, (0.05, 0.05, 0.07));
    think(&mut v, m1, 0, 0.35, &[
        (0.40, "**Inspecting streaming pipeline**\n\nChecking server batch coalescing and growth stack physics."),
        (0.95, "\n\n**Verifying table column springs**\n\nChecking horizontal resize springs and bottom borders."),
    ], 1.40);
    for (i, tool) in [
        json!({ "id": "call_sim_1", "name": "read", "input": { "filePath": "crates/session-view/src/line_reveal.rs" }, "output": "ok", "title": "line_reveal.rs" }),
        json!({ "id": "call_sim_2", "name": "read", "input": { "filePath": "crates/rune-core/src/growth.rs" }, "output": "ok", "title": "growth.rs" }),
        json!({ "id": "call_sim_3", "name": "read", "input": { "filePath": "crates/rune-kit/src/markdown/table.rs" }, "output": "ok", "title": "table.rs" }),
        json!({ "id": "call_sim_4", "name": "grep", "input": { "pattern": "wrap_greedy" }, "output": "4 matches", "title": "wrap_greedy" }),
        json!({ "id": "call_sim_5", "name": "grep", "input": { "pattern": "growth_card" }, "output": "6 matches", "title": "growth_card" }),
    ].into_iter().enumerate() {
        push_tool(&mut v, m1, 1.48 + i as f64 * 0.28, 0.02, 0.20, tool);
    }
    v.push((2.92, "session.step.ended", on(m1, json!({ "finish": "tool-calls" }))));

    push_step_started(&mut v, m2, 3.00);
    let t1 = stream_batched(&mut v, m2, PROSE_TURN_1, 3.04, tok_per_sec, batch_ms, bursty);
    push_turn_done(&mut v, m2, t1 + 0.08);

    if two_turns {
        let p2 = t1 + 0.90;
        push_turn_start(&mut v, "msg_zzzzsim_u2", "Verify bottom-pinned overflow scrolling and the 0.20 s disclosures", m3, (p2, 0.04, 0.08));
        let t2 = stream_batched(&mut v, m3, PROSE_TURN_2, p2 + 0.14, tok_per_sec, batch_ms, bursty);
        push_turn_done(&mut v, m3, t2 + 0.08);
    }
    v
}

/// Variant 4: dedicated streaming table where columns progressively widen across rows.
fn table_resize_script(tok_per_sec: f64, batch_ms: f64) -> Vec<Ev> {
    let mut v = Vec::new();
    let m1 = "msg_zzzzsim_tbl1";
    push_turn_start(&mut v, "msg_zzzzsim_utbl", "Stream a table whose columns progressively widen as rows arrive", m1, (0.05, 0.07, 0.10));
    let t1 = stream_batched(&mut v, m1, TABLE_RESIZE_PROSE, 0.22, tok_per_sec, batch_ms, false);
    push_turn_done(&mut v, m1, t1 + 0.08);
    v
}

enum DiagramEnd { Prose, CloseAndEnd, Eof, SecondFence }

/// Leave half an arrow on screen long enough to see whether the first drawing holds.
/// The lead-in crosses the Markdown prefix threshold; the last branch changes layout.
fn mermaid_script(ending: DiagramEnd) -> Vec<Ev> {
    let mut v = Vec::new();
    let msg = "msg_zzzzsim_graph";
    push_turn_start(&mut v, "msg_zzzzsim_path", "Show the main path and the fallback.", msg, (0.05, 0.07, 0.10));
    v.push((0.20, "session.text.started", on(msg, json!({ "ordinal": 0 }))));
    let mut delta = |t, text: &str| {
        v.push((t, "session.text.delta", on(msg, json!({ "ordinal": 0, "delta": text }))));
    };
    delta(0.25, "The main path runs from A to C. If B fails, the request takes a longer route.\n\n");
    delta(0.60, "```mermaid\nflowchart LR\n");
    delta(0.95, "A --> B\n");
    delta(1.40, "B --");
    delta(2.25, "> C\n");
    delta(2.75, "B --> D[Retry with backoff] --> E[Check the response] --> F[Notify the caller]\n");
    let end = match ending {
        DiagramEnd::Prose => {
            delta(3.50, "```\n\n");
            delta(4.10, "Both routes start at **A**.");
            4.45
        }
        DiagramEnd::CloseAndEnd => {
            delta(3.50, "```");
            3.50
        }
        DiagramEnd::Eof => {
            delta(3.50, "F --> G");
            3.90
        }
        DiagramEnd::SecondFence => {
            delta(3.50, "```\n\nThe return path:\n\n```mermaid\nflowchart TD\n");
            delta(4.00, "C --> B\n");
            delta(4.45, "B --> A\n");
            delta(5.00, "```");
            5.25
        }
    };
    v.push((end, "session.text.ended", on(msg, json!({ "ordinal": 0 }))));
    push_turn_done(&mut v, msg, end + 0.08);
    v
}

enum Delivery { Stream, Single, Correction }

/// Same reply and final footer, either paced or delivered in one event. Replay with
/// --prefer reduce-motion to isolate the cost of the transitions.
fn reply_script(tok: f64, batch: f64, delivery: Delivery) -> Vec<Ev> {
    let mut v = Vec::new();
    let msg = "msg_zzzzsim_reply";
    push_turn_start(&mut v, "msg_zzzzsim_prompt", "Show the streaming example", msg, (0.05, 0.07, 0.10));
    let body = format!("{PROSE_TURN_1}\n\n{CODE_ENDING_PROSE}").replace('\n', "\r\n");
    let draft = match delivery {
        // Same byte count, but an earlier URL changes and the nested fence never closes.
        Delivery::Correction => body.replace("example.com", "example.org").replace("```rust", "> ```rs").replace("\r\n```", "\r\n~~~"),
        _ => body.clone(),
    };
    let end = stream_batched(&mut v, msg, &draft, 0.22, tok, batch, false);
    match delivery {
        Delivery::Stream => {}
        Delivery::Single => {
            v.retain(|(_, name, _)| *name != "session.text.delta");
            v.insert(v.len() - 1, (end - 0.02, "session.text.delta", on(msg, json!({ "ordinal": 0, "delta": body }))));
        }
        Delivery::Correction => {
            v.pop();
            v.push((end, "session.text.ended", on(msg, json!({ "ordinal": 0, "text": body }))));
        }
    }
    push_turn_done(&mut v, msg, end + 0.08);
    v
}

/// Variant 5: complete end-to-end showcase of every timeline transition in one choreographed run.
fn all_transitions_script(tok_per_sec: f64, batch_ms: f64) -> Vec<Ev> {
    let mut v = Vec::new();
    // Turn 1: Working fade-in -> Thinking + heading -> bash (WordMorph "Waiting for shell") ->
    // prose + live table column glide + closed code-block ending -> still-frame Working -> Copy
    let (m1, m2, m3, m4) = ("msg_zzzztr_1", "msg_zzzztr_2", "msg_zzzztr_3", "msg_zzzztr_4");
    push_turn_start(&mut v, "msg_zzzztr_u1", "Walk through every timeline transition: Thinking, shell morph, table glide, code landing", m1, (0.05, 0.05, 0.07));
    think(&mut v, m1, 0, 0.35, &[
        (0.40, "**Auditing every transition**\n\nChecking unified Working <-> Thinking rollover."),
        (0.95, "\n\n**Checking odometer & table borders**\n\nVerifying rolling counts and rounded card frames."),
    ], 1.40);
    for (i, tool) in [
        json!({ "id": "call_tr_r1", "name": "read", "input": { "filePath": "crates/session-view/src/working.rs" }, "output": "ok", "title": "working.rs" }),
        json!({ "id": "call_tr_r2", "name": "read", "input": { "filePath": "crates/session-view/src/turns/view.rs" }, "output": "ok", "title": "view.rs" }),
        json!({ "id": "call_tr_g1", "name": "grep", "input": { "pattern": "odometer" }, "output": "3 matches", "title": "odometer" }),
    ].into_iter().enumerate() {
        push_tool(&mut v, m1, 1.46 + i as f64 * 0.28, 0.02, 0.20, tool);
    }
    push_tool(&mut v, m1, 2.32, 0.02, 0.63, json!({ "id": "call_tr_bash", "name": "bash", "input": { "command": "cargo test -p rune-core growth" }, "output": "20 passed; 0 failed", "title": "cargo test" }));
    v.push((3.02, "session.step.ended", on(m1, json!({ "finish": "tool-calls" }))));

    push_step_started(&mut v, m2, 3.10);
    let t1 = stream_batched(&mut v, m2, CODE_ENDING_PROSE, 3.16, tok_per_sec, batch_ms, false);
    push_turn_done(&mut v, m2, t1 + 0.06);

    // Turn 2: Stopped (Esc / Interrupted) turn -> Working exits 90 ms, Copy + Interrupted enter 60..160 ms
    let p2 = t1 + 0.90;
    push_turn_start(&mut v, "msg_zzzztr_u2", "Show an interrupted turn (Esc)", m3, (p2, 0.05, 0.08));
    let t2 = stream_batched(&mut v, m3, INTERRUPTED_PROSE, p2 + 0.14, tok_per_sec, batch_ms, false);
    v.push((t2 + 0.04, "session.step.ended", on(m3, json!({ "finish": "aborted" }))));
    v.push((t2 + 0.04, "session.execution.aborted", on(m3, json!({}))));

    // Turn 3: Tool-only turn (no prose reply) -> Working exits and empty 36 pt lane collapses cleanly
    let p3 = t2 + 0.85;
    push_turn_start(&mut v, "msg_zzzztr_u3", "Run a tool-only turn so the empty status lane collapses cleanly", m4, (p3, 0.05, 0.08));
    push_tool(&mut v, m4, p3 + 0.14, 0.02, 0.41, json!({ "id": "call_tr_read", "name": "read", "input": { "filePath": "crates/session-view/src/working.rs" }, "output": "ok", "title": "working.rs" }));
    push_turn_done(&mut v, m4, p3 + 0.62);
    v
}

/// Variant 6: ultra-fast 5 s multi-tool turn (1-line commentary -> grouped reads/shells -> inline-code fix).
fn flash_multi_tool_script(tok_per_sec: f64, batch_ms: f64) -> Vec<Ev> {
    let mut v = Vec::new();
    let (m1, m2, m3, m4) = ("msg_zzzzfl_1", "msg_zzzzfl_2", "msg_zzzzfl_3", "msg_zzzzfl_4");
    push_turn_start(&mut v, "msg_zzzzfl_u1", "here's a failing test in src/demo-bug - can you find and fix it?", m1, (0.05, 0.05, 0.07));
    let mut t = stream_batched(&mut v, m1, FLASH_STEP_1, 0.22, tok_per_sec, batch_ms, false);
    for (i, file) in ["package.json", "src/duration.ts", "src/index.ts", "test/duration.test.ts", "tsconfig.json", "README.md"].into_iter().enumerate() {
        let tool = json!({ "id": format!("call_fl_r{i}"), "name": "read", "input": { "filePath": file }, "output": "ok", "title": file });
        push_tool(&mut v, m1, t + 0.02 + i as f64 * 0.07, 0.01, 0.05, tool);
    }
    t += 0.50;
    push_tool(&mut v, m1, t, 0.01, 0.16, json!({ "id": "call_fl_sh1", "name": "bash", "input": { "command": "bun test" }, "output": "1 fail", "title": "bun test" }));
    v.push((t + 0.18, "session.step.ended", on(m1, json!({ "finish": "tool-calls" }))));

    t += 0.22;
    push_step_started(&mut v, m2, t);
    t = stream_batched(&mut v, m2, FLASH_STEP_2, t + 0.02, tok_per_sec, batch_ms, false);
    push_tool(&mut v, m2, t + 0.02, 0.01, 0.08, json!({ "id": "call_fl_ed1", "name": "edit", "input": { "filePath": "src/duration.ts" }, "output": "edited", "title": "duration.ts" }));
    push_tool(&mut v, m2, t + 0.12, 0.01, 0.14, json!({ "id": "call_fl_sh2", "name": "bash", "input": { "command": "bun test" }, "output": "2 pass", "title": "bun test" }));
    v.push((t + 0.28, "session.step.ended", on(m2, json!({ "finish": "tool-calls" }))));

    t += 0.32;
    push_step_started(&mut v, m3, t);
    t = stream_batched(&mut v, m3, FLASH_STEP_3, t + 0.02, tok_per_sec, batch_ms, false);
    v.push((t + 0.04, "session.step.ended", on(m3, json!({ "finish": "tool-calls" }))));

    t += 0.08;
    push_step_started(&mut v, m4, t);
    t = stream_batched(&mut v, m4, FLASH_FINAL, t + 0.02, tok_per_sec, batch_ms, false);
    push_turn_done(&mut v, m4, t + 0.06);
    v
}

/// Plays the variant's script; `apply_variant_defaults` first resets the pacer and sim knobs to its defaults.
fn open(s: &mut App, tx: &mut Play<App>, apply_variant_defaults: bool) {
    if s.fixture_run.fixture["stream"]["played"] != true {
        s.finish_stream();
    }
    session_view::timeline::take_reply_scans();
    let v = *s.fixture_run.variant;
    let (def_tok, def_batch, build): (f64, f64, fn(f64, f64) -> Vec<Ev>) = match v {
        1 => (180.0, 32.0, |tok, batch| script(tok, batch, false, true)),
        2 => (18.0, 100.0, |tok, batch| script(tok, batch, false, false)),
        3 => (65.0, 100.0, |tok, batch| script(tok, batch, true, false)),
        4 => (65.0, 32.0, table_resize_script),
        5 | 9..=11 => (95.0, 32.0, all_transitions_script),
        7 => (95.0, 32.0, |tok, batch| reply_script(tok, batch, Delivery::Stream)),
        8 => (95.0, 32.0, |tok, batch| reply_script(tok, batch, Delivery::Single)),
        6 => (220.0, 24.0, flash_multi_tool_script),
        12 => (95.0, 32.0, |tok, batch| reply_script(tok, batch, Delivery::Correction)),
        13 => (65.0, 0.0, |_, _| mermaid_script(DiagramEnd::Prose)),
        14 => (65.0, 0.0, |_, _| mermaid_script(DiagramEnd::CloseAndEnd)),
        15 => (65.0, 0.0, |_, _| mermaid_script(DiagramEnd::Eof)),
        16 => (65.0, 0.0, |_, _| mermaid_script(DiagramEnd::SecondFence)),
        _ => (65.0, 100.0, |tok, batch| script(tok, batch, false, true)),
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
    play(s, &id, at, build(tok_s, batch_ms));
    // Same stream and clock for each combination of disclosure and shell changes.
    if matches!(v, 5 | 9..=11) {
        s.settings.tab_layout = crate::settings::TabLayout::Vertical;
        *s.sidebar_open = true;
    }
    if matches!(v, 5 | 10) {
        tx.after(7.8, toggle_last_tool_group);
        tx.after(8.5, toggle_last_tool_group);
    }
    if matches!(v, 5 | 11) {
        tx.after(9.2, |s, tx| { s.toggle_sidebar(tx); });
        tx.after(9.9, |s, tx| { s.toggle_sidebar(tx); });
        tx.after(10.6, |s, tx| { s.toggle_side_region(tx); });
        tx.after(11.3, |s, tx| { s.toggle_side_region(tx); });
    }
}

fn toggle_last_tool_group(s: &mut App, tx: &mut Play<App>) {
    if let Some(k) = last_tool_group_key(s) {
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
    open(s, tx, false);
}

const SIM_GROUP: Group =
    Group::new("Timeline simulator", "real-timeline", &[PACER, FEATHER, WORD_FADE_S, ROW_GROWTH, SIM_TOK_S, SIM_BATCH_MS, FOLD_MOTION, FOLD_FEATHER]).under("Prototypes");

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Prototypes/Timeline (real)", scene: crate::stories::scenes::open_settled, knobs: &[SIM_GROUP, session_view::experiments::GROUP], keys: KEYS, variants: VARIANTS },
]);
