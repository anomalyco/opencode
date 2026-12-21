use super::activity::ActivityState;
use super::kitty_sprite::{ActivitySprites, ActivityTick, KittyTarget, resolve_spinner_ink};
use super::text::{paint_shaded, shimmer_strength_at};
use super::{Motion, OneCellMotion, channels, millis, one_cell_frame, rgba, running};
use opentui::App;
use opentui::prelude::*;
use opentui::widget::{Component, Constraint, Custom, Element, Painter, Widget};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

type AppKey = (u64, u32, u32);
type SpinnerResolve = Rc<dyn Fn() -> (Option<KittyTarget>, Color, Color)>;
type SpinnerRelease = Rc<dyn Fn(bool)>;

/// Per-`App` Kitty 3×3 replacement provider for default Braille [`Spinner`] instances.
#[derive(Clone)]
pub struct SpinnerHook {
    pub sprites: Rc<ActivitySprites>,
    /// Returns `(target, default_neutral_ink, background)` on demand (no dim suppression: dialog spinners are foreground).
    pub resolve: SpinnerResolve,
    /// Optional host callback run after `sprites.release()` with whether queued deletions flushed cleanly.
    pub on_release: Option<SpinnerRelease>,
}

thread_local! {
    static HOOKS: RefCell<HashMap<AppKey, SpinnerHook>> = RefCell::default();
}

fn app_key(app: &App) -> AppKey {
    let h = app.session().handle();
    (h.context_id, h.slot, h.generation)
}

/// Installs or removes the per-`App` Kitty 3×3 spinner hook (thread-local and keyed by session handle so parallel
/// tests never bleed into each other).
pub fn set_spinner_hook(app: &App, hook: Option<SpinnerHook>) {
    let key = app_key(app);
    let old = HOOKS.with_borrow_mut(|hooks| match hook {
        Some(hook) => hooks.insert(key, hook),
        None => hooks.remove(&key),
    });
    drop(old);
    app.request_redraw();
}

fn spinner_hook(app: &App) -> Option<SpinnerHook> {
    let key = app_key(app);
    HOOKS.with_borrow(|hooks| hooks.get(&key).cloned())
}

fn is_default_braille<S: AsRef<str>>(frames: &[S]) -> bool {
    frames.len() == SPINNER_FRAMES.len()
        && (frames.iter().zip(SPINNER_FRAMES).all(|(a, b)| a.as_ref() == b)
            || frames.iter().zip(SPINNER_FRAMES_LOW).all(|(a, b)| a.as_ref() == b))
}

pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// [`SPINNER_FRAMES`] one dot row lower (rows 2 to 4 of the braille cell rather than 1 to 3), so the spinner sits on
/// the line of the text beside it instead of floating above it: the same ten steps.
pub const SPINNER_FRAMES_LOW: [&str; 10] = ["⠖", "⠲", "⢲", "⢰", "⣰", "⣠", "⣄", "⣆", "⡆", "⡖"];
pub const SPINNER_INTERVAL: Duration = Duration::from_millis(80);

/// The frame index a spinner shows after running for `elapsed`.
pub fn spinner_frame(frames: usize, interval: Duration, elapsed: Duration) -> usize {
    if frames == 0 || interval.is_zero() {
        return 0;
    }
    (elapsed.as_nanos() / interval.as_nanos()) as usize % frames
}

/// A color per glyph: `(frame, glyph, frames, glyphs)`, as the TypeScript `ColorGenerator`.
pub type ColorFn = Rc<dyn Fn(usize, usize, usize, usize) -> Color>;

#[derive(Clone)]
pub enum SpinnerColor {
    Solid(Color),
    Each(ColorFn),
}

impl From<Color> for SpinnerColor {
    fn from(color: Color) -> Self {
        Self::Solid(color)
    }
}

impl SpinnerColor {
    fn base(&self) -> Color {
        match self {
            Self::Solid(color) => *color,
            Self::Each(_) => Color::DEFAULT_FOREGROUND,
        }
    }
}

/// A spinner with an optional label, the TUI's `Spinner`: glyph, a gap, then the label, in one color. With a
/// shimmer color the whole line shimmers. With animations off it shows the still glyph (`⋯`) and the label.
///
/// ```ignore
/// let working = Spinner::new(&app).color(theme.text.muted).label("Thinking");
/// row.add(&working);
/// ```
#[derive(Clone)]
pub struct Spinner {
    widget: Custom<SpinnerView>,
    app: App,
}

