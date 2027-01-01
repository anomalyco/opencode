//! Playback state and the transport row of one video (`packages/tui/src/component/media/seek-bar.tsx`): the play
//! button, the elapsed time, the seek bar, the total time, and toggles.

use std::path::PathBuf;
use std::time::Instant;

use opencode_tui_ui::theme::ActionStates;
use opentui::app::TimerId;
use opentui::native::VideoInfo;
use opentui::style::{Span, Style};
use opentui::widget::{VideoEvent, VideoView};

use super::tile::{format_duration, on_click};
use super::viewer::Playback;
use crate::prelude::*;

/// Scrubbing seeks at most this often, or less often when seeks are slow.
const SEEK_INTERVAL: Duration = Duration::from_millis(120);

/// `createSeekThrottle`: calls `run` with the latest time `rest` after the last push, and at most once per interval:
/// [`SEEK_INTERVAL`], or twice the time the last call took. It never calls `run` twice in a row with the same time,
/// since OpenTUI decodes even an unchanged seek again.
pub struct Throttle {
    app: App,
    this: Weak<Throttle>,
    run: Box<dyn Fn(f64)>,
    rest: Duration,
    timer: Cell<Option<TimerId>>,
    pending: Cell<Option<f64>>,
    last: Cell<Option<f64>>,
    next: Cell<Option<Instant>>,
}

impl Throttle {
    pub fn new(app: &App, rest: Duration, run: impl Fn(f64) + 'static) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            app: app.clone(),
            this: this.clone(),
            run: Box::new(run),
            rest,
            timer: Cell::new(None),
            pending: Cell::new(None),
            last: Cell::new(None),
            next: Cell::new(None),
        })
    }

    /// The time of the call waiting for its turn.
    pub fn pending(&self) -> Option<f64> {
        self.pending.get()
    }

    pub fn last(&self) -> Option<f64> {
        self.last.get()
    }

    pub fn push(&self, time: f64) {
        self.pending.set(Some(time));
        // Without a rest, a scheduled call keeps its time; with one, each push restarts the wait.
        if self.timer.get().is_some() && self.rest.is_zero() {
            return;
        }
        if let Some(timer) = self.timer.take() {
            self.app.cancel_timer(timer);
        }
        let now = self.app.now();
        let wait = self.next.get().map_or(Duration::ZERO, |next| next.saturating_duration_since(now)).max(self.rest);
        if wait.is_zero() {
            return self.flush(time);
        }
        let weak = self.this.clone();
        let timer = self.app.set_timeout(wait, move |_| {
            if let Some(throttle) = weak.upgrade() {
                throttle.timer.set(None);
                if let Some(time) = throttle.pending.get() {
                    throttle.flush(time);
                }
            }
        });
        self.timer.set(Some(timer));
    }

    /// Calls `run` with `time` now, dropping a pending call.
    pub fn flush(&self, time: f64) {
        self.cancel();
        if self.last.replace(Some(time)) == Some(time) {
            return;
        }
        let started = self.app.now();
        (self.run)(time);
        let took = self.app.now().saturating_duration_since(started);
        self.next.set(Some(started + SEEK_INTERVAL.max(took * 2)));
    }

    pub fn cancel(&self) {
        if let Some(timer) = self.timer.take() {
            self.app.cancel_timer(timer);
        }
        self.pending.set(None);
    }

    /// Forgets the last time, once something else may have moved the player.
    pub fn reset(&self) {
        self.last.set(None);
    }
}

impl Drop for Throttle {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            self.app.cancel_timer(timer);
        }
    }
}

/// `createTransport`: playback state and controls for one player.
#[derive(Clone)]
pub struct Transport(Rc<TransportInner>);

pub struct TransportInner {
    player: RefCell<Option<VideoView>>,
    path: RefCell<Option<PathBuf>>,
    info: Cell<Option<VideoInfo>>,
    time: Cell<f64>,
    playing: Cell<bool>,
    tier: Cell<u32>,
    scrub: Cell<Option<f64>>,
    seeker: Rc<Throttle>,
    changed: RefCell<Vec<Rc<dyn Fn()>>>,
}

