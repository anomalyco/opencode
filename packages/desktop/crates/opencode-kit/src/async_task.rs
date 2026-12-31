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

#[cfg(target_arch = "wasm32")]
mod web;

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
    let mut out = None;
    {
        let fut = std::pin::pin!(Some(fut));
        native_signal::block_on_dyn(&mut native_signal::Task { fut, out: &mut out });
    }
    let Some(value) = out else {
        native_signal::missing_output();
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

    pub(super) trait DynTask {
        fn poll(&mut self, cx: &mut Context<'_>) -> Poll<()>;
        fn clear(&mut self);
    }

    pub(super) struct Task<'a, F: Future> {
        pub(super) fut: Pin<&'a mut Option<F>>,
        pub(super) out: &'a mut Option<F::Output>,
    }

    impl<F: Future> DynTask for Task<'_, F> {
        fn poll(&mut self, cx: &mut Context<'_>) -> Poll<()> {
            let Some(fut) = self.fut.as_mut().as_pin_mut() else {
                return Poll::Ready(());
            };
            match fut.poll(cx) {
                Poll::Ready(value) => {
                    *self.out = Some(value);
                    Poll::Ready(())
                }
                Poll::Pending => Poll::Pending,
            }
        }

        fn clear(&mut self) {
            self.fut.set(None);
        }
    }

    struct Clear<'a>(&'a mut dyn DynTask);

    impl Drop for Clear<'_> {
        fn drop(&mut self) {
            self.0.clear();
        }
    }

    #[must_use]
    struct Restore(Option<Cached>);

    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(entry) = self.0.take() {
                SIGNAL.try_with(|cell| drop(cell.replace(Some(entry)))).ok();
            }
        }
    }

    fn block_on_enter() -> Restore {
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

    #[cold]
    #[inline(never)]
    pub(super) fn missing_output() -> ! {
        unreachable!("block_on_dyn completed without output");
    }

    #[inline(never)]
    pub(super) fn block_on_dyn(task: &mut dyn DynTask) {
        // Acquire `restore` before `clear` so `task.clear()` drops the pinned future (including on
        // unwind) before `Restore` returns the waker to `SIGNAL`.
        let restore = block_on_enter();
        let clear = Clear(task);
        let Some((signal, waker)) = restore.0.as_ref() else {
            unreachable!("Restore initialized with Some");
        };
        // Clear any stale notification once with Acquire ordering before entering the poll loop.
        signal.notified.swap(false, Ordering::Acquire);
        let mut cx = Context::from_waker(waker);
        loop {
            match clear.0.poll(&mut cx) {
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

/// Spawns a type-erased future on `rune_core::task`'s shared foreground pool through a single
/// non-generic [`block_on_fast`] instantiation across all callers.
#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
pub fn spawn_boxed(name: &str, fut: BoxFuture<'static, ()>) -> std::io::Result<()> {
    rune_core::task::spawn(name, move || block_on_fast(fut))
}

/// Spawns a type-erased future on the browser microtask executor via `wasm_bindgen_futures::spawn_local`
/// without re-boxing `fut`.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub fn spawn_boxed(_name: &str, fut: BoxFuture<'static, ()>) -> std::io::Result<()> {
    web::spawn_boxed(fut);
    Ok(())
}

/// Spawns a type-erased background future on `rune_core::task`'s shared background pool through a
/// single non-generic [`block_on_fast`] instantiation across all callers.
#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
pub fn spawn_boxed_background(name: &str, fut: BoxFuture<'static, ()>) -> std::io::Result<()> {
    rune_core::task::spawn_background(name, move || block_on_fast(fut))
}

/// Spawns a type-erased background future on the browser microtask executor via
/// `wasm_bindgen_futures::spawn_local` without re-boxing `fut`.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub fn spawn_boxed_background(_name: &str, fut: BoxFuture<'static, ()>) -> std::io::Result<()> {
    web::spawn_boxed(fut);
    Ok(())
}

/// Spawns a type-erased future after `delay` on `rune_core::task`'s shared timer and worker pool
/// through a single non-generic [`block_on_fast`] instantiation across all callers.
#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
pub fn spawn_boxed_after(
    name: &str,
    delay: Duration,
    fut: BoxFuture<'static, ()>,
) -> std::io::Result<()> {
    rune_core::task::spawn_after(name, delay, move || block_on_fast(fut))
}

/// Spawns a type-erased future after `delay` using [`sleep_async`] on
/// `wasm_bindgen_futures::spawn_local` without re-boxing `fut`.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub fn spawn_boxed_after(
    _name: &str,
    delay: Duration,
    fut: BoxFuture<'static, ()>,
) -> std::io::Result<()> {
    web::spawn_after_boxed(delay, fut);
    Ok(())
}

/// Spawns `fut` on `rune_core::task`'s shared foreground pool.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_async<'a, F>(name: impl Into<Cow<'a, str>>, fut: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let name: Cow<'a, str> = name.into();
    spawn_boxed(&name, Box::pin(fut))
}