struct SpinnerView {
    app: App,
    glyphs: Vec<Vec<String>>,
    default_braille: bool,
    drawn: Rc<Cell<u64>>,
    kitty_tick: Rc<RefCell<Option<ActivityTick>>>,
    claimed: Cell<bool>,
    claimed_sprites: RefCell<Option<Rc<ActivitySprites>>>,
    claimed_release: RefCell<Option<SpinnerRelease>>,
    interval: Duration,
    color: SpinnerColor,
    label: Option<String>,
    shimmer: Option<Color>,
    animations: Rc<Cell<bool>>,
    still: String,
    motion: Rc<Motion>,
    /// A sequenced one-cell motion and the age it starts at: its frame and level follow the time, not the glyphs.
    sequence: Option<(OneCellMotion, Duration)>,
}

impl SpinnerView {
    fn stop_kitty_tick(&self) {
        let old = self.kitty_tick.borrow_mut().take();
        drop(old);
    }

    fn release_claim(&self) {
        self.stop_kitty_tick();
        let on_release = self.claimed_release.borrow_mut().take();
        if self.claimed.replace(false)
            && let Some(sprites) = self.claimed_sprites.borrow_mut().take()
        {
            let flushed = sprites.release();
            if let Some(on_release) = on_release {
                on_release(flushed);
            }
        }
    }
}

impl Drop for SpinnerView {
    fn drop(&mut self) {
        self.release_claim();
    }
}

impl Spinner {
    pub fn new(app: &App) -> Self {
        let view = SpinnerView {
            app: app.clone(),
            glyphs: split(&SPINNER_FRAMES),
            default_braille: true,
            drawn: Rc::new(Cell::new(0)),
            kitty_tick: Rc::default(),
            claimed: Cell::new(false),
            claimed_sprites: RefCell::new(None),
            claimed_release: RefCell::new(None),
            interval: SPINNER_INTERVAL,
            color: SpinnerColor::Solid(Color::DEFAULT_FOREGROUND),
            label: None,
            shimmer: None,
            animations: Rc::new(Cell::new(true)),
            still: "⋯".to_owned(),
            motion: Motion::new(app, false, None, None, Duration::ZERO),
            sequence: None,
        };
        let spinner = Self { widget: Custom::measured(app, view).shrink(0.0), app: app.clone() };
        spinner.restart();
        spinner
    }

    /// A one-cell motion (`OneCellSpinner`), each frame at its level's share of `color`'s alpha. A [sequenced]
    /// motion plays its intro and pace from [`Self::age`] on, ticking as often as TS does.
    ///
    /// [sequenced]: OneCellMotion::sequenced
    pub fn one_cell(app: &App, motion: &OneCellMotion, color: Color) -> Self {
        let clip = &motion.clip;
        let interval = match motion.sequenced() {
            true => (clip.interval / motion.pace.map_or(1.0, |pace| pace.initial)).clamp(1000.0 / 60.0, 40.0),
            false => clip.interval,
        };
        let spinner = Self::new(app)
            .frames(&clip.frames)
            .interval(Duration::from_secs_f64(interval / 1000.0))
            .color(one_cell_color(motion, color))
            .still("\u{25aa}");
        let sequence = motion.sequenced().then(|| (motion.clone(), Duration::ZERO));
        spinner.widget.update(|view| view.sequence = sequence);
        spinner
    }

    /// Where a sequenced one-cell motion starts: the time its work has run so far.
    pub fn age(self, age: Duration) -> Self {
        self.widget.update(|view| {
            if let Some(sequence) = view.sequence.as_mut() {
                sequence.1 = age;
            }
        });
        self
    }

    /// Replaces the frames and starts over at the first.
    pub fn frames<S: AsRef<str>>(self, frames: &[S]) -> Self {
        let default_braille = is_default_braille(frames);
        self.widget.update(|view| {
            view.glyphs = split(frames);
            view.default_braille = default_braille;
            if !default_braille {
                view.release_claim();
            }
            view.motion.clock.set(Duration::ZERO);
        });
        self.restart();
        self
    }

    pub fn interval(self, interval: Duration) -> Self {
        self.widget.update(|view| view.interval = interval);
        self.restart();
        self
    }

    pub fn color(self, color: impl Into<SpinnerColor>) -> Self {
        self.set_color(color);
        self
    }

    pub fn set_color(&self, color: impl Into<SpinnerColor>) {
        let color = color.into();
        self.widget.update(|view| view.color = color);
    }

    pub fn label(self, label: impl Into<String>) -> Self {
        self.set_label(Some(label.into()));
        self
    }

