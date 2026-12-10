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
pub fn odometer(key: impl Into<String>, text: impl Into<String>, value: f64, font: TextStyle, color: Color) -> El {
    odometer_reduced(key, text, value, font, color, reduced_motion())
}

/// [`odometer`] with an explicit `reduced` motion flag.
pub fn odometer_reduced(
    key: impl Into<String>,
    text: impl Into<String>,
    value: f64,
    font: TextStyle,
    color: Color,
    reduced: bool,
) -> El {
    build(RollingText::new(key, text), value, font, color, reduced)
}

/// [`odometer`] for a number set against its right edge, so it widens to the left: new digits
/// roll in where they rest instead of sliding in with it.
pub fn odometer_end(key: impl Into<String>, text: impl Into<String>, value: f64, font: TextStyle, color: Color) -> El {
    build(RollingText::new(key, text).trailing(), value, font, color, reduced_motion())
}

/// Alias of [`odometer`]: the ported `RollingText` cascades new digits outward automatically
/// while changed digits land together.
pub fn odometer_staggered(key: impl Into<String>, text: impl Into<String>, value: f64, font: TextStyle, color: Color) -> El {
    odometer(key, text, value, font, color)
}

fn build(label: RollingText, value: f64, font: TextStyle, color: Color, reduced: bool) -> El {
    label
        .value(value)
        .font(font.features("\"tnum\""))
        .color(color)
        .spring(SPRING)
        .reduced_motion(reduced)
        .build(rune_theme_opencode::kit(true))
}
