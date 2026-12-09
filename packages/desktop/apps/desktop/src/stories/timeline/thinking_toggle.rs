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

const VARIANTS: &[(&str, usize)] = &[
    ("Tall (pinned end)", 0),
    ("Short (pinned end)", 1),
    ("Silent after subagent", 2),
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
                    completed: Some(1_500),
                },
                Part::Tool {
                    id: "call_think_sub".into(),
                    name: "subagent".into(),
                    status: ToolStatus::Completed,
                    title: "Release health watch".into(),
                    files: vec![],
                    payload: opencode_kit::model::ToolPayload::new(
                        "subagent",
                        json!({ "agent": "general", "description": "Release health watch", "background": true }),
                        json!({ "sessionID": CHILD_ID, "status": "running" }),
                    ),
                },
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
                completed: Some(2_400),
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

fn setup(s: &mut App) {
    s.finish_stream();
    let id = sid(s);
    if *s.fixture_run.variant == 2 {
        setup_silent(s, &id);
        return;
    }
    s.running.remove(CHILD_ID);
    if let Some(t) = s.transcripts.get_mut(&id) {
        t.messages.push(Message::User {
            id: USER_ID.into(),
            text: "Split the chart module cleanly and verify every guardrail passes.".into(),
        });
        let parts = vec![
            Part::Tool {
                id: "call_think_r1".into(),
                name: "read".into(),
                status: ToolStatus::Completed,
                title: "src/charts.rs".into(),
                files: vec![],
                payload: opencode_kit::model::ToolPayload::new("read", serde_json::Value::Null, serde_json::Value::Null),
            },
            Part::Tool {
                id: "call_think_s1".into(),
                name: "shell".into(),
                status: ToolStatus::Completed,
                title: "pwsh scripts/guardrails.ps1".into(),
                files: vec![],
                payload: opencode_kit::model::ToolPayload::new("shell", serde_json::Value::Null, serde_json::Value::Null),
            },
            Part::Tool {
                id: "call_think_e1".into(),
                name: "edit".into(),
                status: ToolStatus::Completed,
                title: "src/charts/mod.rs".into(),
                files: vec![],
                payload: opencode_kit::model::ToolPayload::new("edit", serde_json::Value::Null, serde_json::Value::Null),
            },
            Part::Reasoning {
                text: if *s.fixture_run.variant == 1 { SHORT_REASONING_TEXT } else { REASONING_TEXT }.into(),
                started: 1_000,
                completed: None,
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
    if *s.fixture_run.variant == 2 {
        crate::disclosure::toggle_group_rows(SILENT_GROUP_KEY.into(), 120.0, 2)(s, tx);
        return;
    }
    let hint = if *s.fixture_run.variant == 1 { 120.0 } else { 420.0 };
    crate::disclosure::set_in_row::<App>(THOUGHT_KEY.into(), default_open, ROW_KEY.into(), HOLD_KEY.into(), hint)(s, tx);
}

fn open(s: &mut App, tx: &mut Play<App>) {
    setup(s);
    tx.after(1.0, |s, tx| toggle(s, tx));
    tx.after(2.2, |s, tx| toggle(s, tx));
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Thinking toggle", KEYS).variants(VARIANTS),
]);
