//! Bounded 4-slot settled-prefix TLS cache for streaming GFM table enhancement.
//!
//! Keeps up to four `(doc_key, role)` slots (`Full`, `Prefix`, `Tail`, `Unkeyed`) via an explicit
//! LRU state machine so `stream_prefix`'s `prefix_el`, `tail_el`, and concurrent split-pane
//! streaming replies never evict and rebuild each other's table scan buffer. Each slot delegates
//! per-stream state to [`ActiveStream`]: either a zero-copy verified append-only epoch
//! ([`PrefixCheck::Verified`]) or exact retained prefix bytes ([`PrefixCheck::Unverified`]), an
//! optional open-table checkpoint for growing trailing tables, a reusable output buffer, and an
//! explicit monotonicity epoch for verified-append `StreamSourceKey` reuse.

// `session-view` has no `build.rs` check-cfg for `rune_wasm_split` (passed via `RUSTFLAGS` by
// `scripts/web.ps1`); keep `Cargo.toml` untouched and scope the allow to this module.
#![allow(unexpected_cfgs)]

use std::cell::{Cell, RefCell};

use opencode_ui::readability::table_look;

use super::active_stream::{ActiveStream, MAX_SLOT_BYTES, PrefixCheck};
use super::{
    Edit, EnhancedView, ScanArgs, StreamEditState, append_edited_slice, extra_bytes, scan_from,
};

/// Maximum concurrent streaming table scan buffers retained in TLS (`prefix_el` + `tail_el`
/// across two concurrent split-pane streams without thrashing).
const MAX_STREAM_SLOTS: usize = 4;
/// Hard ceiling on total heap bytes retained across all streaming table cache slots in TLS.
const MAX_STREAM_CACHE_BYTES: usize = 256 * 1024;

/// Returns the exclusive byte end offset (`pos + 2`) of the first `"--"` in `bytes`.
#[inline]
fn first_double_dash_end(bytes: &[u8]) -> Option<usize> {
    let mut i = 0;
    while let Some(rel) = memchr::memchr(b'-', &bytes[i..]) {
        let pos = i + rel;
        if bytes.get(pos + 1) == Some(&b'-') {
            return Some(pos + 2);
        }
        i = pos + 1;
    }
    None
}

/// Logical role of a cached table-format stream within one document/view (`doc_key`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamRole {
    /// Unsplit streaming reply or reasoning part.
    Full,
    /// Settled prefix half of a split streaming reply (`stream_prefix.rs`).
    Prefix,
    /// Active trailing half of a split streaming reply (`stream_prefix.rs`).
    Tail,
    /// Streaming caller without an authoritative `StreamSourceKey`.
    Unkeyed,
}

/// Slot-lookup identity ignoring per-call `verified_epoch` so epoch advances replace the same slot.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SlotKey {
    doc_key: u64,
    role: StreamRole,
}

/// Cache slot identity separating `prefix_el`, `tail_el`, and concurrent panes/views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableCacheKey {
    pub(crate) doc_key: u64,
    pub(crate) role: StreamRole,
    verified_epoch: Option<u64>,
}

impl TableCacheKey {
    pub(crate) const fn new(doc_key: u64, role: StreamRole) -> Self {
        Self { doc_key, role, verified_epoch: None }
    }

    /// Attaches a verified append-only `StreamSourceKey::epoch` matching `src.len()`.
    pub(crate) const fn with_epoch(mut self, epoch: u64) -> Self {
        self.verified_epoch = Some(epoch);
        self
    }

    const fn unkeyed() -> Self {
        Self { doc_key: 0, role: StreamRole::Unkeyed, verified_epoch: None }
    }

    const fn slot_key(self) -> SlotKey {
        SlotKey { doc_key: self.doc_key, role: self.role }
    }
}

enum SlotState {
    Empty,
    Occupied { key: SlotKey, last_used: u64, stream: Box<ActiveStream> },
}