    pub fn set_label(&self, label: Option<String>) {
        // A labeled spinner may shrink to wrap its text; a bare one, or one with an empty label, must not round to zero
        // width beside a sibling.
        self.widget.shrink(if label.as_deref().is_some_and(|label| !label.is_empty()) { 1.0 } else { 0.0 });
        self.widget.update(|view| view.label = label);
    }

    /// Shimmers the glyph and label toward `color`, as `<Spinner shimmer>` does.
    pub fn shimmer(self, color: Option<Color>) -> Self {
        self.set_shimmer(color);
        self
    }

    pub fn set_shimmer(&self, color: Option<Color>) {
        self.widget.update(|view| view.shimmer = color);
        self.restart();
    }

    /// The glyph shown with animations off; `⋯` by default.
    pub fn still(self, still: impl Into<String>) -> Self {
        let still = still.into();
        self.widget.update(|view| view.still = still);
        self
    }

    /// Its own switch, over the thread's ([`running`](super::running)): off holds it still whatever the thread's.
    pub fn animations(self, enabled: bool) -> Self {
        self.set_animations(enabled);
        self
    }

    pub fn set_animations(&self, enabled: bool) {
        if self.widget.with(|view| view.animations.get()) == enabled {
            return;
        }
        self.widget.update(|view| {
            view.animations.set(enabled);
            if !enabled {
                view.stop_kitty_tick();
            }
        });
        self.restart();
    }

    /// The frame index on screen.
    pub fn frame(&self) -> usize {
        self.widget.with(SpinnerView::frame)
    }

    /// Replaces the motion, which ends the old one, with the one the settings need: a shimmer moves on every frame,
    /// a stepped spinner one interval per tick.
    fn restart(&self) {
        let motion = self.widget.update(|view| {
            let moving = view.animations.get()
                && (view.shimmer.is_some() || (view.glyphs.len() > 1 && !view.interval.is_zero()));
            let step = view.shimmer.is_none().then_some(view.interval);
            view.motion = Motion::new(&self.app, moving, step, None, view.motion.clock.get());
            view.motion.clone()
        });
        motion.follow(&self.widget);
    }
}

impl SpinnerView {
    /// Whether it moves: its own switch and the thread's.
    fn moving(&self) -> bool {
        self.animations.get() && running()
    }

    fn frame(&self) -> usize {
        spinner_frame(self.glyphs.len(), self.interval, self.motion.clock.get())
    }

    fn line(&self) -> String {
        let glyph = if self.moving() { self.glyphs.get(self.frame()).map(|glyphs| glyphs.concat()) } else { None };
        let glyph = glyph.unwrap_or_else(|| self.still.clone());
        match &self.label {
            Some(label) => format!("{glyph} {label}"),
            None => glyph,
        }
    }
}

