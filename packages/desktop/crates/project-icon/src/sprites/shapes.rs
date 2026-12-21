//! The seeded sprite maps the Pixel styles draw: critters, monsters, loot and invaders.

use super::{ACCENT, BLACK, BODY, EXTRA, INK, Map, NES, SHINE, Seed, WHITE, pico, tone};
use crate::retro::srgb;
use crate::styles::{Rgb, lerp};

/// A mirrored critter on a 12×12 grid: a body, ears, antennae or a sprout, eyes, a mouth, cheeks,
/// arms and feet, all from the seed, outlined in ink.
pub(super) fn critter(k: &Seed) -> Map {
    // Half-widths from the body's top row down; every body ends on row 9.
    const BODIES: [&[i32]; 5] = [&[2, 3, 4, 4, 4, 3], &[3, 4, 4, 4, 4, 4], &[2, 3, 3, 3, 3, 3, 2], &[2, 2, 3, 4, 4, 3], &[2, 3, 4, 4, 4, 4, 3]];
    let body = BODIES[k.pick(1, BODIES.len())];
    let top = 10 - body.len() as i32;
    let width = |y: i32| body.get((y - top) as usize).copied().unwrap_or(0);
    let mut m = Map::new(12, 12);
    for y in top..10 {
        for d in 0..width(y) {
            m.pair(y, d, BODY);
        }
    }
    let w0 = body[0];
    match k.pick(2, 5) {
        0 => {
            m.pair(top - 1, w0 - 1, BODY);
            if k.coin(3) {
                m.pair(top - 2, w0 - 1, BODY);
            }
        }
        1 => {
            m.pair(top - 1, w0 - 1, BODY);
            m.pair(top - 1, (w0 - 2).max(0), BODY);
            m.pair(top - 2, w0 - 1, BODY);
        }
        2 => {
            m.pair(top - 1, 1, INK);
            m.pair(top - 2, 2, ACCENT);
        }
        3 => {
            m.set(6, top - 1, EXTRA);
            m.set(7, top - 2, EXTRA);
            m.set(5, top - 2, EXTRA);
        }
        _ => {}
    }
    let ey = top + 1;
    let room = width(ey).min(width(ey + 1));
    let ed = if room >= 4 { 1 + k.pick(4, 2) as i32 } else { 1 };
    let eyes = k.pick(5, 4);
    let wide = (ed + 1).min(room - 1);
    match eyes {
        0 => m.pair(ey, ed, INK),
        1 => {
            m.pair(ey, ed, INK);
            m.pair(ey + 1, ed, INK);
        }
        2 => {
            let ed = wide - 1;
            m.pair(ey, ed, SHINE);
            m.pair(ey, ed + 1, INK);
            m.pair(ey + 1, ed, INK);
            m.pair(ey + 1, ed + 1, INK);
        }
        _ => {
            m.pair(ey + 1, wide - 1, INK);
            m.pair(ey + 1, wide, INK);
        }
    }
    let my = ey + if matches!(eyes, 1 | 2) { 3 } else { 2 };
    if my <= 9 {
        match k.pick(6, 3) {
            0 => m.pair(my, 0, INK),
            1 => m.pair(my, 0, ACCENT),
            _ => {
                m.pair(my, 1, INK);
                if my < 9 {
                    m.pair(my + 1, 0, INK);
                }
            }
        }
    }
    if k.coin(7) {
        let cy = ey + 2;
        let cd = wide + 1;
        if m.get(5 - cd, cy) == BODY {
            m.pair(cy, cd, ACCENT);
        }
    }
    if k.coin(8) {
        let ay = top + 3;
        let w = width(ay);
        if w < 5 {
            m.pair(ay, w, BODY);
        }
    }
    let last = body[body.len() - 1];
    let feet: &[i32] = [&[2][..], &[1, 3], &[3]][k.pick(9, 3)];
    for &d in feet {
        if d < last {
            m.pair(10, d, BODY);
        }
    }
    m.outline()
}

