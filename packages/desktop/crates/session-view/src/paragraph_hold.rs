//! Justified text's streaming hold (Experimental › High-readability › Justified text).
//!
//! A justified paragraph's line breaks depend on all of its words, so a paragraph still
//! arriving can't show: its lines would re-break as each word lands. With justified text on,
//! Adaptive Drip ([`crate::line_reveal`]) releases a reply only through its last line ending
//! (all of it once anything follows the part, or the turn ends) and paces its cursor through each released source line, a
//! paragraph no faster than one set line per [`LINE_MIN`]. The source line under the cursor
//! shows whole, in its final positions, clipped to the lines the cursor has passed
//! (`Markdown::reveal_lines`), so it appears top to bottom and nothing moves once drawn.

/// The least time a paragraph's set line takes to come in.
pub(crate) const LINE_MIN: f64 = 0.07;

/// Where released text ends: after the last line ending, or all of it once the part is done.
pub(crate) fn release(text: &str, live: bool) -> usize {
    if live { text.rfind('\n').map_or(0, |i| i + 1) } else { text.len() }
}

/// The source line holding byte `at`: from after the line ending before it to after its own
/// (or `release`).
pub(crate) fn line_at(text: &str, at: usize, release: usize) -> (usize, usize) {
    let at = at.min(release);
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..release].find('\n').map_or(release, |i| at + i + 1);
    (start, end)
}

/// About how many lines source line `src` sets in a reply column `width` wide: its words
/// without link targets, code ticks or emphasis marks, measured on one line in the reply font.
pub(crate) fn lines_of(src: &str, width: f32) -> f64 {
    let mut plain = String::with_capacity(src.len());
    let mut rest = src.trim();
    while let Some(i) = rest.find("](") {
        plain.push_str(&rest[..i]);
        rest = rest[i..].find(')').map_or("", |j| &rest[i + j + 1..]);
    }
    plain.push_str(rest);
    plain.retain(|c| !matches!(c, '`' | '*' | '_' | '[' | '\n'));
    if plain.trim().is_empty() || width <= 0.0 {
        return 0.0;
    }
    let (w, _) = rune::text::measure(&plain, &[], opencode_ui::style::md_font(false), None);
    f64::from(w / width).ceil().max(1.0)
}

/// What shows with the cursor at byte `at` of line `start..end`, set in `lines` lines: the
/// bytes through the end of the line once the cursor is in it, and how many of its lines
/// show (one more than estimated at its end, so an estimate a line short never cuts it off).
pub(crate) fn shown(at: usize, start: usize, end: usize, lines: f64) -> (usize, Option<f32>) {
    if at <= start {
        (start, None)
    } else if at >= end {
        (end, None)
    } else {
        (end, Some(((lines + 1.0) * (at - start) as f64 / (end - start) as f64) as f32))
    }
}