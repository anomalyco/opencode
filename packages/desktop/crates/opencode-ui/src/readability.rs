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
    /// concentric inner `bg_base` body card (one crisp 0.5 pt inner ring), `Optimal` column sizing,
    /// narrow-table hugging, right-aligned numeric columns, NBSP units, and `24 pt` edge fade.
    #[default]
    ConsoleV2 = 0,
    /// Official Electron Console data-table preset (`table_card`: 2 pt tray + both strokes).
    LegacyTray = 1,
    /// Single flat `bg_base` card with 3 % header tint (PR #2567).
    Flat = 2,
    /// Concentric `6 -> 3 pt` tonal tray and body card with zero outer or inner strokes.
    TonalTray = 3,
    /// Floating horizontal rules with no outer card box and no header tint.
    Hairline = 4,
}

impl TableLook {
    /// Parses a `--table-look` flag value (`v2` / `legacy` / `flat` / `tonal` / `hairline`).
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("legacy")
            || trimmed.eq_ignore_ascii_case("old")
            || trimmed.eq_ignore_ascii_case("tray")
        {
            Self::LegacyTray
        } else if trimmed.eq_ignore_ascii_case("flat") || trimmed == "2567" {
            Self::Flat
        } else if trimmed.eq_ignore_ascii_case("tonal") {
            Self::TonalTray
        } else if trimmed.eq_ignore_ascii_case("hairline") {
            Self::Hairline
        } else {
            Self::ConsoleV2
        }
    }

    /// Whether [`session_view::table_fmt`] enhances GFM tables (NBSP units/short headers and
    /// numeric right-alignment) for this surface.
    pub fn enhances_markdown(self) -> bool {
        matches!(self, Self::ConsoleV2 | Self::TonalTray | Self::Hairline)
    }
}

/// Horizontal width mode for top-level Markdown tables in replies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TableWidth {
    Column = 0,
    BleedRight = 1,
    #[default]
    BleedSymmetric = 2,
    /// Start-anchored three-regime breakout: stay flush with the prose start edge inside the
    /// column, expand into the trailing gutter first, and center only when the table must cross
    /// the start spine.
    Auto = 3,
}

/// Horizontal scroll edge-fade width for wide Markdown tables.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TableFade {
    Pt16 = 0,
    #[default]
    Pt24 = 1,
    Pt36 = 2,
    Pt56 = 3,
}

impl TableFade {
    pub fn points(self) -> f32 {
        match self {
            Self::Pt16 => 16.0,
            Self::Pt24 => 24.0,
            Self::Pt36 => 36.0,
            Self::Pt56 => 56.0,
        }
    }
}

/// How the columns of a Markdown table that outgrows its width share what room is left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TableColumns {
    /// Share the shortfall in proportion to each column's natural width, as
    /// `table-layout: auto` does: long prose keeps most of its line and a medium header wraps a
    /// little instead of leaving a tall empty column.
    Proportional = 0,
    /// Water-fill from the widest column down until the table fits, keeping short headers flat.
    WidestFirst = 1,
    /// Content-aware discrete breakpoint solver: keeps atomic numbers/IDs flat, wraps and
    /// bottom-aligns long headers when squeezed, adds optical seam padding, compacts dense wide
    /// tables before scrolling, and pins the first column when scrolling.
    #[default]
    Optimal = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LookSource {
    Knobs(TableLook),
    Pinned(TableLook),
}

