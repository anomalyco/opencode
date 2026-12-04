//! High-readability timeline mode: per-frame typography and layout state.
//!
//! Keeps the user's active theme and color scheme untouched; only typography (size, leading,
//! weight, tabular/disambiguated numerals, inline-code sizing, table cell leading) and prose
//! measure (`560 pt`) adapt when enabled.

use std::cell::Cell;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Whether the active text renderer dilates light stems (e.g. `FontSmoothing::On` / `Windfoil`).
    static DILATED: Cell<bool> = const { Cell::new(false) };
}

/// Pushes this frame's readability state before `pal()` and view building.
pub fn set_frame(active: bool, dilated: bool) {
    ACTIVE.set(active);
    DILATED.set(dilated);
}

/// Whether the High-readability timeline mode is active on this frame.
pub fn active() -> bool {
    ACTIVE.get()
}

/// Whether the renderer applies stem dilation (`FontSmoothing::On` / `Windfoil`).
pub fn dilated() -> bool {
    DILATED.get()
}

/// Compact stamp for memoization tuples (`timeline/mod.rs`, `session.rs`, `composer.rs`).
pub fn stamp() -> u8 {
    u8::from(ACTIVE.get()) | (u8::from(DILATED.get()) << 1)
}