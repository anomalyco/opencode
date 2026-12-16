//! Tracks live SSE-opened text and reasoning parts (`packages/client/src/solid/data.ts:616-624`,
//! `opencode#68097`).

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, PoisonError};

use super::super::{Message, Part};

static STREAMING_PARTS: OnceLock<Mutex<HashSet<(String, bool, usize)>>> = OnceLock::new();

fn streaming_parts() -> &'static Mutex<HashSet<(String, bool, usize)>> {
    STREAMING_PARTS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) fn store_bytes() -> usize {
    let Some(lock) = STREAMING_PARTS.get() else { return 0 };
    let set = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut total = set.capacity().saturating_mul(size_of::<(String, bool, usize)>() + 1);
    for (mid, _, _) in set.iter() {
        total = total.saturating_add(mid.capacity());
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
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if set.len() >= 4096 {
        set.clear();
    }
    set.insert((mid.to_owned(), is_text, ordinal));
}

pub(super) fn is_streaming(mid: &str, is_text: bool, ordinal: usize) -> bool {
    let set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    !set.is_empty() && set.iter().any(|(m, t, o)| *t == is_text && *o == ordinal && m == mid)
}

pub(super) fn unmark_streaming(mid: &str, is_text: bool, ordinal: usize) {
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if !set.is_empty() {
        set.retain(|(m, t, o)| !(*t == is_text && *o == ordinal && m == mid));
    }
}

pub(super) fn clear_streaming_message(id: &str) {
    retain_streaming_parts(id, &[]);
}

pub(super) fn retain_streaming_parts(id: &str, keep: &[(bool, usize)]) {
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if set.is_empty() {
        return;
    }
    set.retain(|(mid, is_text, ord)| mid != id || keep.contains(&(*is_text, *ord)));
}

pub(super) fn clear_streaming_messages(ids: &HashSet<String>) {
    if ids.is_empty() {
        return;
    }
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if set.is_empty() {
        return;
    }
    set.retain(|(mid, _, _)| !ids.contains(mid));
}

pub(super) fn clear_streaming_transcript(messages: &[Message]) {
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if set.is_empty() {
        return;
    }
    set.retain(|(mid, _, _)| !messages.iter().rev().any(|m| matches!(m, Message::Assistant(a) if a.id == *mid)));
    if set.is_empty() && set.capacity() > 64 {
        set.shrink_to_fit();
    }
}
