//! Explicit background syntax-stepping queue state machine, in-flight job fencing,
//! deferred non-blocking pool removals, and cross-platform window waker registry.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};

use super::SessionKey;

/// Maximum coalesced background settle requests queued simultaneously.
const MAX_PENDING_JOBS: usize = 8;
/// Maximum registered window wakers notified when background highlighting settles lines.
const MAX_WAKERS: usize = 16;

static SETTLED_EPOCH: AtomicU64 = AtomicU64::new(0);
static HAS_REMOVALS: AtomicBool = AtomicBool::new(false);
static QUEUE: OnceLock<Mutex<JobQueue>> = OnceLock::new();
static WAKERS: OnceLock<Mutex<Vec<rune::Waker>>> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
static WORKER_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

pub(super) fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn try_lock_unpoison<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

pub(crate) fn settled_epoch() -> u64 {
    SETTLED_EPOCH.load(Ordering::Acquire)
}

pub(super) fn bump_settled_epoch() {
    SETTLED_EPOCH.fetch_add(1, Ordering::Release);
}

pub(super) fn has_pending_removals() -> bool {
    HAS_REMOVALS.load(Ordering::Acquire)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn mark_worker_unavailable() {
    WORKER_UNAVAILABLE.store(true, Ordering::Release);
}

pub(crate) fn worker_available() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        !WORKER_UNAVAILABLE.load(Ordering::Acquire)
    }
    #[cfg(target_arch = "wasm32")]
    {
        true
    }
}

/// Explicit lifecycle state of the background syntax-stepping queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WorkerPhase {
    #[default]
    Idle,
    Running,
}

/// Distinguishes user/viewport highlight requests from silent background compaction drains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JobKind {
    Viewport,
    #[cfg(not(target_arch = "wasm32"))]
    BackgroundDrain,
}

