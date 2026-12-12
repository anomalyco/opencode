//! Native Rune OpenCode Go upsell hero (`packages/app/src/providers/connect/go-upsell-hero.tsx`,
//! `go-upsell-hero-art.ts`): pixel-grid `GO` wordmark over a soft dot field with a theme-aware
//! orange radial wash.

use opencode_ui::palette::Pal;
use rune::{Color, El, col, el, row};

/// The OpenCode pixel letters (`packages/tui/src/logo.ts` `go`): 4×5 units per letter, `s` = shadow.
const GO_PATTERN: [&str; 5] = [
    "GGGG.OOOO",
    "G....O..O",
    "GsGG.OssO",
    "GssG.OssO",
    "GGGG.OOOO",
];

const GRID_COLS: usize = 33;
const GRID_ROWS: usize = 13;
const LOGO_START_COL: usize = 7; // (33 - 18) / 2
const LOGO_START_ROW: usize = 1; // centered vertically inside 13 rows (logo is 10 rows)
const CELL_PITCH: f32 = 12.0;

fn hex_or(h: &str, fallback: Color) -> Color {
    rune::color::hex(h).unwrap_or(fallback)
}

fn logo_kind(col_idx: usize, row_idx: usize) -> Option<u8> {
    if col_idx < LOGO_START_COL || row_idx < LOGO_START_ROW {
        return None;
    }
    let lc = col_idx - LOGO_START_COL;
    let lr = row_idx - LOGO_START_ROW;
    if lc >= 18 || lr >= 10 {
        return None;
    }
    let ch = GO_PATTERN[lr / 2].as_bytes()[lc / 2];
    match ch {
        b'G' => Some(0),
        b'O' => Some(1),
        b's' => Some(2),
        _ => None,
    }
}

/// Renders the settled OpenCode Go hero banner (`168 pt` tall, full dialog width).
pub(super) fn view(p: &Pal) -> El {
    let accent = if p.dark {
        hex_or("#ffa478", p.accent)
    } else {
        hex_or("#d16427", p.accent)
    };
    let logo_g = if p.dark { p.muted } else { p.faint };
    let logo_o = p.text;
    let shadow = if p.dark { p.layer3 } else { p.border };
    let dot_base_alpha = if p.dark { 0.12_f32 } else { 0.14_f32 };

    let cx = (GRID_COLS as f32 - 1.0) * 0.5;
    let cy = (GRID_ROWS as f32 - 1.0) * 0.5;
    let max_d = (cx * cx + (cy * 1.35) * (cy * 1.35)).sqrt();

    let mut grid = col().key("go-upsell-grid").items_center().justify_center();
    for r in 0..GRID_ROWS {
        let mut line = row().key(format!("go-hero-r-{r}")).center_y();
        for c in 0..GRID_COLS {
            let dx = c as f32 - cx;
            let dy = (r as f32 - cy) * 1.35;
            let dist = (dx * dx + dy * dy).sqrt();
            let norm = (dist / max_d).clamp(0.0, 1.0);
            let edge_x = ((c.min(GRID_COLS - 1 - c) as f32) / 4.0).clamp(0.0, 1.0);
            let edge_y = ((r.min(GRID_ROWS - 1 - r) as f32) / 2.5).clamp(0.0, 1.0);
            let falloff = (1.0 - norm * norm) * edge_x * edge_y;

            let cell = if let Some(kind) = logo_kind(c, r) {
                let ink = match kind {
                    0 => logo_g,
                    1 => logo_o,
                    _ => shadow,
                };
                el()
                    .key(format!("c-{c}"))
                    .size(CELL_PITCH, CELL_PITCH)
                    .center()
                    .child(el().size(CELL_PITCH - 2.0, CELL_PITCH - 2.0).radius(1.5).fill(ink))
            } else {
                // Soft concentric ripple ring around the wordmark.
                let ring_delta = (norm - 0.52).abs();
                let ring = (1.0 - (ring_delta / 0.18).clamp(0.0, 1.0)).powi(2);
                let energy = (ring * 0.72 * falloff).clamp(0.0, 1.0);
                let size = 2.0 + energy * 4.5;
                let fill = if energy > 0.14 {
                    accent.alpha((0.18 + energy * 0.52).clamp(0.0, 0.75))
                } else {
                    p.text.alpha((dot_base_alpha * falloff).clamp(0.0, 0.25))
                };
                el()
                    .key(format!("c-{c}"))
                    .size(CELL_PITCH, CELL_PITCH)
                    .center()
                    .child(el().size(size, size).radius(1.0).fill(fill))
            };
            line = line.child(cell);
        }
        grid = grid.child(line);
    }

    let glow = el()
        .key("go-upsell-glow")
        .size(220.0, 104.0)
        .radius(52.0)
        .fill(accent.alpha(if p.dark { 0.10 } else { 0.08 }));

    el()
        .key("go-upsell-hero")
        .w_full()
        .h(168.0)
        .radius(8.0)
        .fill(p.bg_base)
        .clip_soft(0.0)
        .center()
        .child(glow)
        .child(el().w_full().h_full().absolute(0.0, 0.0).center().child(grid))
}