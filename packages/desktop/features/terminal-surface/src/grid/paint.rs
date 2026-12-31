//! The grid's painted overlays: finished-command marks in the margin, the phase-locked cursor,
//! hovered link underlines, and the input method's composition.

use rune::{El, LineCap, Shape, Span, TextStyle, el, rich};
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_u64_key;
use terminal::{CursorShape, TerminalSnapshot};

use super::PAD_X;
use super::hover_cache::{self, HoverSpans};
use super::rows::cell_fg_color;
use crate::{HoverLink, input};

/// Finished commands (the shell's OSC 133 marks): a dot in the margin beside each one's prompt,
/// the success colour for exit 0 and the danger colour for any other, saying how it ended.
/// Coordinates are relative to the `PAD_Y`-offset marks container (`terminal-marks-region` or
/// `terminal-marks-a11y`).
pub(super) fn render_marks<'a>(
    p: &'a Pal,
    snap: &'a TerminalSnapshot,
    cell_h: f32,
    row_offset: u16,
) -> impl Iterator<Item = El> + 'a {
    let dot = 6.0;
    snap.marks.iter().filter_map(move |&(row, mark)| {
        let vis_row = row.checked_sub(row_offset)?;
        let took = took(mark.ms);
        let (color, said) = match mark.exit {
            Some(0) => (p.success, opencode_i18n::t!("rune.terminal.mark.ok", duration = took)),
            Some(code) => (p.danger, opencode_i18n::t!("rune.terminal.mark.failed", code = code.to_string(), duration = took)),
            None => (p.muted, opencode_i18n::t!("rune.terminal.mark.finished", duration = took)),
        };
        Some(
            with_u64_key("terminal-mark-", u64::from(row), |k| el().key(k))
                .absolute((PAD_X - dot) / 2.0, f32::from(vis_row) * cell_h + (cell_h - dot) / 2.0)
                .size(dot, dot)
                .radius(dot / 2.0)
                .fill(color)
                .role("image")
                .label(said.clone())
                .help(said),
        )
    })
}

/// A command's run time as the mark says it: `340 ms`, `2.4 s`, `3 min 5 s`.
fn took(ms: u32) -> String {
    match ms {
        0..1_000 => format!("{ms} ms"),
        1_000..60_000 => format!("{:.1} s", f64::from(ms) / 1_000.0),
        _ => format!("{} min {} s", ms / 60_000, ms / 1_000 % 60),
    }
}

pub(super) fn render_cursor(
    p: &Pal,
    snap: &TerminalSnapshot,
    cell_w: f32,
    cell_h: f32,
    row_offset: u16,
    focused: bool,
    lit: bool,
) -> El {
    let x = f32::from(snap.cursor.col) * cell_w;
    let y = f32::from(snap.cursor.row.saturating_sub(row_offset)) * cell_h;
    let cur_w = if snap.cursor.wide_tail { cell_w * 2.0 } else { cell_w };
    let has_area = cur_w.is_finite() && cur_w > 0.0 && cell_h.is_finite() && cell_h > 0.0;
    let shape = if !focused || snap.cursor.shape == CursorShape::HollowBlock {
        if !focused || lit {
            Shape::with_capacity(1).with_fixed_arity().stroke_with(
                vec![
                    [0.5, 0.5],
                    [cur_w - 0.5, 0.5],
                    [cur_w - 0.5, cell_h - 0.5],
                    [0.5, cell_h - 0.5],
                ],
                true,
                1.0,
                LineCap::Butt,
                p.text.alpha(0.75),
            )
        } else {
            // Direct-ribbon stroke expansion (`ribbon.rs:374-376`) emits 12 triangles (4 quads +
            // 4 bevel joins) when inner clearance `dim - 2.0` exceeds `0.001 * (dim - 1.0)`.
            let ribbon_ok = has_area
                && cur_w - 2.0 > (cur_w - 1.0) * 1e-3
                && cell_h - 2.0 > (cell_h - 1.0) * 1e-3;
            let slots = if ribbon_ok { 12 } else { 1 };
            let mut hidden = Shape::with_capacity(slots);
            for _ in 0..slots {
                hidden = hidden.hidden();
            }
            hidden
        }
    } else if lit && has_area {
        let color = snap.cursor_color.to_rune();
        let base = Shape::with_capacity(1).with_fixed_arity();
        match snap.cursor.shape {
            CursorShape::Bar => base.segment([1.0, 0.0], [1.0, cell_h], 2.0, LineCap::Butt, color),
            CursorShape::Underline => {
                let uy = (cell_h - 2.0).max(0.0);
                let uh = cell_h.min(2.0);
                let mid_y = uy + uh * 0.5;
                base.segment([0.0, mid_y], [cur_w, mid_y], uh, LineCap::Butt, color)
            }
            CursorShape::Block => {
                let mid_x = cur_w * 0.5;
                base.segment([mid_x, 0.0], [mid_x, cell_h], cur_w, LineCap::Butt, color.alpha(0.42))
            }
            CursorShape::HollowBlock => base.hidden(),
        }
    } else {
        Shape::with_capacity(1).hidden()
    };

    el().key("terminal-cursor")
        // The caret a reader follows is the screen's text selection; this draws it.
        .a11y_hidden()
        .absolute(x, y)
        .size(cur_w, cell_h)
        .instant_changes()
        .transition(rune::Transition::none())
        .inert()
        .shape(shape)
}

