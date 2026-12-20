//! Bounded-memory parallel JSON envelope decoding for large message arrays.
//!
//! Assistant, compaction, shell, and notice envelopes decode purely in memory (with only
//! thread-safe weak interning and thread-local `zstd` compression), so batches of `>= 256 KiB`
//! with at least two envelopes decode across scoped/pooled worker threads using
//! largest-processing-time-first (LPT) scheduling to avoid tail stragglers.
//!
//! User envelopes update process-global metadata stores (`forget_inbox_payload`,
//! `record_user_files_from_wire`, `set_user_*`, `mention::set_user_*`). Workers validate `"user"`
//! syntax and `metadata` without mutating global state and return [`RawEnvelope::DeferredUser`].
//! The calling thread merges slots in input order: [`decode_str_slice`] returns `None` if any
//! element fails (before hydrating any user) so `parse_wire_page` falls back to `PageVisitor` for
//! exact document-relative diagnostics, while [`BatchPool::finish_batch`] stops at the first error
//! in input order so duplicate-ID last-writer-wins ordering and error precedence are preserved.

use super::envelope::{ParsedEnvelope, parse_envelope_str};

#[cfg(not(target_arch = "wasm32"))]
pub(super) const PARALLEL_MIN_BYTES: usize = 256 * 1024;
#[cfg(not(target_arch = "wasm32"))]
/// Caps parallelized live-page item count so `ranges` and intermediate inline `RawEnvelope`
/// allocations (including preallocated and worker-local vectors) stay bounded to a fixed small
/// count even on dense tiny-element arrays (e.g. `[null, ...]`).
pub(super) const MAX_PARALLEL_PAGE_ITEMS: usize = 4_096;
/// Per-buffer flush threshold (`3.75 MiB`), leaving `256 KiB` of headroom below
/// `MAX_RETAINED_BATCH` (`4 MiB`) so typical messages (`<= 256 KiB`) do not push a retained buffer
/// past `4 MiB` and trigger power-of-two doubling. Because [`BatchPool`] double-buffers one
/// in-flight batch against the caller's next batch, normal retained capacity stays `<= 8 MiB`
/// across both buffers (a single oversized element may transiently exceed the threshold).
pub(super) const PARALLEL_BATCH_BYTES: usize = 4 * 1024 * 1024 - 256 * 1024;
pub(super) const PARALLEL_BATCH_ITEMS: usize = 128;
pub(super) const MAX_RETAINED_BATCH: usize = 4 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_RETAINED_SCRATCH: usize = 128 * 1024;

#[inline]
pub(super) fn parse_envelope_bytes(
    bytes: &[u8],
) -> Result<Option<ParsedEnvelope>, serde_json::Error> {
    crate::json::parse_utf8_with(bytes, |clean| Ok(parse_envelope_str(clean)?.0))
}

#[cfg(target_arch = "wasm32")]
pub(super) struct BatchPool {
    _private: (),
}

#[cfg(target_arch = "wasm32")]
impl BatchPool {
    pub(super) fn new() -> Self {
        Self { _private: () }
    }

    pub(super) fn submit_batch(
        &mut self,
        buf: &mut Vec<u8>,
        ranges: &mut Vec<(usize, usize)>,
        mut emit: impl FnMut(Option<ParsedEnvelope>),
    ) -> Result<(), serde_json::Error> {
        let res = decode_bytes_seq(buf, ranges, &mut emit);
        reset_batch(buf, ranges);
        res
    }

