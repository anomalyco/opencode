//! Cross-target async task primitives without Tokio or WebAssembly JSPI.
//!
//! On native targets, async tasks run on `rune_core::task`'s shared worker pool (and `Latest`'s
//! 4-worker concurrency limiter) driven by [`block_on_fast`], which caches a thread-local
//! `Thread::park`/`unpark` waker to avoid per-call heap allocation. On `wasm32`, tasks run on the
//! browser's microtask queue via `wasm_bindgen_futures::spawn_local`, where `JsFuture`/`JsValue`
//! are `!Send` so future bounds omit `+ Send`.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::future::Future;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::sync::mpsc::SendError;
use std::task::{Context, Poll};
use std::time::Duration;

use rune_core::Waker;

/// Heap-allocated pinned future (`+ Send` on native, `!Send`-compatible on `wasm32`).
#[cfg(not(target_arch = "wasm32"))]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Heap-allocated pinned future (`+ Send` on native, `!Send`-compatible on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Polls `fut` once synchronously with [`std::task::Waker::noop`], returning `Some(out)` when it
/// completes immediately (such as adopting an already-settled browser prefetch) or `None` when it
/// would suspend (dropping `fut`).
pub fn try_block_on_ready<F: Future>(fut: F) -> Option<F::Output> {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    let mut fut = std::pin::pin!(fut);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(out) => Some(out),
        Poll::Pending => None,
    }
}

/// Runs `fut` to completion on the current thread using a thread-local cached `park`/`unpark`
/// waker (zero per-call heap allocation on the non-reentrant fast path).
#[cfg(not(target_arch = "wasm32"))]
pub fn block_on_fast<F: Future>(fut: F) -> F::Output {
    // Acquire `restore` before `fut` is pinned in the inner block so `fut` drops (including on
    // unwind) before `Restore` returns the waker to `SIGNAL`.
    let restore = native_signal::block_on_enter();
    let mut out = None;
    {
        let mut fut = std::pin::pin!(fut);
        let poll = std::pin::pin!(std::future::poll_fn(|cx| match fut.as_mut().poll(cx) {
            Poll::Ready(value) => {
                out = Some(value);
                Poll::Ready(())
            }
            Poll::Pending => Poll::Pending,
        }));
        native_signal::block_on_dyn(&restore, poll);
    }
    let Some(value) = out else {
        unreachable!("block_on_dyn completed without output");
    };
    value
}

#[cfg(not(target_arch = "wasm32"))]
mod native_signal {
    use std::cell::Cell;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread::Thread;

    struct ThreadSignal {
        thread: Thread,
        notified: AtomicBool,
    }

    impl Wake for ThreadSignal {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.notified.store(true, Ordering::Release);
            self.thread.unpark();
        }
    }

    type Cached = (Arc<ThreadSignal>, Waker);

    thread_local! {
        static SIGNAL: Cell<Option<Cached>> = const { Cell::new(None) };
    }

    #[must_use]
    pub(super) struct Restore(Option<Cached>);

    impl Drop for Restore {
        #[inline(never)]
        fn drop(&mut self) {
            if let Some(entry) = self.0.take() {
                SIGNAL.try_with(|cell| drop(cell.replace(Some(entry)))).ok();
            }
        }
    }

    #[inline(never)]
    pub(super) fn block_on_enter() -> Restore {
        let cached = SIGNAL.try_with(Cell::take).ok().flatten().unwrap_or_else(|| {
            let signal = Arc::new(ThreadSignal {
                thread: std::thread::current(),
                notified: AtomicBool::new(false),
            });
            let waker = Waker::from(Arc::clone(&signal));
            (signal, waker)
        });
        Restore(Some(cached))
    }

    #[inline(never)]
    pub(super) fn block_on_dyn(guard: &Restore, mut fut: Pin<&mut dyn Future<Output = ()>>) {
        let Some((signal, waker)) = guard.0.as_ref() else {
            unreachable!("Restore initialized with Some");
        };
        // Clear any stale notification once with Acquire ordering before entering the poll loop.
        signal.notified.swap(false, Ordering::Acquire);
        let mut cx = Context::from_waker(waker);
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(()) => return,
                Poll::Pending => {
                    while !signal.notified.swap(false, Ordering::Acquire) {
                        std::thread::park();
                    }
                }
            }
        }
    }
}

