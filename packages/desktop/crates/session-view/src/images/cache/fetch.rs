//! Fetches encoded media references and retires the native worker when its queue stays idle.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use rune::Waker;
use rustc_hash::FxHashMap;

use super::{MAX_META_ENTRIES, RefSlot, cap_matching, shrink_map};
use crate::images::budget::Pin;
#[cfg(target_arch = "wasm32")]
use crate::images::budget::VisibilityMode;
use crate::images::{Fetch, Fetched, MediaGarbage};

/// Idle grace period before `opencode-media` drains its thread-local mimalloc heap.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
/// Minimum interval between consecutive `rune::task::idle()` runs on `opencode-media`.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_COLLECT_MIN_GAP: Duration = Duration::from_secs(30);
/// Idle lifetime after which `opencode-media` exits back to `0` OS threads.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_EXIT_DELAY: Duration = Duration::from_secs(30);

/// Explicit idle-heap collection and 30 s retirement state machine for `opencode-media`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MediaIdle {
    Clean { last: Option<rune::time::Instant>, exit_at: rune::time::Instant },
    Dirty { last: Option<rune::time::Instant> },
    Cooling { last: Option<rune::time::Instant>, collect_at: rune::time::Instant, exit_at: rune::time::Instant },
}

#[cfg(not(target_arch = "wasm32"))]
enum MediaIdleEvent { Worked, Empty { now: rune::time::Instant, timed_out: bool } }

#[cfg(not(target_arch = "wasm32"))]
enum MediaIdleStep { Wait(Duration), CollectIdle, Exit }

#[cfg(not(target_arch = "wasm32"))]
fn step_media_idle(state: &mut MediaIdle, event: MediaIdleEvent) -> MediaIdleStep {
    match (*state, event) {
        (MediaIdle::Clean { last, .. } | MediaIdle::Dirty { last } | MediaIdle::Cooling { last, .. }, MediaIdleEvent::Worked) => {
            *state = MediaIdle::Dirty { last };
            MediaIdleStep::Wait(Duration::ZERO)
        }
        (MediaIdle::Dirty { last }, MediaIdleEvent::Empty { now, .. }) => {
            let (exit_at, quiet) = (now + IDLE_EXIT_DELAY, now + IDLE_COLLECT_DELAY);
            let collect_at = last.map_or(quiet, |prev| (prev + IDLE_COLLECT_MIN_GAP).max(quiet));
            if collect_at < exit_at {
                *state = MediaIdle::Cooling { last, collect_at, exit_at };
                MediaIdleStep::Wait(collect_at.saturating_duration_since(now))
            } else {
                *state = MediaIdle::Clean { last, exit_at };
                MediaIdleStep::Wait(IDLE_EXIT_DELAY)
            }
        }
        (MediaIdle::Cooling { collect_at, exit_at, .. }, MediaIdleEvent::Empty { now, timed_out }) => {
            if let Some(rem) = remaining(collect_at, now, timed_out) { return MediaIdleStep::Wait(rem); }
            *state = MediaIdle::Clean { last: Some(now), exit_at };
            MediaIdleStep::CollectIdle
        }
        (MediaIdle::Clean { exit_at, .. }, MediaIdleEvent::Empty { now, timed_out }) => remaining(exit_at, now, timed_out).map_or(MediaIdleStep::Exit, MediaIdleStep::Wait),
    }
}

/// Time left until `at`, or `None` once the last wait timed out or `at` has passed.
#[cfg(not(target_arch = "wasm32"))]
fn remaining(at: rune::time::Instant, now: rune::time::Instant, timed_out: bool) -> Option<Duration> {
    (!timed_out).then(|| at.checked_duration_since(now)).flatten().filter(|r| !r.is_zero())
}

#[cfg(not(target_arch = "wasm32"))]
enum QueueState {
    /// Worker thread is alive and draining this LIFO stack.
    Running(Vec<String>),
    /// Worker retired after `IDLE_EXIT_DELAY` with an empty stack; next `Media::get` observes
    /// `Idle` under `queue.0` lock, steps `Running -> Ready`, and spawns a fresh worker.
    Idle,
    /// `Media` dropped or reconnected; worker exits immediately.
    Closed,
}

