//! Cuts the microphone sound into turns and turns them into text.
//!
//! The recogniser reads whole stretches of speech, so the stretch is read again and again while the
//! user talks (for the captions) and once more as soon as they pause. That last reading runs during
//! the pause itself, so it usually costs no extra time.

use std::sync::{Arc, mpsc};
use std::time::Instant;

use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, SileroVadModelConfig, VadModelConfig, VoiceActivityDetector,
};

use super::endpoint::patience_ms;
use super::{Event, Report};
use crate::audio::HEAR_RATE;

const WINDOW: usize = 512;
/// The detector needs a moment to notice speech; the first sound of a word is in what came before.
const BEFORE: usize = HEAR_RATE as usize * 3 / 10;
/// The detector reports silence this long after it began.
const NOTICE_SECONDS: f32 = 0.1;
const NOTICE: usize = HEAR_RATE as usize / 10;
/// A pause this long inside a turn closes a stretch, so that long turns stay quick to read.
const STRETCH_PAUSE: usize = HEAR_RATE as usize * 3 / 10;
const CAPTION_EVERY: usize = HEAR_RATE as usize * 4 / 10;
/// Reading a longer stretch in one go would take too much memory and time.
const STRETCH_LIMIT: usize = HEAR_RATE as usize * 30;

fn ms(samples: usize) -> u64 {
    samples as u64 * 1000 / u64::from(HEAR_RATE)
}

struct Reader {
    jobs: mpsc::Sender<(u64, Vec<f32>)>,
    done: mpsc::Receiver<(u64, String, usize)>,
}

impl Reader {
    fn start(recognizer: Arc<OfflineRecognizer>) -> Self {
        let (jobs, jobs_rx) = mpsc::channel::<(u64, Vec<f32>)>();
        let (done_tx, done) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(mut job) = jobs_rx.recv() {
                // Only the latest reading is still wanted; older ones would hold it up.
                while let Ok(newer) = jobs_rx.try_recv() {
                    job = newer;
                }
                let (id, samples) = job;
                let start = Instant::now();
                let text = read(&recognizer, &samples);
                let took = start.elapsed().as_millis() as usize * HEAR_RATE as usize / 1000;
                if done_tx.send((id, text, took)).is_err() {
                    return;
                }
            }
        });
        Self { jobs, done }
    }
}

fn read(recognizer: &OfflineRecognizer, samples: &[f32]) -> String {
    let stream = recognizer.create_stream();
    stream.accept_waveform(HEAR_RATE as i32, samples);
    recognizer.decode(&stream);
    stream.get_result().map(|result| result.text.trim().to_string()).unwrap_or_default()
}

pub struct Listener {
    vad: VoiceActivityDetector,
    turns: Turns,
}

/// Decides from speech and silence when to read, and when a turn is over.
struct Turns {
    captions: Reader,
    finals: Reader,
    report: Report,
}

/// One turn of the user, from the first sound to the pause that ends it.
#[derive(Default)]
struct Turn {
    /// Text of the stretches already closed.
    text: String,
    stretch: Vec<f32>,
    /// Samples since the last speech; zero while talking.
    silence: usize,
    /// The reading of the current stretch that was asked for, and its text once it is there.
    reading: Option<u64>,
    read: Option<String>,
    since_caption: usize,
    caption: Option<u64>,
    caption_every: usize,
}

impl Turn {
    fn joined(&self, more: &str) -> String {
        joined(&self.text, more)
    }
}

/// Puts two stretches together. They overlap by a moment of sound, so the last word of the first
/// can come back as the first word of the second: it is kept once.
fn joined(text: &str, more: &str) -> String {
    let plain = |word: &str| word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    let last = text.split_whitespace().last().map(plain).unwrap_or_default();
    let (first, rest) = more.split_once(char::is_whitespace).unwrap_or((more, ""));
    let more = if !last.is_empty() && plain(first) == last { rest.trim_start() } else { more };
    match (text.is_empty(), more.is_empty()) {
        (true, _) => more.into(),
        (_, true) => text.into(),
        _ => format!("{text} {more}"),
    }
}

