//! Workspace tree lifecycles (`packages/app/src/workspaces/files/tree-machine.ts`): the root
//! listing's load and retry, throttled refresh, and one-shot navigation from links.

use std::time::Duration;

use rune::time::Instant;

/// Workspace-relative prefixes, including the path itself and excluding the root.
pub(crate) fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/')
        .map(|(i, _)| &path[..i])
        .chain([path])
        .filter(|p| !p.is_empty())
}

/// A link can open its tab before the tree is shown or its directory listings arrive.
#[derive(Default)]
pub(crate) enum TreeReveal {
    #[default]
    Idle,
    File(Box<str>),
    ListingFile(Box<str>),
    Directory(Box<str>),
}

pub(crate) enum RevealEvent<'a> {
    File(&'a str),
    Directory(&'a str),
    Listing,
    Closed(&'a str),
    Shown,
    Cancel,
}

impl TreeReveal {
    pub(crate) fn path(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::File(path) | Self::ListingFile(path) | Self::Directory(path) => Some(path),
        }
    }

    pub(crate) fn step(&mut self, event: RevealEvent<'_>) -> Option<Box<str>> {
        *self = match event {
            RevealEvent::File(path) => Self::File(path.into()),
            RevealEvent::Directory(path) if !path.is_empty() => Self::Directory(path.into()),
            RevealEvent::Closed(path) => match self {
                Self::File(p) | Self::ListingFile(p) if p.as_ref() == path => Self::Idle,
                _ => return None,
            },
            RevealEvent::Listing => match std::mem::take(self) {
                Self::File(path) => Self::ListingFile(path),
                state => state,
            },
            RevealEvent::Shown => match std::mem::take(self) {
                Self::File(path) | Self::ListingFile(path) | Self::Directory(path) => return Some(path),
                Self::Idle => return None,
            },
            RevealEvent::Directory(_) | RevealEvent::Cancel => Self::Idle,
        };
        None
    }
}

/// Maximum number of automatic exponential-backoff retries when an initial root listing fails
/// while the Files tree is visible; further retries wait for stream reconnect or panel reopen.
const ROOT_RETRY_MAX_AUTO: u8 = 3;

/// Base backoff for failed initial root listings (doubles per retry: 1 s, 2 s, 4 s).
const ROOT_RETRY_BASE: Duration = Duration::from_secs(1);

/// Minimum interval between automatic workspace tree refreshes.
pub(crate) const TREE_REFRESH_THROTTLE: Duration = Duration::from_millis(500);

/// Root workspace directory listing lifecycle (`packages/app/src/workspaces/files/tree-machine.ts`
/// `DirectoryState` for the root `""`: `idle` -> `loading` -> `ready`, or `idle` -> `ready` for
/// fixtures). A failed live listing moves to retryable `RetryWait` / `Failed` instead of pinning
/// `Ready` with an empty directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TreeLoad {
    /// Root listing has not been requested yet.
    #[default]
    Idle,
    /// Live root listing request is in flight.
    Loading { attempt: u8 },
    /// Initial live root listing failed; eligible for one automatic retry at `retry_at` while shown.
    RetryWait { attempt: u8, retry_at: Instant },
    /// Automatic retries exhausted; waits quietly for stream reconnect or explicit panel reopen.
    Failed,
    /// Initial workspace listing (or fixture) has landed.
    Ready,
}

/// Events driving [`TreeLoad`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeLoadEvent {
    /// Request a live listing of the workspace root.
    RequestLive(Instant),
    /// Retry immediately (stream connected/reconnected or tree explicitly shown again).
    RetryNow,
    /// Frame poll while the tree is visible, checking whether a retry backoff has elapsed.
    Poll(Instant),
    /// A root directory listing or fixture load succeeded.
    Loaded,
    /// The in-flight live root directory listing failed (server/network error).
    Failed(Instant),
    /// The server answered `404 LocationNotFoundError`; skip cached automatic retries.
    MissingLocation,
    /// Reset a failed state back to idle (e.g. off-screen session when stream reconnects).
    ResetFailed,
    /// Release an in-flight `Loading` state whose reply was discarded as obsolete.
    CancelLoading,
    /// Reset any state back to idle (e.g. rebinding to another server or workspace directory).
    Reset,
}

/// Effects returned by [`TreeLoad::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeLoadEffect {
    None,
    /// Issue the root directory fetch against the live server.
    FetchRoot,
    /// Schedule a one-shot wake after the given delay while the tree is visible.
    WakeAfter(Duration),
}

impl TreeLoad {
    pub fn is_idle(self) -> bool { matches!(self, Self::Idle) }
    pub fn is_ready(self) -> bool { matches!(self, Self::Ready) }
    pub fn is_failed(self) -> bool { matches!(self, Self::Failed) }

    pub fn can_request_live(self, now: Instant) -> bool {
        match self {
            Self::Idle => true,
            Self::RetryWait { retry_at, .. } => now >= retry_at,
            Self::Loading { .. } | Self::Failed | Self::Ready => false,
        }
    }

