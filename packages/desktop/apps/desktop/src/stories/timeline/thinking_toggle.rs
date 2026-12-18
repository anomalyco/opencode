//! The storybook's Thinking toggle story (Timeline › Thinking toggle): a running turn ending on a
//! live `Thinking <heading>` status lane below a folded tool group, plus the silent-observation
//! sequence (`Thought` -> `Started` subagent -> job registration notice -> settled `Thought`
//! while the subagent runs). O toggles the trailing thought disclosure open and shut; R replays
//! opening and closing at the timeline's pinned end. Recorded headless with
//! `--playground 'Timeline/Thinking toggle' --stage-only --video out.mp4`.

use opencode_kit::model::{Assistant, Message, Notice, NoticeKind, Part, ToolPayload, ToolStatus};
use rune::{Play, Tx};
use serde_json::json;
use session_view::TimelineHost;

use crate::App;
use crate::stories::scenes::seed_subagents;
use crate::stories::{Story, Trigger, replay, scroll_key, sid};

const USER_ID: &str = "msg_zzthink_u";
const ASST_ID: &str = "msg_zzthink_a";
const ASST2_ID: &str = "msg_zzthink_a2";
const CHILD_ID: &str = "ses_zzthink_child";
const ROW_KEY: &str = "tail-msg_zzthink_u";
const THOUGHT_KEY: &str = "r-msg_zzthink_a-0";
const HOLD_KEY: &str = "tail-msg_zzthink_u/lane";
const SILENT_GROUP_KEY: &str = "c-msg_zzthink_notice";

const GROUP_ROW_KEY: &str = "c-msg_zzthink_g1-0";
const PROMPT_THOUGHT_ROW_KEY: &str = "c-msg_zzthink_t11-0";
const PROMPT_THOUGHT_KEY: &str = "r-msg_zzthink_t11-0";
const PROMPT_THOUGHT_HOLD_KEY: &str = "r-msg_zzthink_t11-0/head";
const SUB_THOUGHT_ROW_KEY: &str = "c-msg_zzthink_a-0";
const SUB_THOUGHT_HOLD_KEY: &str = "r-msg_zzthink_a-0/head";

const VARIANTS: &[(&str, usize)] = &[
    ("Tall (pinned end)", 0),
    ("Short (pinned end)", 1),
    ("Silent after subagent", 2),
    ("Fold above prompt", 3),
    ("Fold above live subagents", 4),
    ("Stuck header above prompt", 5),
    ("Disclosure reverse", 6),
];

const SHORT_REASONING_TEXT: &str = "\
**Refining Sticky Gutter**

I've determined the bottom sticky gutter renders only when docked at the bottom and visible. Focusing now on the right rail design, with a width of `44 pt`, full height, and a left border.";

const SILENT_TASK_TEXT: &str = "\
**Initiating Task Execution**

Launching the background health check subagent so it can monitor the metrics independently while this session waits.";

const SILENT_OBSERVATION_TEXT: &str = "\
**Initiating Silent Observation**

I'm currently engaged in a silent observation. My focus right now is on the system, specifically to run a `release-health-watch` subagent. The intention is to end my turn silently, having observed the situation.";

const REASONING_TEXT: &str = "\
**Analyzing Line Count**

I've just observed the return value indicating `charts.rs` exceeded the line limit by a single line. Thankfully, an immediate check prevented an issue! Consequently, I'm now structuring to split the `charts` module into `charts/mod.rs` for shared palette helpers and `vertical_tape` and `charts/histogram.rs`.

**Reorganizing Chart Modules**

I'm now restructuring the `charts` module into `charts/mod.rs`, `charts/expanded.rs`, aiming for under ~430 lines each to ensure ample space for polishing. Then, I plan to develop `view/mod.rs`, `view/right.rs`, and `view/bottom.rs`, paying close attention to the design beforehand, especially the `right_reserved_w` and `right_gutter` functions.

**Refining Sticky Gutter**

I've determined the bottom sticky gutter renders only when docked at the bottom and visible. I've also incorporated shared helpers and noted the absence of close buttons. I'm focusing now on the right rail design, with a width of `44 pt`, full height, and a left border. The entire rail is clickable, expanding and contracting on command.";

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger::key('o', "Toggle trailing Thought", |s, tx| toggle(s, tx)),
];

fn user_msg(id: &str, text: &str) -> Message {
    Message::User { id: id.into(), text: text.into() }
}

fn idle_msg(id: &str) -> Message {
    Message::Notice(Notice { id: id.into(), kind: NoticeKind::Idle(None) })
}

fn reasoning_part(text: &str, started: i64, completed: Option<i64>) -> Part {
    Part::Reasoning { text: text.into(), started, completed: completed.into() }
}

