//! A page asked for before its reader existed: the launch asks for the restored session's newest
//! page beside its first reads (`launch::boot`), a round trip before the window connects and its
//! reader can ask.
//!
//! Never parks a `session-open` worker thread: if the early read already finished, its value is
//! handed directly to the foreground job; if it is still in flight, `"opencode-first-page"`
//! completes and publishes (or retries on failure) on its own thread while the foreground lanes
//! stay free to serve active tab switches immediately.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use opencode_kit::{client::Server, model::WireMessagePage};
use rune::time::Instant;

use super::{Fetch, FetchOpts};

type OnDone = Box<dyn FnOnce(Option<WireMessagePage>, Instant) + Send>;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum State {
    InFlight { asked: Instant, on_done: Option<OnDone> },
    Ready { asked: Instant, answer: Option<WireMessagePage>, ended: Instant },
    Consumed,
}

pub(super) enum Claim {
    Ready { value: WireMessagePage, asked: Instant, ended: Instant },
    Attached,
    Miss,
}

/// Pre-connect head-start page read for the restored session.
pub struct Early {
    path: String,
    state: Arc<Mutex<State>>,
}

/// How long an early page stands in for a read: the launch's own connect comes milliseconds
/// after it; a session opened later than this reads its page anew.
const FRESH: Duration = Duration::from_secs(10);

impl Early {
    /// Asks `server` for `path` on a thread of its own.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn ask(server: &Server, path: String) -> Option<Early> {
        let asked = Instant::now();
        let state = Arc::new(Mutex::new(State::InFlight { asked, on_done: None }));
        let (server, asked_path, shared) = (server.clone(), path.clone(), state.clone());
        std::thread::Builder::new()
            .name("opencode-first-page".into())
            .spawn(move || {
                let answer = server.read_early_message_page(&asked_path).ok();
                let ended = Instant::now();
                let deliver = {
                    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    match std::mem::replace(&mut *guard, State::Consumed) {
                        State::InFlight { on_done: Some(done), .. } => Some((done, answer)),
                        State::InFlight { asked, on_done: None } => {
                            *guard = State::Ready { asked, answer, ended };
                            None
                        }
                        other => {
                            *guard = other;
                            None
                        }
                    }
                };
                if let Some((done, answer)) = deliver {
                    done(answer, ended);
                }
            })
            .ok()?;
        Some(Early { path, state })
    }

    /// Claims the early read for `path` without blocking. If still in flight, `make_on_done`
    /// registers the completion callback executed on `"opencode-first-page"` when it finishes.
    pub(super) fn claim(&self, path: &str, make_on_done: impl FnOnce(Instant) -> OnDone) -> Claim {
        if self.path != path {
            return Claim::Miss;
        }
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match std::mem::replace(&mut *guard, State::Consumed) {
            State::InFlight { asked, on_done: None } if asked.elapsed() < FRESH => {
                let done = make_on_done(asked);
                *guard = State::InFlight { asked, on_done: Some(done) };
                Claim::Attached
            }
            State::Ready { asked, answer: Some(value), ended } if asked.elapsed() < FRESH => {
                Claim::Ready { value, asked, ended }
            }
            _ => Claim::Miss,
        }
    }
}

/// The live reader's direct HTTP reads of `server`.
pub(super) fn fetch(server: Server) -> Fetch {
    Arc::new(move |path, opts: FetchOpts| {
        server.read_message_page(path, opts.explicit_open, opts.single_message).map(|(page, t)| {
            crate::telemetry::note_read(t.first_byte, t.bytes, t.parsing);
            page
        })
    })
}
