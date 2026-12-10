//! The storybook's Thinking toggle story (Timeline › Thinking toggle): a running turn ending on a
//! live `Thinking <heading>` status lane below a folded tool group, plus the silent-observation
//! sequence (`Thought` -> `Started` subagent -> `1 Notice` -> settled `Thought` while the
//! background subagent runs). O toggles the trailing thought disclosure open and shut; R replays
//! opening and closing at the timeline's pinned end. Recorded headless with
//! `--playground 'Timeline/Thinking toggle' --stage-only --video out.mp4`.

use opencode_kit::model::{Assistant, Message, Notice, NoticeKind, Part, SessionInfo, ToolStatus};
use rune::{Play, Tx};
use serde_json::json;
use session_view::TimelineHost;

use crate::App;
use crate::stories::{Story, Trigger, replay, sid};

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
    Trigger { key: 'o', label: "Toggle trailing Thought", run: |s, tx| toggle(s, tx) },
];

fn setup_silent(s: &mut App, id: &str) {
    let from = s.session(id).cloned().unwrap_or_default();
    if !s.sessions.iter().any(|info| info.id == CHILD_ID) {
        s.sessions.push(SessionInfo {
            id: CHILD_ID.into(),
            parent: Some(id.into()),
            project: from.project,
            directory: from.directory,
            title: "Release health watch".into(),
            agent: opencode_kit::model::intern_agent_opt("general"),
            created: *s.now_ms,
            updated: *s.now_ms,
            ..Default::default()
        });
    }
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.push(Message::User {
            id: USER_ID.into(),
            text: "Spawn one background subagent (agent general, description \"Release health watch\") to check the metrics, then end your turn silently.".into(),
        });
        t.messages.push(Message::Assistant(Assistant {
            id: ASST_ID.into(),
            completed: Some(1_800).into(),
            parts: vec![
                Part::Reasoning {
                    text: SILENT_TASK_TEXT.into(),
                    started: 1_000,
                    completed: Some(1_500).into(),
                },
                Part::tool(
                    "call_think_sub",
                    "subagent",
                    ToolStatus::Completed,
                    vec![],
                    opencode_kit::model::ToolPayload::new(
                        "subagent",
                        json!({ "agent": "general", "description": "Release health watch", "background": true }),
                        json!({ "sessionID": CHILD_ID, "status": "running" }),
                    ),
                ),
            ]
            .into(),
            ..Default::default()
        }));
        t.messages.push(Message::Notice(Notice {
            id: "msg_zzthink_notice".into(),
            kind: NoticeKind::Text("Background job registered for release health watch.".into()),
        }));
        t.messages.push(Message::Assistant(Assistant {
            id: ASST2_ID.into(),
            completed: Some(2_500).into(),
            parts: vec![Part::Reasoning {
                text: SILENT_OBSERVATION_TEXT.into(),
                started: 2_000,
                completed: Some(2_400).into(),
            }]
            .into(),
            ..Default::default()
        }));
        t.messages.push(Message::Notice(Notice {
            id: "msg_zzthink_idle".into(),
            kind: NoticeKind::Idle,
        }));
    }
    s.running.remove(id);
    s.running.insert(CHILD_ID.into());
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

fn ensure_child_session(s: &mut App, parent: &str, child_id: &str, title: &str) {
    let from = s.session(parent).cloned().unwrap_or_default();
    if !s.sessions.iter().any(|info| info.id == child_id) {
        s.sessions.push(SessionInfo {
            id: child_id.into(),
            parent: Some(parent.into()),
            project: from.project,
            directory: from.directory,
            title: title.into(),
            agent: opencode_kit::model::intern_agent_opt("general"),
            created: *s.now_ms,
            updated: *s.now_ms,
            ..Default::default()
        });
    }
}

fn subagent_part(call_id: &str, child_id: &str, title: &str) -> Part {
    Part::tool(
        call_id,
        "subagent",
        ToolStatus::Completed,
        vec![],
        opencode_kit::model::ToolPayload::new(
            "subagent",
            json!({ "agent": "general", "description": title, "background": true }),
            json!({ "sessionID": child_id, "status": "running" }),
        ),
    )
}

