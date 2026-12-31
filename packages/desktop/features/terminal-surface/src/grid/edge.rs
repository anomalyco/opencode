//! Whether a held drag selecting the terminal's text scrolls it, and which way. Plain `std`
//! only, so a table program outside the repo can include this file by path.

/// Lines each step scrolls (`selection-manager.ts:99`, `AUTO_SCROLL_SPEED`).
pub const LINES: isize = 3;
/// Seconds between steps (`selection-manager.ts:100`, `AUTO_SCROLL_INTERVAL`).
pub const STEP_SECS: f64 = 0.05;

/// -1 to scroll up into the scrollback, 1 down to newer lines, 0 not at all, for a pointer `y`
/// points below the text's top (negative above it) over text `height` tall: only once past an
/// edge, the top first. Unlike ghostty-web's `updateAutoScroll` (`selection-manager.ts:767-779`),
/// there is no inset band inside the text: rows are shorter than its 30-point band, so a drag
/// held on the top or bottom rows would scroll and snap the selection's end to the edge row.
pub fn edge_dir(y: f32, height: f32) -> i8 {
    if y < 0.0 {
        return -1;
    }
    if y > height {
        return 1;
    }
    0
}
