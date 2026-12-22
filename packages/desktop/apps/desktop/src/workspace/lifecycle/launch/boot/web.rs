//! Concurrent `wasm32` Tier-0 boot reads for [`super::First::fetch`].
//!
//! Polls `/api/project`, `/api/session` (root index), and `/api/session/active` concurrently inside
//! one `std::future::poll_fn` so each response decodes as soon as it arrives instead of blocking
//! behind earlier reads, while preserving strict `projects -> sessions -> active` fatal error
//! precedence. Because all three futures are polled on poll #1, `ureq-web` adopts any existing
//! entry in its `STARTED` queue (or `window.opencodeStarted`) and directly launches any missing
//! `fetch` (for example on retry or server switch) without a duplicate [`Server::start_gets`] call.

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
    /// Terminated with a fatal error; retains `err` until earlier slots settle so
    /// `projects -> sessions -> active` error precedence matches sequential reads, and records
    /// whether the failure occurred before a prior `Pending` poll so first-poll errors (before
    /// `take_started`) still drop any `STARTED` entry.
    Failed { err: String, phase: PollPhase },
}

/// Completion event produced by polling an active slot once.
enum SlotEvent<T> {
    Pending,
    Ready(Result<T, String>),
}

impl<F, T> SlotState<'_, F, T> {
    fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    fn is_done(&self) -> bool {
        matches!(self, Self::Done(_))
    }

    fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    fn may_hold_started(&self) -> bool {
        matches!(
            self,
            Self::Active { phase: PollPhase::Unpolled, .. } | Self::Failed { phase: PollPhase::Unpolled, .. }
        )
    }

    fn step(&mut self, event: SlotEvent<T>) {
        let placeholder = Self::Failed { err: String::new(), phase: PollPhase::Pending };
        match std::mem::replace(self, placeholder) {
            Self::Active { fut, phase } => match event {
                SlotEvent::Pending => *self = Self::Active { fut, phase: PollPhase::Pending },
                SlotEvent::Ready(Ok(value)) => *self = Self::Done(value),
                SlotEvent::Ready(Err(err)) => *self = Self::Failed { err, phase },
            },
            other @ (Self::Done(_) | Self::Failed { .. }) => *self = other,
        }
    }
}

fn poll_slot<F, R, T>(slot: &mut SlotState<'_, F, T>, cx: &mut Context<'_>, map: fn(R) -> Result<T, String>)
where
    F: Future<Output = R>,
{
    let event = match slot {
        SlotState::Active { fut, .. } => match fut.as_mut().poll(cx) {
            Poll::Pending => SlotEvent::Pending,
            Poll::Ready(raw) => SlotEvent::Ready(map(raw)),
        },
        SlotState::Done(_) | SlotState::Failed { .. } => return,
    };
    slot.step(event);
}

fn map_projects(result: Result<Vec<WireProject>, WireError>) -> Result<Vec<WireProject>, String> {
    result.map_err(|e| e.to_string())
}

/// Polls the three Tier-0 boot reads concurrently and resolves with strict
/// `projects -> sessions -> active` fatal error precedence.
///
/// Any `projects` error is fatal, while `sessions` and `active` errors are fatal only when
/// [`WireError::transient`] is true (non-transient errors yield `Ok(None)` via [`optional_index`]).
/// Short-circuits as soon as `projects` fails, or once `projects` succeeds and `sessions` fails
/// (and skips polling `active` once `sessions` has failed, since `active` cannot change the
/// outcome). On a fatal error, only unconsumed Tier-0 paths (never `?session=` `/message`
/// prefetches) are dropped from `ureq-web`'s `STARTED` queue via [`Server::drop_started_gets`];
/// already-polled in-flight futures abort their `AbortController` when dropped.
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

    poll_fn(|cx| {
        poll_slot(&mut projects, cx, map_projects);
        if projects.is_failed() {
            return Poll::Ready(());
        }
        poll_slot(&mut sessions, cx, optional_index);
        if sessions.is_failed() {
            return if projects.is_done() { Poll::Ready(()) } else { Poll::Pending };
        }
        poll_slot(&mut active, cx, optional_index);
        if projects.is_done() && sessions.is_done() && !active.is_active() {
            return Poll::Ready(());
        }
        Poll::Pending
    })
    .await;

    let unconsumed_paths = [
        (paths[0], projects.may_hold_started()),
        (paths[1], sessions.may_hold_started()),
        (paths[2], active.may_hold_started()),
    ];
    let result = match (projects, sessions, active) {
        (SlotState::Failed { err, .. }, _, _) => Err(err),
        (SlotState::Done(_), SlotState::Failed { err, .. }, _) => Err(err),
        (SlotState::Done(_), SlotState::Done(_), SlotState::Failed { err, .. }) => Err(err),
        (SlotState::Done(p), SlotState::Done(s), SlotState::Done(a)) => Ok((p, s, a)),
        _ => Err("Tier-0 boot read completed without a resolved outcome".to_owned()),
    };
    if result.is_err() {
        let mut to_drop = [""; 3];
        let mut count = 0usize;
        for (path, unconsumed) in unconsumed_paths {
            if unconsumed {
                to_drop[count] = path;
                count += 1;
            }
        }
        if count > 0 {
            server.drop_started_gets(&to_drop[..count]);
        }
    }
    result
}
