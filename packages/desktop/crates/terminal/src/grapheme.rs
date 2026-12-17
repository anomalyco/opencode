//! Compact 4-byte [`Grapheme`] handle for terminal cells: inline `char` for single-scalar cells,
//! or a slice reference into the owning [`crate::TerminalRow::text`] for multi-codepoint clusters.

#![forbid(unsafe_code)]

/// High bit distinguishes a slice reference into `TerminalRow::text` from an inline scalar `char`.
const SLICE_BIT: u32 = 1 << 31;
/// Low 20 bits hold the byte offset in `TerminalRow::text` (up to 1 MiB per row).
const START_BITS: u32 = 20;
const START_MASK: u32 = (1 << START_BITS) - 1;
/// Next 11 bits hold the UTF-8 byte length of the cluster (up to 2,047 bytes per cell).
const LEN_BITS: u32 = 11;
const LEN_MASK: u32 = (1 << LEN_BITS) - 1;

/// Compact 4-byte, `Copy` reference to a rendered cell's grapheme cluster.
///
/// - `0`: empty cell (`""`).
/// - `1..=0x0010_FFFF`: single non-NUL Unicode scalar value (`char`), covering >99.9% of cells
///   with zero heap allocation and O(1) extraction.
/// - `bit 31 == 1`: byte slice `(start, len)` inside the owning [`crate::TerminalRow::text`] for
///   combining-mark sequences, ZWJ emoji, variation selectors, or NUL.
///
/// Note on `PartialEq` / `Eq` / `Hash`: inline scalars compare by codepoint, while slice handles
/// compare their `(start, len)` byte offset within the owning row's `text` rather than resolved
/// UTF-8 contents across distinct rows.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Grapheme(u32);

const _: () = assert!(std::mem::size_of::<Grapheme>() == 4);

impl Grapheme {
    pub const EMPTY: Self = Self(0);

    #[cfg_attr(not(terminal_wasm_guest), allow(dead_code))]
    pub(crate) const fn to_raw(self) -> u32 {
        self.0
    }

    #[cfg_attr(any(not(target_arch = "wasm32"), terminal_wasm_guest), allow(dead_code))]
    pub(crate) const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The single Unicode scalar value when stored inline, or `None` for empty cells and
    /// multi-codepoint grapheme clusters.
    pub const fn single_char(self) -> Option<char> {
        if self.0 == 0 || (self.0 & SLICE_BIT) != 0 {
            return None;
        }
        char::from_u32(self.0)
    }

    /// Byte range `start..end` inside the owning [`crate::TerminalRow::text`] for multi-codepoint
    /// clusters, or `None` for empty / inline single-char cells.
    pub const fn slice_range(self) -> Option<(usize, usize)> {
        if (self.0 & SLICE_BIT) == 0 {
            return None;
        }
        let start = (self.0 & START_MASK) as usize;
        let len = ((self.0 >> START_BITS) & LEN_MASK) as usize;
        Some((start, start + len))
    }

    /// Encodes `s` (already appended to `row_text` at `start..start + len`) into a 4-byte handle.
    pub fn from_row_slice(s: &str, start: usize, len: usize) -> Self {
        if s.is_empty() {
            return Self::EMPTY;
        }
        let mut chars = s.chars();
        if let Some(ch) = chars.next()
            && chars.next().is_none()
            && ch != '\0'
        {
            return Self(ch as u32);
        }
        if start <= START_MASK as usize && len <= LEN_MASK as usize && len > 0 {
            return Self(SLICE_BIT | ((len as u32) << START_BITS) | (start as u32));
        }
        // Pathological >1 MiB row or >2 KiB single cell: degrade gracefully to the base scalar.
        s.chars()
            .next()
            .filter(|&ch| ch != '\0')
            .map_or(Self::EMPTY, |ch| Self(ch as u32))
    }

    /// Resolves this cell's UTF-8 slice using `row_text` (or `scratch` for an inline `char`).
    pub fn as_str_in<'a>(self, row_text: &'a str, scratch: &'a mut [u8; 4]) -> &'a str {
        if let Some(ch) = self.single_char() {
            return ch.encode_utf8(scratch);
        }
        if let Some((start, end)) = self.slice_range() {
            return row_text.get(start..end).unwrap_or_default();
        }
        ""
    }

    /// Appends this cell's UTF-8 text to `out` without allocating an intermediate buffer.
    pub fn push_to(self, row_text: &str, out: &mut String) {
        if let Some(ch) = self.single_char() {
            out.push(ch);
        } else if let Some((start, end)) = self.slice_range()
            && let Some(s) = row_text.get(start..end)
        {
            out.push_str(s);
        }
    }
}

impl std::fmt::Debug for Grapheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_empty() {
            f.write_str("\"\"")
        } else if let Some(ch) = self.single_char() {
            ch.fmt(f)
        } else if let Some((start, end)) = self.slice_range() {
            write!(f, "Cluster({start}..{end})")
        } else {
            f.write_str("\"\"")
        }
    }
}
