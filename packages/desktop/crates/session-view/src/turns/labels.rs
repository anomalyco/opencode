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
/// Fallback trailing linear fade when even the single first item of a summary (e.g. a very long
/// edited filename in a narrow split column) exceeds the trigger width (`1.5 em` at 13 pt `UI`).
const OVERFLOW_FADE: f32 = 19.5;
/// Room reserved to the right of `words` inside `turns::group`'s trigger row:
/// `gap(4.0)` + arrow `ml(2.0)` + arrow `w(16.0)`.
const TRIGGER_CHEVRON_W: f32 = 22.0;

/// How a collapsed activity summary fits inside the trigger column before the disclosure chevron.
/// Unlike official's raw CSS `text-overflow` / linear mask (`timeline-next.css:31-37`), which
/// slices numbers and words in half (`Read 1 file, 9 sea`), overflowing summaries cap MCP chips
/// with `[+N]` or stop cleanly at whole clause boundaries (` · +N`).
enum TrackFit<'a> {
    Full,
    Fitted {
        cars: Vec<CarSlice<'a>>,
        tail: OverflowTail,
        fade_single: bool,
    },
}

struct CarSlice<'a> {
    car: &'a Car,
    chips: usize,
    extra_chips: usize,
    clauses: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverflowTail {
    None,
    Clauses(usize),
}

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

fn measure_clause_width(c: &Clause) -> f32 {
    let tnum = UI.features("\"tnum\"");
    if c.count.is_some() {
        let num_end = c.text.find(char::is_whitespace).unwrap_or(c.text.len());
        let num_str = &c.text[..num_end];
        if num_str.parse::<usize>().is_ok() {
            let mut w = rune::text::measure(num_str, &[], tnum, None).0;
            let rest = &c.text[num_end..];
            if !rest.is_empty() {
                w += rune::text::measure(rest, &[], UI, None).0;
            }
            return w;
        }
    }
    rune::text::measure(&c.text, &[], UI, None).0
}

