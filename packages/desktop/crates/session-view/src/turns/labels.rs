//! Activity group summary labels and rolling odometer counts as self-verbed train cars:
//! `Read 2 files, 1 search` -> `Ran 1 command · Read 2 files, 1 search` ->
//! `Edited a.rs, b.rs · Ran 2 commands · Read 2 files, 1 search`.
//!
//! Motion grammar (one unified `SLIDE` = Motion `{ visualDuration: 0.30, bounce: 0.0 }` clock):
//! - Digits (`1 -> 2 -> 3`): vertical linear-masked `RollingText` wheels.
//! - Suffix plurals (`file -> files`, `command -> commands`): `InlineSwap::extend(true)` keeps
//!   the shared stem at 100% opacity and softly dissolves only the `s`/`es`.
//! - Trailing clauses (`, 1 search`, `, b.rs`): zero-delay soft leading reveal (`16 pt` feather +
//!   quick opacity dissolve so the comma never pops).
//! - Priority-first train cars (`Edited ... · `, `Ran ... · `): each car carries its own verb and
//!   its own trailing ` · ` separator when another car sits to its right. When a new car inserts
//!   at the front, surviving cars change ZERO children and glide right as 100% rigid blocks while
//!   the new car unrolls from `delay = 0.0` behind a `14 pt` linear edge locked to the gliding
//!   neighbour's left edge — zero gap, zero doubling, zero renames.

use std::cell::RefCell;
use std::collections::HashSet;

use opencode_ui::inline::InlineSwap;
use opencode_ui::roll::SLIDE;
use rune::{Edge, Effect, El, Reveal, SpringPair, Transition, row, text};

use super::Label;
use crate::TimelineHost;
use crate::activity::label::{self as activity, Car, Clause};
use crate::palette::Pal;
use crate::style::UI;

const CAR_FEATHER: f32 = 14.0;
const TAIL_FEATHER: f32 = 16.0;
/// Trailing linear fade when an activity summary exceeds the trigger width (1.5 em at 13 pt `UI`,
/// matching `El::truncate_fade` and official's single-line truncation in
/// `packages/session-ui/src/timeline-next/timeline-next.css:31-37`).
const OVERFLOW_FADE: f32 = 19.5;

