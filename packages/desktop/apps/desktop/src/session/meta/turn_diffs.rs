//! Changed files' diffs (Desktop's `turn-diffs.ts`): each finished run's diff, read from
//! `GET /api/session/:id/diff?from=<the run's first prompt>` when its row first asks, kept in
//! a bounded LRU cache (`READY_CAP` entries and `READY_MAX_BYTES` estimated heap bytes) and
//! re-read on Retry or after eviction.
//!
//! Only optional on-demand turn-diff JSON payloads live here (never open-tab transcripts or
//! `boot_record` previews), so evicting cold diffs never stalls sidebar tab switching.

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use serde_json::{Map, Value};
use session_view::turn_diff::State as View;

use crate::App;

const READY_CAP: usize = 16;
/// Approximate heap-byte budget across all cached `State::Ready` entries. Eviction under this
/// budget skips entries viewed in the current or previous view epoch so 2+ simultaneously mounted
/// multi-MiB rows never thrash in a refetch loop (`READY_CAP` is still strictly enforced).
const READY_MAX_BYTES: usize = 8 << 20;
/// Cap on remembered `State::Failed` entries so offline/error runs cannot grow `states` forever.
const FAILED_CAP: usize = 64;
/// Drop evicted or forgotten `Vec<Value>` trees off the UI thread at or above this size.
#[cfg(not(target_arch = "wasm32"))]
const OFF_THREAD_DROP_BYTES: usize = 1 << 20;
/// Minimum `HashMap` capacity kept before `shrink_to_fit` runs on `states`.
const STATES_SHRINK_FLOOR: usize = 16;

/// Lookup trait enabling allocation-free `(session, from)` queries into `TurnDiffs::states`.
trait PromptKey {
    fn pair(&self) -> (&str, &str);
}

impl PartialEq for dyn PromptKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.pair() == other.pair()
    }
}

impl Eq for dyn PromptKey + '_ {}

impl Hash for dyn PromptKey + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.pair().hash(state);
    }
}

#[derive(Clone, Eq)]
struct Key(Box<str>, Box<str>);

impl Key {
    fn new(session: &str, from: &str) -> Self {
        Self(session.into(), from.into())
    }
}

impl PromptKey for Key {
    fn pair(&self) -> (&str, &str) {
        (&self.0, &self.1)
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.pair() == other.pair()
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.pair().hash(state);
    }
}

impl<'a> Borrow<dyn PromptKey + 'a> for Key {
    fn borrow(&self) -> &(dyn PromptKey + 'a) {
        self
    }
}

struct KeyRef<'a>(&'a str, &'a str);

impl PromptKey for KeyRef<'_> {
    fn pair(&self) -> (&str, &str) {
        (self.0, self.1)
    }
}

enum State {
    Loading,
    Ready { diffs: Vec<Value>, bytes: usize, seq: Cell<u64>, seen_epoch: Cell<u64> },
    Failed { seq: Cell<u64> },
}

/// Only the fields consumed by `session_view::turn_diff` and `session_view::tools::files::changed`.
fn is_used_diff_field(key: &str) -> bool {
    matches!(key, "file" | "status" | "additions" | "deletions" | "patch")
}

/// Strips any `FileDiff.Info` keys not read by `session_view::turn_diff` or
/// `session_view::tools::files::changed`, and trims excess `String`/`Map`/`Vec` growth slack on
/// the worker thread before storing in `TurnDiffs`.
fn compact_diffs(diffs: &mut Vec<Value>) {
    for entry in diffs.iter_mut() {
        if let Value::Object(map) = entry {
            let before = map.len();
            map.retain(|k, _| is_used_diff_field(k));
            if map.len() < before {
                let mut tight = Map::with_capacity(map.len());
                for (k, v) in std::mem::take(map) {
                    tight.insert(k, v);
                }
                *map = tight;
            }
            for v in map.values_mut() {
                if let Value::String(s) = v {
                    s.shrink_to_fit();
                }
            }
        }
    }
    diffs.shrink_to_fit();
}

/// Iterative estimate of heap bytes held by `diffs` (accounts for `serde_json` `preserve_order`
/// `IndexMap` buckets, hash index slots, and `String`/`Vec` capacities).
fn diffs_heap_bytes(diffs: &[Value], cap: usize) -> usize {
    // Per IndexMap slot: u64 hash + String key + Value + hashbrown index + ctrl byte.
    const MAP_SLOT_BYTES: usize = size_of::<u64>() + size_of::<String>() + size_of::<Value>() + size_of::<usize>() + 1;
    let mut total = cap.saturating_mul(size_of::<Value>());
    let mut stack: Vec<&Value> = Vec::with_capacity(diffs.len());
    stack.extend(diffs.iter());
    while let Some(v) = stack.pop() {
        match v {
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
            Value::String(s) => total = total.saturating_add(s.capacity()),
            Value::Array(arr) => {
                total = total.saturating_add(arr.capacity().saturating_mul(size_of::<Value>()));
                stack.extend(arr.iter());
            }
            Value::Object(map) => {
                if !map.is_empty() {
                    let slots = map.len().next_power_of_two().max(4);
                    total = total.saturating_add(slots.saturating_mul(MAP_SLOT_BYTES));
                    for (k, val) in map {
                        total = total.saturating_add(k.capacity());
                        stack.push(val);
                    }
                }
            }
        }
    }
    total
}

