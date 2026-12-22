//! The process-wide elastic `session-pages` worker pool (native only): lane membership,
//! idle retirement and per-thread panic containment.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use rune::time::Instant;

use super::{Job, Lane, QueueState, Shared, SharedQueue, WorkerIo, now, pick_job_tier, read};

/// Stack reservation for each shared `session-pages` worker thread.
/// `1 MiB` in release halves per-thread virtual address space while keeping headroom for
/// `ureq` + `rustls`, `serde_json`, and image thumbnail decoding; debug keeps `2 MiB` for
/// unoptimized (`opt-level = 0`) frames.
#[cfg(debug_assertions)]
const WORKER_STACK_BYTES: usize = 2 * 1024 * 1024;
#[cfg(not(debug_assertions))]
const WORKER_STACK_BYTES: usize = 1024 * 1024;

const MAX_FG_WORKERS: usize = 2;
const MAX_BG_WORKERS: usize = 1;
/// Idle lifetime after which an unused page-fetch worker retires back to `0` OS threads.
const IDLE_EXIT_DELAY: Duration = Duration::from_secs(30);

/// Explicit state machine governing one elastic worker lane (`0..=max_workers`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WorkerPoolState { #[default] Dormant, Active { live: usize, idle: usize } }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPoolEvent { Demand(usize), SpawnFailed, Waiting, Awoke, Exited { has_work: bool } }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPoolEffect { None, Spawn(usize) }

fn step_lane_pool(state: &mut WorkerPoolState, max: usize, event: WorkerPoolEvent) -> WorkerPoolEffect {
    use WorkerPoolEvent as E;
    use WorkerPoolState as S;
    match (*state, event) {
        (S::Dormant, E::Demand(n)) if n > 0 => {
            let spawn = n.min(max);
            *state = S::Active { live: spawn, idle: 0 };
            WorkerPoolEffect::Spawn(spawn)
        }
        (S::Active { live, idle }, E::Demand(n)) => {
            let extra = n.saturating_sub(idle).min(max.saturating_sub(live));
            if extra > 0 { *state = S::Active { live: live + extra, idle }; WorkerPoolEffect::Spawn(extra) } else { WorkerPoolEffect::None }
        }
        (S::Active { live, idle }, E::SpawnFailed) if live > 1 => { *state = S::Active { live: live - 1, idle: idle.min(live - 1) }; WorkerPoolEffect::None }
        (S::Active { .. } | S::Dormant, E::SpawnFailed) => { *state = S::Dormant; WorkerPoolEffect::None }
        (S::Active { live, idle }, E::Waiting) => { *state = S::Active { live, idle: (idle + 1).min(live) }; WorkerPoolEffect::None }
        (S::Active { live, idle }, E::Awoke) => { *state = S::Active { live, idle: idle.saturating_sub(1) }; WorkerPoolEffect::None }
        (S::Active { live, .. }, E::Exited { has_work: true }) if live <= 1 => { *state = S::Active { live: 1, idle: 0 }; WorkerPoolEffect::Spawn(1) }
        (S::Active { live, .. }, E::Exited { .. }) if live <= 1 => { *state = S::Dormant; WorkerPoolEffect::None }
        (S::Active { live, idle }, E::Exited { .. }) => { *state = S::Active { live: live - 1, idle: idle.min(live - 1) }; WorkerPoolEffect::None }
        _ => WorkerPoolEffect::None,
    }
}

struct PoolEntry { id: u64, shared: Weak<SharedQueue>, io: WorkerIo, in_flight_fg: usize }

#[derive(Default)]
struct PoolState { next_id: u64, entries: Vec<PoolEntry>, cursor_fg: usize, cursor_bg: usize, fg_pool: WorkerPoolState, bg_pool: WorkerPoolState, next_worker_id: u64 }

impl PoolState {
    fn lane_mut(&mut self, foreground: bool) -> (&mut WorkerPoolState, usize) {
        if foreground { (&mut self.fg_pool, MAX_FG_WORKERS) } else { (&mut self.bg_pool, MAX_BG_WORKERS) }
    }

    fn alloc_worker_id(&mut self) -> u64 {
        let id = self.next_worker_id;
        self.next_worker_id = self.next_worker_id.wrapping_add(1);
        id
    }
}

struct SharedPool { state: Mutex<PoolState>, cv: Condvar }

static SHARED_POOL: OnceLock<SharedPool> = OnceLock::new();

fn global() -> &'static SharedPool {
    SHARED_POOL.get_or_init(|| SharedPool { state: Mutex::new(PoolState::default()), cv: Condvar::new() })
}

