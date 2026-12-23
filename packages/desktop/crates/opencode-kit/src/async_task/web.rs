//! `wasm32` async task runners backed by a single type-erased `wasm_bindgen_futures::spawn_local`
//! entry point so `AsyncQueue`, `AsyncLatest`, and `spawn_async*` share one executor state machine
//! instead of monomorphizing one per caller closure/future/output type.

use std::time::Duration;

use super::{BoxFuture, sleep_async};

/// Spawns a type-erased `!Send` future on the browser microtask executor (single `spawn_local`
/// monomorphization shared across all `opencode_kit::async_task` `wasm32` entry points).
#[inline(never)]
pub(super) fn spawn_boxed(fut: BoxFuture<'static, ()>) {
    wasm_bindgen_futures::spawn_local(fut);
}

/// Spawns a type-erased `!Send` future after `delay` using [`sleep_async`].
#[inline(never)]
pub(super) fn spawn_after_boxed(delay: Duration, fut: BoxFuture<'static, ()>) {
    spawn_boxed(Box::pin(async move {
        sleep_async(delay).await;
        fut.await;
    }));
}

pub(super) mod queue {
    use std::any::Any;
    use std::cell::{Cell, RefCell};
    use std::future::Future;
    use std::marker::PhantomData;
    use std::ops::ControlFlow;
    use std::rc::Rc;
    use std::sync::mpsc::SendError;
    use std::sync::{Arc, Mutex, PoisonError};

    use rustc_hash::FxHashMap;

    use super::super::BoxFuture;

    type BoxItem = Box<dyn Any + Send>;
    type HandlerFn = Box<dyn FnMut(BoxItem) -> BoxFuture<'static, ControlFlow<()>>>;

    thread_local! {
        // Keeps `!Send` handlers in thread-local storage so `AsyncQueue<T>` stays `Send + Sync`
        // matching native `rune_core::task::Queue<T>`.
        static STARTERS: RefCell<FxHashMap<u64, Rc<dyn Fn()>>> = RefCell::new(FxHashMap::default());
        static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    }

    /// Explicit drain lifecycle for a browser `AsyncQueue`.
    enum Phase {
        Idle,
        Running,
        Closed,
    }

    /// Maximum empty `Vec` slot capacity retained across idle queue boundaries.
    const MAX_IDLE_CAP: usize = 64;

    struct State {
        pending: Vec<BoxItem>,
        phase: Phase,
    }

    struct RawInner {
        id: u64,
        state: Mutex<State>,
    }

    impl Drop for RawInner {
        fn drop(&mut self) {
            remove_starter(self.id);
        }
    }

    struct CloseOnDrop(Option<Arc<RawInner>>);

    impl CloseOnDrop {
        fn close(&mut self) {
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

    impl Drop for CloseOnDrop {
        fn drop(&mut self) {
            self.close();
        }
    }

    /// Typed handle around a single non-generic queue implementation (`Send + Sync` when `T: Send`).
    pub(in crate::async_task) struct Inner<T> {
        raw: Arc<RawInner>,
        _marker: PhantomData<Arc<Mutex<T>>>,
    }

    impl<T> Clone for Inner<T> {
        fn clone(&self) -> Self {
            Self { raw: Arc::clone(&self.raw), _marker: PhantomData }
        }
    }

    fn remove_starter(id: u64) {
        STARTERS.try_with(|map| map.borrow_mut().remove(&id)).ok();
    }

    #[cold]
    #[inline(never)]
    fn break_future() -> BoxFuture<'static, ControlFlow<()>> {
        Box::pin(std::future::ready(ControlFlow::Break(())))
    }

    #[cold]
    #[inline(never)]
    fn mismatched_item() -> ! {
        unreachable!("web_queue returned item of mismatched type")
    }

