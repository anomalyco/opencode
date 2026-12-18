//! The connection's workers: the serial fetch queue answering `Request`s, the serial write queue
//! running `Write`s, and the shared event stream reactor, each waking the window when data lands.

use std::ops::ControlFlow;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rune_core::Waker;
use rune_core::machine::Effects;
use crate::async_task::{AsyncQueue, async_queue, spawn_async};

use super::{Incoming, Request, Server, Write, list};
use crate::wire_error::{WireError, WireKind};

/// Official `connectTimeout = 2_000` (`packages/client/src/solid/connection.ts:32`): how long
/// TCP connect + HTTP headers may take before aborting and retrying.
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Official `reconnectDelay = 1_000` (`packages/client/src/solid/connection.ts:33`): flat 1 s
/// delay between failed or dropped stream attempts, and the minimum uptime that resets `attempt`.
pub(super) const RECONNECT_DELAY_MS: u64 = 1_000;
/// Official `SEQUENCE_HANDOFF_MS = 250` (`packages/client/src/solid/data.ts:329-348`): how long a
/// session's serial write lane waits for a blocking `/shell` or `/command` execution POST before
/// releasing the lane so subsequent writes are not starved while the command runs.
#[cfg(not(target_arch = "wasm32"))]
const SEQUENCE_HANDOFF_MS: u64 = 250;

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
/// Fail-open new-session prompt gate on the owning `Server`'s write thread (`<= 1 s` hard ceiling).
///
/// Invariant: no prompt is ever held longer than `PROMPT_GATE_TIMEOUT_MS` (1 s), dropped,
/// duplicated, reordered, or sent to another server regardless of window close, tab switch,
/// server switch, app quit, or panic. Dropping or sending on `release` wakes `recv_timeout`
/// immediately and posts the prompt straight onto this worker's own `Server`.
#[cfg(not(target_arch = "wasm32"))]
fn wait_after_create(inbox_tx: &Sender<Incoming>, wake: &Waker, info: &crate::model::SessionInfo) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    if inbox_tx
        .send(Incoming::PromptGate {
            session: info.id.to_string(),
            directory: info.directory.clone(),
            release: tx,
        })
        .is_ok()
    {
        wake();
        rx.recv_timeout(Duration::from_millis(crate::browser_rpc::PROMPT_GATE_TIMEOUT_MS)).ok();
    }
}

#[cfg(target_arch = "wasm32")]
fn wait_after_create(_inbox_tx: &Sender<Incoming>, _wake: &Waker, _info: &crate::model::SessionInfo) {}

/// Whether a held write may go: its gate's answer (`false` when the gate is gone), or at once.
fn released(gate: &mut Option<std::sync::mpsc::Receiver<bool>>) -> bool {
    gate.take().is_none_or(|g| g.recv().unwrap_or(false))
}

fn fail_msg(prompt_id: Option<(String, String)>, error: WireError) -> Incoming {
    match prompt_id {
        Some((session, id)) => Incoming::SendFailed { session, id, error },
        None => Incoming::Failed(error),
    }
}

/// Delivers the settlement of a handed-off `/shell` or `/command` execution POST to the inbox.
fn deliver_exec_result(result: Result<(), WireError>, prompt_id: Option<(String, String)>, inbox_tx: &Sender<Incoming>, wake: &Waker) {
    match result {
        Ok(()) => if let Some((session, id)) = prompt_id { inbox_tx.send(Incoming::PromptAccepted { session, id }).ok(); },
        Err(e) => { inbox_tx.send(fail_msg(prompt_id, e)).ok(); }
    }
    wake();
}