fn setup_above_prompt(s: &mut App, id: &str) {
    s.running.remove(id);
    s.running.remove(CHILD_ID);
    s.timeline_fx.expanded.clear();
    s.timeline_fx.expanded.insert(GROUP_ROW_KEY.into());
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.clear();
        t.messages.push(Message::User {
            id: "msg_zzthink_u1".into(),
            text: "Run the guardrail checks before drafting the summary.".into(),
        });
        t.messages.push(Message::Assistant(Assistant {
            id: "msg_zzthink_g1".into(),
            completed: Some(4_500).into(),
            parts: vec![
                Part::Reasoning {
                    text: GUARDRAIL_THOUGHT_TEXT.into(),
                    started: 1_000,
                    completed: Some(4_000).into(),
                },
                Part::tool(
                    "call_think_guard",
                    "shell",
                    ToolStatus::Completed,
                    vec![],
                    opencode_kit::model::ToolPayload::new(
                        "shell",
                        json!({ "command": "bash scripts/guardrails.sh" }),
                        serde_json::Value::Null,
                    ),
                ),
            ]
            .into(),
            ..Default::default()
        }));
        t.messages.push(Message::Notice(Notice {
            id: "msg_zzthink_idle1".into(),
            kind: NoticeKind::Idle,
        }));
        t.messages.push(Message::User {
            id: "msg_zzthink_u2".into(),
            text: "Check the release watch metrics next.".into(),
        });
        t.messages.push(Message::Assistant(Assistant {
            id: "msg_zzthink_t11".into(),
            completed: Some(16_200).into(),
            parts: vec![Part::Reasoning {
                text: RELEASE_THOUGHT_TEXT.into(),
                started: 5_000,
                completed: Some(16_000).into(),
            }]
            .into(),
            ..Default::default()
        }));
        t.messages.push(Message::Notice(Notice {
            id: "msg_zzthink_idle2".into(),
            kind: NoticeKind::Idle,
        }));
        t.messages.push(Message::User {
            id: "msg_zzthink_u3".into(),
            text: "Launch the background watch subagents.".into(),
        });
    }
}

fn setup_live_subagents(s: &mut App, id: &str) {
    ensure_child_session(s, id, "ses_zzthink_sub1", "Audit crate boundaries");
    ensure_child_session(s, id, "ses_zzthink_sub2", "Check wasm32 clock target");
    ensure_child_session(s, id, "ses_zzthink_sub3", "Verify release health metrics");
    s.timeline_fx.expanded.clear();
    s.timeline_fx.expanded.insert(THOUGHT_KEY.into());
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.clear();
        t.messages.push(Message::User {
            id: USER_ID.into(),
            text: "Audit the workspace crates and release metrics in parallel.".into(),
        });
        t.messages.push(Message::Assistant(Assistant {
            id: ASST_ID.into(),
            completed: None.into(),
            parts: vec![
                Part::Reasoning {
                    text: FLEET_THOUGHT_TEXT.into(),
                    started: 1_000,
                    completed: Some(12_000).into(),
                },
                subagent_part("call_think_sub1", "ses_zzthink_sub1", "Audit crate boundaries"),
            ]
            .into(),
            ..Default::default()
        }));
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
        t.messages.push(Message::User {
            id: "msg_zzthink_u1".into(),
            text: "Audit the fold and scroll-hold geometry from first principles.".into(),
        });
        t.messages.push(Message::Assistant(Assistant {
            id: "msg_zzthink_t11".into(),
            completed: Some(16_200).into(),
            parts: vec![Part::Reasoning {
                text: TALL_STUCK_THOUGHT.into(),
                started: 5_000,
                completed: Some(16_000).into(),
            }]
            .into(),
            ..Default::default()
        }));
        t.messages.push(Message::Notice(Notice {
            id: "msg_zzthink_idle2".into(),
            kind: NoticeKind::Idle,
        }));
        t.messages.push(Message::User {
            id: "msg_zzthink_u2".into(),
            text: "Summarize the findings and open the pull request.".into(),
        });
        for k in 0..8 {
            t.messages.push(Message::Assistant(Assistant {
                id: format!("msg_zzthink_fill_{k}"),
                completed: Some(20_000 + k * 1_000).into(),
                parts: vec![Part::Text {
                    text: format!("Verification step {}: confirmed frame-accurate alignment across dark, light, and reduced-motion captures.", k + 1),
                }]
                .into(),
                ..Default::default()
            }));
        }
    }
}

