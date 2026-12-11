//! Process-wide (UI-thread) explicit state machine pacing off-UI Windows `SegmentHeap`
//! front-end optimization (`HeapOptimizeResources`) and backend compaction
//! (`HeapOptimizeResources` + `HeapCompact(GetProcessHeap(), 0)`).
//!
//! Mirrors `linux_purge.rs`'s baseline/overhead/sharp-drop design:
//! - Samples `live = procwatch::alloc::live_bytes()` and (only when `live` is present)
//!   `anon = procwatch::memory_usage().anonymous_resident` (`PrivateWorkingSetSize`) on `Active`
//!   (30 s) and `Maintenance` (5 min) sweeps.
//! - Anchors `baseline_overhead` (`anon.saturating_sub(live)`) on the first sampled sweep or
//!   immediately after an off-UI compaction completes, clamping downward whenever overhead shrinks
//!   naturally so static driver/VRAM mappings never pin the 24 MiB overhead trigger.
//! - Triggers off-UI `HeapOptimizeResources + HeapCompact(GetProcessHeap(), 0)` on the
//!   `"win-heap-compact"` worker strictly when no compaction is in-flight, the shared process-wide
//!   90 s cooldown has elapsed (enforced across active sweeps, maintenance sweeps, and
//!   `App::on_rest`), user input has been quiet for `>= 2.0 s`, and either:
//!   - `Maintenance`: `(anon - live) - baseline_overhead >= 24 MiB` or `peak_live - live >= 8 MiB`,
//!   - `Active`: sharp live-heap drop `peak_live - live >= 16 MiB`.
//! - Uses only `HeapOptimizeResources` and `HeapCompact(GetProcessHeap(), 0)` (never calls
//!   `EmptyWorkingSet` or `SetProcessWorkingSetSizeEx`, avoiding forced working-set trim faults).

use std::cell::Cell;
use std::sync::Mutex;
use std::time::Duration;

use rune::time::Instant;

/// Minimum user-input quiescence window (seconds) required before active compaction runs.
pub(super) const INPUT_QUIET_SECS: f64 = 2.0;
const INPUT_QUIET: Duration = Duration::from_secs(2);

/// Initial delay after the first active 30 s sweep for lightweight front-end `HeapOptimizeResources`.
const OPTIMIZE_FIRST_DELAY: Duration = Duration::from_secs(55);
/// Cooldown between lightweight front-end `HeapOptimizeResources` passes when compaction is not due.
const OPTIMIZE_COOLDOWN: Duration = Duration::from_secs(85);
/// Process-wide cooldown between full `SegmentHeap` compactions (active, maintenance, and `App::on_rest`).
const COMPACT_COOLDOWN: Duration = Duration::from_secs(90);
/// Brief floor after an off-UI `HeapOptimizeResources` spawn so simultaneous multi-window sweeps
/// do not immediately collide with the front-end optimize worker.
const OPTIMIZE_TO_COMPACT_GAP: Duration = Duration::from_secs(2);

/// Excess `SegmentHeap` overhead above `baseline_overhead` triggering `Maintenance` compaction.
const MAINTENANCE_OVERHEAD_BYTES: u64 = 24 * 1024 * 1024;
/// Live-heap drop from `peak_live` triggering `Maintenance` compaction.
const MAINTENANCE_DROP_BYTES: u64 = 8 * 1024 * 1024;
/// Sharp live-heap drop from `peak_live` triggering immediate `Active` (30 s) compaction.
const ACTIVE_DROP_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SweepKind {
    Active,
    Maintenance,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InputQuiet {
    #[default]
    Quiet,
    Recent {
        at: Instant,
    },
}

impl InputQuiet {
    fn is_quiet_at(self, now: Instant) -> bool {
        !matches!(self, Self::Recent { at } if now.saturating_duration_since(at) < INPUT_QUIET)
    }
}

/// Tracked live-heap peak and post-compaction `SegmentHeap` overhead baseline (`anon - live`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HeapBaseline {
    #[default]
    Unprimed,
    LiveOnly {
        peak_live: u64,
    },
    Primed {
        peak_live: u64,
        baseline_overhead: u64,
    },
}

#[derive(Clone, Copy, Debug)]
struct SampleEval {
    next_baseline: HeapBaseline,
    live_drop: u64,
    excess_overhead: u64,
}

