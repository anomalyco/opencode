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
pub const SYNTAX_POOL_MAX_SESSIONS: usize = 8;
/// Maximum aggregate heap bytes across active pooled [`SyntaxSession`]s (12 MiB).
pub const SYNTAX_POOL_MAX_BYTES: usize = 12 * 1024 * 1024;
/// Target aggregate byte ceiling enforced during periodic 30 s active sweeps (4 MiB).
pub const SYNTAX_POOL_ACTIVE_SWEEP_BYTES: usize = 4 * 1024 * 1024;
/// Minimum evicted session bytes before offloading `SyntaxSession` drop from the UI thread.
const OFF_UI_DROP_MIN_BYTES: usize = 64 * 1024;

static POOL: OnceLock<Mutex<PoolState>> = OnceLock::new();

thread_local! {
    static REST_HOOK_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

struct SessionMeta {
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    last_touch: u64,
}

pub(super) struct PoolState {
    pool: SyntaxSessionPool<SessionKey>,
    /// Exact LRU (`0`) -> MRU (`len - 1`) mirror of `pool`'s internal order for O(1) metadata sync.
    order: Vec<SessionKey>,
    meta: HashMap<SessionKey, SessionMeta>,
    touch_seq: u64,
    last_sweep_touch: u64,
}

impl PoolState {
    fn new() -> Self {
        Self {
            pool: SyntaxSessionPool::new(SYNTAX_POOL_MAX_SESSIONS, SYNTAX_POOL_MAX_BYTES),
            order: Vec::new(),
            meta: HashMap::new(),
            touch_seq: 0,
            last_sweep_touch: 0,
        }
    }

    fn bump_touch(&mut self) -> u64 {
        self.touch_seq = self.touch_seq.saturating_add(1);
        self.touch_seq
    }

    fn promote_order(&mut self, key: SessionKey) {
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            let back = self.order.len() - 1;
            if pos != back {
                self.order[pos..].rotate_left(1);
            }
        } else {
            self.order.push(key);
        }
    }

    fn sync_evicted_lru(&mut self) {
        let drop_n = self.order.len().saturating_sub(self.pool.len());
        if drop_n > 0 {
            for evicted in self.order.drain(..drop_n) {
                self.meta.remove(&evicted);
            }
            crate::shrink_map_slack(&mut self.meta, 8);
        }
    }

    pub(super) fn matches(&self, key: SessionKey, lang: &'static str, content_id: u64, base_line: u32) -> bool {
        self.meta
            .get(&key)
            .is_some_and(|m| m.lang == lang && m.content_id == content_id && m.base_line == base_line)
    }

    pub(super) fn has_newer(&self, key: SessionKey, content_id: u64) -> bool {
        self.meta.get(&key).is_some_and(|m| m.content_id > content_id)
    }

    pub(super) fn take(&mut self, key: SessionKey) -> Option<SyntaxSession> {
        let removed = self.pool.remove(&key)?;
        self.order.retain(|k| *k != key);
        self.meta.remove(&key);
        crate::shrink_map_slack(&mut self.meta, 8);
        Some(removed)
    }

    /// Installs a `SyntaxSession` built outside `POOL` using a zero-allocation `Lang::PLAIN`
    /// placeholder swap, returning any replaced or evicted sessions to drop off-lock.
    pub(super) fn insert_session(
        &mut self,
        key: SessionKey,
        lang: &'static str,
        content_id: u64,
        base_line: u32,
        mut session: SyntaxSession,
        dropped: &mut Vec<SyntaxSession>,
    ) {
        let touch = self.bump_touch();
        if let Some(old) = self.take(key) {
            dropped.push(old);
        }
        while self.pool.len() >= SYNTAX_POOL_MAX_SESSIONS
            || (!self.pool.is_empty() && self.pool.total_bytes() > SYNTAX_POOL_MAX_BYTES)
        {
            let Some(&oldest) = self.order.first() else { break };
            let Some(old) = self.take(oldest) else { break };
            dropped.push(old);
        }
        let slot = self.pool.open(key, None, "");
        std::mem::swap(slot, &mut session);
        self.order.push(key);
        self.meta.insert(key, SessionMeta { lang, content_id, base_line, last_touch: touch });
        while self.pool.len() > 1 && self.pool.total_bytes() > SYNTAX_POOL_MAX_BYTES {
            let Some(&oldest) = self.order.first() else { break };
            let Some(old) = self.take(oldest) else { break };
            dropped.push(old);
        }
        let _ = self.pool.enforce_budget();
        self.sync_evicted_lru();
    }

    pub(super) fn with_session<R>(&mut self, key: SessionKey, f: impl FnOnce(&mut SyntaxSession) -> R) -> Option<R> {
        let touch = self.bump_touch();
        let out = self.pool.with_session(&key, f)?;
        self.promote_order(key);
        if let Some(m) = self.meta.get_mut(&key) {
            m.last_touch = touch;
        }
        self.sync_evicted_lru();
        Some(out)
    }

    /// Runs `f` on `key`'s session without advancing `last_touch` (upstream
    /// `SyntaxSessionPool::with_session` still promotes `key` to MRU, mirrored in `self.order`).
    pub(super) fn with_session_quiet<R>(
        &mut self,
        key: SessionKey,
        f: impl FnOnce(&mut SyntaxSession) -> R,
    ) -> Option<R> {
        let out = self.pool.with_session(&key, f)?;
        self.promote_order(key);
        self.sync_evicted_lru();
        Some(out)
    }

    fn clear_into(&mut self, dropped: &mut Vec<SyntaxSession>) -> bool {
        let had = !self.pool.is_empty() || !self.order.is_empty();
        let keys = std::mem::take(&mut self.order);
        for key in keys {
            if let Some(old) = self.pool.remove(&key) {
                dropped.push(old);
            }
        }
        self.pool.clear();
        self.order.shrink_to_fit();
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
                    if let Some(old) = self.take(SessionKey::File(id)) {
                        dropped.push(old);
                    }
                }
                CancelFilter::DiffDoc(doc) => {
                    let keys: Vec<SessionKey> = self
                        .order
                        .iter()
                        .copied()
                        .filter(|k| matches!(k, SessionKey::Diff { doc: d, .. } if *d == doc))
                        .collect();
                    for key in keys {
                        if let Some(old) = self.take(key) {
                            dropped.push(old);
                        }
                    }
                }
                CancelFilter::Exact(key, content_id) => {
                    if self.meta.get(&key).is_some_and(|m| m.content_id == content_id)
                        && let Some(old) = self.take(key)
                    {
                        dropped.push(old);
                    }
                }
            }
        }
    }

    fn sweep_active(&mut self, dropped: &mut Vec<SyntaxSession>) {
        while self.pool.len() > 1 && self.pool.total_bytes() > SYNTAX_POOL_MAX_BYTES {
            let Some(&oldest) = self.order.first() else { break };
            let Some(old) = self.take(oldest) else { break };
            dropped.push(old);
        }
        let _ = self.pool.evict_over_budget();
        self.sync_evicted_lru();
        let keys: Vec<SessionKey> = self.order.clone();
        for key in keys {
            let _ = self.with_session_quiet(key, |s| {
                s.shrink_scratch();
                let _ = s.compact_if_bloated();
            });
        }
        if self.pool.len() == 1
            && self.pool.total_bytes() > SYNTAX_POOL_MAX_BYTES
            && let Some(&lone) = self.order.first()
            && let Some(old) = self.take(lone)
        {
            dropped.push(old);
        }
        let _ = self.pool.evict_over_budget();
        self.sync_evicted_lru();
        while self.pool.total_bytes() > SYNTAX_POOL_ACTIVE_SWEEP_BYTES {
            let can_drop = match self.order.first() {
                None => false,
                Some(_) if self.pool.len() > 1 => true,
                Some(lone) => self.meta.get(lone).is_none_or(|m| m.last_touch <= self.last_sweep_touch),
            };
            if !can_drop {
                break;
            }
            let Some(&oldest) = self.order.first() else { break };
            let Some(old) = self.take(oldest) else { break };
            dropped.push(old);
        }
        crate::shrink_map_slack(&mut self.meta, 8);
        crate::shrink_vec_slack(&mut self.order, 8);
        self.last_sweep_touch = self.touch_seq;
    }

    fn overhead_bytes(&self) -> usize {
        self.order
            .capacity()
            .saturating_mul(std::mem::size_of::<SessionKey>())
            .saturating_add(
                self.meta
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(SessionKey, SessionMeta)>()),
            )
            .saturating_add(
                self.pool
                    .len()
                    .saturating_mul(std::mem::size_of::<(SessionKey, SyntaxSession)>()),
            )
    }
}

