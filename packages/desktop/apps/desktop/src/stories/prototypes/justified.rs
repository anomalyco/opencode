//! `Prototypes/Justified text`: one reply set ragged and justified (Experimental ›
//! High-readability › Justified text) at the Focused and Comfortable measures, and the same reply
//! streaming in, each paragraph held until it ends and then revealed line by line in place.

use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::settings::TimelineWidth;
use crate::stories::{Trigger, replay, sid};

const VARIANTS: &[(&str, usize)] = &[
    ("Ragged · 560", 0),
    ("Justified · 560", 1),
    ("Ragged · 440", 2),
    ("Justified · 440", 3),
    ("Justified · streaming", 4),
    ("Ragged · streaming", 5),
];

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger {
        key: 't',
        label: "Toggle justified text",
        run: |s, _| {
            let next = !s.settings.justified_text.unwrap_or(false);
            s.settings.justified_text = Some(next);
        },
    },
    Trigger {
        key: 'w',
        label: "Focused / Comfortable width",
        run: |s, _| {
            s.settings.timeline_width = match s.settings.timeline_width {
                TimelineWidth::Focused => TimelineWidth::Comfortable,
                _ => TimelineWidth::Focused,
            };
        },
    },
];

const PROMPT: &str = "Why does justified text need the whole paragraph before it can show a line?";

const REPLY: &str = "\
A justified paragraph is set as a whole. Its breaks are chosen together, so a word arriving at the end can move a break three lines up: total fit trades a little looseness here for less there, until every line's spaces sit close to their natural width.

That is why streaming text waits. While a paragraph is still arriving, the timeline keeps pacing what came before it; when the paragraph ends, `rune-justify` solves it once and its lines come in top to bottom, each already in its final place. Nothing that has appeared ever moves.

- **Finished replies** are set with total fit straight away, inline code like `crates/rune-justify/src/solve.rs` and links such as [the design notes](https://example.com/justified) kept whole.
- **Streaming replies** hold each paragraph until it ends, then reveal it line by line through Adaptive Drip.

```rust
let layout = rune_justify::solve(&paragraph, &[width], &options)?;
```

The last line of each paragraph stays ragged, as it does in a book, and headings, code and tables are never justified.";

fn setup(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    s.running.clear();
    let v = *s.fixture_run.variant;
    s.settings.readability = Some(true);
    s.settings.justified_text = Some(matches!(v, 1 | 3 | 4));
    s.settings.smooth_timeline = Some(false);
    s.settings.timeline_width = if matches!(v, 2 | 3) { TimelineWidth::Focused } else { TimelineWidth::Comfortable };
}

fn open(s: &mut App, tx: &mut Play<App>) {
    setup(s);
    let id = sid(s);
    let reply = "msg_zzzzjustified_reply";
    let on = |mut val: Value| {
        val["sessionID"] = id.clone().into();
        val["assistantMessageID"] = reply.into();
        val
    };
    s.apply_event("session.user.created", &json!({ "sessionID": id, "userMessageID": "msg_zzzzjustified_user", "text": PROMPT }));
    s.apply_event("session.execution.started", &on(json!({})));
    s.apply_event("session.step.started", &on(json!({ "agent": "build", "model": { "id": "claude-opus-5-5", "providerID": "anthropic" } })));
    s.apply_event("session.text.started", &on(json!({ "ordinal": 0 })));
    if *s.fixture_run.variant < 4 {
        s.apply_event("session.text.delta", &on(json!({ "ordinal": 0, "delta": REPLY })));
        s.apply_event("session.text.ended", &on(json!({ "ordinal": 0 })));
        s.apply_event("session.step.ended", &on(json!({ "finish": "stop", "cost": 0.02, "tokens": { "input": 12, "output": 240, "reasoning": 0, "cache": { "read": 0, "write": 0 } } })));
        s.apply_event("session.execution.succeeded", &on(json!({})));
        s.running.clear();
        return;
    }
    // About 65 tokens a second, flushed every 100 ms as the server batches deltas.
    let start = *s.clock + 0.3;
    let (mut t, mut batch) = (start, String::new());
    let mut flush = start + 0.1;
    for word in REPLY.split_inclusive([' ', '\n']) {
        t += 1.0 / 48.0;
        batch.push_str(word);
        if t >= flush {
            s.schedule(t, "session.text.delta", on(json!({ "ordinal": 0, "delta": std::mem::take(&mut batch) })));
            flush = t + 0.1;
        }
    }
    s.schedule(t + 0.05, "session.text.delta", on(json!({ "ordinal": 0, "delta": batch })));
    s.schedule(t + 0.08, "session.text.ended", on(json!({ "ordinal": 0 })));
    s.schedule(t + 0.1, "session.step.ended", on(json!({ "finish": "stop", "cost": 0.02, "tokens": { "input": 12, "output": 240, "reasoning": 0, "cache": { "read": 0, "write": 0 } } })));
    s.schedule(t + 0.1, "session.execution.succeeded", on(json!({})));
    // The turn ends: a story has no server to say the session went idle.
    tx.after(t + 0.12 - *s.clock, |s, tx| {
        tx.animated();
        s.running.clear();
    });
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Prototypes/Justified text", KEYS).variants(VARIANTS),
]);