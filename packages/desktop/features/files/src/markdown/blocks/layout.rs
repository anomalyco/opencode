//! Layout estimates, text direction, and inline text cleanup for parsed Markdown blocks.

use std::borrow::Cow;

use rune::Direction;
use rune_kit::markdown::{Block, Inline};

/// Inline-code padding and bidi isolate characters inserted into `Inline::text` by `rune-kit`.
const INLINE_PAD_CHARS: [char; 4] = ['\u{200b}', '\u{202f}', '\u{2066}', '\u{2069}'];

const LIST_GAP: f32 = 8.0;

pub(in super::super) fn unpad_inline(text: &str) -> Cow<'_, str> {
    if !text.contains(INLINE_PAD_CHARS) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if !INLINE_PAD_CHARS.contains(&ch) {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

fn own_margins(b: &Block, idx: usize, in_item: bool) -> (f32, f32) {
    match b {
        Block::Para(_) if in_item => {
            if idx == 0 {
                (0.0, 0.0)
            } else {
                (8.0, 12.0)
            }
        }
        Block::List { .. } if in_item => (4.0, 4.0),
        Block::Para(_) => (0.0, 12.0),
        Block::Heading(level, _) => match (*level).clamp(1, 4) {
            1 => (28.0, 12.0),
            2 => (24.0, 10.0),
            _ => (20.0, 8.0),
        },
        Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) => (12.0, 24.0),
        Block::List { .. } => (8.0, 12.0),
        Block::Quote(_) | Block::Table(_) => (16.0, 16.0),
        Block::Rule => (20.0, 20.0),
        Block::Image { .. } => (24.0, 24.0),
    }
}

pub(in super::super) fn collapsed_top(mut b: &Block) -> f32 {
    let (mut i, mut in_item, mut top) = (0usize, false, 0.0f32);
    loop {
        top = top.max(own_margins(b, i, in_item).0);
        match b {
            Block::Quote(inner) => match inner.first() {
                Some(f) => (b, i, in_item) = (f, 0, false),
                None => return top,
            },
            Block::List { items, .. } => match items.first().and_then(|it| it.first()) {
                Some(f) => (b, i, in_item) = (f, 0, true),
                None => return top,
            },
            _ => return top,
        }
    }
}

pub(in super::super) fn collapsed_bottom(mut b: &Block) -> f32 {
    let (mut i, mut in_item, mut bot) = (0usize, false, 0.0f32);
    loop {
        bot = bot.max(own_margins(b, i, in_item).1);
        match b {
            Block::Quote(inner) => match inner.last() {
                Some(l) => (b, i, in_item) = (l, inner.len() - 1, false),
                None => return bot,
            },
            Block::List { items, .. } => match items.last() {
                Some(item) => {
                    bot = bot.max(LIST_GAP);
                    match item.last() {
                        Some(l) => (b, i, in_item) = (l, item.len() - 1, true),
                        None => return bot,
                    }
                }
                None => return bot,
            },
            _ => return bot,
        }
    }
}

pub(in super::super) fn block_dir(root: &Block) -> Option<Direction> {
    rune_kit::markdown::block_dir(root)
}

pub(in super::super) fn count_sub_counters(blocks: &[Block]) -> (u32, u32, u32) {
    let (mut sources, mut diffs, mut tasks) = (0u32, 0u32, 0u32);
    let mut stack = vec![blocks];
    while let Some(slice) = stack.pop() {
        for b in slice {
            match b {
                Block::Code(_) | Block::Mermaid(_) => sources = sources.saturating_add(1),
                Block::Diff(_) => diffs = diffs.saturating_add(1),
                Block::Quote(inner) => stack.push(inner),
                Block::List { items, .. } => {
                    tasks = tasks.saturating_add(items.len() as u32);
                    for item in items {
                        stack.push(item);
                    }
                }
                _ => {}
            }
        }
    }
    (sources, diffs, tasks)
}

fn inline_min_lines(inl: &Inline, chars_per_line: usize) -> f32 {
    let mut lines = 0usize;
    for seg in inl.text.split('\n') {
        lines += (seg.chars().count() / chars_per_line.max(1)).max(1);
    }
    lines.max(1) as f32
}

pub(in super::super) fn block_min_height(root: &Block) -> f32 {
    let mut total = 0.0f32;
    let mut stack = vec![std::slice::from_ref(root)];
    while let Some(slice) = stack.pop() {
        for b in slice {
            match b {
                Block::Para(inl) => total += inline_min_lines(inl, 120) * 22.4,
                Block::Heading(level, inl) => {
                    let lh = match (*level).clamp(1, 4) {
                        1 => 25.0,
                        2 => 22.5,
                        _ => 21.0,
                    };
                    total += inline_min_lines(inl, 96) * lh;
                }
                Block::Code(s) | Block::Diff(s) => {
                    let lines = s.bytes().filter(|&c| c == b'\n').count() + 1;
                    total += 25.0 + (lines as f32) * 20.0;
                }
                Block::Mermaid(_) => total += 48.0,
                Block::Table(t) => total += 32.0 + (t.rows.len() as f32) * 34.0,
                Block::Rule => total += 0.5,
                Block::Image { .. } => total += 24.0,
                Block::Quote(inner) => stack.push(inner),
                Block::List { items, .. } => {
                    total += (items.len().saturating_sub(1) as f32) * LIST_GAP;
                    for item in items {
                        stack.push(item);
                    }
                }
            }
        }
    }
    total.max(0.5)
}
