//! Idle scrollback compression and off-screen row-cache trimming as an explicit machine
//! ([`Compress`]).
//!
//! Drives `libghostty-vt`'s caller-scheduled LZ4 scrollback compression
//! (`ghostty_terminal_compress`, `include/ghostty/vt/terminal.h`), which releases cold physical
//! pages back to the OS (`DiscardVirtualMemory` on Windows, `madvise(MADV_DONTNEED)` on Linux,
//! `madvise(MADV_FREE_REUSABLE)` on macOS) while keeping the active area and visible viewport
//! resident and the full scrollback lossless. Once a pass completes, [`Compress::deadline`]
//! returns `None` so the worker sleeps in the kernel with zero periodic wakeups.

#![forbid(unsafe_code)]

use std::time::Duration;

use rune_core::time::Instant;

use crate::VtCore;

/// Quiet period after the last terminal activity before trimming `row_cache` and compressing cold
/// scrollback pages.
pub(crate) const IDLE_DELAY: Duration = Duration::from_secs(3);
/// Pause between bounded single-page incremental compression steps (~120 us each) so interactive
/// commands and incoming output are never delayed.
pub(crate) const STEP_INTERVAL: Duration = Duration::from_millis(20);
/// Defensive ceiling on incremental steps in a single pass before settling back to `Quiet`.
pub(crate) const MAX_STEPS_PER_PASS: usize = 1_024;

/// Result of one `ghostty_terminal_compress(INCREMENTAL)` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum StepOutcome {
    Pending,
    Complete,
    Unsupported,
}

/// What happened to the worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// Worker woke or finished draining commands/output; `activity` is the opaque token from
    /// `ghostty_terminal_compression_activity`, `cache_warm` is whether `row_cache` holds entries.
    Tick { activity: u64, cache_warm: bool, now: Instant },
    /// A history read (e.g. formatter serialization or selection extraction) may have decompressed
    /// cold pages without advancing Ghostty's `activity_serial` token.
    Decompressed { now: Instant },
    /// Outcome of one incremental compression step executed by the caller.
    Stepped { outcome: StepOutcome, activity: u64, now: Instant },
}

/// Effect returned by [`Compress::step`] for the worker to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Nothing,
    /// Release off-screen `row_cache` entries (keeping `last_viewport_rows` and the published
    /// snapshot warm) without invoking page compression.
    TrimOnly,
    /// Release off-screen `row_cache` entries and perform the first incremental compression step.
    TrimAndStep,
    /// Perform one incremental compression step.
    Step,
}

/// Explicit idle-reclamation state for one terminal worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Compress {
    /// No new activity since the last completed pass at `activity`.
    Quiet { activity: u64 },
    /// Activity changed (or history was decompressed); waiting until `at` of quiet before trimming
    /// and compressing.
    Waiting { activity: u64, at: Instant },
    /// Incremental compression pass in progress while `activity` stays unchanged.
    Stepping { activity: u64, at: Instant, steps: usize },
    /// Target cannot reclaim retained mappings (e.g. `wasm32`); quiet at `activity`.
    CacheOnlyQuiet { activity: u64 },
    /// Target cannot reclaim retained mappings; waiting until `at` to trim `row_cache`.
    CacheOnlyWaiting { activity: u64, at: Instant },
}

impl Compress {
    /// Starts quiet for an empty terminal (`activity == 0`), or armed after `IDLE_DELAY` when a
    /// restored buffer already populated history before the worker loop began.
    pub(crate) fn new(activity: u64, now: Instant) -> Self {
        if activity == 0 {
            Self::Quiet { activity }
        } else {
            Self::Waiting { activity, at: now + IDLE_DELAY }
        }
    }

    /// Next time the worker must wake for idle reclamation, or `None` when quiet.
    pub(crate) fn deadline(self) -> Option<Instant> {
        match self {
            Self::Quiet { .. } | Self::CacheOnlyQuiet { .. } => None,
            Self::Waiting { at, .. }
            | Self::Stepping { at, .. }
            | Self::CacheOnlyWaiting { at, .. } => Some(at),
        }
    }