/// Spawns `fut` on `rune_core::task`'s shared foreground pool.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_async<'a, F>(name: impl Into<Cow<'a, str>>, fut: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    rune_core::task::spawn(name, move || block_on_fast(fut))
}

/// Spawns `fut` on the browser microtask executor via `wasm_bindgen_futures::spawn_local`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_async<'a, F>(name: impl Into<Cow<'a, str>>, fut: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + 'static,
{
    let _ = name;
    wasm_bindgen_futures::spawn_local(fut);
    Ok(())
}

/// Spawns background `fut` on `rune_core::task`'s shared background pool.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_async_background<'a, F>(name: impl Into<Cow<'a, str>>, fut: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    rune_core::task::spawn_background(name, move || block_on_fast(fut))
}

/// Spawns background `fut` on the browser microtask executor via `wasm_bindgen_futures::spawn_local`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_async_background<'a, F>(name: impl Into<Cow<'a, str>>, fut: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + 'static,
{
    let _ = name;
    wasm_bindgen_futures::spawn_local(fut);
    Ok(())
}

/// Spawns `fut` after `delay` on `rune_core::task`'s shared timer and worker pool.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_async_after<'a, F>(
    name: impl Into<Cow<'a, str>>,
    delay: Duration,
    fut: F,
) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    rune_core::task::spawn_after(name, delay, move || block_on_fast(fut))
}

/// Spawns `fut` after `delay` using [`sleep_async`] on `wasm_bindgen_futures::spawn_local`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_async_after<'a, F>(
    name: impl Into<Cow<'a, str>>,
    delay: Duration,
    fut: F,
) -> std::io::Result<()>
where
    F: Future<Output = ()> + 'static,
{
    let _ = name;
    wasm_bindgen_futures::spawn_local(async move {
        sleep_async(delay).await;
        fut.await;
    });
    Ok(())
}

/// Suspends for `wait` (blocking the worker thread natively; cancellable `setTimeout` on `wasm32`).
#[cfg(not(target_arch = "wasm32"))]
pub async fn sleep_async(wait: Duration) {
    if !wait.is_zero() {
        rune_core::task::sleep(wait);
    }
}

/// Suspends for `wait` via a `window.setTimeout` promise, returning immediately if `wait` is zero
/// or no `window` exists, and clearing the timeout handle if dropped early.
#[cfg(target_arch = "wasm32")]
pub async fn sleep_async(wait: Duration) {
    if wait.is_zero() {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let mut handle = None;
    let mut resolve_fn = None;
    let ms = wait.as_millis().min(i32::MAX as u128) as i32;
    let timer = js_sys::Promise::new(&mut |resolve, _| {
        handle = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms)
            .ok();
        if handle.is_none() {
            resolve.call0(&wasm_bindgen::JsValue::NULL).ok();
        } else {
            resolve_fn = Some(resolve);
        }
    });
    struct ClearTimeout {
        window: web_sys::Window,
        handle: Option<i32>,
        resolve: Option<js_sys::Function>,
    }
    impl Drop for ClearTimeout {
        fn drop(&mut self) {
            if let Some(h) = self.handle.take() {
                self.window.clear_timeout_with_handle(h);
            }
            // Settle the pending Promise on cancellation so `JsFuture` drops its `Rc` callbacks and waker.
            if let Some(resolve) = self.resolve.take() {
                resolve.call0(&wasm_bindgen::JsValue::NULL).ok();
            }
        }
    }
    let mut clear = ClearTimeout { window, handle, resolve: resolve_fn };
    wasm_bindgen_futures::JsFuture::from(timer).await.ok();
    clear.handle = None;
    clear.resolve = None;
}

