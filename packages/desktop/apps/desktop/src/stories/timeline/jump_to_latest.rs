//! `Timeline/Jump to latest`: interactive story for the `Jump to latest` control, its 9 surface
//! and placement styles (`⌥⇧⌘K › Jump to latest › Style`), enter/exit curves, and coexistence
//! beside the `"2 subagents"` activity capsule.

use rune::{Play, TextEdit};
use rune_knobs::Group;
use serde_json::json;
use session_view::jump::styles::JumpStyle;
use session_view::knobs::{CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING, COMPOSER_FADE, JUMP_STYLE};

use crate::App;
use crate::stories::{Story, Trigger, replay, scroll_key, sid};

const CAPSULE_GROUP: Group = Group::new(
    "Composer capsule",
    "stage",
    &[CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING, COMPOSER_FADE],
);

const KNOBS: &[Group] = &[session_view::jump::GROUP, CAPSULE_GROUP];

const VARIANTS: &[(&str, usize)] = &[
    ("Motion (scroll & return)", 0),
    ("Over inline code", 1),
    ("Beside subagents", 2),
];

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger::key('u', "Scroll up", scroll_up),
    Trigger::key('b', "Back to latest", scroll_bottom),
    Trigger::key('c', "Cycle style", cycle_style),
    Trigger::key('a', "Toggle subagents", toggle_activity),
];

const CODE_PROMPT: &str =
    "Check how inline code and file paths read behind the bottom edge of a long transcript.";

const CODE_REPLY: &str = concat!(
    "When scrolled more than a screen above the tail, `Jump to latest` floats over the lower reading band.\n\n",
    "### Inline-code legibility band\n\n",
    "Inspecting `crates/session-view/src/jump.rs` across `TimelineHost::timeline_frame`, `Ends::try_set_far_detached`, ",
    "`Follow::Detached { far: true }`, `crates/opencode-ui/src/palette.rs`, `clip_fade_linear(0.0, 0.0, 0.0, edge)`, ",
    "`tx.scroll_to_bottom(target)`, `Live::smooth_with(enter)`, `crates/session-view/src/composer/mod.rs`, ",
    "and `opencode_ui::style::align_baseline(label, UI, UI_SMALL)` packs dense inline code spans right down to the composer bezel.\n\n",
    "```rust\n",
    "pub fn step_frame(pos: f32, dt: f32, rate: f32, reduced_motion: bool) -> f32 {\n",
    "    if reduced_motion {\n",
    "        return 1.0;\n",
    "    }\n",
    "    (pos + dt * rate).clamp(0.0, 1.0)\n",
    "}\n",
    "```\n\n",
    "### Style matrix\n\n",
    "| Choice | Surface | Placement |\n",
    "| --- | --- | --- |\n",
    "| `Today` | `32×28 pt` `p.frost` squircle | Floating `32 pt` |\n",
    "| `Subagents pill` | `28 pt` composer-matched `↓ Latest` pill | Shared `26 pt` capsule spine |\n",
    "| `Opaque circle` | `32×32 pt` solid floating disc | Floating `32 pt` |\n",
    "| `Soft dome` | `30×30 pt` top-lit monochrome dome | Floating `32 pt` |\n",
    "| `Slim squircle` | `28×28 pt` continuous solid squircle | Floating `32 pt` |\n",
    "| `Wide capsule` | `44×26 pt` low horizontal capsule | Shared `26 pt` capsule spine |\n",
    "| `Latest pill` | `28 pt` rounded `↓ Latest` + live dot | Shared `26 pt` capsule spine |\n",
    "| `Composer tab` | `48×20 pt` 3-sided bezel tab | Composer top trailing rim |\n",
    "| `Frosted circle` | `32×32 pt` opt-in backdrop-blur disc | Floating `32 pt` |\n\n",
    "### Reduced motion & keyboard focus\n\n",
    "1. Under reduced motion, enter/exit snaps without vertical rise and pressing `Jump to latest` commits straight to the tail.\n",
    "2. Activating via keyboard moves focus back to the composer before the button becomes `inert`.\n",
    "3. At narrow widths, `Jump to latest` and the running subagents capsule step clear of each other with zero overlap.\n\n",
    "```rust\n",
    "if s.reduced_motion() {\n",
    "    s.ends_mut().set_at_end(&session, true);\n",
    "    tx.instant();\n",
    "    tx.scroll_to_y(target, f32::MAX);\n",
    "} else {\n",
    "    tx.scroll_to_bottom(target);\n",
    "}\n",
    "```\n\n",
    "End of transcript tail."
);

