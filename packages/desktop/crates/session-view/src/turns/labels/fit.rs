//! Persistent-column-width measurement and greedy clause/chip truncation for collapsed activity
//! group labels ([`super`]).

use std::rc::Rc;

use opencode_ui::virtual_key::format_u64;
use rune::TextStyle;

use super::cache::{
    MeasuredCar, MeasuredTrack, MetricsStamp, PLUS_CACHE_LEN, PlusKind, TrackCounts,
    activity_counts, lookup_plus, lookup_separators, lookup_track, store_plus, store_separators,
    store_track,
};
use crate::activity::label::{self as activity, Car, Clause};
use crate::style::UI;

/// Room reserved to the right of `words` inside `turns::group`'s trigger row:
/// `gap(4.0)` + arrow `ml(2.0)` + arrow `w(16.0)`.
pub(super) const TRIGGER_CHEVRON_W: f32 = 22.0;

// Compile-time constants independent of `opencode_ui::readability::stamp()` and `device_scale()`
// (`rune::text::measure` shapes at fixed `scale = 1.0`), so `rune::text::metrics_stamp()` is the
// sole font/metrics invalidation input for cached label widths (bypassed when `None`).
const BADGE_PAD: f32 = 2.0 * crate::activity::BADGE_PX;
const CHIP_FONT: TextStyle = UI.lh(crate::activity::BADGE_H);
const MORE_CHIP_FONT: TextStyle = CHIP_FONT.features("\"tnum\"");
const TNUM_FONT: TextStyle = UI.features("\"tnum\"");

/// How a collapsed activity summary fits inside the trigger column before the disclosure chevron.
/// Unlike official's raw CSS `text-overflow` / linear mask (`timeline-next.css:31-37`), which
/// slices numbers and words in half (`Read 1 file, 9 sea`), overflowing summaries cap MCP chips
/// with `[+N]` or stop cleanly at whole clause boundaries (` · +N`).
pub(super) enum TrackFit<'a> {
    Full,
    Fitted {
        cars: Vec<CarSlice<'a>>,
        tail: OverflowTail,
        fade_single: bool,
    },
}

pub(super) struct CarSlice<'a> {
    pub(super) car: &'a Car,
    pub(super) chips: usize,
    pub(super) extra_chips: usize,
    pub(super) clauses: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OverflowTail {
    None,
    Clauses(usize),
}

fn str_width_upper(s: &str) -> f32 {
    // Headroom above Inter 13 pt widest ASCII ('W' ≈ 12.77 pt) and wide symbols ('⟷' ≈ 22.71 pt).
    if s.is_ascii() {
        return s.len() as f32 * 14.5;
    }
    s.chars()
        .map(|c| if c.is_ascii() { 14.5 } else { 26.0 })
        .sum()
}

pub(super) fn track_width_upper(a: &activity::Activity) -> f32 {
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
    if c.count.is_some() {
        let num_end = c.text.find(char::is_whitespace).unwrap_or(c.text.len());
        let num_str = &c.text[..num_end];
        if num_str.parse::<usize>().is_ok() {
            let mut w = rune::text::measure(num_str, &[], TNUM_FONT, None).0;
            let rest = &c.text[num_end..];
            if !rest.is_empty() {
                w += rune::text::measure(rest, &[], UI, None).0;
            }
            return w;
        }
    }
    rune::text::measure(&c.text, &[], UI, None).0
}

#[inline]
fn format_plus(n: usize, buf: &mut [u8; 24]) -> &str {
    let mut digits = [0u8; 20];
    let text = format_u64(n as u64, &mut digits);
    buf[0] = b'+';
    let end = 1 + text.len();
    buf[1..end].copy_from_slice(text.as_bytes());
    std::str::from_utf8(&buf[..end]).unwrap_or("+0")
}

fn measure_separators(stamp: Option<MetricsStamp>) -> (f32, f32) {
    if let Some(stamp) = stamp
        && let Some(seps) = lookup_separators(stamp)
    {
        return seps;
    }
    let comma_w = rune::text::measure(", ", &[], UI, None).0;
    let dot_w = rune::text::measure("\u{00b7}", &[], UI, None).0 + 12.0;
    let seps = (comma_w, dot_w);
    if let Some(stamp) = stamp
        && rune::text::metrics_stamp() == Some(stamp)
    {
        store_separators(stamp, seps);
    }
    seps
}

