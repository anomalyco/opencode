//! Off-UI JSON serialization worker for `storage::set_json_owned`.
//!
//! Serializes owned `serde_json::Value` rows on a dedicated background thread while keeping
//! read-your-own-writes (`text`, `json`, `plugin_value`), per-key write ordering against
//! synchronous `set`/`delete`, rapid same-key coalescing, and synchronous drain barriers before
//! `flush(..., true)`, `flush_confirmed`, `forget_window`, `window_rows`, and `close`.
//!
//! Lock ordering invariant: `PENDING` -> `PHASE` -> `Storage::cache` (never reverse).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use opencode_storage::FlushReason;
use serde_json::Value;

type StateKey = (String, String);

const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

struct PendingState {
    next_seq: u64,
    /// Latest queued or in-flight `Value` per `(name, key)`. Kept present until committed to
    /// `Storage` / `Queued` under `PENDING` or superseded by a newer synchronous write.
    entries: BTreeMap<StateKey, (u64, Arc<Value>)>,
}

impl PendingState {
    const fn new() -> Self {
        Self { next_seq: 0, entries: BTreeMap::new() }
    }
}

enum Job {
    Write { state_key: StateKey, seq: u64, value: Arc<Value> },
    Flush(FlushReason),
}

static PENDING: Mutex<PendingState> = Mutex::new(PendingState::new());
static DRAINED: Condvar = Condvar::new();
static PENDING_COUNT: AtomicUsize = AtomicUsize::new(0);
static WORKER: OnceLock<Option<Sender<Job>>> = OnceLock::new();

fn lock_pending() -> MutexGuard<'static, PendingState> {
    PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn worker() -> Option<&'static Sender<Job>> {
    WORKER
        .get_or_init(|| {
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
        })
        .as_ref()
}

fn run_worker(rx: mpsc::Receiver<Job>) {
    procwatch::alloc::tag_thread("desktop.storage");
    while let Ok(job) = rx.recv() {
        match job {
            Job::Write { state_key, seq, value } => {
                let still_current = {
                    let st = lock_pending();
                    st.entries.get(&state_key).is_some_and(|&(cur, _)| cur == seq)
                };
                if !still_current {
                    continue;
                }
                let text: Arc<str> = Arc::from(value.to_string());
                commit_if_current(&state_key, seq, text);
            }
            Job::Flush(reason) => super::flush_ready_nonblocking(reason),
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

/// Queues `(name, key, value)` for off-UI JSON serialization (falling back synchronously if the
/// worker thread could not start or closed).
pub(super) fn enqueue(name: &str, key: &str, value: Value) {
    let Some(tx) = worker() else {
        put_sync(name, key, Some(Arc::from(value.to_string())));
        return;
    };
    let value = Arc::new(value);
    let state_key = (name.to_owned(), key.to_owned());
    let seq = {
        let mut st = lock_pending();
        st.next_seq = st.next_seq.wrapping_add(1).max(1);
        let seq = st.next_seq;
        st.entries.insert(state_key.clone(), (seq, value.clone()));
        PENDING_COUNT.store(st.entries.len(), Ordering::Release);
        seq
    };
    if let Err(err) = tx.send(Job::Write { state_key, seq, value }) {
        let Job::Write { state_key, seq, value } = err.0 else { return };
        let text: Arc<str> = Arc::from(value.to_string());
        commit_if_current(&state_key, seq, text);
    }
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
/// nothing is pending so the caller can flush directly without waking the worker.
pub(super) fn enqueue_flush(reason: FlushReason) -> bool {
    if PENDING_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let Some(tx) = worker() else { return false };
    tx.send(Job::Flush(reason)).is_ok()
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
