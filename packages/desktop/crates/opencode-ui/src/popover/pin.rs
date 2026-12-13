//! A popover that keeps to one side of its trigger while it is open.
//!
//! [`super::place`] flips a popover over its trigger whenever it doesn't fit on its own side
//! and fits on the other. That suits a menu whose height is settled when it opens. A popover
//! with a search field isn't one: every keystroke changes how tall it is, so it jumped from
//! above its trigger to below it and back between two keystrokes. [`place_pinned`] takes its
//! side from where the trigger is, which nothing the popover holds can move, and bounds the
//! popover to the room on that side, so it scrolls there instead of flipping.

use rune::{Align, El, Side};
use rune_knobs::Knobs;

/// How far inside the window Rune keeps an anchored overlay (`Anchor::DEFAULT_MARGIN`).
const MARGIN: f32 = 8.0;

/// The room a popover needs on the side it prefers to stay there: under it, it goes to the
/// other side when that one has more.
pub const MIN_ROOM: f32 = 280.0;

/// The side of `trigger` (`[x, y, w, h]`, in a window `window` wide and tall) a popover that
/// prefers `prefer` goes on, `gap` away, and how long it may be there: `prefer`, unless that
/// side has less than [`MIN_ROOM`] and the other has more.
pub fn pinned(prefer: Side, trigger: [f32; 4], window: [f32; 2], gap: f32) -> (Side, f32) {
    pinned_insets(prefer, trigger, window, [0.0; 4], gap)
}

fn pinned_insets(prefer: Side, trigger: [f32; 4], window: [f32; 2], insets: [f32; 4], gap: f32) -> (Side, f32) {
    let (start, len, min_edge, max_edge) = match prefer {
        Side::Top | Side::Bottom => (trigger[1], trigger[3], insets[0], (window[1] - insets[2]).max(insets[0])),
        Side::Left | Side::Right => (trigger[0], trigger[2], insets[3], (window[0] - insets[1]).max(insets[3])),
    };
    let before = start.min(max_edge) - min_edge - gap - MARGIN;
    let after = max_edge - (start + len).max(min_edge) - gap - MARGIN;
    let (own, other, opposite) = match prefer {
        Side::Top => (before, after, Side::Bottom),
        Side::Bottom => (after, before, Side::Top),
        Side::Left => (before, after, Side::Right),
        Side::Right => (after, before, Side::Left),
    };
    let (side, room) = if own < MIN_ROOM && other > own { (opposite, other) } else { (prefer, own) };
    // A little short of the room, as Rune's own fit is, so the popover never reads as
    // overflowing its side by a rounding.
    (side, (room - 0.5).floor().max(0.0))
}

/// [`super::place`] for a popover whose height changes while it is open (a search field over a
/// list): it goes on the side [`pinned`] gives (clear of phone safe-area insets and any open
/// on-screen keyboard) and is at most as long as the room there (its scroll shrinks to fit), so
/// it stays on that side whatever it holds. Before the trigger's first layout it is placed as
/// [`super::place`] places it.
pub fn place_pinned(k: &Knobs, surface: El, anchor: &str, prefer: Side, align: Align, gap: f32) -> El {
    let [top, right, bottom, left] = crate::style::safe_area();
    let insets = [top, right, bottom.max(crate::style::keyboard_inset()), left];
    let spot = rune::memo::layout_size("zoom").and_then(|window| {
        rune::memo::window_layout_with(anchor, move |trigger| pinned_insets(prefer, trigger, window, insets, gap))
    });
    let Some((side, room)) = spot else {
        let surface = match rune::memo::layout_size("zoom") {
            Some([_, h]) if insets[0] > 0.0 || insets[2] > 0.0 => {
                surface.max_h((h - insets[0] - insets[2] - 2.0 * MARGIN).max(0.0))
            }
            _ => surface,
        };
        return super::place(k, surface, anchor, prefer, align, gap);
    };
    let surface = match side {
        Side::Top | Side::Bottom => surface.max_h(room),
        Side::Left | Side::Right => surface.max_w(room),
    };
    super::place(k, surface, anchor, side, align, gap)
}