    #[inline(never)]
    fn create_raw(each: HandlerFn) -> Arc<RawInner> {
        let id = NEXT_ID.with(|n| {
            let cur = n.get();
            n.set(cur.wrapping_add(1).max(1));
            cur
        });
        let inner = Arc::new(RawInner {
            id,
            state: Mutex::new(State { pending: Vec::new(), phase: Phase::Idle }),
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
            let slot = Rc::clone(&handler);
            super::spawn_boxed(Box::pin(async move {
                let mut batch = Vec::new();
                let mut close_guard = CloseOnDrop(Some(Arc::clone(&inner)));
                loop {
                    let closed = {
                        let mut st = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                        if matches!(st.phase, Phase::Closed) {
                            true
                        } else if st.pending.is_empty() {
                            if batch.capacity() <= MAX_IDLE_CAP
                                && (st.pending.capacity() < batch.capacity()
                                    || st.pending.capacity() > MAX_IDLE_CAP)
                            {
                                std::mem::swap(&mut st.pending, &mut batch);
                            }
                            // Restore `each` before marking `Idle` so the next synchronous `send`
                            // always observes it present.
                            *slot.borrow_mut() = Some(each);
                            st.phase = Phase::Idle;
                            close_guard.0 = None;
                            return;
                        } else {
                            std::mem::swap(&mut st.pending, &mut batch);
                            false
                        }
                    };
                    if closed {
                        return;
                    }
                    for item in batch.drain(..) {
                        if each(item).await.is_break() {
                            // Mark `Closed` before `Drain` drops any remaining queued items.
                            close_guard.close();
                            return;
                        }
                    }
                    if batch.capacity() > MAX_IDLE_CAP {
                        batch.shrink_to(MAX_IDLE_CAP);
                    }
                }
            }));
        });
        STARTERS.with_borrow_mut(|map| {
            map.insert(id, starter);
        });
        inner
    }

    #[inline(never)]
    fn send_raw(inner: &RawInner, value: BoxItem) -> Result<(), BoxItem> {
        let start = {
            let mut st = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
            match st.phase {
                Phase::Closed => return Err(value),
                Phase::Running => {
                    st.pending.push(value);
                    false
                }
                Phase::Idle => {
                    st.pending.push(value);
                    st.phase = Phase::Running;
                    true
                }
            }
        };
        if start {
            let starter = STARTERS.with_borrow(|map| map.get(&inner.id).cloned());
            if let Some(starter) = starter {
                starter();
            } else {
                let mut st = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.phase = Phase::Closed;
                if let Some(back) = st.pending.pop() {
                    return Err(back);
                }
            }
        }
        Ok(())
    }

    pub(in crate::async_task) fn create<T, F, Fut>(mut each: F) -> Inner<T>
    where
        T: Send + 'static,
        F: FnMut(T) -> Fut + 'static,
        Fut: Future<Output = ControlFlow<()>> + 'static,
    {
        let erased: HandlerFn =
            Box::new(move |item: BoxItem| -> BoxFuture<'static, ControlFlow<()>> {
                let Ok(value) = item.downcast::<T>() else {
                    return break_future();
                };
                Box::pin(each(*value))
            });
        Inner { raw: create_raw(erased), _marker: PhantomData }
    }

    impl<T: Send + 'static> Inner<T> {
        pub(in crate::async_task) fn send(&self, value: T) -> Result<(), SendError<T>> {
            let Err(boxed) = send_raw(&self.raw, Box::new(value)) else {
                return Ok(());
            };
            match boxed.downcast::<T>() {
                Ok(value) => Err(SendError(*value)),
                Err(_) => mismatched_item(),
            }
        }
    }
}

pub(super) mod latest {
    use std::any::Any;
    use std::future::Future;
    use std::marker::PhantomData;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use rune_core::Waker;

    use super::super::{BoxFuture, sleep_async};

    type BoxAnySend = Box<dyn Any + Send>;
    type WorkFn = Box<dyn FnOnce() -> BoxFuture<'static, Option<BoxAnySend>>>;

    enum Request {
        Settled(Option<BoxAnySend>),
        Running(u64),
    }

