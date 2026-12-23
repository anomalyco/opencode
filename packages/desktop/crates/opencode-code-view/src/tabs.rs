//! Monospace visual column counting and tab-stop expansion for code and diff views.

use std::cmp::Ordering;

use rune::{ColorSpan, Span};

use crate::TAB;

/// Returns the monospace display column count of `line`, expanding `\t` to the next [`TAB`] stop
/// without advancing for zero-width Unicode combining marks (`Mn` / `Me`).
pub fn visual_columns(line: &str) -> u32 {
    if line.is_ascii() && !line.contains('\t') {
        return line.len() as u32;
    }
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::visual_columns(line);
    }
    #[cfg(not(target_arch = "wasm32"))]
    visual_columns_impl(line)
}

pub(crate) fn visual_columns_impl(line: &str) -> u32 {
    if line.is_ascii() && !line.contains('\t') {
        return line.len() as u32;
    }
    let mut col = 0u32;
    for ch in line.chars() {
        if ch == '\t' {
            col += TAB - (col % TAB);
        } else if !is_zero_width_combining(ch) {
            col += 1;
        }
    }
    col
}

/// Returns `(visual_columns, wide_columns)` in one pass, matching [`visual_columns`] and
/// [`expand_tabs`] tab expansion while counting every non-ASCII scalar value as 2 monospace cells
/// (a conservative upper bound without importing `unicode-width`).
pub(crate) fn visual_and_wide_columns(line: &str) -> (u32, u32) {
    if line.is_ascii() && !line.contains('\t') {
        let n = line.len() as u32;
        return (n, n);
    }
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::visual_and_wide_columns(line);
    }
    #[cfg(not(target_arch = "wasm32"))]
    visual_and_wide_columns_impl(line)
}

pub(crate) fn visual_and_wide_columns_impl(line: &str) -> (u32, u32) {
    let mut col = 0u32;
    if line.is_ascii() {
        if !line.contains('\t') {
            let n = line.len() as u32;
            return (n, n);
        }
        for b in line.bytes() {
            if b == b'\t' {
                col = col.saturating_add(TAB - (col % TAB));
            } else {
                col = col.saturating_add(1);
            }
        }
        return (col, col);
    }
    let mut wide = 0u32;
    for ch in line.chars() {
        if ch == '\t' {
            let n = TAB - (col % TAB);
            col = col.saturating_add(n);
            wide = wide.saturating_add(n);
        } else if ch.is_ascii() {
            col = col.saturating_add(1);
            wide = wide.saturating_add(1);
        } else {
            if !is_zero_width_combining(ch) {
                col = col.saturating_add(1);
            }
            wide = wide.saturating_add(2);
        }
    }
    (col, wide)
}

fn expand_line_tabs(line: &str) -> (String, TabStops) {
    let mut out = String::with_capacity(line.len() + 8);
    let mut stops = TabStops::new();
    let mut extra = 0usize;
    let mut col = 0usize;
    let tab = TAB as usize;
    for (byte_i, ch) in line.char_indices() {
        if ch == '\t' {
            let n = tab - (col % tab);
            for _ in 0..n {
                out.push(' ');
            }
            col += n;
            // A tab is one source byte expanded to `n >= 1` output bytes.
            extra += n - 1;
            stops.push((byte_i, extra));
        } else {
            out.push(ch);
            if !is_zero_width_combining(ch) {
                col += 1;
            }
        }
    }
    (out, stops)
}

