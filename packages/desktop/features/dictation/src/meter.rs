//! Voice-reactive dictation meter (`Settings › Experimental › Dictation feedback`).
//!
//! Runs Hex's adaptive `AutoLevel` noise-floor/peak normalizer and a fixed-rate 120 Hz history
//! inside an interior-mutable, lazily boxed [`MeterSim`] and paints a single [`rune::Shape`] inside
//! an isolated [`RetainedRegion`]. Level updates never mutate `Tracked<Dictation>` and never
//! rebuild the composer editor, toolbar pickers, or timeline; idle phases arm zero wakes.

use std::cell::{Cell, RefCell};
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use hex_client::LevelSlot;
use opencode_ui::palette::Pal;
use rune::{Color, El, RetainedRegion, Shape, Spring, Tx, WakeKey, el};

use crate::DictationHost;
use crate::machine::Phase;

/// Total width of the expanded `Wave` / `Dot scope` toolbar control (`9 + 66 + 6 + 10 + 9`).
/// Keeping `9 pt` on the right pins the `10×10` stop square in the exact same spot as `28×28`.
pub const EXPANDED_W: f32 = 100.0;
pub(crate) const METER_W: f32 = 66.0;
pub(crate) const METER_H: f32 = 20.0;
pub(crate) const COMPACT_SIZE: f32 = 20.0;

/// Even static wake key (`"dictmtr0"`; odd keys are reserved by `cold_pack.rs`).
const METER_WAKE_KEY: WakeKey = WakeKey::new(0x6469_6374_6d74_7230);
const ACTIVE_INTERVAL: f64 = 1.0 / 60.0;
const QUIET_INTERVAL: f64 = 1.0 / rune::AnimRate::DEFAULT_ICON_FPS as f64;

const HIST_LEN: usize = 128;
const HIST_DT: f32 = 1.0 / 120.0;

// `Dot scope` optical lattice (`29 × 9` at `2.15 pt` pitch, centered in `66 × 20 pt`).
const SCOPE_COLS: usize = 29;
const SCOPE_ROWS: usize = 9;
const SCOPE_DOTS: usize = SCOPE_COLS * SCOPE_ROWS;
const SCOPE_PITCH: f32 = 2.15;
const SCOPE_SUB: usize = 2;
const SCOPE_SAMPLES: usize = (SCOPE_COLS - 1) * SCOPE_SUB + 1;

// Adaptive `AutoLevel` constants matching Hex / BloodHex `dot_scope.blood`.
const AUTO_MIN_SPAN: f32 = 16.0;
const AUTO_RANGE: f32 = 24.0;
const AUTO_ROOM_MARGIN: f32 = 5.0;
const AUTO_ATTACK: f32 = 0.04;
const AUTO_RELEASE: f32 = 3.0;
const AUTO_NOISE_FLOOR: f32 = -60.0;
const ROOM_FALL: f32 = 0.3;
const ROOM_RISE: f32 = 6.0;

/// Visual style of the experimental dictation feedback control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FeedbackStyle {
    /// Existing `28×28` stop button; opens no `/levels` stream and runs no meter animation.
    #[default]
    Off,
    /// Expanded `28 pt` control with a scrolling, tapered monochrome waveform beside Stop.
    Wave,
    /// Expanded `28 pt` control with Hex's braided phosphor dot-matrix wave beside Stop.
    DotScope,
    /// Zero-layout-shift `28×28` control with 5 tapered bars (Stop square on hover/focus).
    Compact,
}

impl FeedbackStyle {
    pub(crate) fn effective(self, compact: bool) -> Self {
        match self {
            Self::Wave | Self::DotScope if compact => Self::Compact,
            other => other,
        }
    }

    pub(crate) fn is_expanded(self) -> bool {
        matches!(self, Self::Wave | Self::DotScope)
    }
}

/// Semantic palette snapshot captured when the outer toolbar mounts the meter's `RetainedRegion`.
/// Outer `region_with` inputs include theme/dark/generation, so palette changes rebuild the host.
#[derive(Clone, Copy)]
pub(crate) struct MeterColors {
    pub(crate) text: Color,
    pub(crate) muted: Color,
    pub(crate) dark: bool,
}