    pub fn step(&mut self, event: TreeLoadEvent) -> TreeLoadEffect {
        match (*self, event) {
            (Self::Idle, TreeLoadEvent::RequestLive(_)) => { *self = Self::Loading { attempt: 0 }; TreeLoadEffect::FetchRoot }
            (Self::RetryWait { attempt, retry_at }, TreeLoadEvent::RequestLive(now)) if now >= retry_at => { *self = Self::Loading { attempt }; TreeLoadEffect::FetchRoot }
            (Self::Idle | Self::RetryWait { .. } | Self::Failed, TreeLoadEvent::RetryNow) => { *self = Self::Loading { attempt: 0 }; TreeLoadEffect::FetchRoot }
            (Self::RetryWait { retry_at, .. }, TreeLoadEvent::Poll(now)) if now < retry_at => TreeLoadEffect::WakeAfter(retry_at - now),
            (Self::RetryWait { attempt, .. }, TreeLoadEvent::Poll(_)) => { *self = Self::Loading { attempt }; TreeLoadEffect::FetchRoot }
            (Self::Loading { attempt }, TreeLoadEvent::Failed(now)) => {
                let next = attempt.saturating_add(1);
                if next <= ROOT_RETRY_MAX_AUTO {
                    let delay = ROOT_RETRY_BASE.saturating_mul(1u32 << u32::from(attempt).min(4));
                    *self = Self::RetryWait { attempt: next, retry_at: now + delay };
                    TreeLoadEffect::WakeAfter(delay)
                } else {
                    *self = Self::Failed;
                    TreeLoadEffect::None
                }
            }
            (Self::Loading { .. }, TreeLoadEvent::MissingLocation) => { *self = Self::Failed; TreeLoadEffect::None }
            (Self::RetryWait { .. } | Self::Failed, TreeLoadEvent::ResetFailed)
            | (Self::Loading { .. }, TreeLoadEvent::CancelLoading)
            | (_, TreeLoadEvent::Reset) => { *self = Self::Idle; TreeLoadEffect::None }
            (_, TreeLoadEvent::Loaded) => { *self = Self::Ready; TreeLoadEffect::None }
            _ => TreeLoadEffect::None,
        }
    }
}

/// Throttled refresh lifecycle for an already-loaded workspace tree: leading-edge immediate
/// refresh when idle, trailing-edge coalescing within `TREE_REFRESH_THROTTLE`, and zero timers
/// while idle or off-screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TreeRefresh {
    /// Ready to refresh immediately on the next trigger.
    #[default]
    Idle,
    /// A refresh batch is currently in flight on a background worker.
    Running { started: Instant },
    /// A refresh batch is in flight and another change arrived; schedule one trailing refresh.
    RunningStale { started: Instant },
    /// Last refresh finished recently; throttle window ends at `until`.
    Cooldown { until: Instant },
    /// A change arrived during cooldown; run one refresh at `due`.
    Scheduled { due: Instant },
    /// Workspace changed while this session or tree was hidden; refresh when shown again.
    Stale,
}

/// Events driving [`TreeRefresh`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeRefreshEvent {
    /// Request a throttled refresh now (panel shown, watcher / tool event on visible tree).
    Request(Instant),
    /// Bypass cooldown and refresh immediately (stream reconnect, explicit refresh).
    Force(Instant),
    /// Record that workspace files may have changed while this tree is hidden.
    MarkStale,
    /// Background refresh batch completed.
    Finished(Instant),
    /// In-flight refresh batch was discarded as obsolete; fall back to `Stale`.
    Cancel,
    /// A sibling tab sharing this workspace directory just refreshed root and our expanded dirs.
    Synced(Instant),
    /// Frame poll check for a scheduled trailing refresh.
    Poll(Instant),
}

/// Effects returned by [`TreeRefresh::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeRefreshEffect {
    None,
    /// Spawn the background refresh batch for root + expanded directories.
    Run,
    /// Schedule a one-shot wake after the given delay.
    WakeAfter(Duration),
}

impl TreeRefresh {
    pub fn step(&mut self, event: TreeRefreshEvent) -> TreeRefreshEffect {
        use TreeRefreshEvent as Ev;
        match (*self, event) {
            (Self::Idle | Self::Stale, Ev::Request(now))
            | (Self::Idle | Self::Cooldown { .. } | Self::Scheduled { .. } | Self::Stale, Ev::Force(now)) => {
                *self = Self::Running { started: now };
                TreeRefreshEffect::Run
            }
            (Self::Cooldown { until: t } | Self::Scheduled { due: t }, Ev::Request(now)) if now >= t => {
                *self = Self::Running { started: now };
                TreeRefreshEffect::Run
            }
            (Self::Cooldown { until }, Ev::Request(now)) => {
                *self = Self::Scheduled { due: until };
                TreeRefreshEffect::WakeAfter(until - now)
            }
            (Self::Running { started }, Ev::Request(_) | Ev::Force(_) | Ev::MarkStale) => {
                *self = Self::RunningStale { started };
                TreeRefreshEffect::None
            }
            (Self::Idle | Self::Cooldown { .. } | Self::Scheduled { .. } | Self::Stale, Ev::MarkStale)
            | (Self::Running { .. } | Self::RunningStale { .. }, Ev::Cancel) => {
                *self = Self::Stale;
                TreeRefreshEffect::None
            }
            (Self::Running { .. }, Ev::Finished(now))
            | (Self::Stale | Self::Idle | Self::Cooldown { .. }, Ev::Synced(now)) => {
                *self = Self::Cooldown { until: now + TREE_REFRESH_THROTTLE };
                TreeRefreshEffect::None
            }
            (Self::RunningStale { .. }, Ev::Finished(now)) => {
                *self = Self::Scheduled { due: now + TREE_REFRESH_THROTTLE };
                TreeRefreshEffect::WakeAfter(TREE_REFRESH_THROTTLE)
            }
            (Self::Scheduled { due }, Ev::Poll(now)) if now < due => TreeRefreshEffect::WakeAfter(due - now),
            (Self::Scheduled { .. }, Ev::Poll(now)) => {
                *self = Self::Running { started: now };
                TreeRefreshEffect::Run
            }
            (Self::Cooldown { until }, Ev::Poll(now)) if now >= until => {
                *self = Self::Idle;
                TreeRefreshEffect::None
            }
            _ => TreeRefreshEffect::None,
        }
    }
}