thread_local! {
    /// Group keys already painted once, so initial mount lands at rest while subsequent train cars
    /// and clauses reveal smoothly on live updates.
    static SEEN_GROUPS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

fn render_clause<S: TimelineHost>(s: &S, p: &Pal, group_key: &str, c: &Clause, comma: bool, animate_tail: bool) -> El {
    let reduced = !s.smooth_timeline();
    let (count_el, noun_text) = if let Some(count) = c.count {
        let num_end = c.text.find(char::is_whitespace).unwrap_or(c.text.len());
        let num_str = &c.text[..num_end];
        if num_str.parse::<usize>().is_ok() {
            let num = if reduced {
                text(num_str.to_owned()).key("n").font(UI.features("'tnum' 1")).color(p.text)
            } else {
                crate::odometer::odometer(format!("odo-{group_key}-{}", c.id), num_str.to_owned(), count as f64, UI, p.text)
            };
            (Some(num), &c.text[num_end..])
        } else {
            (None, c.text.as_str())
        }
    } else {
        (None, c.text.as_str())
    };

    let mut r = row()
        .key(format!("c-{}", c.id))
        .center_y()
        .motion(SLIDE)
        .animated_changes();

    if comma {
        r = r.child(text(", ").key("comma").font(UI).color(p.text));
    }
    if let Some(num) = count_el {
        r = r.child(num);
    }
    if !noun_text.is_empty() {
        let noun = InlineSwap::new(format!("noun-{group_key}-{}", c.id), noun_text, UI, p.text)
            .extend(true)
            .reduced(reduced)
            .build();
        r = r.child(noun);
    }

    if animate_tail && !reduced {
        let wipe = Effect {
            opacity: 0.0,
            opacity_window: (0.0, 0.28),
            reveal: Some(Reveal { edge: Edge::Leading, feather: TAIL_FEATHER }),
            ..Effect::IDENTITY
        };
        r = r.transition(
            Transition { insertion: wipe, removal: wipe, ..Transition::identity() }
                .springs(SpringPair::new(SLIDE, SLIDE))
                .hold_layout(),
        );
    }
    r
}

fn render_car<S: TimelineHost>(s: &S, p: &Pal, group_key: &str, car: &Car, trailing_dot: bool, seen_before: bool) -> El {
    let reduced = !s.smooth_timeline();
    let mut r = row()
        .key(format!("car-{}", car.id))
        .gap(0.0)
        .center_y()
        .animate_layout()
        .animated_changes()
        .motion(SLIDE);

    if !car.verb.is_empty() {
        r = r.child(text(car.verb.clone()).key("verb").pr(6.0).font(UI).color(p.muted));
    }
    for (i, ns) in car.chips.iter().enumerate() {
        r = r.child(
            row()
                .key(format!("chip-{ns}"))
                .pr(if i + 1 < car.chips.len() { 4.0 } else { 0.0 })
                .center_y()
                .child(crate::tools::codemode::namespace_chip(p, ns)),
        );
    }
    if !car.chips.is_empty() && !car.clauses.is_empty() {
        r = r.child(text(", ").key("chip-comma").pl(1.0).font(UI).color(p.muted));
    }
    for (idx, c) in car.clauses.iter().enumerate() {
        r = r.child(render_clause(s, p, group_key, c, idx > 0, seen_before && idx > 0));
    }
    if trailing_dot {
        r = r.child(text("\u{00b7}").key("dot").px(6.0).font(UI).color(p.muted));
    }

    if seen_before && !reduced {
        // Zero-delay edge-locked linear reveal on the exact same SLIDE spring driving the
        // surviving car's horizontal glide: unrolls directly from the gliding car's left edge
        // with zero gap and zero dimming hole.
        let wipe = Effect {
            reveal: Some(Reveal { edge: Edge::Leading, feather: CAR_FEATHER }),
            ..Effect::IDENTITY
        };
        r = r.transition(
            Transition { insertion: wipe, removal: wipe, ..Transition::identity() }
                .springs(SpringPair::new(SLIDE, SLIDE))
                .hold_layout(),
        );
    }
    r
}

/// An activity label's words (`context-tool-group-title[data-activity]`): priority-ordered
/// self-verbed train cars gliding on one unified 0.30 s zero-bounce spring.
pub(super) fn activity_words<S: TimelineHost>(s: &S, p: &Pal, key: &str, a: &activity::Activity) -> El {
    let seen_before = SEEN_GROUPS.with(|g| {
        let mut set = g.borrow_mut();
        if set.contains(key) {
            return true;
        }
        if set.len() > 1024 {
            set.clear();
        }
        set.insert(key.to_owned());
        false
    });

    let mut track = row()
        .key("track")
        .gap(0.0)
        .center_y()
        .animate_layout()
        .animated_changes()
        .motion(SLIDE);

    let len = a.cars.len();
    for (idx, car) in a.cars.iter().enumerate() {
        track = track.child(render_car(s, p, key, car, idx + 1 < len, seen_before));
    }

    // Keep the single-line train-car strip bounded inside the trigger before the disclosure
    // chevron (`packages/session-ui/src/timeline-next/timeline-next.css:31-37`, `opencode#66821`).
    // Only apply the trailing fade when the cars overflow the available width so fitting labels
    // stay crisp to their final glyph.
    let clip_w = rune::memo::layout_size_in(key, "words").map(|[w, _]| w);
    let track_w = rune::memo::layout_size_in(key, "track").map(|[w, _]| w);
    let fits = matches!((clip_w, track_w), (Some(c), Some(t)) if t <= c + 0.5);
    let overflows = matches!((clip_w, track_w), (Some(c), Some(t)) if t > c + 0.5);

    let words = row()
        .key("words")
        .h_full()
        .center_y()
        .shrink()
        .min_w(0.0)
        .animate_layout()
        .animated_changes()
        .motion(SLIDE)
        .child(track);

    if fits {
        words
    } else {
        words.clip_fade_linear(0.0, 0.0, if overflows { OVERFLOW_FADE } else { 0.0 }, 0.0)
    }
}

/// "Used 2 Thoughts" or "Updates" (`UsedTitle`).
pub(super) fn used_words<S: TimelineHost>(s: &S, p: &Pal, key: &str, l: &Label) -> El {
    let words = |key: &'static str, words: &str| (!words.is_empty()).then(|| text(words.to_owned()).key(key).font(UI).color(p.muted));
    let count = |n: usize| {
        if !s.smooth_timeline() {
            text(n.to_string()).key("count").font(UI.features("'tnum' 1")).color(p.text)
        } else {
            crate::odometer::odometer(format!("odo-{key}-count"), n.to_string(), n as f64, UI, p.text)
        }
    };
    row().key("words").gap(4.0).center_y().shrink().min_w(0.0)
        .children(words("used", &l.before))
        .children(l.count.map(count))
        .children(words("between", &l.between))
        .children((!l.title.is_empty()).then(|| text(l.title.clone()).key("title").font(UI).color(p.text).shrink().min_w(0.0).truncate_fade()))
        .children(words("after", &l.after))
}
