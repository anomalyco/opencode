//! Fair, bounded elastic background worker pool for host-side `EngineMsg::PreviewFetch` streaming
//! (`notes/review-rd281.md` PR 2 Blocker #3 & 2nd read #3):
//! - Elastic `0..=FETCH_WORKERS` (`8`) worker threads retiring after `IDLE_EXIT_DELAY` (30 s) back
//!   to zero OS threads at rest, with `FETCH_QUEUE_CAP = 64` global queued tasks.
//! - Per-tab active worker cap `MAX_ACTIVE_PER_TAB = 3` (`< FETCH_WORKERS`) and per-server active
//!   worker cap `MAX_ACTIVE_PER_SERVER = 4` (`< FETCH_WORKERS`), plus `MAX_QUEUED_PER_TAB = 16`
//!   so neither a single hostile tab nor a stalling server can ever starve other preview tabs or
//!   servers, while multi-asset pages load all their subresources cleanly without spurious 429s.
//! - `revoke_tab(tab_id)` immediately purges queued tasks for closed/revoked tabs, and
//!   `std::panic::catch_unwind` isolation ensures a panic never kills a worker or leaks a permit.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use opencode_kit::client::PreviewAbort;
use rune::time::Instant;
use rustc_hash::FxHashMap;

const FETCH_WORKERS: usize = 8;
const FETCH_QUEUE_CAP: usize = 64;
const MAX_ACTIVE_PER_TAB: usize = 3;
const MAX_ACTIVE_PER_SERVER: usize = 4;
const MAX_QUEUED_PER_TAB: usize = 16;

/// Stack reservation for each `preview-fetch` worker thread (`1 MiB` in release; `2 MiB` in debug
/// for unoptimized frames).
#[cfg(debug_assertions)]
const WORKER_STACK_BYTES: usize = 2 * 1024 * 1024;
#[cfg(not(debug_assertions))]
const WORKER_STACK_BYTES: usize = 1024 * 1024;

/// Idle grace period before a `preview-fetch` worker drains its thread-local mimalloc heap.
const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
/// Minimum interval between consecutive `rune::task::idle()` runs per `preview-fetch` worker.
const IDLE_COLLECT_MIN_GAP: Duration = Duration::from_secs(30);
/// Idle lifetime after which an unused `preview-fetch` worker thread exits back to `0` threads.
const IDLE_EXIT_DELAY: Duration = Duration::from_secs(30);