impl Transport {
    pub fn new(app: &App) -> Self {
        Self(Rc::new_cyclic(|this: &Weak<TransportInner>| {
            let this = this.clone();
            TransportInner {
                player: RefCell::default(),
                path: RefCell::default(),
                info: Cell::new(None),
                time: Cell::new(0.0),
                playing: Cell::new(false),
                tier: Cell::new(0),
                scrub: Cell::new(None),
                seeker: Throttle::new(app, Duration::ZERO, move |target| {
                    let Some(inner) = this.upgrade() else { return };
                    let player = inner.player.borrow().clone();
                    if let Some(player) = player {
                        player.seek(Duration::from_secs_f64(target));
                        inner.time.set(current(&player));
                    }
                    inner.notify();
                }),
                changed: RefCell::default(),
            }
        }))
    }

    /// Calls `changed` after each change of the state.
    pub fn on_change(&self, changed: impl Fn() + 'static) {
        self.0.changed.borrow_mut().push(Rc::new(changed));
    }

    /// Follows `video`, which opened `path` with `info`, and applies `start`: its time, and paused unless it plays.
    pub fn attach(&self, video: &VideoView, path: PathBuf, info: VideoInfo, start: Playback) {
        let weak = Rc::downgrade(&self.0);
        video.on_event(move |_, event| {
            let Some(inner) = weak.upgrade() else { return };
            let player = inner.player.borrow().clone();
            match event {
                VideoEvent::Play => inner.playing.set(true),
                VideoEvent::Pause => inner.playing.set(false),
                VideoEvent::Ended => inner.playing.set(player.as_ref().is_some_and(VideoView::is_playing)),
                VideoEvent::Time(time) => {
                    inner.time.set(time.as_secs_f64());
                    inner.tier.set(player.as_ref().and_then(VideoView::state).map_or(0, |state| state.quality_tier));
                    // Playback moves the player away from the last seek, so a seek to that time again is no repeat.
                    if inner.playing.get() {
                        inner.seeker.reset();
                    }
                }
                _ => return,
            }
            inner.notify();
        });
        *self.0.player.borrow_mut() = Some(video.clone());
        *self.0.path.borrow_mut() = Some(path);
        if let Some(time) = start.time.filter(|time| *time > 0.0) {
            video.seek(Duration::from_secs_f64(time.min(info.duration.as_secs_f64())));
        }
        if start.playing == Some(false) {
            video.pause();
        } else {
            video.play();
        }
        self.0.time.set(current(video));
        // The metadata comes last, so what follows it sees the start time and state applied.
        self.0.info.set(Some(info));
        self.0.notify();
    }

    pub fn player(&self) -> Option<VideoView> {
        self.0.player.borrow().clone()
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.0.path.borrow().clone()
    }

    pub fn info(&self) -> Option<VideoInfo> {
        self.0.info.get()
    }

    pub fn duration(&self) -> f64 {
        self.info().map_or(0.0, |info| info.duration.as_secs_f64())
    }

    pub fn playing(&self) -> bool {
        self.0.playing.get()
    }

    /// OpenTUI's quality tier on Kitty: 0 is full size; higher tiers shrink frames to keep up.
    pub fn tier(&self) -> u32 {
        self.0.tier.get()
    }

    /// Where playback is headed: the dragged seek bar's time, a pending seek's target, or the current time.
    pub fn position(&self) -> f64 {
        self.0.scrub.get().or(self.0.seeker.pending()).unwrap_or(self.0.time.get())
    }

    pub fn scrubbing(&self) -> Option<f64> {
        self.0.scrub.get()
    }

    fn set_scrub(&self, time: Option<f64>) {
        self.0.scrub.set(time);
        self.0.notify();
    }

    fn clamp(&self, target: f64) -> f64 {
        target.clamp(0.0, self.duration())
    }

