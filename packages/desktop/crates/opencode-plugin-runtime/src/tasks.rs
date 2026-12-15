//! The worker threads the host's plugin work runs on off the app's thread: health checks,
//! server reads, log lines.
//!
//! Workers spawn lazily on demand (`0..=4`) and retire after 30 s of idleness back to zero OS
//! threads when no plugin work is running, while keeping warm threads across active bursts so
//! repeated jobs avoid Windows loader-lock thread-attach overhead. A browser has no threads:
//! there the work runs on `rune::task`'s fibers.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::any::Any;
    use std::collections::VecDeque;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
    use std::time::Duration;

    use rune::time::Instant;

    /// Up to four elastic workers: a long job (the SSH plugin's sign-in listener) leaves the
    /// others free, while idle workers retire back to zero after [`IDLE_EXIT_DELAY`].
    const MAX_WORKERS: usize = 4;
    /// Match the main thread's 8 MiB stack (`apps/desktop/build.rs`) so off-thread plugin
    /// compilation never overflows the Windows 1 MiB default (reserved virtually, committed lazily).
    const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

    /// Grace period a worker waits with an empty queue before calling the idle heap-collection
    /// callback so spaced-out tiny jobs (such as `tasks::log`) do not each trigger a process-wide
    /// `mi_collect(true)` arena scan.
    const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);

    /// Idle lifetime after which an unused worker thread exits back to `0` threads.
    const IDLE_EXIT_DELAY: Duration = Duration::from_secs(30);

    /// Shrink the job queue buffer once empty if a transient burst grew it past this many slots.
    const QUEUE_SHRINK_THRESHOLD: usize = 64;
    const QUEUE_SHRINK_TARGET: usize = 16;

    pub(super) type Job = Box<dyn FnOnce() + Send>;

    /// Explicit state machine governing the elastic `0..=MAX_WORKERS` worker pool.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum PoolState {
        /// Zero worker threads exist (at boot and after all idle workers retire).
        #[default]
        Dormant,
        /// `live` worker threads exist (`1..=MAX_WORKERS`), `idle` of which are parked on the
        /// condvar (`idle <= live`).
        Active { live: usize, idle: usize },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PoolEvent {
        /// A new job was pushed (`queued` is the post-push queue length).
        JobEnqueued { queued: usize },
        /// Spawning a reserved worker thread failed; roll back its `live` slot.
        SpawnFailed,
        /// A live worker is about to wait on the condvar.
        WorkerWaiting,
        /// A waiting worker woke from the condvar.
        WorkerAwoke,
        /// A worker is retiring normally (observed empty queue past [`IDLE_EXIT_DELAY`]) or unwinding.
        WorkerExited { queued: usize },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PoolEffect {
        None,
        NotifyOne,
        SpawnWorker { notify: bool },
        DropStrandedJobs,
    }

    fn step_pool(state: &mut PoolState, event: PoolEvent) -> PoolEffect {
        match (*state, event) {
            (PoolState::Dormant, PoolEvent::JobEnqueued { .. }) => {
                *state = PoolState::Active { live: 1, idle: 0 };
                PoolEffect::SpawnWorker { notify: false }
            }
            (PoolState::Active { live, idle }, PoolEvent::JobEnqueued { queued }) => {
                if queued > idle && live < MAX_WORKERS {
                    *state = PoolState::Active { live: live + 1, idle };
                    PoolEffect::SpawnWorker { notify: idle > 0 }
                } else if idle > 0 {
                    PoolEffect::NotifyOne
                } else {
                    PoolEffect::None
                }
            }
            (PoolState::Active { live, idle }, PoolEvent::SpawnFailed) if live > 1 => {
                let next_live = live - 1;
                *state = PoolState::Active { live: next_live, idle: idle.min(next_live) };
                if idle > 0 { PoolEffect::NotifyOne } else { PoolEffect::None }
            }
            (PoolState::Active { .. } | PoolState::Dormant, PoolEvent::SpawnFailed) => {
                *state = PoolState::Dormant;
                PoolEffect::DropStrandedJobs
            }
            (PoolState::Active { live, idle }, PoolEvent::WorkerWaiting) => {
                *state = PoolState::Active { live, idle: (idle + 1).min(live) };
                PoolEffect::None
            }
            (PoolState::Active { live, idle }, PoolEvent::WorkerAwoke) => {
                *state = PoolState::Active { live, idle: idle.saturating_sub(1) };
                PoolEffect::None
            }
            (PoolState::Active { live, .. }, PoolEvent::WorkerExited { queued }) if live <= 1 && queued > 0 => {
                *state = PoolState::Active { live: 1, idle: 0 };
                PoolEffect::SpawnWorker { notify: false }
            }
            (PoolState::Active { live, .. }, PoolEvent::WorkerExited { .. }) if live <= 1 => {
                *state = PoolState::Dormant;
                PoolEffect::None
            }
            (PoolState::Active { live, idle }, PoolEvent::WorkerExited { .. }) => {
                let next_live = live - 1;
                *state = PoolState::Active { live: next_live, idle: idle.min(next_live) };
                PoolEffect::None
            }
            (PoolState::Dormant, PoolEvent::WorkerWaiting | PoolEvent::WorkerAwoke | PoolEvent::WorkerExited { .. }) => {
                PoolEffect::None
            }
        }
    }

    struct QueueInner {
        jobs: VecDeque<Job>,
        pool: PoolState,
        next_worker_id: u64,
    }

    type SharedQueue = Arc<(Mutex<QueueInner>, Condvar)>;

    /// Optional host callback invoked on a worker thread after it has been idle for
    /// [`IDLE_COLLECT_DELAY`] before waiting out [`IDLE_EXIT_DELAY`] (for example `mi_collect(true)`
    /// so temporary HTTP/JSON buffers do not stay pinned in parked worker thread heaps).
    static ON_IDLE: OnceLock<fn()> = OnceLock::new();

    /// Registers the once-per-process worker-idle callback (idempotent; first caller wins).
    pub fn configure_on_idle(on_idle: fn()) {
        ON_IDLE.set(on_idle).ok();
    }

    /// Optional host allocator thread-tagging callback (e.g. `procwatch::alloc::tag_thread`)
    /// applied once when each elastic plugin worker thread starts.
    static THREAD_TAG: OnceLock<fn(&'static str)> = OnceLock::new();

    /// Registers the once-per-process worker thread-tagging callback (idempotent; first caller wins).
    pub fn configure_thread_tag(tag: fn(&'static str)) {
        THREAD_TAG.set(tag).ok();
    }

    /// Explicit state machine tracking a worker's post-job heap-collection grace and idle
    /// retirement deadline.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum WorkerState {
        /// Fresh or already collected since the last completed job; retires at `exit_at`.
        Clean { exit_at: Instant },
        /// Completed at least one job; arms `Cooling` (when `ON_IDLE` is set) or `Clean` on empty.
        Dirty,
        /// Queue observed empty with `ON_IDLE` registered; collect at `collect_at`, retire at `exit_at`.
        Cooling { collect_at: Instant, exit_at: Instant },
    }

    enum WorkerEvent {
        Job(Job),
        Empty { now: Instant, timed_out: bool, has_on_idle: bool },
    }

    enum WorkerStep {
        Run(Job),
        Wait(Duration),
        CollectIdle,
        Exit,
    }

    enum WorkerAction {
        Run(Job),
        CollectIdle,
        Exit,
    }

    fn step_worker(state: &mut WorkerState, event: WorkerEvent) -> WorkerStep {
        match (*state, event) {
            (_, WorkerEvent::Job(job)) => {
                *state = WorkerState::Dirty;
                WorkerStep::Run(job)
            }
            (WorkerState::Dirty, WorkerEvent::Empty { now, has_on_idle, .. }) => {
                let exit_at = now + IDLE_EXIT_DELAY;
                if has_on_idle {
                    *state = WorkerState::Cooling { collect_at: now + IDLE_COLLECT_DELAY, exit_at };
                    WorkerStep::Wait(IDLE_COLLECT_DELAY)
                } else {
                    *state = WorkerState::Clean { exit_at };
                    WorkerStep::Wait(IDLE_EXIT_DELAY)
                }
            }
            (WorkerState::Cooling { exit_at, .. }, WorkerEvent::Empty { timed_out: true, .. }) => {
                *state = WorkerState::Clean { exit_at };
                WorkerStep::CollectIdle
            }
            (WorkerState::Cooling { collect_at, exit_at }, WorkerEvent::Empty { now, timed_out: false, .. }) => {
                match collect_at.checked_duration_since(now) {
                    Some(rem) if !rem.is_zero() => WorkerStep::Wait(rem),
                    _ => {
                        *state = WorkerState::Clean { exit_at };
                        WorkerStep::CollectIdle
                    }
                }
            }
            (WorkerState::Clean { .. }, WorkerEvent::Empty { timed_out: true, .. }) => WorkerStep::Exit,
            (WorkerState::Clean { exit_at }, WorkerEvent::Empty { now, timed_out: false, .. }) => {
                match exit_at.checked_duration_since(now) {
                    Some(rem) if !rem.is_zero() => WorkerStep::Wait(rem),
                    _ => WorkerStep::Exit,
                }
            }
        }
    }

    /// Steps [`PoolState`] on unexpected worker unwind (disarmed on normal [`WorkerAction::Exit`]),
    /// spawning a replacement if queued jobs would otherwise be left with zero workers.
    struct WorkerGuard<'a> {
        shared: &'a SharedQueue,
        armed: bool,
    }

    impl Drop for WorkerGuard<'_> {
        fn drop(&mut self) {
            if !self.armed {
                return;
            }
            let (lock, _) = &**self.shared;
            let spawn_id = {
                let mut inner = lock.lock().unwrap_or_else(PoisonError::into_inner);
                let queued = inner.jobs.len();
                match step_pool(&mut inner.pool, PoolEvent::WorkerExited { queued }) {
                    PoolEffect::SpawnWorker { .. } => {
                        let id = inner.next_worker_id;
                        inner.next_worker_id = inner.next_worker_id.wrapping_add(1);
                        Some(id)
                    }
                    _ => {
                        if inner.pool == PoolState::Dormant && inner.jobs.is_empty() {
                            inner.jobs.shrink_to_fit();
                        }
                        None
                    }
                }
            };
            if let Some(id) = spawn_id {
                spawn_worker(self.shared, id);
            }
        }
    }

    fn queue() -> &'static SharedQueue {
        static QUEUE: OnceLock<SharedQueue> = OnceLock::new();
        QUEUE.get_or_init(|| {
            Arc::new((
                Mutex::new(QueueInner {
                    jobs: VecDeque::new(),
                    pool: PoolState::Dormant,
                    next_worker_id: 0,
                }),
                Condvar::new(),
            ))
        })
    }

    fn spawn_worker(shared: &SharedQueue, id: u64) {
        let worker_shared = Arc::clone(shared);
        if let Err(e) = std::thread::Builder::new()
            .name(format!("plugin-worker-{id}"))
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || work(&worker_shared))
        {
            eprintln!("plugin worker {id} didn't start: {e}");
            let (lock, cvar) = &**shared;
            let (notify, stranded) = {
                let mut inner = lock.lock().unwrap_or_else(PoisonError::into_inner);
                match step_pool(&mut inner.pool, PoolEvent::SpawnFailed) {
                    PoolEffect::NotifyOne => (true, VecDeque::new()),
                    PoolEffect::DropStrandedJobs => {
                        let stranded = std::mem::take(&mut inner.jobs);
                        inner.jobs.shrink_to_fit();
                        (false, stranded)
                    }
                    PoolEffect::None | PoolEffect::SpawnWorker { .. } => (false, VecDeque::new()),
                }
            };
            if notify {
                cvar.notify_one();
            }
            if !stranded.is_empty() {
                drop(stranded);
                eprintln!("plugin job dropped: no worker");
            }
        }
    }

    fn next_action(shared: &SharedQueue, state: &mut WorkerState) -> WorkerAction {
        let (lock, cvar) = &**shared;
        let mut inner = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut timed_out = false;
        let has_on_idle = ON_IDLE.get().is_some();
        loop {
            let event = match inner.jobs.pop_front() {
                Some(job) => WorkerEvent::Job(job),
                None => {
                    if inner.jobs.capacity() > QUEUE_SHRINK_THRESHOLD {
                        inner.jobs.shrink_to(QUEUE_SHRINK_TARGET);
                    }
                    WorkerEvent::Empty {
                        now: rune::time::now(),
                        timed_out,
                        has_on_idle,
                    }
                }
            };
            match step_worker(state, event) {
                WorkerStep::Run(job) => return WorkerAction::Run(job),
                WorkerStep::CollectIdle => return WorkerAction::CollectIdle,
                WorkerStep::Exit => {
                    let _ = step_pool(&mut inner.pool, PoolEvent::WorkerExited { queued: 0 });
                    if inner.pool == PoolState::Dormant && inner.jobs.is_empty() {
                        inner.jobs.shrink_to_fit();
                    }
                    return WorkerAction::Exit;
                }
                WorkerStep::Wait(rem) => {
                    let _ = step_pool(&mut inner.pool, PoolEvent::WorkerWaiting);
                    let (guard, result) = cvar
                        .wait_timeout(inner, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    inner = guard;
                    let _ = step_pool(&mut inner.pool, PoolEvent::WorkerAwoke);
                    timed_out = result.timed_out();
                }
            }
        }
    }

    fn panic_message(payload: &(dyn Any + Send)) -> &str {
        if let Some(s) = payload.downcast_ref::<&str>() {
            s
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.as_str()
        } else {
            "unknown panic"
        }
    }

    fn work(shared: &SharedQueue) {
        if let Some(tag) = THREAD_TAG.get() {
            tag("desktop.plugins");
        }
        let mut guard = WorkerGuard { shared, armed: true };
        let mut state = WorkerState::Clean { exit_at: rune::time::now() + IDLE_EXIT_DELAY };
        loop {
            match next_action(shared, &mut state) {
                WorkerAction::Run(job) => {
                    if let Err(payload) = catch_unwind(AssertUnwindSafe(job)) {
                        eprintln!("plugin worker job panicked: {}", panic_message(payload.as_ref()));
                    }
                }
                WorkerAction::CollectIdle => {
                    // Mutex is released inside `next_action` so sibling workers keep draining.
                    if let Some(on_idle) = ON_IDLE.get() {
                        on_idle();
                    }
                }
                WorkerAction::Exit => {
                    guard.armed = false;
                    return;
                }
            }
        }
    }

    pub(super) fn run(job: Job) {
        let shared = queue();
        let (lock, cvar) = &**shared;
        let (effect, spawn_id) = {
            let mut inner = lock.lock().unwrap_or_else(PoisonError::into_inner);
            inner.jobs.push_back(job);
            let queued = inner.jobs.len();
            let eff = step_pool(&mut inner.pool, PoolEvent::JobEnqueued { queued });
            let id = if matches!(eff, PoolEffect::SpawnWorker { .. }) {
                let id = inner.next_worker_id;
                inner.next_worker_id = inner.next_worker_id.wrapping_add(1);
                Some(id)
            } else {
                None
            };
            (eff, id)
        };
        match effect {
            PoolEffect::NotifyOne => cvar.notify_one(),
            PoolEffect::SpawnWorker { notify } => {
                if notify {
                    cvar.notify_one();
                }
                if let Some(id) = spawn_id {
                    spawn_worker(shared, id);
                }
            }
            PoolEffect::None | PoolEffect::DropStrandedJobs => {}
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{configure_on_idle, configure_thread_tag};

/// Writes a plugin host log line from a worker: stderr can block (redirected to a file, it
/// held the app's thread for hundreds of milliseconds), so the app's thread never writes it.
pub fn log(line: String) {
    run(move || eprintln!("{line}"));
}

/// Runs host work `job` on a worker: in a browser, which has no threads, on `rune::task`'s
/// background lane (`spawn_background`), where plugin and health jobs wait without holding the
/// page or touching the foreground-reserved JSPI fibers.
pub fn run(job: impl FnOnce() + Send + 'static) {
    #[cfg(target_arch = "wasm32")]
    if rune::task::spawn_background("plugin-job", job).is_err() {
        eprintln!("plugin job dropped: no worker");
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Box the closure before acquiring the queue mutex so allocation never happens under lock.
        native::run(Box::new(job));
    }
}

/// Runs interactive, user-initiated host work `job` on a worker: natively on the same elastic
/// worker pool as [`run`]; in a browser, on `rune::task`'s foreground lane (`spawn`) so actions
/// like connecting a server or adding a project can claim the foreground-reserved JSPI fibers
/// ahead of background bursts.
pub fn run_foreground(job: impl FnOnce() + Send + 'static) {
    #[cfg(target_arch = "wasm32")]
    if rune::task::spawn("plugin-job-fg", job).is_err() {
        eprintln!("plugin job dropped: no worker");
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Box the closure before acquiring the queue mutex so allocation never happens under lock.
        native::run(Box::new(job));
    }
}
