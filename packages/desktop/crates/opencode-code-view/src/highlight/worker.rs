//! Off-lock `SyntaxSession` stepping, worker dispatch, `wasm32` slice driver, non-blocking UI
//! chunk acquisition, and background prewarm helpers.

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
use rune_kit::syntax::SessionPhase;
use rune_kit::syntax::{StepBudget, SyntaxSession};

use super::pool::{ensure_thread_rest_hook, try_commit_off_ui, try_with_pool_off_ui, with_pool_lock};
use super::queue::{
    ActiveGuard, JobKind, StepRequest, begin_active, bump_settled_epoch, enqueue_raw,
    enqueue_recovery_raw, is_active_for, pop_next_job, requeue, wake_all,
};
#[cfg(target_arch = "wasm32")]
use super::queue::finish_wasm_slice;
#[cfg(not(target_arch = "wasm32"))]
use super::queue::{mark_worker_unavailable, reset_worker_idle, try_requeue_drain};
use super::{HighlightChunk, SessionKey, SessionLease, diff_byte_range, sanitize_bare_cr};
use crate::CHUNK_LINES;

/// Largest source opened synchronously on the UI thread before delegating staging to the worker.
const UI_SYNC_OPEN_MAX_BYTES: usize = 16 * 1024;
/// Bounded UI-thread synchronous viewport-only catch-up budget (`256` lines / `16 KiB` so Frame 1
/// renders immediately and routes larger unprewarmed files/diffs straight to the `syntax-step`
/// background worker queue to highlight asynchronously).
const UI_STEP_BUDGET: StepBudget = StepBudget::new(256, 16 * 1024);
/// Worker prewarm budget used by `Prepared::new` and `DiffDocState::prewarm_visible_chunks`.
const PREWARM_STEP_BUDGET: StepBudget = StepBudget::new(8_192, 2 * 1024 * 1024);
/// Worker step slice executed outside `POOL` so UI `try_lock` calls never contend.
#[cfg(not(target_arch = "wasm32"))]
const WORKER_STEP_BUDGET: StepBudget = StepBudget::new(512, 256 * 1024);
/// Largest settled session compacted synchronously via `freeze_if_ready()` on the UI thread;
/// larger settled sessions hand off compaction to a low-priority background drain job so UI
/// frames never stall holding `POOL`.
const UI_SYNC_FREEZE_MAX_BYTES: usize = 128 * 1024;
/// Largest session drained in the background to `SessionPhase::Ready` so `freeze_if_ready()`
/// compacts its `256–512 KiB` live `Wasm` linear-memory arena into a flat `CompactDoc`.
#[cfg(not(target_arch = "wasm32"))]
const MAX_BG_FREEZE_BYTES: usize = 2 * 1024 * 1024;
/// Per-slice line stride for low-priority (`seq = 0`) background freeze-drain jobs so every
/// slice stays short and any viewport scroll preempts on the next pop.
#[cfg(not(target_arch = "wasm32"))]
const BG_DRAIN_LINES: usize = 512;
/// Bounded inline tail-finish byte cap on `wasm32` (where no worker thread exists and `QUEUE`
/// only runs while `any_pending_docs()` is true).
#[cfg(target_arch = "wasm32")]
const WASM_TAIL_FREEZE_MAX_BYTES: usize = 64 * 1024;

fn next_bg_drain_end(session: &SyntaxSession) -> Option<usize> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if session.is_compact()
            || session.is_evicted()
            || session.is_faulted()
            || session.byte_len() > MAX_BG_FREEZE_BYTES
        {
            return None;
        }
        match session.phase() {
            SessionPhase::Pending { next_line, .. } => {
                let total = session.line_count();
                (next_line < total).then(|| next_line.saturating_add(BG_DRAIN_LINES).min(total))
            }
            SessionPhase::Ready | SessionPhase::Evicted | SessionPhase::Faulted => None,
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = session;
        None
    }
}