enum CacheEvent<'a> {
    TakeForStream { key: SlotKey, src: &'a str },
    TakeForSettle { src: &'a str },
    Reinstall { key: SlotKey, stream: Box<ActiveStream> },
    DropKey { key: SlotKey },
    Clear,
}

enum CacheEffect {
    None,
    Taken(Box<ActiveStream>),
}

struct StreamCache {
    slots: [SlotState; MAX_STREAM_SLOTS],
    clock: u64,
}

impl StreamCache {
    const fn new() -> Self {
        Self { slots: [const { SlotState::Empty }; MAX_STREAM_SLOTS], clock: 0 }
    }

    fn total_bytes(&self) -> usize {
        self.slots.iter().fold(0usize, |acc, slot| match slot {
            SlotState::Empty => acc,
            SlotState::Occupied { stream, .. } => acc.saturating_add(stream.heap_bytes()),
        })
    }

    fn lru_slot(&self, skip: Option<usize>) -> Option<usize> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                if skip == Some(i) {
                    return None;
                }
                match slot {
                    SlotState::Occupied { last_used, .. } => Some((i, *last_used)),
                    SlotState::Empty => None,
                }
            })
            .min_by_key(|&(_, used)| used)
            .map(|(i, _)| i)
    }

    fn step(&mut self, event: CacheEvent<'_>) -> CacheEffect {
        match event {
            CacheEvent::TakeForStream { key, src } => {
                let idx = if key.role != StreamRole::Unkeyed {
                    self.slots.iter().position(|slot| {
                        matches!(slot, SlotState::Occupied { key: k, .. } if *k == key)
                    })
                } else {
                    self.slots
                        .iter()
                        .enumerate()
                        .filter_map(|(i, slot)| match slot {
                            SlotState::Occupied { key: k, stream, .. }
                                if k.role == StreamRole::Unkeyed
                                    && stream.matches_unverified_prefix(src) =>
                            {
                                Some((i, stream.prefix_match_len()))
                            }
                            _ => None,
                        })
                        .max_by_key(|&(_, len)| len)
                        .map(|(i, _)| i)
                };
                let Some(idx) = idx else {
                    return CacheEffect::None;
                };
                match std::mem::replace(&mut self.slots[idx], SlotState::Empty) {
                    SlotState::Occupied { stream, .. } => CacheEffect::Taken(stream),
                    SlotState::Empty => CacheEffect::None,
                }
            }
            CacheEvent::TakeForSettle { src } => {
                let idx = self
                    .slots
                    .iter()
                    .enumerate()
                    .filter_map(|(i, slot)| match slot {
                        SlotState::Occupied { stream, .. }
                            if stream.matches_unverified_prefix(src) =>
                        {
                            Some((i, stream.prefix_match_len()))
                        }
                        _ => None,
                    })
                    .max_by_key(|&(_, len)| len)
                    .map(|(i, _)| i);
                let Some(idx) = idx else {
                    return CacheEffect::None;
                };
                match std::mem::replace(&mut self.slots[idx], SlotState::Empty) {
                    SlotState::Occupied { stream, .. } => CacheEffect::Taken(stream),
                    SlotState::Empty => CacheEffect::None,
                }
            }
            CacheEvent::Reinstall { key, stream } => {
                if stream.heap_bytes() > MAX_SLOT_BYTES {
                    return CacheEffect::None;
                }
                if key.role != StreamRole::Unkeyed
                    && self
                        .slots
                        .iter()
                        .any(|slot| matches!(slot, SlotState::Occupied { key: k, .. } if *k == key))
                {
                    return CacheEffect::None;
                }
                self.clock = self.clock.wrapping_add(1);
                let target = self
                    .slots
                    .iter()
                    .position(|slot| matches!(slot, SlotState::Empty))
                    .or_else(|| self.lru_slot(None))
                    .unwrap_or(0);
                self.slots[target] = SlotState::Occupied { key, last_used: self.clock, stream };
                while self.total_bytes() > MAX_STREAM_CACHE_BYTES {
                    let Some(evict) = self.lru_slot(Some(target)) else {
                        break;
                    };
                    self.slots[evict] = SlotState::Empty;
                }
                CacheEffect::None
            }
            CacheEvent::DropKey { key } => {
                if key.role != StreamRole::Unkeyed {
                    for slot in &mut self.slots {
                        if matches!(slot, SlotState::Occupied { key: k, .. } if *k == key) {
                            *slot = SlotState::Empty;
                        }
                    }
                }
                CacheEffect::None
            }
            CacheEvent::Clear => {
                for slot in &mut self.slots {
                    *slot = SlotState::Empty;
                }
                CacheEffect::None
            }
        }
    }
}