/// Counts queued jobs (ready OR delayed backoff) for `foreground`'s lane across live entries.
fn lane_demand(entries: &[PoolEntry], foreground: bool, cap: usize) -> usize {
    let multi = foreground && entries.len() > 1;
    let mut total = 0usize;
    for entry in entries {
        if multi && entry.in_flight_fg > 0 { continue; }
        let Some(shared) = entry.shared.upgrade() else { continue };
        let guard = shared.lock();
        let QueueState::Running(inner) = &*guard else { continue };
        let count = inner.jobs.iter().filter(|j| (j.lane == Lane::Foreground) == foreground).count();
        total = total.saturating_add(if multi { count.min(1) } else { count });
        if total >= cap { return cap; }
    }
    total
}

fn reserve_lane_spawns(state: &mut PoolState, foreground: bool, out: &mut Vec<(u64, bool)>) {
    let cap = if foreground { MAX_FG_WORKERS } else { MAX_BG_WORKERS };
    let needed = lane_demand(&state.entries, foreground, cap);
    let (lane, max_workers) = state.lane_mut(foreground);
    if let WorkerPoolEffect::Spawn(n) = step_lane_pool(lane, max_workers, WorkerPoolEvent::Demand(needed)) {
        for _ in 0..n {
            out.push((state.alloc_worker_id(), foreground));
        }
    }
}

fn launch_workers(spawns: Vec<(u64, bool)>) {
    let mut schedule_retry = false;
    for (id, foreground) in spawns {
        let name = if foreground { format!("session-open-{id}") } else { format!("session-prefetch-{id}") };
        if let Err(e) = std::thread::Builder::new()
            .name(name.clone())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || worker_loop(foreground))
        {
            eprintln!("opencode-rune: couldn't spawn {name} thread: {e}");
            let pool = global();
            let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            let (lane, max_workers) = state.lane_mut(foreground);
            let _ = step_lane_pool(lane, max_workers, WorkerPoolEvent::SpawnFailed);
            let dormant = *lane == WorkerPoolState::Dormant;
            if dormant && lane_demand(&state.entries, foreground, 1) > 0 {
                schedule_retry = true;
            }
            pool.cv.notify_all();
        }
    }
    if schedule_retry
        && let Err(err) = rune::task::spawn_after(
            "session-pages-retry",
            Duration::from_millis(250),
            notify,
        )
    {
        eprintln!("opencode-rune: couldn't schedule session-pages worker retry: {err}");
    }
}

/// Registers a `Pages` instance with the process-wide shared elastic worker pool (0 idle threads).
pub(super) fn register(shared: Weak<SharedQueue>, io: WorkerIo) -> u64 {
    let pool = global();
    let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
    state.next_id = state.next_id.wrapping_add(1).max(1);
    let id = state.next_id;
    state.entries.push(PoolEntry { id, shared, io, in_flight_fg: 0 });
    id
}

/// Removes a dropped `Pages` instance from the pool immediately and drops its `Fetch`,
/// `Sender`, `Waker`, and `ImageCache` handles outside the global pool lock.
pub(super) fn unregister(id: u64) {
    let Some(pool) = SHARED_POOL.get() else { return };
    let mut removed = Vec::new();
    let mut spawns = Vec::new();
    {
        let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut i = 0;
        while i < state.entries.len() {
            if state.entries[i].id == id { removed.push(state.entries.swap_remove(i)); } else { i += 1; }
        }
        if !removed.is_empty() && state.entries.len() == 1 {
            reserve_lane_spawns(&mut state, true, &mut spawns);
            pool.cv.notify_all();
        }
    }
    drop(removed);
    launch_workers(spawns);
}

/// Wakes idle workers and spawns elastic lane workers up to capacity when queued work exists
/// (caller must not hold `QueueState`'s lock).
pub(super) fn notify() {
    let Some(pool) = SHARED_POOL.get() else { return };
    let mut spawns = Vec::new();
    {
        let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        reserve_lane_spawns(&mut state, true, &mut spawns);
        reserve_lane_spawns(&mut state, false, &mut spawns);
        pool.cv.notify_all();
    }
    launch_workers(spawns);
}

struct FgFlightGuard { id: u64 }

impl Drop for FgFlightGuard {
    fn drop(&mut self) {
        let Some(pool) = SHARED_POOL.get() else { return };
        let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = state.entries.iter_mut().find(|e| e.id == self.id) {
            entry.in_flight_fg = entry.in_flight_fg.saturating_sub(1);
        }
        pool.cv.notify_all();
    }
}

