//! The headless host: the runtime on the UI thread, stepped on the wall clock, answering the
//! endpoint's requests between frames.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use rune::{PhysicalInput, PointerButton, Runtime, WheelEvent};
use serde_json::{Value, json};

use crate::capture::Pixels;
use crate::inspect::inspect;
use crate::manifest::Manifest;
use crate::keys;
use crate::protocol::{Button, Direction, Mouse, MouseAction, Request};
use crate::server::{self, Msg};
use crate::video::{FinishResult, Outcome, VideoRecorder};

/// Points a scroll step moves, as one wheel notch.
const SCROLL_STEP: f32 = 40.0;
/// Frames while something moves; otherwise the loop sleeps until a wake, a timer or a request.
const ANIMATION_FRAME: Duration = Duration::from_millis(33);
const IDLE_WAKE: Duration = Duration::from_secs(1);

/// The app's turn scope (`rune::App::turn_scope`): what a window host runs around each turn that
/// reaches the app's state, here each frame and each request's input.
pub struct TurnScope<S> {
    pub enter: fn(&mut S),
    pub leave: fn(&mut S),
}

impl<S> TurnScope<S> {
    /// No scope: the app keeps no per-turn state.
    pub fn none() -> TurnScope<S> {
        TurnScope { enter: |_| {}, leave: |_| {} }
    }
}

/// A started endpoint, before its runtime runs.
pub struct Drive {
    manifest: Manifest,
    addr: SocketAddr,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pending: Arc<AtomicBool>,
}

impl Drive {
    /// Listens on the manifest's UI endpoint; requests wait for [`Drive::run`]. `version` is the
    /// app version the handshake reports.
    pub fn start(manifest: Manifest, version: String) -> std::io::Result<Drive> {
        let (tx, rx) = mpsc::channel();
        let addr = server::listen(manifest.ui, tx.clone(), version)?;
        Ok(Drive { manifest, addr, tx, rx, pending: Arc::new(AtomicBool::new(false)) })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The endpoint's URL.
    pub fn url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    /// The waker the app's threads call when data arrives (`AppSpec::setup`'s, and
    /// `Runtime::set_live_waker`).
    pub fn waker(&self) -> rune::Waker {
        server::waker(self.tx.clone(), self.pending.clone())
    }

    /// Runs `rt` until the process ends: its first frame, then `ready` (as a window's
    /// `App::on_ready`), then a frame for every wake, timer, animation step and request. Each turn
    /// (the frames and requests between two sleeps) runs inside `scope`.
    pub fn run<S: 'static>(self, mut rt: Runtime<S>, scope: TurnScope<S>, ready: impl FnOnce(&mut Runtime<S>)) {
        let recorder = match self.manifest.recording.as_ref() {
            Some(recording) => VideoRecorder::new(recording),
            None => VideoRecorder::idle(),
        };
        let mut host = Host {
            size: self.manifest.size,
            scale: self.manifest.scale,
            pixels: None,
            last: Instant::now(),
            recorder,
        };
        (scope.enter)(&mut rt.state);
        host.frame(&mut rt);
        ready(&mut rt);
        host.frame(&mut rt);
        (scope.leave)(&mut rt.state);
        loop {
            let first = match self.rx.recv_timeout(host.timeout(&rt)) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            (scope.enter)(&mut rt.state);
            host.turn(&mut rt, first, || self.rx.try_recv().ok(), &self.pending);
            (scope.leave)(&mut rt.state);
        }
    }
}

struct Host {
    size: (f32, f32),
    scale: f32,
    pixels: Option<Pixels>,
    last: Instant,
    recorder: VideoRecorder,
}

