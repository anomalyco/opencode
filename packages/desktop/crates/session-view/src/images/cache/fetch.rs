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
/// Lifecycle phases live in [`WebSlot`] and [`GuardState`]; `generation` is a monotonic
/// cancellation epoch updated only in [`step_web_queue`] on [`WebQueueEvent::Cancel`].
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
                if let Some(q) = self.web_queue() { drop(step_web_queue_locked(&q, WebQueueEvent::PushOrBump { hash, insert: false, wake: None })); }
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
    let fx = step_web_queue_locked(queue, WebQueueEvent::Cancel);
    drop(fx.drop_stack);
    // Wake after releasing the queue mutex so an inline waker can never deadlock.
    for waker in fx.wake.into_iter().flatten() { waker.wake(); }
}

/// Explicit [`WebQueue`] transition events; all side effects return in [`WebQueueEffects`] and run
/// strictly outside the queue mutex.
#[cfg(target_arch = "wasm32")]
enum WebQueueEvent<'a> {
    PushOrBump { hash: &'a str, insert: bool, wake: Option<&'a Waker> },
    Resume,
    Cancel,
    Pop { slot: usize },
    ClearWaker { slot: usize },
    SpawnFailed { slot: usize },
    PollSlot { slot: usize, generation: u64, waker: &'a std::task::Waker },
    SlotFinished { slot: usize, active: Option<(String, u64)>, panicking: bool, visible: bool },
}
#[cfg(target_arch = "wasm32")] #[derive(Default)] enum WebQueueOutcome { #[default] None, Popped { hash: String, generation: u64 }, Current, Stale }
#[cfg(target_arch = "wasm32")] #[derive(Default)] enum StrandedAction { #[default] None, Clear(Vec<String>), Fail(Vec<String>) }
#[cfg(target_arch = "wasm32")] #[derive(Default)]
struct WebQueueEffects {
    outcome: WebQueueOutcome, wake: [Option<std::task::Waker>; MAX_WEB_CONCURRENT], spawn_slots: [Option<usize>; MAX_WEB_CONCURRENT],
    drop_waker: Option<std::task::Waker>, drop_ui_wake: Option<Waker>, drop_stack: Vec<String>, drop_active: Option<String>,
    clear_active: Option<String>, stranded: StrandedAction,
}

#[cfg(target_arch = "wasm32")]
fn step_web_queue_locked(queue: &Mutex<WebQueue>, event: WebQueueEvent<'_>) -> WebQueueEffects {
    let mut q = lock_web(queue);
    step_web_queue(&mut q, event)
}

