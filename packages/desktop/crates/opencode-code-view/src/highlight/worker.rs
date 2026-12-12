//! Off-lock `SyntaxSession` stepping, worker dispatch, `wasm32` slice driver, non-blocking UI
//! chunk acquisition, and background prewarm helpers.

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use rune_kit::syntax::{StepBudget, SyntaxSession};

use super::pool::{ensure_thread_rest_hook, try_commit_off_ui, try_with_pool_off_ui, with_pool_lock};
use super::queue::{
    ActiveGuard, StepRequest, begin_active, bump_settled_epoch, enqueue_raw, enqueue_recovery_raw,
    is_active_for, pop_next_job, requeue, wake_all,
};
#[cfg(target_arch = "wasm32")]
use super::queue::finish_wasm_slice;
#[cfg(not(target_arch = "wasm32"))]
use super::queue::{mark_worker_unavailable, reset_worker_idle};
use super::{HighlightChunk, SessionKey, SessionLease, diff_byte_range, sanitize_bare_cr};
use crate::CHUNK_LINES;

/// Largest source opened synchronously on the UI thread before delegating staging to the worker.
#[cfg(not(target_arch = "wasm32"))]
const UI_SYNC_OPEN_MAX_BYTES: usize = 512 * 1024;
#[cfg(target_arch = "wasm32")]
const UI_SYNC_OPEN_MAX_BYTES: usize = 64 * 1024;
/// Bounded UI-thread synchronous catch-up budget (`8,192` lines / `128 KiB` on native so expanding
/// gaps, go-to-line, Find, and post-rest scrolls settle synchronously without plain-text flashes;
/// `512` lines / `32 KiB` on `wasm32` so single-threaded highlight slices stay under `< 2.5 ms`
/// and never stall a `16.6 ms` frame).
#[cfg(not(target_arch = "wasm32"))]
const UI_STEP_BUDGET: StepBudget = StepBudget::new(8_192, 128 * 1024);
#[cfg(target_arch = "wasm32")]
const UI_STEP_BUDGET: StepBudget = StepBudget::new(512, 32 * 1024);
/// Worker prewarm budget used by `Prepared::new` and `DiffDocState::prewarm_visible_chunks`.
const PREWARM_STEP_BUDGET: StepBudget = StepBudget::new(8_192, 2 * 1024 * 1024);
/// Worker step slice executed outside `POOL` so UI `try_lock` calls never contend.
#[cfg(not(target_arch = "wasm32"))]
const WORKER_STEP_BUDGET: StepBudget = StepBudget::new(512, 256 * 1024);

fn dispatch_kick() {
    #[cfg(not(target_arch = "wasm32"))]
    kick_worker();
    #[cfg(target_arch = "wasm32")]
    wake_all();
}

fn enqueue_step(req: StepRequest) {
    if enqueue_raw(req) {
        dispatch_kick();
    }
}

fn step_viewport(session: &mut SyntaxSession, start: usize, target_end: usize, budget: StepBudget) {
    let end = target_end.min(session.line_count());
    let vp = start.min(end)..end;
    if !session.is_viewport_ready(vp.clone()) && !session.is_faulted() {
        let _ = session.step(vp, budget);
    }
}

pub(crate) trait SourceText {
    fn as_str(&self) -> &str;
    fn into_arc_str(self) -> Arc<str>;
}

impl SourceText for Arc<str> {
    #[inline]
    fn as_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_arc_str(self) -> Arc<str> {
        self
    }
}

impl SourceText for Arc<String> {
    #[inline]
    fn as_str(&self) -> &str {
        String::as_str(self)
    }

    #[inline]
    fn into_arc_str(self) -> Arc<str> {
        Arc::from(self.as_str())
    }
}

fn step_request(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<Arc<str>>,
    last_line: u32,
) -> StepRequest {
    let target_end = last_line.saturating_sub(base_line).saturating_add(1) as usize;
    StepRequest { key, lang, content_id, base_line, source, target_end, seq: 0 }
}

