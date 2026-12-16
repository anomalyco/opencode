//! Living 3×3 + Quiet Ink activity indicator on a shared clock. The label and pixel field share a phase; Braille keeps
//! its 80 ms cadence in ANSI fallback.

use super::kitty_sprite::{ActivitySprites, KittyTarget, PLACEHOLDER_CELL, placeholder_color};
use super::oklab::Ramp;
use super::{SPINNER_FRAMES, SPINNER_INTERVAL, millis, running, smootherstep, spinner_frame};
use crate::locale::string_width;
use crate::theme::Theme;
use opentui::App;
use opentui::prelude::*;
use opentui::widget::{Component, Constraint, Custom, Element, Painter, Widget};
use std::cell::{Cell, RefCell};
use std::f64::consts::{PI, TAU};
use std::rc::Rc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Settled global pace multiplier (lengthens base loop periods without slowing morph, fade, or Braille).
pub(super) const MICRO_SPEED: f64 = 0.67;
/// Smooth cross-blend duration between settled activity states.
pub const ACTIVITY_MORPH: Duration = Duration::from_millis(300);
/// Soft fade-out duration when an activity line finishes.
pub const ACTIVITY_FADE: Duration = Duration::from_millis(280);
const RIGHT: f64 = 0.25;
const RING: [usize; 8] = [1, 2, 5, 8, 7, 6, 3, 0];

/// Clamps `value` to `[0.0, 1.0]`, mapping non-finite values to `0.0`.
pub(super) fn unit(value: f64) -> f64 {
    if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 }
}

/// Settled `Balanced` opacity curve: 18–78% neutral primary ink opacity with 0.84 gamma.
pub fn balanced_opacity(level: f64) -> f64 {
    0.18 + (0.78 - 0.18) * unit(level).powf(0.84)
}

/// `from` moved `amount` (0 to 1) of the way to `to`, opaque.
fn mix(from: Color, to: Color, amount: f64) -> Color {
    let amount = unit(amount);
    let channel = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * amount).round() as u8;
    Color::rgb(channel(from.r, to.r), channel(from.g, to.g), channel(from.b, to.b))
}

/// Session activity independent of the label displayed beside it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActivityState {
    #[default]
    Thinking,
    Reading,
    Running,
    Editing,
    Agents {
        agent_count: usize,
    },
    Retry,
    NeedsYou,
}

impl ActivityState {
    /// Whether this state uses amber warning ink instead of neutral primary ink.
    pub fn warning(self) -> bool {
        matches!(self, Self::Retry | Self::NeedsYou)
    }

    pub(super) fn normalized(self) -> Self {
        match self {
            Self::Agents { agent_count } => Self::Agents { agent_count: agent_count.clamp(1, 16) },
            _ => self,
        }
    }

    /// Loop period in milliseconds at the settled `0.67×` pace.
    pub fn period(self) -> f64 {
        let ms = match self {
            Self::Thinking => 2200.0,
            Self::Reading => 1300.0,
            Self::Running => 1100.0,
            Self::Editing => 1400.0,
            Self::Agents { .. } => 2000.0,
            Self::Retry => 3200.0,
            Self::NeedsYou => 2800.0,
        };
        ms / MICRO_SPEED
    }

    fn phase(self, elapsed: Duration) -> f64 {
        let phase = (millis(elapsed) / self.period()).rem_euclid(1.0);
        if phase.is_finite() { phase } else { 0.0 }
    }

