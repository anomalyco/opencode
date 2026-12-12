//! Explicit per-window state machine for the periodic quiet memory sweep.
//!
//! Visible sustained-drawing windows (native desktop and `wasm32`) are driven by Rune's 30 s
//! `App::on_active_trim` hook (`RestEffect::TrimUnused`) with zero extra wake timers; `poll`
//! falls back passively at `SWEEP_INTERVAL_SECS` (35 s) without arming `tx.wake_at` when a
//! hidden or headless window stays active without drawing frames. Only Linux's 5 s sharp live-heap
//! drop release arms `tx.wake_at`.

/// Periodic passive fallback cadence when `App::on_active_trim` does not drive the window, giving
/// Rune's 30 s `SUSTAINED_TRIM_AFTER` a 5 s margin so visible drawing windows never double-sweep
/// with the passive hidden/headless fallback.
const SWEEP_INTERVAL_SECS: f64 = 35.0;

/// Window after an `input_waiting` poll during which `App::on_active_trim` defers so active typing
/// or scrolling does not collect dirty plugin VMs mid-burst.
const INPUT_QUIET_SECS: f64 = 0.5;

/// Window after an `input_waiting` poll during which `InputActivity` retains its timestamp.
/// Windows keeps `2.0 s` so active `SegmentHeap` compaction can enforce `>= 2.0 s` input
/// quiescence while `ActiveTrim` keeps its `0.5 s` burst deferral.
#[cfg(target_os = "windows")]
const INPUT_RETENTION_SECS: f64 = 2.0;
#[cfg(not(target_os = "windows"))]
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
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum InputActivity {
    #[default]
    Quiet,
    Recent {
        at: f64,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum InputEvent {
    Poll { now: f64, input_waiting: bool },
    Rested,
}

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
    /// Active; passive fallback due at `due`.
    Scheduled { due: f64 },
    /// `App::on_active_trim` arrived within `INPUT_QUIET_SECS` of user input; drains on the next
    /// `poll` or `App::on_active_trim` once input has been quiet for at least `INPUT_QUIET_SECS`
    /// (preventing mid-burst trims during typing and stalls on `only_loops` windows that skip `poll`).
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
        last_input: InputActivity,
    },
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
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    Schedule(f64),
    Run,
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    RunFastDrop {
        epoch: u64,
    },
}

fn finish_due_run(state: &mut MemorySweep, now: f64, active: bool) -> SweepEffect {
    if active {
        *state = MemorySweep::Scheduled { due: now + SWEEP_INTERVAL_SECS };
    } else {
        *state = MemorySweep::Rested;
    }
    SweepEffect::Run
}

pub(super) fn step_sweep(state: &mut MemorySweep, event: SweepEvent) -> SweepEffect {
    match (*state, event) {
        (MemorySweep::Rested, SweepEvent::Poll { now, active: true, .. }) => {
            *state = MemorySweep::Scheduled { due: now + SWEEP_INTERVAL_SECS };
            SweepEffect::None
        }
        (MemorySweep::Rested, SweepEvent::Poll { active: false, .. }) => SweepEffect::None,
        (MemorySweep::DeferredTrim, SweepEvent::Poll { now, active, last_input })
            if !last_input.is_recent(now) =>
        {
            finish_due_run(state, now, active)
        }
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
        (MemorySweep::DeferredTrim, SweepEvent::ActiveTrim { now, last_input })
            if last_input.is_recent(now) =>
        {
            SweepEffect::None
        }
        (_, SweepEvent::ActiveTrim { now, last_input }) if last_input.is_recent(now) => {
            *state = MemorySweep::DeferredTrim;
            SweepEffect::None
        }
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

/// Minimum spacing between navigation-driven `Tx::request_cold_trim()` passes so rapid tab
/// cycling (e.g. repeated `Ctrl+Tab` presses or fast clicks) coalesces into one trailing trim
/// instead of trimming on every frame.
const NAV_COLD_TRIM_COOLDOWN_SECS: f64 = 0.25;
/// Sub-millisecond float tolerance for navigation cold-trim cooldown checks.
const NAV_COLD_TRIM_EPS_SECS: f64 = 1e-4;
/// Replaceable, cancellable per-window wake key for coalesced navigation cold trim (`"nav_trim"`).
const NAV_COLD_TRIM_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x6e61_765f_7472_696d);

/// Explicit per-window state machine for event-driven navigation cold trims (tab switch, tab
/// close, Home return, and project toggle/switch). Stored in a `Cell` on `SweepSlot` so
/// navigation never bumps `SWEEP`'s tracked version stamp and idle windows arm zero wake timers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum NavColdTrim {
    /// No recent navigation trim; the next navigation event trims immediately.
    #[default]
    Idle,
    /// A navigation or close trim ran recently; further switches on different frames before
    /// `until` coalesce into `Deferred` instead of thrashing.
    Cooling { armed_at: f64, until: f64 },
    /// One or more navigation events arrived during `Cooling`; drains once at `due`.
    Deferred { due: f64 },
}

