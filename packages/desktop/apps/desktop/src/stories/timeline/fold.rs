//! The storybook's Long prompt story (Timeline › Long prompt): a pasted call transcript sent
//! from the composer flies up and lands folded to its first 8 lines behind Read more (`session_view::fold`).
//! O opens or closes it, S sends another, R replays. The Expanded variant opens it once it lands; Fold off
//! turns the setting off; Steer and Queued send it while a run works. Pinned Show less opens a
//! prompt taller than the window: Show less rides down and holds over the composer, lands on the
//! bubble's bottom as the timeline glides to its end (E), pins again as it glides back up (U), then
//! folds from there.

use std::sync::LazyLock;

use rune::{Play, Spring, TextEdit, Tx};
use session_view::TimelineHost;

use crate::App;
use crate::stories::{Trigger, replay, scroll_key, sid};

pub const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'o', label: "Read more / Show less", run: |s, tx| flip(s, tx) },
    Trigger { key: 's', label: "Send another", run: |s, tx| send(s, tx) },
    Trigger { key: 'e', label: "Glide to the end", run: |s, tx| to_end(s, tx) },
    Trigger { key: 'u', label: "Glide back into the prompt", run: |s, tx| into_prompt(s, tx) },
];
pub const VARIANTS: &[(&str, usize)] = &[
    ("Folded", 0),
    ("Expanded", 1),
    ("Fold off", 2),
    ("Steer", 3),
    ("Queued", 4),
    ("Long link", 5),
    ("Agent Markdown", 6),
    ("Pinned Show less", 7),
];

/// Three days of call notes in one prompt, far taller than the window.
static TALL: LazyLock<String> = LazyLock::new(|| {
    ["Monday", "Tuesday", "Wednesday"].map(|day| format!("{day}:\n{LONG}")).join("\n\n")
});

/// A prompt that is only a Slack link: its second line is one long word, which breaks inside itself.
pub const LINK: &str = "https://acme.slack.com/archives/C0000000001/p1793485494761169?thread_ts=1793300250.459359&channel=C0000000001&message_ts=1793485494.761169";

/// Plain human prompt without Markdown syntax (`has_markdown == false`), kept pixel-identical.
pub const PLAIN_HUMAN: &str = "Can you double-check the reconnect backoff against https://github.com/anomalyco/opencode-rune before we ship?\nKeep plain prompts looking identical.";

/// Structured agent/orchestrator handoff prompt exercising headings, inline code, links, lists, and fences.
pub const AGENT_MARKDOWN: &str = "# Reconnect Handoff
## Verification Checklist
- [x] Reset backoff after **60 s** of healthy traffic in `crates/opencode-runtime/src/reconnect.rs`
- [x] Cap retry delay at `30_000 ms` with *±20% jitter* ([design notes](https://github.com/anomalyco/opencode-rune))
- [ ] Add fake-clock coverage for immediate wake retry

```rust
let delay = base.min(Duration::from_secs(30)).with_jitter(0.20);
```";

/// What the story sends: the long call notes, the Slack link, or the agent Markdown handoff.
fn prompt(s: &App) -> &'static str {
    match *s.fixture_run.variant {
        5 => LINK,
        6 => AGENT_MARKDOWN,
        7 => &TALL,
        _ => LONG,
    }
}

/// A long prompt: a call's notes pasted whole, 26 lines.
pub const LONG: &str = "Notes from the call about the reconnect work, pasted as they came:
- the socket drops when the laptop sleeps and the client waits the full 30 s before retrying
- on a hotel network the first retry often fails too, so the backoff doubles straight away
- we agreed the first retry should go at once, then back off from 1 s
- cap the backoff at 30 s, as now, but add jitter so a fleet of clients doesn't retry in step
- jitter of plus or minus 20% was the number that came up
- every retry should log its attempt number and the delay it chose
- the sidebar shows Offline after the second failed attempt, not the first
- when the stream comes back the sidebar should recover without a reload
- the timeline should keep its scroll position across a reconnect
- messages sent while offline wait in the queue and go in order once it's back
- if one of them fails, the rest keep waiting rather than skipping ahead
- we want a test that drops the socket twice in a row and checks the order
- and one that sleeps the machine on a fake clock and checks the first retry is immediate
- keep one slow end-to-end test on real timers so a regression shows up somewhere
- the VPN case: the interface changes under us, which looks like a drop with no error
- treat an interface change as a drop and retry at once
- don't show the Offline banner for drops shorter than a second
- the status bar can show the attempt count while it retries, faint
- nothing in the composer should change while it's offline; sending just queues
- after three hours offline, stop retrying and show a Reconnect button instead
- the button retries once and goes back to the normal backoff if that fails
- write the PR description with a before and after of the sidebar
- and a short clip of the drop and recovery on the fake clock
- no changes to the server for any of this
That's everything from the call; start with the backoff and the tests.";

const FOLD_KNOBS: &[rune_knobs::Group] = &[
    rune_knobs::Group::new("User bubbles", "stage", &[crate::knobs::USER_MARKDOWN, crate::knobs::ROW_GROWTH]),
    crate::disclosure::GROUP,
];

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    if *s.fixture_run.variant == 6 {
        s.settings.fold_user = false;
        *s.composer = TextEdit::new("");
        s.composer.focused = false;
        let id = sid(s);
        if let Some(t) = s.transcripts.get_mut(&id) {
            t.messages = vec![
                opencode_kit::model::Message::User {
                    id: "msg_plain_human".into(),
                    text: PLAIN_HUMAN.into(),
                },
                opencode_kit::model::Message::Assistant(opencode_kit::model::Assistant {
                    id: "msg_plain_ack".into(),
                    completed: Some(1).into(),
                    parts: vec![opencode_kit::model::Part::Text {
                        text: "Checked the backoff bounds — send over the handoff checklist when ready.".into(),
                    }]
                    .into(),
                    ..Default::default()
                }),
                opencode_kit::model::Message::User {
                    id: "msg_agent_md".into(),
                    text: AGENT_MARKDOWN.into(),
                },
            ];
        }
        return;
    }
    s.settings.fold_user = s.fixture_run.variant != 2;
    *s.composer = TextEdit::new(prompt(s));
    if s.fixture_run.variant == 3 || s.fixture_run.variant == 4 {
        // While a run works the prompt waits: as a Pending steer, or in the queue.
        let id = sid(s);
        s.running.insert(id);
    }
    tx.after(0.6, |s, tx| send(s, tx));
    if s.fixture_run.variant == 1 || s.fixture_run.variant == 7 {
        tx.after(2.2, |s, tx| flip(s, tx));
    }
    if s.fixture_run.variant == 7 {
        tx.after(3.8, |s, tx| to_end(s, tx));
        tx.after(6.4, |s, tx| into_prompt(s, tx));
        tx.after(8.4, |s, tx| flip(s, tx));
    }
}

