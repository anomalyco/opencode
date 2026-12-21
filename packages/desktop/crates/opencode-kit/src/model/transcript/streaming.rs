//! Tracks live SSE-opened text and reasoning parts (`packages/client/src/solid/data.ts:616-624`,
//! `opencode#68097`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::super::{Message, Part};

const MAX_STREAMING_PARTS: usize = 4096;
const MIN_RETAINED_CAPACITY: usize = 16;

/// Every mapped `Vec` is non-empty with unique `(is_text, ordinal)` entries; `total` is their sum.
#[derive(Default)]
struct StreamingParts {
    by_message: HashMap<Box<str>, Vec<(bool, usize)>>,
    total: usize,
}

static STREAMING_PARTS: OnceLock<Mutex<StreamingParts>> = OnceLock::new();
/// Mirrors `StreamingParts::total` while holding the `STREAMING_PARTS` mutex; empty maps shrink
/// to zero capacity before `0` is stored so idle `store_bytes()` stays exact without locking.
static STREAMING_TOTAL: AtomicUsize = AtomicUsize::new(0);

fn shrink_and_publish(state: &mut StreamingParts) {
    if state.by_message.is_empty() {
        state.by_message.shrink_to_fit();
    } else {
        let target = state.by_message.len().max(MIN_RETAINED_CAPACITY);
        if state.by_message.capacity() > target.saturating_mul(2) {
            state.by_message.shrink_to(target);
        }
    }
    STREAMING_TOTAL.store(state.total, Ordering::Release);
}

pub(crate) fn store_bytes() -> usize {
    if STREAMING_TOTAL.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let Some(lock) = STREAMING_PARTS.get() else { return 0 };
    let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut total = state
        .by_message
        .capacity()
        .saturating_mul(size_of::<Box<str>>() + size_of::<Vec<(bool, usize)>>() + 1);
    for (mid, parts) in &state.by_message {
        total = total
            .saturating_add(mid.len())
            .saturating_add(parts.capacity().saturating_mul(size_of::<(bool, usize)>()));
    }
    total
}

pub(super) fn stream_ordinal(parts: &[Part], is_text: bool, ordinal: Option<usize>) -> usize {
    ordinal.unwrap_or_else(|| {
        let kind = |p: &Part| if is_text { matches!(p, Part::Text { .. }) } else { matches!(p, Part::Reasoning { .. }) };
        parts.iter().filter(|p| kind(p)).count().saturating_sub(1)
    })
}

pub(super) fn mark_streaming(mid: &str, is_text: bool, ordinal: usize) {
    let mut state = STREAMING_PARTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if state.total >= MAX_STREAMING_PARTS {
        state.by_message.clear();
        state.by_message.shrink_to_fit();
        state.total = 0;
        STREAMING_TOTAL.store(0, Ordering::Release);
    }
    let entry = (is_text, ordinal);
    if let Some(parts) = state.by_message.get_mut(mid) {
        if !parts.contains(&entry) {
            parts.push(entry);
            state.total += 1;
            STREAMING_TOTAL.store(state.total, Ordering::Release);
        }
    } else {
        state.by_message.insert(Box::from(mid), vec![entry]);
        state.total += 1;
        STREAMING_TOTAL.store(state.total, Ordering::Release);
    }
}

pub(super) fn is_streaming(mid: &str, is_text: bool, ordinal: usize) -> bool {
    if STREAMING_TOTAL.load(Ordering::Acquire) == 0 {
        return false;
    }
    let Some(lock) = STREAMING_PARTS.get() else { return false };
    let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    state.total > 0
        && state.by_message.get(mid).is_some_and(|parts| parts.contains(&(is_text, ordinal)))
}

pub(super) fn unmark_streaming(mid: &str, is_text: bool, ordinal: usize) {
    if STREAMING_TOTAL.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(lock) = STREAMING_PARTS.get() else { return };
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.total == 0 {
        return;
    }
    let Some(parts) = state.by_message.get_mut(mid) else { return };
    let entry = (is_text, ordinal);
    let Some(pos) = parts.iter().position(|p| *p == entry) else { return };
    parts.swap_remove(pos);
    let empty = parts.is_empty();
    state.total -= 1;
    if empty {
        state.by_message.remove(mid);
    }
    shrink_and_publish(&mut state);
}

pub(super) fn clear_streaming_message(id: &str) {
    if STREAMING_TOTAL.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(lock) = STREAMING_PARTS.get() else { return };
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.total == 0 {
        return;
    }
    if let Some(parts) = state.by_message.remove(id) {
        state.total -= parts.len();
        shrink_and_publish(&mut state);
    }
}

pub(super) fn retain_streaming_parts(id: &str, keep: &[(bool, usize)]) {
    if keep.is_empty() {
        clear_streaming_message(id);
        return;
    }
    if STREAMING_TOTAL.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(lock) = STREAMING_PARTS.get() else { return };
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.total == 0 {
        return;
    }
    let Some(parts) = state.by_message.get_mut(id) else { return };
    let before = parts.len();
    parts.retain(|p| keep.contains(p));
    let removed = before - parts.len();
    if removed == 0 {
        return;
    }
    let empty = parts.is_empty();
    state.total -= removed;
    if empty {
        state.by_message.remove(id);
    }
    shrink_and_publish(&mut state);
}

pub(super) fn clear_streaming_messages(ids: &HashSet<String>) {
    if ids.is_empty() || STREAMING_TOTAL.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(lock) = STREAMING_PARTS.get() else { return };
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.total == 0 {
        return;
    }
    let mut removed = 0usize;
    if ids.len() <= state.by_message.len() {
        for id in ids {
            if let Some(parts) = state.by_message.remove(id.as_str()) {
                removed += parts.len();
            }
        }
    } else {
        state.by_message.retain(|mid, parts| {
            let id: &str = mid;
            if ids.contains(id) {
                removed += parts.len();
                false
            } else {
                true
            }
        });
    }
    if removed > 0 {
        state.total -= removed;
        shrink_and_publish(&mut state);
    }
}

pub(super) fn clear_streaming_transcript(messages: &[Message]) {
    if messages.is_empty() || STREAMING_TOTAL.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(lock) = STREAMING_PARTS.get() else { return };
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.total == 0 {
        return;
    }
    let before = state.total;
    for m in messages.iter().rev() {
        if let Message::Assistant(a) = m
            && let Some(parts) = state.by_message.remove(a.id.as_str())
        {
            state.total -= parts.len();
            if state.by_message.is_empty() {
                break;
            }
        }
    }
    if state.total != before {
        shrink_and_publish(&mut state);
    }
}