/// Runs a long-running execution POST (`POST /shell` or `POST /command`) on its own task and
/// releases the session write lane after `SEQUENCE_HANDOFF_MS` (250 ms) on native targets (or after
/// the spawned task's first poll on `wasm32`), matching `packages/client/src/solid/data.ts:329-348`.
///
/// Returns `None` once handed off (the spawned task delivers `PromptAccepted` / `SendFailed` /
/// `Failed` + `wake()` when it settles), or `Some(result)` if spawning failed and the work ran
/// inline on the lane instead.
#[cfg(not(target_arch = "wasm32"))]
async fn handoff_exec<F, Fut>(work: F, prompt_id: Option<(String, String)>, inbox_tx: &Sender<Incoming>, wake: &Waker) -> Option<Result<(), WireError>>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), WireError>> + Send + 'static,
{
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(work)));
    let (task_slot, task_inbox, task_wake) = (slot.clone(), inbox_tx.clone(), wake.clone());
    let (done_tx, done_rx) = channel::<()>();
    let spawned = spawn_async("opencode-write-exec", async move {
        let run = task_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(run) = run else { return };
        deliver_exec_result(run().await, prompt_id, &task_inbox, &task_wake);
        done_tx.send(()).ok();
    });
    if spawned.is_err() {
        let run = slot.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        return Some(run().await);
    }
    done_rx.recv_timeout(Duration::from_millis(SEQUENCE_HANDOFF_MS)).ok();
    None
}

#[cfg(target_arch = "wasm32")]
async fn handoff_exec<F, Fut>(work: F, prompt_id: Option<(String, String)>, inbox_tx: &Sender<Incoming>, wake: &Waker) -> Option<Result<(), WireError>>
where
    F: FnOnce() -> Fut + 'static,
    Fut: std::future::Future<Output = Result<(), WireError>> + 'static,
{
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::task::Poll;

    type Started = Rc<RefCell<(bool, Option<std::task::Waker>)>>;
    struct StartedGuard(Started);
    impl StartedGuard {
        fn signal(&self) {
            let waiter = {
                let mut st = self.0.borrow_mut();
                if st.0 { return; }
                st.0 = true;
                st.1.take()
            };
            if let Some(w) = waiter { w.wake(); }
        }
    }
    impl Drop for StartedGuard {
        fn drop(&mut self) { self.signal(); }
    }

    let started: Started = Rc::new(RefCell::new((false, None)));
    let (task_inbox, task_wake, task_started) = (inbox_tx.clone(), wake.clone(), Rc::clone(&started));
    let spawned = spawn_async("opencode-write-exec", async move {
        let guard = StartedGuard(task_started);
        let mut fut = std::pin::pin!(work());
        let res = std::future::poll_fn(|cx| {
            let poll = fut.as_mut().poll(cx);
            guard.signal();
            poll
        })
        .await;
        deliver_exec_result(res, prompt_id, &task_inbox, &task_wake);
    });
    if spawned.is_err() { return None; }
    std::future::poll_fn(|cx| {
        let mut st = started.borrow_mut();
        if st.0 { return Poll::Ready(()); }
        st.1 = Some(cx.waker().clone());
        Poll::Pending
    })
    .await;
    None
}

