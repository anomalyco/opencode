//! Automatic update-check cadence and staging backoff state machines.
//!
//! Keeps background checks responsive while the app is in active use without churning gigabytes
//! per day on fast-moving `dev` builds when an update is already staged or the app sits idle
//! unfocused overnight. Manual checks and installs bypass [`AutoCheckState`] entirely.

#![forbid(unsafe_code)]

use std::time::Duration;

use rune::time::Instant;

/// How long the app may stay unfocused before due background ticks defer until focus returns.
pub(crate) const ACTIVE_GRACE: Duration = Duration::from_secs(30 * 60);

/// How long a staged `Ready` (or `DownloadRequired`) update suppresses background refresh ticks
/// on the `dev` channel (6 hours).
pub(crate) const READY_REFRESH_DEV: Duration = Duration::from_secs(6 * 60 * 60);

/// How long a staged `Ready` (or `DownloadRequired`) update suppresses background refresh ticks
/// on `stable`/`beta` channels (1 hour).
pub(crate) const READY_REFRESH_RELEASE: Duration = Duration::from_secs(60 * 60);

/// Build release channel governing the background ready-refresh cooldown.
///
/// Distinct from legacy `anoma.ly/release` feed routing, which maps non-stable builds onto `dev`:
/// only actual `dev` builds use the 6-hour cooldown, while `beta`, `stable`, and other channels
/// keep the 1-hour refresh cadence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuildChannel {
    Dev,
    Beta,
    Stable,
    Other,
}

impl BuildChannel {
    pub(crate) fn parse(channel: &str) -> Self {
        match channel {
            "dev" => Self::Dev,
            "beta" => Self::Beta,
            "stable" => Self::Stable,
            _ => Self::Other,
        }
    }

    pub(crate) fn ready_refresh_interval(self) -> Duration {
        match self {
            Self::Dev => READY_REFRESH_DEV,
            Self::Beta | Self::Stable | Self::Other => READY_REFRESH_RELEASE,
        }
    }
}

/// Whether the host app currently holds OS focus, or when it lost focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusWindow {
    Focused,
    Unfocused { since: Instant },
}

impl FocusWindow {
    fn is_inactive(self, now: Instant) -> bool {
        matches!(self, Self::Unfocused { since } if now.saturating_duration_since(since) >= ACTIVE_GRACE)
    }

    fn with_focus(self, focused: bool, now: Instant) -> Self {
        match (self, focused) {
            (_, true) => Self::Focused,
            (Self::Focused, false) => Self::Unfocused { since: now },
            (Self::Unfocused { since }, false) => Self::Unfocused { since },
        }
    }
}

/// Explicit state machine governing scheduled automatic update checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoCheckState {
    /// Normal periodic checking while no update is staged (or refresh is due).
    Active { focus: FocusWindow },
    /// An update is already staged (`Ready` or `DownloadRequired`); suppress background refresh
    /// ticks until `ready_refresh` elapses after `staged_at`.
    ReadyCooldown { staged_at: Instant, focus: FocusWindow },
    /// A due check was skipped because the app has been unfocused for at least [`ACTIVE_GRACE`];
    /// run immediately once the app regains focus.
    DeferredUntilFocus,
}

