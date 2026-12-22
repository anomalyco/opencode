//! Fetches encoded media references: retires the native worker when idle and bounds browser
//! fetches to a 2-slot LIFO queue that aborts on hide, clear, or reconnect.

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

/// Maximum concurrent in-flight browser `media:` ref fetches per [`Media`] store.
#[cfg(target_arch = "wasm32")] const MAX_WEB_CONCURRENT: usize = 2;
#[cfg(target_arch = "wasm32")] #[derive(Default)] enum WebSlot { #[default] Idle, Active(Option<std::task::Waker>) }
#[cfg(target_arch = "wasm32")] #[derive(Default)] struct WebQueue { stack: Vec<String>, generation: u64, slots: [WebSlot; MAX_WEB_CONCURRENT], wake: Option<Waker> }
/// Owning handle for `Media`'s `wasm32` LIFO queue; cancels pending work and wakes active slots on drop.
#[cfg(target_arch = "wasm32")] struct FetcherQueue(Arc<Mutex<WebQueue>>);
#[cfg(target_arch = "wasm32")] impl Drop for FetcherQueue { fn drop(&mut self) { cancel_web_queue(&self.0); } }

/// Explicit lifecycle state of `Media`'s ref-fetch worker (`0..=1` native thread, `0..=2` web tasks).
#[derive(Default)]
enum FetcherState { #[default] Unset, Ready { fetch: Fetch }, Running { fetch: Fetch, queue: FetcherQueue } }

enum FetcherEvent {
    SetFetch(Fetch),
    Start(FetcherQueue),
    #[cfg(not(target_arch = "wasm32"))] WorkerExited,
}

fn step_fetcher(state: FetcherState, event: FetcherEvent) -> FetcherState {
    match (state, event) {
        (_, FetcherEvent::SetFetch(fetch)) => FetcherState::Ready { fetch },
        (FetcherState::Ready { fetch }, FetcherEvent::Start(queue)) => FetcherState::Running { fetch, queue },
        #[cfg(not(target_arch = "wasm32"))]
        (FetcherState::Running { fetch, .. }, FetcherEvent::WorkerExited) => FetcherState::Ready { fetch },
        (state, FetcherEvent::Start(_)) => state,
        #[cfg(not(target_arch = "wasm32"))] (state, FetcherEvent::WorkerExited) => state,
    }
}

/// Ref fetches in LIFO order so the newest (bottom of transcript) image lands first.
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

    pub(in crate::images) fn set_fetch(&mut self, fetch: Fetch) {
        let prev = {
            let mut f = self.fetcher.borrow_mut();
            let prev = std::mem::take(&mut *f);
            *f = step_fetcher(FetcherState::Unset, FetcherEvent::SetFetch(fetch));
            prev
        };
        // Drop any replaced queue outside `fetcher` so cancel wakers cannot re-enter `borrow_mut`.
        drop(prev);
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
        #[cfg(target_arch = "wasm32")]
        if let Some(q) = self.web_queue() { cancel_web_queue(&q); }
        if cleared { self.bump_version(); }
    }

