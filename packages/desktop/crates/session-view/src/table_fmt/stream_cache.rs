//! Bounded 4-slot settled-prefix TLS cache for streaming GFM table enhancement.
//!
//! Keeps up to four `(doc_key, role)` slots (`Full`, `Prefix`, `Tail`, `Unkeyed`) via an explicit
//! LRU state machine so `stream_prefix`'s `prefix_el`, `tail_el`, and concurrent split-pane
//! streaming replies never evict and rebuild each other's table scan buffer. Each slot retains the
//! exact source prefix up to the last immutable newline/closed table, its sorted edits, a reusable
//! output buffer (`OutBuf::Unedited` allocates zero bytes until an edit lands), and an explicit
//! [`OutputLineage`] classifying whether the enhanced output is strictly prefix-monotonic for
//! verified-append `StreamSourceKey` reuse.

use std::cell::{Cell, RefCell};

use opencode_ui::readability::table_look;

use super::{
    Edit, EnhancedView, FenceState, ScanStep, StreamEditState, append_edited_slice, extra_bytes,
    scan_from,
};

/// Maximum concurrent streaming table scan buffers retained in TLS (`prefix_el` + `tail_el`
/// across two concurrent split-pane streams without thrashing).
const MAX_STREAM_SLOTS: usize = 4;
/// Hard ceiling on heap bytes retained by a single streaming table cache slot.
const MAX_SLOT_BYTES: usize = 128 * 1024;
/// Hard ceiling on total heap bytes retained across all streaming table cache slots in TLS.
const MAX_STREAM_CACHE_BYTES: usize = 256 * 1024;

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

/// Cache slot identity separating `prefix_el`, `tail_el`, and concurrent panes/views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableCacheKey {
    pub(crate) doc_key: u64,
    pub(crate) role: StreamRole,
}

impl TableCacheKey {
    pub(crate) const fn new(doc_key: u64, role: StreamRole) -> Self {
        Self { doc_key, role }
    }

    const fn unkeyed() -> Self {
        Self { doc_key: 0, role: StreamRole::Unkeyed }
    }
}

/// Explicit output buffer state for a cached streaming prefix.
enum OutBuf {
    /// No edits have been applied yet; zero bytes allocated.
    Unedited,
    /// Reusable output buffer holding the enhanced (or verbatim, while an open table is
    /// unsettled) settled prefix in `buf[..settled_len]`.
    Buffered { buf: String, settled_len: usize },
}

/// Explicit monotonicity state of a cached streaming output buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputLineage {
    /// Zero edits (`edit_epoch == 0`), or all edits reside inside the immutable settled prefix
    /// (`edit_epoch > 0`) and no new edits landed since `edit_epoch` was allocated.
    PrefixMonotonic { edit_epoch: u64 },
    /// At least one edit resides in the unsettled tail (an open streaming table is still mutating
    /// earlier header/separator/cell bytes in place).
    MutatingTail,
}

fn next_edit_epoch() -> u64 {
    NEXT_EDIT_EPOCH.with(|e| {
        let cur = e.get().max(1);
        e.set(cur.wrapping_add(1).max(1));
        cur
    })
}

fn step_lineage(
    prev: OutputLineage,
    old_settled_edits: usize,
    step: &ScanStep,
    total_edits: usize,
) -> OutputLineage {
    if step.has_unsettled_edits(total_edits) {
        return OutputLineage::MutatingTail;
    }
    if total_edits == 0 {
        return match prev {
            OutputLineage::PrefixMonotonic { edit_epoch: 0 } => {
                OutputLineage::PrefixMonotonic { edit_epoch: 0 }
            }
            _ => OutputLineage::PrefixMonotonic { edit_epoch: next_edit_epoch() },
        };
    }
    if step.settled_edits_len > old_settled_edits {
        return OutputLineage::PrefixMonotonic { edit_epoch: next_edit_epoch() };
    }
    match prev {
        OutputLineage::PrefixMonotonic { edit_epoch } if edit_epoch > 0 => {
            OutputLineage::PrefixMonotonic { edit_epoch }
        }
        _ => OutputLineage::PrefixMonotonic { edit_epoch: next_edit_epoch() },
    }
}

struct ActiveStream {
    settled_src: String,
    settled_fence: FenceState,
    edits: Vec<Edit>,
    settled_edits_len: usize,
    out: OutBuf,
    lineage: OutputLineage,
}