fn measure_plus(n: usize, kind: PlusKind) -> f32 {
    let style = match kind {
        PlusKind::Chip => MORE_CHIP_FONT,
        PlusKind::Tail => TNUM_FONT,
    };
    let measure_raw = || {
        let mut buf = [0u8; 24];
        rune::text::measure(format_plus(n, &mut buf), &[], style, None).0
    };
    let Some(idx) = n.checked_sub(1).filter(|&idx| idx < PLUS_CACHE_LEN) else {
        return measure_raw();
    };
    let Some(stamp) = rune::text::metrics_stamp() else {
        return measure_raw();
    };
    if let Some(width) = lookup_plus(stamp, idx, kind) {
        return width;
    }
    let width = measure_raw();
    if !width.is_nan() && rune::text::metrics_stamp() == Some(stamp) {
        store_plus(stamp, idx, kind, width);
    }
    width
}

fn add_slice_width(mut w: f32, s: &CarSlice<'_>, mc: &MeasuredCar, track: &MeasuredTrack) -> f32 {
    if let Some(verb_w) = mc.verb_w {
        w += verb_w + 6.0;
    }
    let pill_total = s.chips + usize::from(s.extra_chips > 0);
    let chips = track
        .chip_ws
        .get(mc.chip_start..mc.chip_start + mc.chip_len)
        .unwrap_or(&[]);
    for (i, &chip_w) in chips.iter().take(s.chips).enumerate() {
        w += chip_w + BADGE_PAD + if i + 1 < pill_total { 4.0 } else { 0.0 };
    }
    if s.extra_chips > 0 {
        w += measure_plus(s.extra_chips, PlusKind::Chip) + BADGE_PAD;
    }
    if pill_total > 0 && s.clauses > 0 {
        w += 1.0 + track.comma_w;
    }
    let clauses = track
        .clause_ws
        .get(mc.clause_start..mc.clause_start + mc.clause_len)
        .unwrap_or(&[]);
    for (ci, &clause_w) in clauses.iter().take(s.clauses).enumerate() {
        if ci > 0 {
            w += track.comma_w;
        }
        w += clause_w;
    }
    w
}

fn build_measured_track(
    a: &activity::Activity,
    (comma_w, dot_w): (f32, f32),
    counts: TrackCounts,
) -> MeasuredTrack {
    let mut cars = Vec::with_capacity(a.cars.len());
    let mut chip_ws = Vec::with_capacity(counts.chips);
    let mut clause_ws = Vec::with_capacity(counts.clauses);
    for car in &a.cars {
        let verb_w = (!car.verb.is_empty()).then(|| rune::text::measure(&car.verb, &[], UI, None).0);
        let chip_start = chip_ws.len();
        for ns in &car.chips {
            chip_ws.push(rune::text::measure(ns, &[], CHIP_FONT, None).0);
        }
        let clause_start = clause_ws.len();
        for c in &car.clauses {
            clause_ws.push(measure_clause_width(c));
        }
        cars.push(MeasuredCar {
            verb_w,
            chip_start,
            chip_len: car.chips.len(),
            clause_start,
            clause_len: car.clauses.len(),
        });
    }
    let mut track = MeasuredTrack {
        exact: 0.0,
        comma_w,
        dot_w,
        cars: cars.into_boxed_slice(),
        chip_ws: chip_ws.into_boxed_slice(),
        clause_ws: clause_ws.into_boxed_slice(),
    };
    let len = a.cars.len();
    let mut exact = 0.0f32;
    for (idx, (car, mc)) in a.cars.iter().zip(track.cars.iter()).enumerate() {
        let slice = CarSlice {
            car,
            chips: car.chips.len(),
            extra_chips: 0,
            clauses: car.clauses.len(),
        };
        exact = add_slice_width(exact, &slice, mc, &track);
        if idx + 1 < len {
            exact += dot_w;
        }
    }
    track.exact = exact;
    track
}