/// Expands `\t` to the next [`TAB`] stop and shifts `spans` byte offsets accordingly.
///
/// Zero-width Unicode combining marks (`Mn` / `Me`) do not increment the visual column counter, so
/// decomposed sequences such as `e\u{0301}\tX` align with precomposed `é\tX` while preserving the
/// byte-offset map for syntax and highlight spans.
///
/// Span endpoints map through one checkpoint per tab ([`TabStops`]) instead of a dense
/// `line.len() + 1` offset table: `O(T)` auxiliary storage, held on the stack for up to
/// [`INLINE_TAB_STOPS`] tabs, and `O(log(T + 1))` per endpoint. See [`map_offset`] for the
/// exact endpoint semantics, which match the former dense table byte for byte.
pub fn expand_tabs(line: &str, spans: Vec<Span>) -> (String, Vec<Span>) {
    if !line.contains('\t') {
        return (line.to_owned(), spans);
    }
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::expand_tabs(line, spans);
    }
    #[cfg(not(target_arch = "wasm32"))]
    expand_tabs_impl(line, spans)
}

pub(crate) fn expand_tabs_impl(line: &str, spans: Vec<Span>) -> (String, Vec<Span>) {
    if !line.contains('\t') {
        return (line.to_owned(), spans);
    }
    let (out, stops) = expand_line_tabs(line);
    let stops = stops.as_slice();
    let shifted = spans
        .into_iter()
        .filter_map(|mut sp| {
            let s = map_offset(line, stops, sp.start as usize)?;
            let e = map_offset(line, stops, sp.end as usize)?;
            (s < e).then(|| {
                sp.start = s as u32;
                sp.end = e as u32;
                sp
            })
        })
        .collect();
    (out, shifted)
}

/// Like [`expand_tabs`], operating on compact 24-byte [`ColorSpan`]s and borrowing `line` when it
/// contains no `\t` so short lines stay inline in `rune::TextStr` without heap allocation.
pub fn expand_tabs_color_cow<'a>(
    line: &'a str,
    spans: Vec<ColorSpan>,
) -> (std::borrow::Cow<'a, str>, Vec<ColorSpan>) {
    if !line.contains('\t') {
        return (std::borrow::Cow::Borrowed(line), spans);
    }
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::expand_tabs_color_cow(line, spans);
    }
    #[cfg(not(target_arch = "wasm32"))]
    expand_tabs_color_cow_impl(line, spans)
}

pub(crate) fn expand_tabs_color_cow_impl<'a>(
    line: &'a str,
    spans: Vec<ColorSpan>,
) -> (std::borrow::Cow<'a, str>, Vec<ColorSpan>) {
    if !line.contains('\t') {
        return (std::borrow::Cow::Borrowed(line), spans);
    }
    let (out, stops) = expand_line_tabs(line);
    let stops = stops.as_slice();
    let shifted = spans
        .into_iter()
        .filter_map(|mut sp| {
            let s = map_offset(line, stops, sp.start as usize)?;
            let e = map_offset(line, stops, sp.end as usize)?;
            (s < e).then(|| {
                sp.start = s as u32;
                sp.end = e as u32;
                sp
            })
        })
        .collect();
    (std::borrow::Cow::Owned(out), shifted)
}

/// Owned-string variant of [`expand_tabs_color_cow`] for compact 24-byte [`ColorSpan`]s.
pub fn expand_tabs_color(line: &str, spans: Vec<ColorSpan>) -> (String, Vec<ColorSpan>) {
    let (shown, spans) = expand_tabs_color_cow(line, spans);
    (shown.into_owned(), spans)
}

/// Tabs recorded on the stack before [`TabStops`] spills to the heap.
const INLINE_TAB_STOPS: usize = 16;

/// A tab's source byte offset and the cumulative extra output bytes (`spaces - 1`) added by that
/// tab and every earlier tab on the line. Offsets are strictly increasing.
type TabStop = (usize, usize);

/// Tab checkpoints of one line: `inline[..len]` for up to [`INLINE_TAB_STOPS`] tabs, then every
/// checkpoint (the first 16 included) moves to `spilled`. A plain struct rather than an enum keeps
/// the stack buffer out of a large enum variant; `spilled` stays empty and unallocated until the
/// 17th tab.
struct TabStops {
    inline: [TabStop; INLINE_TAB_STOPS],
    len: usize,
    spilled: Vec<TabStop>,
}