    pub fn get(&self, hash: &str, waker: Option<&Waker>) -> Fetched {
        #[cfg(target_arch = "wasm32")]
        if is_web_hidden(&self.visibility) { return Fetched::Loading; }
        let mut state = self.lock_state();
        if let Some(f) = state.get(hash) {
            #[cfg(target_arch = "wasm32")]
            if matches!(*f, Fetched::Loading) {
                drop(state);
                if let Some(q) = self.web_queue() { lock_web(&q).push_or_bump(hash, false); }
                return Fetched::Loading;
            }
            return f.clone();
        }
        let fetch = match &*self.fetcher.borrow() {
            FetcherState::Unset => { drop(state); return Fetched::Failed("no server".into()); }
            FetcherState::Ready { fetch } | FetcherState::Running { fetch, .. } => fetch.clone(),
        };
        state.insert(hash.to_owned(), Fetched::Loading);
        drop(state);

        #[cfg(target_arch = "wasm32")]
        { self.enqueue_web(hash, fetch, waker) }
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
fn lock_web<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }
#[cfg(target_arch = "wasm32")]
fn is_web_hidden(visibility: &Mutex<VisibilityMode>) -> bool { *lock_web(visibility) == VisibilityMode::Hidden }
#[cfg(target_arch = "wasm32")]
fn cancel_web_queue(queue: &Mutex<WebQueue>) {
    let (dropped, wakers) = lock_web(queue).cancel();
    drop(dropped);
    // Wake after releasing the queue mutex so an inline waker can never deadlock.
    for waker in wakers.into_iter().flatten() { waker.wake(); }
}

#[cfg(target_arch = "wasm32")]
impl Media {
    fn web_queue(&self) -> Option<Arc<Mutex<WebQueue>>> {
        let f = self.fetcher.borrow();
        match &*f { FetcherState::Running { queue, .. } => Some(queue.0.clone()), _ => None }
    }
    fn web_worker(&self, queue: Arc<Mutex<WebQueue>>, fetch: Fetch) -> WebWorker {
        WebWorker { queue, state: self.state.clone(), landed: self.landed.clone(), version: self.version.clone(), visibility: self.visibility.clone(), fetch }
    }
    fn enqueue_web(&self, hash: &str, fetch: Fetch, waker: Option<&Waker>) -> Fetched {
        let queue = {
            let mut f = self.fetcher.borrow_mut();
            if let FetcherState::Running { queue, .. } = &*f { queue.0.clone() } else {
                let queue = Arc::new(Mutex::new(WebQueue::default()));
                let prev = std::mem::take(&mut *f);
                *f = step_fetcher(prev, FetcherEvent::Start(FetcherQueue(queue.clone())));
                queue
            }
        };
        let (slot, old_wake) = {
            let mut q = lock_web(&queue);
            let old = waker.and_then(|w| q.wake.replace(w.clone()));
            q.push_or_bump(hash, true);
            (q.acquire_slot(), old)
        };
        drop(old_wake);
        if let Some(slot) = slot && !self.web_worker(queue, fetch).spawn(slot) { return Fetched::Failed("media worker unavailable".into()); }
        Fetched::Loading
    }
    pub(in crate::images) fn set_visibility(&self, mode: VisibilityMode) {
        *lock_web(&self.visibility) = mode;
        if mode == VisibilityMode::Hidden {
            self.landed.store(false, Ordering::Release);
            self.lock_state().retain(|_, v| !matches!(v, Fetched::Loading));
            if let Some(q) = self.web_queue() { cancel_web_queue(&q); }
            return;
        }
        let running = { let f = self.fetcher.borrow(); match &*f { FetcherState::Running { fetch, queue } => Some((queue.0.clone(), fetch.clone())), _ => None } };
        if let Some((queue, fetch)) = running { self.web_worker(queue, fetch).kick_workers(); }
    }
}

#[cfg(target_arch = "wasm32")]
impl WebQueue {
    fn acquire_slot(&mut self) -> Option<usize> {
        let (slot, entry) = self.slots.iter_mut().enumerate().find(|(_, s)| matches!(**s, WebSlot::Idle))?;
        *entry = WebSlot::Active(None);
        Some(slot)
    }
    fn finish_slot(&mut self, slot: usize) -> (Option<std::task::Waker>, Vec<String>) {
        let waker = self.slots.get_mut(slot).and_then(|e| match std::mem::take(e) { WebSlot::Idle => None, WebSlot::Active(w) => w });
        let stack = if self.stack.is_empty() && !self.has_active() { std::mem::take(&mut self.stack) } else { Vec::new() };
        (waker, stack)
    }
    fn set_waker(&mut self, slot: usize, waker: &std::task::Waker) -> Option<std::task::Waker> {
        let Some(WebSlot::Active(existing)) = self.slots.get_mut(slot) else { return None };
        if existing.as_ref().is_some_and(|w| w.will_wake(waker)) { None } else { existing.replace(waker.clone()) }
    }
    fn clear_waker(&mut self, slot: usize) -> Option<std::task::Waker> {
        match self.slots.get_mut(slot) { Some(WebSlot::Active(existing)) => existing.take(), _ => None }
    }
    fn has_active(&self) -> bool { self.slots.iter().any(|s| matches!(s, WebSlot::Active(_))) }
    fn push_or_bump(&mut self, hash: &str, insert: bool) {
        match self.stack.iter().position(|h| h.as_str() == hash) {
            Some(pos) if pos + 1 < self.stack.len() => { let item = self.stack.remove(pos); self.stack.push(item); }
            None if insert => self.stack.push(hash.to_owned()),
            _ => {}
        }
    }
    fn cancel(&mut self) -> (Vec<String>, [Option<std::task::Waker>; MAX_WEB_CONCURRENT]) {
        self.generation = self.generation.wrapping_add(1);
        (std::mem::take(&mut self.stack), std::array::from_fn(|i| self.clear_waker(i)))
    }
}

#[cfg(target_arch = "wasm32")] #[derive(Clone)]
struct WebWorker { queue: Arc<Mutex<WebQueue>>, state: Arc<Mutex<FxHashMap<String, Fetched>>>, landed: Arc<AtomicBool>, version: Arc<AtomicU64>, visibility: Arc<Mutex<VisibilityMode>>, fetch: Fetch }
#[cfg(target_arch = "wasm32")] struct WorkerSlotGuard<'a> { worker: &'a WebWorker, slot: usize, armed: bool, active: Option<(String, u64)> }
#[cfg(target_arch = "wasm32")]
impl Drop for WorkerSlotGuard<'_> {
    fn drop(&mut self) {
        if !self.armed { return; }
        let active = self.active.take();
        let panicking = std::thread::panicking();
        let (waker, stack, stranded, has_more, cur_gen) = {
            let mut q = lock_web(&self.worker.queue);
            let (w, s) = q.finish_slot(self.slot);
            let stranded = if panicking && !q.has_active() { std::mem::take(&mut q.stack) } else { Vec::new() };
            (w, s, stranded, !q.stack.is_empty(), q.generation)
        };
        drop((waker, stack));
        if let Some((hash, item_gen)) = active && item_gen == cur_gen { self.worker.clear_loading(&hash); }
        if !stranded.is_empty() {
            let mut st = lock_web(&self.worker.state);
            for h in &stranded { if matches!(st.get(h), Some(Fetched::Loading)) { st.remove(h); } }
        }
        if has_more && !panicking && !is_web_hidden(&self.worker.visibility) { self.worker.kick_workers(); }
    }
}

