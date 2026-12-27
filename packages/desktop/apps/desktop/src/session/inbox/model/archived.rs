//! Each server's newest archived root sessions: the one-shot bounded-backoff fetch machine
//! (`ArchivedFetch`) and its poll, reset, retry and parked-server readiness hooks.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::super::branches::{BRANCH_RETRY_DELAY, BRANCH_RETRY_LIMIT, BRANCH_RETRY_MAX_DELAY};
use crate::{App, Source};

type ArchivedSlot = Arc<Mutex<Option<Result<Vec<SessionInfo>, ()>>>>;

/// How many archived root sessions one server page fetches.
pub(crate) const ARCHIVED_LIMIT: usize = 50;

/// A server's archived root sessions as last read, and the read.
#[derive(Default)]
pub(crate) struct Archive {
    pub(crate) list: Vec<SessionInfo>,
    /// Archives made here or reported by an archive event take precedence over stale checkouts.
    pub(crate) authoritative: std::collections::HashSet<String>,
    fetch: ArchivedFetch,
}

/// One-shot fetch of the newest archived root sessions (`ARCHIVED_LIMIT`): mirrors
/// [`Branches`](super::Branches)'s bounded backoff retries (`BRANCH_RETRY_LIMIT`) on failure before resting as `Failed`.
#[derive(Default)]
enum ArchivedFetch { #[default] Idle, Loading { failures: u32, started_ms: i64, landed: ArchivedSlot }, Retrying { failures: u32, due: f64 }, Loaded, Failed }
enum ArchivedEvent { Poll { now: f64, now_ms: i64 }, Landed { result: Result<Vec<SessionInfo>, ()>, now: f64 }, SpawnFailed, Reset }
enum ArchivedEffect { Spawn(ArchivedSlot), WakeAfter(Duration), Loaded { list: Vec<SessionInfo>, started_ms: i64 } }

impl ArchivedFetch {
    fn begin(&mut self, failures: u32, started_ms: i64) -> Option<ArchivedEffect> {
        let slot: ArchivedSlot = Arc::new(Mutex::new(None));
        *self = Self::Loading { failures, started_ms, landed: Arc::clone(&slot) };
        Some(ArchivedEffect::Spawn(slot))
    }