    pub(super) fn flush_batch(
        &mut self,
        buf: &mut Vec<u8>,
        ranges: &mut Vec<(usize, usize)>,
        emit: impl FnMut(Option<ParsedEnvelope>),
    ) -> Result<(), serde_json::Error> {
        if ranges.is_empty() {
            return Ok(());
        }
        self.submit_batch(buf, ranges, emit)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::{BatchPool, decode_shared_slice, decode_str_slice};

fn decode_bytes_seq(
    buf: &[u8],
    ranges: &[(usize, usize)],
    mut emit: impl FnMut(Option<ParsedEnvelope>),
) -> Result<(), serde_json::Error> {
    for &(start, end) in ranges {
        emit(parse_envelope_bytes(&buf[start..end])?);
    }
    Ok(())
}

fn reset_batch(buf: &mut Vec<u8>, ranges: &mut Vec<(usize, usize)>) {
    buf.clear();
    if buf.capacity() > MAX_RETAINED_BATCH {
        buf.shrink_to(MAX_RETAINED_BATCH);
    }
    ranges.clear();
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::num::NonZeroUsize;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
    use std::thread::{Builder, JoinHandle, ScopedJoinHandle};
    use std::time::Duration;

    use rune_core::time::Instant;

    use super::super::envelope::{
        ParsedEnvelope, RawEnvelope, parse_envelope_parallel, parse_envelope_str,
    };
    use super::{MAX_RETAINED_SCRATCH, PARALLEL_MIN_BYTES, decode_bytes_seq, parse_envelope_bytes, reset_batch};

    /// Caps total decoding threads (calling thread + spawned workers) for a single call, and
    /// bounds concurrent spawned workers across all in-flight fixture and live-page decodes to
    /// `MAX_WORKERS` (`MAX_THREADS - 1`) so multi-tab restores cannot multiply transient OS
    /// threads or thread-local `zstd` compression contexts.
    const MAX_THREADS: usize = 6;
    const MAX_WORKERS: usize = MAX_THREADS - 1;

    static ACTIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);

    struct WorkerPermits(usize);

    impl WorkerPermits {
        fn try_acquire(want: usize) -> Self {
            if want == 0 {
                return Self(0);
            }
            loop {
                let cur = ACTIVE_WORKERS.load(Ordering::Acquire);
                let take = MAX_WORKERS.saturating_sub(cur).min(want);
                if take == 0 {
                    return Self(0);
                }
                if ACTIVE_WORKERS
                    .compare_exchange_weak(cur, cur + take, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                {
                    return Self(take);
                }
            }
        }

        fn release_count(&mut self, count: usize) {
            let drop_n = count.min(self.0);
            if drop_n > 0 {
                self.0 -= drop_n;
                ACTIVE_WORKERS.fetch_sub(drop_n, Ordering::Release);
            }
        }

        fn absorb(&mut self, mut other: Self) {
            self.0 += other.0;
            other.0 = 0;
        }

        fn take_one(&mut self) -> Option<Self> {
            if self.0 == 0 { return None; }
            self.0 -= 1;
            Some(Self(1))
        }
    }

    impl Drop for WorkerPermits {
        fn drop(&mut self) {
            if self.0 > 0 {
                ACTIVE_WORKERS.fetch_sub(self.0, Ordering::Release);
            }
        }
    }

    type SlotResult = Result<RawEnvelope, serde_json::Error>;

    #[inline]
    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(PoisonError::into_inner) }

    #[inline]
    fn thread_budget(items: usize) -> usize {
        std::thread::available_parallelism().map_or(1, NonZeroUsize::get).min(MAX_THREADS).min(items)
    }

    fn parallel_worker_count(ranges: &[(usize, usize)]) -> usize {
        let data_bytes: usize = ranges.iter().map(|&(s, e)| e - s).sum();
        if data_bytes >= PARALLEL_MIN_BYTES && ranges.len() >= 2 { thread_budget(ranges.len()).saturating_sub(1) } else { 0 }
    }

    fn build_lpt_order(ranges: &[(usize, usize)], order: &mut Vec<usize>) {
        order.clear();
        order.extend(0..ranges.len());
        order.sort_unstable_by(|&a, &b| (ranges[b].1 - ranges[b].0).cmp(&(ranges[a].1 - ranges[a].0)));
    }

    fn scatter_results(
        len: usize,
        collected: Vec<(usize, SlotResult)>,
    ) -> Vec<Option<SlotResult>> {
        let mut ordered: Vec<Option<SlotResult>> = Vec::with_capacity(len);
        ordered.resize_with(len, || None);
        for (idx, res) in collected {
            ordered[idx] = Some(res);
        }
        ordered
    }

    fn emit_ordered_str(
        text: &str,
        ranges: &[(usize, usize)],
        ordered: Vec<Option<SlotResult>>,
        mut emit: impl FnMut(Option<ParsedEnvelope>),
    ) -> Option<()> {
        if ordered.iter().any(|slot| !matches!(slot, Some(Ok(_)))) { return None; }
        for (idx, slot) in ordered.into_iter().enumerate() {
            match slot?.ok()? {
                RawEnvelope::Ready(opt) => emit(opt),
                RawEnvelope::DeferredUser => emit(parse_envelope_str(&text[ranges[idx].0..ranges[idx].1]).ok()?.0),
            }
        }
        Some(())
    }

    /// Decodes `ranges` within already-UTF-8-validated, surrogate-sanitized `text` in parallel
    /// (zero copy of `text`). Returns `None` without calling `emit` or hydrating any `"user"`
    /// envelope when the page is below the parallel threshold or when any element fails to parse,
    /// letting `parse_wire_page` fall back to sequential `PageVisitor` with original coordinates.
    pub(crate) fn decode_str_slice(
        text: &str,
        ranges: &[(usize, usize)],
        emit: impl FnMut(Option<ParsedEnvelope>),
    ) -> Option<()> {
        let want_workers = parallel_worker_count(ranges);
        if want_workers == 0 { return None; }
        let mut permits = WorkerPermits::try_acquire(want_workers);
        if permits.0 == 0 { return None; }

        let mut order = Vec::with_capacity(ranges.len());
        build_lpt_order(ranges, &mut order);
        let next = AtomicUsize::new(0);
        let collected = Mutex::new(Vec::with_capacity(ranges.len()));

        let drain = || {
            let mut local = Vec::new();
            let mut scratch = Vec::new();
            let mut header_buf = Vec::new();
            loop {
                let pos = next.fetch_add(1, Ordering::Relaxed);
                let Some(&idx) = order.get(pos) else {
                    break;
                };
                let (start, end) = ranges[idx];
                let slice = &text[start..end];
                let res = super::super::fast_env::try_parse_assistant_envelope(
                    slice.as_bytes(),
                    &mut scratch,
                    &mut header_buf,
                )
                .unwrap_or_else(|| parse_envelope_parallel(slice));
                local.push((idx, res));
            }
            if !local.is_empty() {
                collected.lock().unwrap_or_else(PoisonError::into_inner).extend(local);
            }
        };

        // Explicitly `join()` every `ScopedJoinHandle` (including while unwinding) so OS thread
        // teardown and TLS `zstd` compressor destructors finish before `permits` are released.
        // Rust's implicit `thread::scope` wait on dropped handles can return before TLS drop.
        struct JoinAllOnDrop<'scope>(Vec<ScopedJoinHandle<'scope, ()>>);
        impl Drop for JoinAllOnDrop<'_> {
            fn drop(&mut self) {
                for handle in self.0.drain(..) {
                    drop(handle.join());
                }
            }
        }

