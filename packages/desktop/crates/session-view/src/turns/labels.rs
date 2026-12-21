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

use opencode_ui::inline::InlineSwap;
use opencode_ui::roll::SLIDE;
use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};
use rune::{Edge, Effect, El, Reveal, SpringPair, Transition, row, text};

use super::Step;
use crate::TimelineHost;
mod cache;
mod fit;

pub(crate) use cache::{fit_cache_bytes, rest_trim_fit_cache};

use crate::activity::label::{self as activity, Clause};
use crate::palette::Pal;
use crate::style::UI;
use fit::{
    CarSlice, OverflowTail, TRIGGER_CHEVRON_W, TrackFit, fit_track_for_avail, measure_track,
    track_width_upper,
};

const CAR_FEATHER: f32 = 14.0;
const TAIL_FEATHER: f32 = 16.0;
/// Fallback trailing linear fade when even the single first item of a summary (e.g. a very long
/// edited filename in a narrow split column) exceeds the trigger width (`1.5 em` at 13 pt `UI`).
const OVERFLOW_FADE: f32 = 19.5;
fn fit_track<'a, S: TimelineHost>(
    s: &S,
    session: &str,
    a: &'a activity::Activity,
    reserved: f32,
    activity_hash: Option<u64>,
) -> TrackFit<'a> {
    let inset = TRIGGER_CHEVRON_W + reserved;
    let upper = track_width_upper(a);
    if upper <= 0.5 || !crate::tools::column_below(s, session, upper + inset) {
        return TrackFit::Full;
    }
    let hash = activity_hash.unwrap_or_else(|| hash_activity(a));
    let measured = measure_track(a, hash);
    if measured.exact <= 0.5 || !crate::tools::column_below(s, session, measured.exact + inset) {
        return TrackFit::Full;
    }
    let avail = (crate::tools::column_min(s, session, measured.exact + inset) - inset).max(0.0);
    fit_track_for_avail(a, &measured, avail)
}

fn more_chip(p: &Pal, count: usize) -> El {
    crate::activity::micro_badge(
        p,
        "chip-more",
        crate::activity::whisper_tint(p),
        p.border,
        rune::el::text_fmt(format_args!("+{count}"))
            .font(UI.lh(crate::activity::BADGE_H).features("\"tnum\""))
            .color(p.muted),
    )
}

use super::label_settle::{LabelMotion, hash_activity, hash_used_label, label_motion};

fn render_clause(
    p: &Pal,
    group_key: &str,
    c: &Clause,
    comma: bool,
    animate_tail: bool,
    animate: bool,
) -> El {
    let (count_el, noun_text) = if let Some(count) = c.count {
        let num_end = c.text.find(char::is_whitespace).unwrap_or(c.text.len());
        let num_str = &c.text[..num_end];
        if num_str.parse::<usize>().is_ok() {
            // Settled (!live) or reduced-motion groups render plain text instead of `RollingText`
            // so their digits carry no `advance_in` or per-digit `clip_fade_linear` layers and
            // stay `PaintKeep`-reusable across idle frames. `child_exit(Transition::none())`
            // prevents settled `RollingText` wheel slots from ghost-fading over the static digit.
            let num = if !animate {
                with_stack_key_parts(&["odo-", group_key, "-", c.id.as_str()], |k| {
                    text(num_str.to_owned()).key(k)
                })
                .font(UI.features("\"tnum\""))
                .color(p.text)
                .transition(Transition::none())
                .child_exit(Transition::none())
            } else {
                with_stack_key_parts(&["odo-", group_key, "-", c.id.as_str()], |k| {
                    crate::odometer::odometer(k, num_str.to_owned(), count as f64, UI, p.text)
                })
            };
            (Some(num), &c.text[num_end..])
        } else {
            (None, c.text.as_str())
        }
    } else {
        (None, c.text.as_str())
    };

    let mut r = with_prefixed_key("c-", &c.id, |k| row().key(k)).center_y();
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
        let noun = if !animate {
            with_stack_key_parts(&["noun-", group_key, "-", c.id.as_str()], |k| {
                text(noun_text.to_owned()).key(k)
            })
            .font(UI)
            .color(p.text)
            .transition(Transition::none())
            .child_exit(Transition::none())
        } else {
            with_stack_key_parts(&["noun-", group_key, "-", c.id.as_str()], |k| {
                InlineSwap::new(k, noun_text, UI, p.text)
                    .extend(true)
                    .build()
            })
        };
        r = r.child(noun);
    }

    if animate_tail && animate {
        let wipe = Effect {
            opacity: 0.0,
            opacity_window: (0.0, 0.28),
            reveal: Some(Reveal {
                edge: Edge::Leading,
                feather: TAIL_FEATHER,
            }),
            ..Effect::IDENTITY
        };
        r = r.transition(
            Transition {
                insertion: wipe,
                ..Transition::identity()
            }
            .springs(SpringPair::new(SLIDE, rune::Spring::NONE)),
        );
    }
    r
}