/// Explicit state machine governing the elastic `0..=FETCH_WORKERS` preview worker pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WorkerPoolState {
    #[default]
    Dormant,
    Active { live: usize, idle: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPoolEvent {
    WorkAvailable { runnable: usize },
    SpawnFailed,
    WorkerWaiting,
    WorkerAwoke,
    WorkerExited { runnable: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPoolEffect {
    None,
    NotifyOne,
    NotifyAll,
    SpawnWorker { notify: bool },
    DropStranded,
}

fn step_worker_pool(state: &mut WorkerPoolState, event: WorkerPoolEvent) -> WorkerPoolEffect {
    match (*state, event) {
        (WorkerPoolState::Dormant, WorkerPoolEvent::WorkAvailable { runnable }) if runnable > 0 => {
            *state = WorkerPoolState::Active { live: 1, idle: 0 };
            WorkerPoolEffect::SpawnWorker { notify: false }
        }
        (WorkerPoolState::Active { live, idle }, WorkerPoolEvent::WorkAvailable { runnable }) => {
            if runnable > idle && live < FETCH_WORKERS {
                *state = WorkerPoolState::Active { live: live + 1, idle };
                WorkerPoolEffect::SpawnWorker { notify: idle > 0 }
            } else if runnable > 0 && idle > 0 {
                WorkerPoolEffect::NotifyOne
            } else {
                WorkerPoolEffect::None
            }
        }
        (WorkerPoolState::Active { live, idle }, WorkerPoolEvent::SpawnFailed) if live > 1 => {
            let next_live = live - 1;
            *state = WorkerPoolState::Active { live: next_live, idle: idle.min(next_live) };
            if idle > 0 { WorkerPoolEffect::NotifyAll } else { WorkerPoolEffect::None }
        }
        (WorkerPoolState::Active { .. } | WorkerPoolState::Dormant, WorkerPoolEvent::SpawnFailed) => {
            *state = WorkerPoolState::Dormant;
            WorkerPoolEffect::DropStranded
        }
        (WorkerPoolState::Active { live, idle }, WorkerPoolEvent::WorkerWaiting) => {
            *state = WorkerPoolState::Active { live, idle: (idle + 1).min(live) };
            WorkerPoolEffect::None
        }
        (WorkerPoolState::Active { live, idle }, WorkerPoolEvent::WorkerAwoke) => {
            *state = WorkerPoolState::Active { live, idle: idle.saturating_sub(1) };
            WorkerPoolEffect::None
        }
        (WorkerPoolState::Active { live, .. }, WorkerPoolEvent::WorkerExited { runnable })
            if live <= 1 && runnable > 0 =>
        {
            *state = WorkerPoolState::Active { live: 1, idle: 0 };
            WorkerPoolEffect::SpawnWorker { notify: false }
        }
        (WorkerPoolState::Active { live, .. }, WorkerPoolEvent::WorkerExited { .. }) if live <= 1 => {
            *state = WorkerPoolState::Dormant;
            WorkerPoolEffect::None
        }
        (WorkerPoolState::Active { live, idle }, WorkerPoolEvent::WorkerExited { .. }) => {
            let next_live = live - 1;
            *state = WorkerPoolState::Active { live: next_live, idle: idle.min(next_live) };
            WorkerPoolEffect::None
        }
        _ => WorkerPoolEffect::None,
    }
}

/// Explicit per-worker idle-heap collection and 30 s retirement state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerIdle {
    Clean { last: Option<Instant>, exit_at: Instant },
    Dirty { last: Option<Instant> },
    Cooling { last: Option<Instant>, collect_at: Instant, exit_at: Instant },
}

enum WorkerIdleEvent {
    Worked,
    Empty { now: Instant, timed_out: bool },
}

enum WorkerIdleStep {
    Wait(Duration),
    CollectIdle,
    Exit,
}

fn step_worker_idle(state: &mut WorkerIdle, event: WorkerIdleEvent) -> WorkerIdleStep {
    match (*state, event) {
        (
            WorkerIdle::Clean { last, .. } | WorkerIdle::Dirty { last } | WorkerIdle::Cooling { last, .. },
            WorkerIdleEvent::Worked,
        ) => {
            *state = WorkerIdle::Dirty { last };
            WorkerIdleStep::Wait(Duration::ZERO)
        }
        (WorkerIdle::Dirty { last }, WorkerIdleEvent::Empty { now, .. }) => {
            let exit_at = now + IDLE_EXIT_DELAY;
            let quiet = now + IDLE_COLLECT_DELAY;
            let collect_at = last.map_or(quiet, |prev| (prev + IDLE_COLLECT_MIN_GAP).max(quiet));
            if collect_at < exit_at {
                *state = WorkerIdle::Cooling { last, collect_at, exit_at };
                WorkerIdleStep::Wait(collect_at.saturating_duration_since(now))
            } else {
                *state = WorkerIdle::Clean { last, exit_at };
                WorkerIdleStep::Wait(IDLE_EXIT_DELAY)
            }
        }
        (WorkerIdle::Cooling { collect_at, exit_at, .. }, WorkerIdleEvent::Empty { now, timed_out }) => {
            match (!timed_out).then(|| collect_at.checked_duration_since(now)).flatten().filter(|r| !r.is_zero()) {
                Some(rem) => WorkerIdleStep::Wait(rem),
                None => {
                    *state = WorkerIdle::Clean { last: Some(now), exit_at };
                    WorkerIdleStep::CollectIdle
                }
            }
        }
        (WorkerIdle::Clean { exit_at, .. }, WorkerIdleEvent::Empty { now, timed_out }) => {
            match (!timed_out).then(|| exit_at.checked_duration_since(now)).flatten().filter(|r| !r.is_zero()) {
                Some(rem) => WorkerIdleStep::Wait(rem),
                None => WorkerIdleStep::Exit,
            }
        }
    }
}

struct FetchTask {
    tab_id: u64,
    server_id: String,
    alive: Arc<AtomicBool>,
    abort: PreviewAbort,
    job: Box<dyn FnOnce() + Send + 'static>,
    on_cancel: Box<dyn FnOnce() + Send + 'static>,
    on_panic: Box<dyn FnOnce() + Send + 'static>,
}

#[derive(Default)]
struct PoolState {
    queue: VecDeque<FetchTask>,
    // Tab ids and server ids are trusted internal keys: Fx hashing, no SipHash per task.
    active_by_tab: FxHashMap<u64, usize>,
    active_by_server: FxHashMap<String, usize>,
    queued_by_tab: FxHashMap<u64, usize>,
    workers: WorkerPoolState,
    next_worker_id: u64,
}

type SharedPool = Arc<(Mutex<PoolState>, Condvar)>;

impl PoolState {
    fn dec_tab(map: &mut FxHashMap<u64, usize>, key: u64) {
        if let Some(v) = map.get_mut(&key) {
            if *v <= 1 {
                map.remove(&key);
            } else {
                *v -= 1;
            }
        }
    }

    fn dec_server(map: &mut FxHashMap<String, usize>, key: &str) {
        if let Some(v) = map.get_mut(key) {
            if *v <= 1 {
                map.remove(key);
            } else {
                *v -= 1;
            }
        }
    }

    fn is_runnable(&self, t: &FetchTask) -> bool {
        let tab_n = self.active_by_tab.get(&t.tab_id).copied().unwrap_or(0);
        let srv_n = self.active_by_server.get(&t.server_id).copied().unwrap_or(0);
        tab_n < MAX_ACTIVE_PER_TAB && srv_n < MAX_ACTIVE_PER_SERVER
    }

    fn runnable_count(&self) -> usize {
        self.queue.iter().filter(|t| self.is_runnable(t)).count()
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_worker_id;
        self.next_worker_id = self.next_worker_id.wrapping_add(1);
        id
    }

    fn shrink_dormant(&mut self) {
        if self.workers == WorkerPoolState::Dormant && self.queue.is_empty() {
            self.queue.shrink_to_fit();
            self.active_by_tab.shrink_to_fit();
            self.active_by_server.shrink_to_fit();
            self.queued_by_tab.shrink_to_fit();
        }
    }

    fn drain_dead(&mut self) -> Vec<Box<dyn FnOnce() + Send + 'static>> {
        let mut canceled = Vec::new();
        let mut i = 0;
        while i < self.queue.len() {
            let dead = !self.queue[i].alive.load(Ordering::Acquire) || self.queue[i].abort.is_aborted();
            if dead {
                if let Some(task) = self.queue.remove(i) {
                    Self::dec_tab(&mut self.queued_by_tab, task.tab_id);
                    canceled.push(task.on_cancel);
                }
            } else {
                i += 1;
            }
        }
        canceled
    }

    fn pop_runnable(&mut self) -> Option<FetchTask> {
        let idx = self.queue.iter().position(|t| self.is_runnable(t))?;
        let task = self.queue.remove(idx)?;
        Self::dec_tab(&mut self.queued_by_tab, task.tab_id);
        *self.active_by_tab.entry(task.tab_id).or_default() += 1;
        // Borrowed lookup first: clone the server id only for its first active task.
        if let Some(n) = self.active_by_server.get_mut(task.server_id.as_str()) {
            *n += 1;
        } else {
            self.active_by_server.insert(task.server_id.clone(), 1);
        }
        Some(task)
    }
}

fn run_cancels(cancels: Vec<Box<dyn FnOnce() + Send + 'static>>) {
    for cb in cancels {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(cb)).ok();
    }
}