    struct State {
        seq: u64,
        request: Request,
        key: Option<BoxAnySend>,
        waker: Option<Waker>,
        cancel_waker: Option<std::task::Waker>,
    }

    struct ClearOnDrop(Option<(Arc<Mutex<State>>, u64)>);

    impl Drop for ClearOnDrop {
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

    fn box_any<T: Send + 'static>(value: T) -> BoxAnySend {
        Box::new(value)
    }

    #[inline(never)]
    fn register_cancel_waker(state: &Mutex<State>, attempt: u64, cx: &std::task::Context<'_>) -> bool {
        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(st.request, Request::Running(a) if a == attempt) {
            st.cancel_waker = Some(cx.waker().clone());
            true
        } else {
            false
        }
    }

    async fn run_while_current<Fut: Future>(
        state: &Mutex<State>,
        attempt: u64,
        fut: Fut,
    ) -> Option<Fut::Output> {
        let mut fut = std::pin::pin!(fut);
        std::future::poll_fn(|cx| {
            if !register_cancel_waker(state, attempt, cx) {
                return std::task::Poll::Ready(None);
            }
            fut.as_mut().poll(cx).map(Some)
        })
        .await
    }

    #[inline(never)]
    fn new_state(waker: Option<Waker>) -> Arc<Mutex<State>> {
        Arc::new(Mutex::new(State {
            seq: 0,
            request: Request::Settled(None),
            key: None,
            waker,
            cancel_waker: None,
        }))
    }

    #[inline(never)]
    fn set_waker_raw(state: &Mutex<State>, waker: Waker) {
        let old = state.lock().unwrap_or_else(PoisonError::into_inner).waker.replace(waker);
        drop(old);
    }