    /// The ANSI fallback glyph at `elapsed` (80 ms Braille for the 5 working states, `↻` for Retry, `!` for NeedsYou).
    pub fn fallback_glyph(self, elapsed: Duration) -> &'static str {
        match self {
            Self::Retry => "↻",
            Self::NeedsYou => "!",
            _ => SPINNER_FRAMES[spinner_frame(SPINNER_FRAMES.len(), SPINNER_INTERVAL, elapsed)],
        }
    }

    pub(super) fn field(self, t: f64) -> Field {
        let mut dots = [0.0_f64; 9];
        match self {
            Self::Thinking => {
                dots[4] = 1.0;
                for i in [1, 3, 5, 7] {
                    dots[i] = 0.14 + 0.51 * breath(t);
                }
            }
            Self::Reading => {
                for (i, dot) in dots.iter_mut().enumerate() {
                    *dot = scan(t, (i % 3) as f64 / 2.0);
                }
            }
            Self::Running => {
                dots[4] = 0.18;
                for (i, slot) in RING.iter().enumerate() {
                    let behind = (8.0 * t - i as f64 + 2.0).rem_euclid(8.0) - 2.0;
                    let width = if behind < 0.0 { 0.96 } else { 2.72 };
                    dots[*slot] = bump(behind / width);
                }
            }
            Self::Editing => {
                for (i, dot) in dots.iter_mut().enumerate() {
                    let on = smootherstep(unit((t - i as f64 * 0.074) / 0.105));
                    let off = smootherstep(unit((t - 0.70 - (i / 3) as f64 * 0.055) / 0.19));
                    let head = (t - i as f64 * 0.074 - 0.09 + 0.5).rem_euclid(1.0) - 0.5;
                    *dot = 0.58 * on * (1.0 - off) + 0.46 * bump(head / 0.16);
                }
            }
            Self::Agents { agent_count: 1 } => {
                for (i, slot) in RING.iter().enumerate() {
                    let distance = (t * 8.0 - i as f64 + 4.0).rem_euclid(8.0) - 4.0;
                    dots[*slot] = (0.95 + 0.05 * breath(t)) * bump(distance / 1.36);
                }
            }
            Self::Agents { agent_count } => {
                for i in 0..agent_count.clamp(1, 16) {
                    let slot = [0, 8, 2, 6, 4, 1, 7, 3, 5][i % 9];
                    let pulse = breath(t * (1 + i % 2) as f64 + i as f64 * 0.381966);
                    dots[slot] = dots[slot].max(0.26 + 0.74 * pulse * pulse);
                }
            }
            Self::Retry => {
                dots[4] = 0.57 + 0.43 * beat(t);
                for i in [1, 3, 5, 7] {
                    dots[i] = 0.08 + 0.34 * beat(t);
                }
            }
            Self::NeedsYou => {
                dots[4] = 0.32;
                for i in [1, 3, 5, 7] {
                    dots[i] = 0.76 + 0.24 * breath(t);
                }
            }
        }
        Field { dots: dots.map(balanced_opacity), warning: self.warning() }
    }

    fn tide(self, t: f64, column: u32, width: u32) -> f64 {
        let x = f64::from(column) / f64::from(width.saturating_sub(1).max(1));
        match self {
            Self::Thinking => 0.90 * quiet_ink(t, column, width),
            Self::Reading => scan(t, x),
            Self::Running => bump(((t - 0.25 - x * 0.61 + 0.5).rem_euclid(1.0) - 0.5) / 0.32),
            Self::Editing => {
                let stroke = 0.09 + 8.0 * 0.074 * x;
                0.70 * bump((t - stroke) / 0.19) + 0.30 * quiet_ink(t, column, width)
            }
            Self::Agents { .. } => 0.16 + 0.64 * breath(t - x * 0.13),
            Self::Retry => 0.47 * beat(t),
            Self::NeedsYou => 0.56 * breath(t),
        }
    }
}

fn breath(phase: f64) -> f64 {
    0.5 - 0.5 * (TAU * phase).cos()
}

fn bump(distance: f64) -> f64 {
    if !distance.is_finite() || distance.abs() >= 1.0 { 0.0 } else { 0.5 + 0.5 * (PI * distance).cos() }
}

fn beat(t: f64) -> f64 {
    bump((t - 0.21) / 0.14) + 0.53 * bump((t - 0.43) / 0.10)
}

fn scan(t: f64, x: f64) -> f64 {
    bump(((t - (0.17 + 0.33 * x) + 0.5).rem_euclid(1.0) - 0.5) / 0.34)
}