fn pool() -> &'static Mutex<PoolState> {
    POOL.get_or_init(|| Mutex::new(PoolState::new()))
}

pub(super) fn lock_pool_drained() -> (MutexGuard<'static, PoolState>, Vec<SyntaxSession>) {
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

pub(super) fn try_lock_pool_drained() -> Option<(MutexGuard<'static, PoolState>, Vec<SyntaxSession>)> {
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

pub(super) fn release_sessions_off_ui(dropped: Vec<SyntaxSession>) {
    if dropped.is_empty() {
        return;
    }
    let bytes: usize = dropped.iter().map(SyntaxSession::memory_bytes).sum();
    if bytes >= OFF_UI_DROP_MIN_BYTES {
        crate::prepared::drop_off_ui(dropped);
    }
}

fn try_flush_removals() {
    if !has_pending_removals() || POOL.get().is_none() {
        return;
    }
    if let Some((state, dropped)) = try_lock_pool_drained() {
        drop(state);
        release_sessions_off_ui(dropped);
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
pub(crate) fn remove_file_doc(doc_id: u64) {
    let _ = cancel_jobs(CancelFilter::File(doc_id), POOL.get().is_some());
    try_flush_removals();
}

/// Non-blocking removal of all `(file, side)` pooled syntax sessions for `diff_doc_id`.
pub(crate) fn remove_diff_doc(diff_doc_id: u64) {
    let _ = cancel_jobs(CancelFilter::DiffDoc(diff_doc_id), POOL.get().is_some());
    try_flush_removals();
}

/// Non-blocking removal of an unapplied `Prepared` session lease matching `(key, content_id)`.
pub(crate) fn remove_if_content(key: SessionKey, content_id: u64) {
    let _ = cancel_jobs(CancelFilter::Exact(key, content_id), POOL.get().is_some());
    try_flush_removals();
}

/// Active and rest memory sweep for the shared [`SyntaxSessionPool`].
///
/// On `full_rest` (`App::on_rest`), bumps `SETTLED_EPOCH` whenever jobs or sessions are cleared
/// (without scheduling a wake during rest) so pending viewers recover cleanly on the next wake.
pub fn sweep_syntax_pool(full_rest: bool) {
    if full_rest {
        let cancelled = cancel_jobs(CancelFilter::All, POOL.get().is_some());
        let mut had_sessions = false;
        let mut contended = false;
        if POOL.get().is_some() {
            if let Some((mut state, mut dropped)) = try_lock_pool_drained() {
                had_sessions = !dropped.is_empty() || state.clear_into(&mut dropped);
                drop(state);
                release_sessions_off_ui(dropped);
            } else {
                contended = true;
            }
        }
        if cancelled || had_sessions || contended {
            bump_settled_epoch();
        }
        return;
    }
    if POOL.get().is_some()
        && let Some((mut state, mut dropped)) = try_lock_pool_drained()
    {
        state.sweep_active(&mut dropped);
        drop(state);
        release_sessions_off_ui(dropped);
    }
}

/// Strictly disjoint wrapper heap bytes owned by the syntax pool metadata, LRU ring, inline pool
/// slots, and exclusively owned queued diff-side source buffers (non-blocking via `try_lock`).
/// `SyntaxSession` linear memory and scratch live under the `rune.kit.syntax` `procwatch::Gauge`.
pub fn syntax_pool_overhead_bytes() -> usize {
    let pool_meta = POOL.get().and_then(try_lock_unpoison).map_or(0, |s| s.overhead_bytes());
    pool_meta.saturating_add(queue_overhead_bytes())
}