async fn handle_write(w: Write, server: Server, inbox_tx: Sender<Incoming>, wake: Waker) -> ControlFlow<()> {
    #[cfg(not(target_arch = "wasm32"))]
    let (mut gate, w) = match w {
        Write::Gated { gate, write } => (Some(gate), *write),
        w => (None, w),
    };
    #[cfg(target_arch = "wasm32")]
    let mut gate: Option<std::sync::mpsc::Receiver<bool>> = None;
    // Every gated write but a plain send waits for its row first: they change the server
    // before they post the prompt (a session made, a revert committed).
    if !matches!(w, Write::Send { .. }) && !released(&mut gate) {
        return ControlFlow::Continue(());
    }
    let (ticket, w) = match w {
        Write::Tracked { ticket, write } => (Some(ticket), *write),
        w => (None, w),
    };
    let mut forked = None;
    let mut prompt_id = match &w {
        Write::Send { session, prompt }
        | Write::SendFromRevert { session, prompt }
        | Write::StartAs { session, prompt, .. }
        | Write::StartInNewWorktree { session, prompt, .. } => prompt.id.clone().map(|id| (session.clone(), id)),
        Write::Start { prompt, .. } => prompt.id.clone().map(|id| (String::new(), id)),
        Write::Shell { session, id, .. } => id.clone().map(|id| (session.clone(), id)),
        _ => None,
    };
    let request_id = match &w {
        Write::Permission { request, .. } => Some(request.clone()),
        Write::Form { form, .. } | Write::CancelForm { form, .. } => Some(form.clone()),
        _ => None,
    };
    let secret_form = match &w {
        Write::SaveSecretForm { form, name, .. } => Some((form.clone(), name.clone())),
        _ => None,
    };
    let session_write = match &w {
        Write::Rename { session, title } => Some(serde_json::json!({ "kind": "rename", "sessionID": session, "title": title })),
        Write::Delete(session) => Some(serde_json::json!({ "kind": "delete", "sessionID": session })),
        Write::Archive(session) => Some(serde_json::json!({ "kind": "archive", "sessionID": session })),
        Write::Unarchive(session) => Some(serde_json::json!({ "kind": "unarchive", "sessionID": session })),
        _ => None,
    };
    let result = match w {
        Write::Prompt { session, text } => server.send_prompt(&session, &text).await,
        Write::Permission { session, request, decision } => server.reply_permission(&session, &request, &decision).await,
        Write::Form { session, form, answer, directory } => server.reply_form_in(&session, &form, answer, directory.as_deref()).await,
        Write::CancelForm { session, form, directory } => server.cancel_form_in(&session, &form, directory.as_deref()).await,
        Write::SaveSecretForm { name, value, scope, project_id, session, form, directory } => match server.set_secret(&name, &value, scope, project_id.as_deref()).await {
            Ok(_) => server.reply_form_in(&session, &form, serde_json::json!({ "status": "saved", "scope": scope.as_str() }), directory.as_deref()).await,
            Err(e) => Err(e),
        },
        Write::Interrupt(session) => server.stop(&session).await.map(|interrupted| {
            if let (Some(interrupted), Some(ticket)) = (interrupted, &ticket) {
                inbox_tx.send(Incoming::InterruptAcknowledged { session, attempt: ticket.attempt, interrupted }).ok();
            }
        }),
        Write::Create { directory, text } => match server.create_session(&directory).await {
            Ok(info) => {
                wait_after_create(&inbox_tx, &wake, &info);
                server.send_prompt(&info.id, &text).await.map(|()| { inbox_tx.send(Incoming::Created(info)).ok(); })
            }
            Err(e) => Err(e),
        },
        Write::Send { session, prompt } => {
            // A send makes its request while its row commits, and posts it once it has.
            let request = server.prepare(&session, &prompt).await;
            if !released(&mut gate) {
                return ControlFlow::Continue(());
            }
            if prompt.command.is_some() && ticket.is_none() {
                match server.apply_choice(&session, &prompt).await {
                    Err(e) => Err(e),
                    Ok(()) => {
                        let srv = server.clone();
                        match handoff_exec(move || async move { srv.post_prepared(&session, &prompt, request).await.map(|_| ()) }, prompt_id.clone(), &inbox_tx, &wake).await {
                            Some(res) => res,
                            None => return ControlFlow::Continue(()),
                        }
                    }
                }
            } else {
                server.send_prepared(&session, &prompt, request).await.map(|_| ())
            }
        }
        Write::Start { directory, prompt } => match server.create_session(&directory).await {
            Err(e) => Err(e),
            Ok(mut info) => {
                wait_after_create(&inbox_tx, &wake, &info);
                if let Some(agent) = &prompt.agent { info.agent = crate::model::intern_agent_opt(agent); }
                if let Some(m) = &prompt.model { info.model = crate::model::intern_model_opt(m.clone()); }
                prompt_id = prompt.id.clone().map(|id| (info.id.to_string(), id));
                inbox_tx.send(Incoming::Created(info.clone())).ok();
                wake();
                if prompt.command.is_some() && ticket.is_none() {
                    let request = server.prepare(&info.id, &prompt).await;
                    match server.apply_choice(&info.id, &prompt).await {
                        Err(e) => Err(e),
                        Ok(()) => {
                            let (srv, sid) = (server.clone(), info.id);
                            match handoff_exec(move || async move { srv.post_prepared(&sid, &prompt, request).await.map(|_| ()) }, prompt_id.clone(), &inbox_tx, &wake).await {
                                Some(res) => res,
                                None => return ControlFlow::Continue(()),
                            }
                        }
                    }
                } else {
                    server.send(&info.id, &prompt).await.map(|_| ())
                }
            }
        },
        Write::StartAs { session, directory, prompt } => server
            .start_as(&session, &directory, &prompt, |info| wait_after_create(&inbox_tx, &wake, info))
            .await
            .map(|info| { inbox_tx.send(Incoming::Created(info)).ok(); }),
        Write::StartInNewWorktree { session, project, from, branch, prompt } => {
            let made = || { inbox_tx.send(Incoming::WorktreeCreated { project: project.clone() }).ok(); };
            server.start_in_new_worktree(&session, &project, &from, branch.as_deref(), &prompt, made, |info| wait_after_create(&inbox_tx, &wake, info))
                .await
                .map(|info| { inbox_tx.send(Incoming::Created(info)).ok(); })
        }
        Write::Cancel { session, item } => server.cancel_inbox(&session, &item).await,
        Write::Deliver { session, item, delivery } => server.set_delivery(&session, &item, delivery).await,
        Write::Shell { session, id, command } if ticket.is_none() => {
            let srv = server.clone();
            match handoff_exec(move || async move { srv.shell(&session, id.as_deref(), &command).await }, prompt_id.clone(), &inbox_tx, &wake).await {
                Some(res) => res,
                None => return ControlFlow::Continue(()),
            }
        }
        Write::Shell { session, id, command } => server.shell(&session, id.as_deref(), &command).await,
        Write::Rename { session, title } => server.rename_session(&session, &title).await,
        Write::Delete(session) => server.delete_session(&session).await,
        Write::Archive(session) => server.archive(&session).await,
        Write::Unarchive(session) => server.unarchive(&session).await,
        Write::View { session, idle } => server.view(&session, idle).await,
        Write::Metadata { session, metadata } => server.set_metadata(&session, metadata).await,
        Write::Background { session, quiet } => server.background(&session).await.or_else(|e| if quiet { Ok(()) } else { Err(e) }),
        Write::Compact { session, id, model } => server.compact(&session, &id, model.as_ref()).await,
        Write::Reload => server.write("POST", "/api/location/reload", None).await
            .map(|_| { inbox_tx.send(Incoming::Status("Configuration reloaded".into())).ok(); }),
        Write::OpenProject { directory, start_session } => {
            let requested = directory.clone();
            let opened = match server.open_project(&directory).await {
                Ok((location, projects)) if start_session => server.create_session(&location.directory).await.map(|s| (location, projects, Some(s))),
                Ok((location, projects)) => Ok((location, projects, None)),
                Err(e) => Err(e),
            };
            match opened {
                Ok((location, projects, session)) => { inbox_tx.send(Incoming::ProjectOpened { requested, location, projects, session }).ok(); }
                Err(error) => { inbox_tx.send(Incoming::ProjectOpenFailed { directory: requested, error }).ok(); }
            }
            Ok(())
        }
        Write::RevertStage { session, message, settle } => {
            if settle { server.revert_to(&session, &message).await } else { server.revert_stage(&session, &message).await }.map(|_| ())
        }
        Write::RevertClear(session) => server.revert_clear(&session).await,
        Write::RevertCommit(session) => server.revert_commit(&session).await,
        Write::TakeBack { session, message } => server.take_back(&session, &message).await,
        Write::SendFromRevert { session, prompt } if prompt.command.is_some() && ticket.is_none() => match server.prepare_from_revert(&session, &prompt).await {
            Err(e) => Err(e),
            Ok(request) => {
                let srv = server.clone();
                match handoff_exec(move || async move { srv.post_prepared(&session, &prompt, request).await.map(|_| ()) }, prompt_id.clone(), &inbox_tx, &wake).await {
                    Some(res) => res,
                    None => return ControlFlow::Continue(()),
                }
            }
        },
        Write::SendFromRevert { session, prompt } => server.send_from_revert(&session, &prompt).await.map(|_| ()),
        Write::Fork { session, before } => server.fork_session(&session, before.as_deref()).await.map(|session| forked = Some(session)),
        Write::Tracked { .. } => Err("a tracked write can't track another".into()),
        #[cfg(not(target_arch = "wasm32"))]
        Write::Gated { .. } => Err("a gated write can't hold another".into()),
    };
    let finish = |msg: Incoming| if inbox_tx.send(msg).is_err() { ControlFlow::Break(()) } else { wake(); ControlFlow::Continue(()) };
    if let Some(ticket) = ticket {
        return finish(Incoming::Settled { ticket, result: result.map(|()| forked) });
    }
    if let Some((form, name)) = secret_form {
        return finish(Incoming::SecretFormSettled { form, name, error: result.err() });
    }
    if result.is_ok() {
        if let Some(id) = &request_id { inbox_tx.send(Incoming::RequestReplied(id.clone())).ok(); }
        if let Some((session, id)) = &prompt_id { inbox_tx.send(Incoming::PromptAccepted { session: session.clone(), id: id.clone() }).ok(); }
    }
    if let Some(mut data) = session_write {
        data["ok"] = serde_json::json!(result.is_ok());
        return finish(Incoming::SessionWrite { data, error: result.err() });
    }
    if let Err(e) = result {
        return finish(fail_msg(prompt_id, e));
    }
    wake();
    ControlFlow::Continue(())
}