struct WorkerGuard { foreground: bool, armed: bool }

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.armed { return; }
        let Some(pool) = SHARED_POOL.get() else { return };
        let spawn = {
            let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            let has_work = lane_demand(&state.entries, self.foreground, 1) > 0;
            let (lane, max_workers) = state.lane_mut(self.foreground);
            match step_lane_pool(lane, max_workers, WorkerPoolEvent::Exited { has_work }) {
                WorkerPoolEffect::Spawn(_) => Some((state.alloc_worker_id(), self.foreground)),
                WorkerPoolEffect::None => None,
            }
        };
        if let Some(s) = spawn { launch_workers(vec![s]); }
    }
}

struct Picked { shared: Shared, io: WorkerIo, job: Job, _fg_guard: Option<FgFlightGuard> }
enum NextWork { Ready(Picked), Delayed(Instant), Empty }

/// Heap-collection and 30 s idle-retirement phase of a shared worker before parking.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerPhase { Clean { exit_at: Instant }, NeedsCollect }
enum WorkerEvent { CompletedJob, Collected(Instant) }

impl WorkerPhase {
    fn step(&mut self, event: WorkerEvent) {
        *self = match event {
            WorkerEvent::CompletedJob => Self::NeedsCollect,
            WorkerEvent::Collected(at) => Self::Clean { exit_at: at + IDLE_EXIT_DELAY },
        };
    }
}

fn take_from_entry(entry: &PoolEntry, foreground: bool, tier: u8, at: Instant) -> Result<Option<(Shared, Job)>, ()> {
    let Some(shared) = entry.shared.upgrade() else { return Err(()) };
    let mut guard = shared.lock_mut();
    let QueueState::Running(inner) = &mut *guard else { return Err(()) };
    let Some(i) = pick_job_tier(inner, foreground, tier, at) else { return Ok(None) };
    let Some(job) = inner.jobs.remove(i) else { return Ok(None) };
    inner.active.insert(job.active_key());
    drop(guard);
    Ok(Some((shared, job)))
}

fn earliest_delay(entry: &PoolEntry, foreground: bool, at: Instant) -> Result<Option<Instant>, ()> {
    let Some(shared) = entry.shared.upgrade() else { return Err(()) };
    let guard = shared.lock();
    let QueueState::Running(inner) = &*guard else { return Err(()) };
    Ok(inner.jobs.iter().filter(|j| (j.lane == Lane::Foreground) == foreground).filter_map(|j| j.retry.next_delay(at)).min())
}

fn drain_dead(entries: &mut Vec<PoolEntry>, check_stopped: bool) -> Vec<PoolEntry> {
    let mut dead = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let alive = if check_stopped {
            entries[i].shared.upgrade().is_some_and(|s| {
                let g = s.lock();
                matches!(&*g, QueueState::Running(_))
            })
        } else {
            entries[i].shared.strong_count() > 0
        };
        if alive { i += 1; } else { dead.push(entries.swap_remove(i)); }
    }
    dead
}

/// Picks the highest-priority ready job across live `Pages` instances with round-robin
/// fairness. When multiple servers are registered, caps foreground concurrency at 1 worker
/// per server (`in_flight_fg == 0`) so a slow remote server cannot starve healthy servers.
/// Returns any dead `PoolEntry` values to be dropped outside the global pool lock.
fn take_next(state: &mut PoolState, foreground: bool, at: Instant) -> (NextWork, Vec<PoolEntry>) {
    let mut dead = drain_dead(&mut state.entries, false);
    let len = state.entries.len();
    if len == 0 { return (NextWork::Empty, dead); }
    let start = if foreground { state.cursor_fg } else { state.cursor_bg } % len;
    let tiers: u8 = if foreground { 2 } else { 5 };
    // Multi-server foreground caps at 1 in-flight foreground fetch per server; single-server
    // prefers idle first and falls through so both foreground lanes can serve rapid tab switches.
    let idle_passes: &[bool] = match (foreground, len > 1) {
        (true, true) => &[true],
        (true, false) => &[true, false],
        (false, _) => &[false],
    };
    let mut saw_dead = false;
    for &idle_only in idle_passes {
        for tier in 0..tiers {
            for offset in 0..len {
                let idx = (start + offset) % len;
                if idle_only && state.entries[idx].in_flight_fg > 0 { continue; }
                match take_from_entry(&state.entries[idx], foreground, tier, at) {
                    Ok(Some((shared, job))) => {
                        let (id, io) = (state.entries[idx].id, state.entries[idx].io.clone());
                        let fg_guard = if foreground {
                            state.entries[idx].in_flight_fg = state.entries[idx].in_flight_fg.saturating_add(1);
                            Some(FgFlightGuard { id })
                        } else {
                            None
                        };
                        let next_cursor = (idx + 1) % len;
                        if foreground { state.cursor_fg = next_cursor; } else { state.cursor_bg = next_cursor; }
                        return (NextWork::Ready(Picked { shared, io, job, _fg_guard: fg_guard }), dead);
                    }
                    Ok(None) => {}
                    Err(()) => saw_dead = true,
                }
            }
        }
    }
    let mut earliest: Option<Instant> = None;
    for entry in &state.entries {
        if foreground && len > 1 && entry.in_flight_fg > 0 { continue; }
        match earliest_delay(entry, foreground, at) {
            Ok(Some(ts)) => earliest = Some(earliest.map_or(ts, |cur| cur.min(ts))),
            Ok(None) => {}
            Err(()) => saw_dead = true,
        }
    }
    if saw_dead { dead.extend(drain_dead(&mut state.entries, true)); }
    (earliest.map_or(NextWork::Empty, NextWork::Delayed), dead)
}

