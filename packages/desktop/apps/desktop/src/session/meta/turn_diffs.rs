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
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;
use session_view::turn_diff::{State as View, TurnDiffFile};

use crate::App;

const READY_CAP: usize = 16;
/// Approximate heap-byte budget across all cached `State::Ready` entries. Eviction under this
/// budget skips entries viewed in the current or previous view epoch so 2+ simultaneously mounted
/// multi-MiB rows never thrash in a refetch loop (`READY_CAP` is still strictly enforced).
#[cfg(not(target_arch = "wasm32"))]
const READY_MAX_BYTES: usize = 8 << 20;
#[cfg(target_arch = "wasm32")]
const READY_MAX_BYTES: usize = 2 << 20;
/// Cap on remembered `State::Failed` entries so offline/error runs cannot grow `states` forever.
const FAILED_CAP: usize = 64;
/// Target heap-byte ceiling retained across off-tab `State::Ready` entries during active
/// 30-second and 5-minute maintenance sweeps (active-tab entries keep `READY_MAX_BYTES`).
#[cfg(not(target_arch = "wasm32"))]
const COLD_TRIM_BUDGET: usize = 1 << 20;
#[cfg(target_arch = "wasm32")]
const COLD_TRIM_BUDGET: usize = 512 << 10;
/// Drop evicted or forgotten `Box<[TurnDiffFile]>` slices off the UI thread at or above this size.
const OFF_THREAD_DROP_BYTES: usize = 256 << 10;
/// Minimum `HashMap` capacity kept before `shrink_to_fit` runs on `states`.
const STATES_SHRINK_FLOOR: usize = 16;

/// Lookup trait enabling allocation-free `(server, session, from)` queries into `TurnDiffs::states`.
trait PromptKey {
    fn triple(&self) -> (&str, &str, &str);
}

impl PartialEq for dyn PromptKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.triple() == other.triple()
    }
}

impl Eq for dyn PromptKey + '_ {}

impl Hash for dyn PromptKey + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.triple().hash(state);
    }
}

#[derive(Clone, Eq)]
struct Key(ServerKey, Box<str>, Box<str>);

impl Key {
    fn new(server: ServerKey, session: &str, from: &str) -> Self {
        Self(server, session.into(), from.into())
    }
}

impl PromptKey for Key {
    fn triple(&self) -> (&str, &str, &str) {
        (self.0.as_str(), &self.1, &self.2)
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.triple() == other.triple()
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.triple().hash(state);
    }
}

impl<'a> Borrow<dyn PromptKey + 'a> for Key {
    fn borrow(&self) -> &(dyn PromptKey + 'a) {
        self
    }
}

struct KeyRef<'a>(&'a str, &'a str, &'a str);

impl PromptKey for KeyRef<'_> {
    fn triple(&self) -> (&str, &str, &str) {
        (self.0, self.1, self.2)
    }
}

enum State {
    Loading,
    Ready { diffs: Box<[TurnDiffFile]>, bytes: usize, seq: Cell<u64>, seen_epoch: Cell<u64> },
    Failed { seq: Cell<u64> },
}

enum StateEvent {
    Start,
    Loaded { diffs: Box<[TurnDiffFile]>, bytes: usize, seq: u64, seen_epoch: u64 },
    Failed { seq: u64 },
    CancelLoading,
    Forget,
}

enum StateEffect {
    Retire { diffs: Box<[TurnDiffFile]>, bytes: usize },
}

impl State {
    /// Explicit transition for a single diff cache entry (`None` represents the idle/absent slot).
    fn step(slot: &mut Option<Self>, event: StateEvent) -> Option<StateEffect> {
        if matches!(event, StateEvent::CancelLoading) && !matches!(slot, Some(Self::Loading)) {
            return None;
        }
        let next = match event {
            StateEvent::Start => Some(Self::Loading),
            StateEvent::Loaded { diffs, bytes, seq, seen_epoch } => {
                Some(Self::Ready { diffs, bytes, seq: Cell::new(seq), seen_epoch: Cell::new(seen_epoch) })
            }
            StateEvent::Failed { seq } => Some(Self::Failed { seq: Cell::new(seq) }),
            StateEvent::CancelLoading | StateEvent::Forget => None,
        };
        match std::mem::replace(slot, next) {
            Some(Self::Ready { diffs, bytes, .. }) => Some(StateEffect::Retire { diffs, bytes }),
            _ => None,
        }
    }
}

