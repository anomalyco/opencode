//! The storybook's Diff toggle story (Timeline › Diff toggle): a long session ending on an
//! `edit` card whose diff is collapsed at the timeline's pinned end. O toggles the file diff
//! open and shut; R replays opening bottom-up and closing across tall (`> 64` lines) and medium
//! (`<= 64` lines) diffs, mid-rise reversal, and scrolled-up top-down expansion.

use std::fmt::Write as _;

use opencode_kit::model::{Assistant, Message, Part, ToolPayload, ToolStatus};
use rune::{Play, Tx};
use serde_json::json;
use session_view::TimelineHost;

use crate::App;
use crate::stories::{Story, Trigger, replay, scroll_key, sid};

const FILE_PATH: &str = "src/net/scheduler.ts";
const CALL_ID: &str = "call_zzdiff_e1";
const DISC_KEY: &str = "tool:call_zzdiff_e1/file:src/net/scheduler.ts";
const ROW_KEY: &str = "tool-call_zzdiff_e1";
const HOLD_KEY: &str = "head/tool-call_zzdiff_e1";

const VARIANTS: &[(&str, usize)] = &[
    ("Tall (pinned end)", 0),
    ("Medium (pinned end)", 1),
    ("Mid-rise reversal", 2),
    ("Scrolled up (top-down)", 3),
];

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger::key('o', "Toggle file diff", |s, tx| toggle(s, tx)),
];

fn build_diff(lines: usize) -> (String, String, String) {
    let mut old = String::with_capacity(lines * 64);
    let mut new = String::with_capacity(lines * 64);
    let mut patch = String::with_capacity(lines * 72);
    writeln!(patch, "--- a/{FILE_PATH}").ok();
    writeln!(patch, "+++ b/{FILE_PATH}").ok();
    writeln!(patch, "@@ -1,{lines} +1,{lines} @@").ok();
    for i in 1..=lines {
        if i % 9 == 0 {
            let o = format!("  legacyDispatch({i});");
            let n = format!("  scheduleRetry({i}, backoffMs({i}));");
            writeln!(old, "{o}").ok();
            writeln!(new, "{n}").ok();
            writeln!(patch, "-{o}").ok();
            writeln!(patch, "+{n}").ok();
        } else {
            let line = format!("export function step{i}(state: State): number {{ return state.tick + {i}; }}");
            writeln!(old, "{line}").ok();
            writeln!(new, "{line}").ok();
            writeln!(patch, " {line}").ok();
        }
    }
    (old, new, patch)
}

fn setup(s: &mut App) {
    s.finish_stream();
    s.timeline_fx.expanded.clear();
    let mut detail = s.settings.timeline_detail;
    detail.set(
        session_view::detail::Category::Edit,
        session_view::detail::Activity { placement: session_view::detail::Placement::Separate, expanded: false },
    );
    s.settings.timeline_detail = detail;
    let id = sid(s);
    let lines = if *s.fixture_run.variant == 1 { 28 } else { 180 };
    let (before, after, diff) = build_diff(lines);
    let additions = lines / 9;
    let deletions = additions;
    if let Some(t) = s.transcripts.get_mut(&id) {
        t.messages.clear();
        for n in 0..8 {
            t.messages.push(Message::User {
                id: format!("msg_zzdiff_u{n}"),
                text: format!("Audit scheduler pass {n} and verify retry backoff bounds.").into(),
            });
            t.messages.push(Message::Assistant(Assistant {
                id: format!("msg_zzdiff_a{n}"),
                completed: Some(n as i64 + 1).into(),
                parts: vec![Part::Text {
                    text: format!("Pass {n} verified: jittered backoff holds under 30s.").into(),
                }]
                .into(),
                ..Default::default()
            }));
        }
        let input = json!({ "filePath": FILE_PATH, "oldString": before, "newString": after });
        let meta = json!({
            "diff": diff,
            "filediff": {
                "file": FILE_PATH,
                "before": before,
                "after": after,
                "additions": additions,
                "deletions": deletions,
            }
        });
        t.messages.push(Message::User {
            id: "msg_zzdiff_u_last".into(),
            text: "Update src/net/scheduler.ts with the new retry dispatcher.".into(),
        });
        t.messages.push(Message::Assistant(Assistant {
            id: "msg_zzdiff_a_last".into(),
            completed: Some(100).into(),
            parts: vec![
                Part::tool(CALL_ID, "edit", ToolStatus::Completed, vec![], ToolPayload::new("edit", input, meta)),
                Part::Text { text: "Updated `src/net/scheduler.ts` with `scheduleRetry`.".into() },
            ]
            .into(),
            ..Default::default()
        }));
    }
    s.running.remove(&id);
}

fn toggle(s: &mut App, tx: &mut Tx) {
    let default_open = s.timeline_detail().expanded(session_view::detail::Category::Edit);
    let opening = !crate::disclosure::is_open(s, DISC_KEY, default_open);
    if opening {
        crate::disclosure::open_file_diff(s, tx, DISC_KEY, default_open, ROW_KEY, HOLD_KEY, 0.0);
    } else {
        crate::disclosure::set_in_row::<App>(
            DISC_KEY.into(),
            default_open,
            ROW_KEY.into(),
            HOLD_KEY.into(),
            180.0 * 24.0,
        )(s, tx);
    }
}

fn open(s: &mut App, tx: &mut Play<App>) {
    setup(s);
    match *s.fixture_run.variant {
        2 => {
            tx.after(0.45, |s, tx| toggle(s, tx));
            tx.after(0.55, |s, tx| toggle(s, tx));
            tx.after(0.68, |s, tx| toggle(s, tx));
        }
        3 => {
            let scroll_id = scroll_key(s);
            tx.after(0.15, move |s, tx| {
                let id = sid(s);
                s.timeline_fx.ends.set_at_end(&id, false);
                tx.instant();
                tx.scroll_by_f64(scroll_id.clone(), None, Some(-40.0));
            });
            tx.after(0.50, |s, tx| toggle(s, tx));
        }
        _ => {
            tx.after(0.8, |s, tx| toggle(s, tx));
            tx.after(2.2, |s, tx| toggle(s, tx));
        }
    }
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Diff toggle", KEYS).variants(VARIANTS),
]);