impl NavColdTrim {
    pub(super) fn is_idle(self) -> bool {
        matches!(self, Self::Idle)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum NavColdTrimEvent {
    Navigate { now: f64 },
    ImmediateTrim { now: f64 },
    Poll { now: f64 },
    Rested,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NavColdTrimEffect {
    None,
    TrimNow,
    WakeAt(f64),
}

fn nav_trim_ready(now: f64, until: f64) -> bool {
    !now.is_finite()
        || !until.is_finite()
        || now + NAV_COLD_TRIM_EPS_SECS >= until
        || now + NAV_COLD_TRIM_COOLDOWN_SECS < until
}

fn deferred_due(now: f64) -> Option<f64> {
    let clamped = now.max(0.0);
    now.is_finite()
        .then(|| clamped + NAV_COLD_TRIM_COOLDOWN_SECS)
        .filter(|u| u.is_finite())
}

fn cooling_at(now: f64) -> NavColdTrim {
    match deferred_due(now) {
        Some(until) => NavColdTrim::Cooling { armed_at: now.max(0.0), until },
        None => NavColdTrim::Idle,
    }
}

fn step_nav_cold_trim(
    state: &mut NavColdTrim,
    event: NavColdTrimEvent,
) -> NavColdTrimEffect {
    match (*state, event) {
        (_, NavColdTrimEvent::Rested) => {
            *state = NavColdTrim::Idle;
            NavColdTrimEffect::None
        }
        (_, NavColdTrimEvent::ImmediateTrim { now }) => {
            *state = cooling_at(now);
            NavColdTrimEffect::None
        }
        (NavColdTrim::Idle, NavColdTrimEvent::Navigate { now }) => {
            *state = cooling_at(now);
            NavColdTrimEffect::TrimNow
        }
        (NavColdTrim::Cooling { until, .. }, NavColdTrimEvent::Navigate { now })
            if nav_trim_ready(now, until) =>
        {
            *state = cooling_at(now);
            NavColdTrimEffect::TrimNow
        }
        (NavColdTrim::Cooling { armed_at, .. }, NavColdTrimEvent::Navigate { now })
            if now <= armed_at + NAV_COLD_TRIM_EPS_SECS =>
        {
            // Another navigation hook fired on the same tick/handler that already requested a trim.
            NavColdTrimEffect::None
        }
        (NavColdTrim::Cooling { .. }, NavColdTrimEvent::Navigate { now }) => match deferred_due(now) {
            Some(due) => {
                *state = NavColdTrim::Deferred { due };
                NavColdTrimEffect::WakeAt(due)
            }
            None => {
                *state = NavColdTrim::Idle;
                NavColdTrimEffect::TrimNow
            }
        },
        (NavColdTrim::Deferred { due }, NavColdTrimEvent::Navigate { now }) => match deferred_due(now) {
            Some(new_due) if (new_due - due).abs() <= NAV_COLD_TRIM_EPS_SECS => {
                NavColdTrimEffect::None
            }
            Some(new_due) => {
                *state = NavColdTrim::Deferred { due: new_due };
                NavColdTrimEffect::WakeAt(new_due)
            }
            None => {
                *state = NavColdTrim::Idle;
                NavColdTrimEffect::TrimNow
            }
        },
        (NavColdTrim::Deferred { due }, NavColdTrimEvent::Poll { now })
            if nav_trim_ready(now, due) =>
        {
            *state = cooling_at(now);
            NavColdTrimEffect::TrimNow
        }
        (NavColdTrim::Cooling { until, .. }, NavColdTrimEvent::Poll { now })
            if nav_trim_ready(now, until) =>
        {
            *state = NavColdTrim::Idle;
            NavColdTrimEffect::None
        }
        (_, NavColdTrimEvent::Poll { .. }) => NavColdTrimEffect::None,
    }
}

pub(super) fn apply_nav_cold_trim(s: &mut crate::App, event: NavColdTrimEvent, tx: &mut rune::Tx) {
    let prev = s
        .kernel
        .slots
        .try_untracked(&super::SWEEP)
        .map_or(NavColdTrim::Idle, |sl| sl.nav_cold_trim.get());
    let mut next = prev;
    let effect = step_nav_cold_trim(&mut next, event);
    if next != prev {
        if let Some(sl) = s.kernel.slots.try_untracked(&super::SWEEP) {
            sl.nav_cold_trim.set(next);
        } else {
            s.kernel.slots.get_or_default(&super::SWEEP).nav_cold_trim.set(next);
        }
    }
    if matches!(prev, NavColdTrim::Deferred { .. }) && !matches!(next, NavColdTrim::Deferred { .. }) {
        tx.cancel_wake(NAV_COLD_TRIM_WAKE_KEY);
    }
    match effect {
        NavColdTrimEffect::None => {}
        NavColdTrimEffect::TrimNow => tx.request_cold_trim(),
        NavColdTrimEffect::WakeAt(due) => tx.wake_at_key(NAV_COLD_TRIM_WAKE_KEY, due),
    }
}
