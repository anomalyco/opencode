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
use std::hash::{Hash, Hasher};

use opencode_ui::inline::InlineSwap;
use opencode_ui::roll::SLIDE;
use rune::{Edge, Effect, El, Reveal, SpringPair, Transition, row, text};

use super::Step;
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
/// Room reserved to the right of `words` inside `turns::group`'s trigger row:
/// `gap(4.0)` + arrow `ml(2.0)` + arrow `w(16.0)`.
const TRIGGER_CHEVRON_W: f32 = 22.0;

fn str_width_upper(s: &str) -> f32 {
    // Headroom above Inter 13 pt widest ASCII ('W' ≈ 12.77 pt) and wide symbols ('⟷' ≈ 22.71 pt).
    if s.is_ascii() {
        return s.len() as f32 * 14.5;
    }
    s.chars().map(|c| if c.is_ascii() { 14.5 } else { 26.0 }).sum()
}

fn track_width_upper(a: &activity::Activity) -> f32 {
    let badge_pad = 2.0 * crate::activity::BADGE_PX;
    let len = a.cars.len();
    let mut w = 0.0f32;
    for (idx, car) in a.cars.iter().enumerate() {
        if !car.verb.is_empty() {
            w += str_width_upper(&car.verb) + 6.0;
        }
        for (i, ns) in car.chips.iter().enumerate() {
            w += str_width_upper(ns) + badge_pad + if i + 1 < car.chips.len() { 4.0 } else { 0.0 };
        }
        if !car.chips.is_empty() && !car.clauses.is_empty() {
            w += 1.0 + 16.0;
        }
        for (ci, c) in car.clauses.iter().enumerate() {
            if ci > 0 {
                w += 16.0;
            }
            w += str_width_upper(&c.text);
        }
        if idx + 1 < len {
            w += 12.0 + 10.0;
        }
    }
    w
}

fn measure_track_width(a: &activity::Activity) -> f32 {
    let badge_pad = 2.0 * crate::activity::BADGE_PX;
    let tnum = UI.features("'tnum' 1");
    let measure = |s: &str, style| rune::text::measure(s, &[], style, None).0;
    let comma_w = measure(", ", UI);
    let len = a.cars.len();
    let dot_w = if len > 1 { measure("\u{00b7}", UI) + 12.0 } else { 0.0 };
    let mut w = 0.0f32;
    for (idx, car) in a.cars.iter().enumerate() {
        if !car.verb.is_empty() {
            w += measure(&car.verb, UI) + 6.0;
        }
        for (i, ns) in car.chips.iter().enumerate() {
            w += measure(ns, UI) + badge_pad + if i + 1 < car.chips.len() { 4.0 } else { 0.0 };
        }
        if !car.chips.is_empty() && !car.clauses.is_empty() {
            w += 1.0 + comma_w;
        }
        for (ci, c) in car.clauses.iter().enumerate() {
            if ci > 0 {
                w += comma_w;
            }
            if c.count.is_some() {
                let num_end = c.text.find(char::is_whitespace).unwrap_or(c.text.len());
                let num_str = &c.text[..num_end];
                if num_str.parse::<usize>().is_ok() {
                    w += measure(num_str, tnum);
                    let rest = &c.text[num_end..];
                    if !rest.is_empty() {
                        w += measure(rest, UI);
                    }
                    continue;
                }
            }
            w += measure(&c.text, UI);
        }
        if idx + 1 < len {
            w += dot_w;
        }
    }
    w
}

fn track_overflows<S: TimelineHost>(s: &S, session: &str, a: &activity::Activity) -> bool {
    let upper = track_width_upper(a);
    if upper <= 0.5 || !crate::tools::column_below(s, session, upper - 0.5 + TRIGGER_CHEVRON_W) {
        return false;
    }
    let exact = measure_track_width(a);
    exact > 0.5 && crate::tools::column_below(s, session, exact - 0.5 + TRIGGER_CHEVRON_W)
}

const SEEN_GROUPS_CAP: usize = 512;
type SeenGroupsCache = crate::timeline::lru::SessionLru<(u64, usize), (), SEEN_GROUPS_CAP>;