/// A mushroom, ghost, slime or robot, in PICO-8 colours.
pub(super) fn monster(k: &Seed) -> (Map, [Rgb; 8]) {
    const MUSHROOM: [&str; 12] = [
        "............",
        "....bbbb....",
        "..bbwbbwbb..",
        ".bwwbbbbwwb.",
        ".bbbbwwbbbb.",
        ".bbbbwwbbbb.",
        "...ssssss...",
        "...skssks...",
        "...ssssss...",
        "...ssssss...",
        "....ssss....",
        "............",
    ];
    const GHOST: [&str; 12] = [
        "............",
        "....bbbb....",
        "...bbbbbb...",
        "..bbbbbbbb..",
        "..bwwbbwwb..",
        "..bkwbbkwb..",
        "..bbbbbbbb..",
        "..bbbbbbbb..",
        "..bbbbbbbb..",
        "..bbbbbbbb..",
        "..bb.bb.bb..",
        "............",
    ];
    const SLIME: [&str; 12] = [
        "............",
        "............",
        "............",
        ".....bb.....",
        "....bbbb....",
        "...bwbbbb...",
        "..bwbbbbbb..",
        "..bbkbbkbb..",
        ".bbbbbbbbbb.",
        ".bbbbbbbbdb.",
        "..bddbbddd..",
        "............",
    ];
    const ROBOT: [&str; 12] = [
        "............",
        ".....a......",
        ".....k......",
        "..bbbbbbbb..",
        "..bwwbbwwb..",
        "..bwkbbkwb..",
        "..bbbbbbbb..",
        "..bbkkkkbb..",
        "..bbbbbbbb..",
        "...dd..dd...",
        "..ddd..ddd..",
        "............",
    ];
    let kind = k.pick(20, 4);
    let mut map = Map::parse(match kind {
        0 => &MUSHROOM,
        1 => &GHOST,
        2 => &SLIME,
        _ => &ROBOT,
    });
    let body = pico(match kind {
        0 => [8, 9, 14, 12, 2][k.pick(21, 5)],
        1 => [8, 12, 14, 9, 11][k.pick(21, 5)],
        2 => [11, 12, 14, 10][k.pick(21, 4)],
        _ => [6, 12, 9][k.pick(21, 3)],
    });
    if kind == 0 {
        // Each pair of spots shows or not; the middle one always does.
        for y in 2..4 {
            for x in 0..6 {
                if map.get(x, y) == SHINE && !k.coin(22 + (y * 6 + x) as u64) {
                    map.set(x, y, BODY);
                    map.set(11 - x, y, BODY);
                }
            }
        }
    }
    if k.coin(23) {
        map = map.flip();
    }
    let ink = if k.dark { pico(0) } else { pico(1) };
    let colors = [BLACK, ink, body, pico(8), pico(7), pico(7), lerp(body, BLACK, 0.35), pico(15)];
    (map.outline(), colors)
}

/// A potion, gem, heart or sword, in NES colours.
pub(super) fn loot(k: &Seed) -> (Map, [Rgb; 8]) {
    const POTION: [&str; 12] = [
        "............",
        "....ssss....",
        ".....ll.....",
        ".....ll.....",
        "....llll....",
        "...bbbbbb...",
        "..bwbbbbbb..",
        "..bwbbbbbb..",
        "..bbbbbbdb..",
        "..bbbbbbdb..",
        "...bbbbbb...",
        "............",
    ];
    const GEM: [&str; 12] = [
        "............",
        "............",
        "............",
        "...lllbbb...",
        "..lwllbbbd..",
        ".llllbbbbdd.",
        "..llbbbbdd..",
        "...lbbbbd...",
        "....lbbd....",
        ".....bd.....",
        "............",
        "............",
    ];
    const HEART: [&str; 12] = [
        "............",
        "............",
        "..bbb..bbb..",
        ".bwwbbbbbbb.",
        ".bwbbbbbbbb.",
        ".bbbbbbbbdb.",
        "..bbbbbbdb..",
        "...bbbbbb...",
        "....bbbb....",
        ".....bb.....",
        "............",
        "............",
    ];
    const SWORD: [&str; 12] = [
        "............",
        ".........ww.",
        "........wwl.",
        ".......wwl..",
        "......wwl...",
        "..a..wwl....",
        "...awwl.....",
        "....al......",
        "...s.a......",
        "..s.........",
        ".a..........",
        "............",
    ];
    let kind = k.pick(24, 4);
    let mut map = Map::parse(match kind {
        0 => &POTION,
        1 => &GEM,
        2 => &HEART,
        _ => &SWORD,
    });
    if k.coin(25) {
        map = map.flip();
    }
    let body = tone(NES[k.pick(26, NES.len())]);
    let gold = tone((248, 184, 0));
    let (shine, light) = if kind == 3 { (srgb(252, 252, 252), srgb(188, 188, 188)) } else { (srgb(252, 252, 252), lerp(body, WHITE, 0.5)) };
    let wood = if kind == 3 { body } else { srgb(172, 124, 0) };
    let colors = [BLACK, BLACK, body, gold, shine, light, lerp(body, BLACK, 0.45), wood];
    (map.outline(), colors)
}

/// A mirrored space invader, 11×8: a core, a head, maybe antennae, shoulders and arms, two eyes
/// and seeded legs.
pub(super) fn invader(k: &Seed) -> Map {
    let mut m = Map::new(11, 8);
    for y in 2..=5 {
        for d in 0..=3 {
            m.pair(y, d, BODY);
        }
    }
    for d in 0..=1 + k.pick(10, 2) as i32 {
        m.pair(1, d, BODY);
    }
    if k.coin(11) {
        m.pair(0, 2 + k.pick(12, 2) as i32, BODY);
    }
    if k.coin(13) {
        m.pair(3, 4, BODY);
        m.pair(4, 4, BODY);
    }
    if k.coin(14) {
        let y = 2 + 2 * k.pick(15, 2) as i32;
        m.pair(y, 5, BODY);
        m.pair(y + 1, 5, BODY);
    }
    if k.coin(16) {
        for d in 1..=3 {
            if k.coin(17 + d as u64) {
                m.pair(5, d, 0);
            }
        }
    }
    m.pair(3, 1 + k.pick(18, 2) as i32, ACCENT);
    let legs: [(&[i32], &[i32]); 5] = [(&[1, 3], &[4]), (&[2, 4], &[1, 5]), (&[3], &[2, 4]), (&[1, 2, 3, 4], &[4]), (&[2], &[3])];
    let (a, b) = legs[k.pick(19, legs.len())];
    for &d in a {
        m.pair(6, d, BODY);
    }
    for &d in b {
        m.pair(7, d, BODY);
    }
    m
}
