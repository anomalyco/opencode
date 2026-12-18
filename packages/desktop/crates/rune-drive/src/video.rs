//! Native offscreen video recording: every host frame is rendered to RGBA and encoded to MP4 by a
//! background ffmpeg process. Nothing polls while the app is idle: frames arrive only when the host
//! runs a frame.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crate::manifest::Recording;

/// One rendered frame with the wall-clock time since recording started, in milliseconds.
#[derive(Debug)]
struct VideoFrame {
    elapsed_ms: u64,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

enum Job {
    Frame(VideoFrame),
    Finish { elapsed_ms: u64, final_frame: Option<VideoFrame>, reply: SyncSender<Result<String, String>> },
}

/// Records the run to an MP4. FFmpeg starts lazily on the first written frame, inside the encoder
/// thread; repeated frames are streamed directly to its stdin instead of being materialised.
pub(crate) struct Recorder {
    started: Instant,
    sender: Option<Sender<Job>>,
    worker: Option<JoinHandle<()>>,
    finished: Option<Result<String, String>>,
}

impl Recorder {
    pub(crate) fn new(recording: &Recording) -> Recorder {
        let (sender, receiver) = mpsc::channel();
        let path = recording.video.clone();
        let fps = recording.fps;
        let worker = thread::Builder::new()
            .name("drive-video".into())
            .spawn(move || encode_loop(receiver, path, fps))
            .ok();
        Recorder { started: Instant::now(), sender: Some(sender), worker, finished: None }
    }

    /// Milliseconds since the recording started.
    pub(crate) fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Sends a frame rendered by `host.frame`. Errors surface from `finish`.
    pub(crate) fn frame(&mut self, elapsed_ms: u64, width: u32, height: u32, rgba: Vec<u8>) {
        if self.finished.is_some() {
            return;
        }
        let Some(sender) = self.sender.as_ref() else { return };
        let _ = sender.send(Job::Frame(VideoFrame { elapsed_ms, width, height, rgba }));
    }

    /// Finishes the MP4 with one final frame rendered at `elapsed_ms`. Finishing again returns the
    /// same result without re-running ffmpeg.
    pub(crate) fn finish(&mut self, elapsed_ms: u64, width: u32, height: u32, rgba: Vec<u8>) -> Result<String, String> {
        self.finish_with(elapsed_ms, Some(VideoFrame { elapsed_ms, width, height, rgba }))
    }

    fn finish_with(&mut self, elapsed_ms: u64, final_frame: Option<VideoFrame>) -> Result<String, String> {
        if let Some(result) = &self.finished {
            return result.clone();
        }
        let result = self.run_finish(elapsed_ms, final_frame);
        self.finished = Some(result.clone());
        result
    }

    fn run_finish(&mut self, elapsed_ms: u64, final_frame: Option<VideoFrame>) -> Result<String, String> {
        let Some(sender) = self.sender.take() else {
            return Err("Failed to finish video recording: the recorder is not running".into());
        };
        let (reply, answer) = mpsc::sync_channel(1);
        let sent = sender.send(Job::Finish { elapsed_ms, final_frame, reply }).is_ok();
        drop(sender);
        let result = if sent {
            answer.recv().unwrap_or_else(|_| Err("Failed to finish video recording: the encoder stopped".into()))
        } else {
            Err("Failed to finish video recording: the encoder stopped".into())
        };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        result
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if self.finished.is_none() {
            let elapsed_ms = self.elapsed_ms();
            let _ = self.finish_with(elapsed_ms, None);
        }
    }
}

fn encode_loop(receiver: Receiver<Job>, path: PathBuf, fps: u32) {
    let mut encoder = Encoder::new(path, fps);
    while let Ok(job) = receiver.recv() {
        match job {
            Job::Frame(frame) => encoder.push(frame),
            Job::Finish { elapsed_ms, final_frame, reply } => {
                let result = encoder.finish(elapsed_ms, final_frame);
                let _ = reply.send(result);
                return;
            }
        }
    }
    // The sender vanished without finish (for example a panic): clean up ffmpeg all the same.
    let elapsed_ms = encoder.last_ms;
    let _ = encoder.finish(elapsed_ms, None);
}

struct Encoder {
    path: PathBuf,
    fps: u32,
    pacer: Pacer,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    size: Option<(u32, u32)>,
    latest: Option<Vec<u8>>,
    last_ms: u64,
    failed: Option<String>,
}

impl Encoder {
    fn new(path: PathBuf, fps: u32) -> Encoder {
        Encoder {
            path,
            fps,
            pacer: Pacer::new(fps),
            child: None,
            stdin: None,
            size: None,
            latest: None,
            last_ms: 0,
            failed: None,
        }
    }