    #[inline(never)]
    fn request_raw(
        shared: &Arc<Mutex<State>>,
        debounce: Duration,
        key: Option<BoxAnySend>,
        start: WorkFn,
    ) {
        let (attempt, old_key, old_req, old_cw) = {
            let mut st = shared.lock().unwrap_or_else(PoisonError::into_inner);
            st.seq = st.seq.wrapping_add(1);
            let attempt = st.seq;
            let old_key = std::mem::replace(&mut st.key, key);
            let old_req = std::mem::replace(&mut st.request, Request::Running(attempt));
            (attempt, old_key, old_req, st.cancel_waker.take())
        };
        let state = Arc::clone(shared);
        super::spawn_boxed(Box::pin(async move {
            let mut clear_guard = ClearOnDrop(Some((Arc::clone(&state), attempt)));
            if !debounce.is_zero()
                && run_while_current(&state, attempt, sleep_async(debounce)).await.is_none()
            {
                clear_guard.0 = None;
                drop(start);
                return;
            }
            let still_current = matches!(
                state.lock().unwrap_or_else(PoisonError::into_inner).request,
                Request::Running(a) if a == attempt
            );
            if !still_current {
                clear_guard.0 = None;
                drop(start);
                return;
            }
            let Some(out) = run_while_current(&state, attempt, start()).await else {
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
        }));
        drop((old_key, old_req));
        if let Some(w) = old_cw { w.wake(); }
    }

    #[inline(never)]
    fn take_raw(state: &Mutex<State>) -> Option<BoxAnySend> {
        match &mut state.lock().unwrap_or_else(PoisonError::into_inner).request {
            Request::Settled(answer) => answer.take(),
            Request::Running(_) => None,
        }
    }

    #[inline(never)]
    fn is_pending_raw(state: &Mutex<State>) -> bool {
        matches!(state.lock().unwrap_or_else(PoisonError::into_inner).request, Request::Running(_))
    }
    #[inline(never)]
    fn has_ready_raw(state: &Mutex<State>) -> bool {
        matches!(state.lock().unwrap_or_else(PoisonError::into_inner).request, Request::Settled(Some(_)))
    }
    #[inline(never)]
    fn is_busy_raw(state: &Mutex<State>) -> bool {
        !matches!(state.lock().unwrap_or_else(PoisonError::into_inner).request, Request::Settled(None))
    }

    #[inline(never)]
    fn matches_key_raw(state: &Mutex<State>, same: &dyn Fn(&(dyn Any + Send + 'static)) -> bool) -> bool {
        let st = state.lock().unwrap_or_else(PoisonError::into_inner);
        st.key.as_deref().is_some_and(same)
    }

    #[inline(never)]
    fn clear_raw(state: &Mutex<State>, drop_waker: bool) {
        let (old_key, old_req, waker, old_cw) = {
            let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
            let waker = drop_waker.then(|| st.waker.take()).flatten();
            (st.key.take(), std::mem::replace(&mut st.request, Request::Settled(None)), waker, st.cancel_waker.take())
        };
        drop((old_key, old_req, waker));
        if let Some(w) = old_cw { w.wake(); }
    }

    /// Typed handle around a single non-generic latest-wins runner (`Send + Sync` since `T: Send`).
    pub(in crate::async_task) struct WebLatest<T: Send + 'static> {
        state: Arc<Mutex<State>>,
        debounce: Duration,
        _marker: PhantomData<Arc<Mutex<T>>>,
    }

    impl<T: Send + 'static> WebLatest<T> {
        pub(in crate::async_task) fn new(waker: Option<Waker>) -> Self {
            Self { state: new_state(waker), debounce: Duration::ZERO, _marker: PhantomData }
        }
        pub(in crate::async_task) fn debounce(mut self, wait: Duration) -> Self {
            self.debounce = wait;
            self
        }
        pub(in crate::async_task) fn set_waker(&self, waker: Waker) { set_waker_raw(&self.state, waker); }

        pub(in crate::async_task) fn request<K, F, Fut>(
            &self,
            key: Option<BoxAnySend>,
            input: K,
            work: F,
        ) where
            K: Send + 'static,
            F: FnOnce(K) -> Fut + 'static,
            Fut: Future<Output = T> + 'static,
        {
            let start: WorkFn = Box::new(move || -> BoxFuture<'static, Option<BoxAnySend>> {
                Box::pin(async move { Some(box_any(work(input).await)) })
            });
            request_raw(&self.state, self.debounce, key, start);
        }

        pub(in crate::async_task) fn request_opt<K, F, Fut>(&self, input: K, work: F)
        where
            K: Send + 'static,
            F: FnOnce(K) -> Fut + 'static,
            Fut: Future<Output = Option<T>> + 'static,
        {
            let start: WorkFn = Box::new(move || -> BoxFuture<'static, Option<BoxAnySend>> {
                let fut = work(input);
                Box::pin(async move { fut.await.map(box_any) })
            });
            request_raw(&self.state, self.debounce, None, start);
        }

        pub(in crate::async_task) fn request_if_changed<K, F, Fut>(&self, key: &K, work: F)
        where
            K: Clone + PartialEq + Send + 'static,
            F: FnOnce(K) -> Fut + 'static,
            Fut: Future<Output = T> + 'static,
        {
            if matches_key_raw(&self.state, &|last| {
                last.downcast_ref::<K>().is_some_and(|prev| prev == key)
            }) {
                return;
            }
            self.request(Some(box_any(key.clone())), key.clone(), work);
        }

        pub(in crate::async_task) fn take(&self) -> Option<T> {
            take_raw(&self.state)?.downcast::<T>().ok().map(|value| *value)
        }

        pub(in crate::async_task) fn is_pending(&self) -> bool { is_pending_raw(&self.state) }
        pub(in crate::async_task) fn has_ready(&self) -> bool { has_ready_raw(&self.state) }
        pub(in crate::async_task) fn is_busy(&self) -> bool { is_busy_raw(&self.state) }
        pub(in crate::async_task) fn cancel(&self) { clear_raw(&self.state, false); }
    }

    impl<T: Send + 'static> Drop for WebLatest<T> {
        fn drop(&mut self) { clear_raw(&self.state, true); }
    }
}
