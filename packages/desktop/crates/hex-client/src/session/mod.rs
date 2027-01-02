//! One dictation, from the press to the words, on its own thread: finds Hex (starting an
//! installed Hex that isn't running), records through the transport this OS's Hex offers, and
//! reports what it heard.
//!
//! - Hex's capture API (`captured.rs`), wherever Hex has it: Hex records the microphone the user
//!   chose in Hex, sends the words so far where it offers them, and answers the whole transcript
//!   when the app finishes.
//! - Windows Hex from before it had one: the app records the default microphone itself and
//!   pushes it to a live stream (`streamed.rs`), which also sends partial text while it listens.

#[cfg(not(target_arch = "wasm32"))]
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

// The page's clock in a browser, where std's panics; std's own natively.
use web_time::Instant;

use crate::install::{Fix, Presence};
use crate::{Hex, NOT_RUNNING, OUTDATED};

mod captured;
#[cfg(windows)]
mod streamed;

/// How long the microphone stays open after the stop, so a last word said as the stop is
/// pressed lands. Hex's own shortcut keeps 200 ms after release.
pub const TAIL: Duration = Duration::from_millis(350);
/// How long a Hex this started has to publish its endpoint.
const LAUNCH_WAIT: Duration = Duration::from_secs(20);
/// Maximum wait for Hex's loopback TCP listener after its endpoint file appears.
const READY_WAIT: Duration = Duration::from_millis(300);
/// Initial backoff delay between endpoint-readiness probes.
const READY_INITIAL_BACKOFF: Duration = Duration::from_millis(5);
/// Maximum backoff delay between endpoint-readiness probes.
const READY_MAX_BACKOFF: Duration = Duration::from_millis(80);
/// Per-attempt loopback TCP connect timeout while waiting for Hex to accept connections.
const READY_PROBE_TIMEOUT: Duration = Duration::from_millis(50);

/// What the app tells a dictation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Finish: the words come back.
    Stop,
    /// Throw the recording away.
    Cancel,
}

/// What a dictation heard, in order: `Ready`, any `Partial`s, then `Words` or `Failed`. A
/// cancelled one ends with nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    /// Hex is listening.
    Ready,
    /// The words so far while it listens: `stable` won't change, `tentative` may.
    Partial { stable: String, tentative: String },
    /// The finished transcript.
    Words(String),
    Failed(Problem),
}

/// Why a dictation couldn't happen, as the app says it, and what it offers to do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub says: String,
    pub fix: Option<Fix>,
}

pub const NOT_INSTALLED: &str = "Hex isn't installed";
pub const MIC_BLOCKED: &str = "Windows is blocking microphone access";
pub const NO_MICROPHONE: &str = "No microphone found";

impl Problem {
    /// Hex's or the microphone's words, with the fix they call for: open Hex when it isn't
    /// running or isn't ready, update an old one.
    #[inline]
    pub fn of(says: impl Into<String>) -> Problem {
        Problem::of_string(says.into())
    }

    /// [`Problem::of`]'s one non-generic body: every caller is a failure path.
    #[cold]
    #[inline(never)]
    fn of_string(says: String) -> Problem {
        let fix = match says.as_str() {
            NOT_RUNNING | crate::NO_MODEL | crate::NO_ENGINE => Some(Fix::OpenHex),
            NOT_INSTALLED | OUTDATED => Some(Fix::Install),
            MIC_BLOCKED => Some(Fix::MicSettings),
            _ => None,
        };
        Problem { says, fix }
    }
}

/// Runs one dictation with Hex behind `file` (its data folder `support`), recording for
/// `source`, until `Cmd::Stop` gets the words or `Cmd::Cancel` (or the sender going away)
/// throws them away.
pub fn dictate(file: &Path, support: &Path, source: &str, cmds: &Receiver<Cmd>, heard: &mut dyn FnMut(Heard)) {
    dictate_with_levels(file, support, source, cmds, None, heard);
}