thread_local! {
    /// Group keys already painted once, so initial mount lands at rest while subsequent train cars
    /// and clauses reveal smoothly on live updates. Stored as hashed `(hash, len)` pairs in a
    /// bounded 512-entry LRU (~24 KiB max, zero heap strings). Kept across thread rest so live
    /// activity groups pausing past 10 s do not lose their leading-edge wipe reveal.
    static SEEN_GROUPS: RefCell<SeenGroupsCache> = RefCell::new(crate::timeline::lru::SessionLru::new());
}

fn seen_group_key(key: &str) -> (u64, usize) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    (hasher.finish(), key.len())
}

fn render_clause(p: &Pal, group_key: &str, c: &Clause, comma: bool, animate_tail: bool, animate: bool) -> El {
    let (count_el, noun_text) = if let Some(count) = c.count {
        let num_end = c.text.find(char::is_whitespace).unwrap_or(c.text.len());
        let num_str = &c.text[..num_end];
        if num_str.parse::<usize>().is_ok() {
            // Settled (!live) or reduced-motion groups render plain text instead of `RollingText`
            // so their digits carry no `advance_in` or per-digit `clip_fade_linear` layers and
            // stay `PaintKeep`-reusable across idle frames.
            let num_key = format!("odo-{group_key}-{}", c.id);
            let num = if !animate {
                text(num_str.to_owned()).key(num_key).font(UI.features("'tnum' 1")).color(p.text).transition(Transition::none())
            } else {
                crate::odometer::odometer(num_key, num_str.to_owned(), count as f64, UI, p.text)
            };
            (Some(num), &c.text[num_end..])
        } else {
            (None, c.text.as_str())
        }
    } else {
        (None, c.text.as_str())
    };

    let mut r = row().key(format!("c-{}", c.id)).center_y();
    if animate {
        r = r.motion(SLIDE).animated_changes();
    }

    if comma {
        r = r.child(text(", ").key("comma").font(UI).color(p.text));
    }
    if let Some(num) = count_el {
        r = r.child(num);
    }
    if !noun_text.is_empty() {
        let noun_key = format!("noun-{group_key}-{}", c.id);
        let noun = if !animate {
            text(noun_text.to_owned()).key(noun_key).font(UI).color(p.text).transition(Transition::none())
        } else {
            InlineSwap::new(noun_key, noun_text, UI, p.text)
                .extend(true)
                .build()
        };
        r = r.child(noun);
    }

    if animate_tail && animate {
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

fn render_car(p: &Pal, group_key: &str, car: &Car, trailing_dot: bool, seen_before: bool, animate: bool) -> El {
    let mut r = row().key(format!("car-{}", car.id)).gap(0.0).center_y();
    if animate {
        r = r.animate_layout().animated_changes().motion(SLIDE);
    }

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
        r = r.child(render_clause(p, group_key, c, idx > 0, seen_before && idx > 0, animate));
    }
    if trailing_dot {
        r = r.child(text("\u{00b7}").key("dot").px(6.0).font(UI).color(p.muted));
    }

    if seen_before && animate {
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
/// self-verbed train cars gliding on one unified 0.30 s zero-bounce spring while `live`, and
/// static `PaintKeep`-reusable text once the turn has settled.
pub(super) fn activity_words<S: TimelineHost>(s: &S, p: &Pal, session: &str, key: &str, a: &activity::Activity, live: bool) -> El {
    let animate = live && s.smooth_timeline();
    let seen_before = animate && SEEN_GROUPS.with_borrow_mut(|cache| cache.get_or_insert_with(seen_group_key(key), || ()).1);

    let mut track = row().key("track").gap(0.0).center_y();
    if animate {
        track = track.animate_layout().animated_changes().motion(SLIDE);
    }

    let len = a.cars.len();
    for (idx, car) in a.cars.iter().enumerate() {
        track = track.child(render_car(p, key, car, idx + 1 < len, seen_before, animate));
    }

    // Keep the single-line train-car strip bounded inside the trigger before the disclosure
    // chevron (`packages/session-ui/src/timeline-next/timeline-next.css:31-37`, `opencode#66821`).
    // Resolve overflow from the persistent column width (fast conservative upper bound, exact
    // `text::measure` only when near/over the edge) instead of per-row `layout_size_in` reads,
    // which started at `None` on every newly mounted row and forced `settle_layout_reads` to
    // discard Pass 1 and run a full second view/commit/text pass on every tab switch and scroll.
    let overflows = track_overflows(s, session, a);

    let words = row()
        .key("words")
        .h_full()
        .center_y()
        .shrink()
        .min_w(0.0)
        .child(track);
    let words = if overflows {
        words.clip_fade_linear(0.0, 0.0, OVERFLOW_FADE, 0.0)
    } else {
        words
    };
    if animate {
        words.animate_layout().animated_changes().motion(SLIDE)
    } else {
        words
    }
}

/// The label of a group with no calls and no work that runs on (`usedLabel`):
/// `ui.messagePart.tools.used` ("Used {count} {title}") over its thoughts,
/// `ui.messagePart.context.notice` ("{count} Notice(s)") over folded notices, or "Updates" for
/// commentary alone.
#[derive(Debug, PartialEq)]
pub struct Label {
    pub count: Option<usize>,
    pub title: String,
    /// The words before the count, between it and the title, and after the title.
    pub before: String,
    pub between: String,
    pub after: String,
    /// The whole label, as its button names it.
    pub text: String,
}

impl Label {
    pub fn text(&self) -> String {
        self.text.clone()
    }

    /// `ui.messagePart.tools.used` for `count` and `title`, cut where its count and title stand.
    fn used(count: usize, title: String) -> Label {
        let text = opencode_i18n::plural!("ui.messagePart.tools.used", count, tools = title);
        let at = text.find(&title).unwrap_or(text.len());
        let before = text[..at].trim();
        let after = text.get(at + title.len()..).unwrap_or("").trim().to_owned();
        let digits = count.to_string();
        match before.find(&digits) {
            Some(n) => Label { count: Some(count), before: before[..n].trim().to_owned(), between: before[n + digits.len()..].trim().to_owned(), after, title, text },
            None => Label { count: None, before: before.to_owned(), between: String::new(), after, title, text },
        }
    }

    /// A plural string containing `{{count}}` (`ui.messagePart.context.notice`), split at `count`.
    fn counted(count: usize, text: String) -> Label {
        let digits = count.to_string();
        match text.find(&digits) {
            Some(n) => Label {
                count: Some(count),
                before: text[..n].trim().to_owned(),
                between: String::new(),
                title: text[n + digits.len()..].trim().to_owned(),
                after: String::new(),
                text,
            },
            None => Label { count: None, title: String::new(), before: text.clone(), between: String::new(), after: String::new(), text },
        }
    }
}

/// "Used 2 Thoughts", "1 Notice" / "2 Notices", or "Updates" (`usedLabel`). Thoughts one after
/// another count as one, as they show (`activity-label.ts:23-25`).
pub fn label(steps: &[Step]) -> Label {
    let is_thought = |s: &Step| matches!(s, Step::Thought { .. });
    let thoughts = steps.iter().enumerate().filter(|(i, s)| is_thought(s) && !(*i > 0 && is_thought(&steps[i - 1]))).count();
    if thoughts > 0 {
        return Label::used(thoughts, opencode_i18n::plural!("ui.messagePart.context.thought", thoughts));
    }
    let notices = steps.iter().filter(|s| matches!(s, Step::Notice(_))).count();
    if notices > 0 {
        return Label::counted(notices, opencode_i18n::plural!("ui.messagePart.context.notice", notices));
    }
    let updates = opencode_i18n::t!("ui.messagePart.context.updates");
    Label { count: None, title: String::new(), before: updates.into(), between: String::new(), after: String::new(), text: updates.into() }
}

/// "Used 2 Thoughts", "1 Notice", or "Updates" (`UsedTitle`).
pub(super) fn used_words<S: TimelineHost>(s: &S, p: &Pal, key: &str, l: &Label, live: bool) -> El {
    let animate = live && s.smooth_timeline();
    let words = |key: &'static str, words: &str| (!words.is_empty()).then(|| text(words.to_owned()).key(key).font(UI).color(p.muted));
    let count = |n: usize| {
        let count_key = format!("odo-{key}-count");
        if !animate {
            text(n.to_string()).key(count_key).font(UI.features("'tnum' 1")).color(p.text).transition(Transition::none())
        } else {
            crate::odometer::odometer(count_key, n.to_string(), n as f64, UI, p.text)
        }
    };
    row().key("words").gap(4.0).center_y().shrink().min_w(0.0)
        .children(words("used", &l.before))
        .children(l.count.map(count))
        .children(words("between", &l.between))
        .children((!l.title.is_empty()).then(|| text(l.title.clone()).key("title").font(UI).color(p.text).shrink().min_w(0.0).truncate_fade()))
        .children(words("after", &l.after))
}