impl ActiveStream {
    fn heap_bytes(&self) -> usize {
        let out_bytes = match &self.out {
            OutBuf::Unedited => 0,
            OutBuf::Buffered { buf, .. } => buf.capacity(),
        };
        std::mem::size_of::<Self>()
            .saturating_add(self.settled_src.capacity())
            .saturating_add(self.edits.capacity().saturating_mul(std::mem::size_of::<Edit>()))
            .saturating_add(out_bytes)
    }

    fn matches_prefix(&self, src: &str) -> bool {
        !self.settled_src.is_empty()
            && src.len() >= self.settled_src.len()
            && src.as_bytes().starts_with(self.settled_src.as_bytes())
    }

    fn advance_settled(&mut self, src: &str, step: ScanStep) {
        let old_settled = self.settled_src.len();
        if step.settled_cursor <= old_settled {
            return;
        }
        self.settled_src.push_str(&src[old_settled..step.settled_cursor]);
        self.settled_fence = step.settled_fence;
        let new_edits = &self.edits[self.settled_edits_len..step.settled_edits_len];
        match &mut self.out {
            OutBuf::Unedited if step.settled_edits_len > 0 => {
                let mut buf = String::with_capacity(step.settled_cursor + extra_bytes(new_edits));
                buf.push_str(&src[..old_settled]);
                append_edited_slice(&mut buf, src, old_settled, step.settled_cursor, new_edits);
                let settled_len = buf.len();
                self.out = OutBuf::Buffered { buf, settled_len };
            }
            OutBuf::Buffered { buf, settled_len } => {
                buf.truncate(*settled_len);
                append_edited_slice(buf, src, old_settled, step.settled_cursor, new_edits);
                *settled_len = buf.len();
            }
            OutBuf::Unedited => {}
        }
        self.settled_edits_len = step.settled_edits_len;
    }

    fn prepare_view(&mut self, src: &str) -> Option<EnhancedView<'_>> {
        if self.edits.is_empty() {
            return None;
        }
        let settled_src_len = self.settled_src.len();
        let tail_edits = &self.edits[self.settled_edits_len..];
        match &mut self.out {
            OutBuf::Buffered { buf, settled_len } => {
                buf.truncate(*settled_len);
                append_edited_slice(buf, src, settled_src_len, src.len(), tail_edits);
            }
            OutBuf::Unedited => {
                let mut buf = String::with_capacity(src.len() + extra_bytes(tail_edits));
                buf.push_str(&src[..settled_src_len]);
                append_edited_slice(&mut buf, src, settled_src_len, src.len(), tail_edits);
                self.out = OutBuf::Buffered { buf, settled_len: settled_src_len };
            }
        }
        let state = match self.lineage {
            OutputLineage::PrefixMonotonic { edit_epoch } if edit_epoch > 0 => {
                StreamEditState::SettledPrefixOnly { edit_epoch }
            }
            _ => StreamEditState::UnsettledOrUncached,
        };
        match &self.out {
            OutBuf::Buffered { buf, .. } => Some(EnhancedView::edited(buf.as_str(), &self.edits, state)),
            OutBuf::Unedited => unreachable!(),
        }
    }
}

enum SlotState {
    Empty,
    Occupied { key: TableCacheKey, last_used: u64, stream: Box<ActiveStream> },
}

