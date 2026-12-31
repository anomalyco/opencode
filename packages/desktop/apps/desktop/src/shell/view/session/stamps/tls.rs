//! UI-thread TLS stamp caches for [`super`] (`session_chrome_stamp`, `subagent_children_stamp`,
//! `transcript_refs_stamp`, `session_inbox_stamp`, and `with_session_scan`), with shared idle
//! trimming and export-time heap byte attribution.

use std::cell::RefCell;
use std::collections::VecDeque;

use super::scan::{ColdAnchor, MediaTailCursor};

/// Fixed-size inline negative-cache capacity for settled `(content_hash, len)` scans.
const NEG_HASH_CAP: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ChromeKey {
    pub(super) sessions_structural: (u64, u64),
    pub(super) running: (u64, u64),
    pub(super) stops: (u64, u64),
    pub(super) inboxes: (u64, u64),
    pub(super) starts: (u64, u64),
    pub(super) menus: (u64, u64),
    pub(super) checkout: (u64, u64),
    pub(super) projects: (u64, u64),
    pub(super) new_worktree: (u64, u64),
    pub(super) sandboxes: u64,
    pub(super) source: (u64, u64),
    pub(super) unsent: (u64, u64),
}

pub(super) struct ChromeEntry {
    pub(super) id: String,
    pub(super) key: ChromeKey,
    pub(super) transcript_ver: Option<(u64, u64)>,
    pub(super) reads: rune::Reads,
    pub(super) stamp: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SubagentChildrenKey {
    pub(super) sessions_structural: (u64, u64),
    pub(super) agent_rows: (u64, u64),
    pub(super) tier_gen: u64,
    pub(super) subagent_jobs: u64,
    pub(super) running: (u64, u64),
    pub(super) tiles: bool,
    pub(super) is_fixture: bool,
    pub(super) clock: (bool, bool, u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TranscriptRefsKey {
    pub(super) activity: SubagentChildrenKey,
    pub(super) session_states: (u64, u64),
    pub(super) stops: (u64, u64),
    pub(super) inboxes: (u64, u64),
    pub(super) starts: (u64, u64),
    pub(super) pending: (u64, u64),
    pub(super) source: (u64, u64),
    pub(super) unsent: (u64, u64),
    pub(super) live_t_ver: Option<(u64, u64)>,
}

pub(super) struct SubagentChildrenEntry {
    pub(super) lineage: (u64, u64),
    pub(super) shown: String,
    pub(super) indices: Vec<usize>,
    pub(super) cached_key: Option<SubagentChildrenKey>,
    pub(super) cached_scope: String,
    pub(super) cached_active: String,
    pub(super) cached_t_ver: (u64, u64),
    pub(super) model_less: Vec<(usize, u64)>,
    pub(super) cached_stamp: u64,
}

#[derive(Clone, Copy)]
pub(super) struct TailCursor {
    pub(super) part_idx: u32,
    pub(super) part_gen: u64,
    pub(super) append_epoch: u64,
    pub(super) scanned_bytes: usize,
}

pub(super) struct RefCacheEntry {
    pub(super) t_cell_id: u64,
    pub(super) shown: String,
    pub(super) own_ver: u64,
    pub(super) msg_len: usize,
    pub(super) first_id: String,
    pub(super) cold: ColdAnchor,
    pub(super) overflow: bool,
    pub(super) ids: Vec<String>,
    pub(super) ids_rev: u64,
    pub(super) tail_msg_id: String,
    pub(super) tail_cursors: Vec<TailCursor>,
    pub(super) stamp_key: Option<(u64, TranscriptRefsKey)>,
    pub(super) stamp_scope: String,
    pub(super) stamp_active: String,
    pub(super) cached_stamp: u64,
}

#[derive(Default)]
pub(super) struct SessionScanEntry {
    pub(super) t_cell_id: u64,
    pub(super) shown: String,
    pub(super) own_ver: u64,
    pub(super) msg_len: usize,
    pub(super) first_id: String,
    pub(super) cold: ColdAnchor,
    pub(super) gallery_scanned: bool,
    pub(super) extras_gen: u64,
    pub(super) files_stamp: u64,
    pub(super) media_flags: u8,
    pub(super) tail_msg_id: String,
    pub(super) tail_part_gens: Vec<u64>,
    pub(super) tail_text: Option<MediaTailCursor>,
    pub(super) follow_shells: Vec<String>,
    pub(super) follow_overflow: bool,
    pub(super) last_follow_ver: u64,
    pub(super) last_follow_hash: u64,
}

struct NegHashRing {
    slots: [(u64, usize); NEG_HASH_CAP],
    len: usize,
    next: usize,
}

impl NegHashRing {
    const fn new() -> Self {
        Self { slots: [(0, 0); NEG_HASH_CAP], len: 0, next: 0 }
    }

    fn contains(&self, key: (u64, usize)) -> bool {
        self.slots[..self.len].contains(&key)
    }

    fn insert(&mut self, key: (u64, usize)) {
        if self.contains(key) {
            return;
        }
        self.slots[self.next] = key;
        self.next = (self.next + 1) % NEG_HASH_CAP;
        if self.len < NEG_HASH_CAP {
            self.len += 1;
        }
    }

    fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
    }
}

thread_local! {
    static CHROME_CACHE: RefCell<VecDeque<ChromeEntry>> = const { RefCell::new(VecDeque::new()) };
    static SUBAGENT_CHILDREN_CACHE: RefCell<VecDeque<SubagentChildrenEntry>> =
        const { RefCell::new(VecDeque::new()) };
    static REF_CACHE: RefCell<VecDeque<RefCacheEntry>> = const { RefCell::new(VecDeque::new()) };
    static INBOX_STAMP_CACHE: RefCell<VecDeque<(u64, u64, String, u64)>> =
        const { RefCell::new(VecDeque::new()) };
    static SESSION_SCAN_CACHE: RefCell<VecDeque<SessionScanEntry>> =
        const { RefCell::new(VecDeque::new()) };
    static NO_GALLERY_CACHE: RefCell<NegHashRing> = const { RefCell::new(NegHashRing::new()) };
    static NO_SESSION_REF_CACHE: RefCell<NegHashRing> = const { RefCell::new(NegHashRing::new()) };
}

pub(super) fn is_no_gallery(key: (u64, usize)) -> bool {
    NO_GALLERY_CACHE.with_borrow(|c| c.contains(key))
}

pub(super) fn note_no_gallery(key: (u64, usize)) {
    NO_GALLERY_CACHE.with_borrow_mut(|c| c.insert(key));
}

pub(super) fn is_no_session_ref(key: (u64, usize)) -> bool {
    NO_SESSION_REF_CACHE.with_borrow(|c| c.contains(key))
}

pub(super) fn note_no_session_ref(key: (u64, usize)) {
    NO_SESSION_REF_CACHE.with_borrow_mut(|c| c.insert(key));
}

pub(super) fn with_chrome_cache<R>(f: impl FnOnce(&VecDeque<ChromeEntry>) -> R) -> R {
    CHROME_CACHE.with_borrow(f)
}

pub(super) fn with_chrome_cache_mut<R>(f: impl FnOnce(&mut VecDeque<ChromeEntry>) -> R) -> R {
    CHROME_CACHE.with_borrow_mut(f)
}

pub(super) fn with_subagent_children_cache_mut<R>(
    f: impl FnOnce(&mut VecDeque<SubagentChildrenEntry>) -> R,
) -> R {
    SUBAGENT_CHILDREN_CACHE.with_borrow_mut(f)
}

pub(super) fn with_ref_cache_mut<R>(f: impl FnOnce(&mut VecDeque<RefCacheEntry>) -> R) -> R {
    REF_CACHE.with_borrow_mut(f)
}

pub(super) fn with_inbox_stamp_cache_mut<R>(
    f: impl FnOnce(&mut VecDeque<(u64, u64, String, u64)>) -> R,
) -> R {
    INBOX_STAMP_CACHE.with_borrow_mut(f)
}

pub(super) fn with_session_scan_cache_mut<R>(
    f: impl FnOnce(&mut VecDeque<SessionScanEntry>) -> R,
) -> R {
    SESSION_SCAN_CACHE.with_borrow_mut(f)
}

fn trim_deque_retain<T>(cell: &RefCell<VecDeque<T>>, mut keep: impl FnMut(&mut T) -> bool) {
    if let Ok(mut q) = cell.try_borrow_mut() {
        q.retain_mut(|entry| keep(entry));
        q.shrink_to_fit();
    }
}

/// Evicts closed-session entries and shrinks excess capacity across session-page stamp TLS tables
/// on single-window idle rest or periodic maintenance while keeping every `keep_ids` session
/// (active route and open desktop tabs) warm so returning to an open tab avoids cold rescans, and
/// releases the sidebar age-width and narrow-chrome text-width `StampCache` allocations.
pub(crate) fn rest_trim(keep_ids: &[&str]) {
    let kept = |sid: &str| keep_ids.contains(&sid);
    CHROME_CACHE.with(|c| trim_deque_retain(c, |e| kept(&e.id)));
    SUBAGENT_CHILDREN_CACHE.with(|c| {
        trim_deque_retain(c, |e| {
            if !kept(&e.shown) {
                return false;
            }
            e.indices.shrink_to_fit();
            e.cached_scope.shrink_to_fit();
            e.cached_active.shrink_to_fit();
            e.model_less.shrink_to_fit();
            true
        });
    });
    REF_CACHE.with(|c| {
        trim_deque_retain(c, |e| {
            if !kept(&e.shown) {
                return false;
            }
            if e.ids.capacity() > e.ids.len().saturating_mul(2).saturating_add(8) {
                e.ids.shrink_to_fit();
            }
            if e.tail_cursors.capacity() > e.tail_cursors.len().saturating_mul(2).saturating_add(8)
            {
                e.tail_cursors.shrink_to_fit();
            }
            e.first_id.shrink_to_fit();
            e.stamp_scope.shrink_to_fit();
            e.stamp_active.shrink_to_fit();
            true
        });
    });
    INBOX_STAMP_CACHE.with(|c| trim_deque_retain(c, |(_, _, sid, _)| kept(sid)));
    SESSION_SCAN_CACHE.with(|c| {
        trim_deque_retain(c, |e| {
            if !kept(&e.shown) {
                return false;
            }
            if e.tail_part_gens.capacity()
                > e.tail_part_gens.len().saturating_mul(2).saturating_add(8)
            {
                e.tail_part_gens.shrink_to_fit();
            }
            if e.follow_shells.capacity()
                > e.follow_shells.len().saturating_mul(2).saturating_add(8)
            {
                e.follow_shells.shrink_to_fit();
            }
            e.first_id.shrink_to_fit();
            true
        });
    });
    NO_GALLERY_CACHE.with(|c| {
        if let Ok(mut ring) = c.try_borrow_mut() {
            ring.clear();
        }
    });
    NO_SESSION_REF_CACHE.with(|c| {
        if let Ok(mut ring) = c.try_borrow_mut() {
            ring.clear();
        }
    });
    crate::shell::navigation::row::design::clear_age_width_cache();
    crate::shell::view::narrow::clear_text_w_cache();
}

/// Owned heap bytes retained by session-page stamp TLS caches (`chrome`, `subagent_children`,
/// `transcript_refs`, `session_inbox`, and `session_scan`) plus the sidebar age-width and
/// narrow-chrome text-width `StampCache` tables. (`NO_GALLERY_CACHE` and `NO_SESSION_REF_CACHE`
/// are fixed-size inline rings with zero heap allocation.)
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    let chrome = CHROME_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries.capacity().saturating_mul(size_of::<ChromeEntry>()),
            |acc, e| acc.saturating_add(e.id.capacity()),
        )
    });
    let subagents = SUBAGENT_CHILDREN_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries
                .capacity()
                .saturating_mul(size_of::<SubagentChildrenEntry>()),
            |acc, e| {
                acc.saturating_add(e.shown.capacity())
                    .saturating_add(e.indices.capacity().saturating_mul(size_of::<usize>()))
                    .saturating_add(e.cached_scope.capacity())
                    .saturating_add(e.cached_active.capacity())
                    .saturating_add(e.model_less.capacity().saturating_mul(size_of::<(usize, u64)>()))
            },
        )
    });
    let refs = REF_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries
                .capacity()
                .saturating_mul(size_of::<RefCacheEntry>()),
            |acc, e| {
                let id_strings = e
                    .ids
                    .iter()
                    .fold(0usize, |a, s| a.saturating_add(s.capacity()));
                acc.saturating_add(e.shown.capacity())
                    .saturating_add(e.ids.capacity().saturating_mul(size_of::<String>()))
                    .saturating_add(id_strings)
                    .saturating_add(e.first_id.capacity())
                    .saturating_add(e.tail_msg_id.capacity())
                    .saturating_add(e.stamp_scope.capacity())
                    .saturating_add(e.stamp_active.capacity())
                    .saturating_add(
                        e.tail_cursors
                            .capacity()
                            .saturating_mul(size_of::<TailCursor>()),
                    )
            },
        )
    });
    let inbox = INBOX_STAMP_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries
                .capacity()
                .saturating_mul(size_of::<(u64, u64, String, u64)>()),
            |acc, (_, _, sid, _)| acc.saturating_add(sid.capacity()),
        )
    });
    let scan = SESSION_SCAN_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else {
            return 0;
        };
        entries.iter().fold(
            entries
                .capacity()
                .saturating_mul(size_of::<SessionScanEntry>()),
            |acc, e| {
                let shell_strings = e
                    .follow_shells
                    .iter()
                    .fold(0usize, |a, s| a.saturating_add(s.capacity()));
                acc.saturating_add(e.shown.capacity())
                    .saturating_add(e.first_id.capacity())
                    .saturating_add(e.tail_msg_id.capacity())
                    .saturating_add(
                        e.tail_part_gens
                            .capacity()
                            .saturating_mul(size_of::<u64>()),
                    )
                    .saturating_add(
                        e.follow_shells
                            .capacity()
                            .saturating_mul(size_of::<String>()),
                    )
                    .saturating_add(shell_strings)
            },
        )
    });
    chrome
        .saturating_add(subagents)
        .saturating_add(refs)
        .saturating_add(inbox)
        .saturating_add(scan)
        .saturating_add(crate::shell::navigation::row::design::age_width_cache_bytes())
        .saturating_add(crate::shell::view::narrow::text_w_cache_bytes())
}
