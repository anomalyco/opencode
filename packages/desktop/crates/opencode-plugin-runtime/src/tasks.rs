//! The worker threads the host's plugin work runs on off the app's thread: health checks,
//! server reads, log lines.
//!
//! The workers start with the first job and live as long as the app. On Windows a thread's start
//! and exit run every loaded library's thread-attach and -detach code under the loader lock,
//! which the app's thread then waits on while it draws: a thread started for a press stalled
//! the window for over 100 ms in a debug build. Long-lived workers pay that once. A browser has no
//! threads: there the work runs on `rune::task`'s fibers.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::any::Any;
    use std::collections::VecDeque;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
    use std::time::Duration;

    use rune::time::Instant;

    /// Four: a long job (the SSH plugin's sign-in listener) leaves the others free.
    const WORKERS: usize = 4;
    /// Match the main thread's 8 MiB stack (`apps/desktop/build.rs`) so off-thread plugin
    /// compilation never overflows the Windows 1 MiB default (reserved virtually, committed lazily).
    const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

    /// Grace period a worker waits with an empty queue before calling the idle heap-collection
    /// callback so spaced-out tiny jobs (such as `tasks::log`) do not each trigger a process-wide
    /// `mi_collect(true)` arena scan.
    const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);

    /// Shrink the job queue buffer once empty if a transient burst grew it past this many slots.
    const QUEUE_SHRINK_THRESHOLD: usize = 64;
    const QUEUE_SHRINK_TARGET: usize = 16;

    pub(super) type Job = Box<dyn FnOnce() + Send>;

    struct QueueInner {
        jobs: VecDeque<Job>,
        live_workers: usize,
    }

    type SharedQueue = Arc<(Mutex<QueueInner>, Condvar)>;

    /// Optional host callback invoked on a worker thread after it has been idle for
    /// [`IDLE_COLLECT_DELAY`] right before parking indefinitely (for example `mi_collect(true)` so
    /// temporary HTTP/JSON buffers do not stay pinned in parked worker thread heaps).
    static ON_IDLE: OnceLock<fn()> = OnceLock::new();

    /// Registers the once-per-process worker-idle callback (idempotent; first caller wins).
    pub fn configure_on_idle(on_idle: fn()) {
        ON_IDLE.set(on_idle).ok();
    }

    /// Explicit state machine tracking whether a worker thread completed work since its last idle
    /// heap collection and whether its idle grace window has elapsed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum WorkerState {
        /// Fresh or already collected since the last completed job; park indefinitely until work.
        Clean,
        /// Completed at least one job; start the [`IDLE_COLLECT_DELAY`] window once queue empties.
        Dirty,
        /// Queue was observed empty; collect once `now >= deadline` or `wait_timeout` expires.
        Cooling { deadline: Instant },
    }

    enum WorkerEvent {
        Job(Job),
        Empty { now: Instant, timed_out: bool },
    }

    enum WorkerStep {
        Run(Job),
        WaitGrace(Duration),
        CollectIdle,
        Park,
    }

    enum WorkerAction {
        Run(Job),
        CollectIdle,
    }

    fn step_worker(state: &mut WorkerState, event: WorkerEvent) -> WorkerStep {
        match (*state, event) {
            (_, WorkerEvent::Job(job)) => {
                *state = WorkerState::Dirty;
                WorkerStep::Run(job)
            }
            (WorkerState::Dirty, WorkerEvent::Empty { now, .. }) => {
                *state = WorkerState::Cooling { deadline: now + IDLE_COLLECT_DELAY };
                WorkerStep::WaitGrace(IDLE_COLLECT_DELAY)
            }
            (WorkerState::Cooling { .. }, WorkerEvent::Empty { timed_out: true, .. }) => {
                *state = WorkerState::Clean;
                WorkerStep::CollectIdle
            }
            (WorkerState::Cooling { deadline }, WorkerEvent::Empty { now, timed_out: false }) => {
                match deadline.checked_duration_since(now) {
                    Some(rem) if !rem.is_zero() => WorkerStep::WaitGrace(rem),
                    _ => {
                        *state = WorkerState::Clean;
                        WorkerStep::CollectIdle
                    }
                }
            }
            (WorkerState::Clean, WorkerEvent::Empty { .. }) => WorkerStep::Park,
        }
    }

    /// Decrements `live_workers` on worker exit and discards queued jobs when the last worker goes
    /// away so callers observe disconnect semantics instead of leaking unserviced jobs.
    struct WorkerGuard<'a>(&'a SharedQueue);

    impl Drop for WorkerGuard<'_> {
        fn drop(&mut self) {
            let (lock, _) = &**self.0;
            let mut inner = lock.lock().unwrap_or_else(PoisonError::into_inner);
            inner.live_workers = inner.live_workers.saturating_sub(1);
            if inner.live_workers == 0 {
                inner.jobs.clear();
                inner.jobs.shrink_to_fit();
            }
        }
    }

    fn queue() -> &'static SharedQueue {
        static QUEUE: OnceLock<SharedQueue> = OnceLock::new();
        QUEUE.get_or_init(|| {
            let shared: SharedQueue = Arc::new((
                Mutex::new(QueueInner {
                    jobs: VecDeque::new(),
                    live_workers: 0,
                }),
                Condvar::new(),
            ));
            let (lock, _) = &*shared;
            let mut inner = lock.lock().unwrap_or_else(PoisonError::into_inner);
            for i in 0..WORKERS {
                let worker_shared = Arc::clone(&shared);
                match std::thread::Builder::new()
                    .name(format!("plugin-worker-{i}"))
                    .stack_size(WORKER_STACK_BYTES)
                    .spawn(move || work(&worker_shared))
                {
                    Ok(_) => inner.live_workers += 1,
                    Err(e) => eprintln!("plugin worker {i} didn't start: {e}"),
                }
            }
            drop(inner);
            shared
        })
    }

    fn next_action(shared: &SharedQueue, state: &mut WorkerState) -> WorkerAction {
        let (lock, cvar) = &**shared;
        let mut inner = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut timed_out = false;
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
                    }
                }
            };
            timed_out = false;
            match step_worker(state, event) {
                WorkerStep::Run(job) => return WorkerAction::Run(job),
                WorkerStep::CollectIdle => return WorkerAction::CollectIdle,
                WorkerStep::WaitGrace(rem) => {
                    let (guard, result) = cvar
                        .wait_timeout(inner, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    inner = guard;
                    timed_out = result.timed_out();
                }
                WorkerStep::Park => {
                    inner = cvar.wait(inner).unwrap_or_else(PoisonError::into_inner);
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
        let _guard = WorkerGuard(shared);
        let mut state = WorkerState::Clean;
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
            }
        }
    }

    pub(super) fn run(job: Job) {
        let (lock, cvar) = &**queue();
        let dropped = {
            let mut inner = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.live_workers == 0 {
                Some(job)
            } else {
                inner.jobs.push_back(job);
                None
            }
        };
        if dropped.is_some() {
            drop(dropped);
            eprintln!("plugin job dropped: no worker");
        } else {
            cvar.notify_one();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::configure_on_idle;

/// Writes a plugin host log line from a worker: stderr can block (redirected to a file, it
/// held the app's thread for hundreds of milliseconds), so the app's thread never writes it.
pub fn log(line: String) {
    run(move || eprintln!("{line}"));
}

/// Runs host work `job` on a worker: in a browser, which has no threads, on `rune::task`'s
/// fibers, where its requests wait without holding the page.
pub fn run(job: impl FnOnce() + Send + 'static) {
    #[cfg(target_arch = "wasm32")]
    if rune::task::spawn("plugin-job", job).is_err() {
        eprintln!("plugin job dropped: no worker");
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Box the closure before acquiring the queue mutex so allocation never happens under lock.
        native::run(Box::new(job));
    }
}
