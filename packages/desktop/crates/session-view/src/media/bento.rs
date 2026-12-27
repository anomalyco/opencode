//! Aspect-ratio-aware bento layout for reply and turn media galleries
//! (`packages/session-ui/src/components/media-bento.ts`, `opencode#68464`).
//!
//! Arranges media by their aspect ratios (`width / height`): one file full width up to
//! `lone_max_height`; two side by side or stacked when both are wide; three or four as a hero
//! beside or above the rest; more as justified rows of two or three chosen via dynamic
//! programming. Preserves Rune's existing `images::bento` for legacy attachment galleries.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrangement {
    Single,
    Pair,
    Stack,
    HeroLeading,
    HeroTop,
    Rows,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bento {
    pub arrangement: Arrangement,
    pub frames: Vec<Frame>,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    pub spacing: f32,
    pub lone_max_height: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self { spacing: 4.0, lone_max_height: 360.0 }
    }
}

/// Shapes are laid out within this range; a stranger one shows whole in its tile.
const MIN_ASPECT: f32 = 0.2;
const MAX_ASPECT: f32 = 8.0;
/// A tile cropping more than this shows its file whole instead.
const MAX_CROP: f32 = 0.3;

fn comfortable_height(count: usize) -> f32 {
    match count {
        2 => 0.7,
        3 => 0.85,
        4 => 0.95,
        _ => 1.05,
    }
}

fn bottom(frames: &[Frame]) -> f32 {
    frames.iter().fold(0.0_f32, |max, f| max.max(f.y + f.height))
}

/// How much of a file of shape `aspect` a tile cuts away when the file fills it (0 when it keeps its shape).
pub fn media_bento_crop(width: f32, height: f32, aspect: f32) -> f32 {
    if !(width > 0.0 && height > 0.0 && aspect > 0.0) {
        return 0.0;
    }
    let ratio = (width / height) / aspect;
    1.0 - ratio.min(1.0 / ratio)
}

/// Whether a file of shape `aspect` shows whole in its tile, letterboxed, rather than filling it.
pub fn media_bento_fits(width: f32, height: f32, aspect: f32) -> bool {
    aspect < MIN_ASPECT || aspect > MAX_ASPECT || media_bento_crop(width, height, aspect) > MAX_CROP
}

fn row_widths(aspects: &[f32], room: f32, floor: f32) -> Vec<f32> {
    let mut locked = vec![false; aspects.len()];
    loop {
        let mut open = 0.0_f32;
        let mut locked_count = 0usize;
        for (i, &a) in aspects.iter().enumerate() {
            if locked[i] {
                locked_count += 1;
            } else {
                open += a;
            }
        }
        let remaining = (room - floor * locked_count as f32).max(0.0);
        let widths: Vec<f32> = aspects
            .iter()
            .enumerate()
            .map(|(i, &a)| if locked[i] { floor } else if open > 0.0 { (remaining * a) / open } else { 0.0 })
            .collect();
        let mut added = false;
        for (i, &w) in widths.iter().enumerate() {
            if !locked[i] && w < floor - 1e-6 {
                locked[i] = true;
                added = true;
            }
        }
        if !added {
            return widths;
        }
    }
}