pub(super) struct StepRequest {
    pub(super) key: SessionKey,
    pub(super) lang: &'static str,
    pub(super) content_id: u64,
    pub(super) base_line: u32,
    /// Dropped once staged into a `SyntaxSession`'s linear memory.
    pub(super) source: Option<Arc<str>>,
    /// Exclusive 0-based line index inside the session needed for the requested viewport chunk.
    pub(super) target_end: usize,
    /// Monotonic enqueue sequence: preserved on `Requeue` so one document finishes settling
    /// instead of alternating with an older peer, while a newer scroll still preempts it.
    pub(super) seq: u64,
    /// Explicit job classification so background drains never masquerade as viewport requests.
    pub(super) kind: JobKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CancelFilter {
    File(u64),
    DiffDoc(u64),
    Key(SessionKey),
    Exact(SessionKey, u64),
    All,
}

impl CancelFilter {
    pub(super) fn matches(self, key: SessionKey, content_id: u64) -> bool {
        match self {
            Self::File(id) => key == SessionKey::File(id),
            Self::DiffDoc(doc) => matches!(key, SessionKey::Diff { doc: d, .. } if d == doc),
            Self::Key(k) => key == k,
            Self::Exact(k, cid) => key == k && content_id == cid,
            Self::All => true,
        }
    }
}

struct ActiveJob {
    id: u64,
    key: SessionKey,
    content_id: u64,
    cancelled: bool,
}

/// RAII fence for a checked-out or in-flight session stepping outside the `POOL` lock.
pub(super) struct ActiveGuard(u64);

impl ActiveGuard {
    pub(super) fn is_cancelled(&self) -> bool {
        let q = lock_unpoison(queue());
        q.active.iter().find(|a| a.id == self.0).is_none_or(|a| a.cancelled)
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut q = lock_unpoison(queue());
        q.active.retain(|a| a.id != self.0);
        if q.active.is_empty() && q.active.capacity() > MAX_PENDING_JOBS {
            q.active.shrink_to_fit();
        }
    }
}

pub(super) enum QueueEvent {
    Enqueue(StepRequest),
    /// Non-evicting, low-priority (`seq = 0`) recovery or background-drain insert.
    EnqueueRecovery(StepRequest),
    Requeue(StepRequest),
    /// Atomic non-evicting requeue of a low-priority `BackgroundDrain` slice from an active worker
    /// job (`active_id`), verifying cancellation, newer content, and free capacity under one lock.
    #[cfg(not(target_arch = "wasm32"))]
    TryRequeueDrain { req: StepRequest, active_id: u64 },
    Cancel { filter: CancelFilter, record_removal: bool },
    PopNext,
    #[cfg(not(target_arch = "wasm32"))]
    ResetIdle,
    #[cfg(target_arch = "wasm32")]
    FinishWasmSlice,
}

pub(super) enum QueueEffect {
    None,
    KickWorker,
    Job(Option<(StepRequest, ActiveGuard)>),
    Cancelled(bool),
    #[cfg(target_arch = "wasm32")]
    HasMore(bool),
}

#[derive(Default)]
struct JobQueue {
    phase: WorkerPhase,
    next_seq: u64,
    next_active_id: u64,
    /// Ordered ascending by `seq` (highest `seq` sits at the back and pops next). A contiguous
    /// `Vec` bounded by [`MAX_PENDING_JOBS`] (`8`), avoiding ring-buffer head/wrap bookkeeping
    /// and `make_contiguous` rotation before stable sorting.
    jobs: Vec<StepRequest>,
    /// In-flight jobs executing outside the `POOL` lock (worker step or prewarm).
    active: Vec<ActiveJob>,
    /// Deferred pool removals queued by non-blocking UI callers when `POOL` is contended.
    removals: Vec<CancelFilter>,
}

fn push_removal(removals: &mut Vec<CancelFilter>, filter: CancelFilter) {
    if filter == CancelFilter::All {
        removals.clear();
        removals.push(CancelFilter::All);
    } else if !removals.contains(&CancelFilter::All) && !removals.contains(&filter) {
        removals.push(filter);
    }
    HAS_REMOVALS.store(true, Ordering::Release);
}

fn has_free_slot(state: &JobQueue) -> bool {
    let active = state.active.iter().filter(|a| !a.cancelled).count();
    state.jobs.len().saturating_add(active) < MAX_PENDING_JOBS
}

fn step_queue(state: &mut JobQueue, event: QueueEvent) -> QueueEffect {
    match event {
        QueueEvent::Enqueue(mut req) => {
            state.next_seq = state.next_seq.saturating_add(1);
            req.seq = state.next_seq;
            for active in &mut state.active {
                if active.key == req.key && active.content_id < req.content_id {
                    active.cancelled = true;
                }
            }
            upsert_job(&mut state.jobs, req);
            if state.phase == WorkerPhase::Idle {
                state.phase = WorkerPhase::Running;
                QueueEffect::KickWorker
            } else {
                QueueEffect::None
            }
        }
        QueueEvent::EnqueueRecovery(mut req) => {
            let already_live = state
                .jobs
                .iter()
                .any(|j| j.key == req.key && j.content_id >= req.content_id)
                || state
                    .active
                    .iter()
                    .any(|a| !a.cancelled && a.key == req.key && a.content_id >= req.content_id);
            if already_live || !has_free_slot(state) {
                return QueueEffect::None;
            }
            state.jobs.retain(|j| j.key != req.key);
            req.seq = 0;
            state.jobs.insert(0, req);
            if state.phase == WorkerPhase::Idle {
                state.phase = WorkerPhase::Running;
                QueueEffect::KickWorker
            } else {
                QueueEffect::None
            }
        }
        QueueEvent::Requeue(req) => {
            upsert_job(&mut state.jobs, req);
            QueueEffect::None
        }
        #[cfg(not(target_arch = "wasm32"))]
        QueueEvent::TryRequeueDrain { mut req, active_id } => {
            let cancelled = state
                .active
                .iter()
                .find(|a| a.id == active_id)
                .is_none_or(|a| a.cancelled);
            if cancelled {
                return QueueEffect::None;
            }
            let already_live = state
                .jobs
                .iter()
                .any(|j| j.key == req.key && j.content_id >= req.content_id)
                || state.active.iter().any(|a| {
                    a.id != active_id
                        && !a.cancelled
                        && a.key == req.key
                        && a.content_id >= req.content_id
                });
            let other_active = state
                .active
                .iter()
                .filter(|a| a.id != active_id && !a.cancelled)
                .count();
            if already_live || state.jobs.len().saturating_add(other_active) >= MAX_PENDING_JOBS {
                return QueueEffect::None;
            }
            state.jobs.retain(|j| j.key != req.key);
            req.seq = 0;
            req.kind = JobKind::BackgroundDrain;
            state.jobs.insert(0, req);
            QueueEffect::None
        }
        QueueEvent::Cancel { filter, record_removal } => {
            let before = state.jobs.len();
            state.jobs.retain(|j| !filter.matches(j.key, j.content_id));
            let mut cleared = state.jobs.len() != before;
            for active in &mut state.active {
                if !active.cancelled && filter.matches(active.key, active.content_id) {
                    active.cancelled = true;
                    cleared = true;
                }
            }
            if state.jobs.is_empty() {
                if state.jobs.capacity() > MAX_PENDING_JOBS || filter == CancelFilter::All {
                    state.jobs.shrink_to_fit();
                }
                #[cfg(target_arch = "wasm32")]
                {
                    state.phase = WorkerPhase::Idle;
                }
            }
            if record_removal {
                push_removal(&mut state.removals, filter);
            }
            QueueEffect::Cancelled(cleared)
        }
        QueueEvent::PopNext => match state.jobs.pop() {
            Some(job) => {
                state.next_active_id = state.next_active_id.saturating_add(1);
                let id = state.next_active_id;
                state.active.push(ActiveJob {
                    id,
                    key: job.key,
                    content_id: job.content_id,
                    cancelled: false,
                });
                QueueEffect::Job(Some((job, ActiveGuard(id))))
            }
            None => {
                state.phase = WorkerPhase::Idle;
                QueueEffect::Job(None)
            }
        },
        #[cfg(not(target_arch = "wasm32"))]
        QueueEvent::ResetIdle => {
            state.phase = WorkerPhase::Idle;
            QueueEffect::None
        }
        #[cfg(target_arch = "wasm32")]
        QueueEvent::FinishWasmSlice => {
            if state.jobs.is_empty() {
                state.phase = WorkerPhase::Idle;
                QueueEffect::HasMore(false)
            } else {
                QueueEffect::HasMore(true)
            }
        }
    }
}

fn upsert_job(jobs: &mut Vec<StepRequest>, req: StepRequest) {
    if let Some(pos) = jobs.iter().position(|j| j.key == req.key) {
        let same = jobs[pos].content_id == req.content_id
            && jobs[pos].lang == req.lang
            && jobs[pos].base_line == req.base_line;
        if same {
            jobs[pos].target_end = jobs[pos].target_end.max(req.target_end);
            jobs[pos].seq = jobs[pos].seq.max(req.seq);
            #[cfg(not(target_arch = "wasm32"))]
            if req.kind == JobKind::Viewport {
                jobs[pos].kind = JobKind::Viewport;
            }
            if jobs[pos].source.is_none() {
                jobs[pos].source = req.source;
            }
        } else if req.content_id >= jobs[pos].content_id {
            jobs[pos] = req;
        } else {
            return;
        }
        // Stable sort: equal-`seq` recovery jobs (`seq = 0`) keep their queue order.
        jobs.sort_by_key(|j| j.seq);
        return;
    }
    while jobs.len() >= MAX_PENDING_JOBS {
        jobs.remove(0);
    }
    jobs.push(req);
    jobs.sort_by_key(|j| j.seq);
}

fn queue() -> &'static Mutex<JobQueue> {
    QUEUE.get_or_init(|| Mutex::new(JobQueue::default()))
}

