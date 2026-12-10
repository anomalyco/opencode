//! Settled-prefix TLS cache for streaming GFM table enhancement.
//!
//! While a reply streams, keeps the exact source prefix up to the last immutable newline/closed
//! table plus its sorted edits and a reusable output buffer (`OutBuf::Unedited` allocates zero
//! bytes until an edit actually lands). On each appended token, only the unsettled tail is scanned
//! and written into the reusable output buffer.

use std::cell::{Cell, RefCell};

use opencode_ui::readability::table_look;

use super::{
    Edit, EnhancedView, FenceState, ScanStep, append_edited_slice, extra_bytes, scan_from,
};

/// Hard ceiling on total heap bytes retained by the streaming table cache in TLS.
const MAX_STREAM_CACHE_BYTES: usize = 128 * 1024;

/// Explicit output buffer state for the cached streaming prefix.
enum OutBuf {
    /// No edits have been applied yet; zero bytes allocated.
    Unedited,
    /// Reusable output buffer holding the enhanced (or verbatim, while an open table is
    /// unsettled) settled prefix in `buf[..settled_len]`.
    Buffered { buf: String, settled_len: usize },
}

struct ActiveStream {
    settled_src: String,
    settled_fence: FenceState,
    edits: Vec<Edit>,
    settled_edits_len: usize,
    out: OutBuf,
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
        match &self.out {
            OutBuf::Buffered { buf, .. } => Some(EnhancedView::edited(buf.as_str(), &self.edits)),
            OutBuf::Unedited => unreachable!(),
        }
    }
}

enum StreamCache {
    Empty,
    Active(Box<ActiveStream>),
}

thread_local! {
    static STREAM_CACHE: RefCell<StreamCache> = const { RefCell::new(StreamCache::Empty) };
    static TRIM_EPOCH: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn cache_bytes() -> usize {
    STREAM_CACHE.with(|c| {
        c.try_borrow().map_or(0, |slot| match &*slot {
            StreamCache::Empty => 0,
            StreamCache::Active(st) => st.heap_bytes(),
        })
    })
}

pub(crate) fn rest_trim() {
    TRIM_EPOCH.with(|e| e.set(e.get().wrapping_add(1)));
    STREAM_CACHE.with(|c| {
        if let Ok(mut slot) = c.try_borrow_mut() {
            *slot = StreamCache::Empty;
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
    Cached { st: Box<ActiveStream>, reinstall_epoch: Option<u64> },
}

impl PreparedStream {
    fn view<'a>(&'a mut self, src: &'a str) -> EnhancedView<'a> {
        match self {
            Self::Borrowed => EnhancedView::borrowed(src),
            Self::Uncached { out, edits } => EnhancedView::edited(out.as_str(), edits.as_slice()),
            Self::Cached { st, .. } => {
                st.prepare_view(src).unwrap_or_else(|| EnhancedView::borrowed(src))
            }
        }
    }

    fn finish(self) {
        if let Self::Cached { st, reinstall_epoch: Some(epoch) } = self {
            reinstall_stream_cache(st, epoch);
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
fn oversized_stream_cold(src: &str) -> PreparedStream {
    rest_trim();
    enhance_uncached(src, true)
}

#[cold]
#[inline(never)]
fn init_active_stream_cold(src: &str) -> Box<ActiveStream> {
    ensure_rest_hook();
    let mut st = Box::new(ActiveStream {
        settled_src: String::new(),
        settled_fence: FenceState::Open,
        edits: Vec::new(),
        settled_edits_len: 0,
        out: OutBuf::Unedited,
    });
    let step = scan_from(src, true, 0, FenceState::Open, &mut st.edits);
    st.advance_settled(src, step);
    st
}

fn reinstall_stream_cache(st: Box<ActiveStream>, epoch: u64) {
    // Drop rather than reinstall if `rest_trim` ran during `f`, a nested render installed a newer
    // cache, or retained capacity exceeded `MAX_STREAM_CACHE_BYTES`.
    if TRIM_EPOCH.with(Cell::get) == epoch && st.heap_bytes() <= MAX_STREAM_CACHE_BYTES {
        STREAM_CACHE.with(|c| {
            let Ok(mut slot) = c.try_borrow_mut() else {
                return;
            };
            if matches!(*slot, StreamCache::Empty) {
                *slot = StreamCache::Active(st);
            }
        });
    }
}

fn prepare_enhanced_stream(src: &str, streaming: bool) -> PreparedStream {
    if !streaming {
        let taken = STREAM_CACHE.with(|c| {
            c.try_borrow_mut().ok().and_then(|mut slot| match &*slot {
                StreamCache::Active(st) if st.matches_prefix(src) => {
                    match std::mem::replace(&mut *slot, StreamCache::Empty) {
                        StreamCache::Active(st) => Some(st),
                        StreamCache::Empty => None,
                    }
                }
                _ => None,
            })
        });
        if let Some(mut st) = taken {
            st.edits.truncate(st.settled_edits_len);
            let old_settled = st.settled_src.len();
            scan_from(src, false, old_settled, st.settled_fence, &mut st.edits);
            return PreparedStream::Cached { st, reinstall_epoch: None };
        }
        return enhance_uncached(src, false);
    }
    if src.len() > MAX_STREAM_CACHE_BYTES {
        return oversized_stream_cold(src);
    }
    let epoch = TRIM_EPOCH.with(Cell::get);
    let prev = STREAM_CACHE.with(|c| {
        c.try_borrow_mut().ok().map(|mut slot| std::mem::replace(&mut *slot, StreamCache::Empty))
    });
    let Some(prev) = prev else {
        return enhance_uncached(src, true);
    };
    let st = match prev {
        StreamCache::Active(mut st) if st.matches_prefix(src) => {
            st.edits.truncate(st.settled_edits_len);
            let old_settled = st.settled_src.len();
            let step = scan_from(src, true, old_settled, st.settled_fence, &mut st.edits);
            st.advance_settled(src, step);
            st
        }
        other => {
            if !src.contains('|') || !src.contains("--") {
                STREAM_CACHE.with(|c| {
                    let Ok(mut slot) = c.try_borrow_mut() else {
                        return;
                    };
                    if matches!(*slot, StreamCache::Empty) {
                        *slot = other;
                    }
                });
                return PreparedStream::Borrowed;
            }
            init_active_stream_cold(src)
        }
    };
    PreparedStream::Cached { st, reinstall_epoch: Some(epoch) }
}

/// Enhances GFM tables in `src` when [`TableLook::ConsoleV2`] is active, passing a borrowed
/// [`EnhancedView`] to `f`. While `streaming` is true, caches the settled prefix (up to the last
/// closed table or validated non-header newline) in TLS so subsequent tokens avoid re-parsing
/// earlier tables and reuse the enhanced output buffer in place.
#[inline]
pub(crate) fn with_enhanced_tables<R>(src: &str, streaming: bool, f: impl FnOnce(&EnhancedView<'_>) -> R) -> R {
    if !table_look().enhances_markdown() {
        return f(&EnhancedView::borrowed(src));
    }
    let mut prepared = prepare_enhanced_stream(src, streaming);
    let res = f(&prepared.view(src));
    prepared.finish();
    res
}
