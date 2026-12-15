//! Shared LRU [`SyntaxSessionPool`] wrapper, deferred removal draining, active/rest eviction
//! sweeps, and strictly disjoint wrapper memory accounting.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

use rune_kit::syntax::{SyntaxSession, SyntaxSessionPool};

use super::SessionKey;
use super::queue::{
    CancelFilter, bump_settled_epoch, cancel_jobs, has_pending_removals, lock_unpoison,
    queue_overhead_bytes, restore_pending_removals, take_pending_removals, try_lock_unpoison,
};

/// Maximum live [`SyntaxSession`] instances retained simultaneously in the shared LRU pool.
#[cfg(not(target_arch = "wasm32"))]
pub const SYNTAX_POOL_MAX_SESSIONS: usize = 16;
#[cfg(target_arch = "wasm32")]
pub const SYNTAX_POOL_MAX_SESSIONS: usize = 6;
/// Maximum aggregate heap bytes across active pooled [`SyntaxSession`]s (12 MiB native / 3 MiB wasm32).
#[cfg(not(target_arch = "wasm32"))]
pub const SYNTAX_POOL_MAX_BYTES: usize = 12 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub const SYNTAX_POOL_MAX_BYTES: usize = 3 * 1024 * 1024;
/// Target aggregate byte ceiling enforced during periodic 30 s active sweeps (1.5 MiB native / 512 KiB wasm32).
#[cfg(not(target_arch = "wasm32"))]
pub const SYNTAX_POOL_ACTIVE_SWEEP_BYTES: usize = 1536 * 1024;
#[cfg(target_arch = "wasm32")]
pub const SYNTAX_POOL_ACTIVE_SWEEP_BYTES: usize = 512 * 1024;

static POOL: OnceLock<Mutex<PoolState>> = OnceLock::new();

