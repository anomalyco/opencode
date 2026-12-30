//! Native offscreen video recording: host frames rendered to RGBA are paced at the recording's
//! fps and encoded to MP4 by a background ffmpeg process. Frames wait in a single latest-frame
//! slot, so a slow encoder drops stale frames instead of buffering unbounded RGBA buffers.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crate::manifest::Recording as RecordingConfig;

/// Bounded ffmpeg stderr capture: enough diagnostics to explain a failure without unbounded memory.
const STDERR_LIMIT: usize = 4096;

/// One rendered frame with the wall-clock time since recording started, in milliseconds.
#[derive(Debug)]
struct VideoFrame {
    elapsed_ms: u64,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// The completed recording: its canonical MP4 path and the exact elapsed wall-clock duration
/// from the first recorded frame (t = 0) to the final flushed frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FinishResult {
    pub(crate) path: String,
    pub(crate) duration_ms: u64,
}

/// What the host sees of the recorder's lifecycle.
pub(crate) enum Outcome {
    Idle,
    Recording,
    Finished(FinishResult),
    Failed(String),
}

/// One finished encoder job handed to the encoder thread.
struct FinishJob {
    elapsed_ms: u64,
    final_frame: VideoFrame,
    reply: SyncSender<Result<FinishResult, String>>,
}

struct SlotState {
    latest: Option<VideoFrame>,
    finish: Option<FinishJob>,
    abort: bool,
    error: Option<String>,
}

/// The bounded handoff between the UI thread and the encoder thread: at most one unencoded frame
/// and one frame being encoded are ever held.
struct Slot {
    state: Mutex<SlotState>,
    ready: Condvar,
}

impl Slot {
    fn new() -> Arc<Slot> {
        Arc::new(Slot {
            state: Mutex::new(SlotState { latest: None, finish: None, abort: false, error: None }),
            ready: Condvar::new(),
        })
    }

    fn error(&self) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.error.clone()
    }

    fn submit_frame(&self, frame: VideoFrame) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
        if state.abort {
            return Err("the video encoder was aborted".into());
        }
        state.latest = Some(frame);
        self.ready.notify_one();
        Ok(())
    }

    fn submit_finish(&self, job: FinishJob) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
        if state.abort {
            return Err("the video encoder was aborted".into());
        }
        state.finish = Some(job);
        self.ready.notify_one();
        Ok(())
    }

    fn abort(&self) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.abort = true;
        state.latest = None;
        if let Some(job) = state.finish.take() {
            job.reply.send(Err("the video recording was aborted".into())).ok();
        }
        self.ready.notify_all();
    }
}

enum Job {
    Frame(VideoFrame),
    Finish(FinishJob),
    Abort,
}

