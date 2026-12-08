//! High-readability timeline mode and Markdown table look: per-frame typography and layout state.
//!
//! Keeps the user's active theme and color scheme untouched; only typography (size, leading,
//! weight, tabular/disambiguated numerals, inline-code sizing, table cell leading) and prose
//! measure (`560 pt`) adapt when enabled.

use std::cell::Cell;

/// Visual treatment for Markdown tables in replies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TableLook {
    /// No-outer-stroke Console tray: 3 pt `layer_01` bezel with fill-defined outer edge,
    /// concentric inner `bg_base` body card (one crisp 0.5 pt inner ring), `WidestFirst` shrink,
    /// narrow-table hugging, right-aligned numeric columns, NBSP units/short headers, and 56 pt fade.
    #[default]
    ConsoleV2 = 0,
    /// Official Electron Console data-table preset (`table_card`: 2 pt tray + both strokes).
    LegacyTray = 1,
    /// Single flat `bg_base` card with 3 % header tint (PR #2567).
    Flat = 2,
}

impl TableLook {
    /// Parses a `--table-look` flag value (`v2` / `legacy` / `flat`).
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "legacy" | "old" | "tray" => Self::LegacyTray,
            "flat" | "2567" => Self::Flat,
            _ => Self::ConsoleV2,
        }
    }
}

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Whether the active text renderer dilates light stems (e.g. `FontSmoothing::On` / `Windfoil`).
    static DILATED: Cell<bool> = const { Cell::new(false) };
    static DEFAULT_TABLE_LOOK: Cell<TableLook> = const { Cell::new(TableLook::ConsoleV2) };
    static TABLE_LOOK: Cell<TableLook> = const { Cell::new(TableLook::ConsoleV2) };
}

/// Pushes this frame's readability state before `pal()` and view building.
pub fn set_frame(active: bool, dilated: bool) {
    ACTIVE.set(active);
    DILATED.set(dilated);
}

/// Sets the launch baseline Markdown table look (from `--table-look`) and makes it active.
pub fn set_default_table_look(look: TableLook) {
    DEFAULT_TABLE_LOOK.set(look);
    TABLE_LOOK.set(look);
}

/// Temporarily overrides the active Markdown table look (for `Prototypes/Tables`).
pub fn set_table_look(look: TableLook) {
    TABLE_LOOK.set(look);
}

/// Restores the launch baseline Markdown table look when switching scenes or stories.
pub fn reset_table_look() {
    TABLE_LOOK.set(DEFAULT_TABLE_LOOK.get());
}

/// The active Markdown table look.
pub fn table_look() -> TableLook {
    TABLE_LOOK.get()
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
    u8::from(ACTIVE.get()) | (u8::from(DILATED.get()) << 1) | ((TABLE_LOOK.get() as u8) << 2)
}