const REVERSE_GROUP_KEY: &str = "c-msg_zzthink_rev-0";

fn setup_disclosure_reverse(s: &mut App, id: &str) {
    s.running.remove(CHILD_ID);
    s.timeline_fx.expanded.clear();
    if let Some(t) = s.transcripts.get_mut(id) {
        t.messages.clear();
        t.messages.push(Message::User {
            id: USER_ID.into(),
            text: "Audit every disclosure spring reversal across a tall tool group and trailing thought.".into(),
        });
        let mut parts: Vec<Part> = (0..18)
            .map(|i| {
                let id_str = format!("call_rev_{i:02}");
                Part::tool(
                    id_str,
                    "read",
                    ToolStatus::Completed,
                    vec![],
                    opencode_kit::model::ToolPayload::new(
                        "read",
                        json!({ "path": format!("crates/session-view/src/part_{i:02}.rs") }),
                        serde_json::Value::Null,
                    ),
                )
            })
            .collect();
        parts.push(Part::Reasoning {
            text: REASONING_TEXT.into(),
            started: 1_000,
            completed: None.into(),
        });
        t.messages.push(Message::Assistant(Assistant {
            id: "msg_zzthink_rev".into(),
            completed: None.into(),
            parts: parts.into(),
            ..Default::default()
        }));
    }
    s.running.insert(id.to_owned());
}

fn setup(s: &mut App) {
    s.finish_stream();
    let id = sid(s);
    match *s.fixture_run.variant {
        2 => {
            setup_silent(s, &id);
            return;
        }
        3 => {
            setup_above_prompt(s, &id);
            return;
        }
        4 => {
            setup_live_subagents(s, &id);
            return;
        }
        5 => {
            setup_stuck_above_prompt(s, &id);
            return;
        }
        6 => {
            setup_disclosure_reverse(s, &id);
            return;
        }
        _ => {}
    }
    s.running.remove(CHILD_ID);
    if let Some(t) = s.transcripts.get_mut(&id) {
        t.messages.push(Message::User {
            id: USER_ID.into(),
            text: "Split the chart module cleanly and verify every guardrail passes.".into(),
        });
        let parts = vec![
            Part::tool("call_think_r1", "read", ToolStatus::Completed, vec![], opencode_kit::model::ToolPayload::new("read", serde_json::Value::Null, serde_json::Value::Null)),
            Part::tool("call_think_s1", "shell", ToolStatus::Completed, vec![], opencode_kit::model::ToolPayload::new("shell", serde_json::Value::Null, serde_json::Value::Null)),
            Part::tool("call_think_e1", "edit", ToolStatus::Completed, vec![], opencode_kit::model::ToolPayload::new("edit", serde_json::Value::Null, serde_json::Value::Null)),
            Part::Reasoning {
                text: if *s.fixture_run.variant == 1 { SHORT_REASONING_TEXT } else { REASONING_TEXT }.into(),
                started: 1_000,
                completed: None.into(),
            },
        ];
        t.messages.push(Message::Assistant(Assistant {
            id: ASST_ID.into(),
            completed: None.into(),
            parts: parts.into(),
            ..Default::default()
        }));
    }
    s.running.insert(id);
}

fn toggle(s: &mut App, tx: &mut Tx) {
    let default_open = s.timeline_detail().expanded(session_view::detail::Category::Thinking);
    match *s.fixture_run.variant {
        2 => crate::disclosure::toggle_group_rows(SILENT_GROUP_KEY.into(), 120.0, 2)(s, tx),
        3 => crate::disclosure::toggle_group_rows(GROUP_ROW_KEY.into(), 64.0, 2)(s, tx),
        6 => crate::disclosure::toggle_group_rows(REVERSE_GROUP_KEY.into(), 504.0, 18)(s, tx),
        5 => crate::disclosure::set_in_row::<App>(
            PROMPT_THOUGHT_KEY.into(),
            default_open,
            PROMPT_THOUGHT_ROW_KEY.into(),
            PROMPT_THOUGHT_HOLD_KEY.into(),
            360.0,
        )(s, tx),
        4 => crate::disclosure::set_in_row::<App>(
            THOUGHT_KEY.into(),
            default_open,
            SUB_THOUGHT_ROW_KEY.into(),
            SUB_THOUGHT_HOLD_KEY.into(),
            120.0,
        )(s, tx),
        _ => {
            let hint = if *s.fixture_run.variant == 1 { 120.0 } else { 420.0 };
            crate::disclosure::set_in_row::<App>(THOUGHT_KEY.into(), default_open, ROW_KEY.into(), HOLD_KEY.into(), hint)(s, tx);
        }
    }
}

