//! Runs a call: carries events between the sound devices, the voice models, the session and the
//! app, and leaves every decision to `call`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::audio::device::Devices;
use crate::audio::level;
use crate::audio::player::Played;
use crate::call::{Call, Effect, Input};
use crate::models::Models;
use crate::protocol::{In, Out, Server};
use crate::server::Client;
use crate::status::ServerEvent;
use crate::voice::{self, Voice};

const TICK: Duration = Duration::from_millis(100);
/// How long hanging up waits for the session to be tidied up. The app gives this program 10 s.
const FAREWELL: Duration = Duration::from_secs(8);

pub enum Msg {
    Command(In),
    Voice(voice::Event),
    Server(ServerEvent),
    Played(Played),
    Mic(Vec<f32>),
    DeviceFailed(String),
    /// What the call should know about it, and the error itself.
    RequestFailed(Input, String),
}

enum Job {
    Prompt(String),
    Interrupt,
}

/// Returns when the call is over. The app's commands arrive in `rx` as well, through a `tx` clone.
/// False when the session may still have the note that it is on a call.
pub fn run(
    server: &Server,
    session: &str,
    tx: &mpsc::Sender<Msg>,
    rx: &mpsc::Receiver<Msg>,
    mut out: impl FnMut(Out),
) -> bool {
    let tidied = connect(server, session, tx, rx, &mut out).unwrap_or_else(|message| {
        // The call never reached the session.
        out(Out::Error { message });
        true
    });
    out(Out::Ended);
    tidied
}

fn connect(
    server: &Server,
    session: &str,
    tx: &mpsc::Sender<Msg>,
    rx: &mpsc::Receiver<Msg>,
    out: &mut dyn FnMut(Out),
) -> Result<bool, String> {
    let client = Arc::new(Client::new(server, session)?);
    let heard = tx.clone();
    let voice = Voice::start(&Models::default(), Arc::new(move |event| drop(heard.send(Msg::Voice(event)))))?;

    let stop = Arc::new(AtomicBool::new(false));
    let follower = (client.clone(), stop.clone(), tx.clone());
    std::thread::spawn(move || {
        let (client, stop, tx) = follower;
        client.follow(&stop, |event| drop(tx.send(Msg::Server(event))));
    });
    let (jobs, jobs_rx) = mpsc::channel();
    let (gone_tx, gone) = mpsc::channel();
    let failed = tx.clone();
    std::thread::spawn(move || {
        let _ = gone_tx.send(work(&client, &jobs_rx, &failed));
    });

    let mut run = Run {
        call: Call::default(),
        started: Instant::now(),
        voice,
        devices: None,
        jobs,
        cut: Cut::default(),
        loud: 0.0,
        levels: 0,
    };
    run.until_ended(tx, rx, out);
    stop.store(true, Ordering::Relaxed);
    // Closes the devices, the models and the job queue.
    drop(run);
    Ok(matches!(gone.recv_timeout(FAREWELL), Ok(Ok(()))))
}

/// One thread talks to the server, so requests arrive in the order they were spoken. An error means
/// that the note could not be taken back.
fn work(client: &Client, jobs: &mpsc::Receiver<Job>, tx: &mpsc::Sender<Msg>) -> Result<(), String> {
    // Without the note the answers are only less suited to listening.
    let _ = client.set_note(true);
    for job in jobs {
        let (result, failure) = match job {
            Job::Prompt(text) => (client.prompt(&text), Input::PromptFailed),
            Job::Interrupt => (client.interrupt(), Input::InterruptFailed),
        };
        if let Err(error) = result {
            let _ = tx.send(Msg::RequestFailed(failure, error));
        }
    }
    client.set_note(false)
}

/// Tells sound that may be played from what still arrives of sentences that were cut off.
#[derive(Default)]
struct Cut {
    floor: u64,
    /// The highest id the voice was given. A question can overtake older lines, so not the last.
    handed: u64,
}

impl Cut {
    fn hand(&mut self, id: u64) {
        self.handed = self.handed.max(id);
    }

    fn cut(&mut self) {
        self.floor = self.handed;
    }

    fn passes(&self, id: u64) -> bool {
        id > self.floor
    }
}

struct Run {
    call: Call,
    started: Instant,
    voice: Voice,
    devices: Option<Devices>,
    jobs: mpsc::Sender<Job>,
    cut: Cut,
    loud: f32,
    levels: u32,
}

impl Run {
    fn until_ended(&mut self, tx: &mpsc::Sender<Msg>, rx: &mpsc::Receiver<Msg>, out: &mut dyn FnMut(Out)) {
        loop {
            let input = match rx.recv_timeout(TICK) {
                // The microphone opens only when somebody can listen to it.
                Ok(Msg::Voice(voice::Event::Ready)) => match open(tx) {
                    Ok(devices) => {
                        self.devices = Some(devices);
                        Some(Input::Ready)
                    }
                    Err(error) => Some(Input::VoiceFailed(error)),
                },
                Ok(message) => self.input(message, out),
                Err(_) => None,
            };
            for input in input.into_iter().chain([Input::Tick]) {
                let now = self.started.elapsed().as_millis() as u64;
                for effect in self.call.step(input, now) {
                    match effect {
                        Effect::Speak { id, text } => {
                            self.cut.hand(id);
                            self.voice.speak(id, &text);
                        }
                        Effect::Pause | Effect::Resume => {
                            if let Some(devices) = &self.devices {
                                devices.player.pause(effect == Effect::Pause);
                            }
                        }
                        Effect::StopSpeaking => {
                            self.voice.stop_speaking();
                            self.cut.cut();
                            if let Some(devices) = &self.devices {
                                devices.player.clear();
                            }
                        }
                        Effect::Prompt(text) => drop(self.jobs.send(Job::Prompt(text))),
                        Effect::Interrupt => drop(self.jobs.send(Job::Interrupt)),
                        Effect::Emit(event) => out(event),
                        Effect::End => return,
                    }
                }
            }
        }
    }