    /// A new frame at `elapsed_ms`: write the previous frame enough times to cover the wall-clock
    /// gap at `fps`, then keep the new frame as the latest.
    fn push(&mut self, frame: VideoFrame) {
        if self.failed.is_some() {
            return;
        }
        let rgba = match self.normalize(frame.width, frame.height, frame.rgba) {
            Ok(rgba) => rgba,
            Err(error) => {
                self.failed = Some(error);
                return;
            }
        };
        if !self.pacer.has_frame() {
            self.pacer.new_frame(frame.elapsed_ms);
            self.latest = Some(rgba);
            self.last_ms = frame.elapsed_ms;
            return;
        }
        let count = self.pacer.new_frame(frame.elapsed_ms);
        if let Err(error) = self.write_repeated(count) {
            self.failed = Some(error);
            return;
        }
        self.latest = Some(rgba);
        self.last_ms = frame.elapsed_ms;
    }

    fn normalize(&mut self, width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>, String> {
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
        match self.size {
            None => {
                self.size = Some((width, height));
                Ok(rgba)
            }
            Some((target_width, target_height)) if (target_width, target_height) == (width, height) => Ok(rgba),
            // Keep the MP4's initial dimensions when the window resizes mid-run.
            Some((target_width, target_height)) => Ok(scale_rgba(width, height, &rgba, target_width, target_height)),
        }
    }

    fn write_repeated(&mut self, count: u64) -> Result<(), String> {
        if count == 0 {
            return Ok(());
        }
        self.ensure_process()?;
        let Some(stdin) = self.stdin.as_mut() else {
            return Err("Failed to write video frame: ffmpeg stdin is closed".into());
        };
        let Some(frame) = self.latest.as_ref() else {
            return Ok(());
        };
        for _ in 0..count {
            if let Err(error) = stdin.write_all(frame) {
                return Err(format!("Failed to write video frame to ffmpeg: {error}"));
            }
        }
        Ok(())
    }

    fn ensure_process(&mut self) -> Result<(), String> {
        if self.child.is_some() {
            return Ok(());
        }
        let Some((width, height)) = self.size else {
            return Err("Cannot start video recording without a frame size".into());
        };
        if let Some(parent) = self.path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Failed to create video directory {}: {error}", parent.display()))?;
        }
        let fps = self.fps;
        let gop = (fps / 2).max(1);
        let mut command = Process::new("ffmpeg");
        command
            .arg("-y")
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-s"])
            .arg(format!("{width}x{height}"))
            .arg("-r")
            .arg(fps.to_string())
            .args(["-i", "pipe:0", "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2"])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g"])
            .arg(gop.to_string())
            .args(["-movflags", "+faststart"])
            .arg(&self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|error| format!("Failed to start ffmpeg to record {}: {error}", self.path.display()))?;
        let stdin = child.stdin.take().ok_or_else(|| "Failed to start ffmpeg: stdin is unavailable".to_owned())?;
        self.child = Some(child);
        self.stdin = Some(stdin);
        Ok(())
    }