    /// Pure state transition returning the next state and at most one caller-executed [`Action`].
    pub(crate) fn step(self, event: Event) -> (Self, Action) {
        match (self, event) {
            (Self::Quiet { activity: prev }, Event::Tick { activity, cache_warm, now }) => {
                if activity != prev || cache_warm {
                    (Self::Waiting { activity, at: now + IDLE_DELAY }, Action::Nothing)
                } else {
                    (self, Action::Nothing)
                }
            }
            (Self::Waiting { activity: prev, at }, Event::Tick { activity, now, .. }) => {
                if activity != prev {
                    (Self::Waiting { activity, at: now + IDLE_DELAY }, Action::Nothing)
                } else if now >= at {
                    (Self::Stepping { activity, at: now, steps: 0 }, Action::TrimAndStep)
                } else {
                    (self, Action::Nothing)
                }
            }
            (Self::Stepping { activity: prev, at, steps }, Event::Tick { activity, now, .. }) => {
                if activity != prev {
                    (Self::Waiting { activity, at: now + IDLE_DELAY }, Action::Nothing)
                } else if now >= at {
                    (Self::Stepping { activity, at: now, steps }, Action::Step)
                } else {
                    (self, Action::Nothing)
                }
            }
            (Self::Quiet { activity } | Self::Waiting { activity, .. } | Self::Stepping { activity, .. }, Event::Decompressed { now }) => {
                (Self::Waiting { activity, at: now + IDLE_DELAY }, Action::Nothing)
            }
            (Self::Stepping { steps, .. }, Event::Stepped { outcome, activity, now }) => {
                match outcome {
                    StepOutcome::Pending if steps + 1 < MAX_STEPS_PER_PASS => {
                        (Self::Stepping { activity, at: now + STEP_INTERVAL, steps: steps + 1 }, Action::Nothing)
                    }
                    StepOutcome::Pending | StepOutcome::Complete => {
                        (Self::Quiet { activity }, Action::Nothing)
                    }
                    StepOutcome::Unsupported => {
                        (Self::CacheOnlyQuiet { activity }, Action::Nothing)
                    }
                }
            }
            (Self::CacheOnlyQuiet { activity: prev }, Event::Tick { activity, cache_warm, now }) => {
                if activity != prev || cache_warm {
                    (Self::CacheOnlyWaiting { activity, at: now + IDLE_DELAY }, Action::Nothing)
                } else {
                    (self, Action::Nothing)
                }
            }
            (Self::CacheOnlyWaiting { activity: prev, at }, Event::Tick { activity, now, .. }) => {
                if activity != prev {
                    (Self::CacheOnlyWaiting { activity, at: now + IDLE_DELAY }, Action::Nothing)
                } else if now >= at {
                    (Self::CacheOnlyQuiet { activity }, Action::TrimOnly)
                } else {
                    (self, Action::Nothing)
                }
            }
            (state, Event::Decompressed { .. } | Event::Stepped { .. }) => (state, Action::Nothing),
        }
    }
}

/// Steps `state` against `core` and executes the returned [`Action`].
pub(crate) fn run(state: &mut Compress, core: &mut VtCore) {
    let now = Instant::now();
    let activity = core.compression_activity();
    let cache_warm = core.has_cached_rows();
    let (next, action) = state.step(Event::Tick { activity, cache_warm, now });
    *state = next;
    match action {
        Action::Nothing => {}
        Action::TrimOnly => core.trim_row_cache(),
        Action::TrimAndStep | Action::Step => {
            if action == Action::TrimAndStep {
                core.trim_row_cache();
            }
            let outcome = core.compress_incremental();
            let activity = core.compression_activity();
            let (after, _) = state.step(Event::Stepped { outcome, activity, now: Instant::now() });
            *state = after;
        }
    }
}