fn retire_diffs(evicted: Vec<Vec<Value>>, bytes: usize) {
    if evicted.is_empty() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if bytes >= OFF_THREAD_DROP_BYTES {
        drop(rune::task::spawn("turn-diff-free", move || drop(evicted)));
        return;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = bytes;
    drop(evicted);
}

fn maybe_shrink_states(states: &mut HashMap<Key, State>) {
    if states.is_empty() || states.capacity() > states.len().saturating_mul(4).max(STATES_SHRINK_FLOOR) {
        states.shrink_to_fit();
    }
}

/// By session and first prompt.
#[derive(Default)]
pub struct TurnDiffs {
    states: HashMap<Key, State>,
    seq: Cell<u64>,
    /// Incremented by `poll_turn_diffs` only when at least one `view()` ran since the previous
    /// poll, so idle ticks and async completions never age out still-mounted rows.
    epoch: u64,
    view_stamp: Cell<u64>,
    last_poll_view_stamp: u64,
    /// Asked for while drawing, read on the next poll.
    wanted: RefCell<Vec<Key>>,
    waker: Option<rune::Waker>,
}

impl TurnDiffs {
    /// Sum of cached heap bytes across all `State::Ready` turn-diff entries.
    pub fn estimated_bytes(&self) -> usize {
        self.states.values().fold(0usize, |acc, st| match st {
            State::Ready { bytes, .. } => acc.saturating_add(*bytes),
            _ => acc,
        })
    }

    fn next_seq(&self) -> u64 {
        let next = self.seq.get().wrapping_add(1);
        self.seq.set(next);
        next
    }

    fn advance_epoch(&mut self) -> bool {
        let stamp = self.view_stamp.get();
        if stamp == self.last_poll_view_stamp {
            return false;
        }
        self.last_poll_view_stamp = stamp;
        self.epoch = self.epoch.saturating_add(1);
        true
    }

    fn evict_ready(&mut self, protect: Option<&Key>, evicted: &mut Vec<Vec<Value>>, evicted_bytes: &mut usize) {
        let (mut ready_count, mut ready_bytes) = self.states.values().fold((0usize, 0usize), |(c, b), s| match s {
            State::Ready { bytes, .. } => (c + 1, b.saturating_add(*bytes)),
            _ => (c, b),
        });
        while ready_count > READY_CAP {
            let oldest = self
                .states
                .iter()
                .filter_map(|(k, s)| match s {
                    State::Ready { seq, .. } if protect != Some(k) => Some((k, seq.get())),
                    _ => None,
                })
                .min_by_key(|&(_, seq)| seq)
                .map(|(k, _)| k.clone());
            let Some(k) = oldest else { break };
            if let Some(State::Ready { diffs, bytes, .. }) = self.states.remove(&k) {
                ready_count -= 1;
                ready_bytes = ready_bytes.saturating_sub(bytes);
                *evicted_bytes = evicted_bytes.saturating_add(bytes);
                evicted.push(diffs);
            }
        }
        // Protect rows seen in the current or previous view epoch so 2+ simultaneously mounted
        // TurnDiff cards totaling > READY_MAX_BYTES stay resident instead of refetch-thrashing.
        let hot_floor = self.epoch.saturating_sub(1);
        while ready_count > 1 && ready_bytes > READY_MAX_BYTES {
            let oldest_cold = self
                .states
                .iter()
                .filter_map(|(k, s)| match s {
                    State::Ready { seq, seen_epoch, .. } if protect != Some(k) && seen_epoch.get() < hot_floor => Some((k, seq.get())),
                    _ => None,
                })
                .min_by_key(|&(_, seq)| seq)
                .map(|(k, _)| k.clone());
            let Some(k) = oldest_cold else { break };
            if let Some(State::Ready { diffs, bytes, .. }) = self.states.remove(&k) {
                ready_count -= 1;
                ready_bytes = ready_bytes.saturating_sub(bytes);
                *evicted_bytes = evicted_bytes.saturating_add(bytes);
                evicted.push(diffs);
            }
        }
    }

    fn insert_ready(&mut self, key: Key, diffs: Vec<Value>, bytes: usize) {
        let seq = Cell::new(self.next_seq());
        let seen_epoch = Cell::new(self.epoch);
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        if let Some(State::Ready { diffs: old, bytes: old_bytes, .. }) =
            self.states.insert(key.clone(), State::Ready { diffs, bytes, seq, seen_epoch })
        {
            evicted_bytes = evicted_bytes.saturating_add(old_bytes);
            evicted.push(old);
        }
        self.evict_ready(Some(&key), &mut evicted, &mut evicted_bytes);
        maybe_shrink_states(&mut self.states);
        retire_diffs(evicted, evicted_bytes);
    }

    fn insert_failed(&mut self, key: Key) {
        let seq = Cell::new(self.next_seq());
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        if let Some(State::Ready { diffs, bytes, .. }) = self.states.insert(key.clone(), State::Failed { seq }) {
            evicted_bytes = bytes;
            evicted.push(diffs);
        }
        let mut failed_count = self.states.values().filter(|s| matches!(s, State::Failed { .. })).count();
        while failed_count > FAILED_CAP {
            let oldest = self
                .states
                .iter()
                .filter_map(|(k, s)| match s {
                    State::Failed { seq } if k != &key => Some((k, seq.get())),
                    _ => None,
                })
                .min_by_key(|&(_, seq)| seq)
                .map(|(k, _)| k.clone());
            let Some(k) = oldest else { break };
            self.states.remove(&k);
            failed_count -= 1;
        }
        maybe_shrink_states(&mut self.states);
        retire_diffs(evicted, evicted_bytes);
    }

    pub fn view(&self, session: &str, from: &str) -> View<'_> {
        self.view_stamp.set(self.view_stamp.get().wrapping_add(1));
        let lookup: &dyn PromptKey = &KeyRef(session, from);
        match self.states.get(lookup) {
            Some(State::Ready { diffs, seq, seen_epoch, .. }) => {
                seq.set(self.next_seq());
                seen_epoch.set(self.epoch);
                View::Ready(diffs)
            }
            Some(State::Failed { seq }) => {
                seq.set(self.next_seq());
                View::Failed
            }
            Some(State::Loading) => View::Loading,
            None => {
                let mut wanted = self.wanted.borrow_mut();
                if !wanted.iter().any(|k| k.pair() == (session, from)) {
                    wanted.push(Key::new(session, from));
                    if let Some(w) = &self.waker {
                        w();
                    }
                }
                View::Loading
            }
        }
    }

    pub fn set_waker(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    pub fn retry(&mut self, session: &str, from: &str) {
        let lookup: &dyn PromptKey = &KeyRef(session, from);
        if let Some(State::Ready { diffs, bytes, .. }) = self.states.remove(lookup) {
            retire_diffs(vec![diffs], bytes);
        }
        maybe_shrink_states(&mut self.states);
    }

    pub fn has_any(&self, pred: &dyn Fn(&str) -> bool) -> bool {
        self.states.keys().any(|k| pred(&k.0))
    }

    pub fn retain(&mut self, keep: &dyn Fn(&str) -> bool) {
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        self.states.retain(|k, state| {
            if keep(&k.0) {
                return true;
            }
            if let State::Ready { diffs, bytes, .. } = state {
                evicted_bytes = evicted_bytes.saturating_add(*bytes);
                evicted.push(std::mem::take(diffs));
            }
            false
        });
        maybe_shrink_states(&mut self.states);
        retire_diffs(evicted, evicted_bytes);
    }

    pub fn forget(&mut self, session: &str) {
        self.retain(&|s| s != session);
    }
}

impl App {
    /// Starts reading the diffs drawing asked for; true when one landed or failed at once.
    pub fn poll_turn_diffs(&mut self) -> bool {
        if self.turn_diffs.advance_epoch() {
            let mut evicted = Vec::new();
            let mut evicted_bytes = 0usize;
            self.turn_diffs.evict_ready(None, &mut evicted, &mut evicted_bytes);
            if !evicted.is_empty() {
                maybe_shrink_states(&mut self.turn_diffs.states);
                retire_diffs(evicted, evicted_bytes);
            }
        }
        let wanted = std::mem::take(&mut *self.turn_diffs.wanted.borrow_mut());
        let mut changed = false;
        for key in wanted {
            if self.turn_diffs.states.contains_key(&key) {
                continue;
            }
            if !matches!(*self.source, crate::Source::Live { .. }) {
                self.turn_diffs.insert_failed(key);
                changed = true;
                continue;
            }
            self.turn_diffs.states.insert(key.clone(), State::Loading);
            let path = format!("/api/session/{}/diff?from={}", crate::switcher::encode(&key.0), crate::switcher::encode(&key.1));
            self.job(move |server| {
                let loaded = match server.get_within(&path, std::time::Duration::from_secs(30)) {
                    Ok(mut v) => v
                        .get_mut("data")
                        .and_then(Value::as_array_mut)
                        .map(std::mem::take)
                        .or_else(|| v.as_array_mut().map(std::mem::take))
                        .map(|mut diffs| {
                            compact_diffs(&mut diffs);
                            let bytes = diffs_heap_bytes(&diffs, diffs.capacity());
                            (diffs, bytes)
                        }),
                    Err(_) => None,
                };
                Box::new(move |s: &mut App, _| match loaded {
                    Some((diffs, bytes)) => s.turn_diffs.insert_ready(key, diffs, bytes),
                    None => s.turn_diffs.insert_failed(key),
                })
            });
        }
        changed
    }
}