    fn step(&mut self, event: ArchivedEvent) -> Option<ArchivedEffect> {
        match (std::mem::take(self), event) {
            (Self::Idle, ArchivedEvent::Poll { now_ms, .. }) => self.begin(0, now_ms),
            (Self::Retrying { failures, due }, ArchivedEvent::Poll { now, now_ms }) if due <= now + 1e-9 => self.begin(failures, now_ms),
            (Self::Retrying { failures, due }, ArchivedEvent::Poll { now, .. }) => {
                *self = Self::Retrying { failures, due };
                Some(ArchivedEffect::WakeAfter(Duration::from_secs_f64((due - now).max(0.0))))
            }
            (Self::Loading { failures, started_ms, .. }, ArchivedEvent::Landed { result, now }) => match result {
                Ok(list) => { *self = Self::Loaded; Some(ArchivedEffect::Loaded { list, started_ms }) }
                Err(()) if failures >= BRANCH_RETRY_LIMIT => { *self = Self::Failed; None }
                Err(()) => {
                    let delay = (BRANCH_RETRY_DELAY * f64::from(1u32 << failures)).min(BRANCH_RETRY_MAX_DELAY);
                    *self = Self::Retrying { failures: failures + 1, due: now + delay };
                    Some(ArchivedEffect::WakeAfter(Duration::from_secs_f64(delay)))
                }
            },
            (Self::Loading { failures: 0, .. }, ArchivedEvent::SpawnFailed) | (_, ArchivedEvent::Reset) => { *self = Self::Idle; None }
            (Self::Loading { failures, .. }, ArchivedEvent::SpawnFailed) => { *self = Self::Retrying { failures, due: 0.0 }; None }
            (state, _) => { *self = state; None }
        }
    }
}

/// Reads the newest archived root sessions once (`ARCHIVED_LIMIT`), retrying on failure with
/// bounded backoff, and takes them in. True when they land.
pub(super) fn load_archived(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let here = crate::servers::runtime::active(s);
    // Read first: every poll comes here, and a write to the inbox draws the sidebar again.
    let (landed, resting) = match s.sidebar_inbox.archives.get(here).map(|a| &a.fetch) {
        Some(ArchivedFetch::Loading { landed, .. }) => (landed.lock().unwrap_or_else(|e| e.into_inner()).take(), true),
        None | Some(ArchivedFetch::Idle) => (None, false),
        Some(ArchivedFetch::Retrying { due, .. }) => (None, *due > now + 1e-9),
        Some(ArchivedFetch::Loaded | ArchivedFetch::Failed) => (None, true),
    };
    if let Some(result) = landed {
        let here = here.clone();
        let archive = s.sidebar_inbox.archives.entry(here).or_default();
        return match archive.fetch.step(ArchivedEvent::Landed { result, now }) {
            Some(ArchivedEffect::Loaded { list, started_ms }) => {
                // Keep sessions archived while the read ran ahead of the fresh server page.
                let mut next: Vec<SessionInfo> = archive.list.drain(..).filter(|a| a.archived().is_some_and(|t| t >= started_ms) && !list.iter().any(|r| r.id == a.id)).collect();
                next.extend(list);
                archive.authoritative.retain(|id| next.iter().any(|s| s.id == id.as_str()));
                archive.list = next;
                true
            }
            Some(ArchivedEffect::WakeAfter(after)) => { tx.wake_after(after); false }
            _ => false,
        };
    }
    if resting { return false; }
    let Source::Live { server, requests: Some(_), .. } = &*s.source else { return false };
    let (here, server, wake, now_ms) = (here.clone(), server.clone(), (*s.waker).clone(), *s.now_ms);
    let archive = s.sidebar_inbox.archives.entry(here).or_default();
    match archive.fetch.step(ArchivedEvent::Poll { now, now_ms }) {
        Some(ArchivedEffect::Spawn(slot)) => {
            if opencode_kit::async_task::spawn_async_background("inbox-archived", async move {
                let path = format!("/api/session?parentID=null&archived=true&order=desc&limit={ARCHIVED_LIMIT}");
                let result = server.fetch_sessions(&path).await.map_err(|_| ());
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
                if let Some(w) = wake { w(); }
            }).is_err() { archive.fetch.step(ArchivedEvent::SpawnFailed); }
        }
        Some(ArchivedEffect::WakeAfter(after)) => tx.wake_after(after),
        _ => {}
    }
    false
}

pub(super) fn needs_archived(s: &App) -> bool { s.settings.new_navigation.archived }

pub(crate) fn reset_archived(s: &mut App) {
    let here = crate::servers::runtime::active(s).clone();
    if let Some(a) = s.sidebar_inbox.archives.get_mut(&here) { a.fetch.step(ArchivedEvent::Reset); }
}

/// Clears a permanently-failed archived fetch when the server stream opens (`Incoming::Opened`),
/// so a slow sidecar boot doesn't leave archived sessions stuck empty.
pub(crate) fn retry_failed_archived(s: &mut App) {
    let here = crate::servers::runtime::active(s).clone();
    if let Some(a) = s.sidebar_inbox.archives.get_mut(&here) && matches!(a.fetch, ArchivedFetch::Failed) {
        a.fetch.step(ArchivedEvent::Reset);
    }
}

/// Non-swapping tri-state readiness check for parked-server archived-root fetches (`load_archived`).
pub(crate) fn parked_archived_readiness(
    s: &App, key: &ServerKey, source: &Source, now: f64, now_inst: rune::time::Instant,
) -> crate::tick::ParkedReadiness {
    use crate::tick::ParkedReadiness as R;
    if !needs_archived(s) { return R::Idle; }
    let live = matches!(source, Source::Live { requests: Some(_), .. });
    match s.sidebar_inbox.archives.get(key).map(|a| &a.fetch) {
        Some(ArchivedFetch::Loading { landed, .. }) if landed.lock().unwrap_or_else(|e| e.into_inner()).is_some() => R::ReadyNow,
        Some(ArchivedFetch::Retrying { due, .. }) if live => R::from_clock_due(*due, now, now_inst),
        None | Some(ArchivedFetch::Idle) if live => R::ReadyNow,
        _ => R::Idle,
    }
}