impl Host {
    /// One turn: what woke the loop and every message already queued behind it. A wake (or a timer
    /// the elapsed wall time reached, or an animation) is due a frame, run before the next request
    /// is answered or, when none follows, at the end; a pure idle timeout advances only the wall
    /// clock, so nothing is stepped, rendered or recorded. Each wake taken clears `pending`, so
    /// the app's next wake sends a message again.
    fn turn<S: 'static>(&mut self, rt: &mut Runtime<S>, first: Option<Msg>, mut next: impl FnMut() -> Option<Msg>, pending: &AtomicBool) {
        let mut due = first.is_some() || self.timeout_due(rt);
        let idle = !due;
        let mut msg = first;
        while let Some(current) = msg.take() {
            match current {
                Msg::Wake => {
                    pending.store(false, Ordering::SeqCst);
                    due = true;
                }
                Msg::Call(call) => {
                    // `ui.recording.finish` renders its final frame itself; other requests see a
                    // current frame: what woke the app before them has run.
                    if matches!(call.request, Request::FinishRecording) {
                        due = false;
                    } else if due {
                        self.frame(rt);
                        due = false;
                    }
                    let answer = self.answer(rt, &call.request);
                    call.reply.send(answer).ok();
                }
            }
            msg = next();
        }
        if due {
            self.frame(rt);
        } else if idle {
            self.idle(rt);
        }
    }

    fn timeout<S: 'static>(&self, rt: &Runtime<S>) -> Duration {
        if rt.animating {
            return ANIMATION_FRAME;
        }
        rt.wake_deadline()
            .map_or(IDLE_WAKE, |at| Duration::from_secs_f64((at - rt.clock).clamp(0.0, IDLE_WAKE.as_secs_f64())))
    }

    /// Whether a timeout woke a frame: an animation is running, or the elapsed wall time reached a
    /// timer deadline.
    fn timeout_due<S: 'static>(&self, rt: &Runtime<S>) -> bool {
        if rt.animating {
            return true;
        }
        let elapsed = self.last.elapsed().as_secs_f64();
        rt.wake_deadline().is_some_and(|deadline| deadline <= rt.clock + elapsed)
    }

    /// A pure idle timeout: advance the runtime wall clock by the elapsed sleep without stepping,
    /// rendering or recording a frame.
    fn idle<S: 'static>(&mut self, rt: &mut Runtime<S>) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f64();
        rt.clock += elapsed;
        self.last = now;
    }

    /// One frame at the wall clock's time since the last. What a window would open (links,
    /// paths) is not opened: the run is unattended.
    fn frame<S: 'static>(&mut self, rt: &mut Runtime<S>) {
        self.step(rt);
        self.record_frame(rt);
    }

    fn step<S: 'static>(&mut self, rt: &mut Runtime<S>) {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        rt.frame(dt);
        for url in rt.take_url_requests() {
            std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("rune-drive: not opening {url}\n")).ok();
        }
        drop(rt.take_url_scheme_requests());
        drop(rt.take_path_requests());
    }

    /// Renders the frame offscreen when a recording is active and due at its fps, sharing
    /// `pixels` with `ui.captureImage`. Once finished or failed this is a fast no-op with no GPU
    /// readback.
    fn record_frame<S: 'static>(&mut self, rt: &mut Runtime<S>) {
        if self.report_recording_failure() {
            return;
        }
        let Some(elapsed_ms) = self.recorder.elapsed_ms() else { return };
        if !self.recorder.frame_due(elapsed_ms) {
            return;
        }
        match self.render_frame(rt) {
            Ok((width, height, rgba)) => self.send_frame(width, height, rgba),
            Err(error) => self.fail_recording(format!("video recording: {error}")),
        }
    }

    fn send_frame(&mut self, width: u32, height: u32, rgba: Vec<u8>) {
        if self.report_recording_failure() {
            return;
        }
        let Some(elapsed_ms) = self.recorder.elapsed_ms() else { return };
        if let Err(error) = self.recorder.frame(elapsed_ms, width, height, rgba) {
            self.fail_recording(error);
        }
    }

    fn report_recording_failure(&mut self) -> bool {
        match self.recorder.take_failure() {
            Some(error) => {
                log_recording(&error);
                true
            }
            None => false,
        }
    }

    fn fail_recording(&mut self, message: String) {
        self.recorder.fail(message.clone());
        log_recording(&message);
    }

    fn render_frame<S: 'static>(&mut self, rt: &mut Runtime<S>) -> Result<(u32, u32, Vec<u8>), String> {
        if self.pixels.is_none() {
            self.pixels = Some(Pixels::new()?);
        }
        let Some(pixels) = self.pixels.as_mut() else { return Err("no GPU".into()) };
        pixels.render_rgba(rt, self.size, self.scale)
    }

    /// `ui.recording.finish`: renders one final frame at the current time and closes the MP4,
    /// returning its canonical path and exact encoded wall-clock duration. Repeated calls return
    /// the cached result without rendering again.
    fn finish_recording<S: 'static>(&mut self, rt: &mut Runtime<S>) -> Result<Value, String> {
        match self.recorder.outcome() {
            Outcome::Idle => return Err("UI recording is not available".into()),
            Outcome::Finished(result) => return Ok(finish_value(&result)),
            Outcome::Failed(error) => return Err(error),
            Outcome::Recording => {}
        }
        if let Some(error) = self.recorder.take_failure() {
            log_recording(&error);
            return Err(error);
        }
        self.step(rt);
        let elapsed_before = self.recorder.elapsed_ms().unwrap_or(0);
        let (width, height, rgba) = match self.render_frame(rt) {
            Ok(frame) => frame,
            Err(error) => {
                let message = format!("video recording: {error}");
                self.fail_recording(message.clone());
                return Err(message);
            }
        };
        let elapsed_ms = self.recorder.elapsed_ms().unwrap_or(elapsed_before);
        match self.recorder.finish(elapsed_ms, width, height, rgba) {
            Ok(result) => Ok(finish_value(&result)),
            Err(error) => {
                log_recording(&error);
                Err(error)
            }
        }
    }

    fn answer<S: 'static>(&mut self, rt: &mut Runtime<S>, request: &Request) -> Result<Value, String> {
        match request {
            Request::State => return Ok(inspect(&rt.elements()).state()),
            Request::Snapshot => return Ok(inspect(&rt.elements()).snapshot()),
            Request::Matches(text) => return Ok(json!(inspect(&rt.elements()).matches(text))),
            Request::CaptureImage => {
                self.settle(rt);
                let (width, height, rgba) = self.render_frame(rt)?;
                let value = crate::capture::capture_value(width, height, self.scale, &rgba)?;
                self.send_frame(width, height, rgba);
                return Ok(value);
            }
            Request::FinishRecording => return self.finish_recording(rt),
            Request::Handshake(_) => return Err("simulation.handshake is answered by the endpoint".into()),
            Request::Type(text) => text.chars().for_each(|c| rt.key(keys::text(c))),
            Request::Press(key, modifiers) => rt.key(keys::press(key, *modifiers)?),
            Request::Enter => rt.key(keys::enter()),
            Request::Arrow(direction) => rt.key(keys::arrow(*direction)),
            Request::Focus(target) => {
                let rect = inspect(&rt.elements()).by_num(*target).map(|n| n.rect).ok_or_else(|| format!("ui.focus: no element {target}"))?;
                self.click(rt, rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
            }
            Request::Click { target, x, y, semantic } => {
                let inspected = inspect(&rt.elements());
                let node = match semantic {
                    Some(id) => inspected.by_id(id).ok_or_else(|| format!("ui.click: no semantic node {id:?}"))?,
                    None => inspected.by_num(*target).ok_or_else(|| format!("ui.click: no element {target}"))?,
                };
                let r = node.rect;
                // Drive sends 0, 0 for a semantic node that `ui.state` doesn't list: its centre.
                let (x, y) = if semantic.is_some() && *x == 0.0 && *y == 0.0 { (r[2] / 2.0, r[3] / 2.0) } else { (*x, *y) };
                if x < 0.0 || y < 0.0 || x >= r[2] || y >= r[3] {
                    return Err(format!("ui.click: offset ({x}, {y}) is outside the element's {} by {} points", r[2], r[3]));
                }
                self.click(rt, r[0] + x, r[1] + y);
            }
            Request::Mouse(mouse) => {
                if mouse.x >= self.size.0 || mouse.y >= self.size.1 {
                    return Err("mouse position must be within the viewport".into());
                }
                mouse_input(rt, mouse);
            }
            Request::Resize(width, height) => {
                if !(*width >= 1.0 && *height >= 1.0 && width.fract() == 0.0 && height.fract() == 0.0) {
                    return Err("resize cols and rows must be positive integers".into());
                }
                self.size = (*width, *height);
                rt.set_viewport(self.size, self.scale);
            }
        }
        // The input's handlers, then what they queued.
        self.frame(rt);
        self.frame(rt);
        // Held through the frames that dispatch the pointer event, so its handlers see them.
        if matches!(request, Request::Mouse(_)) {
            rt.physical_input(PhysicalInput::Modifiers(rune::Mods::default()));
        }
        Ok(inspect(&rt.elements()).state())
    }

    fn click<S: 'static>(&mut self, rt: &mut Runtime<S>, x: f32, y: f32) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        self.frame(rt);
        rt.pointer_up(x, y);
    }

    /// Lands what is moving, so a capture shows the state at rest rather than a transition's
    /// middle. Looping motion (spinners) keeps its phase. The settled frame is rendered once by
    /// the caller (and recorded by `ui.captureImage`), not before the settling steps.
    fn settle<S: 'static>(&mut self, rt: &mut Runtime<S>) {
        rt.settle_all();
        self.step(rt);
        for _ in 0..8 {
            if !rt.animating {
                break;
            }
            rt.frame(0.05);
        }
    }
}

