//! Storybook stage (`Timeline/History prepend`) for inspecting older-history page prepends while
//! scrolled mid-transcript (`u-msg_anchor_mid`) alongside side-panel springs (`.hold_landing_width()`,
//! `row_height` column bucketing, and `fold::viewport_for` on a 12-line prompt).

use opencode_kit::model::{Assistant, Message, ModelRef, Part};
use rune::Play;

use crate::App;
use crate::stories::{ROW_KNOBS, STORY_LIST, Story, Trigger, replay, sid};

const INITIAL_FIRST_ID: &str = "msg_hist_00";

/// Exactly 12 lines (`fold::OVER`) and > 360 bytes (`fold::needs_viewport`) with <= 38-char lines so
/// `fold_bracket` resolves a live crossing threshold for `fold::viewport_for`.
const PROMPT_12_LINES: &str = concat!(
    "01. Keep virtual scroll anchor still\n",
    "02. Seed one-line prompts below 37pt\n",
    "03. Seed one-line replies below 22pt\n",
    "04. Preserve prefixes across prepend\n",
    "05. Read held timeline landing width\n",
    "06. Quantize narrow columns per 4 pt\n",
    "07. Hold twelve-line prompt unfolded\n",
    "08. Slide chat sheet on panel spring\n",
    "09. Skip non-layout motion fade hash\n",
    "10. Keep measured heights whole-rows\n",
    "11. Settle side region with zero pop\n",
    "12. Verify mid-history reading place"
);

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'p', label: "Prepend older page", run: prepend_older },
    Trigger { key: 'b', label: "Toggle side panel", run: toggle_panel },
];

fn model() -> Option<std::sync::Arc<ModelRef>> {
    Some(opencode_kit::model::intern_model(ModelRef { provider: "anthropic".into(), id: "claude-opus-5-5".into(), variant: String::new() }))
}

fn assistant_msg(id: String, created: i64, text: &str) -> Message {
    Message::Assistant(Assistant {
        id,
        created,
        completed: Some(created + 400).into(),
        model: model(),
        agent: Some("build".into()),
        parts: [Part::Text { text: text.to_owned() }].into(),
        ..Default::default()
    })
}

fn initial_messages() -> Vec<Message> {
    let mut out = Vec::with_capacity(30);
    let base = 1_700_000_100_000_i64;
    for turn in 0..15 {
        let t0 = base + (turn as i64) * 2_000;
        let (uid, prompt, reply): (String, &str, &str) = match turn {
            0..=6 => (
                format!("msg_hist_{:02}", turn * 2),
                "Check row seeding on earlier turns\nand verify prefix sums stay exact.",
                "Earlier turn settled cleanly.\n\n- Conservative floors stay below laid-out height.\n- Offscreen rows hold resting seeds across scroll.",
            ),
            7 => (
                "msg_anchor_mid".into(),
                "Anchor row in mid-history viewport.",
                "Pinned reading anchor holds steady within one device pixel when older pages splice in above.",
            ),
            8 => (
                "msg_hist_fold12".into(),
                PROMPT_12_LINES,
                "Twelve-line prompt measured against the held timeline landing width.",
            ),
            _ => (
                format!("msg_hist_{:02}", turn * 2),
                "Short follow-up check.",
                "Confirmed: short turn settled at whole-row height.",
            ),
        };
        out.push(Message::User { id: uid, text: prompt.to_owned() });
        out.push(assistant_msg(format!("msg_hist_{:02}", turn * 2 + 1), t0 + 500, reply));
    }
    out
}

fn older_page(batch: usize) -> Vec<Message> {
    let mut out = Vec::with_capacity(20);
    let base = 1_700_000_000_000_i64 - (batch as i64 + 1) * 40_000;
    for turn in 0..10 {
        let idx = turn * 2;
        let t0 = base + (turn as i64) * 2_000;
        let (prompt, reply): (&str, &str) = match turn % 4 {
            0 => (
                "Ping?",
                "Ready.",
            ),
            1 => (
                "Check two-line bubble estimate\nagainst laid-out bubble height.",
                "Two-line reply stays above the 36 pt conservative lower bound.\nNo 80 pt over-seed.",
            ),
            2 => (
                "Show the clamp helper.",
                concat!(
                    "Here is the lower-bound clamp:\n\n",
                    "```rust\n",
                    "fn finalize_estimate(h: f32) -> Option<f32> {\n",
                    "    (h.is_finite() && h > 0.0).then(|| h.clamp(MIN_ROW_ESTIMATE, MAX_ESTIMATE))\n",
                    "}\n",
                    "```\n\n",
                    "Short prose and code blocks keep their conservative floor.",
                ),
            ),
            _ => (
                "Summarize the height pipeline.",
                concat!(
                    "Three layers feed the virtual list:\n\n",
                    "1. Resting `known` heights from drawn rows whose shape stamp matches.\n",
                    "2. Conservative `estimate` lower bounds for unmeasured prompts and prose.\n",
                    "3. Anchor delta compensation before and after height sync.",
                ),
            ),
        };
        out.push(Message::User {
            id: format!("msg_older_{batch}_{idx:02}"),
            text: prompt.to_owned(),
        });
        out.push(assistant_msg(
            format!("msg_older_{batch}_{:02}", idx + 1),
            t0 + 500,
            reply,
        ));
    }
    out
}

fn reset_world(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    *s.sidebar_open = false;
    s.settings.fold_user = true;
    s.composer.focused = false;
    *s.kernel.slots.get_mut(&crate::panels::SIDE) = Default::default();
    let id = sid(s);
    s.running.remove(&id);
    let initial = initial_messages();
    s.transcript_edits.edit(&mut s.transcripts, &id, |t| {
        t.messages = initial;
        (Some(0), ())
    });
}

fn open(_s: &mut App, tx: &mut Play<App>) {
    tx.scroll_key_to("u-msg_anchor_mid", session_view::style::HEADER_H + 16.0);
}

fn prepend_older(s: &mut App, _tx: &mut Play<App>) {
    let id = sid(s);
    let batch = s
        .transcripts
        .get(&id)
        .map_or(0, |t| t.messages.iter().take_while(|m| m.id() != INITIAL_FIRST_ID).count() / 20);
    let older = older_page(batch);
    s.transcript_edits.edit(&mut s.transcripts, &id, |t| {
        t.messages.splice(0..0, older);
        (Some(0), ())
    });
}

fn toggle_panel(s: &mut App, tx: &mut Play<App>) {
    if s.side_open() {
        s.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
    }
    s.toggle_side_region(tx);
    s.composer.focused = false;
}

rune_register::register!(STORY_LIST: Story = [
    Story {
        path: "Timeline/History prepend",
        scene: reset_world,
        knobs: ROW_KNOBS,
        keys: KEYS,
        variants: &[],
    },
]);
