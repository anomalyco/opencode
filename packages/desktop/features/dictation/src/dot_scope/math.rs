//! Pure-math helpers for [`super::Scope`]: Hex's adaptive `AutoLevel`, exact analytical damped
//! harmonic oscillator (`spring.rs`), `Juice::Coalesce` wake bloom (`juice.rs`), and scalar curves.

use std::f32::consts::{PI, TAU};

pub(super) const WIPE: f32 = 0.3;
const WAKE_PERSISTENCE: f32 = 0.065;
const CRITICAL_DAMPING_TOL: f32 = 1e-4;

// Adaptive `AutoLevel` constants from Hex `dot_scope.rs`.
const AUTO_MIN_SPAN: f32 = 16.0;
const AUTO_RANGE: f32 = 24.0;
const AUTO_ROOM_MARGIN: f32 = 5.0;
const AUTO_ATTACK: f32 = 0.04;
const AUTO_RELEASE: f32 = 3.0;
const AUTO_NOISE_FLOOR: f32 = -60.0;
const ROOM_FALL: f32 = 0.3;
const ROOM_RISE: f32 = 6.0;

/// Adaptive dBFS normalizer tracking room noise floor and recent speech peak.
#[derive(Clone, Copy)]
pub(crate) struct AutoLevel {
    peak: f32,
    room: f32,
}

impl Default for AutoLevel {
    fn default() -> Self {
        Self { peak: -30.0, room: -55.0 }
    }
}

impl AutoLevel {
    pub(crate) fn step(&mut self, db: f32, dt: f32) -> f32 {
        let cdb = db.max(-120.0);
        let h = dt.clamp(0.0001, 0.1);
        let r_tc = if cdb < self.room { ROOM_FALL } else { ROOM_RISE };
        self.room += (cdb - self.room) * (1.0 - (-h / r_tc).exp());
        let lowest = self.room.max(AUTO_NOISE_FLOOR) + AUTO_MIN_SPAN;
        if cdb > self.peak {
            self.peak += (cdb - self.peak) * (1.0 - (-h / AUTO_ATTACK).exp());
        } else {
            self.peak += (lowest - self.peak) * (1.0 - (-h / AUTO_RELEASE).exp());
        }
        self.peak = self.peak.max(lowest);
        let floor_m = self.room.max(AUTO_NOISE_FLOOR) + AUTO_ROOM_MARGIN;
        let low = floor_m.max(self.peak - AUTO_RANGE);
        ((cdb - low) / (self.peak - low).max(1.0)).clamp(0.0, 1.0)
    }
}

/// Natural multi-syllable speech envelope (dBFS) for the in-process fake Hex (storybook/fixtures).
pub(crate) fn demo_loudness(time: f32) -> f32 {
    const PHRASE: f32 = 2.4;
    const SPOKEN: f32 = 1.7;
    let phrase = (time / PHRASE).floor();
    let t = time - phrase * PHRASE;
    if t > SPOKEN {
        return -57.0;
    }
    let shape = (PI * t / SPOKEN).sin().max(0.0).powf(0.4);
    let rate = TAU * (4.3 + 0.6 * (phrase * 1.7).sin());
    let syllable = 0.5 + 0.5 * (rate * t + phrase).sin();
    let stress = 0.75 + 0.25 * (TAU * 1.1 * t + 2.0 * phrase).sin();
    let level = (0.08 + 0.82 * shape * syllable.powf(1.6) * stress).clamp(0.0, 1.0);
    -58.0 + 34.0 * level
}

/// Duration + bounce, SwiftUI mapping (`ω = 2π / duration`, `ζ = 1 − bounce`).
#[derive(Clone, Copy)]
pub(super) struct Spec {
    duration: f32,
    bounce: f32,
}

impl Spec {
    pub(super) const fn new(duration: f32, bounce: f32) -> Self {
        Self { duration, bounce }
    }

    fn omega(self) -> f32 {
        TAU / self.duration.max(0.01)
    }

    fn zeta(self) -> f32 {
        if self.bounce >= 0.0 {
            (1.0 - self.bounce).max(0.0)
        } else {
            1.0 / (1.0 + self.bounce).max(0.01)
        }
    }
}

pub(super) const MORPH: Spec = Spec::new(0.30, 0.15);
pub(super) const FADE: Spec = Spec::new(0.30, 0.0);
pub(super) const REDUCED_FADE: Spec = Spec::new(0.16, 0.0);

/// Exact analytical damped harmonic oscillator (frame-rate independent, unconditionally stable).
#[derive(Clone, Copy)]
pub(super) struct Osc {
    pub(super) x: f32,
    v: f32,
    pub(super) target: f32,
}

impl Osc {
    pub(super) const fn at(x: f32) -> Self {
        Self { x, v: 0.0, target: x }
    }

    pub(super) fn jump(&mut self, x: f32) {
        self.x = x;
        self.v = 0.0;
        self.target = x;
    }

