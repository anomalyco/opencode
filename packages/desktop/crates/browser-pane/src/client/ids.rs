//! Process-wide tab and request ID allocators and active/restored claimed tab ID tracking so
//! sibling `BrowserHost` windows sharing one CEF sidecar never collide on `tab_id` or `request_id`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);
static CLAIMED_TAB_IDS: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

fn claimed_tab_ids() -> &'static Mutex<HashSet<u64>> {
    CLAIMED_TAB_IDS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) fn alloc_next_tab_id(local_next: &mut u64) -> u64 {
    if *local_next > 1 {
        NEXT_TAB_ID.fetch_max(*local_next, Ordering::Relaxed);
    }
    let mut set = claimed_tab_ids().lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 && set.insert(id) {
            *local_next = (*local_next).max(id.saturating_add(1));
            return id;
        }
    }
}

pub(crate) fn alloc_next_request_id() -> u64 {
    NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn claim_preferred_tab_id(preferred_id: u64) -> Option<u64> {
    if preferred_id == 0 {
        return None;
    }
    let mut set = claimed_tab_ids().lock().unwrap_or_else(PoisonError::into_inner);
    if !set.insert(preferred_id) {
        return None;
    }
    NEXT_TAB_ID.fetch_max(preferred_id.saturating_add(1), Ordering::Relaxed);
    Some(preferred_id)
}

pub(crate) fn note_claimed_tab_id(id: u64) {
    if id == 0 {
        return;
    }
    claimed_tab_ids().lock().unwrap_or_else(PoisonError::into_inner).insert(id);
    NEXT_TAB_ID.fetch_max(id.saturating_add(1), Ordering::Relaxed);
}

pub(crate) fn release_claimed_tab_id(id: u64) {
    claimed_tab_ids().lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
}

pub(crate) fn release_claimed_tab_ids(ids: impl IntoIterator<Item = u64>) {
    let mut set = claimed_tab_ids().lock().unwrap_or_else(PoisonError::into_inner);
    for id in ids {
        set.remove(&id);
    }
}

#[cfg(feature = "engine")]
pub(crate) fn bump_global_tab_id(min_next: u64) {
    NEXT_TAB_ID.fetch_max(min_next, Ordering::Relaxed);
}
