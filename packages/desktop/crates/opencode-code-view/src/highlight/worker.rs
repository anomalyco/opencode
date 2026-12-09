//! Off-lock `SyntaxSession` stepping, worker dispatch, `wasm32` slice driver, non-blocking UI
//! chunk acquisition, and background prewarm helpers.

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use rune_kit::syntax::{StepBudget, SyntaxSession};

use super::pool::{
    ensure_thread_rest_hook, lock_pool_drained, release_sessions_off_ui, try_lock_pool_drained,
};
use super::queue::{
    ActiveGuard, StepRequest, begin_active, bump_settled_epoch, enqueue_raw, enqueue_recovery_raw,
    is_active_for, pop_next_job, requeue, wake_all,
};
#[cfg(target_arch = "wasm32")]
use super::queue::finish_wasm_slice;
#[cfg(not(target_arch = "wasm32"))]
use super::queue::mark_worker_unavailable;
use super::{HighlightChunk, SessionKey, SessionLease, diff_byte_range, sanitize_bare_cr};
use crate::CHUNK_LINES;

/// Largest source opened synchronously on the UI thread before delegating staging to the worker.
const UI_SYNC_OPEN_MAX_BYTES: usize = 512 * 1024;
/// Bounded UI-thread synchronous catch-up budget (`8,192` lines / `128 KiB`, matching the prior
/// one-shot `128 KiB` window so expanding gaps, go-to-line, Find, and post-rest scrolls settle
/// synchronously without plain-text flashes).
const UI_STEP_BUDGET: StepBudget = StepBudget::new(8_192, 128 * 1024);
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

