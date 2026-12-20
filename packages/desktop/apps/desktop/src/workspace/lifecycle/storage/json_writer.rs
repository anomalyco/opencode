//! Off-UI JSON serialization worker for `storage::set_json_owned`.
//!
//! Serializes owned `serde_json::Value` rows on an on-demand background thread (flushing its
//! thread-local allocator state after 2 s quiet and retiring back to zero threads after 15 s
//! quiet) while keeping read-your-own-writes (`text`, `json`, `plugin_value`), per-key write
//! ordering against synchronous `set`/`delete`, rapid same-key coalescing, and synchronous drain
//! barriers before `flush(..., true)`, `flush_confirmed`, `forget_window`, `window_rows`, and
//! `close`.
//!
//! Lock ordering invariant: `PENDING` -> `PHASE` -> `Storage::cache` (never reverse).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use opencode_storage::FlushReason;
use serde_json::Value;

type StateKey = (String, String);
type PendingEntry = (StateKey, u64, Arc<Value>);

const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const IDLE_FLUSH_DELAY: Duration = Duration::from_secs(2);
/// Additional quiet wait after [`IDLE_FLUSH_DELAY`] before retiring the worker (`15 s` total).
const IDLE_EXIT_DELAY: Duration = Duration::from_secs(13);

enum WorkerSlot {
    /// No worker thread is running (before the first write or after idle retirement).
    Idle,
    /// Sole sender for the live worker thread; read, sent, spawned, recovered, and cleared only
    /// under `PENDING` so enqueueing, recovery, and retirement are strictly serialized.
    Running(Sender<Job>),
    /// Thread creation failed or a replacement worker disconnected during recovery; subsequent
    /// writes fall back synchronously without retrying or repeating the error log.
    Unavailable,
}

#[derive(Clone, Copy)]
enum IdlePhase {
    Warm,
    Flushed,
}

struct PendingState {
    next_seq: u64,
    /// Latest queued or in-flight `Value` per `(name, key)`. Kept present until committed to
    /// `Storage` / `Queued` under `PENDING` or superseded by a newer synchronous write.
    entries: BTreeMap<StateKey, (u64, Arc<Value>)>,
    worker: WorkerSlot,
}

impl PendingState {
    const fn new() -> Self {
        Self { next_seq: 0, entries: BTreeMap::new(), worker: WorkerSlot::Idle }
    }

    fn snapshot_entries(&self) -> Vec<PendingEntry> {
        let mut entries: Vec<PendingEntry> = self
            .entries
            .iter()
            .map(|(k, (seq, v))| (k.clone(), *seq, v.clone()))
            .collect();
        entries.sort_unstable_by_key(|(_, seq, _)| *seq);
        entries
    }

    /// Spawns a replacement worker and replays every recorded entry in `seq` order (plus an
    /// optional trailing flush) while `PENDING` stays held, so no concurrent enqueue or flush can
    /// overtake orphaned writes. Returns `Some(orphaned)` after marking the slot `Unavailable` if
    /// spawning fails or the replacement disconnects immediately.
    fn recover_worker(&mut self, flush: Option<FlushReason>) -> Option<Vec<PendingEntry>> {
        let orphaned = self.snapshot_entries();
        let Some(tx) = spawn_worker() else {
            self.worker = WorkerSlot::Unavailable;
            return Some(orphaned);
        };
        for (state_key, seq, value) in &orphaned {
            if tx
                .send(Job::Write {
                    state_key: state_key.clone(),
                    seq: *seq,
                    value: value.clone(),
                })
                .is_err()
            {
                self.worker = WorkerSlot::Unavailable;
                return Some(orphaned);
            }
        }
        if flush.is_some_and(|reason| tx.send(Job::Flush(reason)).is_err()) {
            self.worker = WorkerSlot::Unavailable;
            return Some(orphaned);
        }
        self.worker = WorkerSlot::Running(tx);
        None
    }