/// Settled `QuietInk` wave at `Balanced` depth (0.44) and `Adaptive` wavelength.
fn quiet_ink(phase: f64, column: u32, width: u32) -> f64 {
    let span = f64::from(width.saturating_sub(1)).max(1.0);
    let elapsed = (phase - RIGHT).rem_euclid(1.0);
    let wavelength = (7.5 + span * 0.58).min(32.0);
    0.5 + 0.44 * (TAU * (elapsed - f64::from(column) / (wavelength * 1.35))).cos()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Field {
    pub dots: [f64; 9],
    pub warning: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FieldKey([u16; 9], bool);

impl Field {
    pub(super) fn key(self) -> FieldKey {
        FieldKey(self.dots.map(|dot| (unit(dot) * 65535.0).round() as u16), self.warning)
    }
}

/// Theme colors for one Living 3×3 + Quiet Ink line against an opaque resolved `background`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivityColors {
    pub ink: Color,
    pub text: Color,
    pub background: Color,
    pub warning: Color,
}

impl ActivityColors {
    pub fn new(theme: &Theme, background: Color) -> Self {
        Self { ink: theme.text.base, text: theme.text.muted, background, warning: theme.text.feedback.warning.base }
    }

    /// `(neutral_dot, amber_dot, light_background)` after the 4.5:1 contrast floor.
    pub fn palette(self) -> (Color, Color, bool) {
        let neutral = Ramp::quiet(self.ink, self.text, self.background, None);
        let amber = Ramp::quiet(self.ink, self.text, self.background, Some(self.warning));
        (neutral.at(1.0), amber.at(0.5), neutral.light())
    }
}

/// Cross-blends settled activity states over 300 ms and holds the final pose while fading out over 280 ms.
/// Callers (such as Quiet's live line) own any outer settle debounce.
pub struct Activity {
    current: ActivityState,
    changed: Option<Duration>,
    fade: Option<(Duration, Duration)>,
    /// Merged by normalized state so even a rapid burst holds at most 6 + 16 oscillators.
    from: Vec<(ActivityState, f64)>,
}

impl Activity {
    pub fn new(state: ActivityState) -> Self {
        Self { current: state.normalized(), changed: None, fade: None, from: Vec::new() }
    }

    pub fn is_fading(&self) -> bool {
        self.fade.is_some()
    }

    /// Discards any in-flight cross-blend so a disabled-animation render draws the exact current state at rest.
    fn settle(&mut self) {
        self.from.clear();
        self.changed = None;
    }

    fn fade_remaining(&self, now: Duration) -> Option<Duration> {
        let (_, end) = self.fade?;
        Some(end.saturating_sub(now))
    }

    /// Transitions immediately when still or waking from a fade-out, otherwise starts a 300 ms cross-blend.
    pub fn select(&mut self, state: ActivityState, now: Duration, moving: bool) {
        let state = state.normalized();
        if !moving || self.fade.is_some() {
            self.current = state;
            self.from.clear();
            self.changed = None;
            self.fade = None;
        } else if state != self.current {
            self.begin(state, now);
        }
    }

    /// Holds the pose at `now` while fading opacity to 0 over 280 ms. Repeated calls while moving never restart it.
    pub fn finish(&mut self, now: Duration, moving: bool) {
        if moving {
            self.fade.get_or_insert((now, now.saturating_add(ACTIVITY_FADE)));
        } else {
            self.fade = Some((now, now));
        }
    }

    fn begin(&mut self, state: ActivityState, now: Duration) {
        let amount = self.blend(now);
        self.from.retain_mut(|(_, weight)| {
            *weight *= 1.0 - amount;
            *weight > 0.0
        });
        if let Some((_, weight)) = self.from.iter_mut().find(|(prior, _)| *prior == self.current) {
            *weight += amount;
        } else if amount > 0.0 {
            self.from.push((self.current, amount));
        }
        self.changed = Some(now);
        self.current = state;
    }

    fn blend(&self, now: Duration) -> f64 {
        let Some(at) = self.changed else { return 1.0 };
        if now <= at {
            return 0.0;
        }
        let progress = millis(now.saturating_sub(at)) / millis(ACTIVITY_MORPH);
        if progress >= 1.0 { 1.0 } else { smootherstep(unit(progress)) }
    }

    pub fn frame(&self, now: Duration) -> ActivityFrame<'_> {
        let (now, opacity) = match self.fade {
            Some((frozen, end)) if now >= end => (frozen, 0.0),
            Some((frozen, end)) => {
                (frozen, smootherstep(unit(millis(end.saturating_sub(now)) / millis(ACTIVITY_FADE))))
            }
            None => (now, 1.0),
        };
        ActivityFrame { state: self.current, progress: self.blend(now), opacity, now, from: &self.from }
    }
}

