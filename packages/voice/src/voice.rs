//! The ears and the mouth of a call. Everything runs on this machine: voice activity (Silero),
//! recognition (Parakeet) and speech (Pocket TTS).

mod endpoint;
mod listener;
mod speaker;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};

use crate::models::Models;

pub enum Event {
    Ready,
    /// Always followed by `Final` or `NoSpeech`.
    SpeechStarted,
    Partial(String),
    Final(String),
    NoSpeech,
    /// Speech for the line `id` at `audio::SAY_RATE`. Ids only grow.
    Audio {
        id: u64,
        samples: Vec<f32>,
    },
    AudioEnd {
        id: u64,
    },
    Failed(String),
}

pub type Report = Arc<dyn Fn(Event) + Send + Sync>;

/// A line to say, and how often the voice had been stopped when it was asked for.
struct Line {
    stops: u64,
    id: u64,
    text: String,
}

pub struct Voice {
    frames: mpsc::Sender<Vec<f32>>,
    lines: mpsc::Sender<Line>,
    /// Counts the times the voice was stopped; speech made for an older count is thrown away.
    stops: Arc<AtomicU64>,
}

impl Voice {
    /// Loads the models in the background and reports `Ready`.
    pub fn start(models: &Models, report: Report) -> Result<Self, String> {
        if models.missing_bytes() > 0 {
            return Err("The voice models are not on this computer yet.".into());
        }
        let vad = models.vad()?;
        let stt_dir = models.path("stt");
        let tts_dir = models.path("tts");
        let threads = threads();
        let (frames, frames_rx) = mpsc::channel();
        let (lines, lines_rx) = mpsc::channel();
        let stops = Arc::new(AtomicU64::new(0));
        let speaker_stops = stops.clone();
        std::thread::spawn(move || {
            let speaker = std::thread::spawn(move || speaker::Speaker::load(&tts_dir, threads));
            let listener = listener::Listener::load(&vad, &stt_dir, threads, report.clone());
            let speaker = speaker.join().unwrap_or_else(|_| Err("The voice could not be loaded.".into()));
            match (listener, speaker) {
                (Ok(listener), Ok(speaker)) => {
                    let speaker_report = report.clone();
                    std::thread::spawn(move || speaker.run(&lines_rx, &speaker_stops, &speaker_report));
                    // What was said while the models were loading is not an answer to anything.
                    while frames_rx.try_recv().is_ok() {}
                    report(Event::Ready);
                    listener.run(&frames_rx);
                }
                (Err(error), _) | (_, Err(error)) => report(Event::Failed(error)),
            }
        });
        Ok(Self { frames, lines, stops })
    }

    pub fn hear(&self, frame: Vec<f32>) {
        let _ = self.frames.send(frame);
    }

    pub fn speak(&self, id: u64, text: &str) {
        let _ = self.lines.send(Line { stops: self.stops.load(Ordering::SeqCst), id, text: text.into() });
    }

    pub fn stop_speaking(&self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }
}

/// Four threads are the best trade on laptops: more gain little and slow the user's build down.
fn threads() -> i32 {
    std::thread::available_parallelism().map_or(2, |count| count.get() / 2).clamp(1, 4) as i32
}
