//! Pin motion from a knock through flight, landing and reassembly.

use crate::rng::Rng;
use crate::sound::{self, Cue, Sound};

use super::machine::{self, Board, Event, PinPhase};
use super::{COLS, Pins, PointerEvent, REST_TILT, ROWS, lerp};

impl Pins {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn knock(&mut self, x: f64, y: f64, radius: f64, power: f64, carry: [f64; 2], now: f64, rng: &mut Rng, cues: &mut Vec<Sound>) {
        let mut hits = std::mem::take(&mut self.scratch);
        hits.clear();
        hits.extend(self.pins.iter().enumerate().filter(|(_, p)| (p.x - x).hypot(p.y - y) <= radius).map(|(i, _)| i));
        for &i in &hits {
            if self.pins[i].phase == PinPhase::Rest {
                self.unstack(i, rng);
            }
        }
        for &i in &hits {
            let p = &mut self.pins[i];
            let (dx, dy) = (p.x - x, p.y - y);
            let dist = match dx.hypot(dy) { 0.0 => 1.0, d => d };
            let f = 1.0 - dist / radius;
            let home = p.phase == PinPhase::Home;
            p.phase = PinPhase::Air;
            p.e = 1.0;
            p.vx = (if home { 0.0 } else { p.vx * 0.3 }) + (dx / dist) * power * f + carry[0] + (rng.next() - 0.5) * 60.0;
            p.vy = (if home { 0.0 } else { p.vy.min(0.0) * 0.3 }) + (dy / dist) * power * f + carry[1] - (if home { 220.0 } else { 420.0 }) - 380.0 * f;
            p.spin += (rng.next() - 0.5) * 18.0;
            p.pop = 0.35 + 0.65 * f;
            p.pop_at = now;
        }
        let any = !hits.is_empty();
        self.scratch = hits;
        if !any {
            return;
        }
        self.board = machine::step(self.board, Event::Knocked { now });
        self.set_region(true);
        cues.extend(sound::ask(Cue::Knock { x, width: self.view.w }, now));
    }

    /// Hitting a piled pin topples everything stacked above it.
    fn unstack(&mut self, i: usize, rng: &mut Rng) {
        let (top, bucket, level) = (self.pins[i].on_composer, self.pins[i].bucket, self.pins[i].level);
        for o in &mut self.pins {
            if o.phase != PinPhase::Rest || o.on_composer != top || o.bucket != bucket || o.level < level {
                continue;
            }
            o.phase = PinPhase::Air;
            o.vx = (rng.next() - 0.5) * 120.0;
            o.vy = -80.0 - rng.next() * 120.0;
            o.spin += (rng.next() - 0.5) * 6.0;
        }
        let heights = if top { &mut self.piles_top } else { &mut self.piles_floor };
        heights[bucket] = heights[bucket].min(level);
    }

    /// Piled pins sit above the composer's edge by their extrusion depth, so their sides don't
    /// tuck behind it.
    fn composer_surface(&self) -> f64 {
        self.view.composer.map_or(f64::INFINITY, |c| c[2] - self.view.depth * REST_TILT[1])
    }

    fn on_composer(&self, bucket: usize) -> bool {
        let x = (bucket as f64 + 0.5) * self.view.pitch;
        self.view.composer.is_some_and(|c| x > c[0] + 2.0 && x < c[1] - 2.0)
    }

    fn settle(&mut self, i: usize, start: usize, top: bool, rng: &mut Rng) {
        let len = if top { self.piles_top.len() } else { self.piles_floor.len() };
        let height = |s: &Pins, n: usize| if top { s.piles_top[n] } else { s.piles_floor[n] };
        let mut b = start;
        for _ in 0..14 {
            let mut options = [0usize; 2];
            let mut n = 0;
            for o in [b.wrapping_sub(1), b + 1] {
                if o < len && (if top && !self.on_composer(o) { height(self, b) > 0 } else { height(self, o) < height(self, b) }) {
                    options[n] = o;
                    n += 1;
                }
            }
            if n == 0 {
                continue;
            }
            b = options[(rng.next() * n as f64).floor() as usize];
        }
        let pitch = self.view.pitch;
        if top && !self.on_composer(b) {
            let p = &mut self.pins[i];
            p.x = (b as f64 + 0.5) * pitch;
            p.vx = if b < start { -1.0 } else { 1.0 } * 90.0;
            p.vy = 0.0;
            return;
        }
        let surface = if top { self.composer_surface() } else { self.view.h };
        let heights = if top { &mut self.piles_top } else { &mut self.piles_floor };
        let p = &mut self.pins[i];
        p.phase = PinPhase::Rest;
        p.bucket = b;
        p.on_composer = top;
        p.level = heights[b];
        p.x = (b as f64 + 0.5) * pitch;
        p.y = surface - f64::from(heights[b]) * pitch - pitch / 2.0;
        heights[b] += 1;
    }