    #[must_use]
    fn send_or_spawn(&mut self, state_key: StateKey, seq: u64, value: Arc<Value>) -> Vec<PendingEntry> {
        match &self.worker {
            WorkerSlot::Running(tx) => match tx.send(Job::Write { state_key, seq, value }) {
                Ok(()) => Vec::new(),
                // `enqueue` inserted `(state_key, seq, value)` into `entries` above, so
                // `recover_worker` replays it once at the tail in strict `seq` order.
                Err(_) => self.recover_worker(None).unwrap_or_default(),
            },
            WorkerSlot::Idle => match spawn_worker() {
                Some(tx) => match tx.send(Job::Write { state_key, seq, value }) {
                    Ok(()) => {
                        self.worker = WorkerSlot::Running(tx);
                        Vec::new()
                    }
                    Err(_) => {
                        self.worker = WorkerSlot::Unavailable;
                        self.snapshot_entries()
                    }
                },
                None => {
                    self.worker = WorkerSlot::Unavailable;
                    vec![(state_key, seq, value)]
                }
            },
            WorkerSlot::Unavailable => vec![(state_key, seq, value)],
        }
    }
}

enum Job {
    Write { state_key: StateKey, seq: u64, value: Arc<Value> },
    Flush(FlushReason),
}

static PENDING: Mutex<PendingState> = Mutex::new(PendingState::new());
static DRAINED: Condvar = Condvar::new();
static PENDING_COUNT: AtomicUsize = AtomicUsize::new(0);

fn lock_pending() -> MutexGuard<'static, PendingState> {
    PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn spawn_worker() -> Option<Sender<Job>> {
    let (tx, rx) = mpsc::channel();
    match std::thread::Builder::new()
        .name("opencode-storage-json".into())
        .spawn(move || run_worker(rx))
    {
        Ok(_) => Some(tx),
        Err(e) => {
            eprintln!("opencode-storage: couldn't start json serializer thread: {e}");
            None
        }
    }
}

fn process_job(job: Job) {
    match job {
        Job::Write { state_key, seq, value } => {
            let still_current = {
                let st = lock_pending();
                st.entries.get(&state_key).is_some_and(|&(cur, _)| cur == seq)
            };
            if !still_current {
                return;
            }
            let text: Arc<str> = Arc::from(value.to_string());
            commit_if_current(&state_key, seq, text);
        }
        Job::Flush(reason) => super::flush_ready_nonblocking(reason),
    }
}

