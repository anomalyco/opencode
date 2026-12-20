//! Lock-light SSE payload-preparation filter shared between a server's [`super::EventHub`]
//! (updated on the UI thread only when watched sessions or raw-data listeners change) and its SSE
//! frame parser (`opencode-events-rune` natively).
//!
//! Defaults to permissive (all raw-data bits set and every session watched) until explicitly
//! synced, so standalone `connect` callers, fixture playback, `wasm32` streams without a synced
//! filter, and newly opened hubs never drop payloads before their first sync.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{PoisonError, RwLock};

use rustc_hash::FxHashSet;

/// Permissive watch mode: every session is treated as watched without locking `watched`.
const WATCH_ALL: u8 = 0;
/// Filtered watch mode with zero watched sessions (lock-free `false`).
const WATCH_NONE: u8 = 1;
/// Filtered watch mode with at least one watched session stored in `watched`.
const WATCH_SOME: u8 = 2;

/// Retained capacity floor after shrinking an oversized watched-session set.
const WATCHED_SHRINK_FLOOR: usize = 16;
/// Capacity above which a drained or sparsely populated watched-session set shrinks.
const WATCHED_SHRINK_TRIGGER: usize = 64;

/// Shared, thread-safe gate controlling whether SSE workers copy lossless raw JSON slices and
/// pre-scan/compress tool payloads for a stream.
///
/// Lock-ordering invariant: `watched` is a strict leaf lock that never acquires another lock, and
/// `watched` itself is never nested with `REACTOR`, `WAITERS`, `Stream::track`, or `SubQueue`.
/// During post-coalesce `session.tool.progress` preparation under `Fan`, `EventHub` enters and
/// releases `watched` before acquiring `SubQueue` for delivery (`Fan -> watched`, then
/// `Fan -> SubQueue`, with no reverse edge).
pub struct SseStreamFilter {
    wants_mask: AtomicU8,
    watch_mode: AtomicU8,
    defer_tool_progress_prep: AtomicBool,
    #[cfg(not(target_arch = "wasm32"))]
    tool_names_bytes: AtomicUsize,
    watched: RwLock<FxHashSet<Box<str>>>,
}

impl Default for SseStreamFilter {
    fn default() -> Self {
        Self::permissive()
    }
}

impl SseStreamFilter {
    /// Retain lossless `raw_metadata` on `session.tool.progress` (and do not drop unwatched frames).
    pub const TOOL_PROGRESS_META: u8 = 1 << 0;
    /// Retain lossless `raw_data` on `session.tool.{input.started,called,success,failed}`.
    pub const TOOL_EVENT_DATA: u8 = 1 << 1;
    /// Retain lossless `raw_native` and `text` on `session.{text,reasoning}.{started,ended}`.
    pub const PART_LIFECYCLE_DATA: u8 = 1 << 2;
    /// All raw-data retention bits enabled.
    pub const ALL_WANTS: u8 =
        Self::TOOL_PROGRESS_META | Self::TOOL_EVENT_DATA | Self::PART_LIFECYCLE_DATA;

    /// Creates a permissive filter (every raw-data bit enabled, every session watched).
    pub fn permissive() -> Self {
        Self {
            wants_mask: AtomicU8::new(Self::ALL_WANTS),
            watch_mode: AtomicU8::new(WATCH_ALL),
            defer_tool_progress_prep: AtomicBool::new(false),
            #[cfg(not(target_arch = "wasm32"))]
            tool_names_bytes: AtomicUsize::new(0),
            watched: RwLock::new(FxHashSet::default()),
        }
    }

    #[inline]
    pub fn wants_tool_progress_meta(&self) -> bool {
        (self.wants_mask.load(Ordering::Acquire) & Self::TOOL_PROGRESS_META) != 0
    }

    #[inline]
    pub fn wants_tool_event_data(&self) -> bool {
        (self.wants_mask.load(Ordering::Acquire) & Self::TOOL_EVENT_DATA) != 0
    }

    #[inline]
    pub fn wants_part_lifecycle_data(&self) -> bool {
        (self.wants_mask.load(Ordering::Acquire) & Self::PART_LIFECYCLE_DATA) != 0
    }

    /// Returns `true` when the owning `EventHub` scans surviving `session.tool.progress` payloads
    /// after batch coalescing instead of eagerly preparing every parsed frame.
    #[inline]
    pub(in crate::client) fn defers_tool_progress_prep(&self) -> bool {
        self.defer_tool_progress_prep.load(Ordering::Acquire)
    }