        let want_workers = permits.0;
        std::thread::scope(|scope| {
            let mut handles = JoinAllOnDrop(Vec::with_capacity(want_workers));
            for _ in 0..want_workers {
                if let Ok(handle) =
                    Builder::new().name("opencode-wire".to_owned()).spawn_scoped(scope, drain)
                {
                    handles.0.push(handle);
                } else {
                    break;
                }
            }
            permits.release_count(want_workers - handles.0.len());
            drain();
            let mut first_panic = None;
            for handle in handles.0.drain(..) {
                if let Err(payload) = handle.join()
                    && first_panic.is_none()
                {
                    first_panic = Some(payload);
                }
            }
            if let Some(payload) = first_panic {
                std::panic::resume_unwind(payload);
            }
        });
        drop(permits);

        let ordered = scatter_results(
            ranges.len(),
            collected.into_inner().unwrap_or_else(PoisonError::into_inner),
        );
        emit_ordered_str(text, ranges, ordered, emit)
    }

    /// Idle lifetime after which an unused `opencode-wire` worker exits back to `0` OS threads
    /// (`BatchPool` is drop-scoped with no timeout; `30 s` matches `session/pages/worker/pool.rs`
    /// and `opencode-plugin-runtime/src/tasks.rs`).
    const WIRE_WORKER_IDLE_EXIT: Duration = Duration::from_secs(30);

    struct SharedJobDone { active: usize, panicked: bool }
    struct SharedJob {
        bytes: Arc<Vec<u8>>, ranges: Vec<(usize, usize)>, order: Vec<usize>, next: AtomicUsize,
        collected: Mutex<Vec<(usize, SlotResult)>>, done: Mutex<SharedJobDone>, done_cv: Condvar,
    }
    struct SharedPoolState { jobs: Vec<Arc<SharedJob>>, live: usize, idle: usize }
    struct SharedPool { state: Mutex<SharedPoolState>, wake: Condvar }
    static SHARED_POOL: OnceLock<SharedPool> = OnceLock::new();
    fn shared_pool() -> &'static SharedPool {
        SHARED_POOL.get_or_init(|| SharedPool {
            state: Mutex::new(SharedPoolState { jobs: Vec::new(), live: 0, idle: 0 }),
            wake: Condvar::new(),
        })
    }

    struct SharedWorkerGuard { pool: &'static SharedPool, _permit: WorkerPermits }
    impl Drop for SharedWorkerGuard {
        fn drop(&mut self) {
            // Release TLS libzstd contexts before `_permit` drops and decrements `ACTIVE_WORKERS`.
            crate::model::release_tls_zstd_contexts();
            lock(&self.pool.state).live -= 1;
        }
    }
    struct SharedJobGuard(Arc<SharedJob>);
    impl Drop for SharedJobGuard {
        fn drop(&mut self) {
            let mut ds = lock(&self.0.done);
            if std::thread::panicking() { ds.panicked = true; }
            ds.active -= 1;
            if ds.active == 0 { self.0.done_cv.notify_one(); }
        }
    }
    struct CallerJobGuard<'a>(&'a SharedPool, &'a Arc<SharedJob>);
    impl Drop for CallerJobGuard<'_> {
        fn drop(&mut self) {
            self.1.next.fetch_max(self.1.order.len(), Ordering::Relaxed);
            lock(&self.0.state).jobs.retain(|j| !Arc::ptr_eq(j, self.1));
        }
    }

    fn drain_shared_job(job: &SharedJob, scratch: &mut Vec<u8>, header_buf: &mut Vec<u8>) -> bool {
        let mut local = Vec::new();
        while let Some(&idx) = job.order.get(job.next.fetch_add(1, Ordering::Relaxed)) {
            let slice = &job.bytes[job.ranges[idx].0..job.ranges[idx].1];
            let res = super::super::fast_env::try_parse_assistant_envelope(slice, scratch, header_buf)
                .unwrap_or_else(|| std::str::from_utf8(slice).map_err(serde::de::Error::custom).and_then(parse_envelope_parallel));
            local.push((idx, res));
        }
        trim_scratch(scratch);
        trim_scratch(header_buf);
        if local.is_empty() { return false; }
        lock(&job.collected).extend(local);
        true
    }

    fn shared_worker_loop(pool: &'static SharedPool, permit: WorkerPermits) {
        let _worker = SharedWorkerGuard { pool, _permit: permit };
        let (mut scratch, mut header_buf, mut dirty) = (Vec::new(), Vec::new(), false);
        loop {
            let picked = {
                let (mut st, mut exit_at) = (lock(&pool.state), None::<Instant>);
                loop {
                    st.jobs.retain(|j| j.next.load(Ordering::Relaxed) < j.order.len());
                    if let Some(job) = st.jobs.first().map(Arc::clone) {
                        lock(&job.done).active += 1;
                        break Some(job);
                    }
                    if dirty {
                        drop(st);
                        (scratch, header_buf, dirty) = (Vec::new(), Vec::new(), false);
                        crate::model::release_tls_zstd_contexts();
                        st = lock(&pool.state);
                        continue;
                    }
                    let now = Instant::now();
                    let deadline = *exit_at.get_or_insert_with(|| now + WIRE_WORKER_IDLE_EXIT);
                    let rem = deadline.saturating_duration_since(now);
                    if rem.is_zero() { break None; }
                    st.idle += 1;
                    st = pool.wake.wait_timeout(st, rem).unwrap_or_else(PoisonError::into_inner).0;
                    st.idle -= 1;
                }
            };
            let Some(job) = picked else { return };
            let guard = SharedJobGuard(job);
            if drain_shared_job(&guard.0, &mut scratch, &mut header_buf) { dirty = true; }
            drop(guard);
        }
    }

    fn spawn_shared_workers(pool: &'static SharedPool, mut permits: WorkerPermits) {
        let (to_spawn, mut spawned) = (permits.0, 0);
        while let Some(permit) = permits.take_one() {
            if Builder::new().name("opencode-wire".to_owned()).spawn(move || shared_worker_loop(pool, permit)).is_ok() {
                spawned += 1;
            } else { break; }
        }
        if spawned < to_spawn { lock(&pool.state).live -= to_spawn - spawned; }
    }

    /// Decodes `ranges` within already-UTF-8-validated, surrogate-sanitized `bytes` on the
    /// process-wide elastic worker pool (zero copy, zero `unsafe`). Returns `None` without calling
    /// `emit` when below threshold, when no workers exist, or if any element fails or a worker
    /// panics, letting `parse_wire_page_shared` fall back to sequential `PageVisitor`.
    pub(crate) fn decode_shared_slice(
        bytes: Arc<Vec<u8>>, text: &str, ranges: Vec<(usize, usize)>, emit: impl FnMut(Option<ParsedEnvelope>),
    ) -> Option<()> {
        let want_workers = parallel_worker_count(&ranges);
        if want_workers == 0 { return None; }
        let count = ranges.len();
        let mut order = Vec::with_capacity(count);
        build_lpt_order(&ranges, &mut order);
        let job = Arc::new(SharedJob {
            bytes, ranges, order, next: AtomicUsize::new(0),
            collected: Mutex::new(Vec::with_capacity(count)),
            done: Mutex::new(SharedJobDone { active: 0, panicked: false }), done_cv: Condvar::new(),
        });
        let pool = shared_pool();
        let spawn_permits = {
            let mut st = lock(&pool.state);
            let permits = WorkerPermits::try_acquire(want_workers.saturating_sub(st.idle).min(MAX_WORKERS.saturating_sub(st.live)));
            st.live += permits.0;
            if st.live == 0 { return None; }
            st.jobs.push(Arc::clone(&job));
            for _ in 0..want_workers.min(st.idle) { pool.wake.notify_one(); }
            permits
        };
        let caller_guard = CallerJobGuard(pool, &job);
        if spawn_permits.0 > 0 { spawn_shared_workers(pool, spawn_permits); }
        let (mut scratch, mut header_buf) = (Vec::new(), Vec::new());
        drain_shared_job(&job, &mut scratch, &mut header_buf);
        drop((scratch, header_buf, caller_guard));
        let panicked = {
            let mut ds = lock(&job.done);
            while ds.active > 0 { ds = job.done_cv.wait(ds).unwrap_or_else(PoisonError::into_inner); }
            ds.panicked
        };
        if panicked { return None; }
        let collected = std::mem::take(&mut *lock(&job.collected));
        emit_ordered_str(text, &job.ranges, scatter_results(count, collected), emit)
    }

    struct BatchJob {
        buf: Vec<u8>,
        ranges: Vec<(usize, usize)>,
        order: Vec<usize>,
        next: AtomicUsize,
        collected: Mutex<Vec<(usize, SlotResult)>>,
    }

    fn trim_scratch(buf: &mut Vec<u8>) {
        buf.clear();
        if buf.capacity() > MAX_RETAINED_SCRATCH {
            buf.shrink_to(MAX_RETAINED_SCRATCH);
        }
    }

    fn drain_batch_job(job: &BatchJob, scratch: &mut Vec<u8>, header_buf: &mut Vec<u8>) {
        let mut local = Vec::new();
        loop {
            let pos = job.next.fetch_add(1, Ordering::Relaxed);
            let Some(&idx) = job.order.get(pos) else {
                break;
            };
            let (start, end) = job.ranges[idx];
            let slice = &job.buf[start..end];
            let res = super::super::fast_env::try_parse_assistant_envelope(
                slice, scratch, header_buf,
            )
            .unwrap_or_else(|| crate::json::parse_utf8_with(slice, parse_envelope_parallel));
            local.push((idx, res));
        }
        trim_scratch(scratch);
        trim_scratch(header_buf);
        if !local.is_empty() {
            job.collected.lock().unwrap_or_else(PoisonError::into_inner).extend(local);
        }
    }

    struct PoolControl {
        epoch: u64,
        closed: bool,
        active: usize,
        dead_workers: usize,
        job: Option<Arc<BatchJob>>,
    }

    struct PoolShared {
        state: Mutex<PoolControl>,
        wake: Condvar,
        done: Condvar,
    }

    struct WorkerJobGuard<'a>(&'a PoolShared);

    impl Drop for WorkerJobGuard<'_> {
        fn drop(&mut self) {
            let mut st = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
            if std::thread::panicking() {
                st.dead_workers += 1;
            }
            st.active -= 1;
            if st.active == 0 {
                self.0.done.notify_one();
            }
        }
    }

    fn worker_loop(shared: Arc<PoolShared>, mut seen: u64) {
        let mut scratch = Vec::new();
        let mut header_buf = Vec::new();
        loop {
            let job = {
                let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                while !st.closed && st.epoch == seen {
                    st = shared.wake.wait(st).unwrap_or_else(PoisonError::into_inner);
                }
                if st.closed {
                    return;
                }
                seen = st.epoch;
                st.job.as_ref().map(Arc::clone)
            };
            let _guard = WorkerJobGuard(&shared);
            if let Some(job) = job {
                drain_batch_job(&job, &mut scratch, &mut header_buf);
                // Drop `job` before `_guard` decrements `active` so `Arc::try_unwrap` succeeds.
                drop(job);
            }
        }
    }

    /// Lazily spawned worker pool shared across all batches and sessions of one
    /// [`super::super::parse_fixture_reader`] call. Small fixtures spawn zero threads.
    pub(crate) struct BatchPool {
        shared: Arc<PoolShared>,
        handles: Vec<JoinHandle<()>>,
        permits: WorkerPermits,
        order: Vec<usize>,
        spare_buf: Vec<u8>,
        spare_ranges: Vec<(usize, usize)>,
        scratch: Vec<u8>,
        header_buf: Vec<u8>,
        in_flight: Option<(Arc<BatchJob>, usize)>,
        target_workers: usize,
        spawn_failed: bool,
    }

    impl BatchPool {
        pub(crate) fn new() -> Self {
            Self {
                shared: Arc::new(PoolShared {
                    state: Mutex::new(PoolControl {
                        epoch: 0,
                        closed: false,
                        active: 0,
                        dead_workers: 0,
                        job: None,
                    }),
                    wake: Condvar::new(),
                    done: Condvar::new(),
                }),
                handles: Vec::new(),
                permits: WorkerPermits(0),
                order: Vec::new(),
                spare_buf: Vec::new(),
                spare_ranges: Vec::new(),
                scratch: Vec::new(),
                header_buf: Vec::new(),
                in_flight: None,
                target_workers: thread_budget(MAX_THREADS).saturating_sub(1),
                spawn_failed: false,
            }
        }

        fn ensure_workers(&mut self) {
            let need = self.target_workers.saturating_sub(self.handles.len());
            if self.spawn_failed || need == 0 {
                return;
            }
            let mut batch_permits = WorkerPermits::try_acquire(need);
            if batch_permits.0 == 0 {
                return;
            }
            let initial_epoch = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner).epoch;
            let mut spawned = 0;
            for _ in 0..batch_permits.0 {
                let shared = Arc::clone(&self.shared);
                if let Ok(handle) = Builder::new()
                    .name("opencode-wire".to_owned())
                    .spawn(move || worker_loop(shared, initial_epoch))
                {
                    self.handles.push(handle);
                    spawned += 1;
                } else {
                    self.spawn_failed = true;
                    break;
                }
            }
            batch_permits.release_count(batch_permits.0 - spawned);
            self.permits.absorb(batch_permits);
        }

        /// Waits for any previously submitted in-flight batch (helping drain remaining items on
        /// the calling thread), reclaims its buffers into `spare_*`, and emits its results in
        /// strict input order, stopping at the first error.
        pub(crate) fn finish_batch(
            &mut self,
            mut emit: impl FnMut(Option<ParsedEnvelope>),
        ) -> Result<(), serde_json::Error> {
            let Some((job, count)) = self.in_flight.take() else {
                return Ok(());
            };
            drain_batch_job(&job, &mut self.scratch, &mut self.header_buf);
            drop(job);

            let finished = {
                let mut st = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                while st.active > 0 {
                    st = self.shared.done.wait(st).unwrap_or_else(PoisonError::into_inner);
                }
                st.job.take()
            };

            let collected = match finished.and_then(|arc| Arc::try_unwrap(arc).ok()) {
                Some(inner) => {
                    self.spare_buf = inner.buf;
                    self.spare_ranges = inner.ranges;
                    self.order = inner.order;
                    inner.collected.into_inner().unwrap_or_else(PoisonError::into_inner)
                }
                None => panic!("wire decode batch handle still held after worker join"),
            };

            let ordered = scatter_results(count, collected);
            let mut outcome = Ok(());
            for (idx, slot) in ordered.into_iter().enumerate() {
                let Some(res) = slot else {
                    panic!("wire decode worker panicked");
                };
                match res {
                    Ok(RawEnvelope::Ready(opt)) => emit(opt),
                    Ok(RawEnvelope::DeferredUser) => {
                        let (start, end) = self.spare_ranges[idx];
                        match parse_envelope_bytes(&self.spare_buf[start..end]) {
                            Ok(opt) => emit(opt),
                            Err(err) => {
                                outcome = Err(err);
                                break;
                            }
                        }
                    }
                    Err(err) => {
                        outcome = Err(err);
                        break;
                    }
                }
            }
            reset_batch(&mut self.spare_buf, &mut self.spare_ranges);
            outcome
        }

        /// Finishes and emits any prior in-flight batch, then dispatches `(buf, ranges)` to the
        /// worker pool asynchronously (swapping cleared `spare_*` back into `(buf, ranges)` so the
        /// caller can immediately read and split the next batch in parallel). Falls back to inline
        /// sequential decoding when the batch is small or no workers are available.
        pub(crate) fn submit_batch(
            &mut self,
            buf: &mut Vec<u8>,
            ranges: &mut Vec<(usize, usize)>,
            mut emit: impl FnMut(Option<ParsedEnvelope>),
        ) -> Result<(), serde_json::Error> {
            if let Err(err) = self.finish_batch(&mut emit) {
                reset_batch(buf, ranges);
                return Err(err);
            }
            if ranges.len() < 2 || buf.len() < PARALLEL_MIN_BYTES || self.target_workers == 0 {
                let res = decode_bytes_seq(buf, ranges, &mut emit);
                reset_batch(buf, ranges);
                return res;
            }
            self.ensure_workers();
            let live_workers = {
                let st = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                self.handles.len().saturating_sub(st.dead_workers)
            };
            if live_workers == 0 {
                let res = decode_bytes_seq(buf, ranges, &mut emit);
                reset_batch(buf, ranges);
                return res;
            }

            let count = ranges.len();
            build_lpt_order(ranges, &mut self.order);
            let job_buf = std::mem::replace(buf, std::mem::take(&mut self.spare_buf));
            let job_ranges = std::mem::replace(ranges, std::mem::take(&mut self.spare_ranges));
            let job = Arc::new(BatchJob {
                buf: job_buf,
                ranges: job_ranges,
                order: std::mem::take(&mut self.order),
                next: AtomicUsize::new(0),
                collected: Mutex::new(Vec::with_capacity(count)),
            });

            {
                let mut st = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.job = Some(Arc::clone(&job));
                st.active = live_workers;
                st.epoch += 1;
                self.shared.wake.notify_all();
            }
            self.in_flight = Some((job, count));
            Ok(())
        }

        /// Finishes any prior in-flight batch and synchronously decodes any trailing `(buf, ranges)`
        /// items, returning the warmed `spare_*` buffer back into `buf` when `buf` is empty so
        /// single-batch sessions keep reusing one buffer without allocating a second.
        pub(crate) fn flush_batch(
            &mut self,
            buf: &mut Vec<u8>,
            ranges: &mut Vec<(usize, usize)>,
            mut emit: impl FnMut(Option<ParsedEnvelope>),
        ) -> Result<(), serde_json::Error> {
            if let Err(err) = self.finish_batch(&mut emit) {
                reset_batch(buf, ranges);
                return Err(err);
            }
            let outcome = if ranges.is_empty() {
                Ok(())
            } else {
                self.submit_batch(buf, ranges, &mut emit)?;
                self.finish_batch(&mut emit)
            };
            if buf.capacity() == 0 && self.spare_buf.capacity() > 0 {
                std::mem::swap(buf, &mut self.spare_buf);
                std::mem::swap(ranges, &mut self.spare_ranges);
            }
            outcome
        }
    }

    impl Drop for BatchPool {
        fn drop(&mut self) {
            if let Some((job, count)) = self.in_flight.take() {
                job.next.fetch_max(count, Ordering::Relaxed);
            }
            if self.handles.is_empty() {
                return;
            }
            {
                let mut st = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.closed = true;
                st.job = None;
                self.shared.wake.notify_all();
            }
            for handle in self.handles.drain(..) {
                drop(handle.join());
            }
            self.permits.release_count(self.permits.0);
        }
    }
}
