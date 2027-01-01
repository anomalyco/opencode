//! `Prototypes/Tables`: live A/B comparison of Markdown table styling (`No Outer Stroke` v2 vs
//! official Electron `LegacyTray` vs PR #2567 `Flat`) on real-shape engineering tables inside the
//! desktop session timeline.

use opencode_ui::readability::{self, TableLook};

use crate::App;
use crate::stories::{Trigger, replay, sid};

use super::finished_turn;

const VARIANTS: &[(&str, usize)] = &[
    ("No Outer Stroke · Ledger (4×6)", 0), ("Old Tray · Ledger (4×6)", 1), ("Flat #2567 · Ledger (4×6)", 2), ("Hug narrow (2×4)", 3),
    ("Units & pills (5×4)", 4), ("Wide scroll / fade (8×6)", 5), ("Ultra-wide (11×3)", 6), ("All scenarios", 7),
    ("2-col prose (2×4)", 8), ("Right-only (3×4)", 9), ("Status matrix (7×4)", 10), ("Long tokens (3×4)", 11),
];

const KEYS: &[Trigger] = &[
    replay(|s, _| setup(s)),
    Trigger::key('1', "No Outer Stroke (v2)", |_, _| readability::set_table_look(TableLook::ConsoleV2)),
    Trigger::key('2', "Old Tray (Electron)", |_, _| readability::set_table_look(TableLook::LegacyTray)),
    Trigger::key('3', "Flat (#2567)", |_, _| readability::set_table_look(TableLook::Flat)),
    Trigger::key('t', "Cycle table look", |_, _| {
        readability::set_table_look(match readability::table_look() {
            TableLook::ConsoleV2 => TableLook::TonalTray,
            TableLook::TonalTray => TableLook::Hairline,
            TableLook::Hairline => TableLook::Flat,
            TableLook::Flat => TableLook::LegacyTray,
            TableLook::LegacyTray => TableLook::ConsoleV2,
        });
    }),
    Trigger::key('m', "Light / Dark", |s, _| {
        s.settings.scheme = match s.settings.scheme {
            crate::settings::Scheme::Light => crate::settings::Scheme::Dark,
            _ => crate::settings::Scheme::Light,
        };
    }),
];