impl Listener {
    pub fn load(vad: &str, dir: &str, threads: i32, report: Report) -> Result<Self, String> {
        let path = |name: &str| Some(format!("{dir}/{name}"));
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.transducer.encoder = path("encoder.int8.onnx");
        config.model_config.transducer.decoder = path("decoder.int8.onnx");
        config.model_config.transducer.joiner = path("joiner.int8.onnx");
        config.model_config.model_type = Some("nemo_transducer".into());
        config.model_config.tokens = path("tokens.txt");
        config.model_config.num_threads = threads;
        let recognizer =
            Arc::new(OfflineRecognizer::create(&config).ok_or("The speech recogniser could not be loaded.")?);
        read(&recognizer, &vec![0.0; HEAR_RATE as usize]);
        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(vad.into()),
                threshold: 0.5,
                min_silence_duration: NOTICE_SECONDS,
                min_speech_duration: 0.1,
                window_size: WINDOW as i32,
                max_speech_duration: 1_000.0,
            },
            sample_rate: HEAR_RATE as i32,
            num_threads: 1,
            ..Default::default()
        };
        let vad = VoiceActivityDetector::create(&config, 60.0).ok_or("The voice detector could not be loaded.")?;
        let captions = Reader::start(recognizer.clone());
        Ok(Self { vad, turns: Turns { captions, finals: Reader::start(recognizer), report } })
    }

    pub fn run(self, frames: &mpsc::Receiver<Vec<f32>>) {
        let mut waiting: Vec<f32> = Vec::new();
        let mut before: Vec<f32> = Vec::new();
        let mut turn: Option<Turn> = None;
        let mut next = 0u64;
        for frame in frames {
            waiting.extend(frame);
            while waiting.len() >= WINDOW {
                let window: Vec<f32> = waiting.drain(..WINDOW).collect();
                self.vad.accept_waveform(&window);
                while !self.vad.is_empty() {
                    self.vad.pop();
                }
                let talking = self.vad.detected();
                let Some(current) = &mut turn else {
                    before.extend(&window);
                    let extra = before.len().saturating_sub(BEFORE + WINDOW);
                    before.drain(..extra);
                    if talking {
                        (self.turns.report)(Event::SpeechStarted);
                        turn = Some(Turn {
                            stretch: std::mem::take(&mut before),
                            caption_every: CAPTION_EVERY,
                            ..Default::default()
                        });
                    }
                    continue;
                };
                if self.turns.advance(current, &window, talking, &mut next) {
                    turn = None;
                }
            }
        }
    }
}

impl Turns {
    /// Takes in one window. True when the turn is over.
    fn advance(&self, turn: &mut Turn, window: &[f32], talking: bool, next: &mut u64) -> bool {
        if talking {
            if turn.silence > 0 {
                // They went on. A long enough pause closes the stretch before it.
                if turn.silence >= STRETCH_PAUSE
                    && let Some(text) = turn.read.take()
                {
                    turn.text = turn.joined(&text);
                    let keep = turn.stretch.len().min(BEFORE);
                    turn.stretch.drain(..turn.stretch.len() - keep);
                }
                turn.silence = 0;
                turn.reading = None;
                turn.read = None;
            }
            turn.stretch.extend(window);
            self.caption(turn, window.len(), next);
            if turn.stretch.len() > STRETCH_LIMIT {
                let text = self.read_now(std::mem::take(&mut turn.stretch), next);
                turn.text = turn.joined(&text);
            }
            return false;
        }
        turn.stretch.extend(window);
        turn.silence = if turn.silence == 0 { NOTICE } else { turn.silence + window.len() };
        if turn.reading.is_none() {
            *next += 1;
            turn.reading = Some(*next);
            let _ = self.finals.jobs.send((*next, turn.stretch.clone()));
        }
        while let Ok((id, text, _)) = self.finals.done.try_recv() {
            if turn.reading == Some(id) {
                (self.report)(Event::Partial(turn.joined(&text)));
                turn.read = Some(text);
            }
        }
        let Some(text) = &turn.read else { return false };
        let text = turn.joined(text);
        if text.is_empty() {
            (self.report)(Event::NoSpeech);
            return true;
        }
        if ms(turn.silence) < patience_ms(&text) {
            return false;
        }
        (self.report)(Event::Final(text));
        true
    }

    fn caption(&self, turn: &mut Turn, added: usize, next: &mut u64) {
        while let Ok((id, text, took)) = self.captions.done.try_recv() {
            if turn.caption == Some(id) {
                turn.caption = None;
                // On a slow machine captions come less often instead of falling behind.
                turn.caption_every = CAPTION_EVERY.max(took * 2);
                if !text.is_empty() {
                    (self.report)(Event::Partial(turn.joined(&text)));
                }
            }
        }
        turn.since_caption += added;
        if turn.caption.is_none() && turn.since_caption >= turn.caption_every {
            turn.since_caption = 0;
            *next += 1;
            turn.caption = Some(*next);
            let _ = self.captions.jobs.send((*next, turn.stretch.clone()));
        }
    }