#[cfg(not(target_arch = "wasm32"))]
fn kick_worker() {
    static WORKER_QUEUE: OnceLock<rune::task::Queue<()>> = OnceLock::new();
    struct DrainGuard {
        completed: bool,
    }
    impl Drop for DrainGuard {
        fn drop(&mut self) {
            if !self.completed {
                reset_worker_idle();
            }
        }
    }

    let queue = WORKER_QUEUE.get_or_init(|| {
        rune::task::queue("syntax-step", |()| {
            let mut guard = DrainGuard { completed: false };
            while let Some((job, active)) = pop_next_job() {
                let settled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    step_one_job(job, active, WORKER_STEP_BUDGET)
                }))
                .unwrap_or(false);
                if settled {
                    bump_settled_epoch();
                    wake_all();
                }
            }
            guard.completed = true;
            std::ops::ControlFlow::Continue(())
        })
    });
    if queue.send(()).is_err() {
        reset_worker_idle();
        mark_worker_unavailable();
    }
}

/// Checks out or builds `job`'s [`SyntaxSession`], runs one bounded `step()` completely outside
/// the `POOL` lock, and re-inserts only if not fenced by a newer `content_id` or closed document.
fn step_one_job(mut job: StepRequest, guard: ActiveGuard, budget: StepBudget) -> bool {
    if guard.is_cancelled() {
        return false;
    }
    enum Checkout {
        Stale,
        Live(SyntaxSession),
        Missing,
    }
    let checkout = with_pool_lock(|state, _| {
        if state.has_newer(job.key, job.content_id) {
            Checkout::Stale
        } else if state.matches(job.key, job.lang, job.content_id, job.base_line) {
            match state.take_session(job.key) {
                Some(s) if !s.is_evicted() => Checkout::Live(s),
                _ => Checkout::Missing,
            }
        } else {
            Checkout::Missing
        }
    });

    let mut session = match checkout {
        Checkout::Stale => return false,
        Checkout::Live(s) => {
            job.source = None;
            s
        }
        Checkout::Missing => {
            // Session was LRU-evicted after its queued source was released; signal UI so
            // visible pending chunks can re-supply their `Arc<str>` without stranding.
            let Some(src) = job.source.take() else {
                return !guard.is_cancelled();
            };
            SyntaxSession::new(Some(job.lang), &sanitize_bare_cr(&src))
        }
    };

    if guard.is_cancelled() {
        return false;
    }
    let target = job.target_end.min(session.line_count());
    let res = session.step(0..target, budget);

    if guard.is_cancelled() {
        return false;
    }
    let committed = with_pool_lock(|state, dropped| {
        state.commit_session(job.key, job.lang, job.content_id, job.base_line, session, dropped)
    });

    if !committed || guard.is_cancelled() {
        if committed {
            with_pool_lock(|_, _| {});
        }
        return false;
    }

    let chunk_lo = job.target_end.saturating_sub(CHUNK_LINES as usize);
    let touched_viewport = res.viewport_ready
        || !res.pending
        || res.settled_lines.as_ref().is_some_and(|r| r.end > chunk_lo);
    let made_progress = res.lines_processed > 0 || res.bytes_processed > 0;
    if !res.viewport_ready && res.pending && made_progress {
        requeue(job);
    }
    touched_viewport
}

/// Runs one incremental `SyntaxSession::step()` slice on `wasm32` (where no worker thread exists)
/// and resets `WorkerPhase::Idle` as soon as the queue drains empty.
#[cfg(target_arch = "wasm32")]
pub fn step_wasm_slice() -> bool {
    let Some((job, guard)) = pop_next_job() else { return false };
    let settled = step_one_job(job, guard, UI_STEP_BUDGET);
    if settled {
        bump_settled_epoch();
    }
    let more = finish_wasm_slice();
    settled || more
}

pub(crate) struct ChunkQuery<'a> {
    pub(crate) key: SessionKey,
    pub(crate) lang: &'static str,
    pub(crate) content_id: u64,
    pub(crate) base_line: u32,
    pub(crate) first: u32,
    pub(crate) last: u32,
    pub(crate) source_bytes_hint: usize,
    pub(crate) fallback: Option<&'a Arc<HighlightChunk>>,
}

impl ChunkQuery<'_> {
    fn step(&self, source: Option<Arc<str>>) -> StepRequest {
        step_request(self.key, self.lang, self.content_id, self.base_line, source, self.last)
    }

    fn extract(&self, session: &mut SyntaxSession) -> Arc<HighlightChunk> {
        let target_end = self.last.saturating_sub(self.base_line).saturating_add(1) as usize;
        step_viewport(session, self.first.saturating_sub(self.base_line) as usize, target_end, UI_STEP_BUDGET);
        HighlightChunk::from_session_with_fallback(
            session,
            self.base_line,
            self.first,
            self.last,
            self.fallback.map(Arc::as_ref),
        )
    }
}