fn render_car(
    p: &Pal,
    group_key: &str,
    slice: &CarSlice<'_>,
    trailing_dot: bool,
    seen_before: bool,
    animate: bool,
) -> El {
    let car = slice.car;
    let mut r = with_prefixed_key("car-", &car.id, |k| row().key(k))
        .gap(0.0)
        .center_y();
    if animate {
        r = r.animate_layout().animated_changes().motion(SLIDE);
    }

    if !car.verb.is_empty() {
        r = r.child(
            text(car.verb.clone())
                .key("verb")
                .pr(6.0)
                .font(UI)
                .color(p.muted),
        );
    }
    let pill_total = slice.chips + usize::from(slice.extra_chips > 0);
    for (i, ns) in car.chips.iter().take(slice.chips).enumerate() {
        r = r.child(
            with_prefixed_key("chip-", ns, |k| row().key(k))
                .pr(if i + 1 < pill_total { 4.0 } else { 0.0 })
                .center_y()
                .child(crate::tools::codemode::namespace_chip(p, ns)),
        );
    }
    if slice.extra_chips > 0 {
        r = r.child(
            row()
                .key("chip-more-wrap")
                .center_y()
                .child(more_chip(p, slice.extra_chips)),
        );
    }
    if pill_total > 0 && slice.clauses > 0 {
        r = r.child(text(", ").key("chip-comma").pl(1.0).font(UI).color(p.muted));
    }
    for (idx, c) in car.clauses.iter().take(slice.clauses).enumerate() {
        r = r.child(render_clause(
            p,
            group_key,
            c,
            idx > 0,
            seen_before && idx > 0,
            animate,
        ));
    }
    if trailing_dot {
        r = r.child(text("\u{00b7}").key("dot").px(6.0).font(UI).color(p.muted));
    }

    if seen_before && animate {
        // Zero-delay edge-locked linear reveal on the exact same SLIDE spring driving the
        // surviving car's horizontal glide: unrolls directly from the gliding car's left edge
        // with zero gap and zero dimming hole.
        let wipe = Effect {
            reveal: Some(Reveal {
                edge: Edge::Leading,
                feather: CAR_FEATHER,
            }),
            ..Effect::IDENTITY
        };
        r = r.transition(
            Transition {
                insertion: wipe,
                ..Transition::identity()
            }
            .springs(SpringPair::new(SLIDE, rune::Spring::NONE)),
        );
    }
    r
}