fn worker_loop(foreground: bool) {
    procwatch::alloc::tag_thread("desktop.pages");
    let pool = global();
    let mut exit_guard = WorkerGuard { foreground, armed: true };
    let mut phase = WorkerPhase::Clean { exit_at: now() + IDLE_EXIT_DELAY };
    loop {
        let picked = {
            let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                let at = now();
                let (work, dead) = take_next(&mut state, foreground, at);
                let wait_until = match work {
                    NextWork::Ready(picked) => { drop(state); drop(dead); break picked; }
                    NextWork::Delayed(wake_at) => Some(wake_at),
                    NextWork::Empty => None,
                };
                if !dead.is_empty() || phase == WorkerPhase::NeedsCollect {
                    drop(state);
                    drop(dead);
                    if phase == WorkerPhase::NeedsCollect {
                        opencode_kit::model::release_tls_zstd_contexts();
                        crate::collect_thread_heap();
                        phase.step(WorkerEvent::Collected(now()));
                    }
                    state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
                    continue;
                }
                // Never retire while a `NextWork::Delayed(wake_at)` backoff retry is pending;
                // retire cleanly once `Empty` persists past `IDLE_EXIT_DELAY`.
                let wait = match wait_until {
                    Some(wake_at) => {
                        let rem = wake_at.saturating_duration_since(at);
                        if rem.is_zero() { continue; }
                        rem
                    }
                    None => match phase {
                        WorkerPhase::Clean { exit_at } => match exit_at.checked_duration_since(at) {
                            Some(rem) if !rem.is_zero() => rem,
                            _ => {
                                let (lane, max_workers) = state.lane_mut(foreground);
                                let _ = step_lane_pool(lane, max_workers, WorkerPoolEvent::Exited { has_work: false });
                                exit_guard.armed = false;
                                drop(state);
                                crate::collect_thread_heap();
                                return;
                            }
                        },
                        WorkerPhase::NeedsCollect => continue,
                    },
                };
                let (lane, max_workers) = state.lane_mut(foreground);
                let _ = step_lane_pool(lane, max_workers, WorkerPoolEvent::Waiting);
                state = pool.cv.wait_timeout(state, wait).unwrap_or_else(PoisonError::into_inner).0;
                let (lane, max_workers) = state.lane_mut(foreground);
                let _ = step_lane_pool(lane, max_workers, WorkerPoolEvent::Awoke);
            }
        };
        let (fetch, out, wake, images) = picked.io;
        let (shared, job) = (picked.shared, picked.job);
        let active_key = job.active_key();
        // Catch panics per job so a fault in one server fetch never kills a shared pool thread.
        let run = catch_unwind(AssertUnwindSafe(|| {
            let _ = opencode_kit::async_task::block_on_fast(read(&shared, &fetch, &out, &wake, &images, foreground, job));
        }));
        if run.is_err() {
            eprintln!("opencode-rune: session-pages worker caught panic in page fetch");
            let mut guard = shared.lock_mut();
            if let QueueState::Running(inner) = &mut *guard { inner.active.remove(&active_key); }
        }
        drop(picked._fg_guard);
        phase.step(WorkerEvent::CompletedJob);
    }
}