    pub(super) fn step_to(&mut self, target: f32, spec: Spec, dt: f32) {
        self.target = target;
        if dt <= 0.0 || !dt.is_finite() {
            return;
        }
        let omega = spec.omega();
        let zeta = spec.zeta();
        let x0 = self.x - self.target;
        let v0 = self.v;
        if zeta < 1.0 - CRITICAL_DAMPING_TOL {
            let decay = zeta * omega;
            let omega_d = omega * (1.0 - zeta * zeta).sqrt();
            let exp = (-decay * dt).exp();
            let (sin, cos) = (omega_d * dt).sin_cos();
            let s = sin / omega_d;
            self.x = self.target + exp * (x0 * (cos + decay * s) + v0 * s);
            self.v = exp * (-x0 * omega * omega * s + v0 * (cos - decay * s));
        } else if zeta > 1.0 + CRITICAL_DAMPING_TOL {
            let root = (zeta * zeta - 1.0).sqrt();
            let sum = zeta + root;
            let slow = -omega / sum;
            let fast = -omega * sum;
            let denom = slow - fast;
            let se = (slow * dt).exp();
            let fe = (fast * dt).exp();
            self.x = self.target + ((-fast * se + slow * fe) * x0 + (se - fe) * v0) / denom;
            self.v = (slow * fast * (fe - se) * x0 + (slow * se - fast * fe) * v0) / denom;
        } else {
            let exp = (-omega * dt).exp();
            let c = v0 + omega * x0;
            self.x = self.target + (x0 + c * dt) * exp;
            self.v = (v0 - omega * c * dt) * exp;
        }
    }
}

/// `Juice::Coalesce` (`hex/src/rune_hud/dot_scope/juice.rs`): a seed lights in the middle and a
/// bright front blooms outward on a critically damped curve, revealing the live trace behind it.
pub(super) fn coalesce_draw(glyph: &mut [f32], dots: &mut [[f32; 2]], columns: usize, rows: usize, span: f32, t: f32, hb: f32) {
    const SUB: usize = 4;
    let keep = (-hb / WAKE_PERSISTENCE).exp();
    let mid_x = (columns as f32 - 1.0) * 0.5;
    let mid_y = (rows as f32 - 1.0) * 0.5;
    for j in 0..rows {
        let v = j as f32 - mid_y;
        for i in 0..columns {
            let u = i as f32 - mid_x;
            let n = j * columns + i;
            let (now_keep, mut excite) = coalesce_look(u, v, t, span);
            for k in 1..SUB {
                let back = hb * k as f32 / SUB as f32;
                let (_, then_light) = coalesce_look(u, v, t - back, span);
                excite = excite.max((-back / WAKE_PERSISTENCE).exp() * then_light);
            }
            let glow = (glyph[n] * keep).max(excite);
            glyph[n] = glow;
            let [power, fresh] = dots[n];
            let voice = (power * now_keep).min(1.0);
            let total = 1.0 - (1.0 - glow.min(1.0)) * (1.0 - voice);
            let out_fresh = (excite + voice * fresh) / (glow + voice + 1e-4);
            dots[n] = [total.clamp(0.0, 1.0), out_fresh.clamp(0.0, 1.0)];
        }
    }
}

pub(super) fn coalesce_front(e: f32, span: f32) -> f32 {
    (span + 3.0) * settle(e, 0.065)
}

fn coalesce_look(u: f32, v: f32, e: f32, span: f32) -> (f32, f32) {
    let front = coalesce_front(e, span);
    // Keep the bloom sleek and vertically focused so it reads as a bright horizontal ignition
    // expanding into the braid rather than a tall, flat lozenge.
    let r = u.hypot(3.4 * v);
    let v_env = bump(v, 2.0);
    let seed = bump(r, 0.95) * smoothstep(0.0, 0.015, e) * (-e.max(0.0) / 0.075).exp();
    let bead = bump(r - front, 0.95) * (1.0 - smoothstep(0.22, 0.38, e)) * v_env;
    (smoothstep(front + 0.4, front - 2.6, r), seed.max(bead))
}

/// Critically damped 0 → 1 step with time constant `tau`.
pub(super) fn settle(t: f32, tau: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let k = t / tau;
    1.0 - (1.0 + k) * (-k).exp()
}

/// Cubic Hermite from `start` moving at `speed` to rest at `end` over [`WIPE`].
pub(super) fn hermite(start: f32, speed: f32, end: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * start
        + (t3 - 2.0 * t2 + t) * WIPE * speed
        + (3.0 * t2 - 2.0 * t3) * end
}

pub(super) fn rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - hx + r;
    let qy = py.abs() - hy + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

pub(super) fn bump(d: f32, w: f32) -> f32 {
    let r = d / w;
    (-r * r).exp()
}

pub(super) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub(crate) fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}