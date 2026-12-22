//! Live numbers that roll like an odometer, backed by Kit's `RollingText` port: each digit
//! place is a wheel behind a tight `clip_fade_linear` window, rolling up as the number grows and
//! down as it shrinks at full opacity, with tabular digits and width gliding smoothly.

use std::cell::Cell;

use rune::{Color, El, Spring, TextStyle};
use rune_kit::RollingText;

/// House spring for odometer rolls: Motion.dev `{ visualDuration: 0.30, bounce: 0.0 }`.
pub const SPRING: Spring = crate::roll::ROLL;

thread_local! {
    static REDUCED_MOTION: Cell<bool> = const { Cell::new(false) };
}

/// Pushes this frame's Reduce Motion state before view and deferred virtual-row builds.
pub fn set_reduced_motion(on: bool) {
    REDUCED_MOTION.set(on);
}

/// Whether Reduce Motion is active on the current UI build frame.
pub fn reduced_motion() -> bool {
    REDUCED_MOTION.get()
}

/// `text`, showing the number `value`, keyed `key` (unique in the window and stable between
/// builds), in `font` with tabular digits. It widens to the right.
#[inline]
pub fn odometer(key: impl Into<String>, text: impl Into<String>, value: f64, font: TextStyle, color: Color) -> El {
    build_live(key.into(), text.into(), value, font, color, false)
}

/// [`odometer`] with an explicit `reduced` motion flag.
#[inline]
pub fn odometer_reduced(
    key: impl Into<String>,
    text: impl Into<String>,
    value: f64,
    font: TextStyle,
    color: Color,
    reduced: bool,
) -> El {
    build(key.into(), text.into(), value, font, color, reduced, false)
}

/// [`odometer`] for a number set against its right edge, so it widens to the left: new digits
/// roll in where they rest instead of sliding in with it.
#[inline]
pub fn odometer_end(key: impl Into<String>, text: impl Into<String>, value: f64, font: TextStyle, color: Color) -> El {
    build_live(key.into(), text.into(), value, font, color, true)
}

#[inline(never)]
fn build_live(key: String, text: String, value: f64, font: TextStyle, color: Color, trailing: bool) -> El {
    build(key, text, value, font, color, reduced_motion(), trailing)
}

#[inline(never)]
fn build(key: String, text: String, value: f64, font: TextStyle, color: Color, reduced: bool, trailing: bool) -> El {
    let label = RollingText::new(key, text);
    let label = if trailing { label.trailing() } else { label };
    label
        .value(value)
        .font(font.features("\"tnum\""))
        .color(color)
        .spring(SPRING)
        .reduced_motion(reduced)
        .build(rune_theme_opencode::kit(true))
}