fn open(s: &mut App, tx: &mut Play<App>) {
    setup(s);
    match *s.fixture_run.variant {
        3 => {
            tx.after(0.35, |s, tx| {
                crate::disclosure::toggle_group_rows(GROUP_ROW_KEY.into(), 64.0, 2)(s, tx);
            });
            tx.after(0.95, |s, tx| {
                let default_open = s.timeline_detail().expanded(session_view::detail::Category::Thinking);
                crate::disclosure::set_in_row::<App>(
                    PROMPT_THOUGHT_KEY.into(),
                    default_open,
                    PROMPT_THOUGHT_ROW_KEY.into(),
                    PROMPT_THOUGHT_HOLD_KEY.into(),
                    100.0,
                )(s, tx);
            });
            tx.after(1.55, |s, tx| {
                let default_open = s.timeline_detail().expanded(session_view::detail::Category::Thinking);
                crate::disclosure::collapse_in_row::<App>(
                    PROMPT_THOUGHT_KEY.into(),
                    default_open,
                    PROMPT_THOUGHT_ROW_KEY.into(),
                    PROMPT_THOUGHT_HOLD_KEY.into(),
                    100.0,
                )(s, tx);
            });
        }
        4 => {
            let id1 = sid(s);
            let id2 = id1.clone();
            tx.after(0.35, |s, tx| toggle(s, tx));
            tx.after(0.43, move |s, _| {
                push_live_subagent(s, &id1, "call_think_sub2", "ses_zzthink_sub2", "Check wasm32 clock target");
            });
            tx.after(0.53, move |s, _| {
                push_live_subagent(s, &id2, "call_think_sub3", "ses_zzthink_sub3", "Verify release health metrics");
            });
            tx.after(1.15, |s, tx| toggle(s, tx));
            tx.after(1.70, |s, tx| {
                let default_open = s.timeline_detail().expanded(session_view::detail::Category::Thinking);
                crate::disclosure::collapse_in_row::<App>(
                    THOUGHT_KEY.into(),
                    default_open,
                    SUB_THOUGHT_ROW_KEY.into(),
                    SUB_THOUGHT_HOLD_KEY.into(),
                    120.0,
                )(s, tx);
            });
        }
        5 => {
            let scroll_id = format!("scroll-{}", sid(s));
            tx.after(0.12, move |s, tx| {
                let sid = sid(s);
                s.timeline_fx.ends.set_at_end(&sid, false);
                tx.instant();
                tx.scroll_to_y(scroll_id.clone(), 220.0);
            });
            tx.after(0.45, |s, tx| toggle(s, tx));
        }
        6 => {
            let toggle_group = |s: &mut App, tx: &mut Tx| {
                crate::disclosure::toggle_group_rows(REVERSE_GROUP_KEY.into(), 504.0, 18)(s, tx);
            };
            let toggle_thought = |s: &mut App, tx: &mut Tx| {
                let default_open = s.timeline_detail().expanded(session_view::detail::Category::Thinking);
                crate::disclosure::set_in_row::<App>(
                    "r-msg_zzthink_rev-0".into(),
                    default_open,
                    ROW_KEY.into(),
                    HOLD_KEY.into(),
                    420.0,
                )(s, tx);
            };
            tx.after(0.35, move |s, tx| toggle_group(s, tx));
            tx.after(0.44, move |s, tx| toggle_group(s, tx));
            tx.after(0.56, move |s, tx| toggle_group(s, tx));
            tx.after(1.30, move |s, tx| toggle_thought(s, tx));
            tx.after(1.39, move |s, tx| toggle_thought(s, tx));
            tx.after(1.51, move |s, tx| toggle_thought(s, tx));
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