    /// Opts this stream into post-coalesce `session.tool.progress` preparation inside `EventHub`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(super) fn enable_deferred_tool_progress_prep(&self) {
        self.defer_tool_progress_prep.store(true, Ordering::Release);
    }

    /// Records the approximate heap bytes held by `EventHub`'s mirrored active tool-name cache.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(super) fn set_tool_names_bytes(&self, bytes: usize) {
        self.tool_names_bytes.store(bytes, Ordering::Relaxed);
    }

    /// Updates the raw-data demand bitmask when its value changes.
    #[inline]
    pub fn set_wants_mask(&self, mask: u8) {
        let masked = mask & Self::ALL_WANTS;
        if self.wants_mask.load(Ordering::Relaxed) != masked {
            self.wants_mask.store(masked, Ordering::Release);
        }
    }

    /// Returns `true` when `sid` is watched or the filter is still in permissive mode.
    #[inline]
    pub fn is_watched(&self, sid: &str) -> bool {
        match self.watch_mode.load(Ordering::Acquire) {
            WATCH_ALL => true,
            WATCH_NONE => false,
            _ => {
                if sid.is_empty() {
                    return false;
                }
                let set = self.watched.read().unwrap_or_else(PoisonError::into_inner);
                self.watch_mode.load(Ordering::Acquire) == WATCH_ALL || set.contains(sid)
            }
        }
    }

    /// Replaces the watched-session set from `ids`, transitioning into filtered mode
    /// (empty yields lock-free `WATCH_NONE`). Reuses existing `Box<str>` entries for IDs that
    /// remain watched.
    #[inline]
    pub fn replace_watched<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let mut next = FxHashSet::default();
        for id in ids {
            if !id.is_empty() {
                next.insert(id);
            }
        }
        self.replace_watched_set(next);
    }

    fn replace_watched_set(&self, mut next: FxHashSet<&str>) {
        let mut set = self.watched.write().unwrap_or_else(PoisonError::into_inner);
        if next.is_empty() {
            set.clear();
            if set.capacity() > WATCHED_SHRINK_TRIGGER {
                set.shrink_to(WATCHED_SHRINK_FLOOR);
            }
            self.watch_mode.store(WATCH_NONE, Ordering::Release);
            return;
        }
        set.retain(|existing| next.remove(&**existing));
        for id in next {
            set.insert(Box::from(id));
        }
        let len = set.len();
        let cap = set.capacity();
        if cap > WATCHED_SHRINK_TRIGGER && len.saturating_mul(4) < cap {
            let floor = len.max(WATCHED_SHRINK_FLOOR);
            set.shrink_to(floor);
        }
        self.watch_mode.store(WATCH_SOME, Ordering::Release);
    }

    /// Inserts `sid` into the watched set immediately when in filtered mode (no-op in permissive
    /// mode), avoiding races right before launching a session-page read or pending start.
    pub fn watch_session(&self, sid: &str) {
        if sid.is_empty() || self.watch_mode.load(Ordering::Acquire) == WATCH_ALL {
            return;
        }
        let mut set = self.watched.write().unwrap_or_else(PoisonError::into_inner);
        if self.watch_mode.load(Ordering::Relaxed) == WATCH_ALL {
            return;
        }
        if !set.contains(sid) {
            set.insert(Box::from(sid));
            self.watch_mode.store(WATCH_SOME, Ordering::Release);
        }
    }

    /// Non-blocking approximate heap bytes retained by the watched-session set and mirrored hub
    /// tool-name cache.
    pub fn estimated_bytes(&self) -> usize {
        let watched_bytes = match self.watched.try_read() {
            Ok(set) => {
                let cap = set.capacity();
                let table = if cap == 0 {
                    0
                } else {
                    let raw = cap
                        .saturating_mul(8)
                        .saturating_add(6)
                        .saturating_div(7)
                        .max(4);
                    let buckets = raw.checked_next_power_of_two().unwrap_or(raw);
                    buckets
                        .saturating_mul(size_of::<Box<str>>().saturating_add(1))
                        .saturating_add(16)
                };
                set.iter().fold(table, |acc, s| acc.saturating_add(s.len()))
            }
            Err(_) => 0,
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            watched_bytes.saturating_add(self.tool_names_bytes.load(Ordering::Relaxed))
        }
        #[cfg(target_arch = "wasm32")]
        {
            watched_bytes
        }
    }
}