/// An activity label's words (`context-tool-group-title[data-activity]`): priority-ordered
/// self-verbed train cars gliding on one unified 0.30 s zero-bounce spring while `live`, and
/// static `PaintKeep`-reusable text once the turn has settled.
#[inline(never)]
fn build_activity_words(
    p: &Pal,
    key: &str,
    a: &activity::Activity,
    fit: &TrackFit<'_>,
    animate: bool,
    seen_before: bool,
) -> El {
    let mut track = row().key("track").gap(0.0).center_y();
    if animate {
        track = track.animate_layout().animated_changes().motion(SLIDE);
    }

    let fade_single = match fit {
        TrackFit::Full => {
            let len = a.cars.len();
            for (idx, car) in a.cars.iter().enumerate() {
                let slice = CarSlice {
                    car,
                    chips: car.chips.len(),
                    extra_chips: 0,
                    clauses: car.clauses.len(),
                };
                track = track.child(render_car(
                    p,
                    key,
                    &slice,
                    idx + 1 < len,
                    seen_before,
                    animate,
                ));
            }
            false
        }
        TrackFit::Fitted {
            cars,
            tail,
            fade_single,
        } => {
            let len = cars.len();
            for (idx, slice) in cars.iter().enumerate() {
                track = track.child(render_car(
                    p,
                    key,
                    slice,
                    idx + 1 < len,
                    seen_before,
                    animate,
                ));
            }
            if let OverflowTail::Clauses(more) = *tail {
                track = track.child(
                    row()
                        .key("more")
                        .center_y()
                        .child(text("\u{00b7}").key("dot").px(6.0).font(UI).color(p.muted))
                        .child(
                            rune::el::text_fmt(format_args!("+{more}"))
                                .key("count")
                                .font(UI.features("\"tnum\""))
                                .color(p.muted),
                        ),
                );
            }
            *fade_single
        }
    };

    let words = row()
        .key("words")
        .h_full()
        .center_y()
        .shrink()
        .min_w(0.0)
        .child(track);
    let words = if fade_single {
        words.clip_fade_x_linear(0.0, OVERFLOW_FADE)
    } else {
        words
    };
    if animate {
        words.animate_layout().animated_changes().motion(SLIDE)
    } else {
        words
    }
}

pub(super) fn activity_words<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    key: &str,
    a: &activity::Activity,
    live: bool,
    failed: bool,
) -> El {
    let mut activity_hash = None;
    let LabelMotion {
        animate,
        seen_before,
    } = label_motion(s, key, live, || {
        let h = hash_activity(a);
        activity_hash = Some(h);
        h
    });

    // Keep the single-line train-car strip bounded inside the trigger before the disclosure
    // chevron (`packages/session-ui/src/timeline-next/timeline-next.css:31-37`, `opencode#66821`).
    // Resolve overflow from the persistent column width (fast conservative upper bound, exact
    // `text::measure` only when near/over the edge) instead of per-row `layout_size_in` reads,
    // which started at `None` on every newly mounted row and forced `settle_layout_reads` to
    // discard Pass 1 and run a full second view/commit/text pass on every tab switch and scroll.
    let label = failed.then(|| crate::activity::script_notice::outcome_label(opencode_kit::model::Outcome::Error));
    let reserved = label.as_deref().map_or(0.0, |t| crate::activity::tag_width(t) + 6.0);
    let fit = fit_track(s, session, a, reserved, activity_hash);
    let words = build_activity_words(p, key, a, &fit, animate, seen_before);
    match label {
        Some(t) => row().shrink().min_w(0.0).center_y().gap(6.0).child(words).child(crate::activity::tag(p, &t, true)),
        None => words,
    }
}

/// The label of a group with no calls and no work that runs on (`usedLabel`):
/// `ui.messagePart.context.notice` ("{count} Notice(s)") over folded notices,
/// `ui.messagePart.tools.used` ("Used {count} {title}") over its thoughts, or "Updates" for
/// commentary alone.
#[derive(Debug, PartialEq)]
pub struct Label {
    pub count: Option<usize>,
    pub title: Box<str>,
    /// The words before the count, between it and the title, and after the title.
    pub before: Box<str>,
    pub between: Box<str>,
    pub after: Box<str>,
    /// The whole label, as its button names it.
    pub text: Box<str>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Label>() <= 96);

impl Label {
    pub fn text(&self) -> String {
        self.text.to_string()
    }

