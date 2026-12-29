//! Zero-dependency port of Hex's 240 Hz braided dual-trace `DotScope` simulation
//! (`hex/src/rune_hud/{dot_scope.rs, dot_scope/scope.rs, dot_scope/juice.rs, spring.rs}`) and
//! `rune_hud.wgsl`'s `dots_only` per-dot shading, rendered in OpenCode's monochrome `Pal` tokens.
//!
//! Includes `Juice::Coalesce` (center-out phosphor seed & bloom on start), 3× sub-column polyline
//! sampling with CRT slope brightness, two-stage phosphor persistence, `Processing::Flow` (turning
//! braid with luminous bands gliding left-to-right), and the center-out `Done` Hermite wipe.

mod math;

use std::f32::consts::TAU;

use rune::Shape;

use crate::meter::MeterColors;
pub(crate) use math::{AutoLevel, demo_loudness, smoothstep};
use math::{FADE, MORPH, Osc, REDUCED_FADE, WIPE, bump, coalesce_draw, coalesce_front, hermite, lerp, rounded_box, settle};

const STEP: f32 = 1.0 / 240.0;
const HISTORY: usize = 512;
const SAMPLES_PER_COLUMN: usize = 3;
const SPEEDS: [f32; 4] = [0.8, 1.25, 1.85, 2.6];
const BASE: [f32; 4] = [0.55, 0.42, 0.3, 0.2];
const SPATIAL: [f32; 4] = [1.4, 2.4, 3.8, 5.6];
const START_WIDTH: f32 = 30.0;
const WAKE_SECS: f32 = 0.7;
const PHOSPHOR_HEAD: f32 = 0.15;
const BREATH_PERIOD: f32 = 5.5;
const WORK_HELIX: f32 = 2.6;
const FLOW_SPACING: f32 = 0.98;
const CARRIER_REST: f32 = 0.14;
/// Discrete lattice sizing presets so window resizes never reallocate per pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScopeKind {
    /// Inline `100×28` toolbar button (`66×20` canvas).
    #[default]
    Inline,
    /// Full-composer takeover on wide composers (`184×26` canvas, `67×9` at `2.6 pt` pitch).
    TakeoverWide,
    /// Full-composer takeover on narrow composers (`120×26` canvas, Hex's exact `43×9` at `2.6 pt`).
    TakeoverNarrow,
}

impl ScopeKind {
    pub(crate) const fn size(self) -> (f32, f32) {
        let c = self.config();
        (c.width, c.height)
    }

