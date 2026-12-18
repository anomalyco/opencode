//! Gutter cell builders, stack-formatted line keys, and coalesced multi-line band gutter overlay
//! for [`CodeViewer`](super::CodeViewer).

use std::rc::Rc;

use rune::{Align, Color, ColorSpan, El, col, el, memo, row, text};

use super::super::state::CodeDocState;
use crate::{CodeLook, LINE_H};

/// Fixed-capacity UTF-8 stack buffer (`<= 24` bytes, `Copy`) avoiding per-line heap `String`
/// formatting for `"cr{lid}"`, `"cl{n}"`, decimal line numbers, and `"source:0:file:{n}"`.
#[derive(Clone, Copy)]
pub(super) struct StackKey {
    buf: [u8; 24],
    len: u8,
}

impl StackKey {
    pub(super) fn row(lid: u32) -> Self {
        use std::fmt::Write as _;
        let mut key = Self { buf: [0; 24], len: 0 };
        write!(key, "cr{lid}").ok();
        key
    }

    pub(super) fn line(n: u32) -> Self {
        use std::fmt::Write as _;
        let mut key = Self { buf: [0; 24], len: 0 };
        write!(key, "cl{n}").ok();
        key
    }

    pub(super) fn decimal(n: u32) -> Self {
        use std::fmt::Write as _;
        let mut key = Self { buf: [0; 24], len: 0 };
        write!(key, "{n}").ok();
        key
    }

    pub(super) fn source_file(n: u32) -> Self {
        use std::fmt::Write as _;
        let mut key = Self { buf: [0; 24], len: 0 };
        write!(key, "source:0:file:{n}").ok();
        key
    }

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len as usize]).unwrap_or("")
    }
}

impl std::fmt::Write for StackKey {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let len = self.len as usize;
        let bytes = s.as_bytes();
        if bytes.len() > self.buf.len().saturating_sub(len) {
            return Err(std::fmt::Error);
        }
        self.buf[len..len + bytes.len()].copy_from_slice(bytes);
        self.len = (len + bytes.len()) as u8;
        Ok(())
    }
}

/// True when `line` exceeds `max_bytes` (avoiding full scans on multi-megabyte minified lines) or
/// contains an embedded mandatory line-break character (`\r`, `\n`, VT, FF, NEL, U+2028, U+2029)
/// that forces Parley onto extra visual lines even when soft-wrap is off.
#[inline]
pub(super) fn line_may_break_vertically(line: &str, max_bytes: usize) -> bool {
    if line.len() > max_bytes {
        return true;
    }
    line.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0x0B | 0x0C))
        || (!line.is_ascii() && line.chars().any(|c| matches!(c, '\u{0085}' | '\u{2028}' | '\u{2029}')))
}

/// Per-row gutter cell with its own decimal line-number text node (used when soft-wrap is on or
/// when a band carries line annotations taller than [`LINE_H`]).
pub(super) fn gutter_base(
    l: &CodeLook,
    st: &CodeDocState,
    n: u32,
    fill: Color,
    num_color: Color,
    sticky_x: bool,
) -> El {
    // Pierre's number cell, as a diff's: 2ch in, at least 3ch, 1ch after
    // (`--opencode-diffs-number-inset`, session-ui `pierre/index.ts:270-272`).
    let num = StackKey::decimal(n);
    let mut gutter = row()
        .key("gutter")
        .a11y_hidden()
        .w(l.number_w(st.digits()))
        .min_h(LINE_H)
        .self_stretch()
        .pr(l.adv)
        .justify_end()
        .items_start()
        .child(text(num.as_str()).font(l.mono).color(num_color));
    // Keep the opaque fill on all unwrapped gutters so row hover never flips across resize;
    // only attach `sticky_left(0.0)` when horizontal scrolling can actually occur.
    if !st.wrap() {
        gutter = gutter.fill(fill);
        if sticky_x {
            gutter = gutter.sticky_left(0.0);
        }
    }
    gutter
}

/// Lightweight per-row gutter hitbox & background cell for unwrapped, annotation-free bands whose
/// decimal line numbers are drawn once by [`band_gutter_overlay`]. Keeps exact per-line drag
/// coordinates, opaque selection/background fill, and horizontal `sticky_left` tracking with zero
/// per-row `parley::Layout<Ink>` allocation.
pub(super) fn gutter_hitbox(l: &CodeLook, st: &CodeDocState, fill: Color, sticky_x: bool) -> El {
    let mut gutter = el()
        .key("gutter")
        .w(l.number_w(st.digits()))
        .min_h(LINE_H)
        .self_stretch()
        .fill(fill);
    if sticky_x {
        gutter = gutter.sticky_left(0.0);
    }
    gutter
}

/// One coalesced multi-line `El::text` rendering all line numbers `first_n..=last_n` of an
/// unwrapped, annotation-free band (`<= 32` lines, each strictly [`LINE_H`] tall).
///
/// Positioned `.inert()` as the band's last child so pointer hover, gutter drag selection, keyboard
/// focus, and a11y pass straight through to the per-row hitboxes underneath while cutting gutter
/// `parley::Layout<Ink>` allocations by up to `BAND_LINES` (`18x`).
pub(super) fn band_gutter_overlay(
    l: &CodeLook,
    digits: u32,
    first_n: u32,
    last_n: u32,
    sel_mask: u32,
    sticky_x: bool,
) -> El {
    memo(
        "band-gutter",
        (l.version, digits, first_n, last_n, sel_mask, sticky_x),
        || {
            let count = last_n.saturating_sub(first_n) as usize + 1;
            let mut buf = String::with_capacity(count * (digits.max(3) as usize + 1));
            let mut cspans: Vec<ColorSpan> = Vec::new();
            let mut span_start: Option<u32> = None;
            for k in 0..count {
                if k > 0 {
                    buf.push('\n');
                }
                let line_start = buf.len() as u32;
                let num = StackKey::decimal(first_n + k as u32);
                buf.push_str(num.as_str());
                let selected = (sel_mask & (1u32 << k)) != 0;
                if selected {
                    span_start.get_or_insert(line_start);
                } else if let Some(s0) = span_start.take() {
                    let prev_end = line_start.saturating_sub(1);
                    if s0 < prev_end {
                        cspans.push(ColorSpan::new(s0, prev_end, l.selected_number));
                    }
                }
            }
            if let Some(s0) = span_start {
                let end = buf.len() as u32;
                if s0 < end {
                    cspans.push(ColorSpan::new(s0, end, l.selected_number));
                }
            }
            // `.wrap().align(Align::End)` enables per-line right alignment inside one `Layout<Ink>`;
            // `number_w(digits) - l.adv` leaves `2ch` of slack so decimal digits never wrap.
            let mut nums = text(buf)
                .font(l.mono)
                .color(l.faint)
                .w_full()
                .wrap()
                .align(Align::End);
            if !cspans.is_empty() {
                nums = nums.color_spans_shared(Rc::from(cspans));
            }
            let mut overlay = col()
                .absolute(0.0, 0.0)
                .w(l.number_w(digits))
                .h(count as f32 * LINE_H)
                .pr(l.adv)
                .inert()
                .child(nums);
            if sticky_x {
                overlay = overlay.sticky_left(0.0);
            }
            overlay
        },
    )
}