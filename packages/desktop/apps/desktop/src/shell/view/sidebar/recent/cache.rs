//! Bounded multi-server LRU caches for the Recent and Consolidated List sidebars.

use std::cell::RefCell;
use std::collections::VecDeque;

use opencode_kit::servers::ServerKey;

/// Maximum per-server recent-list caches retained in LRU order (matches `Catalog::MAX_SERVERS`).
const MAX_SERVERS: usize = 8;

/// Maximum retained heap bytes per sidebar cache before evicting the least-recently-used server
/// entry (always retaining the active MRU server).
const MAX_CACHE_BYTES: usize = 2 * 1024 * 1024;

pub(super) type CellVer = (u64, u64);
pub(super) type StampKey = (CellVer, CellVer, CellVer, u64, i64);

pub(super) struct PartitionCached {
    pub(super) server: ServerKey,
    pub(super) key: StampKey,
    pub(super) pinned: Vec<usize>,
    pub(super) visible: Vec<usize>,
    pub(super) more: bool,
}

impl PartitionCached {
    fn approx_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.pinned.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.visible.capacity().saturating_mul(size_of::<usize>()))
    }
}

pub(super) struct ConsolidatedCached {
    pub(super) server: ServerKey,
    pub(super) key: StampKey,
    pub(super) pins: Option<CellVer>,
    pub(super) all: Vec<usize>,
    pub(super) limit: usize,
    pub(super) more: bool,
}

impl ConsolidatedCached {
    fn approx_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.all.capacity().saturating_mul(size_of::<usize>()))
    }
}

thread_local! {
    pub(super) static PARTITION_CACHE: RefCell<VecDeque<PartitionCached>> =
        const { RefCell::new(VecDeque::new()) };
    pub(super) static CONSOLIDATED_CACHE: RefCell<VecDeque<ConsolidatedCached>> =
        const { RefCell::new(VecDeque::new()) };
}

fn lru_get_or<T>(
    q: &mut VecDeque<T>,
    hit: impl Fn(&T) -> bool,
    same: impl Fn(&T) -> bool,
    entry_bytes: impl Fn(&T) -> usize,
    build: impl FnOnce() -> T,
) -> &T {
    if let Some(pos) = q.iter().position(hit) {
        if pos + 1 != q.len()
            && let Some(item) = q.remove(pos)
        {
            q.push_back(item);
        }
    } else {
        if let Some(pos) = q.iter().position(same) {
            q.remove(pos);
        }
        while q.len() >= MAX_SERVERS {
            q.pop_front();
        }
        q.push_back(build());
    }
    let mut total: usize = q.iter().map(&entry_bytes).sum();
    while q.len() > 1 && total > MAX_CACHE_BYTES {
        let Some(evicted) = q.pop_front() else {
            break;
        };
        total = total.saturating_sub(entry_bytes(&evicted));
    }
    let last = q.len() - 1;
    &q[last]
}

pub(super) fn with_partition<R>(
    server: &ServerKey,
    key: StampKey,
    build: impl FnOnce() -> PartitionCached,
    f: impl FnOnce(&PartitionCached) -> R,
) -> R {
    PARTITION_CACHE.with_borrow_mut(|q| {
        let c = lru_get_or(
            q,
            |c| c.server == *server && c.key == key,
            |c| c.server == *server,
            PartitionCached::approx_bytes,
            build,
        );
        f(c)
    })
}

pub(super) fn with_consolidated<R>(
    server: &ServerKey,
    key: StampKey,
    pins: Option<CellVer>,
    build: impl FnOnce() -> ConsolidatedCached,
    f: impl FnOnce(&ConsolidatedCached) -> R,
) -> R {
    CONSOLIDATED_CACHE.with_borrow_mut(|q| {
        let c = lru_get_or(
            q,
            |c| c.server == *server && c.key == key && c.pins == pins,
            |c| c.server == *server,
            ConsolidatedCached::approx_bytes,
            build,
        );
        f(c)
    })
}

/// Drops cached recent/consolidated sidebar index vectors on idle rest or periodic maintenance.
pub(crate) fn rest_trim() {
    PARTITION_CACHE.with_borrow_mut(|q| {
        q.clear();
        q.shrink_to_fit();
    });
    CONSOLIDATED_CACHE.with_borrow_mut(|q| {
        q.clear();
        q.shrink_to_fit();
    });
}

/// Owned heap bytes retained by the Recent and Consolidated sidebar index caches.
#[cfg(feature = "perf-monitor")]
pub(crate) fn cache_bytes() -> usize {
    let part = PARTITION_CACHE.with_borrow(|q| {
        q.iter().fold(
            q.capacity().saturating_mul(size_of::<PartitionCached>()),
            |acc, c| {
                acc.saturating_add(c.pinned.capacity().saturating_mul(size_of::<usize>()))
                    .saturating_add(c.visible.capacity().saturating_mul(size_of::<usize>()))
            },
        )
    });
    let cons = CONSOLIDATED_CACHE.with_borrow(|q| {
        q.iter().fold(
            q.capacity().saturating_mul(size_of::<ConsolidatedCached>()),
            |acc, c| acc.saturating_add(c.all.capacity().saturating_mul(size_of::<usize>())),
        )
    });
    part.saturating_add(cons)
}