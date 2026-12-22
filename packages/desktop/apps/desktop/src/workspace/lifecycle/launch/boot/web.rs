//! Concurrent `wasm32` Tier-0 boot reads for [`super::First::fetch`].
//!
//! Polls `/api/project`, `/api/session` (root index), and `/api/session/active` concurrently inside
//! one `std::future::poll_fn` so each response decodes as soon as it arrives instead of blocking
//! behind earlier reads. Because all three futures are polled on poll #1, `ureq-web` adopts any
//! existing entry in its `STARTED` queue (or `window.opencodeStarted`) and directly launches any
//! missing `fetch` (for example on retry or server switch) without a duplicate
//! [`Server::start_gets`] call.

use std::collections::HashSet;
use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::task::{Context, Poll};

use opencode_kit::client::Server;
use opencode_kit::model::SessionInfo;
use opencode_kit::project::WireProject;
use opencode_kit::wire_error::WireError;

use super::optional_index;

pub(super) type Tier0Output = (Vec<WireProject>, Option<Vec<SessionInfo>>, Option<HashSet<String>>);

/// Whether a slot has been polled at least once.
///
/// Once a slot transitions past [`Self::Unpolled`], `ureq-web`'s `fetch_async` has already run
/// `take_started` on poll #1, so any still-in-flight request is owned by its future's
/// `InFlightAbortGuard` rather than `STARTED`.
#[derive(Clone, Copy)]
enum PollPhase {
    Unpolled,
    Pending,
}

/// Explicit lifecycle of one stack-pinned Tier-0 read slot.
///
/// Illegal states (polling a settled future again, or holding both an active future and a decoded
/// payload) cannot be represented.
enum SlotState<'a, F, T> {
    /// Still running (zero heap allocation; backed by `std::pin::pin!` in [`fetch_tier0`]).
    Active { fut: Pin<&'a mut F>, phase: PollPhase },
    /// Completed and decoded; its future is released and never polled again.
    Done(T),
    /// Terminated with a fatal error; records whether the failure happened before a prior `Pending`
    /// poll so first-poll errors (before `take_started`) still drop any `STARTED` entry.
    Failed(PollPhase),
}

/// Completion event produced by polling an active slot once.
enum SlotEvent<T> {
    Pending,
    Ready(Result<T, String>),
}

/// Action returned by [`SlotState::step`] for [`fetch_tier0`] to execute.
enum SlotEffect {
    Continue,
    Abort(String),
}

impl<F, T> SlotState<'_, F, T> {
    fn is_done(&self) -> bool {
        matches!(self, Self::Done(_))
    }

    fn may_hold_started(&self) -> bool {
        matches!(self, Self::Active { phase: PollPhase::Unpolled, .. } | Self::Failed(PollPhase::Unpolled))
    }

    fn step(&mut self, event: SlotEvent<T>) -> SlotEffect {
        match std::mem::replace(self, Self::Failed(PollPhase::Pending)) {
            Self::Active { fut, phase } => match event {
                SlotEvent::Pending => {
                    *self = Self::Active { fut, phase: PollPhase::Pending };
                    SlotEffect::Continue
                }
                SlotEvent::Ready(Ok(value)) => {
                    *self = Self::Done(value);
                    SlotEffect::Continue
                }
                SlotEvent::Ready(Err(err)) => {
                    *self = Self::Failed(phase);
                    SlotEffect::Abort(err)
                }
            },
            other @ (Self::Done(_) | Self::Failed(_)) => {
                *self = other;
                SlotEffect::Continue
            }
        }
    }
}

fn poll_slot<F, R, T>(slot: &mut SlotState<'_, F, T>, cx: &mut Context<'_>, map: fn(R) -> Result<T, String>) -> SlotEffect
where
    F: Future<Output = R>,
{
    let event = match slot {
        SlotState::Active { fut, .. } => match fut.as_mut().poll(cx) {
            Poll::Pending => SlotEvent::Pending,
            Poll::Ready(raw) => SlotEvent::Ready(map(raw)),
        },
        SlotState::Done(_) | SlotState::Failed(_) => return SlotEffect::Continue,
    };
    slot.step(event)
}

fn map_projects(result: Result<Vec<WireProject>, WireError>) -> Result<Vec<WireProject>, String> {
    result.map_err(|e| e.to_string())
}

/// Polls the three Tier-0 boot reads concurrently until all settle or any fatal error arrives.
///
/// Any `projects` error is fatal, while `sessions` and `active` errors are fatal only when
/// [`WireError::transient`] is true (non-transient errors yield `Ok(None)` via [`optional_index`]).
/// On a fatal error, only unconsumed Tier-0 paths (never `?session=` `/message` prefetches) are
/// dropped from `ureq-web`'s `STARTED` queue via [`Server::drop_started_gets`]; already-polled
/// in-flight futures abort their `AbortController` when dropped.
pub(super) async fn fetch_tier0<Fp, Fs, Fa>(
    server: &Server,
    paths: [&'static str; 3],
    projects: Fp,
    sessions: Fs,
    active: Fa,
) -> Result<Tier0Output, String>
where
    Fp: Future<Output = Result<Vec<WireProject>, WireError>>,
    Fs: Future<Output = Result<Vec<SessionInfo>, WireError>>,
    Fa: Future<Output = Result<HashSet<String>, WireError>>,
{
    let projects_fut = pin!(projects);
    let sessions_fut = pin!(sessions);
    let active_fut = pin!(active);
    let mut projects = SlotState::Active { fut: projects_fut, phase: PollPhase::Unpolled };
    let mut sessions = SlotState::Active { fut: sessions_fut, phase: PollPhase::Unpolled };
    let mut active = SlotState::Active { fut: active_fut, phase: PollPhase::Unpolled };

    let outcome = poll_fn(|cx| {
        if let SlotEffect::Abort(err) = poll_slot(&mut projects, cx, map_projects) {
            return Poll::Ready(Err(err));
        }
        if let SlotEffect::Abort(err) = poll_slot(&mut sessions, cx, optional_index) {
            return Poll::Ready(Err(err));
        }
        if let SlotEffect::Abort(err) = poll_slot(&mut active, cx, optional_index) {
            return Poll::Ready(Err(err));
        }
        if projects.is_done() && sessions.is_done() && active.is_done() {
            return Poll::Ready(Ok(()));
        }
        Poll::Pending
    })
    .await;

    match outcome {
        Ok(()) => match (projects, sessions, active) {
            (SlotState::Done(p), SlotState::Done(s), SlotState::Done(a)) => Ok((p, s, a)),
            _ => Err("Tier-0 boot read completed without all results".to_owned()),
        },
        Err(err) => {
            let mut to_drop = [""; 3];
            let mut count = 0usize;
            for (path, unconsumed) in [
                (paths[0], projects.may_hold_started()),
                (paths[1], sessions.may_hold_started()),
                (paths[2], active.may_hold_started()),
            ] {
                if unconsumed {
                    to_drop[count] = path;
                    count += 1;
                }
            }
            if count > 0 {
                server.drop_started_gets(&to_drop[..count]);
            }
            Err(err)
        }
    }
}