fn encode_loop(slot: Arc<Slot>, path: PathBuf, fps: u32) {
    let mut encoder = Encoder::new(path, fps);
    loop {
        let job = {
            let mut state = slot.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if state.abort {
                    break Job::Abort;
                }
                if let Some(frame) = state.latest.take() {
                    break Job::Frame(frame);
                }
                if let Some(finish) = state.finish.take() {
                    break Job::Finish(finish);
                }
                state = slot.ready.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        match job {
            Job::Frame(frame) => {
                if let Err(error) = encoder.push(frame) {
                    let mut state = slot.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.error = Some(error);
                    state.latest = None;
                    slot.ready.notify_all();
                    return;
                }
            }
            Job::Finish(job) => {
                let result = encoder.finish(job.elapsed_ms, job.final_frame);
                job.reply.send(result).ok();
                return;
            }
            Job::Abort => {
                encoder.abort();
                return;
            }
        }
    }
}

struct Recording {
    started: Instant,
    interval_ms: u64,
    slot: Arc<Slot>,
    worker: JoinHandle<()>,
    last_recorded_ms: Option<u64>,
}

enum State {
    Idle,
    Recording(Recording),
    Finished(FinishResult),
    Failed(String),
}

pub(crate) struct VideoRecorder {
    state: State,
}

impl VideoRecorder {
    pub(crate) fn idle() -> VideoRecorder {
        VideoRecorder { state: State::Idle }
    }

    pub(crate) fn new(recording: &RecordingConfig) -> VideoRecorder {
        let slot = Slot::new();
        let path = recording.video.clone();
        let fps = recording.fps;
        let worker_slot = Arc::clone(&slot);
        let spawned = thread::Builder::new()
            .name("drive-video".into())
            .spawn(move || encode_loop(worker_slot, path, fps));
        match spawned {
            Ok(worker) => VideoRecorder {
                state: State::Recording(Recording {
                    started: Instant::now(),
                    interval_ms: u64::from((1000 / recording.fps.max(1)).max(1)),
                    slot,
                    worker,
                    last_recorded_ms: None,
                }),
            },
            Err(error) => VideoRecorder {
                state: State::Failed(format!("Failed to start the video encoder thread: {error}")),
            },
        }
    }

    pub(crate) fn outcome(&self) -> Outcome {
        match &self.state {
            State::Idle => Outcome::Idle,
            State::Recording(_) => Outcome::Recording,
            State::Finished(result) => Outcome::Finished(result.clone()),
            State::Failed(error) => Outcome::Failed(error.clone()),
        }
    }

    /// Milliseconds since the recording started, while still recording.
    pub(crate) fn elapsed_ms(&self) -> Option<u64> {
        match &self.state {
            State::Recording(recording) => {
                Some(u64::try_from(recording.started.elapsed().as_millis()).unwrap_or(u64::MAX))
            }
            _ => None,
        }
    }

    /// Whether a regular frame at `elapsed_ms` is due at the recording's fps.
    pub(crate) fn frame_due(&self, elapsed_ms: u64) -> bool {
        match &self.state {
            State::Recording(recording) => recording
                .last_recorded_ms
                .is_none_or(|last| elapsed_ms.saturating_sub(last) >= recording.interval_ms),
            _ => false,
        }
    }

    /// Takes an asynchronous encoder failure, moving the recorder to `Failed` so the host stops
    /// rendering frames for it.
    pub(crate) fn take_failure(&mut self) -> Option<String> {
        let error = match &self.state {
            State::Recording(recording) => recording.slot.error()?,
            _ => return None,
        };
        let message = recording_error(error);
        self.fail(message.clone());
        Some(message)
    }

    /// Sends a rendered frame to the encoder. Returns an error once the encoder has failed.
    pub(crate) fn frame(&mut self, elapsed_ms: u64, width: u32, height: u32, rgba: Vec<u8>) -> Result<(), String> {
        if let Some(error) = self.take_failure() {
            return Err(error);
        }
        let State::Recording(recording) = &mut self.state else {
            return Ok(());
        };
        recording.last_recorded_ms = Some(elapsed_ms);
        recording
            .slot
            .submit_frame(VideoFrame { elapsed_ms, width, height, rgba })
            .map_err(recording_error)
    }

    /// Moves the recorder to `Failed`, stopping the encoder thread and cleaning up ffmpeg.
    pub(crate) fn fail(&mut self, message: String) {
        if !matches!(self.state, State::Recording(_)) {
            return;
        }
        let previous = std::mem::replace(&mut self.state, State::Failed(message));
        if let State::Recording(recording) = previous {
            recording.slot.abort();
            recording.worker.join().ok();
        }
    }

    /// Finishes the MP4 with one final frame rendered at `elapsed_ms`. Finishing again returns the
    /// same result (or error) without rendering or running ffmpeg again.
    pub(crate) fn finish(&mut self, elapsed_ms: u64, width: u32, height: u32, rgba: Vec<u8>) -> Result<FinishResult, String> {
        match &self.state {
            State::Idle => return Err("UI recording is not available".into()),
            State::Finished(result) => return Ok(result.clone()),
            State::Failed(error) => return Err(error.clone()),
            State::Recording(_) => {}
        }
        if let Some(error) = self.take_failure() {
            return Err(error);
        }
        let previous = std::mem::replace(&mut self.state, State::Failed("video recording was interrupted".into()));
        let State::Recording(recording) = previous else {
            return Err("UI recording is not available".into());
        };
        let result = recording
            .finish(VideoFrame { elapsed_ms, width, height, rgba })
            .map_err(recording_error);
        match result {
            Ok(finished) => {
                self.state = State::Finished(finished.clone());
                Ok(finished)
            }
            Err(error) => {
                self.state = State::Failed(error.clone());
                Err(error)
            }
        }
    }
}

impl Recording {
    fn finish(self, final_frame: VideoFrame) -> Result<FinishResult, String> {
        let elapsed_ms = final_frame.elapsed_ms;
        let (reply, answer) = mpsc::sync_channel(1);
        let job = FinishJob { elapsed_ms, final_frame, reply };
        if let Err(error) = self.slot.submit_finish(job) {
            self.worker.join().ok();
            return Err(error);
        }
        let result = match answer.recv() {
            Ok(result) => result,
            Err(_) => Err(self
                .slot
                .error()
                .unwrap_or_else(|| "the video encoder stopped without finishing".into())),
        };
        self.worker.join().ok();
        result
    }
}

struct Encoder {
    path: PathBuf,
    fps: u32,
    pacer: Pacer,
    phase: EncoderPhase,
}

enum EncoderPhase {
    Empty,
    Active { session: Session, width: u32, height: u32, latest: Vec<u8> },
    Closed,
}

impl Encoder {
    fn new(path: PathBuf, fps: u32) -> Encoder {
        Encoder { path, fps, pacer: Pacer::new(fps), phase: EncoderPhase::Empty }
    }

    /// A new frame at `elapsed_ms`: write the previous frame enough times to cover the wall-clock
    /// gap at `fps`, then keep the new frame as the latest.
    fn push(&mut self, frame: VideoFrame) -> Result<(), String> {
        let VideoFrame { elapsed_ms, width, height, rgba } = frame;
        let phase = std::mem::replace(&mut self.phase, EncoderPhase::Closed);
        match phase {
            EncoderPhase::Empty => {
                let rgba = validate_frame(width, height, rgba)?;
                let session = Session::spawn(&self.path, self.fps, width, height)?;
                self.pacer.new_frame(elapsed_ms);
                self.phase = EncoderPhase::Active { session, width, height, latest: rgba };
                Ok(())
            }
            EncoderPhase::Active { mut session, width: target_width, height: target_height, latest } => {
                let rgba = match normalize_frame(width, height, rgba, target_width, target_height) {
                    Ok(rgba) => rgba,
                    Err(error) => return Err(with_stderr(error, session.abort())),
                };
                let count = self.pacer.new_frame(elapsed_ms);
                if let Err(error) = write_repeated(&mut session, &latest, count) {
                    return Err(with_stderr(error, session.abort()));
                }
                self.phase = EncoderPhase::Active { session, width: target_width, height: target_height, latest: rgba };
                Ok(())
            }
            EncoderPhase::Closed => Err("Failed to push a video frame: the encoder is closed".into()),
        }
    }

    fn finish(&mut self, elapsed_ms: u64, final_frame: VideoFrame) -> Result<FinishResult, String> {
        self.push(final_frame)?;
        let duration_ms = self.pacer.duration_ms(elapsed_ms);
        let (mut session, latest) = match std::mem::replace(&mut self.phase, EncoderPhase::Closed) {
            EncoderPhase::Active { session, latest, .. } => (session, latest),
            EncoderPhase::Empty => return Err("Failed to finish video recording: no video frames were recorded".into()),
            EncoderPhase::Closed => return Err("Failed to finish video recording: the encoder is closed".into()),
        };
        // Always flush the final frame at least once, even when it arrived at the same timestamp.
        if let Err(error) = write_repeated(&mut session, &latest, 1) {
            return Err(with_stderr(error, session.abort()));
        }
        session.finish(&self.path)?;
        Ok(FinishResult { path: canonical(&self.path), duration_ms })
    }

    fn abort(&mut self) {
        if let EncoderPhase::Active { session, .. } = std::mem::replace(&mut self.phase, EncoderPhase::Closed) {
            drop(session.abort());
        }
    }
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    stderr: Option<JoinHandle<String>>,
}

impl Session {
    fn spawn(path: &Path, fps: u32, width: u32, height: u32) -> Result<Session, String> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Failed to create video directory {}: {error}", parent.display()))?;
        }
        let gop = (fps / 2).max(1);
        let mut command = Process::new("ffmpeg");
        command
            .arg("-y")
            .args(["-loglevel", "error"])
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-s"])
            .arg(format!("{width}x{height}"))
            .arg("-r")
            .arg(fps.to_string())
            .args(["-i", "pipe:0", "-vf", "scale=max(2\\,trunc(iw/2)*2):max(2\\,trunc(ih/2)*2)"])
            .args(["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-g"])
            .arg(gop.to_string())
            .args(["-movflags", "+faststart"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("Failed to start ffmpeg to record {}: {error}", path.display()))?;
        let Some(stdin) = child.stdin.take() else {
            child.kill().ok();
            child.wait().ok();
            return Err("Failed to start ffmpeg: stdin is unavailable".into());
        };
        let stderr = child.stderr.take().and_then(|mut stderr| {
            thread::Builder::new()
                .name("drive-video-stderr".into())
                .spawn(move || read_stderr(&mut stderr))
                .ok()
        });
        Ok(Session { child, stdin, stderr })
    }

    fn finish(self, path: &Path) -> Result<(), String> {
        let Session { mut child, stdin, stderr } = self;
        drop(stdin);
        let status = child.wait();
        let stderr = join_stderr(stderr);
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(with_stderr(format!("ffmpeg exited with {status} while recording {}", path.display()), stderr)),
            Err(error) => Err(with_stderr(format!("Failed to wait for ffmpeg: {error}"), stderr)),
        }
    }

    fn abort(self) -> String {
        let Session { mut child, stdin, stderr } = self;
        drop(stdin);
        child.kill().ok();
        child.wait().ok();
        join_stderr(stderr)
    }
}

