//! Explicit per-window state machine for the periodic quiet memory sweep.
//!
//! On native desktop, visible sustained-drawing windows are driven by Rune's 30 s
//! `App::on_active_trim` hook (`RestEffect::TrimUnused`) with zero extra wake timers; `poll`
//! falls back passively at `SWEEP_INTERVAL_SECS` (35 s) without arming `tx.wake_at` when a
//! hidden or headless window stays active without drawing frames. `wasm32` (which has no desktop
//! rest machine) and Linux's 5 s sharp live-heap drop release still arm `tx.wake_at`.

/// Periodic sweep cadence when `App::on_active_trim` does not drive the window (`wasm32` wakes at
/// 30 s; native desktop gives Rune's 30 s `SUSTAINED_TRIM_AFTER` a 5 s margin so visible drawing
/// windows never double-sweep with the passive hidden/headless fallback).
#[cfg(target_arch = "wasm32")]
const SWEEP_INTERVAL_SECS: f64 = 30.0;
#[cfg(not(target_arch = "wasm32"))]
const SWEEP_INTERVAL_SECS: f64 = 35.0;

/// Window after an `input_waiting` poll during which `App::on_active_trim` defers so active typing
/// or scrolling does not collect dirty plugin VMs mid-burst.
#[cfg(not(target_arch = "wasm32"))]
const INPUT_QUIET_SECS: f64 = 0.5;

/// Window after an `input_waiting` poll during which `InputActivity` retains its timestamp.
/// Windows keeps `2.0 s` so active `SegmentHeap` compaction can enforce `>= 2.0 s` input
/// quiescence while `ActiveTrim` keeps its `0.5 s` burst deferral.
#[cfg(target_os = "windows")]
const INPUT_RETENTION_SECS: f64 = 2.0;
#[cfg(all(not(target_arch = "wasm32"), not(target_os = "windows")))]
const INPUT_RETENTION_SECS: f64 = INPUT_QUIET_SECS;

/// Debounce delay (seconds) before running an accelerated post-drop sweep.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
pub(super) const FAST_DROP_DELAY_SECS: f64 = 5.0;

/// Minimum interval between process-wide periodic `mimalloc` purges across open windows, matching
/// `APP_HALF_MIN_SAMPLE_GAP` (`25 s`) so multi-window `on_active_trim` callbacks do not double-step.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const PERIODIC_PURGE_MIN_GAP: std::time::Duration = std::time::Duration::from_secs(25);

/// Explicit per-window recent-input state stored in a `Cell` on `SweepSlot` so keystrokes never
/// bump `SWEEP`'s tracked version stamp and quiet intermediate polls do not erase the retention
/// window (`0.5 s` for `ActiveTrim`, `2.0 s` on Windows for active `SegmentHeap` compaction).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum InputActivity {
    #[default]
    Quiet,
    Recent {
        at: f64,
    },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
pub(super) enum InputEvent {
    Poll { now: f64, input_waiting: bool },
    Rested,
}

#[cfg(not(target_arch = "wasm32"))]
impl InputActivity {
    fn is_within(self, now: f64, secs: f64) -> bool {
        matches!(self, Self::Recent { at } if now >= at && now - at < secs)
    }

    pub(super) fn is_recent(self, now: f64) -> bool {
        self.is_within(now, INPUT_QUIET_SECS)
    }

    #[cfg(target_os = "windows")]
    pub(super) fn is_quiet_for(self, now: f64, secs: f64) -> bool {
        !self.is_within(now, secs)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn step_input_activity(state: &mut InputActivity, event: InputEvent) {
    *state = match (*state, event) {
        (_, InputEvent::Rested) => InputActivity::Quiet,
        (_, InputEvent::Poll { now, input_waiting: true }) => InputActivity::Recent { at: now },
        (cur @ InputActivity::Recent { .. }, InputEvent::Poll { now, input_waiting: false })
            if cur.is_within(now, INPUT_RETENTION_SECS) =>
        {
            cur
        }
        (_, InputEvent::Poll { input_waiting: false, .. }) => InputActivity::Quiet,
    };
}

/// Process-wide (UI-thread) gate deduplicating periodic Linux `mimalloc` purges across windows.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum PeriodicPurgeGate {
    #[default]
    Ready,
    Cooling {
        until: rune::time::Instant,
    },
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[derive(Clone, Copy, Debug)]
pub(super) enum PeriodicPurgeEvent {
    Claim { now: rune::time::Instant },
    ExternalPurge { now: rune::time::Instant },
    FullRest,
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
pub(super) fn step_periodic_purge(state: &mut PeriodicPurgeGate, event: PeriodicPurgeEvent) -> bool {
    match (*state, event) {
        (PeriodicPurgeGate::Cooling { until }, PeriodicPurgeEvent::Claim { now })
            if now < until =>
        {
            false
        }
        (_, PeriodicPurgeEvent::Claim { now }) => {
            *state = PeriodicPurgeGate::Cooling { until: now + PERIODIC_PURGE_MIN_GAP };
            true
        }
        (_, PeriodicPurgeEvent::ExternalPurge { now }) => {
            *state = PeriodicPurgeGate::Cooling { until: now + PERIODIC_PURGE_MIN_GAP };
            false
        }
        (_, PeriodicPurgeEvent::FullRest) => {
            *state = PeriodicPurgeGate::Ready;
            false
        }
    }
}

/// Explicit state machine for the periodic quiet memory sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum MemorySweep {
    /// Window is idle/rested; no periodic timer is armed until activity resumes.
    #[default]
    Rested,
    /// Active; passive fallback (or `wasm32` wake) due at `due`.
    Scheduled { due: f64 },
    /// `App::on_active_trim` arrived within `INPUT_QUIET_SECS` of user input; drains on the next
    /// `poll` or `App::on_active_trim` once input has been quiet for at least `INPUT_QUIET_SECS`
    /// (preventing mid-burst trims during typing and stalls on `only_loops` windows that skip `poll`).
    #[cfg(not(target_arch = "wasm32"))]
    DeferredTrim,
    /// Accelerated post-drop sweep armed after a sharp live-heap drop (>= 16 MiB).
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    DropScheduled { due: f64, epoch: u64 },
}

impl MemorySweep {
    pub(super) fn is_scheduled(self) -> bool {
        #[cfg(all(
            not(target_arch = "wasm32"),
            not(any(target_os = "windows", target_os = "macos"))
        ))]
        {
            matches!(self, Self::Scheduled { .. } | Self::DropScheduled { .. })
        }
        #[cfg(any(target_arch = "wasm32", target_os = "windows", target_os = "macos"))]
        {
            matches!(self, Self::Scheduled { .. })
        }
    }
}

