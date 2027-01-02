//! Voice-reactive dictation meter (`Settings › Experimental › Dictation feedback`).
//!
//! Runs Hex's adaptive `AutoLevel` normalizer, a 120 Hz history for `Wave`/`Compact`, and Hex's
//! 240 Hz braided [`dot_scope::Scope`] for `Dot scope` and `Full composer`, all inside an
//! interior-mutable, lazily boxed [`MeterSim`]. Paints a single [`rune::Shape`] inside an isolated
//! [`RetainedRegion`] so level updates never mutate `Tracked<Dictation>` or rebuild the composer
//! editor, toolbar pickers, or timeline; idle phases arm zero wakes.

use std::cell::{Cell, RefCell};
use std::f32::consts::TAU;
use std::sync::Arc;

use hex_client::LevelSlot;
use opencode_ui::palette::Pal;
use rune::{Color, El, RetainedRegion, Shape, Spring, Tx, WakeKey, el};

use crate::DictationHost;
use crate::dot_scope::{AutoLevel, Frame, Scope, ScopeKind, Stage, demo_loudness, smoothstep};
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

/// Visual style of the experimental dictation feedback control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FeedbackStyle {
    /// Existing `28×28` stop button; opens no `/levels` stream and runs no meter animation.
    #[default]
    Off,
    /// Dedicated voice stage replacing the empty composer with Hex's wide braided `DotScope`;
    /// falls back to inline `DotScope` when the draft already has text, attachments, or shell mode.
    FullComposer,
    /// Expanded `28 pt` control with Hex's braided phosphor dot-matrix wave beside Stop.
    DotScope,
    /// Expanded `28 pt` control with a scrolling, tapered monochrome waveform beside Stop.
    Wave,
    /// Zero-layout-shift `28×28` control with 5 tapered bars (Stop square on hover/focus).
    Compact,
}

impl FeedbackStyle {
    /// Resolves the inline toolbar style (used whenever full-composer takeover isn't active).
    pub(crate) fn effective(self, compact: bool) -> Self {
        match self {
            Self::FullComposer | Self::DotScope | Self::Wave if compact => Self::Compact,
            Self::FullComposer => Self::DotScope,
            other => other,
        }
    }

    pub(crate) fn is_expanded(self) -> bool {
        matches!(self, Self::Wave | Self::DotScope)
    }

    fn uses_scope(self) -> bool {
        matches!(self, Self::FullComposer | Self::DotScope)
    }
}

/// Semantic palette snapshot captured when the outer view mounts the meter's `RetainedRegion`.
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

/// Explicit lifecycle mode of the `Wave` / `Compact` bar simulation.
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
    scope_kind: Cell<ScopeKind>,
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
            scope_kind: Cell::new(ScopeKind::Inline),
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

    pub(crate) fn set_scope_kind(&self, kind: ScopeKind) {
        self.scope_kind.set(kind);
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

    /// Renders the isolated `DotScope` leaf for full-composer takeover.
    pub(crate) fn render_scope(&self, kind: ScopeKind, colors: MeterColors) -> El {
        let (w, h) = kind.size();
        let mut guard = self.sim.borrow_mut();
        let shape = match guard.as_deref_mut() {
            Some(sim) => {
                sim.scope.set_kind(kind);
                sim.scope.paint(colors)
            }
            None => Scope::new(kind, false).paint(colors),
        };
        meter_el(w, h, shape)
    }

    /// Renders the isolated inline meter leaf inside `mic-meter-host`.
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
        if matches!(style, FeedbackStyle::DotScope | FeedbackStyle::FullComposer) {
            return self.render_scope(ScopeKind::Inline, colors);
        }
        let (w, h) = if style == FeedbackStyle::Compact {
            (COMPACT_SIZE, COMPACT_SIZE)
        } else {
            (METER_W, METER_H)
        };
        let guard = self.sim.borrow();
        let shape = match (guard.as_deref(), style) {
            (Some(sim), FeedbackStyle::Wave) => sim.paint_wave(colors),
            (Some(sim), FeedbackStyle::Compact) => sim.paint_compact(colors),
            (None, FeedbackStyle::Wave) => MeterSim::new(0.0, ScopeKind::Inline, false).paint_wave(colors),
            (None, FeedbackStyle::Compact) => MeterSim::new(0.0, ScopeKind::Inline, false).paint_compact(colors),
            _ => Shape::new(),
        };
        meter_el(w, h, shape)
    }
}

fn meter_el(w: f32, h: f32, shape: Shape) -> El {
    el().key("mic-meter")
        .size(w, h)
        .pixel_snap(false)
        .motion(Spring::NONE)
        .instant_changes()
        .shape(shape)
}