thread_local! {
    static STREAM_CACHE: RefCell<StreamCache> = const { RefCell::new(StreamCache::new()) };
    static TRIM_EPOCH: Cell<u64> = const { Cell::new(0) };
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn cache_bytes() -> usize {
    cache_bytes_inner()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn cache_bytes() -> usize {
    split_bridge::cache_bytes()
}

fn cache_bytes_inner() -> usize {
    STREAM_CACHE.with(|c| c.try_borrow().map_or(0, |cache| cache.total_bytes()))
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn rest_trim() {
    rest_trim_inner();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn rest_trim() {
    split_bridge::rest_trim();
}

fn rest_trim_inner() {
    TRIM_EPOCH.with(|e| e.set(e.get().wrapping_add(1)));
    STREAM_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.step(CacheEvent::Clear);
        }
    });
}

/// Registers a dedicated thread rest hook so `STREAM_CACHE` always clears on rest even when
/// `timeline::projection::SESSIONS` is empty (e.g. standalone markdown/compaction views).
fn ensure_rest_hook() {
    thread_local! {
        static REGISTERED: Cell<bool> = const { Cell::new(false) };
    }
    REGISTERED.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_trim);
        }
    });
}

enum PreparedStream {
    Borrowed,
    Uncached { out: String, edits: Vec<Edit> },
    Cached { st: Box<ActiveStream>, reinstall: Option<(SlotKey, u64)> },
}

impl PreparedStream {
    fn view<'a>(&'a self, src: &'a str) -> EnhancedView<'a> {
        match self {
            Self::Borrowed => EnhancedView::borrowed(src),
            Self::Uncached { out, edits } => EnhancedView::edited(
                out.as_str(),
                edits.as_slice(),
                StreamEditState::UnsettledOrUncached,
            ),
            Self::Cached { st, .. } => st.view(src),
        }
    }

    fn finish(self) {
        if let Self::Cached { st, reinstall: Some((key, epoch)) } = self {
            reinstall_stream_cache(st, key, epoch);
        }
    }
}

fn enhance_uncached(src: &str, streaming: bool) -> PreparedStream {
    let bytes = src.as_bytes();
    if memchr::memchr(b'|', bytes).is_none() || first_double_dash_end(bytes).is_none() {
        return PreparedStream::Borrowed;
    }
    enhance_uncached_cold(src, streaming)
}

#[cold]
#[inline(never)]
fn enhance_uncached_cold(src: &str, streaming: bool) -> PreparedStream {
    let mut edits = Vec::new();
    scan_from(src, ScanArgs::fresh(streaming, false, false), &mut edits);
    if edits.is_empty() {
        return PreparedStream::Borrowed;
    }
    let mut out = String::with_capacity(src.len() + extra_bytes(&edits));
    append_edited_slice(&mut out, src, 0, src.len(), &edits);
    PreparedStream::Uncached { out, edits }
}

#[cold]
#[inline(never)]
fn oversized_stream_cold(src: &str, streaming: bool, key: SlotKey) -> PreparedStream {
    STREAM_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.step(CacheEvent::DropKey { key });
        }
    });
    enhance_uncached(src, streaming)
}

#[cold]
#[inline(never)]
fn init_waiting_stream_cold(epoch: u64, src_len: usize, streaming: bool) -> Box<ActiveStream> {
    ensure_rest_hook();
    ActiveStream::new_waiting(epoch, src_len, streaming)
}

#[cold]
#[inline(never)]
fn init_active_stream_cold(
    src: &str,
    streaming: bool,
    verified_epoch: Option<u64>,
    double_dash_end: usize,
) -> Box<ActiveStream> {
    ensure_rest_hook();
    ActiveStream::new_active(src, streaming, verified_epoch, double_dash_end)
}

fn reinstall_stream_cache(st: Box<ActiveStream>, key: SlotKey, epoch: u64) {
    // Drop rather than reinstall if `rest_trim` ran during `f`, a nested render installed a newer
    // entry for `key`, or retained capacity exceeded `MAX_SLOT_BYTES`.
    if TRIM_EPOCH.with(Cell::get) == epoch && st.heap_bytes() <= MAX_SLOT_BYTES {
        STREAM_CACHE.with(|c| {
            let Ok(mut cache) = c.try_borrow_mut() else {
                return;
            };
            cache.step(CacheEvent::Reinstall { key, stream: st });
        });
    }
}