/// A sampled Living 3×3 + Quiet Ink pose at one instant.
#[derive(Clone, Copy)]
pub struct ActivityFrame<'a> {
    pub state: ActivityState,
    pub progress: f64,
    pub opacity: f64,
    now: Duration,
    from: &'a [(ActivityState, f64)],
}

impl ActivityFrame<'_> {
    pub fn resting(&self) -> bool {
        self.opacity <= 0.0
    }

    pub(super) fn phase(&self) -> f64 {
        self.state.phase(self.now)
    }

    fn layers(&self) -> impl Iterator<Item = (ActivityState, f64, f64)> {
        let from = if self.progress < 1.0 { self.from } else { &[] };
        from.iter().map(|&(state, weight)| (state, state.phase(self.now), weight * (1.0 - self.progress))).chain([(
            self.state,
            self.phase(),
            self.progress,
        )])
    }

    /// Returns the 9 dot opacities (row-major) for inspection and tests.
    pub fn dots(&self) -> [f64; 9] {
        self.field().dots
    }

    pub(super) fn field(&self) -> Field {
        if self.progress >= 1.0 && self.opacity >= 1.0 {
            return self.state.field(self.phase());
        }
        let mut mixed = Field { dots: [0.0; 9], warning: self.state.warning() };
        for (state, phase, weight) in self.layers() {
            let layer = state.field(phase);
            for (dst, src) in mixed.dots.iter_mut().zip(layer.dots) {
                *dst += self.opacity * weight * src;
            }
        }
        mixed.dots = mixed.dots.map(unit);
        mixed
    }

    /// Paints the mark at `(x, y)` and the Quiet Ink label at `(x + 2, y)`. Returns the cell width painted.
    pub fn paint(
        &self,
        painter: &mut Painter<'_>,
        x: i32,
        y: i32,
        label: &str,
        colors: ActivityColors,
        sprites: Option<&ActivitySprites>,
    ) -> u32 {
        if self.resting() {
            return 0;
        }
        let ramp =
            Ramp::quiet(colors.ink, colors.text, colors.background, self.state.warning().then_some(colors.warning));
        if let Some(id) = sprites.and_then(|sprites| sprites.activity(self)) {
            painter.text(x, y, PLACEHOLDER_CELL, Style::new().fg(placeholder_color(id)));
        } else {
            let ink = mix(colors.background, ramp.at(1.0), self.opacity);
            painter.text(x, y, self.state.fallback_glyph(self.now), Style::new().fg(ink));
        }
        let label = label.trim_end();
        if label.is_empty() {
            return 1;
        }
        let label_ramp = ramp.quiet_label();
        let end = string_width(label) as u32;
        let mut column = 0_u32;
        for glyph in label.graphemes(true) {
            let level: f64 = self.layers().map(|(state, phase, weight)| weight * state.tide(phase, column, end)).sum();
            let ink = mix(colors.background, label_ramp.at(unit(level)), self.opacity);
            painter.text(x + 2 + column as i32, y, glyph, Style::new().fg(ink));
            column = column.saturating_add(glyph.width() as u32);
        }
        2 + column
    }
}

/// Host lookup called on paint: `(target, dimmed)` where `dimmed` falls back to ANSI so the cell dims under backdrops.
pub type TargetFn = Box<dyn Fn() -> (Option<KittyTarget>, bool)>;

