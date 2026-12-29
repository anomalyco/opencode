//! Bounded per-session LRU cache for prompt ordinal lookup (`turn_of`).
//!
//! Replaces the legacy single-slot `TURN_OF` cache so multi-tab switching across up to
//! [`MAX_TURN_OF_SESSIONS`] resident sessions never rescans `t.messages` on warm tab return while
//! strictly bounding total retained prompt indices to [`MAX_TURN_OF_ENTRIES`] and accurately
//! accounting memory in `app.session_view.timeline_tls`.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashSet;

use opencode_kit::model::{Message, Transcript};

use super::lru::sync_opt_str;

/// Maximum resident sessions retained in `TURN_OF` on native desktop (`8` on `wasm32`).
#[cfg(not(target_arch = "wasm32"))]
const MAX_TURN_OF_SESSIONS: usize = 16;
#[cfg(target_arch = "wasm32")]
const MAX_TURN_OF_SESSIONS: usize = 8;

/// Hard ceiling on total cached prompt indices across all sessions in `TURN_OF`.
/// A single oversized transcript exceeding this budget is served uncached.
#[cfg(not(target_arch = "wasm32"))]
const MAX_TURN_OF_ENTRIES: usize = 16_384;
#[cfg(target_arch = "wasm32")]
const MAX_TURN_OF_ENTRIES: usize = 4_096;

const INDEX_THRESHOLD: usize = 16;

struct TurnOfEntry {
    session: String,
    structural_rev: u64,
    msg_len: usize,
    first_id: Option<String>,
    last_id: Option<String>,
    prompts: Vec<usize>,
}

impl TurnOfEntry {
    #[inline]
    fn matches(&self, t: &Transcript, first_id: Option<&str>, last_id: Option<&str>) -> bool {
        self.session == t.session
            && self.structural_rev == t.structural_rev()
            && self.msg_len == t.messages.len()
            && self.first_id.as_deref() == first_id
            && self.last_id.as_deref() == last_id
    }

    fn set_from(&mut self, t: &Transcript, first_id: Option<&str>, last_id: Option<&str>, prompts: Vec<usize>) {
        self.structural_rev = t.structural_rev();
        self.msg_len = t.messages.len();
        sync_opt_str(&mut self.first_id, first_id);
        sync_opt_str(&mut self.last_id, last_id);
        self.prompts = prompts;
    }

    fn shrink_excess(&mut self) {
        if self.prompts.capacity() > self.prompts.len().max(16).saturating_mul(2) {
            let len = self.prompts.len();
            self.prompts.shrink_to(len);
        }
    }

    fn heap_bytes(&self) -> usize {
        self.session
            .capacity()
            .saturating_add(self.first_id.as_ref().map_or(0, String::capacity))
            .saturating_add(self.last_id.as_ref().map_or(0, String::capacity))
            .saturating_add(self.prompts.capacity().saturating_mul(std::mem::size_of::<usize>()))
    }
}

#[cold]
#[inline(never)]
fn missing_prompts_result() -> ! {
    unreachable!("TurnOfLru::with_prompts_inner invokes callback once")
}

fn scan_prompts(t: &Transcript, dst: &mut Vec<usize>) {
    dst.clear();
    dst.extend(
        t.messages
            .iter()
            .enumerate()
            .filter(|(_, m)| matches!(m, Message::User { .. }))
            .map(|(i, _)| i),
    );
}

struct TurnOfLru {
    entries: Vec<TurnOfEntry>,
    total_entries: usize,
}

impl TurnOfLru {
    const fn new() -> Self {
        Self { entries: Vec::new(), total_entries: 0 }
    }

    fn evict_for_budget(&mut self, needed: usize) {
        while !self.entries.is_empty() {
            if self.total_entries.saturating_add(needed) <= MAX_TURN_OF_ENTRIES
                && self.entries.len() < MAX_TURN_OF_SESSIONS
            {
                break;
            }
            let evicted = self.entries.remove(0);
            self.total_entries = self.total_entries.saturating_sub(evicted.prompts.len());
        }
    }

