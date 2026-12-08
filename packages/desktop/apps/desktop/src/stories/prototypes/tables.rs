//! `Prototypes/Tables`: live A/B comparison of Markdown table styling (`No Outer Stroke` v2 vs
//! official Electron `LegacyTray` vs PR #2567 `Flat`) on real-shape engineering tables inside the
//! desktop session timeline.

use rune::Play;
use serde_json::json;

use opencode_ui::readability::{self, TableLook};

use crate::App;
use crate::stories::{Trigger, replay, sid};

const VARIANTS: &[(&str, usize)] = &[
    ("No Outer Stroke · Ledger (4×6)", 0),
    ("Old Tray · Ledger (4×6)", 1),
    ("Flat #2567 · Ledger (4×6)", 2),
    ("Hug narrow (2×4)", 3),
    ("Units & pills (5×4)", 4),
    ("Wide scroll / fade (8×6)", 5),
    ("Ultra-wide (11×3)", 6),
    ("All scenarios", 7),
];

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger {
        key: '1',
        label: "No Outer Stroke (v2)",
        run: |_, _| readability::set_table_look(TableLook::ConsoleV2),
    },
    Trigger {
        key: '2',
        label: "Old Tray (Electron)",
        run: |_, _| readability::set_table_look(TableLook::LegacyTray),
    },
    Trigger {
        key: '3',
        label: "Flat (#2567)",
        run: |_, _| readability::set_table_look(TableLook::Flat),
    },
    Trigger {
        key: 't',
        label: "Cycle table look",
        run: |_, _| {
            let next = match readability::table_look() {
                TableLook::ConsoleV2 => TableLook::TonalTray,
                TableLook::TonalTray => TableLook::Hairline,
                TableLook::Hairline => TableLook::Flat,
                TableLook::Flat => TableLook::LegacyTray,
                TableLook::LegacyTray => TableLook::ConsoleV2,
            };
            readability::set_table_look(next);
        },
    },
    Trigger {
        key: 'm',
        label: "Light / Dark",
        run: |s, _| {
            s.settings.scheme = match s.settings.scheme {
                crate::settings::Scheme::Light => crate::settings::Scheme::Dark,
                _ => crate::settings::Scheme::Light,
            };
        },
    },
];

const LEDGER_PROMPT: &str = "Verify exact rendered MCP instruction tokens from the session state.";
const LEDGER_BODY: &str = "\
Running `instructions.ts` yields **7,094 exact rendered chars** (99.1% match against the context pane estimate):

| Server (`initial_values`) | Chars | Est. tok (`÷3.42`) | Est. tok (`÷4.0`) |
| --- | --- | --- | --- |
| **`media_synth`** | 4,221 | 1,236 | 1,055 |
| **`artifacts`** | 2,008 | 588 | 502 |
| **`mesh`** | 297 | 87 | 74 |
| **`strobe`** | — | 87 | 74 |
| **`rune`** | 229 | 67 | 57 |
| **Total** | **7,094** | **~2,074 (`2.0k`)** | **~1,774** |

Matched against provider prompt total with zero unattributed drift.";

const NARROW_PROMPT: &str = "Why does scrolling up jump back to the bottom while streaming?";
const NARROW_BODY: &str = "\
The timeline only tracks inputs it intercepts itself. After any other scroll up, the next layout change pulls you back to latest:

| How you scroll up from latest | Pulled back |
| --- | --- |
| Ctrl+Home | 1,807–1,853 px |
| PageUp while focus is on a tool header | 673 px |
| Drag the scrollbar thumb | 421 px |
| Middle-click and release, then autoscroll | 266 px |

Short 2-column tables make up **29%** of real replies — hugging content removes the empty gap between label and value.";

const UNITS_PROMPT: &str = "Break down resident memory from the live working-set scan.";
const UNITS_BODY: &str = "\
Page-level PTE scan on the live desktop process (**354–372 MB** working set):

| Bucket | Commit | Resident | Share | Reality |
| --- | --- | --- | --- | --- |
| **`Heap live`** (Rust + JS) | — | **~186 MB** | **~30%** | Grew from `81.9 MB` at launch → `211.4 MB` in `6.8 min` (`+129.5 MB`). |
| **`mimalloc` retained** | **~224 MB** | **~184 MB** | **~28%** | Arena holds `361.7 MB` commit across `2,654` fragmented slices. |
| **DX12 / GPU blocks** | **208.7 MB** | **119.1 MB** | **~18%** | `190.6 MB` `gpu_mapped` (`152 MB` VRAM + `82 MB` shared). |
| **Shared `.dll` images** | 484.8 MB | **130.6 MB** | **~20%** | `124.8 MB` is OS-shared (only `5.7 MB` private). |";

const WIDE_PROMPT: &str = "Where are the >5 ms frame breaches coming from in the recording?";
const WIDE_BODY: &str = "\
Breakdown of all **62 breaches** across 2,000 frames (`12.53 s` capture):