    fn finish(&mut self, elapsed_ms: u64, final_frame: Option<VideoFrame>) -> Result<String, String> {
        if let Some(error) = self.failed.take() {
            self.cleanup();
            return Err(error);
        }
        if let Some(frame) = final_frame {
            self.push(frame);
            if let Some(error) = self.failed.take() {
                self.cleanup();
                return Err(error);
            }
        } else {
            if !self.pacer.has_frame() || self.latest.is_none() {
                self.cleanup();
                return Err("Failed to finish video recording: no video frames were recorded".into());
            }
            let count = self.pacer.finish_fill(elapsed_ms);
            if let Err(error) = self.write_repeated(count) {
                self.cleanup();
                return Err(error);
            }
            self.last_ms = elapsed_ms;
        }
        // Always flush the final frame at least once, even when it arrived at the same timestamp.
        if let Err(error) = self.write_repeated(1) {
            self.cleanup();
            return Err(error);
        }
        self.stdin.take();
        let status = match self.child.take() {
            Some(mut child) => child.wait().map_err(|error| format!("Failed to wait for ffmpeg: {error}")),
            None => Err("Failed to finish video recording: ffmpeg was never started".into()),
        };
        match status {
            Ok(status) if status.success() => Ok(canonical(&self.path)),
            Ok(status) => Err(format!("ffmpeg exited with {status} while recording {}", self.path.display())),
            Err(error) => Err(error),
        }
    }

    fn cleanup(&mut self) {
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
    }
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

    fn has_frame(&self) -> bool {
        self.first_ms.is_some()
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

    /// How many copies of the latest frame fill the time up to `elapsed_ms` at finish.
    fn finish_fill(&mut self, elapsed_ms: u64) -> u64 {
        let Some(first_ms) = self.first_ms else {
            return 0;
        };
        let desired = Self::frames_until(first_ms, self.fps, elapsed_ms);
        let count = desired.saturating_sub(self.emitted);
        self.emitted = self.emitted.max(desired);
        count
    }

    fn frames_until(first_ms: u64, fps: u32, elapsed_ms: u64) -> u64 {
        let scaled = elapsed_ms.saturating_sub(first_ms).saturating_mul(u64::from(fps));
        scaled.saturating_add(999) / 1000
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn pacing_fills_wall_clock_gaps_at_fps() {
        let mut pacer = Pacer::new(30);
        assert_eq!(pacer.new_frame(0), 0);
        assert_eq!(pacer.new_frame(33), 1);
        assert_eq!(pacer.new_frame(66), 1);
        assert_eq!(pacer.new_frame(1000), 28);
        assert_eq!(pacer.finish_fill(1500), 15);
        // Repeated or backwards timestamps never emit frames.
        assert_eq!(pacer.new_frame(1500), 0);
        assert_eq!(pacer.new_frame(1200), 0);
    }

    #[test]
    fn pacing_handles_sixty_fps_and_long_gaps() {
        let mut pacer = Pacer::new(60);
        assert_eq!(pacer.new_frame(100), 0);
        assert_eq!(pacer.new_frame(1100), 60);
        assert_eq!(pacer.finish_fill(1116), 1);
        let mut single = Pacer::new(30);
        assert_eq!(single.finish_fill(1000), 0);
        assert!(!single.has_frame());
    }

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        std::env::temp_dir().join(format!("rune-drive-video-{name}-{}-{nanos}", std::process::id()))
    }

    fn ffmpeg_available() -> bool {
        Process::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn records_mp4_and_finish_is_idempotent() {
        if !ffmpeg_available() {
            return;
        }
        let directory = temp_path("mp4");
        let video = directory.join("nested").join("recording.mp4");
        let mut recorder = Recorder::new(&Recording { video: video.clone(), fps: 30 });
        let red = vec![255u8, 0, 0, 255].repeat(4);
        let blue = vec![0u8, 0, 255, 255].repeat(16); // 4x4 exercises a mid-run size change
        recorder.frame(0, 2, 2, red);
        recorder.frame(100, 4, 4, blue.clone());
        let finished = recorder.finish(200, 4, 4, blue).expect("video recorded");
        let expected = fs::canonicalize(&video).expect("canonical path");
        assert_eq!(finished, expected.to_string_lossy());
        assert!(fs::metadata(&video).expect("video file").len() > 0);
        assert_eq!(recorder.finish(500, 2, 2, vec![0; 16]).expect("cached path"), finished);
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn reports_missing_frames_when_finished_without_one() {
        let directory = temp_path("empty");
        let mut recorder = Recorder::new(&Recording { video: directory.join("empty.mp4"), fps: 30 });
        let result = recorder.finish_with(0, None);
        assert!(result.is_err());
    }
}