    /// Seeks to `target` now, or as the throttle allows, replacing a pending seek.
    pub fn seek(&self, target: f64) {
        if self.player().is_some() {
            self.0.seeker.push(self.clamp(target));
            self.0.notify();
        }
    }

    /// Seeks to `target` at once, dropping a pending seek.
    pub fn land(&self, target: f64) {
        if self.player().is_some() {
            self.0.seeker.flush(self.clamp(target));
        }
    }

    /// Pauses a playing video, or plays it, from the start once it has reached the end.
    pub fn toggle(&self) {
        let Some(video) = self.player() else { return };
        if video.is_playing() {
            return video.pause();
        }
        let state = video.state();
        let ended = state.is_some_and(|state| state.ended || state.current_time.as_secs_f64() >= self.duration());
        if ended {
            video.seek(Duration::ZERO);
        }
        video.play();
    }
}

impl TransportInner {
    fn notify(&self) {
        let changed: Vec<_> = self.changed.borrow().clone();
        for changed in changed {
            changed();
        }
    }
}

fn current(video: &VideoView) -> f64 {
    video.state().map_or(0.0, |state| state.current_time.as_secs_f64())
}

/// Elapsed time as `m:ss`, counting only whole seconds that have passed.
pub fn format_timecode(seconds: f64) -> String {
    format_duration(seconds.max(0.0).floor())
}

/// `Control`: a clickable glyph, in the accent while `on`; otherwise muted, or the base colour when `primary`, and
/// brighter while hovered. `struck` crosses it out, as a muted sound is.
pub struct Control {
    pub text: Text,
    on: Cell<bool>,
    primary: bool,
    struck: Cell<bool>,
    hovered: Rc<Cell<bool>>,
    theme: RefCell<Theme>,
}

impl Control {
    pub fn new(tui: &Tui, glyph: &str, primary: bool, run: impl Fn(&Rc<Tui>) + 'static) -> Rc<Self> {
        let text = Text::new(&tui.app, glyph).wrap(WrapMode::None).shrink(0.0).selectable(false);
        let control = Rc::new(Self {
            text,
            on: Cell::new(false),
            primary,
            struck: Cell::new(false),
            hovered: Rc::default(),
            theme: RefCell::new(tui.page()),
        });
        on_click(tui, &control.text, run);
        let weak = Rc::downgrade(&control);
        control.text.on_hover(move |_, hovered| {
            if let Some(control) = weak.upgrade() {
                control.hovered.set(hovered);
                control.paint();
            }
        });
        control.paint();
        control
    }

    pub fn set(&self, glyph: &str, on: bool, struck: bool) {
        if self.text.text() != glyph {
            self.text.set_text(glyph);
        }
        self.on.set(on);
        self.struck.set(struck);
        self.paint();
    }

    pub fn restyle(&self, theme: &Theme) {
        *self.theme.borrow_mut() = theme.clone();
        self.paint();
    }

    fn paint(&self) {
        let theme = self.theme.borrow();
        let action = if self.primary { theme.text.action.primary } else { theme.text.action.secondary };
        let fg = if self.on.get() {
            theme.text.formfield.selected
        } else {
            action.state(ActionStates { hovered: self.hovered.get(), ..ActionStates::default() })
        };
        self.text.fg(fg).attributes(if self.struck.get() { Attributes::STRIKETHROUGH } else { Attributes::NONE });
    }
}

/// `TransportControls`: the play button, the elapsed time, the seek bar, the total time, and toggles. The total
/// goes before the seek bar would shrink below 10 cells.
pub struct Controls {
    pub root: View,
    transport: Transport,
    play: Rc<Control>,
    clock: Text,
    bar: Rc<SeekBar>,
    total: Text,
    gap: u16,
    total_shown: Cell<bool>,
}