#[inline(never)]
pub(super) fn measure_track(a: &activity::Activity, activity_hash: u64) -> Rc<MeasuredTrack> {
    let counts = activity_counts(a);
    let Some(stamp) = rune::text::metrics_stamp() else {
        return Rc::new(build_measured_track(a, measure_separators(None), counts));
    };
    if let Some(hit) = lookup_track(stamp, a, activity_hash, counts) {
        return hit;
    }
    let seps = measure_separators(Some(stamp));
    let track = Rc::new(build_measured_track(a, seps, counts));
    if rune::text::metrics_stamp() == Some(stamp) {
        store_track(stamp, activity_hash, counts.text_bytes, Rc::clone(&track));
    }
    track
}

fn capped_slice(car: &Car, cap: usize) -> CarSlice<'_> {
    let chips = car.chips.len().min(cap);
    CarSlice {
        car,
        chips,
        extra_chips: car.chips.len() - chips,
        clauses: car.clauses.len(),
    }
}

#[inline(never)]
pub(super) fn fit_track_for_avail<'a>(
    a: &'a activity::Activity,
    track: &MeasuredTrack,
    avail: f32,
) -> TrackFit<'a> {
    let budget = (avail - 1.0).max(0.0);
    // Step 1: if capping excess MCP namespace chips to 2 (or 1) plus `[+N]` lets every car and
    // clause fit in full, preserve the complete train-car summary.
    let len = a.cars.len();
    for cap in [2usize, 1usize] {
        if a.cars.iter().any(|c| c.chips.len() > cap) {
            let mut w = 0.0f32;
            for (idx, (car, mc)) in a.cars.iter().zip(track.cars.iter()).enumerate() {
                let slice = capped_slice(car, cap);
                w = add_slice_width(w, &slice, mc, track);
                if idx + 1 < len {
                    w += track.dot_w;
                }
            }
            if w <= budget {
                let cars = a.cars.iter().map(|car| capped_slice(car, cap)).collect();
                return TrackFit::Fitted {
                    cars,
                    tail: OverflowTail::None,
                    fade_single: false,
                };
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
    let comma_w = track.comma_w;
    let dot_w = track.dot_w;
    let more_chip_w = |n: usize| measure_plus(n, PlusKind::Chip) + BADGE_PAD;
    let tail_more_w = |n: usize| dot_w + measure_plus(n, PlusKind::Tail);

    let mut slices: Vec<CarSlice<'a>> = Vec::with_capacity(len);
    let mut used_w = 0.0f32;
    let mut accounted_items = 0usize;
    let mut pending_extra = 0usize;
    for (car, mc) in a.cars.iter().zip(track.cars.iter()) {
        if car.chips.is_empty() && car.clauses.is_empty() {
            continue;
        }
        let car_prefix_w = (if slices.is_empty() { 0.0 } else { dot_w })
            + mc.verb_w.map_or(0.0, |verb_w| verb_w + 6.0);
        let mut kept_chips = 0usize;
        let mut car_extra_chips = 0usize;
        let mut kept_clauses = 0usize;
        let mut stopped = false;

        if mc.chip_len > 0
            && let Some(&first_chip_w) = track.chip_ws.get(mc.chip_start)
        {
            let pin_w = if pending_extra > 0 {
                4.0 + more_chip_w(pending_extra)
            } else {
                0.0
            };
            let step_w = pin_w + car_prefix_w + (first_chip_w + BADGE_PAD);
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
            let clause_ws = track
                .clause_ws
                .get(mc.clause_start..mc.clause_start + mc.clause_len)
                .unwrap_or(&[]);
            for &cw in clause_ws {
                let pin_w = if pending_extra > 0 {
                    4.0 + more_chip_w(pending_extra)
                } else {
                    0.0
                };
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
                let reserve_w = if remaining == 0 {
                    0.0
                } else {
                    tail_more_w(remaining)
                };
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
            slices.push(CarSlice {
                car,
                chips: kept_chips,
                extra_chips: car_extra_chips,
                clauses: kept_clauses,
            });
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
            TrackFit::Fitted {
                cars: slices,
                tail: OverflowTail::None,
                fade_single: true,
            }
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
        (
            OverflowTail::Clauses(omitted),
            used_w + tail_more_w(omitted),
        )
    };
    TrackFit::Fitted {
        cars: slices,
        tail,
        fade_single: final_w > avail,
    }
}