/// Steps the meter while `Starting` or `Listening` (and `Finishing` during full-composer takeover
/// so Hex's `Processing::Flow` plays), splicing only the mounted `RetainedRegion` so
/// `Tracked<Dictation>` stays clean. Cancels its wake in every other phase and when `Off`.
pub(crate) fn poll(host: &dyn DictationHost, now: f64, tx: &mut Tx) {
    let style = host.dictation_feedback();
    let upper_scope = style == FeedbackStyle::FullComposer && crate::takeover::shows_upper_scope(host);
    let d = host.dictation();
    let scope_finishing = upper_scope || (style.uses_scope() && d.meter.region.is_mounted());
    let (stage, listening, fake) = match &d.phase {
        Phase::Starting { rec, .. } if style != FeedbackStyle::Off => (Stage::Recording, false, rec.is_fake()),
        Phase::Listening { rec, .. } if style != FeedbackStyle::Off => (Stage::Recording, true, rec.is_fake()),
        Phase::Finishing { rec, .. } if scope_finishing => (Stage::Processing, false, rec.is_fake()),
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
    let kind = if upper_scope {
        match d.meter.scope_kind.get() {
            ScopeKind::TakeoverNarrow => ScopeKind::TakeoverNarrow,
            _ => ScopeKind::TakeoverWide,
        }
    } else {
        ScopeKind::Inline
    };
    let use_scope = upper_scope || style.uses_scope();
    let sample = if listening { d.meter.slot.load() } else { None };
    let (stepped, interval) = {
        let mut guard = d.meter.sim.borrow_mut();
        let (sim, fresh) = match guard.as_deref_mut() {
            Some(sim) => (sim, false),
            None => (guard.insert(Box::new(MeterSim::new(now, kind, reduced))).as_mut(), true),
        };
        let target_interval = if !reduced && sim.is_lively(use_scope) { ACTIVE_INTERVAL } else { QUIET_INTERVAL };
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
                Some(demo_loudness(sim.time))
            } else {
                None
            };
            sim.step(dt, stage, input, use_scope, kind, reduced);
            let next_iv = if !reduced && sim.is_lively(use_scope) { ACTIVE_INTERVAL } else { QUIET_INTERVAL };
            (true, next_iv)
        }
    };

    d.meter.arm_wake(now + interval, now, tx);
    if stepped && d.meter.region.is_mounted() {
        tx.invalidate_region(d.meter.region.token());
    }
}

struct MeterSim {
    mode: MeterMode,
    last_now: f64,
    accum: f32,
    time: f32,
    auto: AutoLevel,
    level: f32,
    head: usize,
    hist_level: [f32; HIST_LEN],
    scope: Scope,
}

impl MeterSim {
    fn new(now: f64, kind: ScopeKind, reduced: bool) -> Self {
        Self {
            mode: MeterMode::Waiting,
            last_now: now,
            accum: 0.0,
            time: 0.0,
            auto: AutoLevel::default(),
            level: 0.0,
            head: 0,
            hist_level: [0.0; HIST_LEN],
            scope: Scope::new(kind, reduced),
        }
    }

    fn is_lively(&self, use_scope: bool) -> bool {
        if use_scope {
            self.scope.is_lively()
        } else {
            self.mode == MeterMode::Live && self.level > 0.025
        }
    }

    fn step(&mut self, dt: f32, stage: Stage, db: Option<f32>, use_scope: bool, kind: ScopeKind, reduced: bool) {
        self.mode = if db.is_some() { MeterMode::Live } else { MeterMode::Waiting };
        self.accum += dt;
        let speed_mul = if reduced { 0.45 } else { 1.0 };
        let attack = if reduced { 0.040 } else { 0.012 };
        let release = if reduced { 0.160 } else { 0.095 };
        while self.accum >= HIST_DT {
            self.accum -= HIST_DT;
            self.time += HIST_DT * speed_mul;
            let raw = db.map_or(0.0, |v| self.auto.step(v, HIST_DT));
            let tc = if raw > self.level { attack } else { release };
            self.level += (raw - self.level) * (1.0 - (-HIST_DT / tc).exp());
            self.hist_level[self.head] = self.level;
            self.head = (self.head + 1) % HIST_LEN;
        }
        if use_scope {
            self.scope.set_kind(kind);
            self.scope.advance(dt, Frame { stage, visible: true, loudness: db, reduce_motion: reduced });
        }
    }

    fn past(&self, delay_s: f32) -> f32 {
        let d = (delay_s / HIST_DT).clamp(0.0, (HIST_LEN - 2) as f32);
        let idx = d.floor() as usize;
        let frac = d - idx as f32;
        let a = (self.head + HIST_LEN - 1 - idx) % HIST_LEN;
        let b = (a + HIST_LEN - 1) % HIST_LEN;
        self.hist_level[a] * (1.0 - frac) + self.hist_level[b] * frac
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
                    let v = 0.22 * self.past(delay + 0.036)
                        + 0.56 * self.past(delay)
                        + 0.22 * self.past((delay - 0.036).max(0.0));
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
                    let v = self.past(DELAYS[i]).powf(0.62);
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
}