pub fn layout_media_bento(ratios: &[f32], width: f32, options: Options) -> Bento {
    if ratios.is_empty() || !(width > 0.0) {
        return Bento { arrangement: Arrangement::Single, frames: Vec::new(), height: 0.0 };
    }
    let spacing = options.spacing;
    let aspects: Vec<f32> = ratios
        .iter()
        .map(|&r| if r.is_finite() && r > 0.0 { r.clamp(MIN_ASPECT, MAX_ASPECT) } else { 1.0 })
        .collect();
    let count = aspects.len();
    let max_height = (width * 1.2).min(600.0);
    let min_tile = (width * 0.2).max(56.0);

    let single = || -> Vec<Frame> {
        let lone = options.lone_max_height;
        let natural = width / aspects[0];
        if natural <= lone {
            return vec![Frame { x: 0.0, y: 0.0, width, height: natural }];
        }
        let narrow = lone * aspects[0];
        let w = if narrow >= width * 0.8 { width } else { narrow };
        vec![Frame { x: 0.0, y: 0.0, width: w, height: lone }]
    };

    let row = |indices: &[usize], y: f32, across: f32| -> Vec<Frame> {
        let room = across - spacing * (indices.len().saturating_sub(1)) as f32;
        let sub: Vec<f32> = indices.iter().map(|&i| aspects[i]).collect();
        let widths = row_widths(&sub, room, min_tile.min(room / indices.len() as f32));
        let mut min_h = f32::INFINITY;
        let mut max_h = 0.0_f32;
        for (n, &tile) in widths.iter().enumerate() {
            let h = tile / aspects[indices[n]];
            min_h = min_h.min(h);
            max_h = max_h.max(h);
        }
        let natural = (min_h * max_h).sqrt();
        let floor = if count >= 5 && indices.len() == 3 { min_tile } else { (width * 0.3).max(min_tile) };
        let height = natural.max(floor).min(max_height);
        let mut x = 0.0_f32;
        let last = widths.len().saturating_sub(1);
        widths
            .iter()
            .enumerate()
            .map(|(n, &tile)| {
                let w = if n == last { across - x } else { tile };
                let f = Frame { x, y, width: w, height };
                x += tile + spacing;
                f
            })
            .collect()
    };

    let column = |indices: &[usize]| -> Vec<Frame> {
        let mut out = Vec::with_capacity(indices.len());
        for &idx in indices {
            let y = out.last().map_or(0.0, |f: &Frame| f.y + f.height + spacing);
            out.push(Frame { x: 0.0, y, width, height: width / aspects[idx] });
        }
        out
    };

    let hero_leading = || -> Vec<Frame> {
        let rest: Vec<usize> = (1..count).collect();
        let gaps = spacing * (rest.len().saturating_sub(1)) as f32;
        let inverse: f32 = rest.iter().map(|&i| 1.0 / aspects[i]).sum();
        let solved = (width - spacing - aspects[0] * gaps) / (1.0 + aspects[0] * inverse);
        let share = (width - spacing - solved) / width;
        let exact = (0.45..=0.72).contains(&share) && solved > 0.0;
        let lead = if exact { width - spacing - solved } else { width * share.clamp(0.45, 0.72) };
        let stack = width - spacing - lead;
        let height = lead / aspects[0];
        let mut frames = Vec::with_capacity(count);
        frames.push(Frame { x: 0.0, y: 0.0, width: lead, height });
        let mut y = 0.0_f32;
        for (n, &idx) in rest.iter().enumerate() {
            let tall = if n + 1 == rest.len() {
                height - y
            } else {
                ((height - gaps) * (1.0 / aspects[idx])) / inverse
            };
            frames.push(Frame { x: lead + spacing, y, width: stack, height: tall });
            y += tall + spacing;
        }
        frames
    };

    let hero_top = || -> Vec<Frame> {
        let height = (width / aspects[0]).min(width * 0.75);
        let rest: Vec<usize> = (1..count).collect();
        let mut frames = Vec::with_capacity(count);
        frames.push(Frame { x: 0.0, y: 0.0, width, height });
        frames.extend(row(&rest, height + spacing, width));
        frames
    };

    let row_cost = |indices: &[usize]| -> f32 {
        let frames = row(indices, 0.0, width);
        let target = (width / indices.len() as f32) * if indices.len() == 1 { 0.5 } else { 0.95 };
        let dh = (frames[0].height - target) / width;
        let base = dh * dh;
        frames.iter().enumerate().fold(base, |acc, (n, f)| {
            let crop = media_bento_crop(f.width, f.height, aspects[indices[n]]);
            acc + 4.0 * crop * crop
        })
    };

    let rows = || -> Vec<Frame> {
        let mut best: Vec<(f32, usize)> = Vec::with_capacity(count + 1);
        best.push((0.0, 0));
        for end in 1..=count {
            let mut pick = (f32::INFINITY, 0usize);
            for size in [1usize, 2, 3] {
                if end >= size && (size > 1 || aspects[end - 1] >= 1.7) {
                    let indices: Vec<usize> = (end - size..end).collect();
                    let cand = best[end - size].0 + row_cost(&indices);
                    if cand < pick.0 {
                        pick = (cand, end - size);
                    }
                }
            }
            best.push(pick);
        }
        if !best[count].0.is_finite() {
            let all: Vec<usize> = (0..count).collect();
            return row(&all, 0.0, width);
        }
        let mut groups = Vec::new();
        let mut cur = count;
        while cur > 0 {
            let from = best[cur].1;
            groups.push((from..cur).collect::<Vec<usize>>());
            cur = from;
        }
        groups.reverse();
        let mut out = Vec::with_capacity(count);
        for indices in groups {
            let y = if out.is_empty() { 0.0 } else { bottom(&out) + spacing };
            out.extend(row(&indices, y, width));
        }
        out
    };

    let capped = |frames: Vec<Frame>| -> Vec<Frame> {
        let height = bottom(&frames);
        if height <= max_height {
            return frames;
        }
        let scale = max_height / height;
        frames
            .into_iter()
            .map(|f| {
                let gap = if f.y > 0.5 { spacing * (1.0 - scale) } else { 0.0 };
                Frame {
                    x: f.x,
                    y: f.y * scale + gap,
                    width: f.width,
                    height: (f.height * scale - gap).max(1.0),
                }
            })
            .collect()
    };

    let cost = |frames: &[Frame], arrangement: Arrangement| -> f32 {
        let crops: Vec<f32> = frames
            .iter()
            .enumerate()
            .map(|(i, f)| media_bento_crop(f.width, f.height, aspects[i]))
            .collect();
        let height = bottom(frames);
        let target = if count == 1 { height / width } else { comfortable_height(count) };
        let max_crop = crops.iter().copied().fold(0.0_f32, f32::max);
        let sum_crop: f32 = crops.iter().sum();
        let small: f32 = frames
            .iter()
            .map(|f| {
                let short = min_tile - f.width.min(f.height);
                if short > 1e-6 {
                    let ratio = short / width;
                    40.0 * ratio * ratio + 1.0
                } else {
                    0.0
                }
            })
            .sum();
        let stacked = if arrangement == Arrangement::Stack && !aspects.iter().all(|&a| a >= 1.6) {
            0.25
        } else {
            0.0
        };
        let dh = height / width - target;
        4.0 * max_crop * max_crop
            + (2.0 * sum_crop) / count as f32
            + dh * dh
            + small
            + stacked
    };

    let candidates: Vec<(Arrangement, Vec<Frame>)> = match count {
        1 => vec![(Arrangement::Single, single())],
        2 => vec![
            (Arrangement::Pair, capped(row(&[0, 1], 0.0, width))),
            (Arrangement::Stack, capped(column(&[0, 1]))),
        ],
        3 => vec![
            (Arrangement::HeroLeading, capped(hero_leading())),
            (Arrangement::HeroTop, capped(hero_top())),
        ],
        4 => vec![
            (Arrangement::HeroLeading, capped(hero_leading())),
            (Arrangement::HeroTop, capped(hero_top())),
            (Arrangement::Rows, capped(rows())),
        ],
        // HeroTop puts every remaining tile in one row. Keep at most three across,
        // even when a host without the Media panel expands a large gallery inline.
        5 | 6 => {
            let mut frames = row(&[0, 1, 2], 0.0, width);
            let second = if count == 5 { &[3, 4][..] } else { &[3, 4, 5][..] };
            frames.extend(row(second, bottom(&frames) + spacing, width));
            let frames = capped(frames);
            return Bento { arrangement: Arrangement::Rows, height: bottom(&frames), frames };
        }
        _ => {
            let frames = rows();
            return Bento { arrangement: Arrangement::Rows, height: bottom(&frames), frames };
        }
    };

    let mut best_iter = candidates.into_iter();
    let Some(mut best) = best_iter.next() else {
        return Bento { arrangement: Arrangement::Single, frames: Vec::new(), height: 0.0 };
    };
    let mut best_cost = cost(&best.1, best.0);
    for cand in best_iter {
        let c = cost(&cand.1, cand.0);
        if c < best_cost - 1e-9 {
            best = cand;
            best_cost = c;
        }
    }
    let height = bottom(&best.1);
    Bento { arrangement: best.0, frames: best.1, height }
}