#[cfg(not(target_arch = "wasm32"))]
type FetchQueue = (Mutex<QueueState>, Condvar);

/// Owning handle for `opencode-media`'s LIFO queue; marks it `Closed` and wakes the worker on drop.
#[cfg(not(target_arch = "wasm32"))]
struct FetcherQueue(Arc<FetchQueue>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for FetcherQueue {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = QueueState::Closed;
        self.0.1.notify_all();
    }
}

/// Explicit lifecycle state of `Media`'s elastic `0..=1` ref-fetch worker.
#[derive(Default)]
enum FetcherState {
    #[default]
    Unset,
    Ready { fetch: Fetch },
    #[cfg(not(target_arch = "wasm32"))]
    Running { fetch: Fetch, queue: FetcherQueue },
}

enum FetcherEvent {
    SetFetch(Fetch),
    #[cfg(not(target_arch = "wasm32"))]
    Start(FetcherQueue),
    #[cfg(not(target_arch = "wasm32"))]
    WorkerExited,
}

fn step_fetcher(state: FetcherState, event: FetcherEvent) -> FetcherState {
    match (state, event) {
        (_, FetcherEvent::SetFetch(fetch)) => FetcherState::Ready { fetch },
        #[cfg(not(target_arch = "wasm32"))]
        (FetcherState::Ready { fetch }, FetcherEvent::Start(queue)) => FetcherState::Running { fetch, queue },
        #[cfg(not(target_arch = "wasm32"))]
        (FetcherState::Running { fetch, .. }, FetcherEvent::WorkerExited) => FetcherState::Ready { fetch },
        #[cfg(not(target_arch = "wasm32"))]
        (state, FetcherEvent::Start(_) | FetcherEvent::WorkerExited) => state,
    }
}

/// Ref fetches on one LIFO worker thread so the newest (bottom of transcript) image lands first.
#[derive(Default)]
pub struct Media {
    fetcher: std::cell::RefCell<FetcherState>,
    pub(in crate::images) state: Arc<Mutex<FxHashMap<String, Fetched>>>,
    pub(in crate::images) landed: Arc<AtomicBool>,
    pub(in crate::images) version: Arc<AtomicU64>,
    #[cfg(target_arch = "wasm32")]
    pub(in crate::images) visibility: Arc<Mutex<VisibilityMode>>,
}