fn set_subagents(s: &mut App, active: bool) {
    let id = sid(s);
    s.sessions.retain(|info| !info.id.starts_with("ses_jump_sub_"));
    s.running.retain(|rid| !rid.starts_with("ses_jump_sub_"));
    let now = *s.now_ms;
    if let Some(opencode_kit::model::Message::Assistant(a)) =
        s.transcripts.get_mut(&id).and_then(|t| t.messages.last_mut())
    {
        a.completed = (!active).then_some(now).into();
    }
    if active {
        s.running.insert(id.clone());
        crate::stories::scenes::seed_subagents(
            s,
            &id,
            "explore",
            &[("ses_jump_sub_1", "Audit surface tokens", now - 12_000, now), ("ses_jump_sub_2", "Verify narrow clearance", now - 24_000, now)],
            true,
        );
    } else {
        s.running.remove(&id);
    }
}

fn seed_code_turn(s: &mut App) {
    let id = sid(s);
    let reply = "msg_zzzzjump_a1";
    if s.transcripts.get(&id).is_some_and(|t| t.messages.iter().any(|m| m.id() == reply)) {
        return;
    }
    s.apply_event("session.user.created", &json!({ "sessionID": id, "userMessageID": "msg_zzzzjump_u1", "text": CODE_PROMPT }));
    for (ty, mut data) in [
        ("session.execution.started", json!({})),
        ("session.step.started", json!({ "agent": "build", "model": { "id": "claude-sonnet-4-5", "providerID": "anthropic" } })),
        ("session.text.started", json!({ "ordinal": 0 })),
        ("session.text.delta", json!({ "ordinal": 0, "delta": CODE_REPLY })),
        ("session.text.ended", json!({ "ordinal": 0 })),
        ("session.step.succeeded", json!({})),
        ("session.execution.succeeded", json!({})),
    ] {
        data["sessionID"] = id.clone().into();
        data["assistantMessageID"] = reply.into();
        s.apply_event(ty, &data);
    }
}

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    *s.composer = TextEdit::new("");
    s.composer.focused = false;
    match *s.fixture_run.variant {
        v @ (1 | 2) => {
            seed_code_turn(s);
            set_subagents(s, v == 2);
            tx.after(0.1, |s, tx| tx.scroll_to(scroll_key(s), 0.0, 420.0));
        }
        _ => {
            set_subagents(s, false);
            tx.after(0.4, scroll_up);
            tx.after(2.0, scroll_bottom);
        }
    }
}

fn scroll_up(s: &mut App, tx: &mut Play<App>) {
    tx.scroll_to(scroll_key(s), 0.0, 0.0);
}

fn scroll_bottom(s: &mut App, tx: &mut Play<App>) {
    tx.scroll_to_bottom(scroll_key(s));
}

fn cycle_style(s: &mut App, tx: &mut Play<App>) {
    let cur = JumpStyle::from_knob(s.diag.knobs.get(&JUMP_STYLE));
    s.diag.knobs.set(&JUMP_STYLE, cur.next().index() as f32);
    tx.instant();
}

fn toggle_activity(s: &mut App, tx: &mut Play<App>) {
    let has_subs = s.running.iter().any(|r| r.starts_with("ses_jump_sub_"));
    set_subagents(s, !has_subs);
    tx.instant();
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Jump to latest", KEYS).knobs(KNOBS).variants(VARIANTS),
]);