/// Sender for a serial async queue returned by [`async_queue`]. Dropping the last sender lets
/// pending items finish draining.
pub struct AsyncQueue<T> {
    #[cfg(not(target_arch = "wasm32"))]
    inner: rune_core::task::Queue<T>,
    #[cfg(target_arch = "wasm32")]
    inner: std::sync::Arc<web_queue::Inner<T>>,
}

impl<T> Clone for AsyncQueue<T> {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

impl<T: Send + 'static> AsyncQueue<T> {
    /// Enqueues `value` without waiting for earlier items. Returns `Err(SendError(value))` if the
    /// queue's handler stopped or no worker could start its drain.
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        self.inner.send(value)
    }
}

/// Creates a serial async queue: messages run in send order, one at a time, until `each` returns
/// `ControlFlow::Break(())` or every [`AsyncQueue`] sender is dropped.
#[cfg(not(target_arch = "wasm32"))]
pub fn async_queue<T, F, Fut>(name: impl Into<String>, mut each: F) -> AsyncQueue<T>
where
    T: Send + 'static,
    F: FnMut(T) -> Fut + Send + 'static,
    Fut: Future<Output = ControlFlow<()>> + Send + 'static,
{
    AsyncQueue {
        inner: rune_core::task::queue(name, move |item| block_on_fast(each(item))),
    }
}

/// Creates a serial async queue drained one item at a time on `wasm_bindgen_futures::spawn_local`.
#[cfg(target_arch = "wasm32")]
pub fn async_queue<T, F, Fut>(name: impl Into<String>, each: F) -> AsyncQueue<T>
where
    T: Send + 'static,
    F: FnMut(T) -> Fut + 'static,
    Fut: Future<Output = ControlFlow<()>> + 'static,
{
    let _ = name;
    AsyncQueue { inner: web_queue::create(each) }
}

#[cfg(target_arch = "wasm32")]
mod web_queue {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::future::Future;
    use std::ops::ControlFlow;
    use std::rc::Rc;
    use std::sync::mpsc::SendError;
    use std::sync::{Arc, Mutex, PoisonError};

    use rustc_hash::FxHashMap;

    thread_local! {
        // Keeps `!Send` handlers in thread-local storage so `AsyncQueue<T>` stays `Send + Sync`
        // matching native `rune_core::task::Queue<T>`.
        static STARTERS: RefCell<FxHashMap<u64, Rc<dyn Fn()>>> = RefCell::new(FxHashMap::default());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    /// Explicit drain lifecycle for a browser [`super::AsyncQueue`].
    enum Phase {
        Idle,
        Running,
        Closed,
    }

    struct State<T> {
        pending: VecDeque<T>,
        phase: Phase,
    }

    pub(super) struct Inner<T> {
        id: u64,
        state: Mutex<State<T>>,
    }

    impl<T> Drop for Inner<T> {
        fn drop(&mut self) {
            remove_starter(self.id);
        }
    }

    fn remove_starter(id: u64) {
        STARTERS.try_with(|map| map.borrow_mut().remove(&id)).ok();
    }

    pub(super) fn create<T, F, Fut>(each: F) -> Arc<Inner<T>>
    where
        T: Send + 'static,
        F: FnMut(T) -> Fut + 'static,
        Fut: Future<Output = ControlFlow<()>> + 'static,
    {
        let id = NEXT_ID.with(|n| {
            let cur = n.get();
            n.set(cur.wrapping_add(1).max(1));
            cur
        });
        let inner = Arc::new(Inner {
            id,
            state: Mutex::new(State { pending: VecDeque::new(), phase: Phase::Idle }),
        });
        let weak = Arc::downgrade(&inner);
        let handler = Rc::new(RefCell::new(Some(each)));
        let starter: Rc<dyn Fn()> = Rc::new(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let Some(mut each) = handler.borrow_mut().take() else {
                return;
            };
            struct CloseOnDrop<T>(Option<Arc<Inner<T>>>);
            impl<T> Drop for CloseOnDrop<T> {
                fn drop(&mut self) {
                    if let Some(inner) = self.0.take() {
                        let dropped = {
                            let mut st = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                            st.phase = Phase::Closed;
                            std::mem::take(&mut st.pending)
                        };
                        remove_starter(inner.id);
                        drop(dropped);
                    }
                }
            }
            let slot = Rc::clone(&handler);
            wasm_bindgen_futures::spawn_local(async move {
                let mut close_guard = CloseOnDrop(Some(Arc::clone(&inner)));
                loop {
                    let next = {
                        let mut st = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                        if matches!(st.phase, Phase::Closed) {
                            None
                        } else if let Some(item) = st.pending.pop_front() {
                            Some(item)
                        } else {
                            // Restore `each` before marking `Idle` so the next synchronous `send`
                            // always observes it present.
                            *slot.borrow_mut() = Some(each);
                            st.phase = Phase::Idle;
                            close_guard.0 = None;
                            return;
                        }
                    };
                    let Some(item) = next else { return };
                    if each(item).await.is_break() { return; }
                }
            });
        });
        STARTERS.with_borrow_mut(|map| {
            map.insert(id, starter);
        });
        inner
    }