impl Media {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, FxHashMap<String, Fetched>> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }

    /// Monotonic revision bumped whenever a `media:` ref fetch lands, retries, or demotes/evicts.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub fn version(&self) -> u64 { self.version.load(Ordering::Acquire) }

    pub(in crate::images) fn bump_version(&self) { self.version.fetch_add(1, Ordering::AcqRel); }

    #[cfg(target_arch = "wasm32")]
    fn is_hidden(&self) -> bool {
        *self.visibility.lock().unwrap_or_else(|e| e.into_inner()) == VisibilityMode::Hidden
    }

    #[cfg(target_arch = "wasm32")]
    pub(in crate::images) fn set_visibility(&self, mode: VisibilityMode) {
        *self.visibility.lock().unwrap_or_else(|e| e.into_inner()) = mode;
        if mode == VisibilityMode::Hidden {
            self.landed.store(false, Ordering::Release);
            let mut state = self.lock_state();
            state.retain(|_, v| !matches!(v, Fetched::Loading));
        }
    }

    pub(in crate::images) fn set_fetch(&mut self, fetch: Fetch) {
        let mut f = self.fetcher.borrow_mut();
        *f = step_fetcher(std::mem::take(&mut *f), FetcherEvent::SetFetch(fetch));
        // Clear any in-flight `Loading` markers whose old worker was retired on reconnect so the
        // next ask re-queues them against the new fetch callback instead of stalling forever.
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        self.clear_loading();
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        crate::images::split_bridge::clear_loading(self);
    }

    pub(in crate::images) fn clear_loading(&self) {
        let cleared = {
            let mut state = self.lock_state();
            let before = state.len();
            state.retain(|_, v| !matches!(v, Fetched::Loading));
            state.len() != before
        };
        if cleared { self.bump_version(); }
    }

    pub fn get(&self, hash: &str, waker: Option<&Waker>) -> Fetched {
        #[cfg(target_arch = "wasm32")]
        if self.is_hidden() { return Fetched::Loading; }
        let mut state = self.lock_state();
        if let Some(f) = state.get(hash) { return f.clone(); }
        let fetch = match &*self.fetcher.borrow() {
            FetcherState::Unset => { drop(state); return Fetched::Failed("no server".into()); }
            FetcherState::Ready { fetch } => fetch.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            FetcherState::Running { fetch, .. } => fetch.clone(),
        };
        state.insert(hash.to_owned(), Fetched::Loading);
        drop(state);

        #[cfg(target_arch = "wasm32")]
        {
            let (state, landed, version, visibility, hash) = (
                self.state.clone(),
                self.landed.clone(),
                self.version.clone(),
                self.visibility.clone(),
                hash.to_owned(),
            );
            let wake = waker.cloned().unwrap_or_else(|| Arc::new(|| {}));
            opencode_kit::async_task::spawn_async("opencode-media", async move {
                fetch_into_state_web(&fetch, hash, &state, &landed, &version, &visibility, &wake).await;
            })
            .ok();
            Fetched::Loading
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut f = self.fetcher.borrow_mut();
            if let FetcherState::Running { queue, .. } = &*f {
                let mut guard = queue.0.0.lock().unwrap_or_else(|e| e.into_inner());
                if let QueueState::Running(stack) = &mut *guard {
                    stack.push(hash.to_owned());
                    drop(guard);
                    queue.0.1.notify_one();
                    return Fetched::Loading;
                }
                drop(guard);
                *f = step_fetcher(std::mem::take(&mut *f), FetcherEvent::WorkerExited);
            }
            let q = Arc::new((Mutex::new(QueueState::Running(vec![hash.to_owned()])), Condvar::new()));
            let wake = waker.cloned().unwrap_or_else(|| Arc::new(|| {}));
            if spawn_fetcher(q.clone(), self.state.clone(), self.landed.clone(), self.version.clone(), fetch, wake) {
                *f = step_fetcher(std::mem::take(&mut *f), FetcherEvent::Start(FetcherQueue(q)));
                Fetched::Loading
            } else {
                let err = Fetched::Failed("media worker unavailable".into());
                self.lock_state().insert(hash.to_owned(), err.clone());
                err
            }
        }
    }

    pub(in crate::images) fn has_ready(&self) -> bool { self.lock_state().values().any(|v| matches!(v, Fetched::Ready(_))) }

    /// Drops fetched-but-unconsumed `Fetched::Ready` bytes that never entered `refs` (for example
    /// when a row scrolled away or a tab switched before the HTTP fetch completed), bounds stale
    /// `Fetched::Failed` entries to `MAX_META_ENTRIES`, and shrinks excess bucket capacity.
    pub(in crate::images) fn prune_orphaned_ready(&self, refs: &FxHashMap<String, RefSlot>, pin: Pin<'_>, garbage: &mut MediaGarbage) {
        let mut state = self.lock_state();
        garbage.fetched.extend(state.extract_if(|hash, v| matches!(v, Fetched::Ready(_)) && !pin.matches_ref(hash) && !refs.contains_key(hash)).map(|(_, v)| v));
        cap_matching(&mut state, MAX_META_ENTRIES, |v| matches!(v, Fetched::Failed(_)));
        shrink_map(&mut state, 16);
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct MediaExitGuard<'a>(&'a FetchQueue);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for MediaExitGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*st, QueueState::Running(_)) { *st = QueueState::Idle; }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_fetcher(queue: Arc<FetchQueue>, state: Arc<Mutex<FxHashMap<String, Fetched>>>, landed: Arc<AtomicBool>, version: Arc<AtomicU64>, fetch: Fetch, wake: Waker) -> bool {
    std::thread::Builder::new().name("opencode-media".into()).spawn(move || {
        let _exit_guard = MediaExitGuard(&queue);
        let mut idle = MediaIdle::Clean { last: None, exit_at: rune::time::now() + IDLE_EXIT_DELAY };
        loop {
            let hash = {
                let mut st = queue.0.lock().unwrap_or_else(|e| e.into_inner());
                let mut timed_out = false;
                loop {
                    let QueueState::Running(stack) = &mut *st else { return };
                    if let Some(hash) = stack.pop() {
                        if stack.is_empty() && stack.capacity() > 64 { stack.shrink_to(16); }
                        let _ = step_media_idle(&mut idle, MediaIdleEvent::Worked);
                        break hash;
                    }
                    let step = step_media_idle(&mut idle, MediaIdleEvent::Empty { now: rune::time::now(), timed_out });
                    timed_out = false;
                    match step {
                        MediaIdleStep::CollectIdle => {
                            // Release the queue mutex before draining this thread's mimalloc heap
                            // so UI pushes never block on allocator collection.
                            drop(st);
                            rune::task::idle();
                            st = queue.0.lock().unwrap_or_else(|e| e.into_inner());
                        }
                        MediaIdleStep::Wait(rem) => {
                            let (guard, wait) = queue.1.wait_timeout(st, rem).unwrap_or_else(|e| e.into_inner());
                            st = guard;
                            timed_out = wait.timed_out();
                        }
                        MediaIdleStep::Exit => { *st = QueueState::Idle; drop(st); rune::task::idle(); return; }
                    }
                }
            };
            fetch_into_state(&fetch, hash, &state, &landed, &version, &wake);
        }
    }).is_ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_into_state(fetch: &Fetch, hash: String, state: &Mutex<FxHashMap<String, Fetched>>, landed: &AtomicBool, version: &AtomicU64, wake: &Waker) {
    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| opencode_kit::async_task::block_on_fast(fetch(&hash)))) {
        Ok(Ok(bytes)) => Fetched::Ready(bytes.into()),
        Ok(Err(e)) => Fetched::Failed(e),
        Err(_) => Fetched::Failed("image fetch panicked".into()),
    };
    state.lock().unwrap_or_else(|e| e.into_inner()).insert(hash, result);
    version.fetch_add(1, Ordering::AcqRel);
    landed.store(true, Ordering::Release);
    wake();
}