enum CacheEvent<'a> {
    TakeForStream { key: TableCacheKey, src: &'a str },
    TakeForSettle { src: &'a str },
    Reinstall { key: TableCacheKey, stream: Box<ActiveStream> },
    DropKey { key: TableCacheKey },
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
                                if k.role == StreamRole::Unkeyed && stream.matches_prefix(src) =>
                            {
                                Some((i, stream.settled_src.len()))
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
                        SlotState::Occupied { stream, .. } if stream.matches_prefix(src) => {
                            Some((i, stream.settled_src.len()))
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
    static NEXT_EDIT_EPOCH: Cell<u64> = const { Cell::new(1) };
}

pub(crate) fn cache_bytes() -> usize {
    STREAM_CACHE.with(|c| c.try_borrow().map_or(0, |cache| cache.total_bytes()))
}

pub(crate) fn rest_trim() {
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
    Cached { st: Box<ActiveStream>, reinstall: Option<(TableCacheKey, u64)> },
}

impl PreparedStream {
    fn view<'a>(&'a mut self, src: &'a str) -> EnhancedView<'a> {
        match self {
            Self::Borrowed => EnhancedView::borrowed(src),
            Self::Uncached { out, edits } => EnhancedView::edited(
                out.as_str(),
                edits.as_slice(),
                StreamEditState::UnsettledOrUncached,
            ),
            Self::Cached { st, .. } => {
                st.prepare_view(src).unwrap_or_else(|| EnhancedView::borrowed(src))
            }
        }
    }

    fn finish(self) {
        if let Self::Cached { st, reinstall: Some((key, epoch)) } = self {
            reinstall_stream_cache(st, key, epoch);
        }
    }
}

fn enhance_uncached(src: &str, streaming: bool) -> PreparedStream {
    if !src.contains('|') || !src.contains("--") {
        return PreparedStream::Borrowed;
    }
    enhance_uncached_cold(src, streaming)
}

#[cold]
#[inline(never)]
fn enhance_uncached_cold(src: &str, streaming: bool) -> PreparedStream {
    let mut edits = Vec::new();
    scan_from(src, streaming, 0, FenceState::Open, &mut edits);
    if edits.is_empty() {
        return PreparedStream::Borrowed;
    }
    let mut out = String::with_capacity(src.len() + extra_bytes(&edits));
    append_edited_slice(&mut out, src, 0, src.len(), &edits);
    PreparedStream::Uncached { out, edits }
}

#[cold]
#[inline(never)]
fn oversized_stream_cold(src: &str, streaming: bool, key: TableCacheKey) -> PreparedStream {
    STREAM_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            cache.step(CacheEvent::DropKey { key });
        }
    });
    enhance_uncached(src, streaming)
}

#[cold]
#[inline(never)]
fn init_active_stream_cold(src: &str, streaming: bool) -> Box<ActiveStream> {
    ensure_rest_hook();
    let mut st = Box::new(ActiveStream {
        settled_src: String::new(),
        settled_fence: FenceState::Open,
        edits: Vec::new(),
        settled_edits_len: 0,
        out: OutBuf::Unedited,
        lineage: OutputLineage::PrefixMonotonic { edit_epoch: 0 },
    });
    let step = scan_from(src, streaming, 0, FenceState::Open, &mut st.edits);
    let total_edits = st.edits.len();
    st.lineage = step_lineage(st.lineage, 0, &step, total_edits);
    st.advance_settled(src, step);
    st
}

fn reinstall_stream_cache(st: Box<ActiveStream>, key: TableCacheKey, epoch: u64) {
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
            st.edits.truncate(st.settled_edits_len);
            let old_settled = st.settled_src.len();
            scan_from(src, false, old_settled, st.settled_fence, &mut st.edits);
            st.lineage = OutputLineage::MutatingTail;
            return PreparedStream::Cached { st, reinstall: None };
        }
        return enhance_uncached(src, false);
    }

    let key = cache_key.unwrap_or_else(TableCacheKey::unkeyed);
    if src.len() > MAX_SLOT_BYTES {
        return oversized_stream_cold(src, streaming, key);
    }
    let epoch = TRIM_EPOCH.with(Cell::get);
    let prev = STREAM_CACHE.with(|c| {
        c.try_borrow_mut().ok().map(|mut cache| cache.step(CacheEvent::TakeForStream { key, src }))
    });
    let Some(prev) = prev else {
        return enhance_uncached(src, streaming);
    };
    let st = match prev {
        CacheEffect::Taken(mut st) if st.matches_prefix(src) => {
            st.edits.truncate(st.settled_edits_len);
            let old_settled = st.settled_src.len();
            let old_settled_edits = st.settled_edits_len;
            let step = scan_from(src, streaming, old_settled, st.settled_fence, &mut st.edits);
            let total_edits = st.edits.len();
            st.lineage = step_lineage(st.lineage, old_settled_edits, &step, total_edits);
            st.advance_settled(src, step);
            st
        }
        _ => {
            if !src.contains('|') || !src.contains("--") {
                return PreparedStream::Borrowed;
            }
            init_active_stream_cold(src, streaming)
        }
    };
    PreparedStream::Cached { st, reinstall: Some((key, epoch)) }
}

/// Enhances GFM tables in `src` when [`TableLook::ConsoleV2`] is active, passing a borrowed
/// [`EnhancedView`] to `f`. While `streaming` is true (or `cache_key` carries [`StreamRole::Prefix`]),
/// caches the settled prefix in a bounded 4-slot `(doc_key, role)` TLS LRU so subsequent tokens and
/// concurrent split/pane renders avoid re-parsing earlier tables and reuse output buffers in place.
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
    let mut prepared = prepare_enhanced_stream(src, streaming, cache_key);
    let res = f(&prepared.view(src));
    prepared.finish();
    res
}