/// Like [`dictate`], optionally subscribing to `GET /dictations/{id}/levels` and writing the
/// newest sample into `levels`. Passing `None` opens no levels socket or reader thread.
pub fn dictate_with_levels(
    file: &Path,
    support: &Path,
    source: &str,
    cmds: &Receiver<Cmd>,
    levels: Option<&std::sync::Arc<crate::LevelSlot>>,
    heard: &mut dyn FnMut(Heard),
) {
    let warming = match crate::install::presence(file, support) {
        Presence::Missing => return heard(Heard::Failed(Problem::of(NOT_RUNNING))),
        Presence::Stopped => match start_hex(file, support, cmds) {
            Some(Ok(())) => true,
            Some(Err(p)) => return heard(Heard::Failed(p)),
            None => return,
        },
        Presence::Running => false,
    };
    match Hex::connect_at(file, source) {
        Ok(hex) => run(&hex, cmds, warming, levels, heard),
        Err(why) => heard(Heard::Failed(Problem::of(why))),
    }
}

/// Hex's own capture: every Hex off Windows has one; check `/capabilities` so a Hex whose
/// capture isn't ready yet offers to open Hex instead of asking for an update.
#[cfg(not(windows))]
fn run(
    hex: &Hex,
    cmds: &Receiver<Cmd>,
    warming: bool,
    levels: Option<&std::sync::Arc<crate::LevelSlot>>,
    heard: &mut dyn FnMut(Heard),
) {
    let records = hex.capabilities().is_some_and(|c| c.capture);
    captured::run(hex, cmds, warming, records, levels, heard);
}

/// Hex's own capture when this Windows Hex says it has one, else a stream the app records for.
#[cfg(windows)]
fn run(
    hex: &Hex,
    cmds: &Receiver<Cmd>,
    warming: bool,
    levels: Option<&std::sync::Arc<crate::LevelSlot>>,
    heard: &mut dyn FnMut(Heard),
) {
    match hex.capabilities() {
        Some(c) if c.capture => captured::run(hex, cmds, warming, true, levels, heard),
        _ => streamed::run(hex, cmds, warming, heard),
    }
}

/// Starts the installed Hex in the background and waits for its endpoint. None when the app
/// cancelled meanwhile.
fn start_hex(file: &Path, support: &Path, cmds: &Receiver<Cmd>) -> Option<Result<(), Problem>> {
    if let Err(why) = crate::install::launch(support, false) {
        return Some(Err(Problem { says: why, fix: Some(Fix::OpenHex) }));
    }
    let since = Instant::now();
    while !file.exists() {
        if since.elapsed() > LAUNCH_WAIT {
            return Some(Err(Problem::of(NOT_RUNNING)));
        }
        match wait_launch_cmd(cmds, Duration::from_millis(100)) {
            Some(Ok(())) => {}
            done => return done,
        }
    }
    // Hex writes its endpoint as it starts listening; probe with bounded backoff until it accepts.
    wait_ready(file, cmds)
}

fn wait_launch_cmd(cmds: &Receiver<Cmd>, wait: Duration) -> Option<Result<(), Problem>> {
    match cmds.recv_timeout(wait) {
        Ok(Cmd::Cancel) | Err(RecvTimeoutError::Disconnected) => None,
        // A stop before Hex is up has nothing to finish.
        Ok(Cmd::Stop) => Some(Err(Problem::of("Hex is still starting"))),
        Err(RecvTimeoutError::Timeout) => Some(Ok(())),
    }
}

fn wait_ready(file: &Path, cmds: &Receiver<Cmd>) -> Option<Result<(), Problem>> {
    let since = Instant::now();
    let mut delay = READY_INITIAL_BACKOFF;
    loop {
        let remaining = READY_WAIT.saturating_sub(since.elapsed());
        if remaining.is_zero() || endpoint_ready(file, remaining.min(READY_PROBE_TIMEOUT)) {
            return Some(Ok(()));
        }
        let sleep_for = delay.min(READY_WAIT.saturating_sub(since.elapsed()));
        if !sleep_for.is_zero() {
            match wait_launch_cmd(cmds, sleep_for) {
                Some(Ok(())) => {}
                done => return done,
            }
        }
        delay = delay.saturating_mul(2).min(READY_MAX_BACKOFF);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn endpoint_ready(file: &Path, timeout: Duration) -> bool {
    let Ok(bytes) = std::fs::read(file) else { return false };
    let Ok(text) = std::str::from_utf8(&bytes) else { return false };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return false };
    let Some(port) = v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|&p| p != 0) else {
        return false;
    };
    if v["token"].as_str().is_none() {
        return false;
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, timeout).is_ok()
}

#[cfg(target_arch = "wasm32")]
fn endpoint_ready(_file: &Path, _timeout: Duration) -> bool {
    true
}