    fn read_now(&self, samples: Vec<f32>, next: &mut u64) -> String {
        *next += 1;
        let _ = self.finals.jobs.send((*next, samples));
        while let Ok((id, text, _)) = self.finals.done.recv() {
            if id == *next {
                return text;
            }
        }
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A turn whose readings are answered by hand.
    struct Rig {
        turns: Turns,
        turn: Turn,
        next: u64,
        jobs: mpsc::Receiver<(u64, Vec<f32>)>,
        done: mpsc::Sender<(u64, String, usize)>,
        heard: Arc<Mutex<Vec<Event>>>,
    }

    impl Rig {
        fn new() -> Self {
            let (captions, _) = reader();
            let (finals, (jobs, done)) = reader();
            let heard = Arc::new(Mutex::new(Vec::new()));
            let log = heard.clone();
            let report: Report = Arc::new(move |event| log.lock().unwrap().push(event));
            let turn = Turn { caption_every: usize::MAX, ..Default::default() };
            Self { turns: Turns { captions, finals, report }, turn, next: 0, jobs, done, heard }
        }

        /// Feeds this much speech or silence. True when the turn ended.
        fn feed(&mut self, talking: bool, ms: usize) -> bool {
            let windows = ms * HEAR_RATE as usize / 1000 / WINDOW;
            (0..windows).any(|_| self.turns.advance(&mut self.turn, &[0.0; WINDOW], talking, &mut self.next))
        }

        /// Answers the only reading that was asked for, and tells how much sound it covered.
        fn read(&self, text: &str) -> usize {
            let (id, samples) = self.jobs.try_recv().unwrap();
            assert!(self.jobs.try_recv().is_err());
            self.done.send((id, text.into(), 0)).unwrap();
            samples.len()
        }

        fn last(&self) -> Option<Event> {
            self.heard.lock().unwrap().pop()
        }
    }

    type Other = (mpsc::Receiver<(u64, Vec<f32>)>, mpsc::Sender<(u64, String, usize)>);

    fn reader() -> (Reader, Other) {
        let (jobs, jobs_rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        (Reader { jobs, done }, (jobs_rx, done_tx))
    }

    #[test]
    fn a_finished_sentence_ends_the_turn_and_an_open_one_gets_more_time() {
        let mut rig = Rig::new();
        assert!(!rig.feed(true, 1_000));
        assert!(!rig.feed(false, 100));
        rig.read("Run the tests.");
        assert!(rig.feed(false, 500));
        assert!(matches!(rig.last(), Some(Event::Final(text)) if text == "Run the tests."));

        let mut rig = Rig::new();
        rig.feed(true, 1_000);
        rig.feed(false, 100);
        rig.read("Run the tests and");
        assert!(!rig.feed(false, 700));
        assert!(rig.feed(false, 500));
    }

    #[test]
    fn going_on_after_a_pause_keeps_what_was_said_before_it() {
        let mut rig = Rig::new();
        rig.feed(true, 2_000);
        rig.feed(false, 100);
        let first = rig.read("Run the tests and");
        assert!(!rig.feed(false, 400));
        rig.feed(true, 500);
        rig.feed(false, 100);
        // Only the new stretch is read again, not the whole turn.
        assert!(rig.read("and tell me what fails.") < first);
        assert!(rig.feed(false, 500));
        assert!(matches!(rig.last(), Some(Event::Final(text)) if text == "Run the tests and tell me what fails."));
    }

    #[test]
    fn a_reading_from_before_they_went_on_is_not_used() {
        let mut rig = Rig::new();
        rig.feed(true, 1_000);
        rig.feed(false, 100);
        let (old, _) = rig.jobs.try_recv().unwrap();
        rig.feed(true, 500);
        rig.done.send((old, "Stop.".into(), 0)).unwrap();
        rig.feed(false, 100);
        rig.read("Stop the server.");
        assert!(rig.feed(false, 500));
        assert!(matches!(rig.last(), Some(Event::Final(text)) if text == "Stop the server."));
    }

    #[test]
    fn a_noise_without_words_is_no_turn() {
        let mut rig = Rig::new();
        rig.feed(true, 300);
        rig.feed(false, 100);
        rig.read("");
        assert!(rig.feed(false, 100));
        assert!(matches!(rig.last(), Some(Event::NoSpeech)));
    }

    #[test]
    fn stretches_are_joined_without_doubling_a_word() {
        assert_eq!(
            joined("Please run the tests, and", "And tell me what fails."),
            "Please run the tests, and tell me what fails."
        );
        assert_eq!(joined("Look at the parser.", "It fails."), "Look at the parser. It fails.");
        assert_eq!(joined("", "Hello there."), "Hello there.");
        assert_eq!(joined("Stop.", "stop"), "Stop.");
        assert_eq!(joined("Go on", ""), "Go on");
    }
}
