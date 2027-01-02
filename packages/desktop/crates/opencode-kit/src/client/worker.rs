//! The connection's workers: the serial fetch queue answering `Request`s, the serial write queue
//! running `Write`s, and the shared event stream reactor, each waking the window when data lands.

mod writes;

use std::ops::ControlFlow;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rune_core::Waker;
use rune_core::machine::Effects;
use crate::async_task::{AsyncQueue, async_queue};

use self::writes::handle_write_boxed;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub use self::writes::{install_rewind_write_hook, install_session_menu_write_hook};

use super::{Incoming, Request, Server, Write, list};
use crate::wire_error::{WireError, WireKind};

/// Official `connectTimeout = 2_000` (`packages/client/src/solid/connection.ts:32`): how long
/// TCP connect + HTTP headers may take before aborting and retrying.
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Official `reconnectDelay = 1_000` (`packages/client/src/solid/connection.ts:33`): flat 1 s
/// delay between failed or dropped stream attempts, and the minimum uptime that resets `attempt`.
pub(super) const RECONNECT_DELAY_MS: u64 = 1_000;

/// Page size of [`SESSION_INDEX_PATH`] (`HOME_SESSION_PAGE_LIMIT = 500`,
/// `packages/app/src/home/sessions/index.ts:9`).
pub const SESSION_INDEX_LIMIT: usize = 500;

/// Bounded root-session index read (`packages/app/src/home/sessions/index.ts:9-28`:
/// `HOME_SESSION_PAGE_LIMIT = 500`, `order: "desc"`, `parentID: null`). Also passes
/// `archived=false` (matching `packages/app/src/shell/titlebar/recent-sessions.tsx:306`):
/// archiving advances `time.updated`, so omitting it lets recently archived sessions crowd
/// active roots out of the 500-row page; Inbox and Search fetch archived sessions separately.
pub const SESSION_INDEX_PATH: &str = "/api/session?parentID=null&archived=false&order=desc&limit=500";

/// Auth-refused (`401`/`403`), proxy-redirected (`WireKind::Redirected`), and captive-portal /
/// HTML login-wall (`WireKind::NotOpenCode`) reconnect backoff ladder (`5 s -> 15 s -> 30 s ->
/// 60 s`) so an expired cookie, Cloudflare Access / SSO redirect, or proxy wall stops hammering
/// `/api/event` at 1 req/s while locked or idle; `wake_reconnects()` (Sign In / `Online` /
/// `NetworkChange`) interrupts and resets at 0 ms.
const AUTH_RETRY_DELAYS_MS: [u64; 4] = [5_000, 15_000, 30_000, 60_000];

/// Lifecycle of one `/api/event` stream worker, matching `packages/client/src/solid/connection.ts`:
/// - `connectTimeout = 2_000` (`CONNECT_TIMEOUT`), `reconnectDelay = 1_000` (`RECONNECT_DELAY_MS`),
///   `defaultIdleTimeout = 45_000` (`EVENTS_IDLE`).
/// - Readiness gated on `server.connected`; distinguishes initial open (`Incoming::Opened`) from
///   reconnects (`Incoming::Reconnected`).
/// - Resets `attempt` to 0 only after a connection lasted at least `RECONNECT_DELAY_MS`.
/// - Retries transient failures every `RECONNECT_DELAY_MS` (faster on loopback), while explicit
///   `401`/`403` auth refusals step `AuthWaiting` (`5 s -> 15 s -> 30 s -> 60 s`) to avoid battery
///   drain; deliberate resyncs (`wake_reconnects` / `streams::verify`) interrupt and reset at 0 ms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StreamState {
    /// First attempt of a fresh stream, awaiting HTTP headers and `server.connected`.
    /// Handshake emits `Incoming::Opened`.
    Initial,
    /// Subsequent attempt (after a failure, drop, or `streams::verify` takeover), awaiting HTTP
    /// headers and `server.connected`. Handshake emits `Incoming::Reconnected`.
    Reconnecting {
        attempt: u32,
        /// Failure last reported to the window; an identical consecutive failure skips `wake()`.
        last_error: Option<WireError>,
    },
    /// Subsequent attempt after an auth refusal (`401`/`403`), preserving its backoff escalation
    /// step across consecutive refusals until credentials recover or `wake_reconnects()` fires.
    AuthReconnecting {
        auth_attempt: u32,
        last_error: WireError,
    },
    /// `server.connected` received at `connected_at`; forwarding events to the inbox.
    Open { connected_at: rune_core::time::Instant, attempt: u32 },
    /// Waiting `RECONNECT_DELAY_MS` (or loopback fast delay) before opening the next connection.
    Waiting {
        attempt: u32,
        last_error: WireError,
    },
    /// Waiting on the auth-refused backoff ladder (`5 s -> 15 s -> 30 s -> 60 s`); interrupted
    /// and reset immediately by [`StreamEvent::Woken`].
    AuthWaiting {
        auth_attempt: u32,
        last_error: WireError,
    },
    /// Terminated (inbox closed or superseded by a newer epoch in `streams::verify`).
    Closed,
}