struct Driver {
    app: App,
    /// Animated elapsed time, advancing against `app.now()` only while `running()` is true.
    clock: Cell<Duration>,
    /// Last `app.now()` folded into `clock`, cleared while animations are paused or inactive.
    synced: Cell<Option<Instant>>,
    drawn: Cell<u64>,
    framing: Cell<bool>,
    parked: Cell<bool>,
    active: Cell<bool>,
    rest_gen: Cell<u64>,
    fade_timer: Cell<Option<TimerId>>,
    activity: RefCell<Activity>,
    handoff: Cell<Option<(Duration, Duration)>>,
    label: RefCell<String>,
    colors: Cell<ActivityColors>,
    sprites: Rc<ActivitySprites>,
    resolve: TargetFn,
    on_rest: Rc<dyn Fn()>,
}

impl Driver {
    /// Current animated clock, synced to `app.now()` so timer-triggered morphs and fades measure from when they start
    /// even if no frame rendered since the previous tick.
    fn now(&self) -> Duration {
        if !running() {
            self.synced.set(None);
            return self.clock.get();
        }
        let now = self.app.now();
        let clock = match self.synced.get() {
            Some(prev) if now < prev => return self.clock.get(),
            Some(prev) => self.clock.get().saturating_add(now.saturating_duration_since(prev)),
            None => self.clock.get(),
        };
        self.synced.set(Some(now));
        self.clock.set(clock);
        clock
    }

    fn cancel_fade_timer(&self) {
        if let Some(id) = self.fade_timer.take() {
            self.app.cancel_timer(id);
        }
    }

    fn schedule_fade_deadline(self: &Rc<Self>, remaining: Duration) {
        self.cancel_fade_timer();
        if remaining.is_zero() {
            self.rest();
            return;
        }
        let generation = self.rest_gen.get();
        let weak = Rc::downgrade(self);
        let id = self.app.set_timeout(remaining + Duration::from_millis(1), move |_| {
            let Some(driver) = weak.upgrade() else { return };
            driver.fade_timer.set(None);
            if driver.rest_gen.get() != generation || !driver.active.get() {
                return;
            }
            if !running() || driver.activity.borrow().frame(driver.now()).resting() {
                driver.rest();
            }
        });
        self.fade_timer.set(Some(id));
    }

    /// Settles to a deterministic static phase-0 frame when animations are disabled. Returns `true` if a fade ended.
    fn freeze_still(self: &Rc<Self>) -> bool {
        self.cancel_fade_timer();
        self.clock.set(Duration::ZERO);
        self.synced.set(None);
        self.handoff.set(None);
        let mut activity = self.activity.borrow_mut();
        if activity.is_fading() {
            activity.finish(Duration::ZERO, false);
            drop(activity);
            self.rest();
            return true;
        }
        activity.settle();
        false
    }

    fn handoff_level(&self, now: Duration) -> f64 {
        let Some((start, duration)) = self.handoff.get() else { return 1.0 };
        if duration.is_zero() {
            return 1.0;
        }
        let elapsed = now.saturating_sub(start);
        if elapsed >= duration { 1.0 } else { smootherstep(unit(millis(elapsed) / millis(duration))) }
    }

    fn start(self: &Rc<Self>) {
        if !self.active.get() || !running() || self.framing.get() {
            return;
        }
        self.drawn.set(self.app.frame_number());
        self.framing.set(true);
        let weak = Rc::downgrade(self);
        self.app.animate(move |cx, _| {
            let Some(driver) = weak.upgrade() else { return false };
            let keep = driver.step(cx.app().frame_number());
            if !keep {
                driver.framing.set(false);
            }
            keep
        });
    }

    fn step(self: &Rc<Self>, frame_number: u64) -> bool {
        if !self.active.get() {
            return false;
        }
        if !running() {
            let _ = self.freeze_still();
            return false;
        }
        if self.drawn.get() < frame_number {
            self.parked.set(true);
            let remaining =
                self.activity.borrow().is_fading().then(|| self.activity.borrow().fade_remaining(self.now())).flatten();
            if let Some(remaining) = remaining {
                self.schedule_fade_deadline(remaining);
            } else {
                self.synced.set(None);
            }
            return false;
        }
        let next = self.now();
        if let Some((start, duration)) = self.handoff.get()
            && next.saturating_sub(start) >= duration
        {
            self.handoff.set(None);
        }
        if self.activity.borrow().is_fading() && self.activity.borrow().frame(next).resting() {
            self.rest();
            return false;
        }
        true
    }

