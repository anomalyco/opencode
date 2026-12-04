//! The storybook's Submit story (Timeline › Submit): a long prompt of three paragraphs sent from
//! the composer, the way Kit writes one. The composer collapses, the prompt rises into the
//! timeline, the timeline follows its end and the status line takes its place under the new
//! turn, all on one spring and from one frame. "Waiting on a subagent" sends while the last
//! turn's status line reads Waiting for subagent (a wider line than Working, which flies to the
//! new turn); "Idle" sends after a finished turn; "Busy" sends while a run works, landing as a
//! Pending steer; "Typing" types the prompt in first, the composer growing a line at a time;
//! "Dictated" drops it into the empty composer at once, as dictation does, the composer
//! growing seven lines in one glide, then sends it while the last turn waits on a subagent;
//! "Busy, before prose" sends it, then a short steer while its run works with no words yet,
//! which lands as Pending under the running turn's status line.
//! Recorded headless with `--playground 'Timeline/Submit' --variant NAME --video out.mp4`.

use rune::{Play, TextEdit};

use crate::App;
use crate::stories::fixture_ids::CHILD;
use crate::stories::{Story, Trigger, replay, sid};

const KEYS: &[Trigger] = &[replay(open), Trigger { key: 's', label: "Send", run: |s, tx| send(s, tx) }];

const VARIANTS: &[(&str, usize)] = &[("Waiting on a subagent", 0), ("Idle", 1), ("Busy", 2), ("Typing", 3), ("Waiting on a subagent, plain", 4), ("Dictated", 5), ("Busy, before prose", 6)];

/// Three paragraphs, about eight lines in the composer.
const LONG: &str = "Sometimes on submission I see the Working indicator's text become transparent and really, really big, right as the message leaves the composer.

It's going to take up multiple lines, and I bet the pieces animate at different rates: the composer collapsing, the message rising and the timeline scrolling.

Can you find out whether today's dev already fixes it, and fix it if not?";

/// The steer "Busy, before prose" sends while the run has no words yet.
const STEER: &str = "Also check the hotel network case.";

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    let v = *s.fixture_run.variant;
    s.settings.smooth_timeline = Some(v != 4);
    s.running.remove(CHILD);
    match v {
        0 | 4 | 5 => {
            s.running.insert(CHILD.into());
        }
        2 => {
            let id = sid(s);
            s.running.insert(id);
        }
        _ => {}
    }
    if v == 3 {
        *s.composer = TextEdit::new("");
        // A word at a time, every 30 ms, then sent.
        let words: Vec<usize> = LONG.match_indices(' ').map(|(i, _)| i).chain([LONG.len()]).collect();
        let n = words.len();
        for (k, end) in words.into_iter().enumerate() {
            tx.after(0.4 + k as f64 * 0.03, move |s, _| *s.composer = TextEdit::new(&LONG[..end]));
        }
        tx.after(0.4 + n as f64 * 0.03 + 0.8, |s, tx| send(s, tx));
    } else if v == 6 {
        *s.composer = TextEdit::new(LONG);
        tx.after(0.8, |s, tx| send(s, tx));
        tx.after(1.9, |s, tx| {
            *s.composer = TextEdit::new(STEER);
            s.submit(false, tx);
        });
    } else if v == 5 {
        *s.composer = TextEdit::new("");
        tx.after(0.4, |s, _| *s.composer = TextEdit::new(LONG));
        tx.after(1.6, |s, tx| send(s, tx));
    } else {
        *s.composer = TextEdit::new(LONG);
        tx.after(0.8, |s, tx| send(s, tx));
    }
}

fn send(s: &mut App, tx: &mut rune::Tx) {
    if s.composer.text.is_empty() {
        *s.composer = TextEdit::new(LONG);
    }
    s.submit(false, tx);
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Submit", KEYS).variants(VARIANTS),
]);
