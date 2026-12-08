//! The storybook's Thinking toggle story (Timeline › Thinking toggle): a running turn ending on a
//! live `Thinking <heading>` status lane below a folded tool group. O toggles the live thinking
//! disclosure open and shut; R replays opening and closing at the timeline's pinned end. Recorded
//! headless with `--playground 'Timeline/Thinking toggle' --stage-only --video out.mp4`.

use opencode_kit::model::{Assistant, Message, Part, ToolStatus};
use rune::{Play, Tx};
use session_view::TimelineHost;

use crate::App;
use crate::stories::{Story, Trigger, replay, sid};

const USER_ID: &str = "msg_zzthink_u";
const ASST_ID: &str = "msg_zzthink_a";
const ROW_KEY: &str = "tail-msg_zzthink_u";
const THOUGHT_KEY: &str = "r-msg_zzthink_a-0";
const HOLD_KEY: &str = "tail-msg_zzthink_u/lane";

const VARIANTS: &[(&str, usize)] = &[("Tall (pinned end)", 0), ("Short (pinned end)", 1)];

const SHORT_REASONING_TEXT: &str = "\
**Refining Sticky Gutter**

I've determined the bottom sticky gutter renders only when docked at the bottom and visible. Focusing now on the right rail design, with a width of `44 pt`, full height, and a left border.";

const REASONING_TEXT: &str = "\
**Analyzing Line Count**

I've just observed the return value indicating `charts.rs` exceeded the line limit by a single line. Thankfully, an immediate check prevented an issue! Consequently, I'm now structuring to split the `charts` module into `charts/mod.rs` for shared palette helpers and `vertical_tape` and `charts/histogram.rs`.

**Reorganizing Chart Modules**

I'm now restructuring the `charts` module into `charts/mod.rs`, `charts/expanded.rs`, aiming for under ~430 lines each to ensure ample space for polishing. Then, I plan to develop `view/mod.rs`, `view/right.rs`, and `view/bottom.rs`, paying close attention to the design beforehand, especially the `right_reserved_w` and `right_gutter` functions.

**Refining Sticky Gutter**

I've determined the bottom sticky gutter renders only when docked at the bottom and visible. I've also incorporated shared helpers and noted the absence of close buttons. I'm focusing now on the right rail design, with a width of `44 pt`, full height, and a left border. The entire rail is clickable, expanding and contracting on command.";

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'o', label: "Toggle live Thinking", run: |s, tx| toggle(s, tx) },
];

fn setup(s: &mut App) {
    s.finish_stream();
    let id = sid(s);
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
            completed: None,
            parts: parts.into(),
            ..Default::default()
        }));
    }
    s.running.insert(id);
}

fn toggle(s: &mut App, tx: &mut Tx) {
    let default_open = s.timeline_detail().expanded(session_view::detail::Category::Thinking);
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