impl MeterColors {
    pub(crate) fn from_pal(p: &Pal) -> Self {
        Self { text: p.text, muted: p.muted, dark: p.dark }
    }
}

/// Explicit lifecycle mode of the meter simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeterMode {
    /// `Starting`, or `Listening` before the first `/levels` sample (or when Hex omits `/levels`).
    Waiting,
    /// `Listening` with live microphone levels (or the fake backend's synthetic voice).
    Live,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Wake {
    #[default]
    Idle,
    Armed(f64),
}

/// Per-window dictation meter state (zero simulation heap allocation while idle).
pub(crate) struct Meter {
    pub(crate) slot: Arc<LevelSlot>,
    pub(crate) region: RetainedRegion,
    sim: RefCell<Option<Box<MeterSim>>>,
    hovered: Cell<bool>,
    focused: Cell<bool>,
    wake: Cell<Wake>,
}

impl Default for Meter {
    fn default() -> Self {
        Self {
            slot: Arc::default(),
            region: RetainedRegion::new(),
            sim: RefCell::new(None),
            hovered: Cell::new(false),
            focused: Cell::new(false),
            wake: Cell::new(Wake::Idle),
        }
    }
}

impl Meter {
    /// Clears stale samples and hover state when a new recording starts.
    pub(crate) fn reset_for_start(&self) {
        self.slot.reset();
        self.hovered.set(false);
        self.focused.set(false);
        *self.sim.borrow_mut() = None;
    }

    pub(crate) fn has_wake(&self) -> bool {
        matches!(self.wake.get(), Wake::Armed(_))
    }

    pub(crate) fn set_hovered(&self, inside: bool, tx: &mut Tx) {
        if self.hovered.replace(inside) != inside && self.region.is_mounted() {
            tx.invalidate_region(self.region.token());
        }
    }

    pub(crate) fn set_focused(&self, focused: bool, tx: &mut Tx) {
        if self.focused.replace(focused) != focused && self.region.is_mounted() {
            tx.invalidate_region(self.region.token());
        }
    }

    fn cancel_wake(&self, tx: &mut Tx) {
        if matches!(self.wake.replace(Wake::Idle), Wake::Armed(_)) {
            tx.cancel_wake(METER_WAKE_KEY);
        }
    }

    fn arm_wake(&self, at: f64, now: f64, tx: &mut Tx) {
        if let Wake::Armed(prev) = self.wake.get()
            && prev > now
            && prev.to_bits() == at.to_bits()
        {
            return;
        }
        self.wake.set(Wake::Armed(at));
        tx.wake_at_key(METER_WAKE_KEY, at);
    }

    /// Renders the isolated meter leaf inside `mic-meter-host`.
    pub(crate) fn render(&self, style: FeedbackStyle, colors: MeterColors) -> El {
        if style == FeedbackStyle::Compact && (self.hovered.get() || self.focused.get()) {
            return el()
                .key("mic-meter")
                .size(COMPACT_SIZE, COMPACT_SIZE)
                .center()
                .motion(Spring::NONE)
                .instant_changes()
                .child(el().key("stop-glyph").size(10.0, 10.0).radius(2.0).fill(colors.text).motion(Spring::NONE));
        }
        let (w, h) = if style == FeedbackStyle::Compact {
            (COMPACT_SIZE, COMPACT_SIZE)
        } else {
            (METER_W, METER_H)
        };
        let guard = self.sim.borrow();
        let shape = match (guard.as_deref(), style) {
            (Some(sim), FeedbackStyle::Wave) => sim.paint_wave(colors),
            (Some(sim), FeedbackStyle::DotScope) => sim.paint_dot_scope(colors),
            (Some(sim), FeedbackStyle::Compact) => sim.paint_compact(colors),
            (None, FeedbackStyle::Wave) => MeterSim::new(0.0).paint_wave(colors),
            (None, FeedbackStyle::DotScope) => MeterSim::new(0.0).paint_dot_scope(colors),
            (None, FeedbackStyle::Compact) => MeterSim::new(0.0).paint_compact(colors),
            (_, FeedbackStyle::Off) => Shape::new(),
        };
        el()
            .key("mic-meter")
            .size(w, h)
            .pixel_snap(false)
            .motion(Spring::NONE)
            .instant_changes()
            .shape(shape)
    }
}

