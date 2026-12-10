//! Changed files' diffs (Desktop's `turn-diffs.ts`): each finished run's diff, read from
//! `GET /api/session/:id/diff?from=<the run's first prompt>` when its row first asks, kept in
//! a bounded LRU cache (`READY_CAP` entries and `READY_MAX_BYTES` estimated heap bytes) and
//! re-read on Retry or after eviction.
//!
//! Only optional on-demand turn-diff JSON payloads live here (never open-tab transcripts or
//! `boot_record` previews), so evicting cold diffs never stalls sidebar tab switching.

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::hash::{Hash, Hasher};

use rustc_hash::FxHashMap;
use serde_json::Value;
use session_view::turn_diff::{State as View, TurnDiffFile};

use crate::App;

const READY_CAP: usize = 16;
/// Approximate heap-byte budget across all cached `State::Ready` entries. Eviction under this
/// budget skips entries viewed in the current or previous view epoch so 2+ simultaneously mounted
/// multi-MiB rows never thrash in a refetch loop (`READY_CAP` is still strictly enforced).
const READY_MAX_BYTES: usize = 8 << 20;
/// Cap on remembered `State::Failed` entries so offline/error runs cannot grow `states` forever.
const FAILED_CAP: usize = 64;
/// Target heap-byte ceiling retained across off-tab `State::Ready` entries during active
/// 30-second and 5-minute maintenance sweeps (active-tab entries keep `READY_MAX_BYTES`).
const COLD_TRIM_BUDGET: usize = 1 << 20;
/// Drop evicted or forgotten `Box<[TurnDiffFile]>` slices off the UI thread at or above this size.
const OFF_THREAD_DROP_BYTES: usize = 256 << 10;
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
    Ready { diffs: Box<[TurnDiffFile]>, bytes: usize, seq: Cell<u64>, seen_epoch: Cell<u64> },
    Failed { seq: Cell<u64> },
}

/// Converts raw `FileDiff.Info` JSON objects into exact-fit typed `TurnDiffFile` entries on the
/// worker thread so `serde_json` `IndexMap`s are dropped before touching `TurnDiffs`.
fn parse_turn_diffs(raw: Vec<Value>) -> Box<[TurnDiffFile]> {
    raw.into_iter().map(TurnDiffFile::from_value).collect::<Vec<_>>().into_boxed_slice()
}

/// Exact heap bytes owned by the typed `TurnDiffFile` slice and its boxed strings.
fn diffs_heap_bytes(diffs: &[TurnDiffFile]) -> usize {
    diffs
        .len()
        .saturating_mul(size_of::<TurnDiffFile>())
        .saturating_add(diffs.iter().fold(0usize, |acc, f| acc.saturating_add(f.heap_bytes())))
}

fn retire_diffs(evicted: Vec<Box<[TurnDiffFile]>>, bytes: usize) {
    if evicted.is_empty() {
        return;
    }
    if bytes >= OFF_THREAD_DROP_BYTES {
        opencode_ui::drop_off_ui(evicted);
        return;
    }
    drop(evicted);
}

fn maybe_shrink_states(states: &mut FxHashMap<Key, State>) {
    if states.is_empty() || states.capacity() > states.len().saturating_mul(4).max(STATES_SHRINK_FLOOR) {
        states.shrink_to_fit();
    }
}

/// By session and first prompt.
#[derive(Default)]
pub struct TurnDiffs {
    states: FxHashMap<Key, State>,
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