    #[inline]
    fn with_prompts<R>(&mut self, t: &Transcript, f: impl FnOnce(&[usize]) -> R) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.with_prompts_inner(t, &mut |ps| {
            if let Some(callback) = f.take() {
                out = Some(callback(ps));
            }
        });
        match out {
            Some(value) => value,
            None => missing_prompts_result(),
        }
    }

    #[inline(never)]
    fn with_prompts_inner(&mut self, t: &Transcript, f: &mut dyn FnMut(&[usize])) {
        let first = t.messages.first().map(Message::id);
        let last = t.messages.last().map(Message::id);
        if let Some(pos) = self.entries.iter().rposition(|e| e.session == t.session) {
            let last_idx = self.entries.len().saturating_sub(1);
            if pos < last_idx {
                let entry = self.entries.remove(pos);
                self.entries.push(entry);
            }
            if let Some(entry) = self.entries.last()
                && entry.matches(t, first, last)
            {
                f(&entry.prompts);
                return;
            }
            // Existing entry is stale: detach it so budget accounting stays exact before rebuilding.
            if let Some(mut stale) = self.entries.pop() {
                self.total_entries = self.total_entries.saturating_sub(stale.prompts.len());
                scan_prompts(t, &mut stale.prompts);
                if stale.prompts.len() > MAX_TURN_OF_ENTRIES {
                    f(&stale.prompts);
                    return;
                }
                let needed = stale.prompts.len();
                self.evict_for_budget(needed);
                stale.structural_rev = t.structural_rev();
                stale.msg_len = t.messages.len();
                sync_opt_str(&mut stale.first_id, first);
                sync_opt_str(&mut stale.last_id, last);
                self.total_entries = self.total_entries.saturating_add(needed);
                self.entries.push(stale);
                if let Some(entry) = self.entries.last() {
                    f(&entry.prompts);
                    return;
                }
            }
        }

        let mut prompts = Vec::new();
        scan_prompts(t, &mut prompts);
        if prompts.len() > MAX_TURN_OF_ENTRIES {
            f(&prompts);
            return;
        }
        let needed = prompts.len();
        self.evict_for_budget(needed);
        let mut entry = TurnOfEntry {
            session: t.session.clone(),
            structural_rev: 0,
            msg_len: 0,
            first_id: None,
            last_id: None,
            prompts: Vec::new(),
        };
        entry.set_from(t, first, last, prompts);
        self.total_entries = self.total_entries.saturating_add(needed);
        self.entries.push(entry);
        match self.entries.last() {
            Some(e) => f(&e.prompts),
            None => f(&[]),
        }
    }

    fn rest_trim(&mut self, kept: &[(u64, String)]) {
        let kept_set: Option<HashSet<&str>> =
            (kept.len() > INDEX_THRESHOLD && self.entries.len() > 1)
                .then(|| kept.iter().map(|(_, id)| id.as_str()).collect());
        self.entries.retain_mut(|e| {
            let keep = match &kept_set {
                Some(set) => set.contains(e.session.as_str()),
                None => kept.iter().any(|(_, id)| id == &e.session),
            };
            if keep {
                e.shrink_excess();
            }
            keep
        });
        self.recompute_total();
        if self.entries.is_empty() {
            self.entries.shrink_to_fit();
        } else if self.entries.capacity() > self.entries.len().max(4).saturating_mul(2) {
            self.entries.shrink_to(self.entries.len());
        }
    }

    fn forget(&mut self, ids: &[String]) {
        let before = self.entries.len();
        let id_set: Option<HashSet<&str>> = (ids.len() > INDEX_THRESHOLD && before > 1)
            .then(|| ids.iter().map(String::as_str).collect());
        self.entries.retain(|e| match &id_set {
            Some(set) => !set.contains(e.session.as_str()),
            None => !ids.iter().any(|id| id == &e.session),
        });
        if self.entries.len() != before {
            self.recompute_total();
            if self.entries.is_empty() {
                self.entries.shrink_to_fit();
            }
        }
    }

    fn recompute_total(&mut self) {
        self.total_entries = self.entries.iter().map(|e| e.prompts.len()).sum();
    }

    fn cache_bytes(&self) -> usize {
        let backing = self.entries.capacity().saturating_mul(std::mem::size_of::<TurnOfEntry>());
        self.entries
            .iter()
            .fold(backing, |acc, e| acc.saturating_add(e.heap_bytes()))
    }
}

thread_local! {
    static TURN_OF: RefCell<TurnOfLru> = const { RefCell::new(TurnOfLru::new()) };
}

pub(crate) fn rest_turn_of(kept: &[(u64, String)]) {
    TURN_OF.with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            g.rest_trim(kept);
        }
    });
}

pub(crate) fn forget_turn_of(ids: &[String]) {
    TURN_OF.with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            g.forget(ids);
        }
    });
}

pub(crate) fn turn_of_cache_bytes() -> usize {
    TURN_OF.with(|c| c.try_borrow().map_or(0, |g| g.cache_bytes()))
}

/// Prompt `message`'s place among the transcript's prompts, 1-based, and how many there are,
/// for its turn heading. Counted once per transcript as it stands (its session, structural
/// revision, length, and boundary IDs), not per row build.
pub fn turn_of(t: &Transcript, message: usize) -> (usize, usize) {
    TURN_OF.with(|c| c.borrow_mut().with_prompts(t, |ps| (ps.partition_point(|&i| i < message) + 1, ps.len())))
}

/// 1-based turn number owning `message` (prompt or subsequent assistant reply).
pub(crate) fn message_turn(t: &Transcript, message: usize) -> usize {
    TURN_OF.with(|c| c.borrow_mut().with_prompts(t, |ps| ps.partition_point(|&i| i <= message).max(1)))
}