#[cfg(target_arch = "wasm32")]
impl WebWorker {
    fn clear_waker(&self, slot: usize) { let old = lock_web(&self.queue).clear_waker(slot); drop(old); }
    fn clear_loading(&self, hash: &str) {
        let removed = { let mut st = lock_web(&self.state); if matches!(st.get(hash), Some(Fetched::Loading)) { st.remove(hash) } else { None } };
        drop(removed);
    }
    fn spawn(&self, slot: usize) -> bool {
        if opencode_kit::async_task::spawn_async("opencode-media", self.clone().drain(slot)).is_ok() { return true; }
        let (waker, stack, stranded) = { let mut q = lock_web(&self.queue); let (w, s) = q.finish_slot(slot); (w, s, if q.has_active() { Vec::new() } else { std::mem::take(&mut q.stack) }) };
        drop((waker, stack));
        if stranded.is_empty() { return true; }
        let mut changed = false;
        let mut st = lock_web(&self.state);
        for h in &stranded { if let Some(e) = st.get_mut(h) && matches!(*e, Fetched::Loading) { *e = Fetched::Failed("media worker unavailable".into()); changed = true; } }
        drop(st);
        if changed { self.version.fetch_add(1, Ordering::AcqRel); self.landed.store(true, Ordering::Release); }
        false
    }
    fn kick_workers(&self) {
        let slots = {
            let mut q = lock_web(&self.queue);
            let mut acquired = [None; MAX_WEB_CONCURRENT];
            for entry in acquired.iter_mut().take(q.stack.len()) { let Some(slot) = q.acquire_slot() else { break }; *entry = Some(slot); }
            acquired
        };
        for slot in slots.into_iter().flatten() { if !self.spawn(slot) { break; } }
    }
    async fn drain(self, slot: usize) {
        // Declared before the loop so `fetch_one` (and its in-flight future) drops before `guard`.
        let mut guard = WorkerSlotGuard { worker: &self, slot, armed: true, active: None };
        loop {
            if is_web_hidden(&self.visibility) { break; }
            let (old_waker, old_stack) = {
                let mut q = lock_web(&self.queue);
                if let Some(hash) = q.stack.pop() {
                    if q.stack.is_empty() && q.stack.capacity() > 64 { q.stack.shrink_to(16); }
                    guard.active = Some((hash, q.generation));
                    (None, Vec::new())
                } else { guard.armed = false; q.finish_slot(slot) }
            };
            drop((old_waker, old_stack));
            if !guard.armed { return; }
            if let Some(active) = guard.active.as_ref() { self.fetch_one(slot, &active.0, active.1).await; }
            guard.active = None;
        }
    }
    async fn fetch_one(&self, slot: usize, hash: &str, generation: u64) {
        if is_web_hidden(&self.visibility) || lock_web(&self.queue).generation != generation { return; }
        let still_loading = matches!(lock_web(&self.state).get(hash), Some(Fetched::Loading));
        if !still_loading { return; }
        let mut fut = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.fetch)(hash))) {
            Ok(fut) => fut,
            Err(_) => { self.commit(hash, generation, Fetched::Failed("image fetch panicked".into())); return; }
        };
        let outcome = std::future::poll_fn(|cx| {
            if is_web_hidden(&self.visibility) { self.clear_waker(slot); return std::task::Poll::Ready(None); }
            let (current, old_waker) = { let mut q = lock_web(&self.queue); if q.generation == generation { (true, q.set_waker(slot, cx.waker())) } else { (false, q.clear_waker(slot)) } };
            drop(old_waker);
            if !current { return std::task::Poll::Ready(None); }
            let fetched = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
                Ok(std::task::Poll::Pending) => return std::task::Poll::Pending,
                Ok(std::task::Poll::Ready(Ok(bytes))) => Fetched::Ready(bytes.into()),
                Ok(std::task::Poll::Ready(Err(e))) => Fetched::Failed(e),
                Err(_) => Fetched::Failed("image fetch panicked".into()),
            };
            self.clear_waker(slot);
            std::task::Poll::Ready(Some(fetched))
        }).await;
        // Drop outside all locks so `ureq-web`'s `InFlightAbortGuard` aborts immediately on cancel.
        drop(fut);
        match outcome { Some(r) => self.commit(hash, generation, r), None if is_web_hidden(&self.visibility) => self.clear_loading(hash), None => {} }
    }
    fn commit(&self, hash: &str, generation: u64, result: Fetched) {
        // Discard late payloads synchronously while hidden; removing `Loading` lets resume refetch cleanly.
        if is_web_hidden(&self.visibility) { self.clear_loading(hash); drop(result); return; }
        if lock_web(&self.queue).generation != generation { drop(result); return; }
        let (committed, replaced) = { let mut st = lock_web(&self.state); if let Some(entry) = st.get_mut(hash) && matches!(*entry, Fetched::Loading) { (true, std::mem::replace(entry, result)) } else { (false, result) } };
        drop(replaced);
        if !committed { return; }
        self.version.fetch_add(1, Ordering::AcqRel);
        self.landed.store(true, Ordering::Release);
        let wake = lock_web(&self.queue).wake.clone();
        if let Some(wake) = wake { wake(); }
    }
}