fn read_stderr(stderr: &mut impl Read) -> String {
    let mut captured = Vec::with_capacity(STDERR_LIMIT);
    let mut buffer = [0u8; 1024];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let room = STDERR_LIMIT.saturating_sub(captured.len());
                if room > 0 {
                    captured.extend_from_slice(&buffer[..read.min(room)]);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&captured).trim().to_owned()
}

fn join_stderr(handle: Option<JoinHandle<String>>) -> String {
    handle.and_then(|handle| handle.join().ok()).unwrap_or_default()
}

fn with_stderr(message: String, stderr: String) -> String {
    let stderr = stderr.trim();
    if stderr.is_empty() { message } else { format!("{message} (ffmpeg: {stderr})") }
}

fn recording_error(error: String) -> String {
    format!("video recording: {error}")
}

fn validate_frame(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|_| width > 0 && height > 0)
        .ok_or_else(|| format!("Invalid video frame size {width}x{height}"))?;
    if rgba.len() != expected {
        return Err(format!(
            "Invalid video frame: {} bytes for {width}x{height} RGBA, expected {expected}",
            rgba.len()
        ));
    }
    Ok(rgba)
}

fn normalize_frame(width: u32, height: u32, rgba: Vec<u8>, target_width: u32, target_height: u32) -> Result<Vec<u8>, String> {
    let rgba = validate_frame(width, height, rgba)?;
    if (width, height) == (target_width, target_height) {
        return Ok(rgba);
    }
    Ok(scale_rgba(width, height, &rgba, target_width, target_height))
}