async fn handle_request(r: Request, server: Server, inbox_tx: Sender<Incoming>, wake: Waker) -> ControlFlow<()> {
    let send = |m: Incoming| { let ok = inbox_tx.send(m).is_ok(); wake(); ok };
    let send_res = |res: Result<Incoming, WireError>| send(res.unwrap_or_else(Incoming::Failed));
    let ok = match r {
        Request::Session(id) => send_res(server.read_message_page(&format!("/api/session/{id}/message?limit=80&order=desc"), true, false).await.map(|(page, _)| Incoming::Messages { session: id, messages: page.messages })),
        Request::Sessions { epoch } => send_res(server.fetch_sessions(SESSION_INDEX_PATH).await.map(|sessions| Incoming::Sessions { sessions, epoch })),
        Request::Projects => send_res(server.projects().await.map(Incoming::Projects)),
        Request::DefaultDirectory => server.get_json_with("/api/location", crate::project::parse_location_bytes).await.ok().flatten().is_none_or(|loc| send(Incoming::DefaultDirectory(loc.directory))),
        Request::Flags { directory, req } => { let outcome = server.flags(directory.as_deref()).await; send(Incoming::Flags { directory, req, outcome }) }
        Request::Info(id) => send_res(server.fetch_session(&id).await.map(Incoming::Info)),
        Request::Lookup(id) => match server.fetch_session(&id).await {
            Ok(info) => send(Incoming::Info(info)),
            Err(e) if e.is_session_not_found() => send(Incoming::LookupMissing(id)),
            Err(_) => true,
        },
        Request::Active { epoch } => send(match server.active_sessions().await {
            Ok(ids) => Incoming::Active { ids, epoch },
            Err(e) => Incoming::ActiveFailed(e),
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
                                let flow = handle_write(item, s, i, wk).await;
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
                    Some(item) => handle_write(item, s, i, wk).await,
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