    fn rest(self: &Rc<Self>) {
        self.cancel_fade_timer();
        if !self.active.replace(false) {
            return;
        }
        self.parked.set(false);
        self.synced.set(None);
        self.handoff.set(None);
        self.label.borrow_mut().clear();
        let generation = self.rest_gen.get();
        let weak = Rc::downgrade(self);
        self.app.defer(move |_| {
            if let Some(driver) = weak.upgrade()
                && driver.rest_gen.get() == generation
                && !driver.active.get()
            {
                (driver.on_rest)();
            }
        });
    }
}

/// Self-driving single-row Living 3×3 + Quiet Ink widget. Registers zero timers when hidden, resting, or with
/// `animations: false`, and pauses automatically while culled or clipped out of view.
impl Drop for Driver {
    fn drop(&mut self) {
        self.cancel_fade_timer();
    }
}

struct LineView(Rc<Driver>);

#[derive(Clone)]
pub struct ActivityLine {
    widget: Custom<LineView>,
    driver: Rc<Driver>,
}

impl ActivityLine {
    pub fn new(
        app: &App,
        colors: ActivityColors,
        sprites: Rc<ActivitySprites>,
        resolve: TargetFn,
        on_rest: impl Fn() + 'static,
    ) -> Self {
        let driver = Rc::new(Driver {
            app: app.clone(),
            clock: Cell::new(Duration::ZERO),
            synced: Cell::new(None),
            drawn: Cell::new(0),
            framing: Cell::new(false),
            parked: Cell::new(false),
            active: Cell::new(false),
            rest_gen: Cell::new(0),
            fade_timer: Cell::new(None),
            activity: RefCell::new(Activity::new(ActivityState::Thinking)),
            handoff: Cell::new(None),
            label: RefCell::default(),
            colors: Cell::new(colors),
            sprites,
            resolve,
            on_rest: Rc::new(on_rest),
        });
        let widget = Custom::measured(app, LineView(driver.clone()));
        Self { widget, driver }
    }

    /// Shows `state` and `label`, morphing over 300 ms when already live and animations are enabled.
    pub fn show(&self, state: ActivityState, label: String, colors: ActivityColors) {
        let moving = running();
        let normalized = state.normalized();
        self.driver.rest_gen.set(self.driver.rest_gen.get().wrapping_add(1));
        self.driver.cancel_fade_timer();
        let was_active = self.driver.active.replace(true);
        if !was_active {
            self.driver.parked.set(false);
        }
        let color_changed = self.driver.colors.replace(colors) != colors;
        let mut current_label = self.driver.label.borrow_mut();
        let label_changed = *current_label != label;
        if label_changed {
            *current_label = label;
        }
        drop(current_label);
        let mut activity = self.driver.activity.borrow_mut();
        let state_changed = !was_active || activity.is_fading() || activity.current != normalized;
        let mut settled_still = false;
        if !moving {
            self.driver.clock.set(Duration::ZERO);
            self.driver.synced.set(None);
            self.driver.handoff.set(None);
            if activity.changed.is_some() || activity.is_fading() || !was_active || activity.current != normalized {
                *activity = Activity::new(normalized);
                settled_still = true;
            }
        } else if !was_active {
            self.driver.clock.set(Duration::ZERO);
            self.driver.synced.set(Some(self.driver.app.now()));
            *activity = Activity::new(normalized);
            self.driver.handoff.set(None);
        } else if state_changed {
            let now = if self.driver.parked.get() {
                self.driver.synced.set(None);
                self.driver.clock.get()
            } else {
                self.driver.now()
            };
            activity.select(normalized, now, true);
        }
        drop(activity);
        if !was_active || !self.driver.parked.get() {
            self.driver.start();
        }
        if color_changed || label_changed || state_changed || settled_still {
            self.touch();
        }
    }

