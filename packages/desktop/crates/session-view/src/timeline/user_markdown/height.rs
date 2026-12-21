//! Estimate user-bubble height with the same fonts, margins, and code wrapping as the renderer.

use rune::TextStyle;
use rune_kit::markdown::{Block, parse_cached_with};

use super::DIALECT;
use crate::style::{CODE, USER_MD, bubble_font, bubble_headings};

fn inline_height_capped(text: &str, font: TextStyle, width: f32, limit: f32) -> f32 {
    let lh = font.line_px().max(1.0);
    if text.is_empty() {
        return lh.min(limit);
    }
    let avail = width.max(1.0);
    if limit.is_finite() && avail.is_finite() {
        let max_lines = ((limit / lh).ceil() as usize).max(1);
        let max_ascii = ((avail / 2.5).ceil() as usize).saturating_mul(max_lines);
        let (mut hard, mut visible, mut ascii) = (1usize, 0usize, true);
        for &b in text.as_bytes() {
            if b == b'\n' {
                hard += 1;
                if hard >= max_lines {
                    return limit;
                }
            } else if ascii {
                if b >= 0x80 {
                    ascii = false;
                } else if b > 0x20 && b != 0x7f {
                    visible += 1;
                    if visible > max_ascii {
                        return limit;
                    }
                }
            }
        }
    }
    let hard = text.split('\n').count() as f32 * lh;
    if hard >= limit {
        return limit;
    }
    let (_, h) = rune::text::measure_with(
        text,
        &[],
        font,
        Some(avail),
        rune::text::RichLayoutOptions::new().wrap_anywhere(),
    );
    h.max(hard).min(limit)
}

fn code_block_height(code: &str, width: f32, wrap_code: bool, limit: f32) -> f32 {
    let trimmed = code.trim_end_matches('\n');
    let lh = CODE.line_px().max(1.0);
    let pad_y = USER_MD.code_pad.1 * 2.0 + 1.0;
    let max_lines = if limit.is_finite() {
        ((limit - pad_y).max(0.0) / lh).ceil() as usize + 1
    } else {
        usize::MAX
    };
    let cols = if wrap_code {
        let inner_w = (width - USER_MD.code_pad.0 * 2.0 - 1.0).max(1.0);
        (inner_w / (CODE.size * 0.6).max(1.0)).floor().max(1.0) as usize
    } else {
        usize::MAX
    };
    let mut lines = 0usize;
    for raw in trimmed.split('\n') {
        let wrapped = if !wrap_code {
            1
        } else if raw.is_ascii() {
            raw.len().div_ceil(cols).max(1)
        } else if raw.len().div_ceil(4) >= cols.saturating_mul(max_lines.saturating_sub(lines)) {
            return limit;
        } else {
            raw.chars().count().div_ceil(cols).max(1)
        };
        lines = lines.saturating_add(wrapped);
        if lines >= max_lines {
            return limit;
        }
    }
    (lines.max(1) as f32 * lh + pad_y).min(limit)
}

fn block_margins(block: &Block, in_item: bool, is_last: bool) -> (f32, f32) {
    match block {
        Block::Para(_) => (USER_MD.para.0, if in_item && is_last { 0.0 } else { USER_MD.para.1 }),
        Block::Heading(lvl, _) => USER_MD.headings[(*lvl as usize).clamp(1, 4) - 1],
        Block::List { .. } => USER_MD.list_margin,
        Block::Quote(_) | Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) | Block::Table(_) => USER_MD.block_margin,
        Block::Rule => USER_MD.rule,
        Block::Image { .. } => USER_MD.image,
    }
}

fn blocks_height(blocks: &[Block], width: f32, list_depth: usize, in_item: bool, wrap_code: bool, limit: f32) -> f32 {
    let body_font = bubble_font(true);
    let headings = bubble_headings();
    let avail = width.max(1.0);
    let mut total = 0.0f32;
    let mut prev_bot: Option<f32> = None;
    for (idx, block) in blocks.iter().enumerate() {
        if total >= limit {
            return limit;
        }
        let (top_m, bot_m) = block_margins(block, in_item, idx + 1 == blocks.len());
        if let Some(pb) = prev_bot {
            total += pb.max(top_m);
        }
        prev_bot = Some(bot_m);
        if total >= limit {
            return limit;
        }
        let rem = limit - total;
        total += match block {
            Block::Para(inl) => inline_height_capped(&inl.text, body_font, avail, rem),
            Block::Heading(lvl, inl) => {
                let font = headings[(*lvl as usize).clamp(1, 4) - 1];
                inline_height_capped(&inl.text, font, avail, rem)
            }
            Block::Code(code) | Block::Diff(code) => code_block_height(code, avail, wrap_code, rem),
            Block::Mermaid(_) => 180.0,
            Block::List { start, items } => {
                let indent = if list_depth == 0 {
                    USER_MD.list.0
                } else if start.is_some() {
                    USER_MD.list_nested.1
                } else {
                    USER_MD.list_nested.0
                };
                let item_w = (avail - indent).max(1.0);
                let mut list_h = 0.0f32;
                for (k, item) in items.iter().enumerate() {
                    if list_h >= rem {
                        return limit;
                    }
                    if k > 0 {
                        list_h += USER_MD.list.1;
                    }
                    list_h += blocks_height(item, item_w, list_depth + 1, true, wrap_code, (rem - list_h).max(0.0));
                }
                list_h
            }
            Block::Quote(inner) => blocks_height(inner, (avail - 8.5).max(1.0), list_depth, false, wrap_code, rem),
            Block::Table(t) => 41.0 + (t.rows.len() as f32) * 36.0,
            Block::Rule => 1.0,
            Block::Image { .. } => 160.0,
        };
    }
    total.min(limit)
}

/// Estimated rendered height (in points) of Markdown `src` laid out at `width` inside a user
/// bubble, stopping early once `limit` points are reached.
pub fn visual_height_capped(src: &str, width: f32, wrap_code: bool, limit: f32) -> f32 {
    if src.trim().is_empty() || limit <= 0.0 {
        return 0.0;
    }
    let blocks = parse_cached_with(src, DIALECT);
    blocks_height(&blocks, width, 0, false, wrap_code, limit)
}

/// Estimated rendered height (in points) of Markdown `src` laid out at `width` inside a user bubble.
pub fn visual_height(src: &str, width: f32) -> f32 {
    visual_height_capped(src, width, false, f32::INFINITY)
}