    impl<T: Send + 'static> Inner<T> {
        pub(super) fn send(&self, value: T) -> Result<(), SendError<T>> {
            let start = {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                match st.phase {
                    Phase::Closed => return Err(SendError(value)),
                    Phase::Running => {
                        st.pending.push_back(value);
                        false
                    }
                    Phase::Idle => {
                        st.pending.push_back(value);
                        st.phase = Phase::Running;
                        true
                    }
                }
            };
            if start {
                let starter = STARTERS.with_borrow(|map| map.get(&self.id).cloned());
                if let Some(starter) = starter {
                    starter();
                } else {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.phase = Phase::Closed;
                    if let Some(back) = st.pending.pop_back() {
                        return Err(SendError(back));
                    }
                }
            }
            Ok(())
        }
    }
}

/// Latest-wins async request matching `rune_core::Latest<T>`: supersedes earlier requests, drops
/// stale answers, and wakes `waker` once when a fresh answer lands.
pub struct AsyncLatest<T: Send + 'static> {
    #[cfg(not(target_arch = "wasm32"))]
    inner: rune_core::Latest<T>,
    #[cfg(target_arch = "wasm32")]
    inner: web_latest::WebLatest<T>,
}

impl<T: Send + 'static> Default for AsyncLatest<T> {
    fn default() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self { inner: rune_core::Latest::default() }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self { inner: web_latest::WebLatest::new(None) }
        }
    }
}

impl<T: Send + 'static> AsyncLatest<T> {
    pub fn new(waker: Waker) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self { inner: rune_core::Latest::new(waker) }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self { inner: web_latest::WebLatest::new(Some(waker)) }
        }
    }

    pub fn debounce(mut self, wait: Duration) -> Self {
        self.inner = self.inner.debounce(wait);
        self
    }

    pub fn set_waker(&self, waker: Waker) {
        self.inner.set_waker(waker);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn request<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        self.inner.request(input, move |k| block_on_fast(work(k)));
    }

    #[cfg(target_arch = "wasm32")]
    pub fn request<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + 'static,
        Fut: Future<Output = T> + 'static,
    {
        self.inner.request_opt(None, input, |k| async move { Some(work(k).await) });
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn request_opt<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + Send + 'static,
        Fut: Future<Output = Option<T>> + Send + 'static,
    {
        self.inner.request_opt(input, move |k| block_on_fast(work(k)));
    }

    #[cfg(target_arch = "wasm32")]
    pub fn request_opt<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + 'static,
        Fut: Future<Output = Option<T>> + 'static,
    {
        self.inner.request_opt(None, input, work);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn request_if_changed<K, F, Fut>(&self, key: &K, work: F)
    where
        K: Clone + PartialEq + Send + 'static,
        F: FnOnce(K) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        self.inner.request_if_changed(key, move |k| block_on_fast(work(k)));
    }

    #[cfg(target_arch = "wasm32")]
    pub fn request_if_changed<K, F, Fut>(&self, key: &K, work: F)
    where
        K: Clone + PartialEq + Send + 'static,
        F: FnOnce(K) -> Fut + 'static,
        Fut: Future<Output = T> + 'static,
    {
        self.inner.request_if_changed(key, work);
    }

    pub fn take(&self) -> Option<T> {
        self.inner.take()
    }

    pub fn is_pending(&self) -> bool {
        self.inner.is_pending()
    }

    pub fn has_ready(&self) -> bool {
        self.inner.has_ready()
    }

    pub fn is_busy(&self) -> bool {
        self.inner.is_busy()
    }

    pub fn cancel(&self) {
        self.inner.cancel();
    }
}