/// Non-blocking UI-thread chunk acquisition backed by the shared `SyntaxSessionPool`.
pub(crate) fn ui_chunk<S: SourceText>(query: ChunkQuery<'_>, build_source: impl FnOnce() -> S) -> Arc<HighlightChunk> {
    ensure_thread_rest_hook();
    if query.last < query.first {
        return HighlightChunk::empty(0, false);
    }
    let count = (query.last - query.first) as usize + 1;
    let fallback = || query.fallback.cloned().unwrap_or_else(|| HighlightChunk::empty(count, true));

    if is_active_for(query.key, query.content_id) {
        enqueue_step(query.step(None));
        return fallback();
    }

    let Some(hit) = try_with_pool_off_ui(|state, dropped| {
        let is_live = state.matches(query.key, query.lang, query.content_id, query.base_line)
            && state.peek(query.key).is_some_and(|s| !s.is_evicted());
        is_live.then(|| {
            state
                .with_session(query.key, dropped, |s| query.extract(s))
                .unwrap_or_else(|| HighlightChunk::empty(count, false))
        })
    }) else {
        enqueue_step(query.step(Some(build_source().into_arc_str())));
        return fallback();
    };

    if let Some(chunk) = hit {
        if chunk.is_pending() {
            enqueue_step(query.step(None));
        }
        return chunk;
    }

    let src = build_source().into_arc_str();
    if query.source_bytes_hint > UI_SYNC_OPEN_MAX_BYTES || src.len() > UI_SYNC_OPEN_MAX_BYTES {
        enqueue_step(query.step(Some(src)));
        return fallback();
    }
    let mut session = SyntaxSession::new(Some(query.lang), &sanitize_bare_cr(&src));
    let chunk = query.extract(&mut session);
    try_commit_off_ui(query.key, query.lang, query.content_id, query.base_line, session);
    if chunk.is_pending() {
        enqueue_step(query.step(Some(src)));
    }
    chunk
}

pub(crate) enum RefreshOutcome {
    Chunk(Arc<HighlightChunk>),
    Busy,
    Evicted,
}

pub(crate) fn try_refresh_chunk(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    first: u32,
    last: u32,
    fallback: Option<&HighlightChunk>,
) -> RefreshOutcome {
    if is_active_for(key, content_id) {
        return RefreshOutcome::Busy;
    }
    try_with_pool_off_ui(|state, dropped| {
        if !state.matches(key, lang, content_id, base_line) {
            return RefreshOutcome::Evicted;
        }
        match state.peek_mut(key) {
            Some(s) if !s.is_evicted() => {
                let chunk = HighlightChunk::from_session_with_fallback(s, base_line, first, last, fallback);
                state.drain_evicted(dropped);
                RefreshOutcome::Chunk(chunk)
            }
            _ => RefreshOutcome::Evicted,
        }
    })
    .unwrap_or(RefreshOutcome::Busy)
}

pub(crate) fn request_settle(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<Arc<str>>,
    last_line: u32,
) {
    enqueue_step(step_request(key, lang, content_id, base_line, source, last_line));
}

/// Non-evicting, lowest-priority (`seq = 0`) recovery enqueue for orphaned `Pending` chunks.
pub(crate) fn request_recovery<S: SourceText>(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<S>,
    last_line: u32,
) {
    if enqueue_recovery_raw(step_request(key, lang, content_id, base_line, source.map(SourceText::into_arc_str), last_line)) {
        dispatch_kick();
    }
}

pub(crate) struct FilePrewarm<'a> {
    pub(crate) doc_id: u64,
    pub(crate) prior_content_id: Option<u64>,
    pub(crate) new_content_id: u64,
    pub(crate) lang: &'static str,
    pub(crate) old_src: &'a str,
    pub(crate) new_src: &'a str,
    pub(crate) chunk_indices: &'a [u32],
    pub(crate) total_lines: u32,
}

