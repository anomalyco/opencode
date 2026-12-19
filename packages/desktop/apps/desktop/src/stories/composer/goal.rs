//! The storybook's Composer > Goal overflow story: an over-limit `/goal` draft in the composer
//! with its warning strip, char count, Rewrite action and morphing "Send without /goal" button.
//! Variants show the overflow, the Enter confirmation, the full-input rewrite animation, and a
//! fitting goal with no guard. E opens the confirmation (or edits when open), W starts the
//! rewrite, X cancels it, and R replays.

use rune::{Play, TextEdit, Tx, col};

use crate::App;
use crate::palette::Pal;
use crate::stories::{Story, Trigger, replay, stage};

const VARIANTS: &[(&str, usize)] = &[("Overflow", 0), ("Confirming", 1), ("Rewriting", 2), ("Fits", 3)];

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger {
        key: 'e',
        label: "Press Enter / confirm",
        run: |s, tx| {
            if crate::session::composer::goal::confirming(s) {
                crate::session::composer::goal::confirm_edit(s, tx);
            } else {
                s.send(tx);
            }
            tx.instant();
        },
    },
    Trigger {
        key: 'w',
        label: "Rewrite",
        run: |s, tx| {
            crate::session::composer::goal::start_rewrite(s, tx);
            tx.instant();
        },
    },
    Trigger {
        key: 'x',
        label: "Cancel rewrite",
        run: |s, tx| {
            crate::session::composer::goal::cancel_rewrite(s, tx);
            tx.instant();
        },
    },
];

fn objective(over: usize) -> String {
    let paragraphs = [
        "Audit the session timeline renderer and make the following changes without changing the public API or breaking existing snapshots. Keep every existing checkpoint, tool row, streaming delta and reconnect state intact. ",
        "The sidebar should stay stable while sessions update, and the composer should retain focus, draft text, attachments and selection when switching tabs. Preserve all existing keyboard shortcuts and accessibility labels. ",
        "Add regression coverage for the edge cases described below, including rapid tab switches, a slow server acknowledgement, a dropped connection, a resumed stream, and a rewind while a prompt is pending. Keep the existing test fixtures unchanged and explain any new fixture additions in the pull request. ",
        "Finally, review the documentation and update any screenshots or descriptions that would otherwise go stale. Do not rename files, change exported identifiers, alter persisted storage keys, or update unrelated dependencies while doing this work. ",
    ];
    let limit = 4_000 + over;
    let mut text = String::new();
    for index in 0.. {
        let paragraph = paragraphs[index % paragraphs.len()];
        if text.encode_utf16().count() + paragraph.encode_utf16().count() > limit {
            break;
        }
        text.push_str(paragraph);
    }
    while text.encode_utf16().count() < limit {
        text.push(' ');
    }
    text
}

fn setup(s: &mut App) {
    let variant = *s.fixture_run.variant;
    let text = if variant == 3 {
        "/goal Keep every existing checkpoint and finish the migration today".to_owned()
    } else {
        format!("/goal {}", objective(412))
    };
    *s.composer = TextEdit::new(&text);
    s.composer.focused = true;
    s.finish_stream();
    crate::status_toast::dismiss(s);
    let mut tx = Tx::default();
    crate::session::composer::goal::refresh(s, &mut tx);
    if variant == 1 {
        s.send(&mut tx);
    } else if variant == 2 {
        crate::session::composer::goal::start_rewrite(s, &mut tx);
    }
    tx.instant();
}

fn open(s: &mut App, _: &mut Play<App>) {
    setup(s);
}

fn view(s: &App, p: &Pal) -> rune::El {
    let base = col()
        .key("story-goal")
        .w_full()
        .h_full()
        .center()
        .child(col().key("story-goal-column").w_full().max_w(820.0).child(crate::stories::composer_view(s, p)));
    if crate::session::composer::goal::confirming(s) {
        return base.children(crate::session::composer::goal::confirm_stage(s, p));
    }
    base
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story {
        path: "Composer/Goal overflow",
        scene: |s| {
            stage(s, view);
            setup(s);
        },
        knobs: &[],
        keys: KEYS,
        variants: VARIANTS,
    },
]);