    /// What a message means for the call, if anything.
    fn input(&mut self, message: Msg, out: &mut dyn FnMut(Out)) -> Option<Input> {
        Some(match message {
            Msg::Mic(frame) => {
                self.mic(&frame, out);
                return None;
            }
            Msg::Command(In::Mute { on }) => {
                if on {
                    out(Out::Level { value: 0.0 });
                }
                Input::Mute(on)
            }
            Msg::Command(In::Quiet) => Input::Quiet,
            Msg::Command(In::Hangup) => Input::HangUp,
            Msg::Command(In::Start { .. } | In::Forget { .. } | In::Download | In::Remove) => return None,
            Msg::Server(event) => Input::Server(event),
            Msg::Played(Played::Started(id)) if self.cut.passes(id) => Input::PlayStarted(id),
            Msg::Played(Played::Done(id)) if self.cut.passes(id) => Input::PlayDone(id),
            Msg::Played(_) => return None,
            Msg::DeviceFailed(error) => Input::VoiceFailed(error),
            Msg::RequestFailed(failure, error) => {
                out(Out::Notice { text: error });
                failure
            }
            Msg::Voice(event) => match event {
                voice::Event::Audio { id, samples } => {
                    if let Some(devices) = self.devices.as_ref().filter(|_| self.cut.passes(id)) {
                        devices.player.push(id, &samples);
                    }
                    return None;
                }
                voice::Event::AudioEnd { id } => {
                    if let Some(devices) = self.devices.as_ref().filter(|_| self.cut.passes(id)) {
                        devices.player.end(id);
                    }
                    return None;
                }
                voice::Event::Ready => return None,
                voice::Event::SpeechStarted => Input::SpeechStarted,
                voice::Event::Partial(text) => Input::Partial(text),
                voice::Event::Final(text) => Input::Final(text),
                voice::Event::NoSpeech => Input::NoSpeech,
                voice::Event::Failed(error) => Input::VoiceFailed(error),
            },
        })
    }

    fn mic(&mut self, frame: &[f32], out: &mut dyn FnMut(Out)) {
        if self.call.muted() {
            // Silence instead of nothing: it ends a sentence that was cut off by muting.
            return self.voice.hear(vec![0.0; frame.len()]);
        }
        self.voice.hear(frame.to_vec());
        self.loud = self.loud.max(level(frame));
        self.levels += 1;
        if self.levels == 6 {
            out(Out::Level { value: (self.loud * 100.0).round() / 100.0 });
            (self.levels, self.loud) = (0, 0.0);
        }
    }
}

fn open(tx: &mpsc::Sender<Msg>) -> Result<Devices, String> {
    let (played, mic, failed) = (tx.clone(), tx.clone(), tx.clone());
    Devices::open(
        move |event| drop(played.send(Msg::Played(event))),
        move |frame| drop(mic.send(Msg::Mic(frame.to_vec()))),
        move |error| drop(failed.send(Msg::DeviceFailed(error))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rehearsal::Rehearsal;

    fn one_prompt(client: &Client) -> (Result<(), String>, mpsc::Receiver<Msg>) {
        let (jobs, jobs_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        jobs.send(Job::Prompt("fix it".into())).unwrap();
        drop(jobs);
        (work(client, &jobs_rx, &tx), rx)
    }

    #[test]
    fn the_session_has_the_note_only_during_the_call() {
        let server = Rehearsal::start();
        let (tidied, _rx) = one_prompt(&Client::new(&server.address(), "ses_1").unwrap());
        assert_eq!(tidied, Ok(()));
        let note = "/api/experimental/session/ses_1/instructions/entries/voice-call";
        let expected = [format!("PUT {note}"), "POST /api/session/ses_1/prompt".into(), format!("DELETE {note}")];
        assert_eq!(server.requests(), expected);
    }

    #[test]
    fn a_note_that_stays_is_reported() {
        let server = Rehearsal::start();
        let mut address = server.address();
        address.auth = None;
        let (tidied, rx) = one_prompt(&Client::new(&address, "ses_1").unwrap());
        assert!(tidied.is_err());
        assert!(matches!(rx.try_recv(), Ok(Msg::RequestFailed(Input::PromptFailed, _))));
    }

    #[test]
    fn a_line_that_overtook_others_is_cut_off_with_them() {
        let mut cut = Cut::default();
        for id in [1, 4, 2] {
            cut.hand(id);
        }
        assert!(cut.passes(2) && cut.passes(4));
        cut.cut();
        assert!(!cut.passes(2) && !cut.passes(4));
        assert!(cut.passes(5));
    }
}