struct ActiveGuard {
    shared: SharedPool,
    tab_id: u64,
    server_id: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let spawn_id = {
            let mut st = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            PoolState::dec_tab(&mut st.active_by_tab, self.tab_id);
            PoolState::dec_server(&mut st.active_by_server, &self.server_id);
            // Current worker is about to loop back for 1 task; only spawn extra if more remain.
            let extra = st.runnable_count().saturating_sub(1);
            match step_worker_pool(&mut st.workers, WorkerPoolEvent::WorkAvailable { runnable: extra }) {
                WorkerPoolEffect::SpawnWorker { .. } => Some(st.next_id()),
                _ => None,
            }
        };
        self.shared.1.notify_all();
        if let Some(id) = spawn_id {
            spawn_worker(&self.shared, id);
        }
    }
}

/// Unwind safety guard: rolls back `WorkerPoolState` if a worker panics unexpectedly and spawns a
/// replacement if runnable work would otherwise be stranded with zero workers.
struct WorkerGuard<'a> {
    shared: &'a SharedPool,
    armed: bool,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let spawn_id = {
            let mut st = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            let runnable = st.runnable_count();
            match step_worker_pool(&mut st.workers, WorkerPoolEvent::WorkerExited { runnable }) {
                WorkerPoolEffect::SpawnWorker { .. } => Some(st.next_id()),
                _ => {
                    st.shrink_dormant();
                    None
                }
            }
        };
        if let Some(id) = spawn_id {
            spawn_worker(self.shared, id);
        }
    }
}