fn prepare_enhanced_stream(
    src: &str,
    streaming: bool,
    cache_key: Option<TableCacheKey>,
) -> PreparedStream {
    let keep_slot = streaming || cache_key.is_some_and(|k| k.role == StreamRole::Prefix);
    if !keep_slot {
        let taken = STREAM_CACHE.with(|c| {
            c.try_borrow_mut().ok().and_then(|mut cache| {
                match cache.step(CacheEvent::TakeForSettle { src }) {
                    CacheEffect::Taken(st) => Some(st),
                    CacheEffect::None => None,
                }
            })
        });
        if let Some(mut st) = taken {
            st.advance(src, false, false, false, false);
            st.mark_mutating_tail();
            return PreparedStream::Cached { st, reinstall: None };
        }
        return enhance_uncached(src, false);
    }

    let key = cache_key.unwrap_or_else(TableCacheKey::unkeyed);
    let slot_key = key.slot_key();
    if key.verified_epoch.is_none() && src.len() > MAX_SLOT_BYTES {
        return oversized_stream_cold(src, streaming, slot_key);
    }
    let epoch = TRIM_EPOCH.with(Cell::get);
    let prev = STREAM_CACHE.with(|c| {
        c.try_borrow_mut()
            .ok()
            .map(|mut cache| cache.step(CacheEvent::TakeForStream { key: slot_key, src }))
    });
    let Some(prev) = prev else {
        return enhance_uncached(src, streaming);
    };
    if let CacheEffect::Taken(mut st) = prev {
        match (&st.prefix, key.verified_epoch) {
            (
                PrefixCheck::Verified { epoch: pe, validated_len, last_src_len, last_streaming },
                Some(ke),
            ) if *pe == ke => {
                let (validated_len, last_src_len, last_streaming) =
                    (*validated_len, *last_src_len, *last_streaming);
                if src.len() == last_src_len && streaming == last_streaming {
                    return PreparedStream::Cached { st, reinstall: Some((slot_key, epoch)) };
                }
                match st.double_dash_end {
                    None if src.len() >= validated_len => {
                        let start = validated_len.saturating_sub(1);
                        let Some(rel_end) = first_double_dash_end(&src.as_bytes()[start..]) else {
                            st.set_verified_bounds(src.len(), src.len(), streaming);
                            return PreparedStream::Cached {
                                st,
                                reinstall: Some((slot_key, epoch)),
                            };
                        };
                        st.double_dash_end = Some(start + rel_end);
                        st.advance(src, streaming, true, false, true);
                        return PreparedStream::Cached { st, reinstall: Some((slot_key, epoch)) };
                    }
                    Some(_) if src.len() >= st.verified_min_len(validated_len) => {
                        st.advance(src, streaming, true, src.len() >= last_src_len, true);
                        return PreparedStream::Cached { st, reinstall: Some((slot_key, epoch)) };
                    }
                    _ => {}
                }
            }
            (PrefixCheck::Unverified { .. }, None) if st.matches_unverified_prefix(src) => {
                st.advance(src, streaming, false, false, true);
                st.sync_unverified_prefix(src);
                return PreparedStream::Cached { st, reinstall: Some((slot_key, epoch)) };
            }
            _ => {}
        }
    }

    let bytes = src.as_bytes();
    if memchr::memchr(b'|', bytes).is_none() {
        return PreparedStream::Borrowed;
    }
    let Some(dd_end) = first_double_dash_end(bytes) else {
        let Some(verified_epoch) = key.verified_epoch else {
            return PreparedStream::Borrowed;
        };
        let st = init_waiting_stream_cold(verified_epoch, src.len(), streaming);
        return PreparedStream::Cached { st, reinstall: Some((slot_key, epoch)) };
    };
    let st = init_active_stream_cold(src, streaming, key.verified_epoch, dd_end);
    PreparedStream::Cached { st, reinstall: Some((slot_key, epoch)) }
}