thread_local! {
    static REST_HOOK_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

struct SessionMeta {
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    web_gen: u64,
    fallback_auto: bool,
    last_touch: u64,
}

pub(super) struct PoolState {
    pool: SyntaxSessionPool<SessionKey>,
    meta: HashMap<SessionKey, SessionMeta>,
    touch_seq: u64,
    last_sweep_touch: u64,
}

impl PoolState {
    fn new() -> Self {
        Self {
            pool: SyntaxSessionPool::new(SYNTAX_POOL_MAX_SESSIONS, SYNTAX_POOL_MAX_BYTES),
            meta: HashMap::new(),
            touch_seq: 0,
            last_sweep_touch: 0,
        }
    }

    fn bump_touch(&mut self) -> u64 {
        self.touch_seq = self.touch_seq.saturating_add(1);
        self.touch_seq
    }

    fn sync_evicted(&mut self, evicted: Vec<(SessionKey, SyntaxSession)>, dropped: &mut Vec<SyntaxSession>) {
        if evicted.is_empty() {
            return;
        }
        for (key, session) in evicted {
            self.meta.remove(&key);
            dropped.push(session);
        }
        crate::shrink_map_slack(&mut self.meta, 8);
    }

    pub(super) fn matches(&self, key: SessionKey, lang: &'static str, content_id: u64, base_line: u32) -> bool {
        let ready_gen = rune_kit::syntax::web_ready_generation();
        self.meta.get(&key).is_some_and(|m| {
            m.lang == lang
                && m.content_id == content_id
                && m.base_line == base_line
                && (!m.fallback_auto || m.web_gen == ready_gen)
        })
    }

    pub(super) fn has_newer(&self, key: SessionKey, content_id: u64) -> bool {
        self.meta.get(&key).is_some_and(|m| m.content_id > content_id)
    }

    pub(super) fn peek(&self, key: SessionKey) -> Option<&SyntaxSession> {
        self.pool.peek(&key)
    }

    pub(super) fn peek_mut(&mut self, key: SessionKey) -> Option<&mut SyntaxSession> {
        self.pool.peek_mut(&key)
    }

    pub(super) fn drain_evicted(&mut self, dropped: &mut Vec<SyntaxSession>) {
        let mut evicted = Vec::new();
        self.pool.drain_evicted(&mut evicted);
        self.sync_evicted(evicted, dropped);
    }

    pub(super) fn take_session(&mut self, key: SessionKey) -> Option<SyntaxSession> {
        let removed = self.pool.take_session(&key)?;
        self.meta.remove(&key);
        crate::shrink_map_slack(&mut self.meta, 8);
        self.pool.compact_capacity();
        Some(removed)
    }

    /// Installs a `SyntaxSession` built or stepped outside `POOL` unless fenced by a newer
    /// `content_id`, pushing fenced, replaced, or evicted sessions into `dropped` so heavy drops
    /// stay outside the mutex and off the UI thread.
    pub(super) fn commit_session(
        &mut self,
        key: SessionKey,
        lang: &'static str,
        content_id: u64,
        base_line: u32,
        session: SyntaxSession,
        dropped: &mut Vec<SyntaxSession>,
    ) -> bool {
        if self.has_newer(key, content_id) {
            dropped.push(session);
            return false;
        }
        let touch = self.bump_touch();
        let fallback_auto = session.stamp().lexer_digest != rune_kit::syntax::LEXER_DIGEST;
        let mut evicted = Vec::new();
        self.pool.put_session(key, session, &mut evicted);
        self.sync_evicted(evicted, dropped);
        self.meta.insert(
            key,
            SessionMeta {
                lang,
                content_id,
                base_line,
                web_gen: rune_kit::syntax::web_ready_generation(),
                fallback_auto,
                last_touch: touch,
            },
        );
        true
    }

    pub(super) fn with_session<R>(
        &mut self,
        key: SessionKey,
        dropped: &mut Vec<SyntaxSession>,
        f: impl FnOnce(&mut SyntaxSession) -> R,
    ) -> Option<R> {
        let touch = self.bump_touch();
        let mut evicted = Vec::new();
        let (out, fallback_auto) = self.pool.with_session_into(&key, &mut evicted, |s| {
            let out = f(s);
            let fb = s.stamp().lexer_digest != rune_kit::syntax::LEXER_DIGEST;
            (out, fb)
        })?;
        self.sync_evicted(evicted, dropped);
        if let Some(m) = self.meta.get_mut(&key) {
            m.last_touch = touch;
            m.fallback_auto = fallback_auto;
            if fallback_auto {
                m.web_gen = rune_kit::syntax::web_ready_generation();
            }
        }
        Some(out)
    }

    fn clear_into(&mut self, dropped: &mut Vec<SyntaxSession>) -> bool {
        let mut evicted = Vec::new();
        let had = self.pool.clear_into(&mut evicted) > 0;
        dropped.extend(evicted.into_iter().map(|(_, s)| s));
        crate::clear_shrink_map(&mut self.meta, 0);
        self.last_sweep_touch = self.touch_seq;
        had
    }

    fn apply_removals(&mut self, filters: &[CancelFilter], dropped: &mut Vec<SyntaxSession>) {
        for &filter in filters {
            match filter {
                CancelFilter::All => {
                    let _ = self.clear_into(dropped);
                }
                CancelFilter::File(id) => {
                    if let Some(old) = self.take_session(SessionKey::File(id)) {
                        dropped.push(old);
                    }
                }
                CancelFilter::DiffDoc(doc) => {
                    let mut evicted = Vec::new();
                    self.pool.remove_matching_into(
                        |k| matches!(k, SessionKey::Diff { doc: d, .. } if *d == doc),
                        &mut evicted,
                    );
                    self.sync_evicted(evicted, dropped);
                    self.pool.compact_capacity();
                }
                CancelFilter::Key(key) => {
                    if let Some(old) = self.take_session(key) {
                        dropped.push(old);
                    }
                }
                CancelFilter::Exact(key, content_id) => {
                    if self.meta.get(&key).is_some_and(|m| m.content_id == content_id)
                        && let Some(old) = self.take_session(key)
                    {
                        dropped.push(old);
                    }
                }
            }
        }
    }

    fn compact_scratch_only(&mut self, dropped: &mut Vec<SyntaxSession>) {
        let mut evicted = Vec::new();
        for (_, session) in self.pool.iter_mut() {
            if !session.freeze_if_ready() {
                session.shrink_scratch();
                let _ = session.compact_if_bloated();
            }
        }
        self.pool.evict_over_budget_into(&mut evicted);
        self.sync_evicted(evicted, dropped);
        self.pool.compact_capacity();
    }

    fn sweep_active(&mut self, dropped: &mut Vec<SyntaxSession>) {
        let mut evicted = Vec::new();
        for (_, session) in self.pool.iter_mut() {
            if !session.freeze_if_ready() {
                session.shrink_scratch();
                let _ = session.compact_if_bloated();
            }
        }
        self.pool.evict_over_budget_into(&mut evicted);
        while self.pool.total_bytes() > SYNTAX_POOL_ACTIVE_SWEEP_BYTES {
            let can_drop = match self.pool.oldest_key() {
                None => false,
                Some(_) if self.pool.len() > 1 => true,
                Some(lone) => self.meta.get(lone).is_none_or(|m| m.last_touch <= self.last_sweep_touch),
            };
            if !can_drop {
                break;
            }
            let Some(pair) = self.pool.pop_oldest() else { break };
            evicted.push(pair);
        }
        self.sync_evicted(evicted, dropped);
        self.pool.compact_capacity();
        self.last_sweep_touch = self.touch_seq;
    }

    fn overhead_bytes(&self) -> usize {
        self.meta
            .capacity()
            .saturating_mul(std::mem::size_of::<(SessionKey, SessionMeta)>())
            .saturating_add(
                self.pool
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(SessionKey, SyntaxSession)>()),
            )
    }
}