impl TabStops {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [(0, 0); INLINE_TAB_STOPS],
            len: 0,
            spilled: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, stop: TabStop) {
        if !self.spilled.is_empty() {
            self.spilled.push(stop);
        } else if let Some(slot) = self.inline.get_mut(self.len) {
            *slot = stop;
            self.len += 1;
        } else {
            self.spill(stop);
        }
    }

    #[cold]
    #[inline(never)]
    fn spill(&mut self, stop: TabStop) {
        self.spilled.reserve(INLINE_TAB_STOPS * 2);
        self.spilled.extend_from_slice(&self.inline[..self.len]);
        self.spilled.push(stop);
    }

    #[inline]
    fn as_slice(&self) -> &[TabStop] {
        if self.spilled.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.spilled
        }
    }
}

/// Maps a source byte offset in `line` to its offset in the tab-expanded output.
///
/// Matches the former dense table (`vec![0; line.len() + 1]` filled at every char start and at
/// `line.len()`) exactly, for any public span input:
/// - `idx > line.len()`: `None` (the table had no cell).
/// - `idx` inside a multi-byte char: `Some(0)` (the cell was never written). For `"é\tX"`, span
///   `1..2` therefore still maps to `0..2`.
/// - `idx` on a char boundary, `line.len()` included: `idx` plus the extra bytes of the tabs
///   strictly before `idx`.
#[inline]
fn map_offset(line: &str, stops: &[TabStop], idx: usize) -> Option<usize> {
    if idx > line.len() {
        return None;
    }
    if !line.is_char_boundary(idx) {
        return Some(0);
    }
    let before = stops.partition_point(|&(pos, _)| pos < idx);
    let extra = stops[..before].last().map_or(0, |&(_, extra)| extra);
    Some(idx + extra)
}

