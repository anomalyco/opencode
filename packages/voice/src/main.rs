//! The voice side of a call with an OpenCode session. The desktop app starts this program and
//! talks to it in JSON lines (`protocol`). Listening and speaking happen on this computer; the
//! session goes on thinking with its own model.

mod audio;
mod call;
mod engine;
mod intent;
mod models;
mod protocol;
#[cfg(test)]
mod rehearsal;
mod server;
mod speech;
mod status;
mod voice;

use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use engine::Msg;
use models::Models;
use protocol::{In, Out};
use server::Client;

fn emit(event: &Out) {
    let mut stdout = std::io::stdout().lock();
    let line = serde_json::to_string(event).unwrap_or_default();
    // The app reads until the end of its pipe; if it is gone, stdin ends too.
    let _ = writeln!(stdout, "{line}").and_then(|()| stdout.flush());
}

/// Fails when the session may still have the note that it is on a call. The app then tries again
/// with `In::Forget`.
fn main() -> ExitCode {
    emit(&Out::Hello { version: protocol::VERSION });
    let (tx, rx) = mpsc::channel();
    let commands = tx.clone();
    let fetching = Arc::new(AtomicBool::new(false));
    let downloading = fetching.clone();
    std::thread::spawn(move || {
        let pass = |command| {
            match command {
                In::Download => downloading.store(true, Ordering::Relaxed),
                // Nobody reads the commands during a download; the next one starts afresh.
                In::Hangup if downloading.load(Ordering::Relaxed) => {
                    emit(&Out::Ended);
                    std::process::exit(0);
                }
                _ => {}
            }
            let _ = commands.send(Msg::Command(command));
        };
        for line in std::io::stdin().lines().map_while(Result::ok) {
            match serde_json::from_str(&line) {
                Ok(command) => pass(command),
                Err(error) => emit(&Out::Notice { text: format!("not understood: {error}") }),
            }
        }
        // The app is gone, however it went: nobody could end the call any more.
        pass(In::Hangup);
    });

    let models = Models::default();
    while let Ok(message) = rx.recv() {
        let Msg::Command(command) = message else { continue };
        match command {
            In::Start { server, session } => match models.missing_bytes() {
                0 => return exit(engine::run(&server, &session, &tx, &rx, |event| emit(&event))),
                bytes => emit(&Out::NeedsModels { bytes }),
            },
            In::Forget { server, session } => {
                let done = Client::new(&server, &session).and_then(|client| client.set_note(false));
                return exit(done.is_ok());
            }
            In::Download => {
                let result = download(&models);
                fetching.store(false, Ordering::Relaxed);
                emit(&result.map_or_else(|message| Out::Error { message }, |()| Out::Downloaded));
            }
            In::Remove => emit(&models.remove().map_or_else(|message| Out::Error { message }, |()| Out::Removed)),
            In::Hangup => {
                emit(&Out::Ended);
                break;
            }
            In::Mute { .. } | In::Quiet => {}
        }
    }
    ExitCode::SUCCESS
}

fn exit(tidied: bool) -> ExitCode {
    if tidied { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn download(models: &Models) -> Result<(), String> {
    let mut shown = u64::MAX;
    models.download(|done, total| {
        let percent = done * 100 / total.max(1);
        if percent != shown {
            shown = percent;
            emit(&Out::Download { done, total });
        }
    })
}