fn finish_value(result: &FinishResult) -> Value {
    json!({ "path": result.path, "durationMs": result.duration_ms })
}

fn log_recording(message: &str) {
    std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("rune-drive: {message}\n")).ok();
}

/// `ui.mouse`: the event at (x, y) with its modifiers held, as a window reports them before the
/// button (`answer` releases them once the event's frames ran); a wheel notch moves content the
/// other way to the scroll's direction (scrolling down shows what is below, so content moves up).
fn mouse_input<S: 'static>(rt: &mut Runtime<S>, mouse: &Mouse) {
    let (x, y) = (mouse.x, mouse.y);
    let mods = keys::mods(mouse.modifiers);
    rt.physical_input(PhysicalInput::Modifiers(mods));
    match mouse.action {
        MouseAction::Move => rt.pointer_move(x, y),
        MouseAction::Down(Button::Left) => rt.pointer_down(x, y),
        MouseAction::Up(Button::Left) => rt.pointer_up(x, y),
        MouseAction::Down(Button::Right) => rt.secondary_down(x, y),
        MouseAction::Up(Button::Right) => rt.secondary_up(x, y),
        MouseAction::Down(Button::Middle) => rt.button_down(x, y, PointerButton::Middle),
        MouseAction::Up(Button::Middle) => rt.button_up(x, y, PointerButton::Middle),
        MouseAction::Scroll(direction) => {
            // `wheel_xy`'s positive deltas move content right and down.
            let (dx, dy) = match direction {
                Direction::Up => (0.0, SCROLL_STEP),
                Direction::Down => (0.0, -SCROLL_STEP),
                Direction::Left => (SCROLL_STEP, 0.0),
                Direction::Right => (-SCROLL_STEP, 0.0),
            };
            rt.pointer_move(x, y);
            rt.wheel_event(WheelEvent::new(dx, dy).at(x, y).mods(mods));
        }
    }
}