impl LookSource {
    fn look(self) -> TableLook {
        match self {
            Self::Knobs(look) | Self::Pinned(look) => look,
        }
    }
}

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Whether the active text renderer dilates light stems (e.g. `FontSmoothing::On` / `Windfoil`).
    static DILATED: Cell<bool> = const { Cell::new(false) };
    static DEFAULT_LOOK: Cell<LookSource> = const { Cell::new(LookSource::Knobs(TableLook::ConsoleV2)) };
    static LOOK: Cell<LookSource> = const { Cell::new(LookSource::Knobs(TableLook::ConsoleV2)) };
    static TABLE_WIDTH: Cell<TableWidth> = const { Cell::new(TableWidth::BleedSymmetric) };
    static TABLE_HUG: Cell<bool> = const { Cell::new(true) };
    static TABLE_FADE: Cell<TableFade> = const { Cell::new(TableFade::Pt24) };
    static TABLE_COLUMNS: Cell<TableColumns> = const { Cell::new(TableColumns::Optimal) };
    static USER_MARKDOWN: Cell<bool> = const { Cell::new(true) };
}

/// Pushes this frame's readability state before `pal()` and view building.
pub fn set_frame(active: bool, dilated: bool) {
    ACTIVE.set(active);
    DILATED.set(dilated);
}

/// Pushes this frame's live ⌥⇧⌘K `Tables` knob values before view and row building.
pub fn sync_table_knobs(
    look: TableLook,
    width: TableWidth,
    hug: bool,
    fade: TableFade,
    columns: TableColumns,
) {
    if matches!(LOOK.get(), LookSource::Knobs(_)) {
        LOOK.set(LookSource::Knobs(look));
    }
    TABLE_WIDTH.set(width);
    TABLE_HUG.set(hug);
    TABLE_FADE.set(fade);
    TABLE_COLUMNS.set(columns);
}

/// Sets the launch baseline Markdown table look (from `--table-look`) and pins it active.
pub fn set_default_table_look(look: TableLook) {
    DEFAULT_LOOK.set(LookSource::Pinned(look));
    LOOK.set(LookSource::Pinned(look));
}

/// Temporarily overrides the active Markdown table look (for `Prototypes/Tables`).
pub fn set_table_look(look: TableLook) {
    LOOK.set(LookSource::Pinned(look));
}

/// Restores the launch baseline Markdown table look when switching scenes or stories.
pub fn reset_table_look() {
    LOOK.set(DEFAULT_LOOK.get());
}

/// The active Markdown table look.
pub fn table_look() -> TableLook {
    LOOK.get().look()
}

/// The active horizontal width mode for top-level Markdown tables.
pub fn table_width() -> TableWidth {
    TABLE_WIDTH.get()
}

/// Whether narrow Markdown tables hug their columns instead of stretching full width.
pub fn table_hug() -> bool {
    TABLE_HUG.get()
}

/// The active horizontal scroll edge-fade width for wide Markdown tables.
pub fn table_fade() -> TableFade {
    TABLE_FADE.get()
}

/// How the columns of a squeezed Markdown table share its width.
pub fn table_columns() -> TableColumns {
    TABLE_COLUMNS.get()
}

/// Whether the High-readability timeline mode is active on this frame.
pub fn active() -> bool {
    ACTIVE.get()
}

/// Whether the renderer applies stem dilation (`FontSmoothing::On` / `Windfoil`).
pub fn dilated() -> bool {
    DILATED.get()
}

/// Pushes this frame's `User message Markdown` ⌘⇧K knob state before view and row building.
pub fn set_user_markdown(on: bool) {
    USER_MARKDOWN.set(on);
}

/// Whether user message bubbles render Markdown syntax on this frame.
pub fn user_markdown() -> bool {
    USER_MARKDOWN.get()
}

/// Compact stamp for memoization tuples (`timeline/mod.rs`, `session.rs`, `composer.rs`).
pub fn stamp() -> u16 {
    u16::from(ACTIVE.get())
        | (u16::from(DILATED.get()) << 1)
        | ((table_look() as u16) << 2)
        | ((TABLE_WIDTH.get() as u16) << 5)
        | (u16::from(TABLE_HUG.get()) << 7)
        | ((TABLE_FADE.get() as u16) << 8)
        | (u16::from(USER_MARKDOWN.get()) << 10)
        | ((TABLE_COLUMNS.get() as u16) << 11)
}