    /// Updates theme colors in place (including while fading out).
    pub fn set_colors(&self, colors: ActivityColors) {
        if self.driver.colors.replace(colors) != colors && self.driver.active.get() {
            self.touch();
        }
    }

    /// Fades the live line in from the background over `duration` (no-op while hidden, fading out, or still).
    pub fn fade_in(&self, duration: Duration) {
        if !self.driver.active.get() || !running() || self.driver.activity.borrow().is_fading() || duration.is_zero() {
            return;
        }
        if self.driver.parked.get() {
            self.driver.synced.set(None);
            self.driver.handoff.set(Some((self.driver.clock.get(), duration)));
        } else {
            self.driver.handoff.set(Some((self.driver.now(), duration)));
            self.driver.start();
        }
        self.touch();
    }

    /// Begins the 280 ms soft fade-out, calling `on_rest` once hidden.
    pub fn finish(&self) {
        if !self.driver.active.get() {
            return;
        }
        if !running() {
            self.driver.rest();
            self.touch();
            return;
        }
        let now = self.driver.now();
        self.driver.activity.borrow_mut().finish(now, true);
        self.driver.start();
        self.touch();
    }

    /// Whether the line is currently shown (including while fading out).
    pub fn is_active(&self) -> bool {
        self.driver.active.get()
    }

    /// Hides immediately without invoking `on_rest` (used for permission/question docks and drop).
    pub fn hide(&self) {
        self.driver.rest_gen.set(self.driver.rest_gen.get().wrapping_add(1));
        self.driver.cancel_fade_timer();
        let was_active = self.driver.active.replace(false);
        self.driver.parked.set(false);
        self.driver.synced.set(None);
        self.driver.handoff.set(None);
        self.driver.label.borrow_mut().clear();
        if was_active {
            self.touch();
        }
    }

    fn touch(&self) {
        self.widget.update(|_| {});
    }
}

impl Component for LineView {
    fn paint(&self, painter: &mut Painter<'_>) {
        self.0.paint(painter);
    }

    fn measure(&self, width: Constraint, height: Constraint) -> (f32, f32) {
        self.0.measure(width, height)
    }
}

impl Driver {
    fn paint(self: &Rc<Self>, painter: &mut Painter<'_>) {
        if !self.active.get() {
            return;
        }
        let (_, _, width, height) = painter.visible_rect();
        if width == 0 || height == 0 {
            if !self.activity.borrow().is_fading() {
                self.parked.set(true);
                self.synced.set(None);
            }
            return;
        }
        let moving = running();
        if !moving {
            if self.freeze_still() {
                return;
            }
        } else {
            self.cancel_fade_timer();
            self.parked.set(false);
        }
        let clock = self.now();
        self.drawn.set(self.app.frame_number());
        if moving && !self.framing.get() {
            self.start();
        }
        let colors = self.colors.get();
        let (target, dimmed) = (self.resolve)();
        let activity = self.activity.borrow();
        let mut frame = activity.frame(clock);
        if frame.resting() {
            drop(activity);
            self.rest();
            return;
        }
        frame.opacity *= self.handoff_level(clock);
        let ready = self.sprites.pump(frame.state, colors, target, moving && !dimmed);
        let sprites = (ready && !dimmed).then_some(self.sprites.as_ref());
        if frame.resting() {
            return;
        }
        let label = self.label.borrow();
        frame.paint(painter, 0, 0, &label, colors, sprites);
    }

    fn measure(&self, width: Constraint, height: Constraint) -> (f32, f32) {
        let cells = if !self.active.get() {
            0
        } else {
            let label = self.label.borrow();
            let trimmed = label.trim_end();
            if trimmed.is_empty() { 1 } else { 2 + string_width(trimmed) }
        };
        (width.apply(cells as f32), height.apply(1.0))
    }
}

impl Widget for ActivityLine {
    fn element(&self) -> &Element {
        self.widget.element()
    }
}