/// Glides to the timeline's end slowly enough to watch Show less land on the bubble's bottom.
fn to_end(s: &mut App, tx: &mut Tx) {
    tx.scroll_to_with(scroll_key(s), 0.0, f32::MAX, Spring::new(1.4, 0.0));
}

/// Glides back to the middle of the last long prompt, where Show less holds over the composer.
fn into_prompt(s: &mut App, tx: &mut Tx) {
    let Some(id) = last_long(s) else { return };
    let row = format!("u-{id}");
    let session = sid(s);
    let recall = &s.ends().recall;
    let marks = recall.marks(&session);
    // Rune's centre reveal aligns oversized rows to the top. Glide by the actual
    // distance between the two midpoints instead, so the first line is offscreen.
    if let Some((first, y)) = recall.place(&session)
        && first == row
        && let (Some(offset), Some(h), Some(vh)) = (marks.scroll_offset(), marks.height(&row), marks.viewport_height())
        && h > vh
    {
        tx.scroll_to_with(scroll_key(s), 0.0, offset + y + (h - vh) * 0.5, Spring::new(1.0, 0.0));
    } else {
        tx.scroll_center_in(scroll_key(s), row);
    }
}

fn send(s: &mut App, tx: &mut Tx) {
    *s.composer = TextEdit::new(prompt(s));
    s.submit(s.fixture_run.variant == 4, tx);
}

/// The last prompt long enough to fold.
fn last_long(s: &App) -> Option<String> {
    let t = s.transcripts.get(&sid(s))?;
    let w = crate::fold::text_width(crate::fold::default_viewport(), false);
    t.messages.iter().rev().find_map(|m| match m {
        opencode_kit::model::Message::User { id, text }
            if text.with_str(|s| s.lines().count() > crate::fold::OVER || crate::fold::lines(s, w) > crate::fold::OVER) =>
        {
            Some(id.clone())
        }
        _ => None,
    })
}

/// Opens or closes the last long prompt as its toggle does, holding the toggle when its top is
/// scrolled above the timeline.
fn flip(s: &mut App, tx: &mut Tx) {
    if let Some(id) = last_long(s) {
        // A trigger runs outside view construction. Recall still has the first visible
        // row and its drawn offset from the viewport, including the mid-prompt glide.
        let past = s.ends().recall.place(&sid(s))
            .is_some_and(|(row, y)| row.strip_prefix("u-") == Some(id.as_str()) && y < -0.5);
        crate::fold::flip(s, &id, past, tx);
    }
}

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Timeline/Long prompt", KEYS).knobs(FOLD_KNOBS).variants(VARIANTS),
]);