impl Controls {
    pub fn new(tui: &Tui, transport: &Transport, gap: u16) -> Rc<Self> {
        let theme = tui.page();
        let toggle = transport.clone();
        let play = Control::new(tui, "▶", true, move |_| toggle.toggle());
        let clock = Text::new(&tui.app, "0:00").fg(theme.text.base).wrap(WrapMode::None).shrink(0.0).selectable(false);
        let bar = SeekBar::new(tui, transport);
        let total = Text::new(&tui.app, "").fg(theme.text.muted).wrap(WrapMode::None).shrink(0.0).selectable(false);
        let root =
            View::new(&tui.app).row().height(1).gap(gap).child(&play.text).child(&clock).child(&bar.root).child(&total);
        let controls = Rc::new(Self {
            root,
            transport: transport.clone(),
            play,
            clock,
            bar,
            total,
            gap,
            total_shown: Cell::new(true),
        });
        let weak = Rc::downgrade(&controls);
        transport.on_change(move || {
            if let Some(controls) = weak.upgrade() {
                controls.sync();
            }
        });
        let weak = Rc::downgrade(&controls);
        controls.bar.root.on_resize(move |_, _| {
            if let Some(controls) = weak.upgrade() {
                controls.sync();
            }
        });
        controls.sync();
        controls
    }

    pub fn add(&self, control: &Control) {
        self.root.add(&control.text);
    }

    pub fn restyle(&self, theme: &Theme) {
        self.play.restyle(theme);
        self.clock.fg(theme.text.base);
        self.total.fg(theme.text.muted);
        self.bar.restyle(theme);
        self.sync();
    }

    pub fn sync(&self) {
        let transport = &self.transport;
        self.play.set(if transport.playing() { "⏸" } else { "▶" }, false, false);
        let clock = format_timecode(transport.position());
        if self.clock.text() != clock {
            self.clock.set_text(clock);
        }
        let total = format_duration(transport.duration());
        let width = self.bar.width.get();
        let shown = self.total_shown.get();
        let room = 10 + if shown { 0 } else { total.chars().count() as u16 + self.gap };
        let show = width >= room;
        if show != shown {
            self.total_shown.set(show);
            self.total.visible(show);
        }
        if self.total.text() != total {
            self.total.set_text(total);
        }
        self.bar.paint();
    }
}

/// A one-row slider over the video: the elapsed part fills up to the playhead, a click seeks, a drag scrubs with
/// playback paused, and the hovered column is marked.
pub struct SeekBar {
    pub root: View,
    text: Text,
    transport: Transport,
    width: Cell<u16>,
    hover: Cell<Option<u16>>,
    resume: Cell<bool>,
    theme: RefCell<Theme>,
    painted: RefCell<Vec<(String, Color)>>,
}

impl SeekBar {
    fn new(tui: &Tui, transport: &Transport) -> Rc<Self> {
        let text = Text::new(&tui.app, "").wrap(WrapMode::None).selectable(false);
        let root = View::new(&tui.app).height(1).grow(1.0).basis(0).min_width(4).child(&text);
        let bar = Rc::new(Self {
            root,
            text,
            transport: transport.clone(),
            width: Cell::new(0),
            hover: Cell::new(None),
            resume: Cell::new(false),
            theme: RefCell::new(tui.page()),
            painted: RefCell::default(),
        });
        let weak = Rc::downgrade(&bar);
        bar.root.on_resize(move |_, rect| {
            if let Some(bar) = weak.upgrade() {
                bar.width.set(rect.width as u16);
                bar.paint();
            }
        });
        let weak = Rc::downgrade(&bar);
        bar.root.on_mouse(move |cx, event| {
            if let Some(bar) = weak.upgrade() {
                bar.mouse(cx, event);
            }
        });
        let weak = Rc::downgrade(&bar);
        bar.root.on_hover(move |_, hovered| {
            if let Some(bar) = weak.upgrade().filter(|bar| !hovered && bar.transport.scrubbing().is_none()) {
                bar.set_hover(None);
            }
        });
        bar
    }

    fn restyle(&self, theme: &Theme) {
        *self.theme.borrow_mut() = theme.clone();
        self.painted.borrow_mut().clear();
    }