fn assistant_msg(id: &str, completed: Option<i64>, parts: Vec<Part>) -> Message {
    Message::Assistant(Assistant { id: id.into(), completed: completed.into(), parts: parts.into(), ..Default::default() })
}

fn push_reasoning_assistant(
    msgs: &mut Vec<Message>,
    id: &str,
    times: (Option<i64>, i64, Option<i64>),
    text: &str,
    extra: Option<Part>,
) {
    let mut parts = vec![reasoning_part(text, times.1, times.2)];
    parts.extend(extra);
    msgs.push(assistant_msg(id, times.0, parts));
}

fn subagent_part(call_id: &str, child_id: &str, title: &str) -> Part {
    Part::tool(
        call_id,
        "subagent",
        ToolStatus::Completed,
        vec![],
        ToolPayload::new(
            "subagent",
            json!({ "agent": "general", "description": title, "background": true }),
            json!({ "sessionID": child_id, "status": "running" }),
        ),
    )
}

fn setup_silent(s: &mut App, id: &str) {
    let now = *s.now_ms;
    seed_subagents(s, id, "general", &[(CHILD_ID, "Release health watch", now, now)], true);
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.push(user_msg(USER_ID, "Spawn one background subagent (agent general, description \"Release health watch\") to check the metrics, then end your turn silently."));
        push_reasoning_assistant(&mut t.messages, ASST_ID, (Some(1_800), 1_000, Some(1_500)), SILENT_TASK_TEXT, Some(subagent_part("call_think_sub", CHILD_ID, "Release health watch")));
        t.messages.push(Message::Notice(Notice { id: "msg_zzthink_notice".into(), kind: NoticeKind::Text("Background job registered for release health watch.".into()) }));
        push_reasoning_assistant(&mut t.messages, ASST2_ID, (Some(2_500), 2_000, Some(2_400)), SILENT_OBSERVATION_TEXT, None);
        t.messages.push(idle_msg("msg_zzthink_idle"));
    }
    s.running.remove(id);
}

const GUARDRAIL_THOUGHT_TEXT: &str = "\
**Finalizing Guardrail Checks**

All crate boundaries and line limits are clean. Running the guardrail script before drafting the summary.";

const RELEASE_THOUGHT_TEXT: &str = "\
**Coordinating Release Checks**

Latency p99 and rack balance are nominal across all regions. Ready to hand off to the background watch.";

const FLEET_THOUGHT_TEXT: &str = "\
**Coordinating Subagent Fleet**

Splitting crate boundary checks and latency telemetry across three parallel subagents so neither waits on the other.";

fn setup_above_prompt(s: &mut App, id: &str) {
    s.running.remove(id);
    s.running.remove(CHILD_ID);
    s.timeline_fx.expanded.clear();
    s.timeline_fx.expanded.insert(GROUP_ROW_KEY.into());
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.clear();
        t.messages.push(user_msg("msg_zzthink_u1", "Run the guardrail checks before drafting the summary."));
        let guard = Part::tool("call_think_guard", "shell", ToolStatus::Completed, vec![], ToolPayload::new("shell", json!({ "command": "bash scripts/guardrails.sh" }), serde_json::Value::Null));
        push_reasoning_assistant(&mut t.messages, "msg_zzthink_g1", (Some(4_500), 1_000, Some(4_000)), GUARDRAIL_THOUGHT_TEXT, Some(guard));
        t.messages.push(idle_msg("msg_zzthink_idle1"));
        t.messages.push(user_msg("msg_zzthink_u2", "Check the release watch metrics next."));
        push_reasoning_assistant(&mut t.messages, "msg_zzthink_t11", (Some(16_200), 5_000, Some(16_000)), RELEASE_THOUGHT_TEXT, None);
        t.messages.push(idle_msg("msg_zzthink_idle2"));
        t.messages.push(user_msg("msg_zzthink_u3", "Launch the background watch subagents."));
    }
}

fn setup_live_subagents(s: &mut App, id: &str) {
    let now = *s.now_ms;
    seed_subagents(
        s,
        id,
        "general",
        &[
            ("ses_zzthink_sub1", "Audit crate boundaries", now, now),
            ("ses_zzthink_sub2", "Check wasm32 clock target", now, now),
            ("ses_zzthink_sub3", "Verify release health metrics", now, now),
        ],
        false,
    );
    s.timeline_fx.expanded.clear();
    s.timeline_fx.expanded.insert(THOUGHT_KEY.into());
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.clear();
        t.messages.push(user_msg(USER_ID, "Audit the workspace crates and release metrics in parallel."));
        push_reasoning_assistant(&mut t.messages, ASST_ID, (None, 1_000, Some(12_000)), FLEET_THOUGHT_TEXT, Some(subagent_part("call_think_sub1", "ses_zzthink_sub1", "Audit crate boundaries")));
    }
    s.running.insert(id.to_owned());
    s.running.insert("ses_zzthink_sub1".into());
}