/// The composition over the cells from the cursor on, on the terminal's background so the cells
/// under it don't show through, underlined as marked text is, with a caret where the input
/// method puts it.
pub(super) fn render_preedit(
    pre: &input::Preedit,
    snap: &TerminalSnapshot,
    (x, y): (f32, f32),
    cell_h: f32,
    clip_w: f32,
    cell_w: f32,
    style: TextStyle,
) -> El {
    let finite_nonneg = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    let fg = snap.fg.to_rune();
    let caret = pre.cursor.map(|(start, _)| {
        finite_nonneg(rune::text::advance(pre.text.get(..start).unwrap_or(&pre.text), style))
    });
    let pre_w = finite_nonneg(rune::text::advance(&pre.text, style))
        .max(caret.unwrap_or(0.0))
        .max(finite_nonneg(cell_w));
    let clip_w = finite_nonneg(clip_w);
    let need_w = if caret.is_some() { pre_w + 1.0 } else { pre_w };
    let x = if x.is_finite() { x } else { 0.0 };
    let pre_x = if clip_w <= 0.0 {
        0.0
    } else if need_w <= clip_w {
        x.clamp(0.0, clip_w - need_w)
    } else {
        let max_caret = (clip_w - 2.0).max(0.0);
        let min_x = (max_caret - pre_w).min(0.0);
        (max_caret - caret.unwrap_or(pre_w)).clamp(min_x, 0.0)
    };
    let mut span = Span::new(0, pre.text.len()).color(fg);
    span.underline = Some(fg);
    el().key("terminal-preedit")
        .absolute(pre_x, y)
        .h(cell_h)
        .fill(snap.bg.to_rune())
        .inert()
        .child(rich(pre.text.clone(), vec![span]).font(style))
        .children(caret.map(|cx| el().key("terminal-preedit-caret").absolute(cx, 0.0).size(1.0, cell_h).fill(snap.cursor_color.to_rune())))
}

/// Resolves the hovered link spans (via the row-identity `HoverSpanCache`) and whether the
/// viewport should show `Cursor::Pointer`, keeping both link underline painting and follow-cursor
/// updates inside the retained screen island with zero link scans or heap allocations on hits.
pub(super) fn hovered_link_state(
    ws_key: &str,
    tab_id: &str,
    snap: &TerminalSnapshot,
    hover: HoverLink,
) -> (HoverSpans, bool) {
    if snap.mouse_tracking {
        return (HoverSpans::Empty, false);
    }
    match hover {
        HoverLink::None => (HoverSpans::Empty, false),
        HoverLink::Plain { col, row } => (hover_cache::span(ws_key, tab_id, snap, col, row), false),
        HoverLink::Followable { col, row } => {
            let spans = hover_cache::span(ws_key, tab_id, snap, col, row);
            let follows = !spans.is_empty();
            (spans, follows)
        }
    }
}

/// The link under the pointer, underlined in its own colour (Windows Terminal and Ghostty do).
pub(super) fn render_hovered_links<'a>(
    p: &'a Pal,
    snap: &'a TerminalSnapshot,
    hovered: &'a [(u16, u16, u16)],
    cell_w: f32,
    cell_h: f32,
    row_offset: u16,
) -> impl Iterator<Item = El> + 'a {
    hovered.iter().filter_map(move |&(r, a, b)| {
        let vis_row = r.checked_sub(row_offset)?;
        let color = snap
            .screen_rows
            .get(usize::from(r))
            .and_then(|row| row.cells.get(usize::from(a)))
            .map_or(p.text, cell_fg_color);
        let y = f32::from(vis_row.saturating_add(1)) * cell_h - 2.0;
        Some(
            with_u64_key("terminal-link-", u64::from(r), |k| el().key(k))
                .absolute(f32::from(a) * cell_w, y)
                .size(f32::from(b - a) * cell_w, 1.0)
                .fill(color)
                .inert(),
        )
    })
}