impl Default for AutoCheckState {
    fn default() -> Self {
        Self::Active { focus: FocusWindow::Focused }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoCheckEvent {
    Tick { now: Instant, ready_refresh: Duration },
    FocusChanged { focused: bool, now: Instant },
    EnteredReady { now: Instant },
    LeftReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoCheckEffect {
    None,
    CheckNow,
}

impl AutoCheckState {
    /// Fast steady-state predicate so `poll()` avoids reading the clock on frames where focus has
    /// not changed.
    pub(crate) fn needs_focus_update(&self, focused: bool) -> bool {
        match (self, focused) {
            (Self::Active { focus: FocusWindow::Focused } | Self::ReadyCooldown { focus: FocusWindow::Focused, .. }, true) => false,
            (Self::Active { focus: FocusWindow::Unfocused { .. } } | Self::ReadyCooldown { focus: FocusWindow::Unfocused { .. }, .. } | Self::DeferredUntilFocus, false) => false,
            _ => true,
        }
    }

    pub(crate) fn step(&mut self, event: AutoCheckEvent) -> AutoCheckEffect {
        match (*self, event) {
            (Self::Active { focus }, AutoCheckEvent::FocusChanged { focused, now }) => {
                *self = Self::Active { focus: focus.with_focus(focused, now) };
                AutoCheckEffect::None
            }
            (Self::ReadyCooldown { staged_at, focus }, AutoCheckEvent::FocusChanged { focused, now }) => {
                *self = Self::ReadyCooldown { staged_at, focus: focus.with_focus(focused, now) };
                AutoCheckEffect::None
            }
            (Self::DeferredUntilFocus, AutoCheckEvent::FocusChanged { focused: true, .. }) => {
                *self = Self::Active { focus: FocusWindow::Focused };
                AutoCheckEffect::CheckNow
            }
            (Self::DeferredUntilFocus, AutoCheckEvent::FocusChanged { focused: false, .. }) => AutoCheckEffect::None,

            (Self::Active { focus } | Self::ReadyCooldown { focus, .. }, AutoCheckEvent::EnteredReady { now }) => {
                *self = Self::ReadyCooldown { staged_at: now, focus };
                AutoCheckEffect::None
            }
            (Self::DeferredUntilFocus, AutoCheckEvent::EnteredReady { now }) => {
                *self = Self::ReadyCooldown { staged_at: now, focus: FocusWindow::Unfocused { since: now } };
                AutoCheckEffect::None
            }

            (Self::ReadyCooldown { focus, .. }, AutoCheckEvent::LeftReady) => {
                *self = Self::Active { focus };
                AutoCheckEffect::None
            }
            (Self::Active { .. } | Self::DeferredUntilFocus, AutoCheckEvent::LeftReady) => AutoCheckEffect::None,

            (Self::Active { focus }, AutoCheckEvent::Tick { now, .. }) => {
                if focus.is_inactive(now) {
                    *self = Self::DeferredUntilFocus;
                    AutoCheckEffect::None
                } else {
                    AutoCheckEffect::CheckNow
                }
            }
            (Self::ReadyCooldown { staged_at, focus }, AutoCheckEvent::Tick { now, ready_refresh }) => {
                if now.saturating_duration_since(staged_at) < ready_refresh {
                    return AutoCheckEffect::None;
                }
                if focus.is_inactive(now) {
                    *self = Self::DeferredUntilFocus;
                    AutoCheckEffect::None
                } else {
                    // Advance `staged_at` so if the refresh finds the same release still current,
                    // we wait another full cooldown before checking again.
                    *self = Self::ReadyCooldown { staged_at: now, focus };
                    AutoCheckEffect::CheckNow
                }
            }
            (Self::DeferredUntilFocus, AutoCheckEvent::Tick { .. }) => AutoCheckEffect::None,
        }
    }
}

/// Backoff for repeated automatic staging failures of the same release version so a broken
/// download, verification failure, or full disk does not re-download and unpack the full bundle
/// on every 10-minute scheduled check. A newer feed version or a manual user check/install resets
/// it.
#[derive(Clone, Debug, Default)]
pub(crate) enum StageBackoff {
    #[default]
    Ready,
    Backoff {
        version: String,
        error: String,
        failures: u32,
        /// Next earliest automatic retry; `None` once retries are exhausted for this version.
        retry_at: Option<Instant>,
    },
}

impl StageBackoff {
    pub(crate) fn reset(&mut self) {
        *self = Self::Ready;
    }

    pub(crate) fn record_failure(&mut self, version: String, error: String, now: Instant) {
        let failures = match self {
            Self::Backoff { version: prev, failures, .. } if *prev == version => failures.saturating_add(1),
            _ => 1,
        };
        let retry_at = match failures {
            1 => Some(now + Duration::from_secs(60 * 60)),
            2 => Some(now + Duration::from_secs(4 * 60 * 60)),
            _ => None,
        };
        *self = Self::Backoff { version, error, failures, retry_at };
    }

    pub(crate) fn blocks(&self, version: &str, now: Instant) -> Option<&str> {
        match self {
            Self::Backoff { version: failed, error, retry_at, .. }
                if failed == version && retry_at.is_none_or(|at| now < at) =>
            {
                Some(error.as_str())
            }
            _ => None,
        }
    }
}