/// Enhances GFM tables in `src` when [`TableLook::ConsoleV2`] is active, passing a borrowed
/// [`EnhancedView`] to `f`. While `streaming` is true (or `cache_key` carries [`StreamRole::Prefix`]),
/// caches the settled prefix and any open trailing table checkpoint in a bounded 4-slot
/// `(doc_key, role)` TLS LRU so subsequent tokens and concurrent split/pane renders avoid
/// re-parsing earlier tables or committed rows and reuse output buffers in place.
#[inline]
pub(crate) fn with_enhanced_tables<R>(
    src: &str,
    streaming: bool,
    cache_key: Option<TableCacheKey>,
    f: impl FnOnce(&EnhancedView<'_>) -> R,
) -> R {
    if !table_look().enhances_markdown() {
        return f(&EnhancedView::borrowed(src));
    }
    with_enhanced_tables_inner(src, streaming, cache_key, f)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn with_enhanced_tables_inner<R>(
    src: &str,
    streaming: bool,
    cache_key: Option<TableCacheKey>,
    f: impl FnOnce(&EnhancedView<'_>) -> R,
) -> R {
    let prepared = prepare_enhanced_stream(src, streaming, cache_key);
    let res = f(&prepared.view(src));
    prepared.finish();
    res
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn with_enhanced_tables_inner<R>(
    src: &str,
    streaming: bool,
    cache_key: Option<TableCacheKey>,
    f: impl FnOnce(&EnhancedView<'_>) -> R,
) -> R {
    split_bridge::with_enhanced(src, streaming, cache_key, f)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::cell::{Cell, RefCell};

    use rune::Tracked;

    use super::{
        EnhancedView, MAX_STREAM_SLOTS, SlotKey, StreamRole, TableCacheKey, cache_bytes_inner,
        first_double_dash_end, prepare_enhanced_stream, rest_trim_inner,
    };
    use crate::diagram::DetailsSplitBridge;

    const STATE_IDLE: u8 = 0;
    const STATE_LOADING: u8 = 1;
    const STATE_READY: u8 = 2;
    const STATE_FAILED: u8 = 3;

    #[derive(Clone, Copy)]
    struct TableFmtHooks {
        #[allow(clippy::type_complexity)]
        with_enhanced: fn(&str, bool, Option<TableCacheKey>, &mut dyn FnMut(&EnhancedView<'_>)),
        cache_bytes: fn() -> usize,
        rest_trim: fn(),
    }

    #[derive(Clone, Copy)]
    struct PrecheckSlot {
        key: SlotKey,
        epoch: u64,
        len: usize,
        last_used: u64,
        has_pipe: bool,
        has_double_dash: bool,
    }

    struct PrecheckCache {
        slots: [Option<PrecheckSlot>; MAX_STREAM_SLOTS],
        clock: u64,
    }

    impl PrecheckCache {
        const fn new() -> Self {
            Self { slots: [None; MAX_STREAM_SLOTS], clock: 0 }
        }

        fn check(&mut self, key: SlotKey, epoch: u64, keep_slot: bool, bytes: &[u8]) -> bool {
            let existing = self.slots.iter().position(|s| s.is_some_and(|e| e.key == key));
            if let Some(idx) = existing
                && let Some(mut slot) = self.slots[idx]
                && slot.epoch == epoch
                && bytes.len() >= slot.len
            {
                if bytes.len() > slot.len {
                    slot.has_pipe =
                        slot.has_pipe || memchr::memchr(b'|', &bytes[slot.len..]).is_some();
                    slot.has_double_dash = slot.has_double_dash
                        || first_double_dash_end(&bytes[slot.len.saturating_sub(1)..]).is_some();
                    slot.len = bytes.len();
                }
                let found = slot.has_pipe && slot.has_double_dash;
                self.slots[idx] = if keep_slot {
                    self.clock = self.clock.wrapping_add(1);
                    slot.last_used = self.clock;
                    Some(slot)
                } else {
                    None
                };
                return found;
            }
            let has_pipe = memchr::memchr(b'|', bytes).is_some();
            let has_double_dash =
                (keep_slot || has_pipe) && first_double_dash_end(bytes).is_some();
            if keep_slot {
                let target = existing
                    .or_else(|| self.slots.iter().position(Option::is_none))
                    .or_else(|| {
                        self.slots
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, s)| s.map_or(0, |e| e.last_used))
                            .map(|(i, _)| i)
                    })
                    .unwrap_or(0);
                self.clock = self.clock.wrapping_add(1);
                self.slots[target] = Some(PrecheckSlot {
                    key,
                    epoch,
                    len: bytes.len(),
                    last_used: self.clock,
                    has_pipe,
                    has_double_dash,
                });
            } else if let Some(idx) = existing {
                self.slots[idx] = None;
            }
            has_pipe && has_double_dash
        }
    }

    thread_local! {
        static HOOKS: Cell<Option<TableFmtHooks>> = const { Cell::new(None) };
        static STATE: Cell<u8> = const { Cell::new(STATE_IDLE) };
        static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
        static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
        static TABLE_FMT_GEN: Tracked<()> = Tracked::new(());
        static PRECHECK: RefCell<PrecheckCache> = const { RefCell::new(PrecheckCache::new()) };
    }

    fn clear_precheck() {
        PRECHECK.with(|c| {
            if let Ok(mut cache) = c.try_borrow_mut() {
                cache.slots = [None; MAX_STREAM_SLOTS];
            }
        });
    }

    fn may_have_table(bytes: &[u8], streaming: bool, cache_key: Option<TableCacheKey>) -> bool {
        if let Some(key) = cache_key
            && let Some(epoch) = key.verified_epoch
            && key.role != StreamRole::Unkeyed
        {
            let keep_slot = streaming || key.role == StreamRole::Prefix;
            let cached = PRECHECK.with(|c| {
                c.try_borrow_mut()
                    .ok()
                    .map(|mut cache| cache.check(key.slot_key(), epoch, keep_slot, bytes))
            });
            if let Some(found) = cached {
                return found;
            }
        }
        memchr::memchr(b'|', bytes).is_some() && first_double_dash_end(bytes).is_some()
    }

    fn with_enhanced_trampoline(
        src: &str,
        streaming: bool,
        cache_key: Option<TableCacheKey>,
        cb: &mut dyn FnMut(&EnhancedView<'_>),
    ) {
        let prepared = prepare_enhanced_stream(src, streaming, cache_key);
        cb(&prepared.view(src));
        prepared.finish();
    }

    // Hook-registration and readiness bridge anchored on `DetailsSplitBridge` so `table_fmt`
    // stays private without modifying `session-view/src/lib.rs`.
    impl DetailsSplitBridge {
        #[doc(hidden)]
        pub fn install_table_fmt_hooks() {
            HOOKS.set(Some(TableFmtHooks {
                with_enhanced: with_enhanced_trampoline,
                cache_bytes: cache_bytes_inner,
                rest_trim: rest_trim_inner,
            }));
            LOAD_REQ.set(false);
            HOST_WAKE.set(None);
            clear_precheck();
            if STATE.replace(STATE_READY) != STATE_READY {
                TABLE_FMT_GEN.with(Tracked::touch);
            }
        }

        #[doc(hidden)]
        pub fn register_table_fmt_wake(wake: fn()) {
            if matches!(STATE.get(), STATE_IDLE | STATE_LOADING) {
                HOST_WAKE.set(Some(wake));
            }
        }

        #[doc(hidden)]
        pub fn mark_table_fmt_loading() {
            if STATE.get() == STATE_IDLE {
                STATE.set(STATE_LOADING);
            }
        }

        #[doc(hidden)]
        pub fn mark_table_fmt_failed() {
            if STATE.get() != STATE_READY {
                STATE.set(STATE_FAILED);
                LOAD_REQ.set(false);
                HOST_WAKE.set(None);
                clear_precheck();
            }
        }

        #[doc(hidden)]
        #[inline]
        pub fn has_table_fmt_request() -> bool {
            LOAD_REQ.get()
        }

        #[doc(hidden)]
        #[inline]
        pub fn take_table_fmt_request() -> bool {
            LOAD_REQ.replace(false)
        }

        #[doc(hidden)]
        #[inline]
        pub fn take_table_fmt_deferred() -> bool {
            DEFERRED_RENDERED.replace(false)
        }
    }

    #[inline]
    pub(super) fn cache_bytes() -> usize {
        HOOKS.get().map_or(0, |h| (h.cache_bytes)())
    }

    #[inline]
    pub(super) fn rest_trim() {
        if let Some(h) = HOOKS.get() {
            (h.rest_trim)();
        } else {
            clear_precheck();
        }
    }

    pub(super) fn with_enhanced<R>(
        src: &str,
        streaming: bool,
        cache_key: Option<TableCacheKey>,
        f: impl FnOnce(&EnhancedView<'_>) -> R,
    ) -> R {
        if let Some(hooks) = HOOKS.get() {
            let mut f = Some(f);
            let mut out = None;
            (hooks.with_enhanced)(src, streaming, cache_key, &mut |view: &EnhancedView<'_>| {
                if let Some(call) = f.take() {
                    out = Some(call(view));
                }
            });
            return if let Some(res) = out {
                res
            } else if let Some(call) = f {
                call(&EnhancedView::borrowed(src))
            } else {
                unreachable!("table_fmt split hook invokes callback before returning")
            };
        }
        let state = STATE.get();
        if state == STATE_FAILED || !may_have_table(src.as_bytes(), streaming, cache_key) {
            return f(&EnhancedView::borrowed(src));
        }
        TABLE_FMT_GEN.with(|cell| Tracked::token(cell).record());
        DEFERRED_RENDERED.set(true);
        if state == STATE_IDLE && !LOAD_REQ.replace(true) && let Some(wake) = HOST_WAKE.get() {
            wake();
        }
        f(&EnhancedView::borrowed(src))
    }
}
