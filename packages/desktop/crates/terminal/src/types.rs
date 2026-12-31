//! Shared snapshot, cell, cursor, scrollback, selection, and input types for `crates/terminal`.

#![forbid(unsafe_code)]

use std::ffi::c_int;
use std::sync::Arc;

use crate::ffi::*;
use crate::theme::Rgb;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CursorShape {
    Bar,
    Block,
    Underline,
    HollowBlock,
}

impl CursorShape {
    #[cfg_attr(all(target_arch = "wasm32", not(terminal_wasm_guest)), allow(dead_code))]
    pub(crate) fn from_render_style(v: c_int) -> Self {
        match v {
            GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_BLOCK => Self::Block,
            GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_UNDERLINE => Self::Underline,
            GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_BLOCK_HOLLOW => Self::HollowBlock,
            _ => Self::Bar,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorSnapshot {
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
    pub in_viewport: bool,
    pub wide_tail: bool,
    pub visible: bool,
    pub blinking: bool,
    pub password_input: bool,
}

impl Default for CursorSnapshot {
    fn default() -> Self {
        Self {
            in_viewport: true,
            col: 0,
            row: 0,
            wide_tail: false,
            visible: true,
            blinking: true,
            password_input: false,
            shape: CursorShape::Bar,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollbarSnapshot {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
    pub at_bottom: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UnderlineKind {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl UnderlineKind {
    #[cfg_attr(all(target_arch = "wasm32", not(terminal_wasm_guest)), allow(dead_code))]
    pub(crate) fn from_ffi(v: c_int) -> Self {
        match v {
            GHOSTTY_SGR_UNDERLINE_SINGLE => Self::Single,
            GHOSTTY_SGR_UNDERLINE_DOUBLE => Self::Double,
            GHOSTTY_SGR_UNDERLINE_CURLY => Self::Curly,
            GHOSTTY_SGR_UNDERLINE_DOTTED => Self::Dotted,
            GHOSTTY_SGR_UNDERLINE_DASHED => Self::Dashed,
            _ => Self::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CellFlags(pub u16);

impl CellFlags {
    pub const BOLD: Self = Self(1 << 0);
    pub const ITALIC: Self = Self(1 << 1);
    pub const FAINT: Self = Self(1 << 2);
    pub const BLINK: Self = Self(1 << 3);
    pub const INVERSE: Self = Self(1 << 4);
    pub const INVISIBLE: Self = Self(1 << 5);
    pub const STRIKETHROUGH: Self = Self(1 << 6);
    pub const OVERLINE: Self = Self(1 << 7);
    pub const WIDE: Self = Self(1 << 8);
    pub const WIDE_SPACER_TAIL: Self = Self(1 << 9);
    pub const HYPERLINK: Self = Self(1 << 10);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

/// Packed 16-byte terminal cell (`40 B -> 16 B`, `-60%`, `Copy` with zero drop glue).
///
/// Cell backgrounds and selection fills are run-length encoded once per row in
/// [`TerminalRow::bg_spans`] rather than duplicated in every cell; multi-codepoint grapheme
/// clusters reference their UTF-8 slice inside [`TerminalRow::text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderedCell {
    pub grapheme: crate::grapheme::Grapheme,
    pub underline_color: Option<Rgb>,
    pub flags: CellFlags,
    pub fg: Rgb,
    pub width: u8,
    pub underline: UnderlineKind,
    pub selected: bool,
}

const _: () = assert!(std::mem::size_of::<RenderedCell>() == 16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BgSpan {
    pub start_col: u16,
    pub end_col: u16,
    pub color: Option<Rgb>,
    pub selected: bool,
}

/// Upper bounds for viewport OSC 8 hyperlinks captured into [`TerminalSnapshot::hyperlinks`].
pub(crate) const MAX_HYPERLINK_URI_BYTES: usize = 16_384;
pub(crate) const MAX_HYPERLINK_URIS: usize = 4_096;
pub(crate) const MAX_HYPERLINK_SPANS: usize = 65_536;
pub(crate) const MAX_HYPERLINK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalRow {
    pub id: u128,
    pub content_hash: u64,
    pub wrapped: bool,
    /// True iff `text.is_ascii()` and every cell in `cells` maps 1:1 to a single ASCII byte in
    /// `text` (`text.len() == cells.len()`, width 1, no wide/spacer/multi-codepoint clusters).
    pub ascii_1to1: bool,
    /// True iff at least one cell in `cells` carries [`CellFlags::HYPERLINK`].
    pub has_hyperlinks: bool,
    pub cells: Box<[RenderedCell]>,
    pub bg_spans: Box<[BgSpan]>,
    pub text: Box<str>,
}

impl TerminalRow {
    pub fn trimmed_text(&self) -> &str {
        self.text.trim_end_matches(' ')
    }

    /// Resolves a multi-codepoint [`crate::Grapheme`] slice stored in [`Self::text`].
    pub fn cluster_str(&self, grapheme: crate::grapheme::Grapheme) -> &str {
        grapheme
            .slice_range()
            .and_then(|(start, end)| self.text.get(start..end))
            .unwrap_or_default()
    }

    /// Appends `cell`'s UTF-8 text (or `' '` when empty) directly to `out`.
    pub fn push_cell_text(&self, cell: &RenderedCell, out: &mut String) {
        if cell.grapheme.is_empty() {
            out.push(' ');
        } else {
            cell.grapheme.push_to(&self.text, out);
        }
    }

    /// Allocates an owned `String` for `cell`'s grapheme (used for wide/emoji pinned glyphs).
    pub fn cell_string(&self, cell: &RenderedCell) -> String {
        let mut out = String::new();
        cell.grapheme.push_to(&self.text, &mut out);
        out
    }

    /// Approximate heap + struct bytes retained by this extracted row.
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.cells.len().saturating_mul(std::mem::size_of::<RenderedCell>()))
            .saturating_add(self.bg_spans.len().saturating_mul(std::mem::size_of::<BgSpan>()))
            .saturating_add(self.text.len())
    }
}

#[derive(Clone, Debug)]
pub struct TerminalSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub screen_rows: Vec<Arc<TerminalRow>>,
    pub cursor: CursorSnapshot,
    pub scrollbar: ScrollbarSnapshot,
    pub fg: Rgb,
    pub bg: Rgb,
    pub cursor_color: Rgb,
    pub selection_alpha: f32,
    pub alt_screen: bool,
    pub mouse_tracking: bool,
    pub mouse_motion: bool,
    pub mouse_sgr_pixels: bool,
    pub bracketed_paste: bool,
    pub focus_reporting: bool,
    pub kitty_keyboard_flags: u8,
    pub title: String,
    pub pwd: String,
    pub bell_count: u64,
    /// The find bar's matches, while it finds.
    pub find: Option<FindView>,
    /// Finished commands on the rows in view (OSC 133): each its prompt's row and how it ended.
    pub marks: Vec<(u16, crate::CommandMark)>,
    /// OSC 8 hyperlinks on the rows in view, `None` when the viewport has none.
    pub hyperlinks: Option<Arc<HyperlinkView>>,
    /// Bytes written to the terminal so far: a view tells a write from a scroll or a selection
    /// by it.
    pub written: u64,
}

/// A command that finished: its exit code (when the shell said it) and its run time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandMark {
    pub exit: Option<i32>,
    pub ms: u32,
}

/// What finding shows: the matches in all, which one is selected (0 is the newest), and the
/// cells of those in view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindView {
    pub total: usize,
    pub selected: Option<usize>,
    pub hits: Vec<FindHit>,
}

/// One row's run of a match in view: columns `start..=end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FindHit {
    pub row: u16,
    pub start: u16,
    pub end: u16,
    pub selected: bool,
}

/// One row's run of an OSC 8 hyperlink in view: columns `start..=end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HyperlinkSpan {
    pub row: u16,
    pub start: u16,
    pub end: u16,
    pub uri: u32,
}

/// Deduplicated OSC 8 hyperlinks on the viewport rows of a [`TerminalSnapshot`].
///
/// `spans` is strictly sorted and non-overlapping by `(row, start)` with `start <= end` so
/// lookup via [`Self::at`] is `O(log n)`. `truncated` is `true` when extraction skipped entries
/// after hitting a size bound.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HyperlinkView {
    pub uris: Box<[Arc<str>]>,
    pub spans: Box<[HyperlinkSpan]>,
    pub truncated: bool,
}

impl HyperlinkView {
    /// The OSC 8 target URI at viewport cell (`col`, `row`), if cached.
    pub fn at(&self, col: u16, row: u16) -> Option<&str> {
        let idx = self.spans.partition_point(|s| (s.row, s.start) <= (row, col));
        let span = self.spans.get(idx.checked_sub(1)?)?;
        (span.row == row && col <= span.end)
            .then(|| self.uris.get(span.uri as usize).map(|u| &**u))
            .flatten()
    }

    /// Approximate heap bytes retained by this viewport hyperlink table.
    pub fn estimated_bytes(&self) -> usize {
        let uri_bytes = self
            .uris
            .iter()
            .map(|u| std::mem::size_of::<Arc<str>>().saturating_add(u.len()))
            .fold(0usize, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(uri_bytes)
            .saturating_add(self.spans.len().saturating_mul(std::mem::size_of::<HyperlinkSpan>()))
    }
}

impl TerminalSnapshot {
    /// An empty screen of `cols` by `rows` in `theme`, before any output.
    pub fn blank(cols: u16, rows: u16, theme: &crate::theme::TerminalTheme) -> TerminalSnapshot {
        TerminalSnapshot {
            cols,
            rows,
            screen_rows: Vec::new(),
            cursor: CursorSnapshot::default(),
            scrollbar: ScrollbarSnapshot { total: u64::from(rows), offset: 0, len: u64::from(rows), at_bottom: true },
            fg: theme.fg,
            bg: theme.bg,
            cursor_color: theme.cursor,
            selection_alpha: theme.selection_alpha,
            alt_screen: false,
            mouse_tracking: false,
            mouse_motion: false,
            mouse_sgr_pixels: false,
            bracketed_paste: false,
            focus_reporting: false,
            kitty_keyboard_flags: 0,
            title: String::new(),
            pwd: String::new(),
            bell_count: 0,
            find: None,
            marks: Vec::new(),
            hyperlinks: None,
            written: 0,
        }
    }

    pub fn line_text(&self, row: usize) -> &str {
        self.screen_rows.get(row).map_or("", |r| r.trimmed_text())
    }

    /// The OSC 8 hyperlink URI at viewport cell (`col`, `row`) in this snapshot, if cached.
    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<&str> {
        self.hyperlinks.as_deref()?.at(col, row)
    }

    /// Approximate heap bytes retained by this published snapshot and its extracted screen rows.
    pub fn estimated_bytes(&self) -> usize {
        let rows_bytes = self
            .screen_rows
            .iter()
            .map(|r| r.estimated_bytes())
            .fold(0usize, usize::saturating_add);
        let find_bytes = self.find.as_ref().map_or(0, |f| {
            f.hits.capacity().saturating_mul(std::mem::size_of::<FindHit>())
        });
        let link_bytes = self.hyperlinks.as_deref().map_or(0, HyperlinkView::estimated_bytes);
        std::mem::size_of::<Self>()
            .saturating_add(self.screen_rows.capacity().saturating_mul(std::mem::size_of::<Arc<TerminalRow>>()))
            .saturating_add(rows_bytes)
            .saturating_add(self.title.capacity())
            .saturating_add(self.pwd.capacity())
            .saturating_add(self.marks.capacity().saturating_mul(std::mem::size_of::<(u16, crate::CommandMark)>()))
            .saturating_add(find_bytes)
            .saturating_add(link_bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollOp {
    Delta(isize),
    Top,
    Bottom,
    Row(usize),
    /// To the `n`th shell prompt above (negative) or below, from the shell's OSC 133 marks.
    Prompt(isize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridPoint {
    Viewport { col: u16, row: u16 },
    Screen { col: u16, row: u32 },
    Active { col: u16, row: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionOp {
    Range {
        start: GridPoint,
        end: GridPoint,
        rectangular: bool,
    },
    Word(GridPoint),
    Line(GridPoint),
    All,
    Clear,
    /// Moves the selection's end to the point (Shift+click): from whichever end stays put, so a
    /// point before the selection grows it backwards.
    Extend(GridPoint),
    /// Moves the selection's end by cells and rows (Shift+arrows), across line ends.
    Nudge { dx: i16, dy: i16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Release,
    Press,
    Repeat,
}

#[derive(Clone, Debug)]
pub struct KeyInput {
    pub text: Option<String>,
    pub unshifted_codepoint: Option<u32>,
    pub key: GhosttyKey,
    pub action: KeyAction,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub cmd: bool,
}

impl KeyInput {
    pub fn press(key: GhosttyKey) -> Self {
        Self {
            key,
            action: KeyAction::Press,
            shift: false,
            ctrl: false,
            alt: false,
            cmd: false,
            text: None,
            unshifted_codepoint: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    Release,
    Move,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseBtn {
    None,
    Left,
    Right,
    Middle,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

#[derive(Clone, Copy, Debug)]
pub struct MouseInput {
    pub x_px: f32,
    pub y_px: f32,
    pub kind: MouseKind,
    pub button: MouseBtn,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub cmd: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VtEvent {
    Bell,
    TitleChanged(String),
    PwdChanged(String),
    RenderHold(bool),
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<CursorSnapshot>() <= 12);
    assert!(std::mem::size_of::<ScrollbarSnapshot>() <= 32);
    assert!(std::mem::size_of::<BgSpan>() <= 10);
    assert!(std::mem::size_of::<TerminalRow>() <= 80);
    assert!(std::mem::size_of::<FindHit>() <= 8);
    assert!(std::mem::size_of::<HyperlinkSpan>() <= 12);
    assert!(std::mem::size_of::<KeyInput>() <= 48);
    assert!(std::mem::size_of::<MouseInput>() <= 16);
    assert!(std::mem::size_of::<VtEvent>() <= 32);
};