#[cfg(target_arch = "wasm32")]
async fn fetch_into_state_web(
    fetch: &Fetch,
    hash: String,
    state: &Mutex<FxHashMap<String, Fetched>>,
    landed: &AtomicBool,
    version: &AtomicU64,
    visibility: &Mutex<VisibilityMode>,
    wake: &Waker,
) {
    let is_hidden = || *visibility.lock().unwrap_or_else(|e| e.into_inner()) == VisibilityMode::Hidden;
    if is_hidden() {
        state.lock().unwrap_or_else(|e| e.into_inner()).remove(&hash);
        return;
    }
    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetch(&hash))) {
        Ok(fut) => {
            let mut fut = std::pin::pin!(fut);
            match std::future::poll_fn(|cx| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fut.as_mut().poll(cx)))
                    .map_or_else(|e| std::task::Poll::Ready(Err(e)), |p| p.map(Ok))
            })
            .await
            {
                Ok(Ok(bytes)) => Fetched::Ready(bytes.into()),
                Ok(Err(e)) => Fetched::Failed(e),
                Err(_) => Fetched::Failed("image fetch panicked".into()),
            }
        }
        Err(_) => Fetched::Failed("image fetch panicked".into()),
    };
    if is_hidden() {
        // Discard late fetch payload synchronously while hidden so it never breaches the hidden
        // byte cap or wakes a hidden tab; removing `Loading` lets resume refetch cleanly.
        state.lock().unwrap_or_else(|e| e.into_inner()).remove(&hash);
        drop(result);
        return;
    }
    state.lock().unwrap_or_else(|e| e.into_inner()).insert(hash, result);
    version.fetch_add(1, Ordering::AcqRel);
    landed.store(true, Ordering::Release);
    wake();
}