| Category | Count | Share | Range | Mean `view` | Mean `commit+apply` | Mean `paint+submit` | Mean alloc |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **Small `view` in heavy tab** | **26** | 42% | `5.09–6.85 ms` | `0.86 ms` | `1.42 ms` | `1.91 ms` | `1.31 MB` |
| **`plugin:perf` 4 Hz redraws** | **24** | 39% | `5.04–8.55 ms` | `1.40 ms` | `1.37 ms` | `1.93 ms` | `1.52 MB` |
| **`plugin:external` redraws** | **6** | 10% | `7.93–13.01 ms` | `3.02 ms` | `2.58 ms` | `2.39 ms` | `3.17 MB` |
| **Full tab switches** (`#1174`) | **3** | 5% | `22.12–28.37 ms` | `7.23 ms` | `7.40 ms` | `2.61 ms` | `11.58 MB` |
| **Text-shaping bursts** | **2** | 3% | `5.77–8.07 ms` | `0.35 ms` | `1.24 ms` | `2.38 ms` | `1.97 MB` |
| **`persist_tail` spike** | **1** | 2% | `5.32 ms` | `0` | `0` | `2.14 ms` | `1.00 MB` |";

const ULTRA_PROMPT: &str = "Is text shaping causing drag jank?";
const ULTRA_BODY: &str = "\
**No** — text averages **`0.32 ms`**. During the 12 s drag (`n = 719` frames), full Rust view rebuilds dominate:

| Drag frame tier | Count | Avg `work` | Max `work` | `view` | `commit` | `apply` | `paint` | `layout` | `text` | Avg alloc |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **`noView`** (live) | `255` (`35%`) | **`2.48 ms`** | `4.79 ms` | `0.00` | `0.00` | `0.00` | `0.95` | `0.00` | `0.00` | `0.08 MB` |
| **`smallView`** | `207` (`29%`) | **`5.64 ms`** | `9.07 ms` | `0.80` | `0.57` | `0.71` | `1.31` | `0.15` | `0.00` | `1.14 MB` |
| **`bigViewWithText`** | `257` (`36%`) | **`9.44 ms`** | **`19.21 ms`** | **`2.43`** | **`1.45`** | **`1.08`** | `1.46` | `0.52` | `0.32` | **`3.18 MB`** |

212 of 257 heavy frames had zero plugin calls — pure Rust view rebuilds.";

fn push_turn(s: &mut App, id: &str, tag: &str, prompt: &str, body: &str) {
    let user = format!("msg_zzzz_tbl_u_{tag}");
    let reply = format!("msg_zzzz_tbl_a_{tag}");
    s.apply_event("session.user.created", &json!({ "sessionID": id, "userMessageID": user, "text": prompt }));
    s.apply_event("session.execution.started", &json!({ "sessionID": id, "assistantMessageID": reply }));
    s.apply_event("session.step.started", &json!({
        "sessionID": id,
        "assistantMessageID": reply,
        "agent": "build",
        "model": { "id": "claude-opus-5-5", "providerID": "anthropic" },
    }));
    s.apply_event("session.text.started", &json!({ "sessionID": id, "assistantMessageID": reply, "ordinal": 0 }));
    s.apply_event("session.text.delta", &json!({ "sessionID": id, "assistantMessageID": reply, "ordinal": 0, "delta": body }));
    s.apply_event("session.text.ended", &json!({ "sessionID": id, "assistantMessageID": reply, "ordinal": 0 }));
    s.apply_event("session.step.succeeded", &json!({ "sessionID": id, "assistantMessageID": reply }));
    s.apply_event("session.execution.succeeded", &json!({ "sessionID": id, "assistantMessageID": reply }));
}

fn setup(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    s.running.clear();
    s.settings.smooth_timeline = Some(false);
    let v = *s.fixture_run.variant;
    readability::set_table_look(match v {
        1 => TableLook::LegacyTray,
        2 => TableLook::Flat,
        _ => TableLook::ConsoleV2,
    });

    let id = sid(s);
    match v {
        0..=2 => push_turn(s, &id, "ledger", LEDGER_PROMPT, LEDGER_BODY),
        3 => push_turn(s, &id, "narrow", NARROW_PROMPT, NARROW_BODY),
        4 => push_turn(s, &id, "units", UNITS_PROMPT, UNITS_BODY),
        5 => push_turn(s, &id, "wide", WIDE_PROMPT, WIDE_BODY),
        6 => push_turn(s, &id, "ultra", ULTRA_PROMPT, ULTRA_BODY),
        _ => {
            push_turn(s, &id, "ledger", LEDGER_PROMPT, LEDGER_BODY);
            push_turn(s, &id, "narrow", NARROW_PROMPT, NARROW_BODY);
            push_turn(s, &id, "units", UNITS_PROMPT, UNITS_BODY);
            push_turn(s, &id, "wide", WIDE_PROMPT, WIDE_BODY);
            push_turn(s, &id, "ultra", ULTRA_PROMPT, ULTRA_BODY);
        }
    }
}

fn open(s: &mut App, _: &mut Play<App>) {
    setup(s);
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Prototypes/Tables", KEYS).variants(VARIANTS),
]);