    const fn config(self) -> Config {
        match self {
            Self::Inline => Config {
                columns: 29,
                rows: 9,
                spacing: 2.15,
                width: 66.0,
                processing_width: 56.0,
                height: 20.0,
                helix_cycles: 1.45,
                history_speed: 130.0,
                phosphor: 0.24,
                end_inset: 1.0,
                end_feather: 11.5,
                halo: 0.14,
            },
            Self::TakeoverWide => Config {
                columns: 85,
                rows: 9,
                spacing: 2.65,
                width: 232.0,
                processing_width: 184.0,
                height: 26.0,
                helix_cycles: 2.6,
                history_speed: 175.0,
                phosphor: 0.50,
                end_inset: 2.0,
                end_feather: 34.0,
                halo: 0.34,
            },
            Self::TakeoverNarrow => Config {
                columns: 43,
                rows: 9,
                spacing: 2.6,
                width: 120.0,
                processing_width: 98.0,
                height: 26.0,
                helix_cycles: 1.6,
                history_speed: 150.0,
                phosphor: 0.48,
                end_inset: 2.0,
                end_feather: 22.0,
                halo: 0.34,
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Config {
    columns: usize,
    rows: usize,
    spacing: f32,
    width: f32,
    processing_width: f32,
    height: f32,
    helix_cycles: f32,
    history_speed: f32,
    phosphor: f32,
    end_inset: f32,
    end_feather: f32,
    /// Off-beam exponential skirt weight (Hex stock is `0.5`; slightly tighter keeps monochrome
    /// `dots_only` loops open without the additive glass-plate glow pass).
    halo: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Recording,
    Processing,
    #[allow(dead_code)]
    Done,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    pub(crate) stage: Stage,
    pub(crate) visible: bool,
    /// Microphone loudness in dBFS, or `None` before the first `/levels` sample arrives.
    pub(crate) loudness: Option<f32>,
    pub(crate) reduce_motion: bool,
}

#[derive(Clone, Copy, Default)]
struct Voice {
    level: f32,
    reservoir: f32,
    energy: f32,
    band: f32,
}

impl Voice {
    fn step(&mut self, raw: f32, h: f32) {
        let tc = if raw > self.level { 0.035 } else { 0.095 };
        self.level += (raw - self.level) * (1.0 - (-h / tc).exp());
        self.reservoir = (self.reservoir + (1.75 * self.level * self.level - self.reservoir / 1.8) * h).max(0.0);
        self.energy = 1.0 - (-self.reservoir * 1.45).exp();
        let btc = if raw > self.band { 0.025 } else { 0.14 };
        self.band += (raw - self.band) * (1.0 - (-h / btc).exp());
    }
}

struct Trace {
    envelope: f32,
    amplitude: f32,
    amplitude_velocity: f32,
    phases: [f32; 4],
    history: Vec<f32>,
    head: usize,
}

impl Trace {
    fn new(phases: [f32; 4]) -> Self {
        Self {
            envelope: 0.0,
            amplitude: 0.0,
            amplitude_velocity: 0.0,
            phases,
            history: vec![0.0; HISTORY * 5],
            head: 0,
        }
    }

    fn tick(&mut self, voice: &Voice, live: f32, speed: f32, h: f32) {
        const RESPONSE_HZ: f32 = 6.5;
        const RELEASE_S: f32 = 0.15;
        let tc = if voice.level > self.envelope { 0.022 } else { RELEASE_S };
        self.envelope += (voice.level - self.envelope) * (1.0 - (-h / tc).exp());
        let (w, z) = (TAU * RESPONSE_HZ, 0.52);
        self.amplitude_velocity +=
            (-w * w * (self.amplitude - self.envelope) - 2.0 * z * w * self.amplitude_velocity) * h;
        self.amplitude += self.amplitude_velocity * h;
        let go = 0.6 + 1.1 * (self.envelope * 1.6).min(1.0);
        for (phase, speed_hz) in self.phases.iter_mut().zip(SPEEDS) {
            *phase = (*phase + h * TAU * speed_hz * go * speed) % TAU;
        }
        let emphasis = 0.35 + 0.65 * (voice.band / (voice.band + 0.06)).min(2.0);
        let offset = self.head * 5;
        let amplitude = self.amplitude.max(0.0) * live;
        self.history[offset] = amplitude;
        for (c, base) in BASE.into_iter().enumerate() {
            self.history[offset + 1 + c] = amplitude * base * emphasis;
        }
        self.head = (self.head + 1) % HISTORY;
    }

    fn past(&self, delay: f32, channel: usize) -> f32 {
        let d = (delay / STEP).clamp(0.0, (HISTORY - 2) as f32);
        let i = d.floor() as usize;
        let k = d - i as f32;
        let a = (self.head + 2 * HISTORY - 1 - i) % HISTORY;
        let b = (a + HISTORY - 1) % HISTORY;
        self.history[a * 5 + channel] * (1.0 - k) + self.history[b * 5 + channel] * k
    }
}

#[derive(Clone, Copy)]
enum Envelope {
    Open,
    /// `Processing::Flow`: luminous bands travel left-to-right through the turning braid.
    Flow { offset: f32, spacing: f32, head: f32, swell: f32 },
    /// `Stage::Done`: a front clears the field from the middle out as it collapses.
    Clear { front: f32, head: f32, offset: f32, spacing: f32, glow: f32, swell: f32 },
}

struct Scan {
    helix: f32,
    decay: f32,
    tail: f32,
    grid: f32,
    envelope: Envelope,
}

impl Scan {
    fn at(&self, x: f32) -> (f32, f32, f32) {
        match self.envelope {
            Envelope::Open => (1.0, 1.0, 0.0),
            Envelope::Flow { offset, spacing, head, swell } => {
                let light = flow_light(x, offset, spacing);
                (1.0, 1.0 + head * light, swell * light)
            }
            Envelope::Clear { front, head, offset, spacing, glow, swell } => {
                let d = x.abs();
                let keep = smoothstep(front - 12.0, front - 2.0, d);
                let light = flow_light(x, offset, spacing);
                (keep, keep * (1.0 + glow * light) + head * bump(d - front, 6.0), keep * swell * light)
            }
        }
    }
}

/// Asymmetric forward-traveling luminous band (crisp leading crest, longer trailing tail) so even
/// a single frame reads as left-to-right processing rather than a symmetric pair of end flares.
fn flow_light(x: f32, offset: f32, spacing: f32) -> f32 {
    let d = (x - offset + spacing * 0.5).rem_euclid(spacing) - spacing * 0.5;
    let w = if d > 0.0 { (spacing * 0.065).max(5.0) } else { (spacing * 0.14).max(11.0) };
    bump(d, w)
}

/// Hex's 240 Hz braided dual-trace dot-scope simulation.
pub(crate) struct Scope {
    kind: ScopeKind,
    cfg: Config,
    stage: Stage,
    elapsed: f32,
    speed_at_done: f32,
    flow_offset: f32,
    flow_turn: f32,
    auto: AutoLevel,
    voices: [Voice; 2],
    traces: [Trace; 2],
    live: f32,
    carrier: f32,
    time: f32,
    steps: u64,
    pending: f32,
    reduce_motion: bool,
    columns: usize,
    rows: usize,
    head: [Vec<f32>; 2],
    tail: [Vec<f32>; 2],
    dots: Vec<[f32; 2]>,
    ys: [Vec<f32>; 2],
    brightness: [Vec<f32>; 2],
    glyph: Vec<f32>,
    grid: f32,
    width: Osc,
    opacity: Osc,
}

impl Scope {
    pub(crate) fn new(kind: ScopeKind, reduce_motion: bool) -> Self {
        let cfg = kind.config();
        let mut scope = Self {
            kind,
            cfg,
            stage: Stage::Recording,
            elapsed: 0.0,
            speed_at_done: 0.0,
            flow_offset: 0.0,
            flow_turn: 0.0,
            auto: AutoLevel::default(),
            voices: [Voice::default(); 2],
            traces: [Trace::new([0.1, 1.7, 3.3, 4.6]), Trace::new([2.4, 0.6, 5.1, 1.9])],
            live: 0.0,
            carrier: 0.0,
            time: 0.0,
            steps: 0,
            pending: 0.0,
            reduce_motion,
            columns: 0,
            rows: 0,
            head: [Vec::new(), Vec::new()],
            tail: [Vec::new(), Vec::new()],
            dots: Vec::new(),
            ys: [Vec::new(), Vec::new()],
            brightness: [Vec::new(), Vec::new()],
            glyph: Vec::new(),
            grid: 0.0,
            width: Osc::at(if reduce_motion { cfg.width } else { START_WIDTH.min(cfg.width) }),
            // `Juice::Coalesce` blooms the field from a dark center seed, so start opacity at 1.0
            // and keep the spring for `Done` fade-out.
            opacity: Osc::at(1.0),
        };
        scope.resize();
        scope.beam(STEP * 2.0);
        scope
    }

    pub(crate) fn set_kind(&mut self, kind: ScopeKind) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.cfg = kind.config();
        self.width.jump(match self.stage {
            Stage::Recording => self.cfg.width,
            Stage::Processing | Stage::Done => self.cfg.processing_width,
        });
        self.resize();
        self.beam(0.0);
    }

    pub(crate) fn is_lively(&self) -> bool {
        self.stage == Stage::Processing
            || (self.stage == Stage::Recording && self.elapsed <= WAKE_SECS)
            || (self.stage == Stage::Done && !self.settled())
            || self.voices[0].level > 0.025
    }

    /// Whether the scope has faded out after being hidden (`Stage::Done`).
    pub(crate) fn settled(&self) -> bool {
        self.opacity.target == 0.0 && self.opacity.x < 0.002
    }

    fn resize(&mut self) {
        let (columns, rows) = (self.cfg.columns, self.cfg.rows);
        if columns == self.columns && rows == self.rows {
            return;
        }
        let (was_c, was_r) = (self.columns as isize, self.rows as isize);
        let across = (columns as isize - was_c).div_euclid(2);
        let down = (rows as isize - was_r).div_euclid(2);
        let count = columns * rows;
        let kept = |old: &[f32]| {
            let mut out = vec![0.0; count];
            for (n, val) in out.iter_mut().enumerate() {
                let i = (n % columns) as isize - across;
                let j = (n / columns) as isize - down;
                if (0..was_c).contains(&i) && (0..was_r).contains(&j) {
                    *val = old[(j * was_c + i) as usize];
                }
            }
            out
        };
        self.head = [kept(&self.head[0]), kept(&self.head[1])];
        self.tail = [kept(&self.tail[0]), kept(&self.tail[1])];
        let mut dots = vec![[0.0; 2]; count];
        for (n, val) in dots.iter_mut().enumerate() {
            let i = (n % columns) as isize - across;
            let j = (n / columns) as isize - down;
            if (0..was_c).contains(&i) && (0..was_r).contains(&j) {
                *val = self.dots[(j * was_c + i) as usize];
            }
        }
        self.dots = dots;
        self.glyph = vec![0.0; count];
        let samples = (columns - 1) * SAMPLES_PER_COLUMN + 1;
        self.ys = [vec![0.0; samples], vec![0.0; samples]];
        self.brightness = [vec![0.0; samples], vec![0.0; samples]];
        self.columns = columns;
        self.rows = rows;
    }

    /// Advances the simulation by `dt` seconds in fixed 240 Hz steps.
    pub(crate) fn advance(&mut self, dt: f32, frame: Frame) {
        if frame.stage != self.stage {
            if frame.stage == Stage::Done {
                self.speed_at_done = 1.5 * self.pulse_speed();
            }
            if frame.stage == Stage::Processing {
                self.flow_offset = -self.cfg.processing_width * 0.35;
            }
            self.stage = frame.stage;
            self.elapsed = 0.0;
        }
        self.reduce_motion = frame.reduce_motion;
        self.pending += dt.clamp(0.0, 0.25);
        while self.pending >= STEP {
            self.pending -= STEP;
            self.step(frame);
        }
    }

    fn step(&mut self, frame: Frame) {
        let h = STEP;
        let recording = self.stage == Stage::Recording && frame.visible;
        let level = if recording {
            frame.loudness.map_or(0.0, |db| self.auto.step(db, h))
        } else {
            0.0
        };
        self.voices[0].step(level, h);
        self.voices[1].step(level * 0.85, h);
        let live_target = if recording { 1.0 } else { 0.0 };
        self.live += (live_target - self.live) * (1.0 - (-h / 0.55).exp());
        let speed = if frame.reduce_motion { 0.0 } else { 1.0 };
        for (trace, voice) in self.traces.iter_mut().zip(&self.voices) {
            trace.tick(voice, self.live, speed, h);
        }
        let energy = self.voices[0].energy.max(self.voices[1].energy);
        let working = matches!(self.stage, Stage::Processing | Stage::Done);
        self.flow_turn += (if working { 1.0 } else { 0.0 } - self.flow_turn) * (1.0 - (-h / 0.25).exp());
        if working {
            self.flow_offset += self.flow_speed() * h;
        }
        let rest = CARRIER_REST + 0.22 * energy;
        let turn = rest + (self.flow_turn_hz() - rest) * self.flow_turn;
        self.carrier = (self.carrier + h * TAU * turn * speed) % TAU;

        let target_w = match self.stage {
            Stage::Recording => self.cfg.width,
            Stage::Processing | Stage::Done => self.cfg.processing_width,
        };
        let shown = if frame.visible { 1.0 } else { 0.0 };
        if frame.reduce_motion {
            self.width.jump(target_w);
            self.opacity.step_to(shown, REDUCED_FADE, h);
        } else {
            self.width.step_to(target_w, MORPH, h);
            self.opacity.step_to(shown, FADE, h);
        }

        self.elapsed += h;
        self.time += h;
        self.steps += 1;
        if self.steps.is_multiple_of(2) {
            self.beam(2.0 * h);
        }
    }

    fn work_period(&self) -> f32 {
        const SHIMMER_PASS: f32 = 0.55;
        2.0 * SHIMMER_PASS
    }

    fn flow_spacing(&self) -> f32 {
        FLOW_SPACING * self.cfg.processing_width
    }

    fn flow_speed(&self) -> f32 {
        self.flow_spacing() / self.work_period()
    }

    fn flow_turn_hz(&self) -> f32 {
        self.flow_speed() * self.cfg.helix_cycles / self.width.x.max(1.0)
    }

    fn pulse_speed(&self) -> f32 {
        (self.cfg.processing_width * 0.5 + 12.0) / (1.4 * self.work_period())
    }

    fn scan(&self, width: f32) -> Scan {
        let e = self.elapsed;
        if self.reduce_motion {
            return Scan { helix: 1.0, decay: 1.0, tail: 1.0, grid: 1.0, envelope: Envelope::Open };
        }
        match self.stage {
            // `Juice::Coalesce` wakes the field itself; keep the trace open behind its front.
            Stage::Recording => Scan {
                helix: 1.0,
                decay: 1.0,
                tail: 1.0,
                grid: settle(e, 0.055),
                envelope: Envelope::Open,
            },
            Stage::Processing => {
                let enter = smoothstep(0.0, 0.35, e);
                Scan {
                    helix: 1.0 + (WORK_HELIX - 1.0) * enter,
                    decay: 1.0,
                    tail: 1.0,
                    grid: 1.0,
                    envelope: Envelope::Flow {
                        offset: self.flow_offset,
                        spacing: self.flow_spacing(),
                        head: 2.5 * smoothstep(0.05, 0.3, e),
                        swell: 0.9 * enter,
                    },
                }
            }
            Stage::Done => {
                let front = hermite(0.0, self.speed_at_done, width * 0.5 + 8.0, e / WIPE);
                Scan {
                    helix: WORK_HELIX,
                    decay: 1.0 - 0.6 * smoothstep(0.0, 0.12, e),
                    tail: 1.0 - smoothstep(0.0, 0.15, e),
                    grid: 1.0 - smoothstep(0.2, 0.4, e),
                    envelope: Envelope::Clear {
                        front,
                        head: 2.8 * smoothstep(0.0, 0.04, e) * (1.0 - smoothstep(0.22, 0.32, e)),
                        offset: self.flow_offset,
                        spacing: self.flow_spacing(),
                        glow: 2.5 * (1.0 - smoothstep(0.0, 0.18, e)),
                        swell: 0.9,
                    },
                }
            }
        }
    }

    /// Draws both traces into the dot field and decays the two-stage phosphor.
    fn beam(&mut self, hb: f32) {
        let (columns, rows) = (self.columns, self.rows);
        let sub = SAMPLES_PER_COLUMN;
        let samples = (columns - 1) * sub + 1;
        let pitch = self.cfg.spacing;
        let width = self.width.x.max(self.cfg.height);
        let scan = self.scan(width);
        self.grid = scan.grid;
        let mid = (rows as f32 - 1.0) * 0.5;
        let half = mid - 0.55;
        let breath = if self.reduce_motion { 0.5 } else { 0.5 + 0.5 * (self.time * TAU / BREATH_PERIOD).sin() };
        let rest = (0.55 + 0.35 * breath) * (0.4 + 0.6 * self.live) * scan.helix;
        let half_w = width * 0.5;
        let col_mid = (columns as f32 - 1.0) * 0.5;
        let e0 = -half_w + self.cfg.end_inset;
        let e1 = -half_w + self.cfg.end_feather;

        for k in 0..2 {
            let trace = &self.traces[k];
            let sign = if k == 0 { 1.0 } else { -1.0 };
            let ys = &mut self.ys[k];
            let brightness = &mut self.brightness[k];
            for s in 0..samples {
                let x = (s as f32 / sub as f32 - col_mid) * pitch;
                if x.abs() > half_w {
                    ys[s] = mid;
                    brightness[s] = 0.0;
                    continue;
                }
                let (amplitude, bright, swell) = scan.at(x);
                let own = x.abs();
                let xn = (x + half_w) / width;
                let ends = smoothstep(e0, e1, x).min(smoothstep(e0, e1, -x));
                let reach = 1.0 - 0.72 * smoothstep(14.0, half_w, own);
                let delay = own / self.cfg.history_speed;
                let a = trace.past(delay, 0);
                let mut spread = 0.0;
                for (c, (spatial, phase)) in SPATIAL.iter().zip(trace.phases).enumerate() {
                    spread += trace.past(delay, 1 + c) * (TAU * spatial * xn - phase).sin();
                }
                let helix = (rest + swell + half * 0.62 * a * reach)
                    * (TAU * self.cfg.helix_cycles * xn - self.carrier).sin();
                let y = half * ((helix + half * 0.65 * spread * reach) / half).tanh() * ends * amplitude;
                ys[s] = mid - sign * y;
                let spatial = (0.34 + 0.66 * (a * 1.8).min(1.0)) * (0.18 + 0.82 * ends);
                brightness[s] = (spatial * amplitude + 0.40 * (bright - amplitude).max(0.0)) * (0.20 + 0.80 * ends);
            }
            for (s, b) in brightness.iter_mut().enumerate() {
                let slope = (ys[(s + 1).min(samples - 1)] - ys[s.saturating_sub(1)]) * sub as f32 * 0.5;
                *b *= 0.45 + 0.55 / (1.0 + 0.22 * slope * slope).sqrt();
            }
        }

        let head_keep = (-hb / (PHOSPHOR_HEAD * scan.decay)).exp();
        let tail_keep = (-hb / (self.cfg.phosphor * scan.decay)).exp();
        let dx = 1.0 / sub as f32;
        let halo = self.cfg.halo;
        for i in 0..columns {
            let s0 = i.saturating_sub(3) * sub;
            let s1 = ((i + 3) * sub).min(samples - 1);
            for j in 0..rows {
                let n = j * columns + i;
                let (mut now, mut total) = (0.0, 0.0);
                let mut lit = [0.0; 2];
                for (k, slot) in lit.iter_mut().enumerate() {
                    let ys = &self.ys[k];
                    let mut best = f32::MAX;
                    let mut nearest = i * sub;
                    for s in s0..s1 {
                        let ay = ys[s];
                        let dy = ys[s + 1] - ay;
                        let px = i as f32 - s as f32 * dx;
                        let py = j as f32 - ay;
                        let t = ((px * dx + py * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                        let ex = px - t * dx;
                        let ey = py - t * dy;
                        let d2 = ex * ex + ey * ey;
                        if d2 < best {
                            best = d2;
                            nearest = s;
                        }
                    }
                    let br = self.brightness[k][nearest];
                    let on_beam = (-best / 0.25).exp();
                    let instant = (on_beam + halo * (-best.sqrt() / 0.8).exp()).min(1.2) * br;
                    let core = on_beam * br;
                    let hd = &mut self.head[k][n];
                    *hd = (*hd * head_keep).max(core);
                    let tl = &mut self.tail[k][n];
                    *tl = (*tl * tail_keep).max(core);
                    let light = instant.max(*hd).max(0.55 * scan.tail * *tl);
                    *slot = light;
                    now += instant;
                    total += light;
                }
                let power = 1.0 - (1.0 - lit[0].min(1.0)) * (1.0 - lit[1].min(1.0));
                self.dots[n] = [power.clamp(0.0, 1.0), (now / total.max(1e-4)).min(1.0)];
            }
        }

        if self.stage == Stage::Recording && !self.reduce_motion && self.elapsed <= WAKE_SECS {
            let span = ((width * 0.5 - 3.0) / pitch).max(1.0);
            coalesce_draw(&mut self.glyph, &mut self.dots, columns, rows, span, self.elapsed, hb);
        }
    }

    /// Paints the dot lattice using `rune_hud.wgsl`'s `dots_only` per-dot shading math in
    /// OpenCode's monochrome `Pal` tokens.
    pub(crate) fn paint(&self, c: MeterColors) -> Shape {
        let (vw, vh) = (self.cfg.width, self.cfg.height);
        let pitch = self.cfg.spacing;
        let plate_hw = self.width.x.max(vh).min(vw) * 0.5;
        let plate_hh = vh * 0.5;
        let off_x = (self.columns as f32 - 1.0) * 0.5;
        let off_y = (self.rows as f32 - 1.0) * 0.5;
        let opacity = self.opacity.x.clamp(0.0, 1.0);
        // `rune_hud.wgsl` lines 376–403 (`dots_only`), with a slightly steeper curve & cutoff in
        // light mode so dark ink renders as crisp optical dots rather than a smudgy halo.
        let inline = self.kind == ScopeKind::Inline;
        let (full, curve, cutoff, center_floor) = match (c.dark, inline) {
            (true, _) => (0.96, 0.90, 0.035, 0.22),
            (false, true) => (0.94, 1.42, 0.14, 0.16),
            (false, false) => (0.95, 1.12, 0.085, 0.22),
        };
        let base_ink = c.muted.mix(c.text, if c.dark { 0.46 } else { 0.48 });
        let waking = self.stage == Stage::Recording && !self.reduce_motion && self.elapsed <= WAKE_SECS;
        let wake_front = if waking {
            let span = ((plate_hw - 3.0) / pitch).max(1.0);
            coalesce_front(self.elapsed, span)
        } else {
            f32::INFINITY
        };
        let mut shape = Shape::with_capacity(self.dots.len()).view_box(vw, vh);
        for j in 0..self.rows {
            let cy = (j as f32 - off_y) * pitch;
            for i in 0..self.columns {
                let u = i as f32 - off_x;
                let cx = u * pitch;
                let cap = -rounded_box(cx, cy, plate_hw, plate_hh, plate_hh);
                let edge = smoothstep(0.0, self.cfg.end_feather, plate_hw - cx.abs());
                let mask = smoothstep(1.4, 4.6, cap) * edge;
                if mask <= 0.0 {
                    continue;
                }
                let [raw_power, fresh] = self.dots[j * self.columns + i];
                let power = raw_power.max(1e-5);
                let floor_alpha = if j == self.rows / 2 {
                    let behind = if waking { smoothstep(wake_front + 0.2, wake_front - 2.2, u.abs()) } else { 1.0 };
                    center_floor * self.grid * behind
                } else {
                    0.0
                };
                let exp = curve * lerp(1.4, 1.0, fresh);
                let alpha = (floor_alpha + (full - floor_alpha) * power.powf(exp)) * mask * opacity;
                if alpha < cutoff {
                    continue;
                }
                let r = (0.25 + 0.17 * power.powf(0.6))
                    * lerp(1.0, lerp(0.82, 1.0, fresh), smoothstep(0.03, 0.2, power))
                    * pitch;
                let core = (power * power * 1.1).clamp(0.0, 0.9) * lerp(0.3, 1.0, fresh);
                let color = base_ink.mix(c.text, core).alpha(alpha);
                let d = r * 2.0;
                shape = shape.rounded_rect([vw * 0.5 + cx - r, vh * 0.5 + cy - r, d, d], r, color);
            }
        }
        shape
    }
}