fn pool() -> &'static Mutex<PoolState> {
    POOL.get_or_init(|| Mutex::new(PoolState::new()))
}

fn lock_pool_drained() -> (MutexGuard<'static, PoolState>, Vec<SyntaxSession>) {
    let mut dropped = Vec::new();
    loop {
        let batch = take_pending_removals();
        let mut state = lock_unpoison(pool());
        if !batch.is_empty() {
            state.apply_removals(&batch, &mut dropped);
        }
        if !has_pending_removals() {
            return (state, dropped);
        }
        drop(state);
        dropped.clear();
    }
}

fn try_lock_pool_drained() -> Option<(MutexGuard<'static, PoolState>, Vec<SyntaxSession>)> {
    let batch = take_pending_removals();
    let Some(mut state) = try_lock_unpoison(pool()) else {
        restore_pending_removals(batch);
        return None;
    };
    let mut dropped = Vec::new();
    if !batch.is_empty() {
        state.apply_removals(&batch, &mut dropped);
    }
    Some((state, dropped))
}

fn release_sessions_off_ui(dropped: Vec<SyntaxSession>) {
    if !dropped.is_empty() {
        crate::prepared::drop_off_ui(dropped);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn dispatch_bg_sweep(evict_lru: bool) {
    use std::sync::atomic::{AtomicU8, Ordering};
    const COMPACT_BIT: u8 = 0b001;
    const ACTIVE_BIT: u8 = 0b010;
    const QUEUED_BIT: u8 = 0b100;
    static PENDING: AtomicU8 = AtomicU8::new(0);
    static SWEEP_QUEUE: OnceLock<rune::task::Queue<()>> = OnceLock::new();

    let bit = if evict_lru { ACTIVE_BIT } else { COMPACT_BIT };
    let prev = PENDING.fetch_or(bit | QUEUED_BIT, Ordering::AcqRel);
    if (prev & QUEUED_BIT) != 0 {
        return;
    }
    let queue = SWEEP_QUEUE.get_or_init(|| {
        rune::task::queue("syntax-sweep", |()| {
            loop {
                let flags = PENDING.swap(0, Ordering::AcqRel);
                let run_active = (flags & ACTIVE_BIT) != 0;
                let run_compact = (flags & COMPACT_BIT) != 0;
                if !run_active && !run_compact {
                    break;
                }
                if POOL.get().is_some() {
                    with_pool_lock(|state, dropped| {
                        if run_active {
                            state.sweep_active(dropped);
                        } else {
                            state.compact_scratch_only(dropped);
                        }
                    });
                }
                if PENDING.load(Ordering::Acquire) == 0 {
                    break;
                }
            }
            std::ops::ControlFlow::Continue(())
        })
    });
    if queue.send(()).is_err() {
        PENDING.store(0, Ordering::Release);
    }
}

/// Runs `f` with the drained pool lock held, dropping evicted sessions only after releasing the
/// mutex (for background worker threads).
pub(super) fn with_pool_lock<R>(f: impl FnOnce(&mut PoolState, &mut Vec<SyntaxSession>) -> R) -> R {
    let (mut state, mut dropped) = lock_pool_drained();
    let out = f(&mut state, &mut dropped);
    drop(state);
    drop(dropped);
    out
}

/// Non-blocking UI-thread pool transaction: runs `f` with the drained pool lock held, drops the
/// mutex, and offloads heavy evicted sessions via `release_sessions_off_ui`.
pub(super) fn try_with_pool_off_ui<R>(
    f: impl FnOnce(&mut PoolState, &mut Vec<SyntaxSession>) -> R,
) -> Option<R> {
    let (mut state, mut dropped) = try_lock_pool_drained()?;
    let out = f(&mut state, &mut dropped);
    drop(state);
    release_sessions_off_ui(dropped);
    Some(out)
}

/// Non-blocking UI-thread commit of a freshly stepped session, offloading its drop if contended.
pub(super) fn try_commit_off_ui(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    session: SyntaxSession,
) {
    let mut pending = Some(session);
    let _ = try_with_pool_off_ui(|state, dropped| {
        if let Some(s) = pending.take() {
            state.commit_session(key, lang, content_id, base_line, s, dropped);
        }
    });
    if let Some(s) = pending {
        release_sessions_off_ui(vec![s]);
    }
}

fn cancel_and_flush(filter: CancelFilter) {
    let _ = cancel_jobs(filter, POOL.get().is_some());
    if has_pending_removals() && POOL.get().is_some() {
        let _ = try_with_pool_off_ui(|_, _| {});
    }
}

pub(super) fn ensure_thread_rest_hook() {
    REST_HOOK_REGISTERED.with(|flag| {
        if !flag.replace(true) {
            rune::register_thread_rest_hook(clear_pool_on_rest);
        }
    });
}

fn clear_pool_on_rest() {
    sweep_syntax_pool(true);
}

/// Non-blocking removal of a file document's pooled syntax session (never blocks the UI thread).
pub(crate) fn remove_file_doc(doc_id: u64) { cancel_and_flush(CancelFilter::File(doc_id)); }

/// Non-blocking removal of all `(file, side)` pooled syntax sessions for `diff_doc_id`.
pub(crate) fn remove_diff_doc(diff_doc_id: u64) { cancel_and_flush(CancelFilter::DiffDoc(diff_doc_id)); }

/// Non-blocking removal of one pooled syntax session by exact [`SessionKey`].
pub(crate) fn remove_session(key: SessionKey) { cancel_and_flush(CancelFilter::Key(key)); }

/// Non-blocking removal of an unapplied `Prepared` session lease matching `(key, content_id)`.
pub(crate) fn remove_if_content(key: SessionKey, content_id: u64) { cancel_and_flush(CancelFilter::Exact(key, content_id)); }

/// Off-UI scratch shrink and bloated-lexer compaction for the shared [`SyntaxSessionPool`]
/// without LRU-evicting still-mounted documents (used on explicit view/tab close when other
/// documents or windows remain open).
pub fn compact_syntax_pool() {
    if POOL.get().is_none() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    dispatch_bg_sweep(false);
    #[cfg(target_arch = "wasm32")]
    let _ = try_with_pool_off_ui(|state, dropped| state.compact_scratch_only(dropped));
}

/// Active and rest memory sweep for the shared [`SyntaxSessionPool`].
///
/// On `full_rest` (`App::on_rest`), bumps `SETTLED_EPOCH` whenever jobs or sessions are cleared
/// (without scheduling a wake during rest) so pending viewers recover cleanly on the next wake.
pub fn sweep_syntax_pool(full_rest: bool) {
    if full_rest {
        let cancelled = cancel_jobs(CancelFilter::All, POOL.get().is_some());
        #[cfg(target_arch = "wasm32")]
        let cleared_or_contended = POOL.get().is_some()
            && try_lock_pool_drained().is_none_or(|(mut state, mut dropped)| {
                let cleared = !dropped.is_empty() || state.clear_into(&mut dropped);
                drop(state);
                drop(dropped);
                cleared
            });
        #[cfg(not(target_arch = "wasm32"))]
        let cleared_or_contended = POOL.get().is_some()
            && try_with_pool_off_ui(|state, dropped| !dropped.is_empty() || state.clear_into(dropped))
                .unwrap_or(true);
        if cancelled || cleared_or_contended {
            bump_settled_epoch();
        }
        return;
    }
    if POOL.get().is_some() {
        #[cfg(not(target_arch = "wasm32"))]
        dispatch_bg_sweep(true);
        #[cfg(target_arch = "wasm32")]
        let _ = try_with_pool_off_ui(|state, dropped| state.sweep_active(dropped));
    }
}

/// Strictly disjoint wrapper heap bytes owned by the syntax pool metadata, inline pool slots,
/// and exclusively owned queued diff-side source buffers (non-blocking via `try_lock`).
/// `SyntaxSession` linear memory and scratch live under the `rune.kit.syntax` `procwatch::Gauge`.
pub fn syntax_pool_overhead_bytes() -> usize {
    let pool_meta = POOL.get().and_then(try_lock_unpoison).map_or(0, |s| s.overhead_bytes());
    pool_meta.saturating_add(queue_overhead_bytes())
}