    /// `ui.messagePart.tools.used` for `count` and `title`, cut where its count and title stand.
    fn used(count: usize, title: String) -> Label {
        let text = opencode_i18n::plural!("ui.messagePart.tools.used", count, tools = title);
        let at = text.find(&title).unwrap_or(text.len());
        let before = text[..at].trim();
        let after: Box<str> = text.get(at + title.len()..).unwrap_or("").trim().into();
        let digits = count.to_string();
        match before.find(&digits) {
            Some(n) => Label {
                count: Some(count),
                before: before[..n].trim().into(),
                between: before[n + digits.len()..].trim().into(),
                after,
                title: title.into_boxed_str(),
                text: text.into_boxed_str(),
            },
            None => Label {
                count: None,
                before: before.into(),
                between: Box::default(),
                after,
                title: title.into_boxed_str(),
                text: text.into_boxed_str(),
            },
        }
    }

    /// A plural string containing `{{count}}` (`ui.messagePart.context.notice`), split at `count`.
    fn counted(count: usize, text: String) -> Label {
        let digits = count.to_string();
        match text.find(&digits) {
            Some(n) => Label {
                count: Some(count),
                before: text[..n].trim().into(),
                between: Box::default(),
                title: text[n + digits.len()..].trim().into(),
                after: Box::default(),
                text: text.into_boxed_str(),
            },
            None => Label {
                count: None,
                title: Box::default(),
                before: text.as_str().into(),
                between: Box::default(),
                after: Box::default(),
                text: text.into_boxed_str(),
            },
        }
    }
}

/// Fallback when there is no activity or single notice heading. Unlike official's
/// `usedLabel` (`packages/session-ui/src/timeline-next/tools/activity-label.ts:170-197`), folded
/// notices take precedence over folded thoughts so silent wakes read as `N Notices`. Thoughts one
/// after another count as one, as they show (`activity-label.ts:23-25`).
pub fn label(steps: &[Step]) -> Label {
    let notices = steps
        .iter()
        .filter(|s| matches!(s, Step::Notice(_)))
        .count();
    if notices > 0 {
        return Label::counted(
            notices,
            opencode_i18n::plural!("ui.messagePart.context.notice", notices),
        );
    }
    let is_thought = |s: &Step| matches!(s, Step::Thought { .. });
    let thoughts = steps
        .iter()
        .enumerate()
        .filter(|(i, s)| is_thought(s) && !(*i > 0 && is_thought(&steps[i - 1])))
        .count();
    if thoughts > 0 {
        return Label::used(
            thoughts,
            opencode_i18n::plural!("ui.messagePart.context.thought", thoughts),
        );
    }
    let updates = opencode_i18n::t!("ui.messagePart.context.updates");
    Label {
        count: None,
        title: Box::default(),
        before: updates.into(),
        between: Box::default(),
        after: Box::default(),
        text: updates.into(),
    }
}

#[inline(never)]
fn build_used_words(p: &Pal, key: &str, l: &Label, animate: bool) -> El {
    let words = |key: &'static str, words: &str| {
        (!words.is_empty()).then(|| text(words.to_owned()).key(key).font(UI).color(p.muted))
    };
    let count = |n: usize| {
        if !animate {
            with_stack_key_parts(&["odo-", key, "-count"], |k| text(n.to_string()).key(k))
                .font(UI.features("\"tnum\""))
                .color(p.text)
                .transition(Transition::none())
                .child_exit(Transition::none())
        } else {
            with_stack_key_parts(&["odo-", key, "-count"], |k| {
                crate::odometer::odometer(k, n.to_string(), n as f64, UI, p.text)
            })
        }
    };
    row()
        .key("words")
        .gap(4.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .children(words("used", &l.before))
        .children(l.count.map(count))
        .children(words("between", &l.between))
        .children((!l.title.is_empty()).then(|| {
            text(l.title.to_string())
                .key("title")
                .font(UI)
                .color(p.text)
                .shrink()
                .min_w(0.0)
                .truncate_fade()
        }))
        .children(words("after", &l.after))
}

/// "Used 2 Thoughts", "1 Notice", or "Updates" (`UsedTitle`).
pub(super) fn used_words<S: TimelineHost>(s: &S, p: &Pal, key: &str, l: &Label, live: bool) -> El {
    let animate = label_motion(s, key, live, || hash_used_label(l)).animate;
    build_used_words(p, key, l, animate)
}