fn step_occupied(state: &mut State, event: StateEvent) -> (bool, Option<StateEffect>) {
    let mut slot = Some(std::mem::replace(state, State::Loading));
    let effect = State::step(&mut slot, event);
    match slot {
        Some(next) => {
            *state = next;
            (true, effect)
        }
        None => (false, effect),
    }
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

/// By server, session, and first prompt.
#[derive(Default)]
pub struct TurnDiffs {
    states: FxHashMap<Key, State>,
    seq: Cell<u64>,
    /// Incremented by `evict_stale_turn_diffs` on each poll when at least one `view()` ran since
    /// the previous poll (via `Cell<u64>`, without bumping `Tracked<TurnDiffs>`), so idle ticks and
    /// async completions never age out still-mounted rows while cached-only views still age out
    /// cold ones.
    epoch: Cell<u64>,
    view_stamp: Cell<u64>,
    last_poll_view_stamp: Cell<u64>,
    /// Asked for while drawing, read on the next poll.
    wanted: RefCell<Vec<Key>>,
    waker: Option<rune::Waker>,
}

impl TurnDiffs {
    /// Sum of cached heap bytes across all `State::Ready` turn-diff entries.
    #[cfg(feature = "perf-monitor")]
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

    fn advance_epoch(&self) -> bool {
        let stamp = self.view_stamp.get();
        if stamp == self.last_poll_view_stamp.get() {
            return false;
        }
        self.last_poll_view_stamp.set(stamp);
        self.epoch.set(self.epoch.get().saturating_add(1));
        true
    }

    fn needs_evict_ready(&self) -> bool {
        let hot_floor = self.epoch.get().saturating_sub(1);
        let mut ready_count = 0usize;
        let mut ready_bytes = 0usize;
        let mut has_cold = false;
        for st in self.states.values() {
            if let State::Ready { bytes, seen_epoch, .. } = st {
                ready_count += 1;
                ready_bytes = ready_bytes.saturating_add(*bytes);
                if seen_epoch.get() < hot_floor {
                    has_cold = true;
                }
            }
        }
        ready_count > READY_CAP || (ready_count > 1 && ready_bytes > READY_MAX_BYTES && has_cold)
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
        let hot_floor = self.epoch.get().saturating_sub(1);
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

    fn step_key(&mut self, key: Key, event: StateEvent) -> Option<StateEffect> {
        match self.states.entry(key) {
            Entry::Occupied(mut occ) => {
                let (stay, effect) = step_occupied(occ.get_mut(), event);
                if !stay {
                    occ.remove();
                }
                effect
            }
            Entry::Vacant(vac) => {
                let mut slot = None;
                let effect = State::step(&mut slot, event);
                if let Some(next) = slot {
                    vac.insert(next);
                }
                effect
            }
        }
    }

    fn insert_ready(&mut self, key: Key, diffs: Box<[TurnDiffFile]>, bytes: usize) {
        let seq = self.next_seq();
        let seen_epoch = self.epoch.get();
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        if let Some(StateEffect::Retire { diffs: old, bytes: old_bytes }) =
            self.step_key(key.clone(), StateEvent::Loaded { diffs, bytes, seq, seen_epoch })
        {
            evicted_bytes = evicted_bytes.saturating_add(old_bytes);
            evicted.push(old);
        }
        self.evict_ready(Some(&key), &mut evicted, &mut evicted_bytes);
        maybe_shrink_states(&mut self.states);
        retire_diffs(evicted, evicted_bytes);
    }

    fn insert_failed(&mut self, key: Key) {
        let seq = self.next_seq();
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        if let Some(StateEffect::Retire { diffs, bytes }) = self.step_key(key.clone(), StateEvent::Failed { seq }) {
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
        let server = crate::servers::runtime::current();
        let entry = {
            let lookup: &dyn PromptKey = &KeyRef(server.as_str(), session, from);
            self.states.get(lookup)
        };
        match entry {
            Some(State::Ready { diffs, seq, seen_epoch, .. }) => {
                seq.set(self.next_seq());
                seen_epoch.set(self.epoch.get());
                View::Ready(diffs)
            }
            Some(State::Failed { seq }) => {
                seq.set(self.next_seq());
                View::Failed
            }
            Some(State::Loading) => View::Loading,
            None => {
                let mut wanted = self.wanted.borrow_mut();
                if !wanted.iter().any(|k| k.triple() == (server.as_str(), session, from)) {
                    wanted.push(Key::new(server, session, from));
                    if let Some(w) = &self.waker {
                        w();
                    }
                }
                View::Loading
            }
        }
    }

    /// True when at least one finished turn in `session` has cached `State::Ready` diffs.
    pub fn has_ready_for(&self, session: &str) -> bool {
        if self.states.is_empty() {
            return false;
        }
        let server = crate::servers::runtime::current();
        self.states
            .iter()
            .any(|(k, st)| k.0 == server && &*k.1 == session && matches!(st, State::Ready { .. }))
    }

    /// Order-independent stamp of `State::Ready` turn diffs for `session` (`0` when none),
    /// unaffected by other sessions or no-change polls.
    pub fn ready_stamp(&self, session: &str) -> u64 {
        if self.states.is_empty() {
            return 0;
        }
        let server = crate::servers::runtime::current();
        let mut sum = 0u64;
        let mut count = 0u64;
        for (k, st) in &self.states {
            if k.0 == server
                && &*k.1 == session
                && let State::Ready { diffs, bytes, .. } = st
            {
                let mut h = DefaultHasher::new();
                (&*k.2, diffs.as_ptr().addr(), diffs.len(), *bytes).hash(&mut h);
                sum = sum.wrapping_add(h.finish());
                count += 1;
            }
        }
        if count == 0 { 0 } else { sum.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ count }
    }

    /// Order-independent stamp of all `Loading` / `Ready` / `Failed` turn-diff entries for
    /// `session` (`0` when none), isolating unrelated sessions' memo keys.
    pub fn session_stamp(&self, session: &str) -> u64 {
        if self.states.is_empty() {
            return 0;
        }
        let server = crate::servers::runtime::current();
        let mut sum = 0u64;
        let mut count = 0u64;
        for (k, st) in &self.states {
            if k.0 == server && &*k.1 == session {
                let mut h = DefaultHasher::new();
                match st {
                    State::Loading => (0u8, &*k.2, 0usize, 0usize, 0usize).hash(&mut h),
                    State::Ready { diffs, bytes, .. } => {
                        (1u8, &*k.2, diffs.as_ptr().addr(), diffs.len(), *bytes).hash(&mut h);
                    }
                    State::Failed { .. } => (2u8, &*k.2, 0usize, 0usize, 0usize).hash(&mut h),
                }
                sum = sum.wrapping_add(h.finish());
                count += 1;
            }
        }
        if count == 0 { 0 } else { sum.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ count }
    }

    /// Read-only lookup of a patch-bearing [`TurnDiffFile`] matching `path` inside turn
    /// `(session, from)` without touching `wanted` or triggering a network fetch.
    pub fn file_in_turn(
        &self,
        session: &str,
        from: &str,
        path: &str,
        directory: Option<&str>,
    ) -> Option<&TurnDiffFile> {
        let server = crate::servers::runtime::current();
        let lookup: &dyn PromptKey = &KeyRef(server.as_str(), session, from);
        let State::Ready { diffs, .. } = self.states.get(lookup)? else {
            return None;
        };
        let dir = directory.filter(|d| !d.is_empty());
        let want = canonical_diff_path(path, dir)?;
        diffs.iter().find(|tf| {
            let Some(file) = tf.file.as_deref() else { return false };
            if !tf.patch().is_some_and(|p| !p.is_empty()) {
                return false;
            }
            canonical_diff_path(file, dir).is_some_and(|got| same_diff_path(&got, &want, dir, file, path))
        })
    }

    pub fn set_waker(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    pub fn retry(&mut self, session: &str, from: &str) {
        let server = crate::servers::runtime::current();
        let lookup: &dyn PromptKey = &KeyRef(server.as_str(), session, from);
        let mut slot = self.states.remove(lookup);
        if let Some(StateEffect::Retire { diffs, bytes }) = State::step(&mut slot, StateEvent::Forget) {
            retire_diffs(vec![diffs], bytes);
        }
        maybe_shrink_states(&mut self.states);
    }

    pub fn has_any(&self, pred: &dyn Fn(&str) -> bool) -> bool {
        self.states.keys().any(|k| pred(&k.1))
    }

    pub fn retain(&mut self, keep: &dyn Fn(&str) -> bool) {
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        self.states.retain(|k, state| {
            if keep(&k.1) {
                return true;
            }
            let (stay, effect) = step_occupied(state, StateEvent::Forget);
            if let Some(StateEffect::Retire { diffs, bytes }) = effect {
                evicted_bytes = evicted_bytes.saturating_add(bytes);
                evicted.push(diffs);
            }
            stay
        });
        maybe_shrink_states(&mut self.states);
        retire_diffs(evicted, evicted_bytes);
    }

    pub fn forget(&mut self, session: &str) {
        self.retain(&|s| s != session);
    }

    /// True when any in-flight `State::Loading` fetch belongs to `server` (or an aliased peer).
    pub(crate) fn has_loading(&self, server: &ServerKey) -> bool {
        let same = crate::servers::runtime::same_peer_key;
        self.states.iter().any(|(k, st)| matches!(st, State::Loading) && same(&k.0, server))
    }

    /// Drops interrupted `State::Loading` entries for `server` via [`State::step`] while keeping
    /// `Ready` and `Failed` entries intact after `refit` drops the old server's job queue.
    pub(crate) fn cancel_loading(&mut self, server: &ServerKey) {
        let same = crate::servers::runtime::same_peer_key;
        self.states.retain(|k, state| {
            if !matches!(state, State::Loading) || !same(&k.0, server) {
                return true;
            }
            let (stay, _) = step_occupied(state, StateEvent::CancelLoading);
            stay
        });
        maybe_shrink_states(&mut self.states);
    }

    /// True when any cached diff state or queued fetch belongs to `server` (or an aliased peer).
    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        let same = crate::servers::runtime::same_peer_key;
        self.states.keys().any(|k| same(&k.0, server))
            || self.wanted.borrow().iter().any(|k| same(&k.0, server))
    }

    /// Drops cached diff states and queued fetches for `server`, retiring evicted slices off the UI
    /// thread when they reach [`OFF_THREAD_DROP_BYTES`].
    pub(crate) fn forget_server(&mut self, server: &ServerKey) {
        let same = crate::servers::runtime::same_peer_key;
        let wanted = self.wanted.get_mut();
        wanted.retain(|k| !same(&k.0, server));
        if wanted.is_empty() && wanted.capacity() > 0 {
            wanted.shrink_to_fit();
        }
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        self.states.retain(|k, state| {
            if !same(&k.0, server) {
                return true;
            }
            let (stay, effect) = step_occupied(state, StateEvent::Forget);
            if let Some(StateEffect::Retire { diffs, bytes }) = effect {
                evicted_bytes = evicted_bytes.saturating_add(bytes);
                evicted.push(diffs);
            }
            stay
        });
        maybe_shrink_states(&mut self.states);
        retire_diffs(evicted, evicted_bytes);
    }

    /// Fast read-only pre-check for [`Self::trim_cold`] so clean windows never bump `Tracked`.
    pub fn has_trimmable(&self, active_sid: Option<&str>, full_rest: bool) -> bool {
        if self.states.is_empty() {
            return false;
        }
        let current_srv = crate::servers::runtime::current();
        let is_active = |k: &Key| k.0 == current_srv && active_sid == Some(&*k.1);
        if full_rest {
            let hot_floor = self.epoch.get().saturating_sub(1);
            return self.states.iter().any(|(k, st)| match st {
                State::Ready { seen_epoch, .. } => !is_active(k) || seen_epoch.get() < hot_floor,
                _ => false,
            });
        }
        let mut off_tab_bytes = 0usize;
        for (k, st) in &self.states {
            if !is_active(k)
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
        let current_srv = crate::servers::runtime::current();
        let is_active = |k: &Key| k.0 == current_srv && active_sid == Some(&*k.1);
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        if full_rest {
            let hot_floor = self.epoch.get().saturating_sub(1);
            self.states.retain(|k, st| {
                if let State::Ready { diffs, bytes, seen_epoch, .. } = st
                    && (!is_active(k) || seen_epoch.get() < hot_floor)
                {
                    evicted_bytes = evicted_bytes.saturating_add(*bytes);
                    evicted.push(std::mem::take(diffs));
                    return false;
                }
                true
            });
        } else {
            let mut off_tab_bytes = self.states.iter().fold(0usize, |acc, (k, st)| match st {
                State::Ready { bytes, .. } if !is_active(k) => acc.saturating_add(*bytes),
                _ => acc,
            });
            while off_tab_bytes > COLD_TRIM_BUDGET {
                let oldest_off_tab = self
                    .states
                    .iter()
                    .filter_map(|(k, st)| match st {
                        State::Ready { seq, .. } if !is_active(k) => Some((k, seq.get())),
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

/// Canonicalizes a path for turn-diff matching: strips `dir` only when an absolute path lies
/// genuinely inside `dir`, preserves the leading root on outside absolute paths so `/tmp/a`
/// never falsely matches workspace-relative `tmp/a`, and normalizes relative separators / `./`.
fn canonical_diff_path(path: &str, dir: Option<&str>) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if crate::files::data::is_virtual(trimmed) {
        let key = crate::files::data::document_path(trimmed);
        return (!key.is_empty()).then_some(key);
    }
    if opencode_kit::path::is_absolute(trimmed) {
        if let Some(d) = dir
            && let Some(rel) = crate::files::data::relative_path(trimmed, d)
        {
            return Some(rel);
        }
        if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
            let norm = crate::files::data::normalize_path(trimmed);
            return (!norm.is_empty()).then(|| format!("//{norm}"));
        }
        let key = crate::files::data::document_path(trimmed);
        return (!key.is_empty()).then_some(key);
    }
    let fwd = trimmed.replace('\\', "/");
    let mut rel = fwd.as_str();
    while let Some(rest) = rel.strip_prefix("./") {
        rel = rest;
    }
    let norm = crate::files::data::normalize_path(rel);
    (!norm.is_empty()).then_some(norm)
}

fn is_windows_path(path: &str) -> bool {
    let p = path.trim();
    let b = p.as_bytes();
    (b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b.get(2), Some(b'\\' | b'/')))
        || p.starts_with("\\\\")
}

fn same_diff_path(a: &str, b: &str, dir: Option<&str>, raw_a: &str, raw_b: &str) -> bool {
    if dir.is_some_and(is_windows_path)
        || is_windows_path(a)
        || is_windows_path(b)
        || is_windows_path(raw_a)
        || is_windows_path(raw_b)
    {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

impl App {
    /// Advances `epoch` via `Cell<u64>` and evicts cold ready entries past the cache budget,
    /// mutating `Tracked<TurnDiffs>` only after an untracked read confirms at least one entry will
    /// be removed.
    fn evict_stale_turn_diffs(&mut self) {
        let should_evict = {
            let td = rune::Tracked::untracked(&self.turn_diffs);
            td.advance_epoch() && td.needs_evict_ready()
        };
        if !should_evict {
            return;
        }
        let mut evicted = Vec::new();
        let mut evicted_bytes = 0usize;
        let td = &mut *self.turn_diffs;
        td.evict_ready(None, &mut evicted, &mut evicted_bytes);
        if !evicted.is_empty() {
            maybe_shrink_states(&mut td.states);
            retire_diffs(evicted, evicted_bytes);
        }
    }

    /// Starts reading the diffs drawing asked for; true when one landed or failed at once.
    /// Runs `evict_stale_turn_diffs` independently of `wanted` so cached-only views still age out
    /// cold entries when over budget, while performing zero `Tracked<TurnDiffs>` mutations on idle
    /// or under-budget polls with an empty `wanted` queue.
    pub fn poll_turn_diffs(&mut self) -> bool {
        self.evict_stale_turn_diffs();
        let wanted = {
            let td = rune::Tracked::untracked(&self.turn_diffs);
            if td.wanted.borrow().is_empty() {
                return false;
            }
            std::mem::take(&mut *td.wanted.borrow_mut())
        };
        let mut changed = false;
        for key in wanted {
            if rune::Tracked::untracked(&self.turn_diffs).states.contains_key(&key) {
                continue;
            }
            let srv = key.0.clone();
            changed |= crate::servers::runtime::with_server_no_snap(self, &srv, |s| {
                if !matches!(*rune::Tracked::untracked(&s.source), crate::Source::Live { .. }) {
                    s.turn_diffs.insert_failed(key);
                    return true;
                }
                let path = format!(
                    "/api/session/{}/diff?from={}&context={}",
                    crate::switcher::encode(&key.1),
                    crate::switcher::encode(&key.2),
                    crate::code_view::data::review::FULL_DIFF_CONTEXT,
                );
                let _ = s.turn_diffs.step_key(key.clone(), StateEvent::Start);
                s.job_async(move |server| async move {
                    let loaded = server
                        .get_json_within_with(&path, std::time::Duration::from_secs(30), |bytes| {
                            TurnDiffFile::parse_json_bytes(bytes).map(Some)
                        })
                        .await
                        .ok()
                        .flatten()
                        .map(|diffs| {
                            let bytes = diffs_heap_bytes(&diffs);
                            (diffs, bytes)
                        });
                    Box::new(move |s: &mut App, _: &mut rune::Tx| match loaded {
                        Some((diffs, bytes)) => s.turn_diffs.insert_ready(key, diffs, bytes),
                        None => s.turn_diffs.insert_failed(key),
                    }) as crate::jobs::Apply
                });
                false
            })
            .unwrap_or(false);
        }
        changed
    }
}