    fn clear_piles(&mut self) {
        self.piles_top.fill(0);
        self.piles_floor.fill(0);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn return_pins(
        &mut self,
        now: f64,
        rng: &mut Rng,
        keep: impl Fn(PinPhase) -> bool,
        col_span: f64,
        jitter: f64,
        (dur_base, dur_rand): (f64, f64),
        (lift_base, lift_rand): (f64, f64),
    ) {
        self.clear_piles();
        for p in &mut self.pins {
            if !keep(p.phase) {
                continue;
            }
            p.phase = PinPhase::Return;
            (p.x0, p.y0, p.rot0) = (p.x, p.y, p.rot);
            let jit = if jitter > 0.0 { rng.next() * jitter } else { 0.0 };
            p.t0 = now + (f64::from(p.c) / COLS) * col_span + jit;
            p.duration = dur_base + rng.next() * dur_rand;
            p.lift = lift_base + rng.next() * lift_rand;
        }
    }

    fn reassemble(&mut self, now: f64, rng: &mut Rng) {
        self.return_pins(now, rng, |ph| matches!(ph, PinPhase::Air | PinPhase::Rest), 0.6, 0.1, (0.5, 0.25), (30.0, 70.0));
        self.board = machine::step(self.board, Event::Knocked { now });
    }

    /// One frame of motion (`step`), when not still.
    pub fn step(&mut self, now: f64, dt: f64, rng: &mut Rng, cues: &mut Vec<Sound>) {
        if self.still {
            return;
        }
        let active = self.pointer.step(PointerEvent::Step { dt });
        let v = self.view;
        let cx = v.x0 + (COLS * v.pitch) / 2.0;
        let cy = v.y0 + (ROWS * v.pitch) / 2.0;
        // In a game the board leans only slightly after the ball, so the bricks stay readable.
        let game = machine::accepts_game_input(self.board);
        let lean = if game { 0.12 } else { 0.6 };
        let (tx, ty) = match active {
            Some((px, py, _, _)) => {
                let aim_x = (((cx - px) / (v.w * 0.5)) * 1.4).clamp(-1.0, 1.0);
                let aim_y = (((cy - py) / (v.h * 0.5)) * 1.4).clamp(-1.0, 1.0);
                (lerp(REST_TILT[0], aim_x, lean), lerp(REST_TILT[1], aim_y, lean))
            }
            None => (REST_TILT[0], REST_TILT[1]),
        };
        let ease = 1.0 - (-dt * 4.0).exp();
        self.tilt[0] += (tx - self.tilt[0]) * ease;
        self.tilt[1] += (ty - self.tilt[1]) * ease;
        // A held button keeps knocking along the drag path, spaced so it reads as a trail.
        if let Some((px, py, pvx, pvy)) = active
            && machine::drag_knock_due(self.board, px, py, v.pitch)
        {
            self.board = machine::step(self.board, Event::PointerDragged { x: px, y: py });
            self.knock(px, py, 16.0, 260.0, [pvx * 0.25, pvy * 0.25], now, rng, cues);
        }
        let cell = v.pitch;
        let (mut air, mut loose) = (0usize, 0usize);
        let sink = if game { 36.0 } else { 55.0 };
        let (pvx, pvy) = active.map_or((0.0, 0.0), |(_, _, vx, vy)| (vx, vy));
        let mut activity = (tx - self.tilt[0]).abs() + (ty - self.tilt[1]).abs() + (pvx.abs() + pvy.abs()) / 1000.0;
        let closing = matches!(self.board, Board::Closing { .. });
        for i in 0..self.pins.len() {
            let p = &mut self.pins[i];
            if p.phase == PinPhase::Out {
                continue;
            }
            p.e *= (-dt * 1.8).exp();
            if p.pop != 0.0 && now - p.pop_at > 1.5 {
                p.pop = 0.0;
            }
            match p.phase {
                PinPhase::Home => {
                    let dist = active.map_or(f64::INFINITY, |(px, py, _, _)| (p.hx - px).hypot(p.hy - py));
                    let f = if dist < sink { 1.0 - dist / sink } else { 0.0 };
                    let target = f * f * 0.9;
                    p.zv += ((target - p.z) * 260.0 - p.zv * 14.0) * dt;
                    p.z = (p.z + p.zv * dt).clamp(-0.8, 1.0);
                    activity = activity.max((p.zv.abs() * 0.1 + (target - p.z).abs()).max(p.e * 0.05));
                    continue;
                }
                PinPhase::Rest => {
                    loose += 1;
                    p.rot = wrap_quarter(p.rot) * (-dt * 14.0).exp();
                    continue;
                }
                PinPhase::Return => {
                    let k = (now - p.t0) / p.duration;
                    if k < 0.0 {
                        continue;
                    }
                    if k >= 1.0 {
                        // Pins packing into the closing lodger land softer than ones reassembling the wordmark.
                        p.phase = PinPhase::Home;
                        p.x = p.hx;
                        p.y = p.hy;
                        p.vx = 0.0;
                        p.vy = 0.0;
                        p.rot = 0.0;
                        p.spin = 0.0;
                        p.pop = 0.0;
                        p.e = if closing { 0.5 } else { 0.9 };
                        p.z = if closing { -0.2 } else { -0.8 };
                        p.zv = 0.0;
                        cues.extend(sound::ask(Cue::Slot { column: f64::from(p.c), columns: COLS, x: p.hx, width: v.w }, now));
                        continue;
                    }
                    let rem = 1.0 - k;
                    let e = 1.0 - rem * rem * rem;
                    p.x = lerp(p.x0, p.hx, e);
                    p.y = lerp(p.y0, p.hy, e) - (k * std::f64::consts::PI).sin() * p.lift;
                    p.rot = lerp(wrap_quarter(p.rot0), 0.0, e);
                    continue;
                }
                PinPhase::Air | PinPhase::Out => {}
            }
            air += 1;
            loose += 1;
            p.vy += 2400.0 * dt;
            p.x += p.vx * dt;
            p.y += p.vy * dt;
            p.rot += p.spin * dt;
            if p.x < cell {
                p.x = cell;
                p.vx = p.vx.abs() * 0.5;
            }
            if p.x > v.w - cell {
                p.x = v.w - cell;
                p.vx = -p.vx.abs() * 0.5;
            }
            if game {
                if p.y > v.h + cell * 4.0 {
                    p.phase = PinPhase::Out;
                }
                continue;
            }
            if p.vy <= 0.0 || Self::pop_of(p, now) >= 0.1 {
                continue;
            }
            let (x, y, vy) = (p.x, p.y, p.vy);
            let bucket = ((x / cell).floor().max(0.0) as usize).min(self.piles_top.len().saturating_sub(1));
            let top_surface = self.composer_surface() - f64::from(self.piles_top[bucket]) * cell;
            let top = self.on_composer(bucket) && y - vy * dt + cell / 2.0 <= top_surface + 1.0;
            let surface = if top { top_surface } else { v.h - f64::from(self.piles_floor[bucket]) * cell };
            if y + cell / 2.0 < surface {
                continue;
            }
            if vy <= 260.0 {
                self.settle(i, bucket, top, rng);
                continue;
            }
            let p = &mut self.pins[i];
            p.y = surface - cell / 2.0;
            cues.extend(sound::ask(Cue::Bounce { x: p.x, width: v.w, speed: p.vy }, now));
            p.vy = -p.vy * 0.34;
            p.vx *= 0.55;
            p.spin = -p.spin * 0.5 + (rng.next() - 0.5) * 4.0;
        }
        self.view.activity = activity;
        if machine::should_reassemble(self.board, air, loose, now) {
            self.reassemble(now, rng);
        }
        if self.view.region.full && machine::home_count(&self.pins) == self.pins.len() {
            self.set_region(false);
        }
    }
}

/// JavaScript's `%` keeps the dividend's sign, as Rust's does.
fn wrap_quarter(a: f64) -> f64 {
    let q = std::f64::consts::FRAC_PI_2;
    let m = (((a + q / 2.0) % q) + q) % q;
    m - q / 2.0
}