fn run_worker(rx: Receiver<Job>) {
    procwatch::alloc::tag_thread("desktop.storage");
    let mut idle = IdlePhase::Warm;
    loop {
        let wait = match idle {
            IdlePhase::Warm => IDLE_FLUSH_DELAY,
            IdlePhase::Flushed => IDLE_EXIT_DELAY,
        };
        match rx.recv_timeout(wait) {
            Ok(job) => {
                process_job(job);
                idle = IdlePhase::Warm;
            }
            Err(RecvTimeoutError::Timeout) => match idle {
                IdlePhase::Warm => {
                    rune::task::idle();
                    idle = IdlePhase::Flushed;
                }
                IdlePhase::Flushed => {
                    let mut st = lock_pending();
                    match rx.try_recv() {
                        Ok(job) => {
                            drop(st);
                            process_job(job);
                            idle = IdlePhase::Warm;
                        }
                        Err(TryRecvError::Empty) => {
                            // Guard retirement on both an empty channel and empty pending map.
                            if st.entries.is_empty() {
                                st.worker = WorkerSlot::Idle;
                                drop(st);
                                break;
                            }
                        }
                        Err(TryRecvError::Disconnected) => break,
                    }
                }
            },
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn commit_if_current(state_key: &StateKey, seq: u64, text: Arc<str>) {
    let mut st = lock_pending();
    if st.entries.get(state_key).is_some_and(|&(cur, _)| cur == seq) {
        super::put_raw(&state_key.0, &state_key.1, Some(text));
        st.entries.remove(state_key);
        PENDING_COUNT.store(st.entries.len(), Ordering::Release);
        if st.entries.is_empty() {
            DRAINED.notify_all();
        }
    }
}

fn commit_entries(entries: Vec<PendingEntry>) {
    for (state_key, seq, value) in entries {
        let text: Arc<str> = Arc::from(value.to_string());
        commit_if_current(&state_key, seq, text);
    }
}

/// Queues `(name, key, value)` for off-UI JSON serialization (falling back synchronously if the
/// worker thread could not start or disconnected).
pub(super) fn enqueue(name: &str, key: &str, value: Value) {
    let value = Arc::new(value);
    let state_key = (name.to_owned(), key.to_owned());
    let pending = {
        let mut st = lock_pending();
        st.next_seq = st.next_seq.wrapping_add(1).max(1);
        let seq = st.next_seq;
        st.entries.insert(state_key.clone(), (seq, value.clone()));
        PENDING_COUNT.store(st.entries.len(), Ordering::Release);
        st.send_or_spawn(state_key, seq, value)
    };
    commit_entries(pending);
}

/// Applies a synchronous `set`/`delete`, superseding any pending async JSON write for `(name, key)`.
pub(super) fn put_sync(name: &str, key: &str, value: Option<Arc<str>>) {
    if PENDING_COUNT.load(Ordering::Acquire) == 0 {
        super::put_raw(name, key, value);
        return;
    }
    let mut st = lock_pending();
    if !st.entries.is_empty()
        && st.entries.remove(&(name.to_owned(), key.to_owned())).is_some()
    {
        PENDING_COUNT.store(st.entries.len(), Ordering::Release);
        if st.entries.is_empty() {
            DRAINED.notify_all();
        }
    }
    super::put_raw(name, key, value);
}

fn pending_value(name: &str, key: &str) -> Option<Arc<Value>> {
    if PENDING_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    let st = lock_pending();
    if st.entries.is_empty() {
        return None;
    }
    st.entries
        .iter()
        .find(|((n, k), _)| n == name && k == key)
        .map(|(_, (_, v))| v.clone())
}

pub(super) fn pending_json(name: &str, key: &str) -> Option<Value> {
    pending_value(name, key).map(|v| (*v).clone())
}

pub(super) fn pending_text(name: &str, key: &str) -> Option<Arc<str>> {
    pending_value(name, key).map(|v| Arc::from(v.to_string()))
}

/// Schedules a non-blocking flush behind any pending off-UI JSON writes; returns `false` when
/// nothing is pending or no worker is running so the caller can flush directly without waking or
/// spawning a worker.
pub(super) fn enqueue_flush(reason: FlushReason) -> bool {
    if PENDING_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let fallback = {
        let mut st = lock_pending();
        if st.entries.is_empty() {
            return false;
        }
        let WorkerSlot::Running(tx) = &st.worker else {
            return false;
        };
        if tx.send(Job::Flush(reason)).is_ok() {
            return true;
        }
        st.recover_worker(Some(reason))
    };
    let Some(orphaned) = fallback else {
        return true;
    };
    commit_entries(orphaned);
    false
}

/// Blocks up to `DRAIN_TIMEOUT` until every queued off-UI JSON write has been serialized and
/// applied to storage; returns `true` only when the queue is confirmed empty before the deadline.
pub(super) fn drain() -> bool {
    if PENDING_COUNT.load(Ordering::Acquire) == 0 {
        return true;
    }
    let guard = lock_pending();
    let (guard, _) = DRAINED
        .wait_timeout_while(guard, DRAIN_TIMEOUT, |st| !st.entries.is_empty())
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.entries.is_empty()
}

/// Waits for the background serializer via [`drain`], and if any pending entries remain after
/// `DRAIN_TIMEOUT` (e.g. during close/quit), serializes and commits them synchronously on the
/// caller's thread so no pending JSON writes are dropped before `storage.close()`.
pub(super) fn drain_or_flush_sync() {
    if drain() {
        return;
    }
    loop {
        let next = {
            let st = lock_pending();
            st.entries
                .iter()
                .next()
                .map(|(k, (seq, v))| (k.clone(), *seq, v.clone()))
        };
        let Some((state_key, seq, value)) = next else {
            return;
        };
        let text: Arc<str> = Arc::from(value.to_string());
        commit_if_current(&state_key, seq, text);
    }
}