pub(super) fn begin_active(key: SessionKey, content_id: u64) -> ActiveGuard {
    let mut q = lock_unpoison(queue());
    for active in &mut q.active {
        if active.key == key && active.content_id < content_id {
            active.cancelled = true;
        }
    }
    q.jobs.retain(|j| !(j.key == key && j.content_id < content_id));
    q.next_active_id = q.next_active_id.saturating_add(1);
    let id = q.next_active_id;
    q.active.push(ActiveJob { id, key, content_id, cancelled: false });
    ActiveGuard(id)
}

pub(super) fn enqueue_raw(req: StepRequest) -> bool {
    matches!(
        step_queue(&mut lock_unpoison(queue()), QueueEvent::Enqueue(req)),
        QueueEffect::KickWorker
    )
}

pub(super) fn enqueue_recovery_raw(req: StepRequest) -> bool {
    matches!(
        step_queue(&mut lock_unpoison(queue()), QueueEvent::EnqueueRecovery(req)),
        QueueEffect::KickWorker
    )
}

pub(super) fn requeue(req: StepRequest) {
    let _ = step_queue(&mut lock_unpoison(queue()), QueueEvent::Requeue(req));
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn try_requeue_drain(req: StepRequest, guard: &ActiveGuard) {
    let _ = step_queue(
        &mut lock_unpoison(queue()),
        QueueEvent::TryRequeueDrain { req, active_id: guard.0 },
    );
}

pub(super) fn pop_next_job() -> Option<(StepRequest, ActiveGuard)> {
    match step_queue(&mut lock_unpoison(queue()), QueueEvent::PopNext) {
        QueueEffect::Job(job) => job,
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn reset_worker_idle() {
    let _ = step_queue(&mut lock_unpoison(queue()), QueueEvent::ResetIdle);
}

#[cfg(target_arch = "wasm32")]
pub(super) fn finish_wasm_slice() -> bool {
    matches!(
        step_queue(&mut lock_unpoison(queue()), QueueEvent::FinishWasmSlice),
        QueueEffect::HasMore(true)
    )
}

pub(super) fn cancel_jobs(filter: CancelFilter, record_removal: bool) -> bool {
    matches!(
        step_queue(
            &mut lock_unpoison(queue()),
            QueueEvent::Cancel { filter, record_removal },
        ),
        QueueEffect::Cancelled(true)
    )
}

/// Whether the queue has a free non-evicting slot (counting queued + active non-cancelled jobs).
pub(crate) fn queue_has_capacity() -> bool {
    QUEUE.get().map(lock_unpoison).is_none_or(|q| has_free_slot(&q))
}

pub(super) fn take_pending_removals() -> Vec<CancelFilter> {
    if !has_pending_removals() {
        return Vec::new();
    }
    let mut q = lock_unpoison(queue());
    let batch = std::mem::take(&mut q.removals);
    HAS_REMOVALS.store(false, Ordering::Release);
    batch
}

pub(super) fn restore_pending_removals(mut batch: Vec<CancelFilter>) {
    if batch.is_empty() {
        return;
    }
    let mut q = lock_unpoison(queue());
    let newer = std::mem::take(&mut q.removals);
    for f in batch.drain(..).chain(newer) {
        push_removal(&mut q.removals, f);
    }
}

/// Whether `key` at `content_id` is currently checked out by an in-flight worker or prewarm.
pub(super) fn is_active_for(key: SessionKey, content_id: u64) -> bool {
    let Some(q) = QUEUE.get().map(lock_unpoison) else { return false };
    q.active.iter().any(|a| !a.cancelled && a.key == key && a.content_id == content_id)
}

/// Whether `key` at `content_id` currently has a queued or actively running settle job.
pub(crate) fn has_job_for(key: SessionKey, content_id: u64) -> bool {
    let Some(q) = QUEUE.get().map(lock_unpoison) else { return false };
    q.jobs.iter().any(|j| j.key == key && j.content_id == content_id)
        || q.active.iter().any(|a| !a.cancelled && a.key == key && a.content_id == content_id)
}

/// Whether any `(file, side)` session of diff document `doc` at `content_id` has a queued or
/// actively running settle job.
pub(crate) fn has_any_diff_job(doc: u64, content_id: u64) -> bool {
    let matches_doc = |k: SessionKey, cid: u64| {
        cid == content_id && matches!(k, SessionKey::Diff { doc: d, .. } if d == doc)
    };
    let Some(q) = QUEUE.get().map(lock_unpoison) else { return false };
    q.jobs.iter().any(|j| matches_doc(j.key, j.content_id))
        || q.active.iter().any(|a| !a.cancelled && matches_doc(a.key, a.content_id))
}

pub(super) fn queue_overhead_bytes() -> usize {
    QUEUE.get().and_then(try_lock_unpoison).map_or(0, |q| {
        let slots = q.jobs.capacity().saturating_mul(std::mem::size_of::<StepRequest>());
        let active = q.active.capacity().saturating_mul(std::mem::size_of::<ActiveJob>());
        let removals = q.removals.capacity().saturating_mul(std::mem::size_of::<CancelFilter>());
        let diff_sources = q.jobs.iter().fold(0usize, |acc, job| {
            if matches!(job.key, SessionKey::Diff { .. })
                && let Some(src) = &job.source
            {
                acc.saturating_add(src.len())
            } else {
                acc
            }
        });
        slots.saturating_add(active).saturating_add(removals).saturating_add(diff_sources)
    })
}

fn wakers() -> &'static Mutex<Vec<rune::Waker>> {
    WAKERS.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn wake_all() {
    let Some(cell) = WAKERS.get() else {
        return;
    };
    let (inline, overflow) = {
        let list = lock_unpoison(cell);
        if list.is_empty() {
            return;
        }
        let mut inline: [Option<rune::Waker>; MAX_WAKERS] = [const { None }; MAX_WAKERS];
        for (slot, waker) in inline.iter_mut().zip(list.iter()) {
            *slot = Some(Arc::clone(waker));
        }
        let overflow = (list.len() > MAX_WAKERS)
            .then(|| list.iter().skip(MAX_WAKERS).map(Arc::clone).collect::<Vec<_>>());
        (inline, overflow)
    };
    for wake in inline.into_iter().flatten() {
        wake();
    }
    if let Some(extra) = overflow {
        for wake in extra {
            wake();
        }
    }
}

/// Registers a UI window waker invoked when incremental syntax highlighting needs a poll frame
/// (background worker completions natively, and incremental slice scheduling on `wasm32`).
/// Identical `Arc` wakers are deduplicated and capped at `MAX_WAKERS`.
pub fn register_syntax_waker(waker: rune::Waker) {
    let mut list = lock_unpoison(wakers());
    if list.iter().any(|existing| Arc::ptr_eq(existing, &waker)) {
        return;
    }
    if list.len() >= MAX_WAKERS {
        list.remove(0);
    }
    list.push(waker);
}