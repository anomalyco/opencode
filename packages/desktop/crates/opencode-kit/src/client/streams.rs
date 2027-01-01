//! Every event stream this process reads, so a network change or a wake from sleep can check
//! them all at once ([`verify`]). Each stream's server is asked once, on a fresh connection with
//! a 1 s bound, whether it answers. A server that doesn't answer is reported unreachable at once
//! (`Incoming::Unanswered`, typed) and its stream is replaced. When the server answers healthy,
//! a stream that heard wire bytes (events or 15 s heartbeats) recently on both monotonic and wall
//! clocks is kept alive instead of falsely torn down on focus regain or noisy OS network ticks,
//! while silent, stale, or post-sleep streams (where macOS monotonic `Instant` pauses during sleep
//! but wall-clock `SystemTime` advances) are replaced cleanly.
//!
//! Advancing a stream's epoch immediately wakes the shared `opencode-events-rune` poller so the
//! superseded socket FD is deregistered and closed at once with zero lingering reader threads.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

use rune_core::Waker;
use rune_core::time::Instant;

use super::{Incoming, Server, SseStreamFilter, http, sse_reactor};
use crate::wire_error::{WireError, transport};

/// How long a verifying request may take: past it, the server counts as not answering.
const CHECK: Duration = Duration::from_secs(1);

/// Maximum silence age (15 s server heartbeat + 5 s jitter margin) under which a healthy stream
/// whose server answered `/api/info` is kept alive rather than replaced.
const RECENT_HEARD: Duration = Duration::from_secs(20);

/// Ownership and wire activity of a tracked event stream:
/// - `Silent { epoch }`: no line has been read yet; `epoch` speaks for the stream.
/// - `Active { epoch, last_heard, last_heard_wall }`: at least one line (including heartbeats)
///   arrived at `last_heard` / `last_heard_wall`; `epoch` speaks for the stream.
/// - `Closed`: the owning hub/inbox closed; no epoch speaks for the stream and `verify` skips it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Track {
    Silent { epoch: u64 },
    Active { epoch: u64, last_heard: Instant, last_heard_wall: SystemTime },
    Closed,
}

enum TrackEvent {
    LineRead { epoch: u64, at: Instant, wall: SystemTime },
    VerifyChecked {
        expected_epoch: u64,
        started_at: Instant,
        wall: SystemTime,
        answered: bool,
        quiet_threshold: Duration,
    },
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
            (
                Self::Silent { epoch } | Self::Active { epoch, .. },
                TrackEvent::LineRead { epoch: ev_epoch, at, wall },
            ) => {
                if ev_epoch == epoch {
                    *self = Self::Active { epoch, last_heard: at, last_heard_wall: wall };
                }
                TrackEffect::Keep
            }
            (
                Self::Silent { epoch } | Self::Active { epoch, .. },
                TrackEvent::VerifyChecked { expected_epoch, .. },
            ) if epoch != expected_epoch => TrackEffect::Keep,
            (Self::Active { last_heard, .. }, TrackEvent::VerifyChecked { started_at, .. })
                if last_heard > started_at =>
            {
                TrackEffect::Keep
            }
            (
                Self::Active { last_heard, last_heard_wall, .. },
                TrackEvent::VerifyChecked { started_at, wall, answered: true, quiet_threshold, .. },
            ) if started_at.saturating_duration_since(last_heard) <= quiet_threshold
                && wall.duration_since(last_heard_wall).is_ok_and(|d| d <= quiet_threshold) =>
            {
                TrackEffect::Keep
            }
            (Self::Silent { epoch }, TrackEvent::VerifyChecked { .. }) => {
                let next = epoch + 1;
                *self = Self::Silent { epoch: next };
                TrackEffect::Replace { epoch: next }
            }
            (Self::Active { epoch, last_heard, last_heard_wall }, TrackEvent::VerifyChecked { .. }) => {
                let next = epoch + 1;
                *self = Self::Active { epoch: next, last_heard, last_heard_wall };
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
    /// Leaf-locked payload-preparation filter shared with the owning `EventHub`.
    pub filter: Arc<SseStreamFilter>,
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
        let s = Arc::new(Stream { server, idle, inbox, wake, filter: Arc::new(SseStreamFilter::permissive()), track: Mutex::new(Track::Silent { epoch: INITIAL_EPOCH }) });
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

    fn current_epoch(&self) -> Option<u64> {
        match *self.track.lock().unwrap_or_else(|e| e.into_inner()) {
            Track::Silent { epoch } | Track::Active { epoch, .. } => Some(epoch),
            Track::Closed => None,
        }
    }

    pub fn close(&self) {
        self.track.lock().unwrap_or_else(|e| e.into_inner()).step(TrackEvent::Close);
    }

    pub fn heard(&self, epoch: u64, at: Instant) {
        self.track
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .step(TrackEvent::LineRead { epoch, at, wall: SystemTime::now() });
    }
}

/// After a network change or a wake: each stream's server is asked once whether it answers. A
/// stream whose server didn't answer reports `Incoming::Unanswered` and is replaced; a stream
/// whose server answered healthy is kept if it heard wire bytes recently on both monotonic and
/// wall clocks, and replaced otherwise. Each probe pins the epoch it observed so a slower
/// overlapping probe cannot replace a fresh reader started by a faster probe.
pub fn verify() {
    let at = Instant::now();
    let wall = SystemTime::now();
    let streams: Vec<Arc<Stream>> = STREAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for s in streams {
        let Some(expected_epoch) = s.current_epoch() else { continue };
        rune_core::task::spawn("opencode-verify", move || check(&s, expected_epoch, at, wall)).ok();
    }
}

fn check(s: &Arc<Stream>, expected_epoch: u64, at: Instant, wall: SystemTime) {
    if !s.live(expected_epoch) {
        return;
    }
    let answer = answers(&s.server);
    let healthy = matches!(answer, Ok(true));
    let quiet_threshold = RECENT_HEARD.min(s.idle / 2);
    let TrackEffect::Replace { epoch } = s
        .track
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .step(TrackEvent::VerifyChecked {
            expected_epoch,
            started_at: at,
            wall,
            answered: healthy,
            quiet_threshold,
        })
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

/// Probes `server` on a fresh connection (a pooled one may be dead): returns `Ok(true)` only for
/// HTTP `2xx` responses, `Ok(false)` for non-`2xx` HTTP errors (e.g. `401`/`503`, which must not
/// be treated as healthy), and `Err(WireError)` on transport refusal or silence past [`CHECK`].
fn answers(server: &Server) -> Result<bool, WireError> {
    let agent = if let Some(cfg) = server.p2p_config() {
        super::p2p::p2p_agent(cfg, 0)
    } else {
        let config = net_trust::agent_config_for(&server.base)
            .timeout_global(Some(CHECK))
            .http_status_as_error(false)
            .max_redirects(0)
            .max_idle_connections(0);
        net_trust::build_agent(if http::loopback(&server.base) { config.proxy(None) } else { config }.build())
    };
    let mut req = agent
        .get(server.endpoint_url("/api/info"))
        .config()
        .timeout_global(Some(CHECK))
        .build();
    if let Some(a) = &server.auth {
        req = req.header("Authorization", a);
    }
    req.call()
        .map(|resp| (200..300).contains(&resp.status().as_u16()))
        .map_err(|e| WireError::new("GET", "/api/info", transport(e)))
}