#[cfg(not(target_arch = "wasm32"))]
fn kick_worker() {
    static WORKER_TX: OnceLock<Option<std::sync::mpsc::SyncSender<()>>> = OnceLock::new();
    let tx = WORKER_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        let Ok(()) = rune::task::serve("syntax-step", rx, |()| {
            while let Some((job, guard)) = pop_next_job() {
                if step_one_job(job, guard, WORKER_STEP_BUDGET) {
                    bump_settled_epoch();
                    wake_all();
                }
            }
            std::ops::ControlFlow::Continue(())
        }) else {
            mark_worker_unavailable();
            return None;
        };
        Some(tx)
    });
    if let Some(tx) = tx {
        tx.try_send(()).ok();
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
    let (checkout, evicted) = {
        let (mut state, dropped) = lock_pool_drained();
        let out = if state.has_newer(job.key, job.content_id) {
            Checkout::Stale
        } else if state.matches(job.key, job.lang, job.content_id, job.base_line) {
            match state.take_session(job.key) {
                Some(s) if !s.is_evicted() => Checkout::Live(s),
                _ => Checkout::Missing,
            }
        } else {
            Checkout::Missing
        };
        (out, dropped)
    };
    drop(evicted);

    let mut session = match checkout {
        Checkout::Stale => return false,
        Checkout::Live(s) => {
            job.source = None;
            s
        }
        Checkout::Missing => {
            // Session was LRU-evicted after its queued source was released; signal UI so
            // visible pending chunks can re-supply their `Arc<String>` without stranding.
            let Some(src) = job.source.take() else {
                return !guard.is_cancelled();
            };
            let clean = sanitize_bare_cr(&src);
            SyntaxSession::new(Some(job.lang), &clean)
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
    let (committed, replaced) = {
        let (mut state, mut dropped) = lock_pool_drained();
        if state.has_newer(job.key, job.content_id) {
            dropped.push(session);
            (false, dropped)
        } else {
            state.put_session(job.key, job.lang, job.content_id, job.base_line, session, &mut dropped);
            (true, dropped)
        }
    };
    drop(replaced);

    if !committed || guard.is_cancelled() {
        if committed {
            let (state, dropped) = lock_pool_drained();
            drop(state);
            drop(dropped);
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

/// Non-blocking UI-thread chunk acquisition backed by the shared `SyntaxSessionPool`.
pub(crate) fn ui_chunk(query: ChunkQuery<'_>, build_source: impl FnOnce() -> Arc<String>) -> Arc<HighlightChunk> {
    ensure_thread_rest_hook();
    if query.last < query.first {
        return HighlightChunk::empty(0, false);
    }
    let count = (query.last - query.first) as usize + 1;
    let target_end = query.last.saturating_sub(query.base_line).saturating_add(1) as usize;
    let fallback_chunk = |fb: Option<&Arc<HighlightChunk>>| {
        fb.cloned().unwrap_or_else(|| HighlightChunk::empty(count, true))
    };

    if is_active_for(query.key, query.content_id) {
        enqueue_step(StepRequest {
            key: query.key,
            lang: query.lang,
            content_id: query.content_id,
            base_line: query.base_line,
            source: None,
            target_end,
            seq: 0,
        });
        return fallback_chunk(query.fallback);
    }

    let Some((mut state, mut dropped)) = try_lock_pool_drained() else {
        enqueue_step(StepRequest {
            key: query.key,
            lang: query.lang,
            content_id: query.content_id,
            base_line: query.base_line,
            source: Some(build_source()),
            target_end,
            seq: 0,
        });
        return fallback_chunk(query.fallback);
    };

    let is_live = state.matches(query.key, query.lang, query.content_id, query.base_line)
        && state.peek(query.key).is_some_and(|s| !s.is_evicted());
    if !is_live {
        let src = build_source();
        if query.source_bytes_hint > UI_SYNC_OPEN_MAX_BYTES || src.len() > UI_SYNC_OPEN_MAX_BYTES {
            drop(state);
            release_sessions_off_ui(dropped);
            enqueue_step(StepRequest {
                key: query.key,
                lang: query.lang,
                content_id: query.content_id,
                base_line: query.base_line,
                source: Some(src),
                target_end,
                seq: 0,
            });
            return fallback_chunk(query.fallback);
        }
        drop(state);
        let clean = sanitize_bare_cr(&src);
        let mut session = SyntaxSession::new(Some(query.lang), &clean);
        let end = target_end.min(session.line_count());
        let vp = query.first.saturating_sub(query.base_line) as usize..end;
        if !session.is_viewport_ready(vp.clone()) && !session.is_faulted() {
            let _ = session.step(vp, UI_STEP_BUDGET);
        }
        let chunk = HighlightChunk::from_session_with_fallback(
            &mut session,
            query.base_line,
            query.first,
            query.last,
            query.fallback.map(Arc::as_ref),
        );
        if let Some((mut state2, mut dropped2)) = try_lock_pool_drained() {
            if !state2.has_newer(query.key, query.content_id) {
                state2.put_session(query.key, query.lang, query.content_id, query.base_line, session, &mut dropped2);
            } else {
                dropped2.push(session);
            }
            drop(state2);
            dropped.append(&mut dropped2);
        } else {
            dropped.push(session);
        }
        release_sessions_off_ui(dropped);
        if chunk.is_pending() {
            enqueue_step(StepRequest {
                key: query.key,
                lang: query.lang,
                content_id: query.content_id,
                base_line: query.base_line,
                source: Some(src),
                target_end,
                seq: 0,
            });
        }
        return chunk;
    }

    let built = state.with_session(query.key, &mut dropped, |s| {
        let end = target_end.min(s.line_count());
        let vp = query.first.saturating_sub(query.base_line) as usize..end;
        if !s.is_viewport_ready(vp.clone()) && !s.is_faulted() {
            let _ = s.step(vp, UI_STEP_BUDGET);
        }
        HighlightChunk::from_session_with_fallback(
            s,
            query.base_line,
            query.first,
            query.last,
            query.fallback.map(Arc::as_ref),
        )
    });
    drop(state);
    release_sessions_off_ui(dropped);

    let chunk = built.unwrap_or_else(|| HighlightChunk::empty(count, false));
    if chunk.is_pending() {
        enqueue_step(StepRequest {
            key: query.key,
            lang: query.lang,
            content_id: query.content_id,
            base_line: query.base_line,
            source: None,
            target_end,
            seq: 0,
        });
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
    let Some((mut state, mut dropped)) = try_lock_pool_drained() else {
        return RefreshOutcome::Busy;
    };
    let out = if !state.matches(key, lang, content_id, base_line) {
        RefreshOutcome::Evicted
    } else {
        match state.peek_mut(key) {
            Some(s) if !s.is_evicted() => {
                let chunk = HighlightChunk::from_session_with_fallback(s, base_line, first, last, fallback);
                state.drain_evicted(&mut dropped);
                RefreshOutcome::Chunk(chunk)
            }
            _ => RefreshOutcome::Evicted,
        }
    };
    drop(state);
    release_sessions_off_ui(dropped);
    out
}

pub(crate) fn request_settle(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<Arc<String>>,
    last_line: u32,
) {
    let target_end = last_line.saturating_sub(base_line).saturating_add(1) as usize;
    enqueue_step(StepRequest { key, lang, content_id, base_line, source, target_end, seq: 0 });
}

/// Non-evicting, lowest-priority (`seq = 0`) recovery enqueue for orphaned `Pending` chunks.
pub(crate) fn request_recovery(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<Arc<String>>,
    last_line: u32,
) {
    let target_end = last_line.saturating_sub(base_line).saturating_add(1) as usize;
    if enqueue_recovery_raw(StepRequest { key, lang, content_id, base_line, source, target_end, seq: 0 }) {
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

    let (existing_newer, prior_session, evicted) = {
        let (mut state, dropped) = lock_pool_drained();
        if state.has_newer(key, req.new_content_id) {
            (true, None, dropped)
        } else {
            let taken = req.prior_content_id.and_then(|prev_id| {
                if state.matches(key, req.lang, prev_id, 1) {
                    state.take_session(key).filter(|s| !s.is_evicted() && !s.is_faulted())
                } else {
                    None
                }
            });
            (false, taken, dropped)
        }
    };
    drop(evicted);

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

    let end = vp_end.min(session.line_count());
    if !session.is_viewport_ready(vp_start.min(end)..end) && !session.is_faulted() {
        let _ = session.step(vp_start.min(end)..end, PREWARM_STEP_BUDGET);
    }
    let chunks = extract_chunks(&mut session, 1, req.chunk_indices, req.total_lines);

    if existing_newer || guard.is_cancelled() {
        return (chunks, None);
    }

    let (held, replaced) = {
        let (mut state, mut dropped) = lock_pool_drained();
        if state.has_newer(key, req.new_content_id) {
            dropped.push(session);
            (false, dropped)
        } else {
            state.put_session(key, req.lang, req.new_content_id, 1, session, &mut dropped);
            (state.matches(key, req.lang, req.new_content_id, 1), dropped)
        }
    };
    drop(replaced);

    if held && guard.is_cancelled() {
        let (state, dropped) = lock_pool_drained();
        drop(state);
        drop(dropped);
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
pub(crate) fn prewarm_diff_chunk(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    first: u32,
    last: u32,
    build_source: impl FnOnce() -> Arc<String>,
) -> Arc<HighlightChunk> {
    if last < first {
        return HighlightChunk::empty(0, false);
    }
    let target_end = last.saturating_sub(base_line).saturating_add(1) as usize;
    let guard = begin_active(key, content_id);

    let (existing_newer, taken, evicted) = {
        let (mut state, dropped) = lock_pool_drained();
        if state.has_newer(key, content_id) {
            (true, None, dropped)
        } else if state.matches(key, lang, content_id, base_line) {
            (false, state.take_session(key).filter(|s| !s.is_evicted()), dropped)
        } else {
            (false, None, dropped)
        }
    };
    drop(evicted);

    let mut session = match taken {
        Some(s) => s,
        None => {
            let src = build_source();
            let clean = sanitize_bare_cr(&src);
            SyntaxSession::new(Some(lang), &clean)
        }
    };
    let end = target_end.min(session.line_count());
    let vp = first.saturating_sub(base_line) as usize..end;
    if !session.is_viewport_ready(vp.clone()) && !session.is_faulted() {
        let _ = session.step(vp, PREWARM_STEP_BUDGET);
    }
    let chunk = HighlightChunk::from_session_offset(&mut session, base_line, first, last);

    if !existing_newer && !guard.is_cancelled() {
        let replaced = {
            let (mut state, mut dropped) = lock_pool_drained();
            if !state.has_newer(key, content_id) {
                state.put_session(key, lang, content_id, base_line, session, &mut dropped);
            } else {
                dropped.push(session);
            }
            dropped
        };
        drop(replaced);
        if guard.is_cancelled() {
            let (state, dropped) = lock_pool_drained();
            drop(state);
            drop(dropped);
        }
    }
    chunk
}