#[inline]
fn is_zero_width_combining(ch: char) -> bool {
    let cp = ch as u32;
    if cp < 0x0300 {
        return false;
    }
    if cp <= 0x036F {
        return true;
    }
    COMBINING_MARKS
        .binary_search_by(|&(start, end)| {
            if end < cp {
                Ordering::Less
            } else if start > cp {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

/// Sorted, non-overlapping inclusive ranges of Unicode 17.0 `General_Category` `Mn`
/// (`Nonspacing_Mark`) and `Me` (`Enclosing_Mark`) code points above `U+036F`.
static COMBINING_MARKS: &[(u32, u32)] = &[
    (0x0483, 0x0489), (0x0591, 0x05BD), (0x05BF, 0x05BF), (0x05C1, 0x05C2), (0x05C4, 0x05C5),
    (0x05C7, 0x05C7), (0x0610, 0x061A), (0x064B, 0x065F), (0x0670, 0x0670), (0x06D6, 0x06DC),
    (0x06DF, 0x06E4), (0x06E7, 0x06E8), (0x06EA, 0x06ED), (0x0711, 0x0711), (0x0730, 0x074A),
    (0x07A6, 0x07B0), (0x07EB, 0x07F3), (0x07FD, 0x07FD), (0x0816, 0x0819), (0x081B, 0x0823),
    (0x0825, 0x0827), (0x0829, 0x082D), (0x0859, 0x085B), (0x0897, 0x089F), (0x08CA, 0x08E1),
    (0x08E3, 0x0902), (0x093A, 0x093A), (0x093C, 0x093C), (0x0941, 0x0948), (0x094D, 0x094D),
    (0x0951, 0x0957), (0x0962, 0x0963), (0x0981, 0x0981), (0x09BC, 0x09BC), (0x09C1, 0x09C4),
    (0x09CD, 0x09CD), (0x09E2, 0x09E3), (0x09FE, 0x09FE), (0x0A01, 0x0A02), (0x0A3C, 0x0A3C),
    (0x0A41, 0x0A42), (0x0A47, 0x0A48), (0x0A4B, 0x0A4D), (0x0A51, 0x0A51), (0x0A70, 0x0A71),
    (0x0A75, 0x0A75), (0x0A81, 0x0A82), (0x0ABC, 0x0ABC), (0x0AC1, 0x0AC5), (0x0AC7, 0x0AC8),
    (0x0ACD, 0x0ACD), (0x0AE2, 0x0AE3), (0x0AFA, 0x0AFF), (0x0B01, 0x0B01), (0x0B3C, 0x0B3C),
    (0x0B3F, 0x0B3F), (0x0B41, 0x0B44), (0x0B4D, 0x0B4D), (0x0B55, 0x0B56), (0x0B62, 0x0B63),
    (0x0B82, 0x0B82), (0x0BC0, 0x0BC0), (0x0BCD, 0x0BCD), (0x0C00, 0x0C00), (0x0C04, 0x0C04),
    (0x0C3C, 0x0C3C), (0x0C3E, 0x0C40), (0x0C46, 0x0C48), (0x0C4A, 0x0C4D), (0x0C55, 0x0C56),
    (0x0C62, 0x0C63), (0x0C81, 0x0C81), (0x0CBC, 0x0CBC), (0x0CBF, 0x0CBF), (0x0CC6, 0x0CC6),
    (0x0CCC, 0x0CCD), (0x0CE2, 0x0CE3), (0x0D00, 0x0D01), (0x0D3B, 0x0D3C), (0x0D41, 0x0D44),
    (0x0D4D, 0x0D4D), (0x0D62, 0x0D63), (0x0D81, 0x0D81), (0x0DCA, 0x0DCA), (0x0DD2, 0x0DD4),
    (0x0DD6, 0x0DD6), (0x0E31, 0x0E31), (0x0E34, 0x0E3A), (0x0E47, 0x0E4E), (0x0EB1, 0x0EB1),
    (0x0EB4, 0x0EBC), (0x0EC8, 0x0ECE), (0x0F18, 0x0F19), (0x0F35, 0x0F35), (0x0F37, 0x0F37),
    (0x0F39, 0x0F39), (0x0F71, 0x0F7E), (0x0F80, 0x0F84), (0x0F86, 0x0F87), (0x0F8D, 0x0F97),
    (0x0F99, 0x0FBC), (0x0FC6, 0x0FC6), (0x102D, 0x1030), (0x1032, 0x1037), (0x1039, 0x103A),
    (0x103D, 0x103E), (0x1058, 0x1059), (0x105E, 0x1060), (0x1071, 0x1074), (0x1082, 0x1082),
    (0x1085, 0x1086), (0x108D, 0x108D), (0x109D, 0x109D), (0x135D, 0x135F), (0x1712, 0x1714),
    (0x1732, 0x1733), (0x1752, 0x1753), (0x1772, 0x1773), (0x17B4, 0x17B5), (0x17B7, 0x17BD),
    (0x17C6, 0x17C6), (0x17C9, 0x17D3), (0x17DD, 0x17DD), (0x180B, 0x180D), (0x180F, 0x180F),
    (0x1885, 0x1886), (0x18A9, 0x18A9), (0x1920, 0x1922), (0x1927, 0x1928), (0x1932, 0x1932),
    (0x1939, 0x193B), (0x1A17, 0x1A18), (0x1A1B, 0x1A1B), (0x1A56, 0x1A56), (0x1A58, 0x1A5E),
    (0x1A60, 0x1A60), (0x1A62, 0x1A62), (0x1A65, 0x1A6C), (0x1A73, 0x1A7C), (0x1A7F, 0x1A7F),
    (0x1AB0, 0x1ADD), (0x1AE0, 0x1AEB), (0x1B00, 0x1B03), (0x1B34, 0x1B34), (0x1B36, 0x1B3A),
    (0x1B3C, 0x1B3C), (0x1B42, 0x1B42), (0x1B6B, 0x1B73), (0x1B80, 0x1B81), (0x1BA2, 0x1BA5),
    (0x1BA8, 0x1BA9), (0x1BAB, 0x1BAD), (0x1BE6, 0x1BE6), (0x1BE8, 0x1BE9), (0x1BED, 0x1BED),
    (0x1BEF, 0x1BF1), (0x1C2C, 0x1C33), (0x1C36, 0x1C37), (0x1CD0, 0x1CD2), (0x1CD4, 0x1CE0),
    (0x1CE2, 0x1CE8), (0x1CED, 0x1CED), (0x1CF4, 0x1CF4), (0x1CF8, 0x1CF9), (0x1DC0, 0x1DFF),
    (0x20D0, 0x20F0), (0x2CEF, 0x2CF1), (0x2D7F, 0x2D7F), (0x2DE0, 0x2DFF), (0x302A, 0x302D),
    (0x3099, 0x309A), (0xA66F, 0xA672), (0xA674, 0xA67D), (0xA69E, 0xA69F), (0xA6F0, 0xA6F1),
    (0xA802, 0xA802), (0xA806, 0xA806), (0xA80B, 0xA80B), (0xA825, 0xA826), (0xA82C, 0xA82C),
    (0xA8C4, 0xA8C5), (0xA8E0, 0xA8F1), (0xA8FF, 0xA8FF), (0xA926, 0xA92D), (0xA947, 0xA951),
    (0xA980, 0xA982), (0xA9B3, 0xA9B3), (0xA9B6, 0xA9B9), (0xA9BC, 0xA9BD), (0xA9E5, 0xA9E5),
    (0xAA29, 0xAA2E), (0xAA31, 0xAA32), (0xAA35, 0xAA36), (0xAA43, 0xAA43), (0xAA4C, 0xAA4C),
    (0xAA7C, 0xAA7C), (0xAAB0, 0xAAB0), (0xAAB2, 0xAAB4), (0xAAB7, 0xAAB8), (0xAABE, 0xAABF),
    (0xAAC1, 0xAAC1), (0xAAEC, 0xAAED), (0xAAF6, 0xAAF6), (0xABE5, 0xABE5), (0xABE8, 0xABE8),
    (0xABED, 0xABED), (0xFB1E, 0xFB1E), (0xFE00, 0xFE0F), (0xFE20, 0xFE2F), (0x101FD, 0x101FD),
    (0x102E0, 0x102E0), (0x10376, 0x1037A), (0x10A01, 0x10A03), (0x10A05, 0x10A06),
    (0x10A0C, 0x10A0F), (0x10A38, 0x10A3A), (0x10A3F, 0x10A3F), (0x10AE5, 0x10AE6),
    (0x10D24, 0x10D27), (0x10D69, 0x10D6D), (0x10EAB, 0x10EAC), (0x10EFA, 0x10EFF),
    (0x10F46, 0x10F50), (0x10F82, 0x10F85), (0x11001, 0x11001), (0x11038, 0x11046),
    (0x11070, 0x11070), (0x11073, 0x11074), (0x1107F, 0x11081), (0x110B3, 0x110B6),
    (0x110B9, 0x110BA), (0x110C2, 0x110C2), (0x11100, 0x11102), (0x11127, 0x1112B),
    (0x1112D, 0x11134), (0x11173, 0x11173), (0x11180, 0x11181), (0x111B6, 0x111BE),
    (0x111C9, 0x111CC), (0x111CF, 0x111CF), (0x1122F, 0x11231), (0x11234, 0x11234),
    (0x11236, 0x11237), (0x1123E, 0x1123E), (0x11241, 0x11241), (0x112DF, 0x112DF),
    (0x112E3, 0x112EA), (0x11300, 0x11301), (0x1133B, 0x1133C), (0x11340, 0x11340),
    (0x11366, 0x1136C), (0x11370, 0x11374), (0x113BB, 0x113C0), (0x113CE, 0x113CE),
    (0x113D0, 0x113D0), (0x113D2, 0x113D2), (0x113E1, 0x113E2), (0x11438, 0x1143F),
    (0x11442, 0x11444), (0x11446, 0x11446), (0x1145E, 0x1145E), (0x114B3, 0x114B8),
    (0x114BA, 0x114BA), (0x114BF, 0x114C0), (0x114C2, 0x114C3), (0x115B2, 0x115B5),
    (0x115BC, 0x115BD), (0x115BF, 0x115C0), (0x115DC, 0x115DD), (0x11633, 0x1163A),
    (0x1163D, 0x1163D), (0x1163F, 0x11640), (0x116AB, 0x116AB), (0x116AD, 0x116AD),
    (0x116B0, 0x116B5), (0x116B7, 0x116B7), (0x1171D, 0x1171D), (0x1171F, 0x1171F),
    (0x11722, 0x11725), (0x11727, 0x1172B), (0x1182F, 0x11837), (0x11839, 0x1183A),
    (0x1193B, 0x1193C), (0x1193E, 0x1193E), (0x11943, 0x11943), (0x119D4, 0x119D7),
    (0x119DA, 0x119DB), (0x119E0, 0x119E0), (0x11A01, 0x11A0A), (0x11A33, 0x11A38),
    (0x11A3B, 0x11A3E), (0x11A47, 0x11A47), (0x11A51, 0x11A56), (0x11A59, 0x11A5B),
    (0x11A8A, 0x11A96), (0x11A98, 0x11A99), (0x11B60, 0x11B60), (0x11B62, 0x11B64),
    (0x11B66, 0x11B66), (0x11C30, 0x11C36), (0x11C38, 0x11C3D), (0x11C3F, 0x11C3F),
    (0x11C92, 0x11CA7), (0x11CAA, 0x11CB0), (0x11CB2, 0x11CB3), (0x11CB5, 0x11CB6),
    (0x11D31, 0x11D36), (0x11D3A, 0x11D3A), (0x11D3C, 0x11D3D), (0x11D3F, 0x11D45),
    (0x11D47, 0x11D47), (0x11D90, 0x11D91), (0x11D95, 0x11D95), (0x11D97, 0x11D97),
    (0x11EF3, 0x11EF4), (0x11F00, 0x11F01), (0x11F36, 0x11F3A), (0x11F40, 0x11F40),
    (0x11F42, 0x11F42), (0x11F5A, 0x11F5A), (0x13440, 0x13440), (0x13447, 0x13455),
    (0x1611E, 0x16129), (0x1612D, 0x1612F), (0x16AF0, 0x16AF4), (0x16B30, 0x16B36),
    (0x16F4F, 0x16F4F), (0x16F8F, 0x16F92), (0x16FE4, 0x16FE4), (0x1BC9D, 0x1BC9E),
    (0x1CF00, 0x1CF2D), (0x1CF30, 0x1CF46), (0x1D167, 0x1D169), (0x1D17B, 0x1D182),
    (0x1D185, 0x1D18B), (0x1D1AA, 0x1D1AD), (0x1D242, 0x1D244), (0x1DA00, 0x1DA36),
    (0x1DA3B, 0x1DA6C), (0x1DA75, 0x1DA75), (0x1DA84, 0x1DA84), (0x1DA9B, 0x1DA9F),
    (0x1DAA1, 0x1DAAF), (0x1E000, 0x1E006), (0x1E008, 0x1E018), (0x1E01B, 0x1E021),
    (0x1E023, 0x1E024), (0x1E026, 0x1E02A), (0x1E08F, 0x1E08F), (0x1E130, 0x1E136),
    (0x1E2AE, 0x1E2AE), (0x1E2EC, 0x1E2EF), (0x1E4EC, 0x1E4EF), (0x1E5EE, 0x1E5EF),
    (0x1E6E3, 0x1E6E3), (0x1E6E6, 0x1E6E6), (0x1E6EE, 0x1E6EF), (0x1E6F5, 0x1E6F5),
    (0x1E8D0, 0x1E8D6), (0x1E944, 0x1E94A), (0xE0100, 0xE01EF),
];