/// Spawns `fut` on the browser microtask executor via `wasm_bindgen_futures::spawn_local`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_async<'a, F>(name: impl Into<Cow<'a, str>>, fut: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + 'static,
{
    let _ = name;
    web::spawn_boxed(Box::pin(fut));
    Ok(())
}

/// Spawns background `fut` on `rune_core::task`'s shared background pool.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_async_background<'a, F>(name: impl Into<Cow<'a, str>>, fut: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let name: Cow<'a, str> = name.into();
    spawn_boxed_background(&name, Box::pin(fut))
}

/// Spawns background `fut` on the browser microtask executor via `wasm_bindgen_futures::spawn_local`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_async_background<'a, F>(name: impl Into<Cow<'a, str>>, fut: F) -> std::io::Result<()>
where
    F: Future<Output = ()> + 'static,
{
    let _ = name;
    web::spawn_boxed(Box::pin(fut));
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
    let name: Cow<'a, str> = name.into();
    spawn_boxed_after(&name, delay, Box::pin(fut))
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
    web::spawn_after_boxed(delay, Box::pin(fut));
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
    sleep_async_boxed(wait).await;
}

/// Outlined `wasm32` timer future so `ClearTimeout`, `Promise::new`, and `JsFuture` state
/// machines stay out of calling `async fn`s while keeping `Duration::ZERO` allocation-free.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
fn sleep_async_boxed(wait: Duration) -> BoxFuture<'static, ()> {
    Box::pin(async move {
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
    })
}

/// Sender for a serial async queue returned by [`async_queue`]. Dropping the last sender lets
/// pending items finish draining.
pub struct AsyncQueue<T> {
    #[cfg(not(target_arch = "wasm32"))]
    inner: rune_core::task::Queue<T>,
    #[cfg(target_arch = "wasm32")]
    inner: web::queue::Inner<T>,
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
    AsyncQueue { inner: web::queue::create(each) }
}

/// Type-erased native backing for [`AsyncLatest`] (mirroring `web::latest::WebLatest` on
/// `wasm32`) so all `AsyncLatest<T>` slots and request closures share one `rune_core::Latest`
/// and one `block_on_fast` instantiation instead of monomorphizing per answer/future type.
#[cfg(not(target_arch = "wasm32"))]
mod native_latest {
    use std::any::Any;
    use std::time::Duration;

    use rune_core::{Latest, Waker};

    use super::{BoxFuture, block_on_fast};

    pub(super) type BoxAnySend = Box<dyn Any + Send>;
    pub(super) type WorkFn = Box<dyn FnOnce() -> BoxFuture<'static, Option<BoxAnySend>> + Send>;