/// The scenarios: each turn's id tag, prompt and reply.
static TURNS: [(&str, &str, &str); 9] = [
    ("ledger", "Verify exact rendered MCP instruction tokens from the session state.", "\
Running `instructions.ts` yields **7,094 exact rendered chars** (99.1% match against the context pane estimate):

| Server (`initial_values`) | Chars | Est. tok (`÷3.42`) | Est. tok (`÷4.0`) |
| --- | --- | --- | --- |
| **`media_synth`** | 4,221 | 1,236 | 1,055 |
| **`artifacts`** | 2,008 | 588 | 502 |
| **`mesh`** | 297 | 87 | 74 |
| **`strobe`** | — | 87 | 74 |
| **`rune`** | 229 | 67 | 57 |
| **Total** | **7,094** | **~2,074 (`2.0k`)** | **~1,774** |

Matched against provider prompt total with zero unattributed drift."),
    ("narrow", "Why does scrolling up jump back to the bottom while streaming?", "\
The timeline only tracks inputs it intercepts itself. After any other scroll up, the next layout change pulls you back to latest:

| How you scroll up from latest | Pulled back |
| --- | --- |
| Ctrl+Home | 1,807–1,853 px |
| PageUp while focus is on a tool header | 673 px |
| Drag the scrollbar thumb | 421 px |
| Middle-click and release, then autoscroll | 266 px |

Short 2-column tables make up **29%** of real replies — hugging content removes the empty gap between label and value."),
    ("units", "Break down resident memory from the live working-set scan.", "\
Page-level PTE scan on the live desktop process (**354–372 MB** working set):

| Bucket | Commit | Resident | Share | Reality |
| --- | --- | --- | --- | --- |
| **`Heap live`** (Rust + JS) | — | **~186 MB** | **~30%** | Grew from `81.9 MB` at launch → `211.4 MB` in `6.8 min` (`+129.5 MB`). |
| **`mimalloc` retained** | **~224 MB** | **~184 MB** | **~28%** | Arena holds `361.7 MB` commit across `2,654` fragmented slices. |
| **DX12 / GPU blocks** | **208.7 MB** | **119.1 MB** | **~18%** | `190.6 MB` `gpu_mapped` (`152 MB` VRAM + `82 MB` shared). |
| **Shared `.dll` images** | 484.8 MB | **130.6 MB** | **~20%** | `124.8 MB` is OS-shared (only `5.7 MB` private). |"),
    ("wide", "Where are the >5 ms frame breaches coming from in the recording?", "\
Breakdown of all **62 breaches** across 2,000 frames (`12.53 s` capture):

| Category | Count | Share | Range | Mean `view` | Mean `commit+apply` | Mean `paint+submit` | Mean alloc |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **Small `view` in heavy tab** | **26** | 42% | `5.09–6.85 ms` | `0.86 ms` | `1.42 ms` | `1.91 ms` | `1.31 MB` |
| **`plugin:perf` 4 Hz redraws** | **24** | 39% | `5.04–8.55 ms` | `1.40 ms` | `1.37 ms` | `1.93 ms` | `1.52 MB` |
| **`plugin:external` redraws** | **6** | 10% | `7.93–13.01 ms` | `3.02 ms` | `2.58 ms` | `2.39 ms` | `3.17 MB` |
| **Full tab switches** (`#1174`) | **3** | 5% | `22.12–28.37 ms` | `7.23 ms` | `7.40 ms` | `2.61 ms` | `11.58 MB` |
| **Text-shaping bursts** | **2** | 3% | `5.77–8.07 ms` | `0.35 ms` | `1.24 ms` | `2.38 ms` | `1.97 MB` |
| **`persist_tail` spike** | **1** | 2% | `5.32 ms` | `0` | `0` | `2.14 ms` | `1.00 MB` |"),
    ("ultra", "Is text shaping causing drag jank?", "\
**No** — text averages **`0.32 ms`**. During the 12 s drag (`n = 719` frames), full Rust view rebuilds dominate:

| Drag frame tier | Count | Avg `work` | Max `work` | `view` | `commit` | `apply` | `paint` | `layout` | `text` | Avg alloc |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **`noView`** (live) | `255` (`35%`) | **`2.48 ms`** | `4.79 ms` | `0.00` | `0.00` | `0.00` | `0.95` | `0.00` | `0.00` | `0.08 MB` |
| **`smallView`** | `207` (`29%`) | **`5.64 ms`** | `9.07 ms` | `0.80` | `0.57` | `0.71` | `1.31` | `0.15` | `0.00` | `1.14 MB` |
| **`bigViewWithText`** | `257` (`36%`) | **`9.44 ms`** | **`19.21 ms`** | **`2.43`** | **`1.45`** | **`1.08`** | `1.46` | `0.52` | `0.32` | **`3.18 MB`** |

212 of 257 heavy frames had zero plugin calls — pure Rust view rebuilds."),
    ("prose2", "Summarize the four rendering fixes from this pass.", "\
Each issue was fixed in place without changing the public plugin contract or adding extra configuration:

| Issue | Fix |
| --- | --- |
| **Stale scroll anchor on prepend** | Anchored the viewport to the first mounted message key before inserting older history rows, eliminating the jump when loading a previous page over a slow connection. |
| **Duplicate font fallback scan** | Cached missing-glyph lookups per font epoch instead of scanning system faces on every streamed chunk, cutting cold frame spikes when replies contain symbols or box-drawing characters. |
| **Clipped inline code ring** | Kept inline code padding symmetric inside wrapped lines and bound trailing punctuation to the preceding span so closing parentheses never land alone on a new line. |
| **Idle timer wakeups** | Stopped the progress ticker once the last active job settled, returning background windows to zero scheduled redraws until the next user event or server frame arrives. |

All four changes stay inside the reading column cleanly when prose is the dominant column."),
    ("right3", "How did the four CI shards finish on the latest commit?", "\
All four workspace shards completed on the latest commit (**25,465 / 25,488 passed**, `99.91%`):

| Shard | Result | Notes |
| --- | --- | --- |
| **Shard 1 (`foundation`)** | **`7,070 / 7,070` (`100.00%`)** + `objc` **`28 / 28`** | **`0` failures** in `72.3 s` — `audio`, `font`, `text`, `media`, `render`, `gpu`, `window`, `image`, `core`, `spell`, and `register` all green. |
| **Shard 2 (`core-suite`)** | **`14,281 / 14,303` (`99.85%`)** | Harness fix compiled cleanly. Remaining 22 failures are flagged by `surface_configure_outside_helper` and two stale cached font-weight fixtures. |
| **Shard 3 (`kit-and-web`)** | **`3,716 / 3,716` (`100.00%`)** | **`0` failures** in `32.4 s`. |
| **Shard 4 (`tools-matrix`)** | **`228/228` + `142/143`** | Stopped on 1 unrelated case-insensitive path collision in `crates/update/src/install/overlay.rs:430`. |

Expanding into the right gutter keeps the left reading spine aligned with the surrounding prose."),
    ("matrix7", "Compare the four structural options for the sound picker.", "\
Rated each option against the five layout criteria before picking one winner:

| Option | Simplicity | Progressive disclosure | Co-located controls | Fewest primitives | Hierarchy & restraint | Honest tradeoff |
| --- | :---: | :---: | :---: | :---: | :---: | --- |
| **A. Always-open form** (path input + browse + reset + tag on every row) | ❌ | ❌ | ✅ | ❌ | ❌ | Zero clicks to see a path box, but adds 25+ controls and tab stops for default users. |
| **B. Unified picker + inline custom bar** | ✅ | ✅ | ✅ | ✅ | ✅ | Custom rows grow by ~42 pt each; keeps 100% of default rows calm and makes pasted paths visible. |
| **C. Edit popover per event** (`Built-in` / `Custom` tabs in a dialog) | ✅ | ✅ | ✅ | ❌ | ✅ | Keeps custom rows one line tall, but hides paths and fallback errors behind an extra dialog layer. |
| **D. Advanced disclosure toggle** (hides subagents & custom paths) | ❌ | ❌ | ❌ | ❌ | ✅ | Slightly shorter default card, but hides subagents behind an arbitrary toggle and adds a mode. |

Once a table exceeds the right gutter, it centers evenly as a balanced plate."),
    ("tokens3", "Compare the auth library upgrade against the mock metadata server.", "\
Verified side by side against a local mock metadata server (`Content-Type: text/plain`):

| Check | `auth-client@10.5.0` | `auth-client@10.9.1` |
| --- | --- | --- |
| **Signed request header** | `Credential=undefined/20261130/us-east-1/service/request_v4` | `Credential=EXAMPLE_KEY_00000000/20261130/us-east-1/service/request_v4` |
| **Session header** | *(omitted / undefined)* | `example/session/payload/us-east-1/verified/0000000000000000` |
| **Exchange result** | **FAIL** — `invalid_grant / INVALID_CLIENT_ID` (caught as `MissingCredentialError`) | **PASS** — returned `example-verified-assertion-value` |
| **External config (`CONFIG_PATH` + `QUOTA_PROJECT_ID`)** | — | **PASS** — loaded custom config file, preserved `environment-quota`, empty stderr |

Wrapping long path tokens avoids pushing a 3-column table into horizontal scroll."),
];

fn push_turn(s: &mut App, id: &str, (tag, prompt, body): (&str, &str, &str)) {
    let ids = (format!("msg_zzzz_tbl_u_{tag}"), format!("msg_zzzz_tbl_a_{tag}"));
    finished_turn(s, id, (&ids.0, &ids.1), prompt, "claude-opus-5-5", body);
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
    let turns = match v {
        0..=2 => &TURNS[..1],
        3..=6 => &TURNS[v - 2..v - 1],
        8..=11 => &TURNS[v - 3..v - 2],
        _ => &TURNS[..],
    };
    for &turn in turns {
        push_turn(s, &id, turn);
    }
}

/// Wide session frame so all three table bleed regimes (in-column, right-only, centered) are
/// visible inside the playground instead of capping at the default 820 pt story card.
fn wide_session_view(s: &App, p: &session_view::palette::Pal) -> rune::El {
    crate::stories::frame(p, "story-session")
        .max_w(1360.0)
        .h_full()
        .max_h(820.0)
        .child(crate::view::story_session(s, p))
        .children(crate::popup::view(s, p))
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story {
        scene: |s| crate::stories::stage(s, wide_session_view),
        ..crate::stories::Story::session("Prototypes/Tables", KEYS)
    }
    .knobs(&[session_view::knobs::TABLES])
    .variants(VARIANTS),
]);