pub(super) enum SweepEvent {
    Poll {
        now: f64,
        active: bool,
        #[cfg(not(target_arch = "wasm32"))]
        last_input: InputActivity,
    },
    #[cfg(not(target_arch = "wasm32"))]
    ActiveTrim {
        now: f64,
        last_input: InputActivity,
    },
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    SharpDrop {
        now: f64,
        epoch: u64,
    },
    Rested,
}

pub(super) enum SweepEffect {
    None,
    #[cfg(any(target_arch = "wasm32", not(any(target_os = "windows", target_os = "macos"))))]
    Schedule(f64),
    Run,
    #[cfg(target_arch = "wasm32")]
    RunAndSchedule(f64),
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    RunFastDrop {
        epoch: u64,
    },
}

fn finish_due_run(state: &mut MemorySweep, now: f64, active: bool) -> SweepEffect {
    if active {
        let next = now + SWEEP_INTERVAL_SECS;
        *state = MemorySweep::Scheduled { due: next };
        #[cfg(target_arch = "wasm32")]
        {
            SweepEffect::RunAndSchedule(next)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            SweepEffect::Run
        }
    } else {
        *state = MemorySweep::Rested;
        SweepEffect::Run
    }
}

pub(super) fn step_sweep(state: &mut MemorySweep, event: SweepEvent) -> SweepEffect {
    match (*state, event) {
        (MemorySweep::Rested, SweepEvent::Poll { now, active: true, .. }) => {
            let due = now + SWEEP_INTERVAL_SECS;
            *state = MemorySweep::Scheduled { due };
            #[cfg(target_arch = "wasm32")]
            {
                SweepEffect::Schedule(due)
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                SweepEffect::None
            }
        }
        (MemorySweep::Rested, SweepEvent::Poll { active: false, .. }) => SweepEffect::None,
        #[cfg(not(target_arch = "wasm32"))]
        (MemorySweep::DeferredTrim, SweepEvent::Poll { now, active, last_input })
            if !last_input.is_recent(now) =>
        {
            finish_due_run(state, now, active)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (MemorySweep::DeferredTrim, SweepEvent::Poll { .. }) => SweepEffect::None,
        (MemorySweep::Scheduled { due }, SweepEvent::Poll { now, active, .. })
            if now + 1e-6 >= due =>
        {
            finish_due_run(state, now, active)
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (MemorySweep::DropScheduled { due, epoch }, SweepEvent::Poll { now, active, .. })
            if now + 1e-6 >= due =>
        {
            *state = if active {
                MemorySweep::Scheduled { due: now + SWEEP_INTERVAL_SECS }
            } else {
                MemorySweep::Rested
            };
            SweepEffect::RunFastDrop { epoch }
        }
        // Already tracking an active window; do not arm a new wake timer on every poll.
        (MemorySweep::Scheduled { .. }, SweepEvent::Poll { .. }) => SweepEffect::None,
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (MemorySweep::DropScheduled { .. }, SweepEvent::Poll { .. }) => SweepEffect::None,
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (MemorySweep::DropScheduled { .. }, SweepEvent::ActiveTrim { now, last_input })
            if last_input.is_recent(now) =>
        {
            // Keep the armed 5 s fast-drop wake and cross-window lease intact while input is active.
            SweepEffect::None
        }
        #[cfg(not(target_arch = "wasm32"))]
        (MemorySweep::DeferredTrim, SweepEvent::ActiveTrim { now, last_input })
            if last_input.is_recent(now) =>
        {
            SweepEffect::None
        }
        #[cfg(not(target_arch = "wasm32"))]
        (_, SweepEvent::ActiveTrim { now, last_input }) if last_input.is_recent(now) => {
            *state = MemorySweep::DeferredTrim;
            SweepEffect::None
        }
        #[cfg(not(target_arch = "wasm32"))]
        (_, SweepEvent::ActiveTrim { now, .. }) => {
            *state = MemorySweep::Scheduled { due: now + SWEEP_INTERVAL_SECS };
            SweepEffect::Run
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (MemorySweep::Scheduled { due }, SweepEvent::SharpDrop { now, epoch })
            if now + FAST_DROP_DELAY_SECS + 1e-6 < due =>
        {
            let fast_due = now + FAST_DROP_DELAY_SECS;
            *state = MemorySweep::DropScheduled { due: fast_due, epoch };
            SweepEffect::Schedule(fast_due)
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (_, SweepEvent::SharpDrop { .. }) => SweepEffect::None,
        (_, SweepEvent::Rested) => {
            *state = MemorySweep::Rested;
            SweepEffect::None
        }
    }
}