#[cfg(target_arch = "wasm32")]
fn step_web_queue(q: &mut WebQueue, event: WebQueueEvent<'_>) -> WebQueueEffects {
    let mut fx = WebQueueEffects::default();
    match event {
        WebQueueEvent::PushOrBump { hash, insert, wake } => {
            if insert { fx.drop_ui_wake = wake.and_then(|w| q.wake.replace(w.clone())); }
            q.push_or_bump(hash, insert);
            if insert { q.acquire_into(&mut fx.spawn_slots, 1); }
        }
        WebQueueEvent::Resume => q.acquire_into(&mut fx.spawn_slots, q.stack.len()),
        WebQueueEvent::Pop { slot } => if let Some(hash) = q.stack.pop() {
            if q.stack.is_empty() && q.stack.capacity() > 64 { q.stack.shrink_to(16); }
            fx.outcome = WebQueueOutcome::Popped { hash, generation: q.generation };
        } else { (fx.drop_waker, fx.drop_stack) = q.finish_slot(slot); }
        WebQueueEvent::PollSlot { slot, generation, waker } => if q.generation == generation {
            fx.drop_waker = q.set_waker(slot, waker); fx.outcome = WebQueueOutcome::Current;
        } else { fx.drop_waker = q.clear_waker(slot); fx.outcome = WebQueueOutcome::Stale; }
        WebQueueEvent::ClearWaker { slot } => fx.drop_waker = q.clear_waker(slot),
        WebQueueEvent::Cancel => {
            q.generation = q.generation.wrapping_add(1);
            fx.drop_stack = std::mem::take(&mut q.stack);
            fx.wake = std::array::from_fn(|i| q.clear_waker(i));
        }
        WebQueueEvent::SlotFinished { slot, active, panicking, visible } => {
            (fx.drop_waker, fx.drop_stack) = q.finish_slot(slot);
            if let Some((hash, item_gen)) = active { if item_gen == q.generation { fx.clear_active = Some(hash); } else { fx.drop_active = Some(hash); } }
            if panicking && !q.has_active() && !q.stack.is_empty() { fx.stranded = StrandedAction::Clear(std::mem::take(&mut q.stack)); }
            else if !panicking && visible && !q.stack.is_empty() { q.acquire_into(&mut fx.spawn_slots, q.stack.len()); }
        }
        WebQueueEvent::SpawnFailed { slot } => {
            (fx.drop_waker, fx.drop_stack) = q.finish_slot(slot);
            if !q.has_active() && !q.stack.is_empty() { fx.stranded = StrandedAction::Fail(std::mem::take(&mut q.stack)); }
        }
    }
    fx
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
        let fx = step_web_queue_locked(&queue, WebQueueEvent::PushOrBump { hash, insert: true, wake: waker });
        let needs_spawn = fx.spawn_slots.iter().any(Option::is_some);
        if needs_spawn && !self.web_worker(queue, fetch).apply_effects(fx) { return Fetched::Failed("media worker unavailable".into()); }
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
        if let Some((queue, fetch)) = running {
            let fx = step_web_queue_locked(&queue, WebQueueEvent::Resume);
            let needs_spawn = fx.spawn_slots.iter().any(Option::is_some);
            if needs_spawn { self.web_worker(queue, fetch).apply_effects(fx); }
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl WebQueue {
    fn acquire_slot(&mut self) -> Option<usize> {
        let (slot, entry) = self.slots.iter_mut().enumerate().find(|(_, s)| matches!(**s, WebSlot::Idle))?;
        *entry = WebSlot::Active(None);
        Some(slot)
    }
    fn acquire_into(&mut self, out: &mut [Option<usize>; MAX_WEB_CONCURRENT], limit: usize) {
        for entry in out.iter_mut().take(limit) { let Some(slot) = self.acquire_slot() else { break }; *entry = Some(slot); }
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
}

/// Explicit lifecycle of a `wasm32` drain guard (makes disarmed-while-fetching unrepresentable).
#[cfg(target_arch = "wasm32")] #[derive(Default)] enum GuardState { #[default] Idle, Fetching { hash: String, generation: u64 }, Disarmed }
#[cfg(target_arch = "wasm32")] enum GuardEvent { StartFetch { hash: String, generation: u64 }, FinishFetch, Disarm }
#[cfg(target_arch = "wasm32")]
fn step_guard(state: &mut GuardState, event: GuardEvent) -> Option<(String, u64)> {
    let (next, released) = match (std::mem::take(state), event) {
        (GuardState::Disarmed, _) => (GuardState::Disarmed, None),
        (_, GuardEvent::StartFetch { hash, generation }) => (GuardState::Fetching { hash, generation }, None),
        (GuardState::Fetching { hash, generation }, GuardEvent::FinishFetch) => (GuardState::Idle, Some((hash, generation))),
        (GuardState::Idle, GuardEvent::FinishFetch) => (GuardState::Idle, None),
        (GuardState::Fetching { hash, generation }, GuardEvent::Disarm) => (GuardState::Disarmed, Some((hash, generation))),
        (GuardState::Idle, GuardEvent::Disarm) => (GuardState::Disarmed, None),
    };
    *state = next;
    released
}

#[cfg(target_arch = "wasm32")] #[derive(Clone)]
struct WebWorker { queue: Arc<Mutex<WebQueue>>, state: Arc<Mutex<FxHashMap<String, Fetched>>>, landed: Arc<AtomicBool>, version: Arc<AtomicU64>, visibility: Arc<Mutex<VisibilityMode>>, fetch: Fetch }
#[cfg(target_arch = "wasm32")] struct WorkerSlotGuard<'a> { worker: &'a WebWorker, slot: usize, state: GuardState }
#[cfg(target_arch = "wasm32")]
impl Drop for WorkerSlotGuard<'_> {
    fn drop(&mut self) {
        if matches!(self.state, GuardState::Disarmed) { return; }
        let active = step_guard(&mut self.state, GuardEvent::Disarm);
        let (panicking, visible) = (std::thread::panicking(), !is_web_hidden(&self.worker.visibility));
        let fx = step_web_queue_locked(&self.worker.queue, WebQueueEvent::SlotFinished { slot: self.slot, active, panicking, visible });
        self.worker.apply_effects(fx);
    }
}

#[cfg(target_arch = "wasm32")]
impl WebWorker {
    fn clear_loading(&self, hash: &str) {
        let removed = { let mut st = lock_web(&self.state); if matches!(st.get(hash), Some(Fetched::Loading)) { st.remove(hash) } else { None } };
        drop(removed);
    }
    fn apply_effects(&self, fx: WebQueueEffects) -> bool {
        let WebQueueEffects { outcome, wake, spawn_slots, drop_waker, drop_ui_wake, drop_stack, drop_active, clear_active, stranded } = fx;
        drop((outcome, drop_waker, drop_ui_wake, drop_stack, drop_active));
        if let Some(hash) = clear_active { self.clear_loading(&hash); }
        let mut ok = true;
        match stranded {
            StrandedAction::None => {}
            StrandedAction::Clear(hashes) => { let mut st = lock_web(&self.state); for h in &hashes { if matches!(st.get(h), Some(Fetched::Loading)) { st.remove(h); } } }
            StrandedAction::Fail(hashes) => {
                let mut changed = false;
                let mut st = lock_web(&self.state);
                for h in &hashes { if let Some(e) = st.get_mut(h) && matches!(*e, Fetched::Loading) { *e = Fetched::Failed("media worker unavailable".into()); changed = true; } }
                drop(st);
                if changed { self.version.fetch_add(1, Ordering::AcqRel); self.landed.store(true, Ordering::Release); }
                ok = false;
            }
        }
        for waker in wake.into_iter().flatten() { waker.wake(); }
        for slot in spawn_slots.into_iter().flatten() { if !self.spawn(slot) { ok = false; break; } }
        ok
    }
    fn spawn(&self, slot: usize) -> bool {
        if opencode_kit::async_task::spawn_async("opencode-media", self.clone().drain(slot)).is_ok() { return true; }
        self.apply_effects(step_web_queue_locked(&self.queue, WebQueueEvent::SpawnFailed { slot }))
    }
    async fn drain(self, slot: usize) {
        // Declared before the loop so `fetch_one` (and its in-flight future) drops before `guard`.
        let mut guard = WorkerSlotGuard { worker: &self, slot, state: GuardState::Idle };
        loop {
            if is_web_hidden(&self.visibility) { break; }
            let mut fx = step_web_queue_locked(&self.queue, WebQueueEvent::Pop { slot });
            let WebQueueOutcome::Popped { hash, generation } = std::mem::take(&mut fx.outcome) else {
                drop(step_guard(&mut guard.state, GuardEvent::Disarm)); drop(fx); return;
            };
            drop(step_guard(&mut guard.state, GuardEvent::StartFetch { hash, generation }));
            drop(fx);
            if let GuardState::Fetching { hash, generation } = &guard.state { self.fetch_one(slot, hash, *generation).await; }
            drop(step_guard(&mut guard.state, GuardEvent::FinishFetch));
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
            if is_web_hidden(&self.visibility) { drop(step_web_queue_locked(&self.queue, WebQueueEvent::ClearWaker { slot })); return std::task::Poll::Ready(None); }
            let fx = step_web_queue_locked(&self.queue, WebQueueEvent::PollSlot { slot, generation, waker: cx.waker() });
            let current = matches!(fx.outcome, WebQueueOutcome::Current);
            drop(fx);
            if !current { return std::task::Poll::Ready(None); }
            let fetched = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
                Ok(std::task::Poll::Pending) => return std::task::Poll::Pending,
                Ok(std::task::Poll::Ready(Ok(bytes))) => Fetched::Ready(bytes.into()),
                Ok(std::task::Poll::Ready(Err(e))) => Fetched::Failed(e),
                Err(_) => Fetched::Failed("image fetch panicked".into()),
            };
            drop(step_web_queue_locked(&self.queue, WebQueueEvent::ClearWaker { slot }));
            std::task::Poll::Ready(Some(fetched))
        }).await;
        // Drop outside all locks so `ureq-web`'s `InFlightAbortGuard` aborts once this task is polled.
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