pub(super) enum StreamEvent {
    /// A non-heartbeat SSE `data:` frame parsed from the stream; `connected` is true iff its
    /// `type` is `"server.connected"`.
    Frame { connected: bool, now: rune_core::time::Instant },
    /// The connection attempt failed, timed out, returned an unexpected response, rejected
    /// handshake, or ended (EOF).
    #[cfg(not(target_arch = "wasm32"))]
    Failed { error: WireError, loopback: bool, now: rune_core::time::Instant },
    /// Like `StreamEvent::Failed`, carrying an optional parsed HTTP `Retry-After` duration.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    FailedWithRetryAfter { error: WireError, loopback: bool, now: rune_core::time::Instant, retry_after: Option<Duration> },
    /// The retry sleep elapsed naturally.
    WaitElapsed,
    /// The retry sleep was interrupted early by `wake_reconnects()` (Sign In, `Online`,
    /// `NetworkChange`, or foreground resync): reset backoff immediately.
    Woken,
    /// The inbox closed or a newer `streams::verify` epoch took over.
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Handshake {
    Opened,
    Reconnected,
}

pub(super) enum StreamEffect {
    /// Forward `Incoming::Opened` or `Incoming::Reconnected` to `inbox`.
    DeliverHandshake(Handshake),
    /// Forward the current SSE frame to `inbox`.
    DeliverFrame,
    /// First event was not `server.connected`; close this response and feed `StreamEvent::Failed`.
    RejectHandshake(WireError),
    /// Report `Incoming::StreamDown(error)` to `inbox`, waking the window iff `wake` (both native
    /// and web always wake so `EventHub` drains `inbox` on every retry).
    ReportDown { error: WireError, #[allow(dead_code)] wake: bool },
    /// Wait `delay_ms`, interruptible by `wake_reconnects()`, then feed [`StreamEvent::WaitElapsed`]
    /// or [`StreamEvent::Woken`].
    Wait { delay_ms: u64 },
}

fn is_auth_refused(error: &WireError) -> bool {
    matches!(error.status(), Some(401 | 403))
        || matches!(error.kind, WireKind::Redirected { .. } | WireKind::NotOpenCode { .. })
}

fn auth_retry_delay_ms(auth_attempt: u32) -> u64 {
    let idx = usize::try_from(auth_attempt.saturating_sub(1)).unwrap_or(usize::MAX).min(AUTH_RETRY_DELAYS_MS.len() - 1);
    AUTH_RETRY_DELAYS_MS[idx]
}

pub(super) fn stream_step(state: &mut StreamState, event: StreamEvent) -> Effects<StreamEffect> {
    match (std::mem::replace(state, StreamState::Closed), event) {
        (_, StreamEvent::Closed) | (StreamState::Closed, _) => Effects::none(),
        (StreamState::Initial, StreamEvent::Frame { connected: true, now }) => {
            *state = StreamState::Open { connected_at: now, attempt: 0 };
            Effects::two(StreamEffect::DeliverHandshake(Handshake::Opened), StreamEffect::DeliverFrame)
        }
        (StreamState::Initial, StreamEvent::Frame { connected: false, .. }) => {
            *state = StreamState::Initial;
            Effects::one(StreamEffect::RejectHandshake(handshake_error()))
        }
        (StreamState::Reconnecting { attempt, .. }, StreamEvent::Frame { connected: true, now }) => {
            *state = StreamState::Open { connected_at: now, attempt };
            Effects::two(StreamEffect::DeliverHandshake(Handshake::Reconnected), StreamEffect::DeliverFrame)
        }
        (StreamState::Reconnecting { attempt, last_error }, StreamEvent::Frame { connected: false, .. }) => {
            *state = StreamState::Reconnecting { attempt, last_error };
            Effects::one(StreamEffect::RejectHandshake(handshake_error()))
        }
        (StreamState::AuthReconnecting { .. }, StreamEvent::Frame { connected: true, now }) => {
            *state = StreamState::Open { connected_at: now, attempt: 0 };
            Effects::two(StreamEffect::DeliverHandshake(Handshake::Reconnected), StreamEffect::DeliverFrame)
        }
        (StreamState::AuthReconnecting { auth_attempt, last_error }, StreamEvent::Frame { connected: false, .. }) => {
            *state = StreamState::AuthReconnecting { auth_attempt, last_error };
            Effects::one(StreamEffect::RejectHandshake(handshake_error()))
        }
        (StreamState::Open { connected_at, attempt }, StreamEvent::Frame { .. }) => {
            *state = StreamState::Open { connected_at, attempt };
            Effects::one(StreamEffect::DeliverFrame)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (
            prev @ (StreamState::Open { .. }
            | StreamState::Initial
            | StreamState::Reconnecting { .. }
            | StreamState::AuthReconnecting { .. }),
            StreamEvent::Failed { error, loopback, now },
        ) => step_failed(state, prev, error, loopback, now, None),
        (
            prev @ (StreamState::Open { .. }
            | StreamState::Initial
            | StreamState::Reconnecting { .. }
            | StreamState::AuthReconnecting { .. }),
            StreamEvent::FailedWithRetryAfter { error, loopback, now, retry_after },
        ) => step_failed(state, prev, error, loopback, now, retry_after),
        (StreamState::Waiting { attempt, last_error }, StreamEvent::WaitElapsed) => {
            *state = StreamState::Reconnecting { attempt, last_error: Some(last_error) };
            Effects::none()
        }
        (StreamState::AuthWaiting { auth_attempt, last_error }, StreamEvent::WaitElapsed) => {
            *state = StreamState::AuthReconnecting { auth_attempt, last_error };
            Effects::none()
        }
        (StreamState::Waiting { last_error, .. } | StreamState::AuthWaiting { last_error, .. }, StreamEvent::Woken) => {
            *state = StreamState::Reconnecting { attempt: 0, last_error: Some(last_error) };
            Effects::none()
        }
        (prev, _) => {
            *state = prev;
            Effects::none()
        }
    }
}

fn step_failed(
    state: &mut StreamState,
    prev: StreamState,
    error: WireError,
    loopback: bool,
    now: rune_core::time::Instant,
    retry_after: Option<Duration>,
) -> Effects<StreamEffect> {
    if is_auth_refused(&error) {
        let (prev_auth, wake) = match prev {
            StreamState::AuthReconnecting { auth_attempt, last_error } => (auth_attempt, last_error != error),
            StreamState::Reconnecting { last_error, .. } => (0, last_error.as_ref() != Some(&error)),
            StreamState::Open { .. } | StreamState::Initial => (0, true),
            _ => unreachable!(),
        };
        let auth_attempt = prev_auth.saturating_add(1);
        let delay_ms = auth_retry_delay_ms(auth_attempt);
        *state = StreamState::AuthWaiting { auth_attempt, last_error: error.clone() };
        Effects::two(StreamEffect::ReportDown { error, wake }, StreamEffect::Wait { delay_ms })
    } else {
        let (base, wake) = match prev {
            // Reset attempt counter only when the stream stayed connected >= reconnectDelay
            // (`packages/client/src/solid/connection.ts:158-159`).
            StreamState::Open { connected_at, attempt } => {
                (if now.duration_since(connected_at) >= Duration::from_millis(RECONNECT_DELAY_MS) { 0 } else { attempt }, true)
            }
            StreamState::Initial => (0, true),
            StreamState::Reconnecting { attempt, last_error } => (attempt, last_error.as_ref() != Some(&error)),
            StreamState::AuthReconnecting { last_error, .. } => (0, last_error != error),
            _ => unreachable!(),
        };
        let next_attempt = base.saturating_add(1);
        let delay_ms = reconnect_delay_ms(loopback, next_attempt, &error, retry_after);
        *state = StreamState::Waiting { attempt: next_attempt, last_error: error.clone() };
        Effects::two(StreamEffect::ReportDown { error, wake }, StreamEffect::Wait { delay_ms })
    }
}

/// Maximum exponential backoff ceiling for remote SSE `429`/`502`/`503`/`504` retries (`30 s`).
const REMOTE_BACKOFF_MAX_MS: u64 = 30_000;

fn jitter_ms(max_jitter: u64) -> u64 {
    if max_jitter == 0 {
        return 0;
    }
    let mut buf = [0u8; 4];
    if getrandom::fill(&mut buf).is_err() {
        return 0;
    }
    (u32::from_ne_bytes(buf) as u64) % (max_jitter.saturating_add(1))
}

/// Loopback reconnects pick up a restarted local server within 150 ms once the socket starts
/// listening, while backing off cleanly (250 -> 500 -> 1,000 ms) during a 503 shutdown drain.
/// Remote servers back off exponentially with jitter (capped at 30 s, honouring `Retry-After`)
/// on `429`/`502`/`503`/`504` instead of hammering at 1 req/s, and keep official flat
/// `RECONNECT_DELAY_MS` (`connection.ts:33`) for ordinary stream drops.
fn reconnect_delay_ms(loopback: bool, attempt: u32, error: &WireError, retry_after: Option<Duration>) -> u64 {
    if !loopback {
        let max_retry_after_ms = crate::wire_error::MAX_RETRY_AFTER_SECS.saturating_mul(1_000);
        let retry_floor = retry_after.map_or(0, |d| {
            (d.as_millis().min(u64::MAX as u128) as u64).min(max_retry_after_ms)
        });
        let rate_or_gateway = matches!(error.status(), Some(429 | 502..=504)) && !error.is_skill_load_error();
        if rate_or_gateway || retry_floor > 0 {
            let exp = if rate_or_gateway {
                (RECONNECT_DELAY_MS << attempt.saturating_sub(1).min(5)).min(REMOTE_BACKOFF_MAX_MS)
            } else {
                RECONNECT_DELAY_MS
            };
            let base = exp.max(retry_floor);
            let ceiling = if retry_floor > REMOTE_BACKOFF_MAX_MS {
                max_retry_after_ms
            } else {
                REMOTE_BACKOFF_MAX_MS
            };
            return base.saturating_add(jitter_ms(base / 4)).min(ceiling);
        }
        return RECONNECT_DELAY_MS;
    }
    if error.status() == Some(503) {
        return (250u64 << attempt.saturating_sub(1).min(2)).min(RECONNECT_DELAY_MS);
    }
    if matches!(error.kind, WireKind::Unreachable(_)) {
        return 150;
    }
    match attempt {
        0 | 1 => 150,
        2 => 300,
        _ => RECONNECT_DELAY_MS,
    }
}

fn handshake_error() -> WireError {
    WireError::new("GET", "/api/event", WireKind::NotOpenCode {
        status: 200,
        what: "an event stream that didn't start with server.connected".into(),
    })
}

pub(super) enum FrameDelivery {
    Delivered(bool),
    InboxClosed,
}

pub(super) fn deliver_frame_effects(
    state: &mut StreamState,
    frame: Incoming,
    inbox: &Sender<Incoming>,
    mut on_handshake: impl FnMut(),
) -> Result<FrameDelivery, WireError> {
    let connected = matches!(&frame, Incoming::Event { ty, .. } if ty == "server.connected");
    let mut pending = Some(frame);
    let mut sent = false;
    for effect in stream_step(state, StreamEvent::Frame { connected, now: rune_core::time::Instant::now() }) {
        match effect {
            StreamEffect::DeliverHandshake(h) => {
                on_handshake();
                let msg = match h { Handshake::Opened => Incoming::Opened, Handshake::Reconnected => Incoming::Reconnected };
                if inbox.send(msg).is_err() {
                    stream_step(state, StreamEvent::Closed);
                    return Ok(FrameDelivery::InboxClosed);
                }
                sent = true;
            }
            StreamEffect::DeliverFrame => if let Some(msg) = pending.take() {
                if inbox.send(msg).is_err() {
                    stream_step(state, StreamEvent::Closed);
                    return Ok(FrameDelivery::InboxClosed);
                }
                sent = true;
            },
            StreamEffect::RejectHandshake(err) => return Err(err),
            StreamEffect::ReportDown { .. } | StreamEffect::Wait { .. } => {}
        }
    }
    Ok(FrameDelivery::Delivered(sent))
}

/// How long the event stream may stay silent before it's dropped and reopened, as Desktop's
/// `defaultIdleTimeout`. The server writes a heartbeat every 15 s. A connection that died while
/// the Mac slept just goes quiet, and without a limit its read blocks forever: no reconnect, so
/// no resync, and sessions that finished meanwhile stay running.
const EVENTS_IDLE: Duration = Duration::from_secs(45);

#[cfg(target_arch = "wasm32")]
pub(super) use super::web::{read_events, wake_reconnects};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use super::sse_reactor::{start_events, wake_reconnects};

/// Starts the event stream and serial fetch/write queues (the first loads already happened).
/// Returns the request and write queues and the inbox.
pub fn connect(server: Server, wake: Waker) -> (AsyncQueue<Request>, AsyncQueue<Write>, Receiver<Incoming>) {
    connect_with_idle(server, wake, EVENTS_IDLE)
}

/// [`connect`], dropping and reopening the event stream once it has been silent for `idle`
/// (heartbeats included) instead of [`EVENTS_IDLE`]: a slow or dead link (a tunnel that still
/// accepts but never answers) is noticed sooner.
pub fn connect_with_idle(server: Server, wake: Waker, idle: Duration) -> (AsyncQueue<Request>, AsyncQueue<Write>, Receiver<Incoming>) {
    let (inbox_tx, inbox) = channel();
    let (req_tx, write_tx) = spawn_workers(&server, &inbox_tx, &wake);
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(e) = start_events(&server, idle, &inbox_tx, &wake) {
        use std::io::Write as _;
        writeln!(std::io::stderr(), "opencode-kit: couldn't start opencode-events task: {e}").ok();
    }
    #[cfg(target_arch = "wasm32")]
    read_events(&server, idle, &inbox_tx, &wake);
    (req_tx, write_tx, inbox)
}

async fn handle_request(r: Request, server: Server, inbox_tx: Sender<Incoming>, wake: Waker) -> ControlFlow<()> {
    let send = |m: Incoming| { let ok = inbox_tx.send(m).is_ok(); wake(); ok };
    let send_res = |res: Result<Incoming, WireError>| send(res.unwrap_or_else(Incoming::Failed));
    let ok = match r {
        Request::Session(id) => send_res(server.read_message_page(&format!("/api/session/{id}/message?limit=80&order=desc"), true, false).await.map(|(page, _)| Incoming::Messages { session: id, messages: page.messages })),
        Request::Sessions { epoch } => send(match server.fetch_sessions(SESSION_INDEX_PATH).await {
            Ok(sessions) => Incoming::Sessions { sessions, epoch },
            Err(error) => Incoming::SessionsFailed { error, epoch },
        }),
        Request::Projects { epoch } => send(match server.projects().await {
            Ok(projects) => Incoming::Projects { projects, epoch },
            Err(error) => Incoming::ProjectsFailed { error, epoch },
        }),
        Request::DefaultDirectory(seq) => send(Incoming::DefaultDirectory(seq, server.get_json_with("/api/location", crate::project::parse_location_bytes).await.ok().flatten().map_or_else(String::new, |loc| loc.directory))),
        Request::Flags { directory, req } => { let outcome = server.flags(directory.as_deref()).await; send(Incoming::Flags { directory, req, outcome }) }
        Request::Info(id) => match server.listed_session(&id).await {
            Ok(Some(info)) => send(Incoming::Info(info)),
            Ok(None) => true,
            Err(e) => send(Incoming::Failed(e)),
        },
        Request::Lookup(id) => match server.listed_session(&id).await {
            Ok(None) => send(Incoming::LookupMissing(id)),
            Ok(Some(info)) => send(Incoming::Info(info)),
            Err(e) if e.is_session_not_found() => send(Incoming::LookupMissing(id)),
            Err(_) => true,
        },
        Request::Active { epoch } => send(match server.active_sessions().await {
            Ok(ids) => Incoming::Active { ids, epoch },
            Err(error) => Incoming::ActiveFailed { error, epoch },
        }),
        Request::Pending { session, directory, epoch } => {
            let (permissions, forms) = if session == "global" {
                (Ok(Vec::new()), server.pending_global_forms(directory.as_deref()).await)
            } else {
                (server.pending_permissions(&session).await, server.pending_forms(&session).await)
            };
            send(Incoming::Pending { session, directory, epoch, permissions, forms })
        }
        Request::Worktrees { project, root } => send(match server.worktrees(&project, &root).await {
            Ok((directories, managed)) => Incoming::Worktrees { project, directories, managed },
            Err(error) => Incoming::WorktreesFailed { project, error },
        }),
        Request::Branches { directory, search, generation } => { let result = server.branches(&directory, &search).await; send(Incoming::Branches { directory, search, generation, result }) }
        Request::Inbox { session: id, since } => { let result = server.read_media_refs(&format!("/api/session/{id}/inbox")).await.map(|v| list(&v)); send(Incoming::Inbox { session: id, since, result }) }
        Request::Children(id) => server.fetch_children(&id).await.map_or(true, |sessions| send(Incoming::Children { parent: id, sessions })),
    };
    if ok { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
}

/// The serial fetch and write queues, answering into `inbox_tx` while borrowing shared task-pool
/// workers only when active (zero dedicated idle OS threads per server).
pub(super) fn spawn_workers(server: &Server, inbox_tx: &Sender<Incoming>, wake: &Waker) -> (AsyncQueue<Request>, AsyncQueue<Write>) {
    let write_tx = {
        let (server, inbox_tx, wake) = (server.clone(), inbox_tx.clone(), wake.clone());
        struct WriteLaneEntry {
            queue: AsyncQueue<(Write, std::sync::Arc<()>)>,
            active: std::sync::Arc<()>,
        }
        let mut lanes: std::collections::HashMap<_, WriteLaneEntry> = std::collections::HashMap::new();
        async_queue("opencode-write", move |w: Write| {
            let key = w.lane();
            if lanes.len() > 1 || (lanes.len() == 1 && !lanes.contains_key(&key)) {
                lanes.retain(|k, entry| *k == key || std::sync::Arc::get_mut(&mut entry.active).is_none());
                if lanes.capacity() > 32 && lanes.len() <= 8 {
                    lanes.shrink_to(16);
                }
            }
            let sent = {
                let lane = lanes.entry(key.clone()).or_insert_with(|| {
                    let (s, i, wk) = (server.clone(), inbox_tx.clone(), wake.clone());
                    WriteLaneEntry {
                        queue: async_queue("opencode-write-session", move |(item, active)| {
                            let (s, i, wk) = (s.clone(), i.clone(), wk.clone());
                            async move {
                                let flow = handle_write_boxed(item, s, i, wk).await;
                                drop(active);
                                flow
                            }
                        }),
                        active: std::sync::Arc::new(()),
                    }
                });
                lane.queue.send((w, std::sync::Arc::clone(&lane.active)))
            };
            let fallback = match sent {
                Ok(()) => None,
                Err(error) => {
                    let (item, active) = error.0;
                    drop(active);
                    lanes.remove(&key);
                    Some(item)
                }
            };
            let (s, i, wk) = (server.clone(), inbox_tx.clone(), wake.clone());
            async move {
                match fallback {
                    Some(item) => handle_write_boxed(item, s, i, wk).await,
                    None => ControlFlow::Continue(()),
                }
            }
        })
    };
    let req_tx = {
        let (server, inbox_tx, wake) = (server.clone(), inbox_tx.clone(), wake.clone());
        async_queue("opencode-fetch", move |r: Request| handle_request(r, server.clone(), inbox_tx.clone(), wake.clone()))
    };
    (req_tx, write_tx)
}