fn spawn_worker(shared: &SharedPool, id: u64) {
    let s = Arc::clone(shared);
    if let Err(e) = std::thread::Builder::new()
        .name(format!("preview-fetch-{id}"))
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || worker_loop(&s))
    {
        eprintln!("preview-fetch-{id} didn't start: {e}");
        let (notify_all, stranded) = {
            let mut st = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            match step_worker_pool(&mut st.workers, WorkerPoolEvent::SpawnFailed) {
                WorkerPoolEffect::NotifyAll => (true, Vec::new()),
                WorkerPoolEffect::DropStranded => {
                    let cancels: Vec<_> = st.queue.drain(..).map(|t| t.on_cancel).collect();
                    st.queued_by_tab.clear();
                    st.shrink_dormant();
                    (false, cancels)
                }
                _ => (false, Vec::new()),
            }
        };
        if notify_all {
            shared.1.notify_all();
        }
        run_cancels(stranded);
    }
}

fn worker_loop(shared: &SharedPool) {
    procwatch::alloc::tag_thread("desktop.browser");
    let mut exit_guard = WorkerGuard { shared, armed: true };
    let mut idle = WorkerIdle::Clean { last: None, exit_at: rune::time::now() + IDLE_EXIT_DELAY };
    loop {
        let (task, canceled) = {
            let mut st = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            let mut timed_out = false;
            loop {
                let dead = st.drain_dead();
                if let Some(task) = st.pop_runnable() {
                    let _ = step_worker_idle(&mut idle, WorkerIdleEvent::Worked);
                    break (task, dead);
                }
                if !dead.is_empty() {
                    drop(st);
                    run_cancels(dead);
                    let _ = step_worker_idle(&mut idle, WorkerIdleEvent::Worked);
                    st = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
                    timed_out = false;
                    continue;
                }
                let step = step_worker_idle(
                    &mut idle,
                    WorkerIdleEvent::Empty { now: rune::time::now(), timed_out },
                );
                timed_out = false;
                match step {
                    WorkerIdleStep::CollectIdle => {
                        // Release the queue lock before purging so sibling workers keep draining.
                        drop(st);
                        rune::task::idle();
                        st = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
                    }
                    WorkerIdleStep::Wait(rem) => {
                        let _ = step_worker_pool(&mut st.workers, WorkerPoolEvent::WorkerWaiting);
                        let (guard, res) = shared.1
                            .wait_timeout(st, rem)
                            .unwrap_or_else(PoisonError::into_inner);
                        st = guard;
                        let _ = step_worker_pool(&mut st.workers, WorkerPoolEvent::WorkerAwoke);
                        timed_out = res.timed_out();
                    }
                    WorkerIdleStep::Exit => {
                        let _ = step_worker_pool(&mut st.workers, WorkerPoolEvent::WorkerExited { runnable: 0 });
                        st.shrink_dormant();
                        exit_guard.armed = false;
                        drop(st);
                        rune::task::idle();
                        return;
                    }
                }
            }
        };
        run_cancels(canceled);
        let guard = ActiveGuard {
            shared: Arc::clone(shared),
            tab_id: task.tab_id,
            server_id: task.server_id,
        };
        let FetchTask { job, on_panic, .. } = task;
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(on_panic));
        }
        drop(guard);
    }
}