/// Steps the meter while `Starting` or `Listening` with feedback enabled, splicing only the
/// mounted `RetainedRegion` so `Tracked<Dictation>` stays clean. Cancels its wake in every other
/// phase (`Idle`, `Finishing`, `Ready`, `Failed`) and when `FeedbackStyle::Off`.
pub(crate) fn poll(host: &dyn DictationHost, now: f64, tx: &mut Tx) {
    let style = host.dictation_feedback();
    let d = host.dictation();
    let (listening, fake) = match &d.phase {
        Phase::Starting { rec, .. } if style != FeedbackStyle::Off => (false, rec.is_fake()),
        Phase::Listening { rec, .. } if style != FeedbackStyle::Off => (true, rec.is_fake()),
        _ => {
            if d.meter.sim.borrow().is_some() {
                *d.meter.sim.borrow_mut() = None;
                d.meter.hovered.set(false);
                d.meter.focused.set(false);
            }
            d.meter.cancel_wake(tx);
            return;
        }
    };

    let reduced = host.reduced_motion();
    let sample = if listening { d.meter.slot.load() } else { None };
    let (stepped, interval) = {
        let mut guard = d.meter.sim.borrow_mut();
        let (sim, fresh) = match guard.as_deref_mut() {
            Some(sim) => (sim, false),
            None => (guard.insert(Box::new(MeterSim::new(now))).as_mut(), true),
        };
        let target_interval = if !reduced && sim.is_lively() { ACTIVE_INTERVAL } else { QUIET_INTERVAL };
        let elapsed = now - sim.last_now;
        if !fresh && elapsed + 0.001 < target_interval {
            (false, (target_interval - elapsed).max(0.001))
        } else {
            let dt = if fresh { HIST_DT } else { (elapsed as f32).clamp(0.0, 0.1) };
            sim.last_now = now;
            let input = if let Some((_, lv)) = sample {
                // Blend a subtle peak accent so crisp consonants read without lifting room noise.
                Some(lv.rms_db.max(lv.peak_db - 9.0))
            } else if listening && fake {
                Some(demo_voice_db(sim.time))
            } else {
                None
            };
            sim.step(dt, input, style == FeedbackStyle::DotScope, reduced);
            let next_iv = if !reduced && sim.is_lively() { ACTIVE_INTERVAL } else { QUIET_INTERVAL };
            (true, next_iv)
        }
    };

    d.meter.arm_wake(now + interval, now, tx);
    if stepped && d.meter.region.is_mounted() {
        tx.invalidate_region(d.meter.region.token());
    }
}

/// Adaptive dBFS normalizer tracking room noise floor and recent speech peak.
#[derive(Clone, Copy)]
struct AutoLevel {
    peak: f32,
    room: f32,
}

impl Default for AutoLevel {
    fn default() -> Self {
        Self { peak: -30.0, room: -55.0 }
    }
}