fn requeue_bg_drain_if_ready(
    job: &StepRequest,
    guard: &ActiveGuard,
    can_drain: bool,
    made_progress: bool,
    target: usize,
    next_drain: Option<usize>,
) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if can_drain
            && let Some(drain_end) = next_drain
            && (made_progress || (job.kind == JobKind::Viewport && drain_end > target))
        {
            try_requeue_drain(
                StepRequest {
                    key: job.key,
                    lang: job.lang,
                    content_id: job.content_id,
                    base_line: job.base_line,
                    source: None,
                    target_end: drain_end,
                    seq: 0,
                    kind: JobKind::BackgroundDrain,
                },
                guard,
            );
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (job, guard, can_drain, made_progress, target, next_drain);
    }
}

#[cfg(target_arch = "wasm32")]
fn try_wasm_tail_freeze(session: &mut SyntaxSession) {
    if session.is_pending()
        && !session.is_faulted()
        && !session.is_evicted()
        && session.byte_len() <= WASM_TAIL_FREEZE_MAX_BYTES
    {
        let tail = session.step(0..session.line_count(), UI_STEP_BUDGET);
        if !tail.pending {
            let _ = session.freeze_if_ready();
        }
    }
}

/// UI-thread settlement helper: freezes small (`<= UI_SYNC_FREEZE_MAX_BYTES`) ready sessions
/// immediately, and defers larger ready compactions or remaining pending lines to a background
/// drain job so UI frames never block under `POOL`.
fn finish_settled_ui_session(session: &mut SyntaxSession) -> Option<usize> {
    if !session.is_pending() {
        if session.is_compact() || session.is_faulted() || session.is_evicted() {
            return None;
        }
        if session.byte_len() <= UI_SYNC_FREEZE_MAX_BYTES {
            let _ = session.freeze_if_ready();
            return None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            return (session.byte_len() <= MAX_BG_FREEZE_BYTES).then(|| session.line_count());
        }
        #[cfg(target_arch = "wasm32")]
        {
            return None;
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        next_bg_drain_end(session)
    }
    #[cfg(target_arch = "wasm32")]
    {
        try_wasm_tail_freeze(session);
        if !session.is_pending() && session.byte_len() <= UI_SYNC_FREEZE_MAX_BYTES {
            let _ = session.freeze_if_ready();
        }
        None
    }
}

/// Background-worker settlement helper (already off the UI thread and outside `POOL`).
fn finish_settled_worker_session(session: &mut SyntaxSession) -> Option<usize> {
    if !session.is_pending() {
        let _ = session.freeze_if_ready();
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        next_bg_drain_end(session)
    }
    #[cfg(target_arch = "wasm32")]
    {
        try_wasm_tail_freeze(session);
        if !session.is_pending() {
            let _ = session.freeze_if_ready();
        }
        None
    }
}

fn enqueue_bg_drain(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    target_end: usize,
) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let req = StepRequest {
            key,
            lang,
            content_id,
            base_line,
            source: None,
            target_end,
            seq: 0,
            kind: JobKind::BackgroundDrain,
        };
        if enqueue_recovery_raw(req) {
            dispatch_kick();
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (key, lang, content_id, base_line, target_end);
    }
}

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

fn step_request(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<Arc<str>>,
    last_line: u32,
) -> StepRequest {
    let target_end = last_line.saturating_sub(base_line).saturating_add(1) as usize;
    StepRequest { key, lang, content_id, base_line, source, target_end, seq: 0, kind: JobKind::Viewport }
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
            // Session was LRU-evicted after its queued source was released; signal UI for
            // viewport/recovery jobs so pending chunks re-supply their `Arc<str>`, while
            // `BackgroundDrain` jobs exit quietly without waking UI.
            let Some(src) = job.source.take() else {
                return job.kind == JobKind::Viewport && !guard.is_cancelled();
            };
            SyntaxSession::new(Some(job.lang), &sanitize_bare_cr(&src))
        }
    };

    if guard.is_cancelled() {
        return false;
    }
    let target = job.target_end.min(session.line_count());
    let res = session.step(0..target, budget);
    if !res.pending {
        let _ = session.freeze_if_ready();
    }
    #[cfg(target_arch = "wasm32")]
    if res.viewport_ready && res.pending {
        try_wasm_tail_freeze(&mut session);
    }
    let next_drain = next_bg_drain_end(&session);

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
    let is_viewport = job.kind == JobKind::Viewport;
    if !res.viewport_ready && res.pending && made_progress {
        if is_viewport {
            requeue(job);
        } else {
            requeue_bg_drain_if_ready(&job, &guard, true, made_progress, target, next_drain);
        }
    } else {
        requeue_bg_drain_if_ready(&job, &guard, res.viewport_ready && res.pending, made_progress, target, next_drain);
    }
    is_viewport && touched_viewport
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
#[inline]
pub(crate) fn ui_chunk(query: ChunkQuery<'_>, build_source: impl FnOnce() -> Arc<str>) -> Arc<HighlightChunk> {
    let mut build_source = Some(build_source);
    ui_chunk_in(query, &mut || match build_source.take() {
        Some(f) => f(),
        None => unreachable!("build_source called at most once"),
    })
}