    fn evict_ready(&mut self, protect: Option<&Key>, evicted: &mut Vec<Box<[TurnDiffFile]>>, evicted_bytes: &mut usize) {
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

    fn insert_ready(&mut self, key: Key, diffs: Box<[TurnDiffFile]>, bytes: usize) {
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

    /// Fast read-only pre-check for [`Self::trim_cold`] so clean windows never bump `Tracked`.
    pub fn has_trimmable(&self, active_sid: Option<&str>, full_rest: bool) -> bool {
        if full_rest {
            let hot_floor = self.epoch.saturating_sub(1);
            return self.states.iter().any(|(k, st)| match st {
                State::Ready { seen_epoch, .. } => {
                    active_sid != Some(&*k.0) || seen_epoch.get() < hot_floor
                }
                _ => false,
            });
        }
        let mut off_tab_bytes = 0usize;
        for (k, st) in &self.states {
            if active_sid != Some(&*k.0)
                && let State::Ready { bytes, .. } = st
            {
                off_tab_bytes = off_tab_bytes.saturating_add(*bytes);
                if off_tab_bytes > COLD_TRIM_BUDGET {
                    return true;
                }
            }
        }
        false
    }

    /// Evicts cold `State::Ready` turn diffs without ever disturbing currently visible active-tab
    /// cards: on `FullRest`, evicts off-tab and off-epoch entries (clearing everything only when
    /// `active_sid` is `None`); on `Active` / `Maintenance`, preserves active-tab diffs under
    /// [`READY_MAX_BYTES`] and trims only off-tab entries down to [`COLD_TRIM_BUDGET`] (`1 MiB`).
    pub fn trim_cold(&mut self, active_sid: Option<&str>, full_rest: bool) {
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        if full_rest {
            let hot_floor = self.epoch.saturating_sub(1);
            self.states.retain(|k, st| {
                if let State::Ready { diffs, bytes, seen_epoch, .. } = st
                    && (active_sid != Some(&*k.0) || seen_epoch.get() < hot_floor)
                {
                    evicted_bytes = evicted_bytes.saturating_add(*bytes);
                    evicted.push(std::mem::take(diffs));
                    return false;
                }
                true
            });
        } else {
            let mut off_tab_bytes = self.states.iter().fold(0usize, |acc, (k, st)| match st {
                State::Ready { bytes, .. } if active_sid != Some(&*k.0) => acc.saturating_add(*bytes),
                _ => acc,
            });
            while off_tab_bytes > COLD_TRIM_BUDGET {
                let oldest_off_tab = self
                    .states
                    .iter()
                    .filter_map(|(k, st)| match st {
                        State::Ready { seq, .. } if active_sid != Some(&*k.0) => Some((k, seq.get())),
                        _ => None,
                    })
                    .min_by_key(|&(_, seq)| seq)
                    .map(|(k, _)| k.clone());
                let Some(k) = oldest_off_tab else { break };
                if let Some(State::Ready { diffs, bytes, .. }) = self.states.remove(&k) {
                    off_tab_bytes = off_tab_bytes.saturating_sub(bytes);
                    evicted_bytes = evicted_bytes.saturating_add(bytes);
                    evicted.push(diffs);
                }
            }
        }
        if !evicted.is_empty() {
            maybe_shrink_states(&mut self.states);
            retire_diffs(evicted, evicted_bytes);
        }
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
            let Entry::Vacant(v) = self.turn_diffs.states.entry(key) else {
                continue;
            };
            if !matches!(*self.source, crate::Source::Live { .. }) {
                let key = v.into_key();
                self.turn_diffs.insert_failed(key);
                changed = true;
                continue;
            }
            let path = format!(
                "/api/session/{}/diff?from={}",
                crate::switcher::encode(&v.key().0),
                crate::switcher::encode(&v.key().1),
            );
            let key = v.key().clone();
            v.insert(State::Loading);
            self.job(move |server| {
                let loaded = match server.get_within(&path, std::time::Duration::from_secs(30)) {
                    Ok(mut v) => v
                        .get_mut("data")
                        .and_then(Value::as_array_mut)
                        .map(std::mem::take)
                        .or_else(|| v.as_array_mut().map(std::mem::take))
                        .map(|raw| {
                            let diffs = parse_turn_diffs(raw);
                            let bytes = diffs_heap_bytes(&diffs);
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
