//! Persistent-column-width measurement and greedy clause/chip truncation for collapsed activity
//! group labels ([`super`]).

use opencode_ui::virtual_key::format_u64;
use rune::TextStyle;

use crate::activity::label::{self as activity, Car, Clause};
use crate::style::UI;

/// Room reserved to the right of `words` inside `turns::group`'s trigger row:
/// `gap(4.0)` + arrow `ml(2.0)` + arrow `w(16.0)`.
pub(super) const TRIGGER_CHEVRON_W: f32 = 22.0;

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

#[inline]
fn format_plus(n: usize, buf: &mut [u8; 24]) -> &str {
    let mut digits = [0u8; 20];
    let text = format_u64(n as u64, &mut digits);
    buf[0] = b'+';
    let end = 1 + text.len();
    buf[1..end].copy_from_slice(text.as_bytes());
    std::str::from_utf8(&buf[..end]).unwrap_or("+0")
}

fn add_slice_width(
    mut w: f32,
    s: &CarSlice<'_>,
    comma_w: f32,
    badge_pad: f32,
    chip_font: TextStyle,
    more_font: TextStyle,
) -> f32 {
    let measure = |txt: &str, style| rune::text::measure(txt, &[], style, None).0;
    if !s.car.verb.is_empty() {
        w += measure(&s.car.verb, UI) + 6.0;
    }
    let pill_total = s.chips + usize::from(s.extra_chips > 0);
    for (i, ns) in s.car.chips.iter().take(s.chips).enumerate() {
        w += measure(ns, chip_font) + badge_pad + if i + 1 < pill_total { 4.0 } else { 0.0 };
    }
    if s.extra_chips > 0 {
        let mut buf = [0u8; 24];
        w += measure(format_plus(s.extra_chips, &mut buf), more_font) + badge_pad;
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
    w
}

fn measure_slices_width(slices: &[CarSlice<'_>], comma_w: f32, dot_w: f32) -> f32 {
    let badge_pad = 2.0 * crate::activity::BADGE_PX;
    let chip_font = UI.lh(crate::activity::BADGE_H);
    let more_font = chip_font.features("\"tnum\"");
    let mut w = 0.0f32;
    for (idx, s) in slices.iter().enumerate() {
        w = add_slice_width(w, s, comma_w, badge_pad, chip_font, more_font);
        if idx + 1 < slices.len() {
            w += dot_w;
        }
    }
    w
}

#[inline(never)]
pub(super) fn measure_full_track(a: &activity::Activity) -> (f32, f32, f32) {
    let comma_w = rune::text::measure(", ", &[], UI, None).0;
    let dot_w = rune::text::measure("\u{00b7}", &[], UI, None).0 + 12.0;
    let badge_pad = 2.0 * crate::activity::BADGE_PX;
    let chip_font = UI.lh(crate::activity::BADGE_H);
    let more_font = chip_font.features("\"tnum\"");
    let len = a.cars.len();
    let mut exact = 0.0f32;
    for (idx, car) in a.cars.iter().enumerate() {
        let slice = CarSlice {
            car,
            chips: car.chips.len(),
            extra_chips: 0,
            clauses: car.clauses.len(),
        };
        exact = add_slice_width(exact, &slice, comma_w, badge_pad, chip_font, more_font);
        if idx + 1 < len {
            exact += dot_w;
        }
    }
    (exact, comma_w, dot_w)
}

#[inline(never)]
pub(super) fn fit_track_for_avail<'a>(
    a: &'a activity::Activity,
    comma_w: f32,
    dot_w: f32,
    avail: f32,
) -> TrackFit<'a> {
    let measure = |txt: &str, style| rune::text::measure(txt, &[], style, None).0;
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
                    CarSlice {
                        car,
                        chips,
                        extra_chips: car.chips.len() - chips,
                        clauses: car.clauses.len(),
                    }
                })
                .collect();
            if measure_slices_width(&capped, comma_w, dot_w) <= budget {
                return TrackFit::Fitted {
                    cars: capped,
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
    let badge_pad = 2.0 * crate::activity::BADGE_PX;
    let chip_font = UI.lh(crate::activity::BADGE_H);
    let more_chip_font = chip_font.features("\"tnum\"");
    let tnum = UI.features("\"tnum\"");
    let chip_w = |ns: &str| measure(ns, chip_font) + badge_pad;
    let more_chip_w = |n: usize| {
        let mut buf = [0u8; 24];
        measure(format_plus(n, &mut buf), more_chip_font) + badge_pad
    };
    let tail_more_w = |n: usize| {
        let mut buf = [0u8; 24];
        dot_w + measure(format_plus(n, &mut buf), tnum)
    };

    let mut slices: Vec<CarSlice<'a>> = Vec::with_capacity(a.cars.len());
    let mut used_w = 0.0f32;
    let mut accounted_items = 0usize;
    let mut pending_extra = 0usize;
    for car in &a.cars {
        if car.chips.is_empty() && car.clauses.is_empty() {
            continue;
        }
        let car_prefix_w = (if slices.is_empty() { 0.0 } else { dot_w })
            + (if car.verb.is_empty() {
                0.0
            } else {
                measure(&car.verb, UI) + 6.0
            });
        let mut kept_chips = 0usize;
        let mut car_extra_chips = 0usize;
        let mut kept_clauses = 0usize;
        let mut stopped = false;

        if let Some(ns) = car.chips.first() {
            let pin_w = if pending_extra > 0 {
                4.0 + more_chip_w(pending_extra)
            } else {
                0.0
            };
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
                let pin_w = if pending_extra > 0 {
                    4.0 + more_chip_w(pending_extra)
                } else {
                    0.0
                };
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