pub(super) struct PreviewFetchPool {
    shared: SharedPool,
}

impl PreviewFetchPool {
    pub(super) fn global() -> &'static Self {
        static POOL: OnceLock<PreviewFetchPool> = OnceLock::new();
        POOL.get_or_init(|| Self {
            shared: Arc::new((Mutex::new(PoolState::default()), Condvar::new())),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_spawn(
        &self,
        tab_id: u64,
        server_id: String,
        alive: Arc<AtomicBool>,
        abort: PreviewAbort,
        on_cancel: impl FnOnce() + Send + 'static,
        on_panic: impl FnOnce() + Send + 'static,
        job: impl FnOnce() + Send + 'static,
    ) -> bool {
        let (dead, spawn_id, notify_one) = {
            let mut st = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            let dead = st.drain_dead();
            let tab_total = st.queued_by_tab.get(&tab_id).copied().unwrap_or(0)
                + st.active_by_tab.get(&tab_id).copied().unwrap_or(0);
            if st.queue.len() >= FETCH_QUEUE_CAP || tab_total >= MAX_QUEUED_PER_TAB {
                drop(st);
                run_cancels(dead);
                return false;
            }
            *st.queued_by_tab.entry(tab_id).or_default() += 1;
            st.queue.push_back(FetchTask {
                tab_id,
                server_id,
                alive,
                abort,
                job: Box::new(job),
                on_cancel: Box::new(on_cancel),
                on_panic: Box::new(on_panic),
            });
            let runnable = st.runnable_count();
            match step_worker_pool(&mut st.workers, WorkerPoolEvent::WorkAvailable { runnable }) {
                WorkerPoolEffect::SpawnWorker { notify } => (dead, Some(st.next_id()), notify),
                WorkerPoolEffect::NotifyOne | WorkerPoolEffect::NotifyAll => (dead, None, true),
                WorkerPoolEffect::None | WorkerPoolEffect::DropStranded => (dead, None, false),
            }
        };
        if notify_one {
            self.shared.1.notify_one();
        }
        if let Some(id) = spawn_id {
            spawn_worker(&self.shared, id);
        }
        run_cancels(dead);
        true
    }

    pub(super) fn revoke_tab(&self, tab_id: u64) {
        let canceled: Vec<Box<dyn FnOnce() + Send + 'static>> = {
            let mut st = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            let mut out = Vec::new();
            let mut i = 0;
            while i < st.queue.len() {
                if st.queue[i].tab_id == tab_id {
                    if let Some(task) = st.queue.remove(i) {
                        PoolState::dec_tab(&mut st.queued_by_tab, task.tab_id);
                        out.push(task.on_cancel);
                    }
                } else {
                    i += 1;
                }
            }
            out
        };
        if !canceled.is_empty() {
            self.shared.1.notify_all();
            run_cancels(canceled);
        }
    }
}