#[cfg(target_arch = "wasm32")]
mod web_latest {
    use std::any::Any;
    use std::future::Future;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use rune_core::Waker;

    enum Request<T> {
        Settled(Option<T>),
        Running(u64),
    }

    struct State<T> {
        seq: u64,
        request: Request<T>,
        key: Option<Box<dyn Any + Send>>,
        waker: Option<Waker>,
        cancel_waker: Option<std::task::Waker>,
    }

    async fn run_while_current<T, Fut: Future>(state: &Arc<Mutex<State<T>>>, attempt: u64, fut: Fut) -> Option<Fut::Output> {
        let mut fut = std::pin::pin!(fut);
        std::future::poll_fn(|cx| {
            let current = {
                let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                if matches!(st.request, Request::Running(a) if a == attempt) {
                    st.cancel_waker = Some(cx.waker().clone());
                    true
                } else {
                    false
                }
            };
            if !current { return std::task::Poll::Ready(None); }
            match fut.as_mut().poll(cx) {
                std::task::Poll::Ready(out) => std::task::Poll::Ready(Some(out)),
                std::task::Poll::Pending => std::task::Poll::Pending,
            }
        })
        .await
    }

    pub(super) struct WebLatest<T: Send + 'static> {
        state: Arc<Mutex<State<T>>>,
        debounce: Duration,
    }

    impl<T: Send + 'static> WebLatest<T> {
        pub(super) fn new(waker: Option<Waker>) -> Self {
            Self {
                state: Arc::new(Mutex::new(State {
                    seq: 0,
                    request: Request::Settled(None),
                    key: None,
                    waker,
                    cancel_waker: None,
                })),
                debounce: Duration::ZERO,
            }
        }

        pub(super) fn debounce(mut self, wait: Duration) -> Self {
            self.debounce = wait;
            self
        }

        pub(super) fn set_waker(&self, waker: Waker) {
            let old = self.state.lock().unwrap_or_else(PoisonError::into_inner).waker.replace(waker);
            drop(old);
        }

        pub(super) fn request_if_changed<K, F, Fut>(&self, key: &K, work: F)
        where
            K: Clone + PartialEq + Send + 'static,
            F: FnOnce(K) -> Fut + 'static,
            Fut: Future<Output = T> + 'static,
        {
            let same = {
                let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.key.as_ref().and_then(|k| k.downcast_ref::<K>()).is_some_and(|last| last == key)
            };
            if same {
                return;
            }
            self.request_opt(Some(Box::new(key.clone())), key.clone(), |k| async move { Some(work(k).await) });
        }

        pub(super) fn request_opt<K, F, Fut>(&self, key: Option<Box<dyn Any + Send>>, input: K, work: F)
        where
            K: Send + 'static,
            F: FnOnce(K) -> Fut + 'static,
            Fut: Future<Output = Option<T>> + 'static,
        {
            let (attempt, old_key, old_req, old_cw) = {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.seq = st.seq.wrapping_add(1);
                let attempt = st.seq;
                let old_key = std::mem::replace(&mut st.key, key);
                let old_req = std::mem::replace(&mut st.request, Request::Running(attempt));
                (attempt, old_key, old_req, st.cancel_waker.take())
            };
            let state = Arc::clone(&self.state);
            let debounce = self.debounce;
            struct ClearOnDrop<T>(Option<(Arc<Mutex<State<T>>>, u64)>);
            impl<T> Drop for ClearOnDrop<T> {
                fn drop(&mut self) {
                    let Some((state, attempt)) = self.0.take() else { return };
                    let (old_key, old_cw, wake) = {
                        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                        if matches!(st.request, Request::Running(a) if a == attempt) {
                            st.request = Request::Settled(None);
                            (st.key.take(), st.cancel_waker.take(), st.waker.clone())
                        } else {
                            (None, None, None)
                        }
                    };
                    drop((old_key, old_cw));
                    if let Some(wake) = wake { wake(); }
                }
            }
            wasm_bindgen_futures::spawn_local(async move {
                let mut clear_guard = ClearOnDrop(Some((Arc::clone(&state), attempt)));
                if !debounce.is_zero() && run_while_current(&state, attempt, super::sleep_async(debounce)).await.is_none() {
                    clear_guard.0 = None;
                    drop((work, input));
                    return;
                }
                let still_current = matches!(
                    state.lock().unwrap_or_else(PoisonError::into_inner).request,
                    Request::Running(a) if a == attempt
                );
                if !still_current {
                    clear_guard.0 = None;
                    drop((work, input));
                    return;
                }
                let Some(out) = run_while_current(&state, attempt, work(input)).await else {
                    clear_guard.0 = None;
                    return;
                };
                let (waker, stale, old_cw) = {
                    let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                    if matches!(st.request, Request::Running(a) if a == attempt) {
                        let wake = out.is_some().then(|| st.waker.clone()).flatten();
                        st.request = Request::Settled(out);
                        (wake, None, st.cancel_waker.take())
                    } else {
                        (None, out, None)
                    }
                };
                clear_guard.0 = None;
                drop((stale, old_cw));
                if let Some(wake) = waker { wake(); }
            });
            drop((old_key, old_req));
            if let Some(w) = old_cw { w.wake(); }
        }

        pub(super) fn take(&self) -> Option<T> {
            match &mut self.state.lock().unwrap_or_else(PoisonError::into_inner).request {
                Request::Settled(answer) => answer.take(),
                Request::Running(_) => None,
            }
        }

        pub(super) fn is_pending(&self) -> bool {
            matches!(self.state.lock().unwrap_or_else(PoisonError::into_inner).request, Request::Running(_))
        }

        pub(super) fn has_ready(&self) -> bool {
            matches!(self.state.lock().unwrap_or_else(PoisonError::into_inner).request, Request::Settled(Some(_)))
        }

        pub(super) fn is_busy(&self) -> bool {
            !matches!(self.state.lock().unwrap_or_else(PoisonError::into_inner).request, Request::Settled(None))
        }

        pub(super) fn cancel(&self) {
            let (old_key, old_req, old_cw) = {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                (st.key.take(), std::mem::replace(&mut st.request, Request::Settled(None)), st.cancel_waker.take())
            };
            drop((old_key, old_req));
            if let Some(w) = old_cw { w.wake(); }
        }
    }

    impl<T: Send + 'static> Drop for WebLatest<T> {
        fn drop(&mut self) {
            let (old_key, old_req, waker, old_cw) = {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                (st.key.take(), std::mem::replace(&mut st.request, Request::Settled(None)), st.waker.take(), st.cancel_waker.take())
            };
            drop((old_key, old_req, waker));
            if let Some(w) = old_cw { w.wake(); }
        }
    }
}