    #[inline(never)]
    pub(super) fn new(waker: Option<Waker>) -> Latest<BoxAnySend> {
        waker.map_or_else(Latest::default, Latest::new)
    }
    #[inline(never)]
    pub(super) fn debounce(inner: Latest<BoxAnySend>, wait: Duration) -> Latest<BoxAnySend> {
        inner.debounce(wait)
    }
    #[inline(never)]
    pub(super) fn set_waker(inner: &Latest<BoxAnySend>, waker: Waker) {
        inner.set_waker(waker);
    }
    #[inline(never)]
    pub(super) fn request_opt(inner: &Latest<BoxAnySend>, start: WorkFn) {
        inner.request_opt((), move |()| block_on_fast(start()));
    }
    #[inline(never)]
    pub(super) fn run_some(fut: BoxFuture<'static, BoxAnySend>) -> BoxAnySend {
        block_on_fast(fut)
    }
    #[inline(never)]
    pub(super) fn take(inner: &Latest<BoxAnySend>) -> Option<BoxAnySend> {
        inner.take()
    }
    #[inline(never)]
    pub(super) fn cancel(inner: &Latest<BoxAnySend>) {
        inner.cancel();
    }
    pub(super) fn box_any<T: Send + 'static>(value: T) -> BoxAnySend {
        Box::new(value)
    }
}

/// Latest-wins async request matching `rune_core::Latest<T>`: supersedes earlier requests, drops
/// stale answers, and wakes `waker` once when a fresh answer lands.
pub struct AsyncLatest<T: Send + 'static> {
    #[cfg(not(target_arch = "wasm32"))]
    inner: rune_core::Latest<native_latest::BoxAnySend>,
    #[cfg(not(target_arch = "wasm32"))]
    _marker: std::marker::PhantomData<std::sync::Arc<std::sync::Mutex<T>>>,
    #[cfg(target_arch = "wasm32")]
    inner: web::latest::WebLatest<T>,
}

impl<T: Send + 'static> Default for AsyncLatest<T> {
    fn default() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self { inner: native_latest::new(None), _marker: std::marker::PhantomData }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self { inner: web::latest::WebLatest::new(None) }
        }
    }
}

impl<T: Send + 'static> AsyncLatest<T> {
    pub fn new(waker: Waker) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self { inner: native_latest::new(Some(waker)), _marker: std::marker::PhantomData }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self { inner: web::latest::WebLatest::new(Some(waker)) }
        }
    }

    pub fn debounce(mut self, wait: Duration) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner = native_latest::debounce(self.inner, wait);
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.inner = self.inner.debounce(wait);
        }
        self
    }

    pub fn set_waker(&self, waker: Waker) {
        #[cfg(not(target_arch = "wasm32"))]
        native_latest::set_waker(&self.inner, waker);
        #[cfg(target_arch = "wasm32")]
        self.inner.set_waker(waker);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn request<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        let start: native_latest::WorkFn = Box::new(move || -> BoxFuture<'static, Option<native_latest::BoxAnySend>> {
            let fut = work(input);
            Box::pin(async move { Some(native_latest::box_any(fut.await)) })
        });
        native_latest::request_opt(&self.inner, start);
    }

    #[cfg(target_arch = "wasm32")]
    pub fn request<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + 'static,
        Fut: Future<Output = T> + 'static,
    {
        self.inner.request(None, input, work);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn request_opt<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + Send + 'static,
        Fut: Future<Output = Option<T>> + Send + 'static,
    {
        let start: native_latest::WorkFn = Box::new(move || -> BoxFuture<'static, Option<native_latest::BoxAnySend>> {
            let fut = work(input);
            Box::pin(async move { fut.await.map(native_latest::box_any) })
        });
        native_latest::request_opt(&self.inner, start);
    }

    #[cfg(target_arch = "wasm32")]
    pub fn request_opt<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + 'static,
        Fut: Future<Output = Option<T>> + 'static,
    {
        self.inner.request_opt(input, work);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn request_if_changed<K, F, Fut>(&self, key: &K, work: F)
    where
        K: Clone + PartialEq + Send + 'static,
        F: FnOnce(K) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        self.inner.request_if_changed(key, move |k| {
            let fut = work(k);
            native_latest::run_some(Box::pin(async move { native_latest::box_any(fut.await) }))
        });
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
        #[cfg(not(target_arch = "wasm32"))]
        {
            native_latest::take(&self.inner)?.downcast::<T>().ok().map(|value| *value)
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.inner.take()
        }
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
        #[cfg(not(target_arch = "wasm32"))]
        native_latest::cancel(&self.inner);
        #[cfg(target_arch = "wasm32")]
        self.inner.cancel();
    }
}
