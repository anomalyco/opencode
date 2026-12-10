//! `Prototypes/Readability`: A/B comparison of the default `oc-2` theme/typography vs the
//! experimental High-readability timeline mode across prose, lists, inline code, headings, and
//! fenced code blocks.

use serde_json::json;

use crate::App;
use crate::settings::Scheme;
use crate::stories::{Trigger, replay, sid};

const VARIANTS: &[(&str, usize)] = &[("Standard (oc-2)", 0), ("Readable (oc-2)", 1), ("Standard (TokyoNight)", 2), ("Readable (TokyoNight)", 3)];

const KEYS: &[Trigger] = &[
    replay(|s, _| setup(s)),
    Trigger::key('t', "Toggle readability", |s, _| s.settings.readability = Some(!s.settings.readability())),
    Trigger::key('m', "Light / Dark", |s, _| {
        s.settings.scheme = if matches!(s.settings.scheme, Scheme::Light) { Scheme::Dark } else { Scheme::Light };
    }),
];

fn setup(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    s.running.clear();
    let v = *s.fixture_run.variant;
    s.settings.readability = Some(v % 2 == 1);
    s.settings.smooth_timeline = Some(false);
    s.settings.theme = if v >= 2 { "tokyonight" } else { crate::themes::DEFAULT }.into();

    let id = sid(s);
    let reply = "msg_zzzzreadability_reply";
    let user = "msg_zzzzreadability_user";
    let prompt = "Can we audit why staring at a long session timeline gets tiring? Check the contrast between primary text, muted labels, faint placeholders, inline code chips, and prose line width on both dark and light mode.";

    let body = "\
## What causes long-session eye fatigue

Staring at a busy agent timeline mixes **sustained reading** with rapid scanning of file paths like `crates/opencode-ui/src/style.rs` and code diffs. When primary text sits at `#fafafa` (`Lc -103.7`) over `#161616`, halation blooms while `faint` (`#808080`, `Lc -33.8`) and code punctuation (`#707070`, `Lc -26.6`) drop into the squint zone.

- **Prose-only `560 pt` measure:** Wraps paragraphs and lists around `~70` characters per line while code blocks and diffs keep the full `696 pt` column.
- **X-height matched inline code:** Scales `OpenMono` to `0.92x` at weight `400` (`lib.rs`, `md_font()`, `prose_width`) with calmer `#dee0e1` ink on slate `#17191b`.

```rust
pub fn markdown_style(p: &Pal, color: Color, width: f32) -> MarkdownStyle {
    let mut md = MarkdownStyle::from_kit(&kit(p))
        .body_font(md_font(p.dark))
        .inline_code_font(if p.readable { 0.92 } else { 1.0 }, if p.readable { 400.0 } else { 530.0 });
    if p.readable { md = md.strong_weight(600.0).prose_width(width.min(560.0)); }
    md // punctuation & operators stay crisp at Lc -47.9 on #121315
}
```";

    s.apply_event("session.user.created", &json!({ "sessionID": id, "userMessageID": user, "text": prompt }));
    s.apply_event("session.execution.started", &json!({ "sessionID": id, "assistantMessageID": reply }));
    s.apply_event("session.step.started", &json!({ "sessionID": id, "assistantMessageID": reply, "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } }));
    s.apply_event("session.text.started", &json!({ "sessionID": id, "assistantMessageID": reply, "ordinal": 0 }));
    s.apply_event("session.text.delta", &json!({ "sessionID": id, "assistantMessageID": reply, "ordinal": 0, "delta": body }));
    s.apply_event("session.text.ended", &json!({ "sessionID": id, "assistantMessageID": reply, "ordinal": 0 }));
    s.apply_event("session.step.succeeded", &json!({ "sessionID": id, "assistantMessageID": reply }));
    s.apply_event("session.execution.succeeded", &json!({ "sessionID": id, "assistantMessageID": reply }));
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Prototypes/Readability", KEYS).variants(VARIANTS),
]);