/// Prewarms file chunks on a background read worker (`Prepared::new`) completely outside the
/// `POOL` lock, checking out and editing the existing pooled session via `apply_byte_edit` when
/// `prior_content_id` matches and fencing against newer `content_id`s or closed documents.
pub(crate) fn prewarm_file_chunks(req: FilePrewarm<'_>) -> (Vec<(u32, Arc<HighlightChunk>)>, Option<SessionLease>) {
    if req.chunk_indices.is_empty() || req.total_lines == 0 {
        return (Vec::new(), None);
    }
    let key = SessionKey::File(req.doc_id);
    let max_c = req.chunk_indices.iter().copied().max().unwrap_or(0);
    let min_c = req.chunk_indices.iter().copied().min().unwrap_or(0);
    let vp_start = (min_c * CHUNK_LINES) as usize;
    let vp_end = ((max_c + 1) * CHUNK_LINES).min(req.total_lines) as usize;
    let guard = begin_active(key, req.new_content_id);

    let (existing_newer, prior_session) = with_pool_lock(|state, _| {
        if state.has_newer(key, req.new_content_id) {
            (true, None)
        } else {
            let taken = req.prior_content_id.and_then(|prev_id| {
                state
                    .matches(key, req.lang, prev_id, 1)
                    .then(|| state.take_session(key).filter(|s| !s.is_evicted() && !s.is_faulted()))
                    .flatten()
            });
            (false, taken)
        }
    });

    let clean_new = sanitize_bare_cr(req.new_src);
    let mut session = match prior_session {
        Some(mut prev) => {
            let clean_old = sanitize_bare_cr(req.old_src);
            let edit_ok = match diff_byte_range(&clean_old, &clean_new) {
                None => true,
                Some((range, repl)) => prev.apply_byte_edit(range, repl).is_ok(),
            };
            if edit_ok { prev } else { SyntaxSession::new(Some(req.lang), &clean_new) }
        }
        None => SyntaxSession::new(Some(req.lang), &clean_new),
    };

    step_viewport(&mut session, vp_start, vp_end, PREWARM_STEP_BUDGET);
    let chunks = extract_chunks(&mut session, 1, req.chunk_indices, req.total_lines);

    if existing_newer || guard.is_cancelled() {
        return (chunks, None);
    }

    let held = with_pool_lock(|state, dropped| {
        state.commit_session(key, req.lang, req.new_content_id, 1, session, dropped)
            && state.matches(key, req.lang, req.new_content_id, 1)
    });

    if held && guard.is_cancelled() {
        with_pool_lock(|_, _| {});
        return (chunks, None);
    }
    (chunks, held.then(|| SessionLease::new(key, req.new_content_id)))
}

fn extract_chunks(
    session: &mut SyntaxSession,
    base_line: u32,
    chunk_indices: &[u32],
    total_lines: u32,
) -> Vec<(u32, Arc<HighlightChunk>)> {
    chunk_indices
        .iter()
        .map(|&c| {
            let first = c * CHUNK_LINES + 1;
            let last = ((c + 1) * CHUNK_LINES).min(total_lines);
            (c, HighlightChunk::from_session_offset(session, base_line, first, last))
        })
        .collect()
}

/// Prewarms one diff side chunk off the UI thread with session creation and stepping executed
/// outside the `POOL` lock.
pub(crate) fn prewarm_diff_chunk<S: SourceText>(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    first: u32,
    last: u32,
    build_source: impl FnOnce() -> S,
) -> Arc<HighlightChunk> {
    if last < first {
        return HighlightChunk::empty(0, false);
    }
    let target_end = last.saturating_sub(base_line).saturating_add(1) as usize;
    let guard = begin_active(key, content_id);

    let (existing_newer, taken) = with_pool_lock(|state, _| {
        if state.has_newer(key, content_id) {
            (true, None)
        } else if state.matches(key, lang, content_id, base_line) {
            (false, state.take_session(key).filter(|s| !s.is_evicted()))
        } else {
            (false, None)
        }
    });

    let mut session = taken.unwrap_or_else(|| {
        let src = build_source();
        SyntaxSession::new(Some(lang), &sanitize_bare_cr(src.as_str()))
    });
    step_viewport(&mut session, first.saturating_sub(base_line) as usize, target_end, PREWARM_STEP_BUDGET);
    let chunk = HighlightChunk::from_session_offset(&mut session, base_line, first, last);

    if !existing_newer && !guard.is_cancelled() {
        with_pool_lock(|state, dropped| {
            state.commit_session(key, lang, content_id, base_line, session, dropped);
        });
        if guard.is_cancelled() {
            with_pool_lock(|_, _| {});
        }
    }
    chunk
}