fn measure_slices_width(slices: &[CarSlice<'_>], comma_w: f32, dot_w: f32) -> f32 {
    let badge_pad = 2.0 * crate::activity::BADGE_PX;
    let chip_font = UI.lh(crate::activity::BADGE_H);
    let more_font = chip_font.features("\"tnum\"");
    let measure = |s: &str, style| rune::text::measure(s, &[], style, None).0;
    let mut w = 0.0f32;
    for (idx, s) in slices.iter().enumerate() {
        if !s.car.verb.is_empty() {
            w += measure(&s.car.verb, UI) + 6.0;
        }
        let pill_total = s.chips + usize::from(s.extra_chips > 0);
        for (i, ns) in s.car.chips.iter().take(s.chips).enumerate() {
            w += measure(ns, chip_font) + badge_pad + if i + 1 < pill_total { 4.0 } else { 0.0 };
        }
        if s.extra_chips > 0 {
            w += measure(&format!("+{}", s.extra_chips), more_font) + badge_pad;
        }
        if pill_total > 0 && s.clauses > 0 {
            w += 1.0 + comma_w;
        }
        for (ci, c) in s.car.clauses.iter().take(s.clauses).enumerate() {
            if ci > 0 {
                w += comma_w;
            }
            w += measure_clause_width(c);
        }
        if idx + 1 < slices.len() {
            w += dot_w;
        }
    }
    w
}

fn fit_track<'a, S: TimelineHost>(s: &S, session: &str, a: &'a activity::Activity) -> TrackFit<'a> {
    let upper = track_width_upper(a);
    if upper <= 0.5 || !crate::tools::column_below(s, session, upper + TRIGGER_CHEVRON_W) {
        return TrackFit::Full;
    }
    let measure = |txt: &str, style| rune::text::measure(txt, &[], style, None).0;
    let comma_w = measure(", ", UI);
    let dot_w = measure("\u{00b7}", UI) + 12.0;
    let full_slices: Vec<CarSlice<'a>> = a
        .cars
        .iter()
        .map(|car| CarSlice { car, chips: car.chips.len(), extra_chips: 0, clauses: car.clauses.len() })
        .collect();
    let exact = measure_slices_width(&full_slices, comma_w, dot_w);
    if exact <= 0.5 || !crate::tools::column_below(s, session, exact + TRIGGER_CHEVRON_W) {
        return TrackFit::Full;
    }
    let avail = (crate::tools::column_min(s, session, exact + TRIGGER_CHEVRON_W) - TRIGGER_CHEVRON_W).max(0.0);

    let budget = (avail - 1.0).max(0.0);
    // Step 1: if capping excess MCP namespace chips to 2 (or 1) plus `[+N]` lets every car and
    // clause fit in full, preserve the complete train-car summary.
    for cap in [2usize, 1usize] {
        if a.cars.iter().any(|c| c.chips.len() > cap) {
            let capped: Vec<CarSlice<'a>> = a
                .cars
                .iter()
                .map(|car| {
                    let chips = car.chips.len().min(cap);
                    CarSlice { car, chips, extra_chips: car.chips.len() - chips, clauses: car.clauses.len() }
                })
                .collect();
            if measure_slices_width(&capped, comma_w, dot_w) <= budget {
                return TrackFit::Fitted { cars: capped, tail: OverflowTail::None, fade_single: false };
            }
        }
    }

    // Step 2: walk left-to-right across whole chips and clauses, stopping cleanly at the last
    // boundary that fits. Multi-chip cars stay capped at 1 chip so narrowing across Step 1 ->
    // Step 2 never re-expands collapsed chips (`[s1] [+K]` when clauses/cars after `car`'s chips
    // are kept; folded into `[+N]` or ` · +N` when stopping at `s1` with 0 clauses kept).
    let total_items: usize = a.cars.iter().map(|c| c.chips.len() + c.clauses.len()).sum();
    if total_items == 0 {
        return TrackFit::Full;
    }
    let badge_pad = 2.0 * crate::activity::BADGE_PX;
    let chip_font = UI.lh(crate::activity::BADGE_H);
    let more_chip_font = chip_font.features("\"tnum\"");
    let tnum = UI.features("\"tnum\"");
    let chip_w = |ns: &str| measure(ns, chip_font) + badge_pad;
    let more_chip_w = |n: usize| measure(&format!("+{n}"), more_chip_font) + badge_pad;
    let tail_more_w = |n: usize| dot_w + measure(&format!("+{n}"), tnum);

    let mut slices: Vec<CarSlice<'a>> = Vec::with_capacity(a.cars.len());
    let mut used_w = 0.0f32;
    let mut accounted_items = 0usize;
    let mut pending_extra = 0usize;
    for car in &a.cars {
        if car.chips.is_empty() && car.clauses.is_empty() {
            continue;
        }
        let car_prefix_w = (if slices.is_empty() { 0.0 } else { dot_w })
            + (if car.verb.is_empty() { 0.0 } else { measure(&car.verb, UI) + 6.0 });
        let mut kept_chips = 0usize;
        let mut car_extra_chips = 0usize;
        let mut kept_clauses = 0usize;
        let mut stopped = false;

        if let Some(ns) = car.chips.first() {
            let pin_w = if pending_extra > 0 { 4.0 + more_chip_w(pending_extra) } else { 0.0 };
            let step_w = pin_w + car_prefix_w + chip_w(ns);
            let next_accounted = accounted_items + pending_extra + 1;
            let remaining = total_items - next_accounted;
            let only_this_car_chips_left = remaining > 0 && remaining == car.chips.len() - 1;
            let reserve_w = if remaining == 0 {
                0.0
            } else if only_this_car_chips_left {
                4.0 + more_chip_w(remaining)
            } else {
                tail_more_w(remaining)
            };
            if accounted_items == 0 || used_w + step_w + reserve_w <= budget {
                if pending_extra > 0
                    && let Some(prev) = slices.last_mut()
                {
                    prev.extra_chips = pending_extra;
                }
                used_w += step_w;
                accounted_items = next_accounted;
                kept_chips = 1;
                pending_extra = car.chips.len() - 1;
            } else {
                stopped = true;
            }
        }

        if !stopped {
            for c in &car.clauses {
                let pin_w = if pending_extra > 0 { 4.0 + more_chip_w(pending_extra) } else { 0.0 };
                let cw = measure_clause_width(c);
                let step_w = pin_w
                    + if kept_chips == 0 && kept_clauses == 0 {
                        car_prefix_w + cw
                    } else if kept_clauses == 0 {
                        1.0 + comma_w + cw
                    } else {
                        comma_w + cw
                    };
                let next_accounted = accounted_items + pending_extra + 1;
                let remaining = total_items - next_accounted;
                let reserve_w = if remaining == 0 { 0.0 } else { tail_more_w(remaining) };
                if accounted_items == 0 || used_w + step_w + reserve_w <= budget {
                    if pending_extra > 0 {
                        if kept_chips > 0 {
                            car_extra_chips = pending_extra;
                        } else if let Some(prev) = slices.last_mut() {
                            prev.extra_chips = pending_extra;
                        }
                        pending_extra = 0;
                    }
                    used_w += step_w;
                    accounted_items = next_accounted;
                    kept_clauses += 1;
                } else {
                    stopped = true;
                    break;
                }
            }
        }

        if kept_chips > 0 || kept_clauses > 0 {
            slices.push(CarSlice { car, chips: kept_chips, extra_chips: car_extra_chips, clauses: kept_clauses });
        }
        if stopped {
            break;
        }
    }

    let omitted = total_items.saturating_sub(accounted_items);
    if omitted == 0 {
        return if used_w <= avail {
            TrackFit::Full
        } else {
            TrackFit::Fitted { cars: slices, tail: OverflowTail::None, fade_single: true }
        };
    }

    let (tail, final_w) = if let Some(last) = slices.last_mut()
        && last.clauses == 0
        && last.car.clauses.is_empty()
        && last.chips + omitted == last.car.chips.len()
    {
        last.extra_chips = omitted;
        (OverflowTail::None, used_w + 4.0 + more_chip_w(omitted))
    } else {
        (OverflowTail::Clauses(omitted), used_w + tail_more_w(omitted))
    };
    TrackFit::Fitted { cars: slices, tail, fade_single: final_w > avail }
}