fn push_live_subagent(s: &mut App, id: &str, call_id: &str, child_id: &str, title: &str) {
    if let Some(t) = s.transcripts.get_mut(id)
        && let Some(Message::Assistant(a)) = t.messages.last_mut()
    {
        let mut parts = a.parts.to_vec();
        parts.push(subagent_part(call_id, child_id, title));
        a.parts = parts.into();
    }
    s.running.insert(child_id.to_owned());
}

const TALL_STUCK_THOUGHT: &str = "\
**Tracing Fold Geometry Across Virtual Spans**

1. Inspecting how `RowSpec::wrap_row` composes `.clip_soft(0.0)` with inter-row bottom room when a disclosure sits directly above a user prompt or divider.
2. Checking `paint/build.rs` where `g.h` sets the row's outer border-box bottom `r[3]` before `clip_rect` and `row_mask` apply.
3. Checking `fold_hold.rs` where `fold_hidden_above` compares the shutting row's target height `to` against `header.target[3] - row.target[1] + 0.5`.
4. Verifying how `VirtualList` anchors visible rows (`ext > 0.0`) when older history pages prepend above the first visible turn.
5. Auditing joined user bubble runs (`joined_row_face(\"bubble\")`) so consecutive steers remain adjacent direct stack children (`prev + 1 == at`).
6. Checking `Drum` face widths during open/close transitions when a long thought heading swaps to a short settled duration (`11s`).
7. Confirming `arrow` horizontal layout motion matches `Drum`'s `.width_leads()` spring so the chevron never lags into incoming words.
8. Measuring `Marks` resting heights and `RowShell::highlighted` bounds so neither includes empty inter-turn space below a row.
9. Testing Reduce Motion (`--prefer reduce-motion`) to confirm instant height cuts leave zero residual body pixels or delayed pops.
10. Ready to collapse from a stuck header position while the next turn's prompt sits visible below.";

fn setup_stuck_above_prompt(s: &mut App, id: &str) {
    s.running.remove(id);
    s.running.remove(CHILD_ID);
    s.timeline_fx.expanded.clear();
    s.timeline_fx.expanded.insert(PROMPT_THOUGHT_KEY.into());
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.clear();
        t.messages.push(user_msg("msg_zzthink_u1", "Audit the fold and scroll-hold geometry from first principles."));
        push_reasoning_assistant(&mut t.messages, "msg_zzthink_t11", (Some(16_200), 5_000, Some(16_000)), TALL_STUCK_THOUGHT, None);
        t.messages.push(idle_msg("msg_zzthink_idle2"));
        t.messages.push(user_msg("msg_zzthink_u2", "Summarize the findings and open the pull request."));
        for k in 0..8 {
            t.messages.push(assistant_msg(
                &format!("msg_zzthink_fill_{k}"),
                Some(20_000 + k * 1_000),
                vec![Part::Text { text: format!("Verification step {}: confirmed frame-accurate alignment across dark, light, and reduced-motion captures.", k + 1).into() }],
            ));
        }
    }
}

const REVERSE_GROUP_KEY: &str = "c-msg_zzthink_rev-0";

fn setup_disclosure_reverse(s: &mut App, id: &str) {
    s.running.remove(CHILD_ID);
    s.timeline_fx.expanded.clear();
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.clear();
        t.messages.push(user_msg(USER_ID, "Audit every disclosure spring reversal across a tall tool group and trailing thought."));
        let mut parts: Vec<Part> = (0..18)
            .map(|i| {
                Part::tool(
                    format!("call_rev_{i:02}"),
                    "read",
                    ToolStatus::Completed,
                    vec![],
                    ToolPayload::new("read", json!({ "path": format!("crates/session-view/src/part_{i:02}.rs") }), serde_json::Value::Null),
                )
            })
            .collect();
        parts.push(reasoning_part(REASONING_TEXT, 1_000, None));
        t.messages.push(assistant_msg("msg_zzthink_rev", None, parts));
    }
    s.running.insert(id.to_owned());
}

fn setup(s: &mut App) {
    s.finish_stream();
    let id = sid(s);
    match *s.fixture_run.variant {
        2 => return setup_silent(s, &id),
        3 => return setup_above_prompt(s, &id),
        4 => return setup_live_subagents(s, &id),
        5 => return setup_stuck_above_prompt(s, &id),
        6 => return setup_disclosure_reverse(s, &id),
        _ => {}
    }
    s.running.remove(CHILD_ID);
    if let Some(t) = s.transcripts.get_mut(&id) {
        t.messages.push(user_msg(USER_ID, "Split the chart module cleanly and verify every guardrail passes."));
        let mut parts: Vec<Part> = [("call_think_r1", "read"), ("call_think_s1", "shell"), ("call_think_e1", "edit")]
            .into_iter()
            .map(|(call, name)| Part::tool(call, name, ToolStatus::Completed, vec![], ToolPayload::new(name, serde_json::Value::Null, serde_json::Value::Null)))
            .collect();
        let text = if *s.fixture_run.variant == 1 { SHORT_REASONING_TEXT } else { REASONING_TEXT };
        parts.push(reasoning_part(text, 1_000, None));
        t.messages.push(assistant_msg(ASST_ID, None, parts));
    }
    s.running.insert(id);
}