impl HeapBaseline {
    fn from_sample(live: Option<u64>, anon: Option<u64>) -> Self {
        match (live, anon) {
            (Some(live), Some(anon)) => Self::Primed {
                peak_live: live,
                baseline_overhead: anon.saturating_sub(live),
            },
            (Some(live), None) => Self::LiveOnly { peak_live: live },
            (None, _) => Self::Unprimed,
        }
    }

    fn evaluate(self, live: Option<u64>, anon: Option<u64>) -> SampleEval {
        let Some(live) = live else {
            return SampleEval {
                next_baseline: self,
                live_drop: 0,
                excess_overhead: 0,
            };
        };
        match self {
            Self::Unprimed => SampleEval {
                next_baseline: Self::from_sample(Some(live), anon),
                live_drop: 0,
                excess_overhead: 0,
            },
            Self::LiveOnly { peak_live } => {
                let next_peak = peak_live.max(live);
                let next_baseline = match anon {
                    Some(anon) => Self::Primed {
                        peak_live: next_peak,
                        baseline_overhead: anon.saturating_sub(live),
                    },
                    None => Self::LiveOnly {
                        peak_live: next_peak,
                    },
                };
                SampleEval {
                    next_baseline,
                    live_drop: peak_live.saturating_sub(live),
                    excess_overhead: 0,
                }
            }
            Self::Primed {
                peak_live,
                baseline_overhead,
            } => {
                let next_peak = peak_live.max(live);
                let (next_overhead, excess_overhead) = match anon {
                    Some(anon) => {
                        let overhead = anon.saturating_sub(live);
                        (
                            baseline_overhead.min(overhead),
                            overhead.saturating_sub(baseline_overhead),
                        )
                    }
                    None => (baseline_overhead, 0),
                };
                SampleEval {
                    next_baseline: Self::Primed {
                        peak_live: next_peak,
                        baseline_overhead: next_overhead,
                    },
                    live_drop: peak_live.saturating_sub(live),
                    excess_overhead,
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    /// Fresh process before the first sweep or rest compaction.
    #[default]
    Idle,
    /// Tracking peak live bytes and `SegmentHeap` overhead; compaction is eligible once
    /// `now >= compact_ready_at`, and lightweight front-end `HeapOptimizeResources` once
    /// `now >= optimize_ready_at`.
    Armed {
        baseline: HeapBaseline,
        compact_ready_at: Instant,
        optimize_ready_at: Instant,
    },
    /// A compaction trigger met its byte threshold and cooldown while user input was within the
    /// 2 s quiet window (or the shared single-flight heap worker was busy); re-evaluates on the
    /// next quiet sweep without waiting another 5-minute maintenance cycle.
    DeferredCompact {
        baseline: HeapBaseline,
        kind: SweepKind,
        optimize_ready_at: Instant,
    },
    /// Off-UI `HeapOptimizeResources + HeapCompact(GetProcessHeap(), 0)` worker is running.
    /// Carries the deferred trigger metadata so a busy/failed spawn retries on the next sweep.
    InFlight {
        baseline: HeapBaseline,
        kind: SweepKind,
        optimize_ready_at: Instant,
    },
}

#[derive(Clone, Copy, Debug)]
enum Event {
    Sweep {
        kind: SweepKind,
        now: Instant,
        input_quiet: bool,
        live: Option<u64>,
        anon: Option<u64>,
    },
    CompactFinished {
        finished_at: Instant,
        live: Option<u64>,
        anon: Option<u64>,
    },
    SpawnBusy,
    FullRest {
        now: Instant,
        live: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    None,
    /// Lightweight front-end `HeapOptimizeResources` pass (`crate::optimize_windows_heaps_bg`).
    Optimize,
    /// Full off-UI `HeapOptimizeResources` + `HeapCompact(GetProcessHeap(), 0)` compaction.
    Compact,
}

fn triggers_compact(kind: SweepKind, eval: SampleEval) -> bool {
    match kind {
        SweepKind::Maintenance => {
            eval.excess_overhead >= MAINTENANCE_OVERHEAD_BYTES
                || eval.live_drop >= MAINTENANCE_DROP_BYTES
        }
        SweepKind::Active => eval.live_drop >= ACTIVE_DROP_BYTES,
    }
}

fn sample_incomplete_for(
    kind: SweepKind,
    baseline: HeapBaseline,
    live: Option<u64>,
    anon: Option<u64>,
) -> bool {
    live.is_none()
        || (kind == SweepKind::Maintenance
            && matches!(baseline, HeapBaseline::Primed { .. })
            && anon.is_none())
}

fn step_optimize_or_arm(
    state: &mut State,
    baseline: HeapBaseline,
    compact_ready_at: Instant,
    optimize_ready_at: Instant,
    now: Instant,
    input_quiet: bool,
) -> Effect {
    if input_quiet && now >= optimize_ready_at {
        *state = State::Armed {
            baseline,
            compact_ready_at: compact_ready_at.max(now + OPTIMIZE_TO_COMPACT_GAP),
            optimize_ready_at: now + OPTIMIZE_COOLDOWN,
        };
        Effect::Optimize
    } else {
        *state = State::Armed {
            baseline,
            compact_ready_at,
            optimize_ready_at,
        };
        Effect::None
    }
}

fn step(state: &mut State, event: Event) -> Effect {
    match (*state, event) {
        (
            State::InFlight { .. },
            Event::CompactFinished {
                finished_at,
                live,
                anon,
            },
        ) => {
            *state = State::Armed {
                baseline: HeapBaseline::from_sample(live, anon),
                compact_ready_at: finished_at + COMPACT_COOLDOWN,
                optimize_ready_at: finished_at + COMPACT_COOLDOWN,
            };
            Effect::None
        }
        (
            State::InFlight {
                baseline,
                kind,
                optimize_ready_at,
            },
            Event::SpawnBusy,
        ) => {
            *state = State::DeferredCompact {
                baseline,
                kind,
                optimize_ready_at,
            };
            Effect::None
        }
        (State::InFlight { .. }, _) => Effect::None,
        (_, Event::CompactFinished { .. } | Event::SpawnBusy) => Effect::None,
        (_, Event::FullRest { now, live }) => {
            *state = State::Armed {
                baseline: HeapBaseline::from_sample(live, None),
                compact_ready_at: now + COMPACT_COOLDOWN,
                optimize_ready_at: now + COMPACT_COOLDOWN,
            };
            Effect::None
        }
        (
            State::Idle,
            Event::Sweep {
                kind,
                now,
                input_quiet,
                live,
                anon,
            },
        ) => {
            let baseline = HeapBaseline::from_sample(live, anon);
            if kind == SweepKind::Maintenance && input_quiet {
                *state = State::Armed {
                    baseline,
                    compact_ready_at: now + OPTIMIZE_TO_COMPACT_GAP,
                    optimize_ready_at: now + OPTIMIZE_COOLDOWN,
                };
                Effect::Optimize
            } else {
                *state = State::Armed {
                    baseline,
                    compact_ready_at: now,
                    optimize_ready_at: now + OPTIMIZE_FIRST_DELAY,
                };
                Effect::None
            }
        }
        (
            State::Armed {
                baseline,
                compact_ready_at,
                optimize_ready_at,
            },
            Event::Sweep {
                kind,
                now,
                input_quiet,
                live,
                anon,
            },
        ) => {
            let eval = baseline.evaluate(live, anon);
            if now >= compact_ready_at && triggers_compact(kind, eval) {
                if input_quiet {
                    *state = State::InFlight {
                        baseline: eval.next_baseline,
                        kind,
                        optimize_ready_at,
                    };
                    Effect::Compact
                } else {
                    *state = State::DeferredCompact {
                        baseline: eval.next_baseline,
                        kind,
                        optimize_ready_at,
                    };
                    Effect::None
                }
            } else {
                step_optimize_or_arm(
                    state,
                    eval.next_baseline,
                    compact_ready_at,
                    optimize_ready_at,
                    now,
                    input_quiet,
                )
            }
        }
        (
            State::DeferredCompact {
                baseline,
                kind: deferred_kind,
                optimize_ready_at,
            },
            Event::Sweep {
                kind,
                now,
                input_quiet,
                live,
                anon,
            },
        ) => {
            let eval = baseline.evaluate(live, anon);
            let effective_kind =
                if deferred_kind == SweepKind::Maintenance || kind == SweepKind::Maintenance {
                    SweepKind::Maintenance
                } else {
                    SweepKind::Active
                };
            if triggers_compact(effective_kind, eval) {
                if input_quiet {
                    *state = State::InFlight {
                        baseline: eval.next_baseline,
                        kind: effective_kind,
                        optimize_ready_at,
                    };
                    Effect::Compact
                } else {
                    *state = State::DeferredCompact {
                        baseline: eval.next_baseline,
                        kind: effective_kind,
                        optimize_ready_at,
                    };
                    Effect::None
                }
            } else if sample_incomplete_for(effective_kind, baseline, live, anon) {
                *state = State::DeferredCompact {
                    baseline: eval.next_baseline,
                    kind: effective_kind,
                    optimize_ready_at,
                };
                Effect::None
            } else {
                step_optimize_or_arm(
                    state,
                    eval.next_baseline,
                    now,
                    optimize_ready_at,
                    now,
                    input_quiet,
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CompactDone {
    finished_at: Instant,
    live: Option<u64>,
    anon: Option<u64>,
}

static COMPACT_DONE: Mutex<Option<CompactDone>> = Mutex::new(None);

thread_local! {
    static GATE: Cell<State> = const { Cell::new(State::Idle) };
    static INPUT_QUIET_STATE: Cell<InputQuiet> = const { Cell::new(InputQuiet::Quiet) };
}

fn take_compact_done() -> Option<CompactDone> {
    let mut slot = COMPACT_DONE.lock().unwrap_or_else(|e| e.into_inner());
    slot.take()
}

fn store_compact_done(done: CompactDone) {
    let mut slot = COMPACT_DONE.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(done);
}

fn sample_live_bytes() -> Option<u64> {
    procwatch::alloc::live_bytes().and_then(|b| u64::try_from(b).ok())
}

fn sample_anon_rss() -> Option<u64> {
    procwatch::memory_usage().anonymous_resident
}

fn step_gate(ev: Event) -> Effect {
    GATE.with(|c| {
        let mut s = c.get();
        let eff = step(&mut s, ev);
        c.set(s);
        eff
    })
}

fn drain_completed() {
    if let Some(done) = take_compact_done() {
        let _ = step_gate(Event::CompactFinished {
            finished_at: done.finished_at,
            live: done.live,
            anon: done.anon,
        });
    }
}

#[derive(Clone, Copy)]
enum CompactOutcome {
    Aborted,
    Sampled {
        live: Option<u64>,
        anon: Option<u64>,
    },
}

struct FinishGuard(CompactOutcome);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        let (live, anon) = match self.0 {
            CompactOutcome::Aborted => (None, None),
            CompactOutcome::Sampled { live, anon } => (live, anon),
        };
        store_compact_done(CompactDone {
            finished_at: rune::time::now(),
            live,
            anon,
        });
    }
}

fn spawn_compact_bg() {
    if !crate::compact_windows_heap_bg(move |compact_now| {
        let mut guard = FinishGuard(CompactOutcome::Aborted);
        compact_now();
        let live = sample_live_bytes();
        let anon = live.and_then(|_| sample_anon_rss());
        guard.0 = CompactOutcome::Sampled { live, anon };
    }) {
        let _ = step_gate(Event::SpawnBusy);
    }
}

pub(super) fn note_input_activity() {
    INPUT_QUIET_STATE.with(|c| {
        c.set(InputQuiet::Recent {
            at: rune::time::now(),
        })
    });
}

pub(super) fn on_sweep(kind: SweepKind, window_input_quiet: bool) {
    drain_completed();
    if matches!(GATE.with(Cell::get), State::InFlight { .. }) {
        return;
    }
    let now = rune::time::now();
    let input_quiet = window_input_quiet && INPUT_QUIET_STATE.with(|c| c.get().is_quiet_at(now));
    let live = sample_live_bytes();
    let anon = live.and_then(|_| sample_anon_rss());
    match step_gate(Event::Sweep {
        kind,
        now,
        input_quiet,
        live,
        anon,
    }) {
        Effect::None => {}
        Effect::Optimize => crate::optimize_windows_heaps_bg(),
        Effect::Compact => spawn_compact_bg(),
    }
}

/// Returns `true` when `App::on_rest` may run synchronous `purge_free_pages()` without contending
/// with an in-flight active compaction or violating the shared 90 s process-wide cooldown.
pub(super) fn can_rest_compact() -> bool {
    drain_completed();
    let now = rune::time::now();
    match GATE.with(Cell::get) {
        State::InFlight { .. } => false,
        State::Armed {
            compact_ready_at, ..
        } => now >= compact_ready_at,
        State::Idle | State::DeferredCompact { .. } => true,
    }
}

pub(super) fn on_full_rest() {
    drain_completed();
    INPUT_QUIET_STATE.with(|c| c.set(InputQuiet::Quiet));
    let _ = step_gate(Event::FullRest {
        now: rune::time::now(),
        live: sample_live_bytes(),
    });
}
