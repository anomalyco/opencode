//! Every event stream this process reads, so a network change or a wake from sleep can check
//! them all at once ([`verify`]). After either, no stream that looks up can be trusted: a
//! connection that died while the machine slept, or whose route went with the old network, just
//! goes quiet, and its read would wait out the idle limit before anyone knew. So each is
//! suspect: its server is asked once, on a fresh connection with a 1 s bound, whether it answers,
//! and the stream is replaced unless it has spoken since. A server that doesn't answer is said to
//! be unreachable at once (`Incoming::Unanswered`, typed). Nothing polls: it runs when the OS
//! says the network changed or the machine woke.
//!
//! Advancing a stream's epoch immediately wakes the shared `opencode-events-rune` poller so the
//! superseded socket FD is deregistered and closed at once with zero lingering reader threads.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rune_core::Waker;
use rune_core::time::Instant;

use super::{Incoming, Server, http, sse_reactor};
use crate::wire_error::{WireError, transport};

/// How long a verifying request may take: past it, the server counts as not answering.
const CHECK: Duration = Duration::from_secs(1);

/// Ownership and wire activity of a tracked event stream:
/// - `Silent { epoch }`: no line has been read yet; `epoch` speaks for the stream.
/// - `Active { epoch, last_heard }`: at least one line (including heartbeats) arrived at
///   `last_heard`; `epoch` speaks for the stream.
/// - `Closed`: the owning hub/inbox closed; no epoch speaks for the stream and `verify` skips it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Track {
    Silent { epoch: u64 },
    Active { epoch: u64, last_heard: Instant },
    Closed,
}

enum TrackEvent {
    LineRead { epoch: u64, at: Instant },
    VerifyChecked { started_at: Instant },
    Close,
}

enum TrackEffect {
    Keep,
    Replace { epoch: u64 },
}

impl Track {
    fn is_live(self, epoch: u64) -> bool {
        matches!(self, Self::Silent { epoch: e } | Self::Active { epoch: e, .. } if e == epoch)
    }

    fn step(&mut self, event: TrackEvent) -> TrackEffect {
        match (*self, event) {
            (_, TrackEvent::Close) => {
                *self = Self::Closed;
                TrackEffect::Keep
            }
            (Self::Closed, _) => TrackEffect::Keep,
            (Self::Silent { epoch } | Self::Active { epoch, .. }, TrackEvent::LineRead { epoch: ev_epoch, at }) => {
                if ev_epoch == epoch {
                    *self = Self::Active { epoch, last_heard: at };
                }
                TrackEffect::Keep
            }
            (Self::Active { last_heard, .. }, TrackEvent::VerifyChecked { started_at }) if last_heard > started_at => {
                TrackEffect::Keep
            }
            (Self::Silent { epoch }, TrackEvent::VerifyChecked { .. }) => {
                let next = epoch + 1;
                *self = Self::Silent { epoch: next };
                TrackEffect::Replace { epoch: next }
            }
            (Self::Active { epoch, last_heard }, TrackEvent::VerifyChecked { .. }) => {
                let next = epoch + 1;
                *self = Self::Active { epoch: next, last_heard };
                TrackEffect::Replace { epoch: next }
            }
        }
    }
}

/// One server's event stream for one inbox (a window, or a hub of several).
pub(super) struct Stream {
    pub server: Server,
    pub idle: Duration,
    pub inbox: Sender<Incoming>,
    pub wake: Waker,
    /// Owning epoch and last wire activity, stepped through [`Track::step`].
    track: Mutex<Track>,
}

static STREAMS: Mutex<Vec<Weak<Stream>>> = Mutex::new(Vec::new());

impl Stream {
    /// A stream to read, known to [`verify`] for as long as it remains open. Returns its
    /// initial epoch captured before publishing into `STREAMS` so a concurrent [`verify`] cannot
    /// race and spawn a second reader for the same epoch.
    pub fn new(server: Server, idle: Duration, inbox: Sender<Incoming>, wake: Waker) -> (Arc<Stream>, u64) {
        const INITIAL_EPOCH: u64 = 0;
        let s = Arc::new(Stream { server, idle, inbox, wake, track: Mutex::new(Track::Silent { epoch: INITIAL_EPOCH }) });
        let mut all = STREAMS.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|w| w.strong_count() > 0);
        all.push(Arc::downgrade(&s));
        (s, INITIAL_EPOCH)
    }

    /// Whether `epoch` still speaks for the stream (false once superseded or closed).
    pub fn live(&self, epoch: u64) -> bool {
        self.track.lock().unwrap_or_else(|e| e.into_inner()).is_live(epoch)
    }

    pub fn is_closed(&self) -> bool {
        matches!(*self.track.lock().unwrap_or_else(|e| e.into_inner()), Track::Closed)
    }

    pub fn close(&self) {
        self.track.lock().unwrap_or_else(|e| e.into_inner()).step(TrackEvent::Close);
    }

    pub fn heard(&self, epoch: u64, at: Instant) {
        self.track.lock().unwrap_or_else(|e| e.into_inner()).step(TrackEvent::LineRead { epoch, at });
    }
}

/// After a network change or a wake: each stream's server is asked once whether it answers, and
/// each stream that hasn't spoken since is replaced by a fresh one (one whose server didn't
/// answer says so first). Returns at once; the checks run on Rune's shared task pool.
pub fn verify() {
    let at = Instant::now();
    let all: Vec<Arc<Stream>> = STREAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|s| !s.is_closed())
        .collect();
    for s in all {
        rune_core::task::spawn("opencode-verify", move || check(&s, at)).ok();
    }
}

fn check(s: &Arc<Stream>, at: Instant) {
    if s.is_closed() {
        return;
    }
    let answer = answers(&s.server);
    let TrackEffect::Replace { epoch } = s
        .track
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .step(TrackEvent::VerifyChecked { started_at: at })
    else {
        return;
    };
    if let Err(e) = answer {
        // Said before the new stream's own try, which may take its time to fail.
        if s.inbox.send(Incoming::Unanswered(e)).is_err() {
            s.close();
            sse_reactor::on_stream_closed();
            return;
        }
        (s.wake)();
    }
    // Wake the shared poller and prune stale timers so the superseded socket FD closes at once.
    sse_reactor::on_stream_closed();
    sse_reactor::start_epoch(Arc::clone(s), epoch, true);
}

/// Whether `server` answers at all, on a connection of its own (a pooled one may be the dead
/// one): any HTTP answer counts, a refusal or silence past [`CHECK`] doesn't.
fn answers(server: &Server) -> Result<(), WireError> {
    let config = net_trust::agent_config_for(&server.base)
        .timeout_global(Some(CHECK))
        .http_status_as_error(false)
        .max_redirects(0)
        .max_idle_connections(0);
    let agent = net_trust::build_agent(if http::loopback(&server.base) { config.proxy(None) } else { config }.build());
    let mut req = agent.get(format!("{}/api/info", server.base));
    if let Some(a) = &server.auth {
        req = req.header("Authorization", a);
    }
    req.call().map(drop).map_err(|e| WireError::new("GET", "/api/info", transport(e)))
}