fn toggle_thought(s: &mut App, tx: &mut Tx, key: &str, row: &str, hold: &str, hint: f32) {
    let default_open = s.timeline_detail().expanded(session_view::detail::Category::Thinking);
    crate::disclosure::set_in_row::<App>(key.into(), default_open, row.into(), hold.into(), hint)(s, tx);
}

fn collapse_thought(s: &mut App, tx: &mut Tx, key: &str, row: &str, hold: &str, hint: f32) {
    let default_open = s.timeline_detail().expanded(session_view::detail::Category::Thinking);
    crate::disclosure::collapse_in_row::<App>(key.into(), default_open, row.into(), hold.into(), hint)(s, tx);
}

fn toggle(s: &mut App, tx: &mut Tx) {
    match *s.fixture_run.variant {
        2 => crate::disclosure::toggle_group_rows(SILENT_GROUP_KEY.into(), 120.0, 2)(s, tx),
        3 => crate::disclosure::toggle_group_rows(GROUP_ROW_KEY.into(), 64.0, 2)(s, tx),
        6 => crate::disclosure::toggle_group_rows(REVERSE_GROUP_KEY.into(), 504.0, 18)(s, tx),
        5 => toggle_thought(s, tx, PROMPT_THOUGHT_KEY, PROMPT_THOUGHT_ROW_KEY, PROMPT_THOUGHT_HOLD_KEY, 360.0),
        4 => toggle_thought(s, tx, THOUGHT_KEY, SUB_THOUGHT_ROW_KEY, SUB_THOUGHT_HOLD_KEY, 120.0),
        v => toggle_thought(s, tx, THOUGHT_KEY, ROW_KEY, HOLD_KEY, if v == 1 { 120.0 } else { 420.0 }),
    }
}

fn open(s: &mut App, tx: &mut Play<App>) {
    setup(s);
    match *s.fixture_run.variant {
        3 => {
            tx.after(0.35, |s, tx| toggle(s, tx));
            tx.after(0.95, |s, tx| toggle_thought(s, tx, PROMPT_THOUGHT_KEY, PROMPT_THOUGHT_ROW_KEY, PROMPT_THOUGHT_HOLD_KEY, 100.0));
            tx.after(1.55, |s, tx| collapse_thought(s, tx, PROMPT_THOUGHT_KEY, PROMPT_THOUGHT_ROW_KEY, PROMPT_THOUGHT_HOLD_KEY, 100.0));
        }
        4 => {
            let id1 = sid(s);
            let id2 = id1.clone();
            tx.after(0.35, |s, tx| toggle(s, tx));
            tx.after(0.43, move |s, _| push_live_subagent(s, &id1, "call_think_sub2", "ses_zzthink_sub2", "Check wasm32 clock target"));
            tx.after(0.53, move |s, _| push_live_subagent(s, &id2, "call_think_sub3", "ses_zzthink_sub3", "Verify release health metrics"));
            tx.after(1.15, |s, tx| toggle(s, tx));
            tx.after(1.70, |s, tx| collapse_thought(s, tx, THOUGHT_KEY, SUB_THOUGHT_ROW_KEY, SUB_THOUGHT_HOLD_KEY, 120.0));
        }
        5 => {
            let scroll_id = scroll_key(s);
            tx.after(0.12, move |s, tx| {
                let sid = sid(s);
                s.timeline_fx.ends.set_at_end(&sid, false);
                tx.instant();
                tx.scroll_to_y(scroll_id.clone(), 220.0);
            });
            tx.after(0.45, |s, tx| toggle(s, tx));
        }
        6 => {
            for t in [0.35, 0.44, 0.56] {
                tx.after(t, |s, tx| toggle(s, tx));
            }
            for t in [1.30, 1.39, 1.51] {
                tx.after(t, |s, tx| toggle_thought(s, tx, "r-msg_zzthink_rev-0", ROW_KEY, HOLD_KEY, 420.0));
            }
        }
        _ => {
            tx.after(1.0, |s, tx| toggle(s, tx));
            tx.after(2.2, |s, tx| toggle(s, tx));
        }
    }
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Thinking toggle", KEYS).variants(VARIANTS),
]);