#[inline(never)]
fn ui_chunk_in(query: ChunkQuery<'_>, build_source: &mut dyn FnMut() -> Arc<str>) -> Arc<HighlightChunk> {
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
                .with_session(query.key, dropped, |s| {
                    let chunk = query.extract(s);
                    let drain = (!chunk.is_pending()).then(|| finish_settled_ui_session(s)).flatten();
                    (chunk, drain)
                })
                .unwrap_or_else(|| (HighlightChunk::empty(count, false), None))
        })
    }) else {
        enqueue_step(query.step(Some(build_source())));
        return fallback();
    };

    if let Some((chunk, drain)) = hit {
        if chunk.is_pending() {
            enqueue_step(query.step(None));
        } else if let Some(drain_end) = drain {
            enqueue_bg_drain(query.key, query.lang, query.content_id, query.base_line, drain_end);
        }
        return chunk;
    }

    let src = build_source();
    if query.source_bytes_hint > UI_SYNC_OPEN_MAX_BYTES || src.len() > UI_SYNC_OPEN_MAX_BYTES {
        enqueue_step(query.step(Some(src)));
        return fallback();
    }
    let mut session = SyntaxSession::new(Some(query.lang), &sanitize_bare_cr(&src));
    let chunk = query.extract(&mut session);
    let drain = (!chunk.is_pending()).then(|| finish_settled_ui_session(&mut session)).flatten();
    try_commit_off_ui(query.key, query.lang, query.content_id, query.base_line, session);
    if chunk.is_pending() {
        enqueue_step(query.step(Some(src)));
    } else if let Some(drain_end) = drain {
        enqueue_bg_drain(query.key, query.lang, query.content_id, query.base_line, drain_end);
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
pub(crate) fn request_recovery(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<Arc<str>>,
    last_line: u32,
) {
    if enqueue_recovery_raw(step_request(key, lang, content_id, base_line, source, last_line)) {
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
    let drain = finish_settled_worker_session(&mut session);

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
    drop(guard);
    if held && let Some(drain_end) = drain {
        enqueue_bg_drain(key, req.lang, req.new_content_id, 1, drain_end);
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
#[inline]
pub(crate) fn prewarm_diff_chunk(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    first: u32,
    last: u32,
    build_source: impl FnOnce() -> Arc<str>,
) -> Arc<HighlightChunk> {
    let mut build_source = Some(build_source);
    prewarm_diff_chunk_in(key, lang, content_id, base_line, first, last, &mut || {
        match build_source.take() {
            Some(f) => f(),
            None => unreachable!("build_source called at most once"),
        }
    })
}

#[inline(never)]
fn prewarm_diff_chunk_in(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    first: u32,
    last: u32,
    build_source: &mut dyn FnMut() -> Arc<str>,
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
        SyntaxSession::new(Some(lang), &sanitize_bare_cr(&src))
    });
    step_viewport(&mut session, first.saturating_sub(base_line) as usize, target_end, PREWARM_STEP_BUDGET);
    let chunk = HighlightChunk::from_session_offset(&mut session, base_line, first, last);
    let drain = finish_settled_worker_session(&mut session);

    if !existing_newer && !guard.is_cancelled() {
        let committed = with_pool_lock(|state, dropped| {
            state.commit_session(key, lang, content_id, base_line, session, dropped)
        });
        if guard.is_cancelled() {
            with_pool_lock(|_, _| {});
        } else if committed {
            drop(guard);
            if let Some(drain_end) = drain {
                enqueue_bg_drain(key, lang, content_id, base_line, drain_end);
            }
        }
    }
    chunk
}