impl AutoLevel {
    fn step(&mut self, db: f32, dt: f32) -> f32 {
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

struct MeterSim {
    mode: MeterMode,
    last_now: f64,
    accum: f32,
    time: f32,
    auto: AutoLevel,
    level: f32,
    amp: f32,
    amp_vel: f32,
    carrier: f32,
    phases: [[f32; 4]; 2],
    head: usize,
    hist_level: [f32; HIST_LEN],
    hist_amp: [f32; HIST_LEN],
    p_head: [f32; SCOPE_DOTS],
    p_tail: [f32; SCOPE_DOTS],
}

impl MeterSim {
    fn new(now: f64) -> Self {
        let mut sim = Self {
            mode: MeterMode::Waiting,
            last_now: now,
            accum: 0.0,
            time: 0.0,
            auto: AutoLevel::default(),
            level: 0.0,
            amp: 0.0,
            amp_vel: 0.0,
            carrier: 0.0,
            phases: [[0.0, 0.0, 0.0, 0.0], [1.7, 3.1, 0.9, 4.4]],
            head: 0,
            hist_level: [0.0; HIST_LEN],
            hist_amp: [0.0; HIST_LEN],
            p_head: [0.0; SCOPE_DOTS],
            p_tail: [0.0; SCOPE_DOTS],
        };
        sim.step_phosphor(HIST_DT);
        sim
    }

    fn is_lively(&self) -> bool {
        self.mode == MeterMode::Live && (self.level > 0.025 || self.amp > 0.025)
    }

    fn step(&mut self, dt: f32, db: Option<f32>, dot_scope: bool, reduced: bool) {
        self.mode = if db.is_some() { MeterMode::Live } else { MeterMode::Waiting };
        self.accum += dt;
        let speed_mul = if reduced { 0.45 } else { 1.0 };
        let attack = if reduced { 0.040 } else { 0.012 };
        let release = if reduced { 0.160 } else { 0.095 };
        let w = TAU * if reduced { 7.0 } else { 11.5 };
        let zeta = if reduced { 1.0 } else { 0.58 };
        const RATES: [f32; 4] = [0.80, 1.25, 1.85, 2.60];

        while self.accum >= HIST_DT {
            self.accum -= HIST_DT;
            self.time += HIST_DT * speed_mul;
            let raw = db.map_or(0.0, |v| self.auto.step(v, HIST_DT));
            let tc = if raw > self.level { attack } else { release };
            self.level += (raw - self.level) * (1.0 - (-HIST_DT / tc).exp());

            let accel = -w * w * (self.amp - self.level) - 2.0 * zeta * w * self.amp_vel;
            self.amp_vel += accel * HIST_DT;
            self.amp = (self.amp + self.amp_vel * HIST_DT).clamp(0.0, 1.2);

            let go = (0.55 + 1.15 * (self.level * 1.6).clamp(0.0, 1.0)) * speed_mul;
            self.carrier = (self.carrier + HIST_DT * TAU * (0.16 + 0.30 * self.level) * speed_mul).rem_euclid(TAU);
            let k = HIST_DT * TAU * go;
            for trace in &mut self.phases {
                for (p, rate) in trace.iter_mut().zip(RATES) {
                    *p = (*p + k * rate).rem_euclid(TAU);
                }
            }

            self.hist_level[self.head] = self.level;
            self.hist_amp[self.head] = self.amp;
            self.head = (self.head + 1) % HIST_LEN;
        }

        if dot_scope {
            self.step_phosphor(dt.max(HIST_DT));
        }
    }

    fn past(&self, buf: &[f32; HIST_LEN], delay_s: f32) -> f32 {
        let d = (delay_s / HIST_DT).clamp(0.0, (HIST_LEN - 2) as f32);
        let idx = d.floor() as usize;
        let frac = d - idx as f32;
        let a = (self.head + HIST_LEN - 1 - idx) % HIST_LEN;
        let b = (a + HIST_LEN - 1) % HIST_LEN;
        buf[a] * (1.0 - frac) + buf[b] * frac
    }

    fn paint_wave(&self, c: MeterColors) -> Shape {
        const BARS: usize = 21;
        const BAR_W: f32 = 1.65;
        const PITCH: f32 = 3.1;
        let ox = (METER_W - ((BARS - 1) as f32 * PITCH + BAR_W)) * 0.5;
        let mid_y = METER_H * 0.5;
        let mut shape = Shape::with_capacity(BARS).view_box(METER_W, METER_H);
        for i in 0..BARS {
            let u = i as f32 / (BARS - 1) as f32;
            let taper = smoothstep(0.0, 0.22, u) * smoothstep(0.0, 0.14, 1.0 - u);
            let (h, color) = match self.mode {
                MeterMode::Waiting => {
                    let wave = 0.5 + 0.5 * (self.time * 2.5 - u * TAU * 1.1).sin();
                    let h = BAR_W + 2.4 * wave * (0.25 + 0.75 * taper);
                    let a = (0.18 + 0.26 * wave) * (0.45 + 0.55 * taper);
                    (h, c.muted.mix(c.text, 0.28 * wave).alpha(a))
                }
                MeterMode::Live => {
                    // 3-tap temporal smoothing gives sudden speech onsets a natural 1-bar shoulder.
                    let delay = (1.0 - u) * 0.92;
                    let v = 0.22 * self.past(&self.hist_level, delay + 0.036)
                        + 0.56 * self.past(&self.hist_level, delay)
                        + 0.22 * self.past(&self.hist_level, (delay - 0.036).max(0.0));
                    let ripple = 0.85 + 0.15 * (u * 13.0 - self.time * 6.5).sin();
                    let amp = (v.powf(0.78) * ripple).clamp(0.0, 1.0);
                    let breath = 0.5 + 0.5 * (self.time * 1.5 - u * TAU * 0.5).sin();
                    let h = BAR_W + (0.45 * breath + 13.8 * amp) * (0.18 + 0.82 * taper);
                    let age = 0.58 + 0.42 * u.powf(0.65);
                    let t = (amp * 1.3).clamp(0.0, 1.0);
                    let floor_a = if c.dark { 0.34 } else { 0.38 };
                    let a = ((floor_a + (0.96 - floor_a) * t) * (0.52 + 0.48 * taper) * (0.68 + 0.32 * age)).clamp(0.0, 0.96);
                    (h, c.muted.mix(c.text, t).alpha(a))
                }
            };
            let x = ox + i as f32 * PITCH;
            shape = shape.rounded_rect([x, mid_y - h * 0.5, BAR_W, h], BAR_W * 0.5, color);
        }
        shape
    }

    fn paint_compact(&self, c: MeterColors) -> Shape {
        const BARS: usize = 5;
        const BAR_W: f32 = 1.8;
        const PITCH: f32 = 3.3;
        const WEIGHTS: [f32; BARS] = [0.38, 0.76, 1.0, 0.76, 0.38];
        const DELAYS: [f32; BARS] = [0.11, 0.055, 0.0, 0.045, 0.095];
        let ox = (COMPACT_SIZE - ((BARS - 1) as f32 * PITCH + BAR_W)) * 0.5;
        let mid_y = COMPACT_SIZE * 0.5;
        let mut shape = Shape::with_capacity(BARS).view_box(COMPACT_SIZE, COMPACT_SIZE);
        for i in 0..BARS {
            let w = WEIGHTS[i];
            let (h, color) = match self.mode {
                MeterMode::Waiting => {
                    let dist = (i as f32 - 2.0).abs();
                    let wave = 0.5 + 0.5 * (self.time * 2.6 - dist * 0.85).sin();
                    let h = 2.0 + 3.2 * w * wave;
                    let a = (0.30 + 0.34 * wave) * (0.68 + 0.32 * w);
                    (h, c.muted.mix(c.text, 0.35 * wave).alpha(a))
                }
                MeterMode::Live => {
                    let v = self.past(&self.hist_level, DELAYS[i]).powf(0.62);
                    let ripple = 0.88 + 0.12 * (self.time * 7.5 + i as f32 * 1.7).sin();
                    let amp = (v * ripple).clamp(0.0, 1.0);
                    let breath = 0.5 + 0.5 * (self.time * 1.8 - (i as f32 - 2.0).abs() * 0.6).sin();
                    let h = 2.0 + (0.55 * breath + 13.4 * amp) * w;
                    let t = (amp * 1.45).clamp(0.0, 1.0);
                    let a = ((0.42 + 0.54 * t) * (0.72 + 0.28 * w)).clamp(0.0, 0.96);
                    (h, c.muted.mix(c.text, t).alpha(a))
                }
            };
            let x = ox + i as f32 * PITCH;
            shape = shape.rounded_rect([x, mid_y - h * 0.5, BAR_W, h], BAR_W * 0.5, color);
        }
        shape
    }

    fn step_phosphor(&mut self, dt: f32) {
        let mid = (SCOPE_ROWS - 1) as f32 * 0.5;
        let half = mid - 0.40;
        let half_w = METER_W * 0.5;
        let col_mid = (SCOPE_COLS - 1) as f32 * 0.5;
        let breath = 0.5 + 0.5 * (self.time * TAU / 4.2).sin();
        let rest = match self.mode {
            MeterMode::Waiting => 0.72 + 0.35 * breath,
            MeterMode::Live => 0.42 + 0.16 * breath,
        };
        let mut ys = [[0.0_f32; SCOPE_SAMPLES]; 2];
        let mut br = [[0.0_f32; SCOPE_SAMPLES]; 2];
        for k in 0..2 {
            let sign = if k == 0 { 1.0 } else { -1.0 };
            let ph = self.phases[k];
            for s in 0..SCOPE_SAMPLES {
                let x = (s as f32 / SCOPE_SUB as f32 - col_mid) * SCOPE_PITCH;
                let own = x.abs();
                let xn = (x + half_w) / METER_W;
                let ends = smoothstep(0.0, 10.0, half_w - own);
                let reach = 1.0 - 0.42 * smoothstep(12.0, half_w, own);
                let a = self.past(&self.hist_amp, own / 140.0);
                let spread = a
                    * (0.34 * (TAU * 1.4 * xn - ph[0]).sin()
                        + 0.22 * (TAU * 2.4 * xn - ph[1]).sin()
                        + 0.14 * (TAU * 3.8 * xn - ph[2]).sin()
                        + 0.08 * (TAU * 5.2 * xn - ph[3]).sin());
                let helix = (rest + half * 0.96 * a * reach) * (TAU * 1.35 * xn - self.carrier).sin();
                let y_off = half * ((helix + half * 0.48 * spread * reach) / half).tanh() * ends;
                ys[k][s] = mid - sign * y_off;
                let base = if self.mode == MeterMode::Waiting { 0.42 + 0.16 * breath } else { 0.44 };
                let spatial = (base + (1.0 - base) * (a * 1.85).clamp(0.0, 1.0)) * (0.36 + 0.64 * ends);
                br[k][s] = spatial * (0.24 + 0.76 * ends);
            }
            // CRT phosphor brightness: luminous at crests, slightly dimmer on steep sweeps.
            for (s, b) in br[k].iter_mut().enumerate() {
                let sp = (s + 1).min(SCOPE_SAMPLES - 1);
                let sm = s.saturating_sub(1);
                let slope = (ys[k][sp] - ys[k][sm]) * SCOPE_SUB as f32 * 0.5;
                *b *= 0.56 + 0.44 / (1.0 + 0.18 * slope * slope).sqrt();
            }
        }

        // Tight strand falloff and crisp persistence keep the braided loops open on loud speech.
        let head_keep = (-dt / 0.085).exp();
        let tail_keep = (-dt / 0.24).exp();
        const INV_SIGMA2: f32 = 1.0 / (0.46 * 0.46);
        for i in 0..SCOPE_COLS {
            let s0 = i.saturating_sub(1) * SCOPE_SUB;
            let s1 = ((i + 1) * SCOPE_SUB).min(SCOPE_SAMPLES - 1);
            let px = i as f32;
            for j in 0..SCOPE_ROWS {
                let py = j as f32;
                let mut hit = 0.0_f32;
                for k in 0..2 {
                    let (d2, b) = nearest_seg(&ys[k], &br[k], px, py, s0, s1);
                    hit = hit.max((-d2 * INV_SIGMA2).exp() * b);
                }
                let idx = i * SCOPE_ROWS + j;
                self.p_head[idx] = (self.p_head[idx] * head_keep).max(hit);
                self.p_tail[idx] = (self.p_tail[idx] * tail_keep).max(hit * 0.65);
            }
        }
    }

    fn paint_dot_scope(&self, c: MeterColors) -> Shape {
        let ox = (METER_W - (SCOPE_COLS - 1) as f32 * SCOPE_PITCH) * 0.5;
        let oy = (METER_H - (SCOPE_ROWS - 1) as f32 * SCOPE_PITCH) * 0.5;
        let half_w = METER_W * 0.5;
        let col_mid = (SCOPE_COLS - 1) as f32 * 0.5;
        // Light mode suppresses faint afterglow halos so dark ink reads as crisp dots, not smudge.
        let (tail_w, gamma, cutoff, max_a) = if c.dark {
            (0.24, 0.88, 0.055, 0.98)
        } else {
            (0.10, 1.08, 0.11, 0.94)
        };
        let mut shape = Shape::with_capacity(SCOPE_DOTS).view_box(METER_W, METER_H);
        for i in 0..SCOPE_COLS {
            let x = (i as f32 - col_mid) * SCOPE_PITCH;
            let ends = smoothstep(0.0, 10.0, half_w - x.abs());
            let cx = ox + i as f32 * SCOPE_PITCH;
            for j in 0..SCOPE_ROWS {
                let idx = i * SCOPE_ROWS + j;
                let hd = self.p_head[idx];
                let tl = self.p_tail[idx];
                let power = (hd * 0.95 + tl * tail_w).clamp(0.0, 1.0);
                // Whisper-faint horizon guide only; no unlit rectangular dot box.
                let horizon = if j == SCOPE_ROWS / 2 && c.dark { 0.09 * ends } else { 0.0 };
                let alpha = (power.powf(gamma) * max_a).max(horizon);
                if alpha < cutoff {
                    continue;
                }
                let fresh = if power > 1e-4 { (hd / (hd + tl * 0.4 + 1e-4)).clamp(0.0, 1.0) } else { 0.0 };
                let d = 0.78 + 0.96 * power.powf(0.72);
                let r = d * 0.5;
                let cy = oy + j as f32 * SCOPE_PITCH;
                let color = c.muted.mix(c.text, 0.30 + 0.70 * fresh).alpha(alpha);
                shape = shape.rounded_rect([cx - r, cy - r, d, d], r, color);
            }
        }
        shape
    }
}

fn nearest_seg(ys: &[f32; SCOPE_SAMPLES], br: &[f32; SCOPE_SAMPLES], px: f32, py: f32, s0: usize, s1: usize) -> (f32, f32) {
    let inv_sub = 1.0 / SCOPE_SUB as f32;
    let mut best_d2 = f32::INFINITY;
    let mut best_b = 0.0_f32;
    for s in s0..s1 {
        let ax = s as f32 * inv_sub;
        let ay = ys[s];
        let bx = (s + 1) as f32 * inv_sub;
        let by = ys[s + 1];
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 1e-6 { ((px - ax) * dx + (py - ay) * dy) / len2 } else { 0.0 }.clamp(0.0, 1.0);
        let (qx, qy) = (ax + dx * t - px, ay + dy * t - py);
        let d2 = qx * qx + qy * qy;
        if d2 < best_d2 {
            best_d2 = d2;
            best_b = br[s] * (1.0 - t) + br[s + 1] * t;
        }
    }
    (best_d2, best_b)
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Natural multi-syllable speech envelope (dBFS) for the in-process fake Hex (storybook/fixtures).
fn demo_voice_db(time: f32) -> f32 {
    let phrase_s = 2.4;
    let spoken_s = 1.7;
    let phrase = (time / phrase_s).floor();
    let t = time - phrase * phrase_s;
    if t > spoken_s {
        return -55.0;
    }
    let shape = (PI * t / spoken_s).sin().max(0.0).powf(0.4);
    let rate = TAU * (4.3 + 0.6 * (phrase * 1.7).sin());
    let syllable = (0.5 + 0.5 * (rate * t + phrase).sin()).powf(1.6);
    let stress = 0.75 + 0.25 * (TAU * 1.1 * t + 2.0 * phrase).sin();
    -52.0 + 38.0 * (shape * syllable * stress).clamp(0.0, 1.0)
}