fn more_chip(p: &Pal, count: usize) -> El {
    crate::activity::micro_badge(
        p,
        "chip-more",
        crate::activity::whisper_tint(p),
        p.border,
        text(format!("+{count}")).font(UI.lh(crate::activity::BADGE_H).features("\"tnum\"")).color(p.muted),
    )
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
                text(num_str.to_owned()).key(num_key).font(UI.features("\"tnum\"")).color(p.text).transition(Transition::none())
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
            Transition { insertion: wipe, ..Transition::identity() }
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
    let mut r = row().key(format!("car-{}", car.id)).gap(0.0).center_y();
    if animate {
        r = r.animate_layout().animated_changes().motion(SLIDE);
    }

    if !car.verb.is_empty() {
        r = r.child(text(car.verb.clone()).key("verb").pr(6.0).font(UI).color(p.muted));
    }
    let pill_total = slice.chips + usize::from(slice.extra_chips > 0);
    for (i, ns) in car.chips.iter().take(slice.chips).enumerate() {
        r = r.child(
            row()
                .key(format!("chip-{ns}"))
                .pr(if i + 1 < pill_total { 4.0 } else { 0.0 })
                .center_y()
                .child(crate::tools::codemode::namespace_chip(p, ns)),
        );
    }
    if slice.extra_chips > 0 {
        r = r.child(row().key("chip-more-wrap").center_y().child(more_chip(p, slice.extra_chips)));
    }
    if pill_total > 0 && slice.clauses > 0 {
        r = r.child(text(", ").key("chip-comma").pl(1.0).font(UI).color(p.muted));
    }
    for (idx, c) in car.clauses.iter().take(slice.clauses).enumerate() {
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
            Transition { insertion: wipe, ..Transition::identity() }
                .springs(SpringPair::new(SLIDE, rune::Spring::NONE)),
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

    // Keep the single-line train-car strip bounded inside the trigger before the disclosure
    // chevron (`packages/session-ui/src/timeline-next/timeline-next.css:31-37`, `opencode#66821`).
    // Resolve overflow from the persistent column width (fast conservative upper bound, exact
    // `text::measure` only when near/over the edge) instead of per-row `layout_size_in` reads,
    // which started at `None` on every newly mounted row and forced `settle_layout_reads` to
    // discard Pass 1 and run a full second view/commit/text pass on every tab switch and scroll.
    let fit = fit_track(s, session, a);

    let mut track = row().key("track").gap(0.0).center_y();
    if animate {
        track = track.animate_layout().animated_changes().motion(SLIDE);
    }

    let fade_single = match &fit {
        TrackFit::Full => {
            let len = a.cars.len();
            for (idx, car) in a.cars.iter().enumerate() {
                let slice = CarSlice { car, chips: car.chips.len(), extra_chips: 0, clauses: car.clauses.len() };
                track = track.child(render_car(p, key, &slice, idx + 1 < len, seen_before, animate));
            }
            false
        }
        TrackFit::Fitted { cars, tail, fade_single } => {
            let len = cars.len();
            for (idx, slice) in cars.iter().enumerate() {
                track = track.child(render_car(p, key, slice, idx + 1 < len, seen_before, animate));
            }
            if let OverflowTail::Clauses(more) = *tail {
                track = track.child(
                    row()
                        .key("more")
                        .center_y()
                        .child(text("\u{00b7}").key("dot").px(6.0).font(UI).color(p.muted))
                        .child(text(format!("+{more}")).key("count").font(UI.features("\"tnum\"")).color(p.muted)),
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

/// "1 Notice" / "3 Notices", "Used 2 Thoughts", or "Updates" (`usedLabel`). Unlike official's
/// `usedLabel` (`packages/session-ui/src/timeline-next/tools/activity-label.ts:170-197`), folded
/// notices take precedence over folded thoughts so silent wakes read as `N Notices`. Thoughts one
/// after another count as one, as they show (`activity-label.ts:23-25`).
pub fn label(steps: &[Step]) -> Label {
    let notices = steps.iter().filter(|s| matches!(s, Step::Notice(_))).count();
    if notices > 0 {
        return Label::counted(notices, opencode_i18n::plural!("ui.messagePart.context.notice", notices));
    }
    let is_thought = |s: &Step| matches!(s, Step::Thought { .. });
    let thoughts = steps.iter().enumerate().filter(|(i, s)| is_thought(s) && !(*i > 0 && is_thought(&steps[i - 1]))).count();
    if thoughts > 0 {
        return Label::used(thoughts, opencode_i18n::plural!("ui.messagePart.context.thought", thoughts));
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

/// "Used 2 Thoughts", "1 Notice", or "Updates" (`UsedTitle`).
pub(super) fn used_words<S: TimelineHost>(s: &S, p: &Pal, key: &str, l: &Label, live: bool) -> El {
    let animate = live && s.smooth_timeline();
    let words = |key: &'static str, words: &str| (!words.is_empty()).then(|| text(words.to_owned()).key(key).font(UI).color(p.muted));
    let count = |n: usize| {
        let count_key = format!("odo-{key}-count");
        if !animate {
            text(n.to_string()).key(count_key).font(UI.features("\"tnum\"")).color(p.text).transition(Transition::none())
        } else {
            crate::odometer::odometer(count_key, n.to_string(), n as f64, UI, p.text)
        }
    };
    row().key("words").gap(4.0).center_y().shrink().min_w(0.0)
        .children(words("used", &l.before))
        .children(l.count.map(count))
        .children(words("between", &l.between))
        .children((!l.title.is_empty()).then(|| text(l.title.to_string()).key("title").font(UI).color(p.text).shrink().min_w(0.0).truncate_fade()))
        .children(words("after", &l.after))
}