impl Component for SpinnerView {
    fn paint(&self, painter: &mut Painter<'_>) {
        let (_, _, vis_w, vis_h) = painter.visible_rect();
        if vis_w == 0 || vis_h == 0 {
            return;
        }
        let base = self.color.base();
        if self.default_braille
            && self.sequence.is_none()
            && self.shimmer.is_none()
            && self.interval == SPINNER_INTERVAL
            && self.still == "⋯"
            && matches!(self.color, SpinnerColor::Solid(_))
            && let Some(hook) = spinner_hook(&self.app)
        {
            let (target, neutral, background) = (hook.resolve)();
            if target.is_some() {
                if self.claimed_sprites.borrow().as_ref().is_some_and(|prev| !Rc::ptr_eq(prev, &hook.sprites)) {
                    self.release_claim();
                }
                self.drawn.set(self.app.frame_number());
                if !self.claimed.replace(true) {
                    hook.sprites.acquire();
                    *self.claimed_sprites.borrow_mut() = Some(hook.sprites.clone());
                    *self.claimed_release.borrow_mut() = hook.on_release.clone();
                }
                let moving = self.moving();
                let ink = resolve_spinner_ink(base, neutral);
                let ready = hook.sprites.pump_colored(ActivityState::Thinking, ink, background, target, moving);
                let phase = if moving { hook.sprites.phase(ActivityState::Thinking, self.app.now()) } else { 0.0 };
                if ready
                    && let Some((cell, fg)) =
                        hook.sprites.steady_placeholder(ActivityState::Thinking, phase, ink, background, 1.0)
                {
                    // Hand timing over to the single shared ActivitySprites ticker so all spinners repaint in lockstep.
                    self.motion.stop();
                    if moving {
                        if self.kitty_tick.borrow().is_none() {
                            let drawn = Rc::downgrade(&self.drawn);
                            let anim = Rc::downgrade(&self.animations);
                            let slot = Rc::downgrade(&self.kitty_tick);
                            *self.kitty_tick.borrow_mut() = Some(hook.sprites.subscribe(move |cx| {
                                let keep = running()
                                    && anim.upgrade().is_some_and(|a| a.get())
                                    && drawn.upgrade().is_some_and(|d| d.get() >= cx.app().frame_number());
                                if !keep && let Some(slot) = slot.upgrade() {
                                    let old = slot.borrow_mut().take();
                                    drop(old);
                                }
                                keep
                            }));
                        }
                    } else {
                        self.stop_kitty_tick();
                    }
                    painter.text(0, 0, cell, Style::new().fg(fg).bg(Color::TRANSPARENT));
                    if let Some(label) = &self.label
                        && !label.is_empty()
                    {
                        painter.text(2, 0, label, Style::new().fg(base).bg(Color::TRANSPARENT));
                    }
                    return;
                }
                self.stop_kitty_tick();
            } else {
                self.release_claim();
            }
        } else {
            self.release_claim();
        }
        self.motion.paint(painter);
        if !self.moving() {
            painter.text(0, 0, &self.line(), Style::new().fg(base).bg(Color::TRANSPARENT));
            return;
        }
        if let Some(shimmer) = self.shimmer {
            let elapsed = millis(self.motion.clock.get());
            paint_shaded(painter, &self.line(), base, shimmer, |column, end| shimmer_strength_at(elapsed, column, end));
            return;
        }
        if let Some((motion, age)) = &self.sequence {
            let frame = one_cell_frame(motion, millis(*age + self.motion.clock.get()));
            let [r, g, b, a] = channels(base);
            painter.text(0, 0, &frame.glyph, Style::new().fg(rgba(r, g, b, a * frame.level)).bg(Color::TRANSPARENT));
            return;
        }
        let index = self.frame();
        let Some(glyphs) = self.glyphs.get(index) else { return };
        let mut x = 0;
        for (char, glyph) in glyphs.iter().enumerate() {
            let color = match &self.color {
                SpinnerColor::Solid(color) => *color,
                SpinnerColor::Each(color) => color(index, char, self.glyphs.len(), glyphs.len()),
            };
            // A transparent background makes OpenTUI blend translucent glyphs with the underlying cell.
            painter.text(x, 0, glyph, Style::new().fg(color).bg(Color::TRANSPARENT));
            x += painter.text_width(glyph) as i32;
        }
        if let Some(label) = &self.label {
            painter.text(
                frame_width(painter, &self.glyphs) as i32 + 1,
                0,
                label,
                Style::new().fg(base).bg(Color::TRANSPARENT),
            );
        }
    }

    fn measure(&self, width: Constraint, height: Constraint) -> (f32, f32) {
        let text = |text: &str| unicode_width::UnicodeWidthStr::width(text) as f32;
        let glyph = if self.moving() {
            self.glyphs.iter().map(|glyphs| text(&glyphs.concat())).fold(0.0, f32::max)
        } else {
            text(&self.still)
        };
        let label = self.label.as_deref().map_or(0.0, |label| 1.0 + text(label));
        (width.apply(glyph + label), height.apply(1.0))
    }
}

/// The color of a [`Spinner::one_cell`] in `color`: a sequenced motion applies its levels as it paints.
pub fn one_cell_color(motion: &OneCellMotion, color: Color) -> SpinnerColor {
    match motion.clip.levels.clone().filter(|_| !motion.sequenced()) {
        Some(levels) => {
            let [r, g, b, a] = channels(color);
            SpinnerColor::Each(Rc::new(move |frame, _, _, _| rgba(r, g, b, a * levels[frame])))
        }
        None => SpinnerColor::Solid(color),
    }
}

fn frame_width(painter: &Painter<'_>, glyphs: &[Vec<String>]) -> u32 {
    glyphs.iter().map(|glyphs| glyphs.iter().map(|glyph| painter.text_width(glyph)).sum()).max().unwrap_or(0)
}

/// Each frame as its characters. Spinner frames are single code points or simple sequences of them.
fn split<S: AsRef<str>>(frames: &[S]) -> Vec<Vec<String>> {
    frames.iter().map(|frame| frame.as_ref().chars().map(String::from).collect()).collect()
}

impl Widget for Spinner {
    fn element(&self) -> &Element {
        self.widget.element()
    }
}
