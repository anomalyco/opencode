//! Process-wide (UI-thread) explicit state machine pacing off-UI Windows `SegmentHeap`
//! front-end optimization (`HeapOptimizeResources`) and backend compaction
//! (`HeapOptimizeResources` + `HeapCompact(GetProcessHeap(), 0)`).
//!
//! Mirrors `linux_purge.rs`'s baseline/overhead/sharp-drop design:
//! - Samples `live = procwatch::alloc::live_bytes()` and (only when `live` is present) both
//!   `anon = usage.anonymous_resident` (`PrivateWorkingSetSize`) and
//!   `private_commit = usage.private_commit` (`PrivateUsage`) from a single
//!   `procwatch::memory_usage()` (`K32GetProcessMemoryInfo`) call on `Active` (30 s) and
//!   `Maintenance` (5 min) sweeps.
//! - Anchors `anon_overhead` (`anon.saturating_sub(live)`) and `commit_overhead`
//!   (`private_commit.saturating_sub(live)`) on the first sampled sweep or immediately after an
//!   off-UI compaction completes, clamping both downward whenever overhead shrinks naturally so
//!   static WDDM driver/VRAM mappings never pin working-set or commit triggers.
//! - Triggers off-UI `HeapOptimizeResources + HeapCompact(GetProcessHeap(), 0)` on the
//!   `"win-heap-compact"` worker strictly when no compaction is in-flight, the shared process-wide
//!   90 s cooldown has elapsed (enforced across active sweeps, maintenance sweeps, and
//!   `App::on_rest`), user input has been quiet for `>= 2.0 s`, and either:
//!   - `Maintenance`: `(anon - live) - anon_overhead >= 8 MiB`,
//!     `(private_commit - live) - commit_overhead >= 48 MiB`, or `peak_live - live >= 4 MiB`,
//!   - `Active`: `peak_live - live >= 16 MiB`, `(anon - live) - anon_overhead > 24 MiB`, or
//!     `(private_commit - live) - commit_overhead >= 48 MiB`.
//! - Runs one post-boot `HeapOptimizeResources` + `HeapCompact(GetProcessHeap(), 0)` pass 15 s
//!   after launch ready (when input is quiet and no full rest/compaction has run yet) so startup
//!   allocation spikes settle and `HeapBaseline` anchors low.
//! - Uses only `HeapOptimizeResources` and `HeapCompact(GetProcessHeap(), 0)` (never enumerates
//!   foreign private heaps via `GetProcessHeaps` and never calls `EmptyWorkingSet` or
//!   `SetProcessWorkingSetSizeEx`).

use std::cell::Cell;
use std::sync::Mutex;
use std::time::Duration;

use rune::time::Instant;

use crate::shell::perf::process::MaintenanceReclaimKind;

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
/// Cooldown coalescing burst view/tab close events into one off-UI `HeapOptimizeResources` pass.
const VIEW_CLOSE_OPTIMIZE_COOLDOWN: Duration = Duration::from_secs(2);

/// Delay after launch ready before the one-shot post-boot `SegmentHeap` optimize + default-heap
/// compact baseline pass runs.
const POST_BOOT_DELAY: Duration = Duration::from_secs(15);