fn write_repeated(session: &mut Session, frame: &[u8], count: u64) -> Result<(), String> {
    for _ in 0..count {
        session
            .stdin
            .write_all(frame)
            .map_err(|error| format!("Failed to write video frame to ffmpeg: {error}"))?;
    }
    Ok(())
}

fn canonical(path: &Path) -> String {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()).to_string_lossy().into_owned()
}

/// Converts a frame from new dimensions to the initial video dimensions with nearest-neighbour
/// sampling, so a mid-run `ui.resize` keeps the MP4's pixel size fixed.
fn scale_rgba(source_width: u32, source_height: u32, source: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height {
        let source_y = (u64::from(y) * u64::from(source_height) / u64::from(height)) as usize;
        for x in 0..width {
            let source_x = (u64::from(x) * u64::from(source_width) / u64::from(width)) as usize;
            let source_offset = (source_y * source_width as usize + source_x) * 4;
            let target_offset = (y as usize * width as usize + x as usize) * 4;
            out[target_offset..target_offset + 4].copy_from_slice(&source[source_offset..source_offset + 4]);
        }
    }
    out
}

/// Converts wall-clock timestamps into the number of output frames to emit. A frame at `t` starts
/// after all output frames whose scheduled time is before `t`; fractional frames accumulate across
/// calls so playback length tracks the recording's wall-clock duration.
struct Pacer {
    fps: u32,
    first_ms: Option<u64>,
    emitted: u64,
}

impl Pacer {
    fn new(fps: u32) -> Pacer {
        Pacer { fps, first_ms: None, emitted: 0 }
    }

    /// Records a new frame at `elapsed_ms` and returns how many copies of the previous frame fill
    /// the elapsed time before it.
    fn new_frame(&mut self, elapsed_ms: u64) -> u64 {
        let Some(first_ms) = self.first_ms else {
            self.first_ms = Some(elapsed_ms);
            return 0;
        };
        let desired = Self::frames_until(first_ms, self.fps, elapsed_ms);
        let count = desired.saturating_sub(self.emitted);
        self.emitted = self.emitted.max(desired);
        count
    }

    /// Elapsed wall-clock milliseconds from the first frame (t = 0) to `elapsed_ms`.
    fn duration_ms(&self, elapsed_ms: u64) -> u64 {
        self.first_ms.map_or(0, |first_ms| elapsed_ms.saturating_sub(first_ms))
    }

    fn frames_until(first_ms: u64, fps: u32, elapsed_ms: u64) -> u64 {
        let scaled = elapsed_ms.saturating_sub(first_ms).saturating_mul(u64::from(fps));
        scaled.saturating_add(999) / 1000
    }
}