    fn column(&self, x: u16) -> u16 {
        let left = self.root.element().rect().screen_x.max(0.0) as u16;
        x.saturating_sub(left).min(self.width.get().saturating_sub(1))
    }

    fn time_at(&self, column: u16) -> f64 {
        time_at(column, self.width.get(), self.transport.duration())
    }

    fn on_row(&self, y: u16) -> bool {
        self.root.element().rect().screen_y as i64 == i64::from(y)
    }

    fn mouse(&self, cx: &mut Cx<'_>, event: &MouseEvent) {
        let transport = &self.transport;
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(video) = transport.player().filter(|_| transport.duration() > 0.0) else { return };
                self.resume.set(video.is_playing());
                video.pause();
                self.scrub(cx, event);
            }
            MouseEventKind::Drag(MouseButton::Left) if transport.scrubbing().is_some() => self.scrub(cx, event),
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(time) = transport.scrubbing() else { return };
                cx.stop_propagation();
                transport.land(time);
                transport.set_scrub(None);
                if self.resume.get()
                    && let Some(video) = transport.player()
                {
                    video.play();
                }
                if !self.on_row(event.y) {
                    self.set_hover(None);
                }
            }
            MouseEventKind::Moved | MouseEventKind::Drag(_) if transport.scrubbing().is_none() => {
                self.set_hover(self.on_row(event.y).then(|| self.column(event.x)));
            }
            _ => {}
        }
    }

    fn scrub(&self, cx: &mut Cx<'_>, event: &MouseEvent) {
        cx.stop_propagation();
        let column = self.column(event.x);
        self.set_hover(Some(column));
        self.transport.set_scrub(Some(self.time_at(column)));
        self.transport.seek(self.time_at(column));
    }

    fn set_hover(&self, column: Option<u16>) {
        self.hover.set(column);
        self.paint();
    }

    /// The playhead's column, and the colour runs of the bar.
    fn paint(&self) {
        let width = self.width.get();
        let transport = &self.transport;
        let duration = transport.duration();
        let head = head(transport.position(), width, duration);
        let theme = self.theme.borrow();
        let formfield = theme.text.formfield;
        let scrubbing = transport.scrubbing().is_some();
        let marker = if scrubbing { None } else { self.hover.get() };
        let segments = [
            ("━", formfield.selected, 0, head),
            ("●", if scrubbing { formfield.pressed } else { formfield.focused }, head, head + 1),
            ("─", theme.text.muted, head + 1, width),
        ];
        let mut runs: Vec<(String, Color)> = Vec::new();
        if width > 0 {
            for (cell, fg, from, to) in segments {
                let (from, to) = (from.min(width), to.min(width));
                let run = |from: u16, to: u16| (cell.repeat(usize::from(to.saturating_sub(from))), fg);
                match marker.filter(|marker| *marker != head && *marker >= from && *marker < to) {
                    Some(marker) => {
                        runs.push(run(from, marker));
                        runs.push(("│".into(), formfield.hovered));
                        runs.push(run(marker + 1, to));
                    }
                    None => runs.push(run(from, to)),
                }
            }
        }
        runs.retain(|run| !run.0.is_empty());
        if *self.painted.borrow() != runs {
            let spans: Vec<Span<'static>> =
                runs.iter().map(|(text, fg)| Span::styled(text.clone(), Style::new().fg(*fg))).collect();
            self.text.set_text(spans);
            *self.painted.borrow_mut() = runs;
        }
    }
}

/// The time a click at `column` of a bar `width` cells wide seeks to: the first column is the start, the last the end.
pub fn time_at(column: u16, width: u16, duration: f64) -> f64 {
    if width > 1 { f64::from(column.min(width - 1)) / f64::from(width - 1) * duration } else { 0.0 }
}

/// The playhead's column for `time`.
pub fn head(time: f64, width: u16, duration: f64) -> u16 {
    if duration > 0.0 && width > 0 {
        ((time.clamp(0.0, duration) / duration) * f64::from(width - 1)).round() as u16
    } else {
        0
    }
}