/// Excess `SegmentHeap` working-set overhead (`anon - live`) above baseline triggering `Maintenance` compaction.
const MAINTENANCE_OVERHEAD_BYTES: u64 = 8 * 1024 * 1024;
/// Live-heap drop from `peak_live` triggering `Maintenance` compaction.
const MAINTENANCE_DROP_BYTES: u64 = 4 * 1024 * 1024;
/// Excess `SegmentHeap` working-set overhead (`anon - live`) above baseline triggering `Active` (30 s) compaction.
const ACTIVE_OVERHEAD_BYTES: u64 = 24 * 1024 * 1024;
/// Sharp live-heap drop from `peak_live` triggering immediate `Active` (30 s) compaction.
const ACTIVE_DROP_BYTES: u64 = 16 * 1024 * 1024;
/// Excess `PrivateUsage` commit slack (`private_commit - live`) above post-compaction baseline
/// triggering `Active` or `Maintenance` compaction.
const COMMIT_OVERHEAD_BYTES: u64 = 48 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SweepKind {
    Active,
    Maintenance,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct OsSample {
    anon: Option<u64>,
    private_commit: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InputQuiet { #[default] Quiet, Recent { at: Instant } }

impl InputQuiet {
    fn is_quiet_at(self, now: Instant) -> bool {
        !matches!(self, Self::Recent { at } if now.saturating_duration_since(at) < INPUT_QUIET)
    }
}

/// Tracked live-heap peak and post-compaction `SegmentHeap` working-set (`anon - live`) and
/// private-commit (`private_commit - live`) baselines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HeapBaseline {
    #[default]
    Unprimed,
    LiveOnly { peak_live: u64 },
    AnonOnly { peak_live: u64, anon_overhead: u64 },
    CommitOnly { peak_live: u64, commit_overhead: u64 },
    Primed { peak_live: u64, anon_overhead: u64, commit_overhead: u64 },
}

#[derive(Clone, Copy, Debug)]
struct SampleEval {
    next_baseline: HeapBaseline,
    live_drop: u64,
    excess_anon: u64,
    excess_commit: u64,
}

fn eval_metric(prev: Option<u64>, live: u64, sample: Option<u64>) -> (Option<u64>, u64) {
    match (prev, sample) {
        (Some(base), Some(cur)) => {
            let overhead = cur.saturating_sub(live);
            (Some(base.min(overhead)), overhead.saturating_sub(base))
        }
        (Some(base), None) => (Some(base), 0),
        (None, Some(cur)) => (Some(cur.saturating_sub(live)), 0),
        (None, None) => (None, 0),
    }
}

impl HeapBaseline {
    fn pack(peak_live: u64, anon: Option<u64>, commit: Option<u64>) -> Self {
        match (anon, commit) {
            (Some(anon_overhead), Some(commit_overhead)) => Self::Primed {
                peak_live,
                anon_overhead,
                commit_overhead,
            },
            (Some(anon_overhead), None) => Self::AnonOnly {
                peak_live,
                anon_overhead,
            },
            (None, Some(commit_overhead)) => Self::CommitOnly {
                peak_live,
                commit_overhead,
            },
            (None, None) => Self::LiveOnly { peak_live },
        }
    }

    fn from_sample(live: Option<u64>, os: OsSample) -> Self {
        let Some(live) = live else {
            return Self::Unprimed;
        };
        Self::pack(
            live,
            os.anon.map(|a| a.saturating_sub(live)),
            os.private_commit.map(|c| c.saturating_sub(live)),
        )
    }

    fn has_anon(self) -> bool {
        matches!(self, Self::AnonOnly { .. } | Self::Primed { .. })
    }

    fn has_commit(self) -> bool {
        matches!(self, Self::CommitOnly { .. } | Self::Primed { .. })
    }

    fn evaluate(self, live: Option<u64>, os: OsSample) -> SampleEval {
        let Some(live) = live else {
            return SampleEval {
                next_baseline: self,
                live_drop: 0,
                excess_anon: 0,
                excess_commit: 0,
            };
        };
        let (peak_live, prev_anon, prev_commit) = match self {
            Self::Unprimed => {
                return SampleEval {
                    next_baseline: Self::from_sample(Some(live), os),
                    live_drop: 0,
                    excess_anon: 0,
                    excess_commit: 0,
                };
            }
            Self::LiveOnly { peak_live } => (peak_live, None, None),
            Self::AnonOnly {
                peak_live,
                anon_overhead,
            } => (peak_live, Some(anon_overhead), None),
            Self::CommitOnly {
                peak_live,
                commit_overhead,
            } => (peak_live, None, Some(commit_overhead)),
            Self::Primed {
                peak_live,
                anon_overhead,
                commit_overhead,
            } => (peak_live, Some(anon_overhead), Some(commit_overhead)),
        };
        let next_peak = peak_live.max(live);
        let (next_anon, excess_anon) = eval_metric(prev_anon, live, os.anon);
        let (next_commit, excess_commit) = eval_metric(prev_commit, live, os.private_commit);
        SampleEval {
            next_baseline: Self::pack(next_peak, next_anon, next_commit),
            live_drop: peak_live.saturating_sub(live),
            excess_anon,
            excess_commit,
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
        os: OsSample,
    },
    CompactFinished {
        finished_at: Instant,
        live: Option<u64>,
        os: OsSample,
    },
    SpawnBusy,
    PostBoot {
        now: Instant,
        live: Option<u64>,
        os: OsSample,
    },
    FullRest {
        now: Instant,
        live: Option<u64>,
    },
    ViewClosed {
        now: Instant,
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

/// Explicit state machine scheduling the one-shot post-boot Windows `SegmentHeap` baseline pass
/// 15 s after launch ready. Stays `Scheduled` until a compaction worker actually acquires the
/// single-flight guard (or full rest compacts earlier) so a busy/failed spawn retries cleanly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PostBootState { #[default] WaitingReady, Scheduled { due: Instant }, Done }

#[derive(Clone, Copy, Debug)]
enum PostBootEvent {
    Poll { ready: bool, now: Instant, input_quiet: bool, gate_busy: bool },
    Spawned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostBootEffect { None, TryCompact }

fn step_post_boot(state: &mut PostBootState, event: PostBootEvent) -> PostBootEffect {
    match (*state, event) {
        (_, PostBootEvent::Spawned) => { *state = PostBootState::Done; PostBootEffect::None }
        (PostBootState::WaitingReady, PostBootEvent::Poll { ready: true, now, .. }) => {
            *state = PostBootState::Scheduled { due: now + POST_BOOT_DELAY };
            PostBootEffect::None
        }
        (PostBootState::Scheduled { due }, PostBootEvent::Poll { now, input_quiet: true, gate_busy: false, .. })
            if now >= due =>
        {
            PostBootEffect::TryCompact
        }
        _ => PostBootEffect::None,
    }
}

fn triggers_compact(kind: SweepKind, eval: SampleEval) -> bool {
    match kind {
        SweepKind::Maintenance => {
            eval.excess_anon >= MAINTENANCE_OVERHEAD_BYTES
                || eval.excess_commit >= COMMIT_OVERHEAD_BYTES
                || eval.live_drop >= MAINTENANCE_DROP_BYTES
        }
        SweepKind::Active => {
            eval.live_drop >= ACTIVE_DROP_BYTES
                || eval.excess_anon > ACTIVE_OVERHEAD_BYTES
                || eval.excess_commit >= COMMIT_OVERHEAD_BYTES
        }
    }
}

fn sample_incomplete_for(baseline: HeapBaseline, live: Option<u64>, os: OsSample) -> bool {
    live.is_none()
        || (baseline.has_anon() && os.anon.is_none())
        || (baseline.has_commit() && os.private_commit.is_none())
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
                os,
            },
        ) => {
            *state = State::Armed {
                baseline: HeapBaseline::from_sample(live, os),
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
        (_, Event::PostBoot { now, live, os }) => {
            *state = State::InFlight {
                baseline: HeapBaseline::from_sample(live, os),
                kind: SweepKind::Maintenance,
                optimize_ready_at: now + COMPACT_COOLDOWN,
            };
            Effect::Compact
        }
        (_, Event::FullRest { now, live }) => {
            *state = State::Armed {
                baseline: HeapBaseline::from_sample(live, OsSample::default()),
                compact_ready_at: now + COMPACT_COOLDOWN,
                optimize_ready_at: now + COMPACT_COOLDOWN,
            };
            Effect::None
        }
        (State::Idle, Event::ViewClosed { now }) => {
            *state = State::Armed {
                baseline: HeapBaseline::Unprimed,
                compact_ready_at: now + OPTIMIZE_TO_COMPACT_GAP,
                optimize_ready_at: now + OPTIMIZE_FIRST_DELAY,
            };
            Effect::Optimize
        }
        (
            State::Armed {
                baseline,
                compact_ready_at,
                optimize_ready_at,
            },
            Event::ViewClosed { now },
        ) => {
            *state = State::Armed {
                baseline,
                compact_ready_at: compact_ready_at.max(now + OPTIMIZE_TO_COMPACT_GAP),
                optimize_ready_at,
            };
            Effect::Optimize
        }
        (
            State::DeferredCompact {
                baseline,
                kind,
                optimize_ready_at,
            },
            Event::ViewClosed { .. },
        ) => {
            *state = State::DeferredCompact {
                baseline,
                kind,
                optimize_ready_at,
            };
            Effect::Optimize
        }
        (
            State::Idle,
            Event::Sweep {
                kind,
                now,
                input_quiet,
                live,
                os,
            },
        ) => {
            let baseline = HeapBaseline::from_sample(live, os);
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
                os,
            },
        ) => {
            let eval = baseline.evaluate(live, os);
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
                os,
            },
        ) => {
            let eval = baseline.evaluate(live, os);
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
            } else if sample_incomplete_for(baseline, live, os) {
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
    os: OsSample,
}

static COMPACT_DONE: Mutex<Option<CompactDone>> = Mutex::new(None);

thread_local! {
    static GATE: Cell<State> = const { Cell::new(State::Idle) };
    static POST_BOOT: Cell<PostBootState> = const { Cell::new(PostBootState::WaitingReady) };
    static INPUT_QUIET_STATE: Cell<InputQuiet> = const { Cell::new(InputQuiet::Quiet) };
    static VIEW_CLOSE_READY_AT: Cell<Option<Instant>> = const { Cell::new(None) };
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

/// Reads `anonymous_resident` (`PrivateWorkingSetSize`) and `private_commit` (`PrivateUsage`) in
/// one `K32GetProcessMemoryInfo` call with zero heap allocations.
fn sample_os_memory() -> OsSample {
    let usage = procwatch::memory_usage();
    OsSample {
        anon: usage.anonymous_resident,
        private_commit: usage.private_commit,
    }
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
            os: done.os,
        });
    }
}

#[derive(Clone, Copy)]
enum CompactOutcome {
    Aborted,
    Sampled {
        live: Option<u64>,
        os: OsSample,
    },
}

struct FinishGuard(CompactOutcome);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        let finished_at = rune::time::now();
        let (live, os) = match self.0 {
            CompactOutcome::Aborted => (None, OsSample::default()),
            CompactOutcome::Sampled { live, os } => (live, os),
        };
        store_compact_done(CompactDone { finished_at, live, os });
        crate::shell::perf::process::note_compact_finished(finished_at);
    }
}

fn mark_post_boot_done() {
    POST_BOOT.with(|c| {
        let mut s = c.get();
        let _ = step_post_boot(&mut s, PostBootEvent::Spawned);
        c.set(s);
    });
}

fn spawn_compact_bg(now: Instant, kind: MaintenanceReclaimKind) -> bool {
    crate::shell::perf::process::note_compact_started(now, kind);
    if !crate::compact_windows_heap_bg(move |compact_now| {
        let mut guard = FinishGuard(CompactOutcome::Aborted);
        compact_now();
        let live = sample_live_bytes();
        let os = live.map(|_| sample_os_memory()).unwrap_or_default();
        guard.0 = CompactOutcome::Sampled { live, os };
    }) {
        crate::shell::perf::process::note_compact_cancelled();
        let _ = step_gate(Event::SpawnBusy);
        return false;
    }
    true
}

pub(super) fn note_input_activity() {
    INPUT_QUIET_STATE.with(|c| {
        c.set(InputQuiet::Recent {
            at: rune::time::now(),
        })
    });
}

/// Passive poll hook driving the one-shot post-boot `SegmentHeap` optimize + default-heap compact
/// baseline 15 s after launch ready (1 ns TLS fast-path no-op once spawned).
pub(super) fn poll_post_boot(launch_ready: bool, window_input_quiet: bool) {
    if POST_BOOT.with(Cell::get) == PostBootState::Done {
        return;
    }
    drain_completed();
    let now = rune::time::now();
    let input_quiet = window_input_quiet && INPUT_QUIET_STATE.with(|c| c.get().is_quiet_at(now));
    let gate_busy = matches!(GATE.with(Cell::get), State::InFlight { .. });
    let eff = POST_BOOT.with(|c| {
        let mut s = c.get();
        let e = step_post_boot(&mut s, PostBootEvent::Poll { ready: launch_ready, now, input_quiet, gate_busy });
        c.set(s);
        e
    });
    if eff == PostBootEffect::TryCompact {
        let live = sample_live_bytes();
        let os = live.map(|_| sample_os_memory()).unwrap_or_default();
        if step_gate(Event::PostBoot { now, live, os }) == Effect::Compact
            && spawn_compact_bg(now, MaintenanceReclaimKind::WinPostBootCompact)
        {
            mark_post_boot_done();
        }
    }
}

pub(super) fn on_sweep(kind: SweepKind, window_input_quiet: bool) {
    drain_completed();
    if matches!(GATE.with(Cell::get), State::InFlight { .. }) {
        return;
    }
    let now = rune::time::now();
    let input_quiet = window_input_quiet && INPUT_QUIET_STATE.with(|c| c.get().is_quiet_at(now));
    let live = sample_live_bytes();
    let os = live.map(|_| sample_os_memory()).unwrap_or_default();
    match step_gate(Event::Sweep {
        kind,
        now,
        input_quiet,
        live,
        os,
    }) {
        Effect::None => {}
        Effect::Optimize => crate::optimize_windows_heaps_bg(),
        Effect::Compact => {
            let reclaim_kind = match kind {
                SweepKind::Maintenance => MaintenanceReclaimKind::MaintenanceSweep,
                SweepKind::Active => MaintenanceReclaimKind::WinHeapCompact,
            };
            if spawn_compact_bg(now, reclaim_kind) {
                mark_post_boot_done();
            }
        }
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

/// Schedules one guarded off-UI `HeapOptimizeResources` pass on explicit heavy view/tab close,
/// coalesced across burst closes and skipped whenever a Windows heap worker is already in flight.
pub(super) fn on_view_closed() {
    drain_completed();
    if matches!(GATE.with(Cell::get), State::InFlight { .. }) {
        return;
    }
    let now = rune::time::now();
    if !VIEW_CLOSE_READY_AT.with(|c| c.get().is_none_or(|due| now >= due)) {
        return;
    }
    if step_gate(Event::ViewClosed { now }) == Effect::Optimize {
        VIEW_CLOSE_READY_AT.with(|c| c.set(Some(now + VIEW_CLOSE_OPTIMIZE_COOLDOWN)));
        crate::optimize_windows_heaps_bg();
    }
}

pub(super) fn on_full_rest() {
    drain_completed();
    mark_post_boot_done();
    INPUT_QUIET_STATE.with(|c| c.set(InputQuiet::Quiet));
    let _ = step_gate(Event::FullRest {
        now: rune::time::now(),
        live: sample_live_bytes(),
    });
}
