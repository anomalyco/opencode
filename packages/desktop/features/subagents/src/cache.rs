//! Incremental per-session cache of `task` / `subagent` tool calls and active [`Running`] slices
//! so the floating subagent capsule never rescans full 2,000+ message transcripts per frame.

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{Message, Part};
use rustc_hash::FxHashMap;

use crate::{Running, SubagentsHost, ancestors, descends, jobs};

const CALL_CACHE_KEPT: usize = 8;

#[derive(Clone)]
struct CachedSubagentCall {
    mi: usize,
    child: String,
    title: String,
    agent: String,
    ran: Option<i64>,
}

#[derive(Clone, PartialEq, Eq)]
struct ScopeKey((u64, u64, u64), String, String);

#[derive(Clone, Copy)]
struct ScopeKeyRef<'a> {
    host: (u64, u64, u64),
    server: &'a str,
    session: &'a str,
}

impl From<ScopeKeyRef<'_>> for ScopeKey {
    fn from(k: ScopeKeyRef<'_>) -> Self {
        Self(k.host, k.server.to_owned(), k.session.to_owned())
    }
}

trait ScopeKeyParts {
    fn parts(&self) -> ((u64, u64, u64), &str, &str);
}

impl ScopeKeyParts for ScopeKey {
    #[inline]
    fn parts(&self) -> ((u64, u64, u64), &str, &str) {
        (self.0, self.1.as_str(), self.2.as_str())
    }
}

impl ScopeKeyParts for ScopeKeyRef<'_> {
    #[inline]
    fn parts(&self) -> ((u64, u64, u64), &str, &str) {
        (self.host, self.server, self.session)
    }
}

impl Hash for ScopeKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl<'a> Borrow<dyn ScopeKeyParts + 'a> for ScopeKey {
    #[inline]
    fn borrow(&self) -> &(dyn ScopeKeyParts + 'a) {
        self
    }
}

impl PartialEq for dyn ScopeKeyParts + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn ScopeKeyParts + '_ {}

impl Hash for dyn ScopeKeyParts + '_ {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

type ScanFromFn<'a, T> = dyn Fn(&[Message], usize, &mut Vec<T>) + 'a;

fn evict_oldest_running(map: &mut FxHashMap<ScopeKey, RunningCacheEntry>, key: ScopeKeyRef<'_>) {
    let lookup: &dyn ScopeKeyParts = &key;
    if !map.contains_key(lookup)
        && map.len() >= CALL_CACHE_KEPT
        && let Some(oldest) = map.iter().min_by_key(|(_, v)| v.last_used).map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
}

fn share_slice<T>(empty: &Rc<[T]>, items: Vec<T>) -> Rc<[T]> {
    if items.is_empty() { Rc::clone(empty) } else { Rc::from(items) }
}

fn empty_running() -> Rc<[Running]> {
    thread_local! {
        static EMPTY: Rc<[Running]> = Rc::from([]);
    }
    EMPTY.with(Rc::clone)
}

struct ScanMeta {
    version: u64,
    first_id: Option<String>,
    len: usize,
    last_used: u64,
    slot: usize,
}

struct ScanCommit<'a> {
    scope_key: ScopeKeyRef<'a>,
    version: u64,
    first_id: Option<&'a str>,
    tick: u64,
}

enum BeginScan<'a> {
    Missing,
    Unversioned(&'a [Message]),
    Hit(usize),
    Suffix { slot: usize, messages: &'a [Message], from: usize, commit: ScanCommit<'a> },
    Full { slot: usize, messages: &'a [Message], commit: ScanCommit<'a> },
    Miss { messages: &'a [Message], commit: ScanCommit<'a> },
}

#[derive(Default)]
struct ScanIndex {
    map: FxHashMap<ScopeKey, ScanMeta>,
    tick: u64,
}

impl ScanIndex {
    #[inline(never)]
    fn begin<'a>(&mut self, host: &'a dyn SubagentsHost, id: &'a str) -> BeginScan<'a> {
        let Some(t) = host.transcript(id) else {
            return BeginScan::Missing;
        };
        let messages = t.messages.as_slice();
        let Some(version) = host.transcript_version(id) else {
            return BeginScan::Unversioned(messages);
        };
        let tick = self.tick.wrapping_add(1);
        let scope_key = ScopeKeyRef { host: host.host_cache_id(), server: host.server_scope(), session: id };
        let lookup: &dyn ScopeKeyParts = &scope_key;
        let first_id = messages.first().map(Message::id);
        let len = messages.len();
        if let Some(meta) = self.map.get_mut(lookup) {
            if meta.version == version && meta.len == len && meta.first_id.as_deref() == first_id {
                self.tick = tick;
                meta.last_used = tick;
                return BeginScan::Hit(meta.slot);
            }
            let slot = meta.slot;
            let meta_len = meta.len;
            let same_first = meta.first_id.as_deref() == first_id;
            return match host.transcript_changed_from(id, meta.version) {
                Some(usize::MAX) if meta_len == len && same_first => {
                    self.tick = tick;
                    meta.last_used = tick;
                    meta.version = version;
                    BeginScan::Hit(slot)
                }
                Some(from) if from > 0 && from <= len && same_first => {
                    let commit = ScanCommit { scope_key, version, first_id, tick };
                    BeginScan::Suffix { slot, messages, from, commit }
                }
                _ => {
                    let commit = ScanCommit { scope_key, version, first_id, tick };
                    BeginScan::Full { slot, messages, commit }
                }
            };
        }
        BeginScan::Miss { messages, commit: ScanCommit { scope_key, version, first_id, tick } }
    }

    #[inline(never)]
    fn commit_update(&mut self, commit: ScanCommit<'_>, len: usize) {
        self.tick = commit.tick;
        let lookup: &dyn ScopeKeyParts = &commit.scope_key;
        if let Some(meta) = self.map.get_mut(lookup) {
            meta.version = commit.version;
            meta.len = len;
            meta.last_used = commit.tick;
            if meta.first_id.as_deref() != commit.first_id {
                meta.first_id = commit.first_id.map(str::to_owned);
            }
        }
    }

    #[inline(never)]
    fn commit_miss(&mut self, commit: ScanCommit<'_>, len: usize) -> usize {
        self.tick = commit.tick;
        let slot = if self.map.len() >= CALL_CACHE_KEPT
            && let Some(oldest) = self.map.iter().min_by_key(|(_, v)| v.last_used).map(|(k, _)| k.clone())
        {
            self.map.remove(&oldest).map_or(0, |old| old.slot)
        } else {
            self.map.len()
        };
        self.map.insert(
            ScopeKey::from(commit.scope_key),
            ScanMeta {
                version: commit.version,
                first_id: commit.first_id.map(str::to_owned),
                len,
                last_used: commit.tick,
                slot,
            },
        );
        slot
    }

    #[inline(never)]
    fn clear(&mut self) {
        self.map.clear();
        self.map.shrink_to(0);
    }
}

/// Bounded 8-entry LRU incremental transcript suffix scanner keyed by `(host, server, session)`.
pub(crate) struct TranscriptScanCache<T> {
    index: ScanIndex,
    items: [Rc<[T]>; CALL_CACHE_KEPT],
    empty: Rc<[T]>,
}

impl<T: Clone> TranscriptScanCache<T> {
    pub(crate) fn new() -> Self {
        let empty: Rc<[T]> = Rc::from([]);
        Self { index: ScanIndex::default(), items: std::array::from_fn(|_| Rc::clone(&empty)), empty }
    }

    pub(crate) fn clear(&mut self) {
        self.index.clear();
        self.items.fill_with(|| Rc::clone(&self.empty));
    }

    #[inline]
    pub(crate) fn scan(
        &mut self,
        host: &dyn SubagentsHost,
        id: &str,
        item_mi: impl Fn(&T) -> usize,
        scan_from: impl Fn(&[Message], usize, &mut Vec<T>),
    ) -> Rc<[T]> {
        self.scan_dyn(host, id, &item_mi, &scan_from)
    }

    #[inline(never)]
    fn scan_dyn(
        &mut self,
        host: &dyn SubagentsHost,
        id: &str,
        item_mi: &dyn Fn(&T) -> usize,
        scan_from: &ScanFromFn<'_, T>,
    ) -> Rc<[T]> {
        let plan = self.index.begin(host, id);
        match plan {
            BeginScan::Missing => Rc::clone(&self.empty),
            BeginScan::Unversioned(messages) => Self::collect_all(&self.empty, messages, scan_from),
            BeginScan::Hit(slot) => Rc::clone(&self.items[slot]),
            BeginScan::Suffix { slot, messages, from, commit } => {
                let mut added = Vec::new();
                scan_from(messages, from, &mut added);
                let cur = &mut self.items[slot];
                let kept = cur.iter().filter(|c| item_mi(c) < from).count();
                if kept < cur.len() || !added.is_empty() {
                    let next = if kept == 0 {
                        added
                    } else {
                        let mut next = Vec::with_capacity(kept + added.len());
                        next.extend(cur.iter().filter(|c| item_mi(c) < from).cloned());
                        next.extend(added);
                        next
                    };
                    *cur = share_slice(&self.empty, next);
                }
                let shared = Rc::clone(cur);
                self.index.commit_update(commit, messages.len());
                shared
            }
            BeginScan::Full { slot, messages, commit } => {
                let shared = Self::collect_all(&self.empty, messages, scan_from);
                self.items[slot] = Rc::clone(&shared);
                self.index.commit_update(commit, messages.len());
                shared
            }
            BeginScan::Miss { messages, commit } => {
                let shared = Self::collect_all(&self.empty, messages, scan_from);
                let slot = self.index.commit_miss(commit, messages.len());
                self.items[slot] = Rc::clone(&shared);
                shared
            }
        }
    }

    fn collect_all(empty: &Rc<[T]>, messages: &[Message], scan_from: &ScanFromFn<'_, T>) -> Rc<[T]> {
        let mut items = Vec::new();
        scan_from(messages, 0, &mut items);
        share_slice(empty, items)
    }
}

struct RunningCacheEntry {
    key: (u64, u64, (u64, u64), u64),
    items: Rc<[Running]>,
    call_rans: Box<[Option<i64>]>,
    last_used: u64,
}

thread_local! {
    static SUBAGENT_CALLS: RefCell<TranscriptScanCache<CachedSubagentCall>> = RefCell::new(TranscriptScanCache::new());
    static SUBAGENT_CALLS_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static RUNNING_CACHE: RefCell<FxHashMap<ScopeKey, RunningCacheEntry>> = RefCell::new(FxHashMap::default());
    static SUBAGENT_LRU_TICK: Cell<u64> = const { Cell::new(0) };
}

fn clear_subagent_calls_on_rest() {
    SUBAGENT_CALLS
        .try_with(|c| {
            if let Ok(mut cache) = c.try_borrow_mut() {
                cache.clear();
            }
        })
        .ok();
}

#[inline]
fn ensure_subagent_calls_rest_hook() {
    SUBAGENT_CALLS_REST_REGISTERED
        .try_with(|registered| {
            if !registered.replace(true) {
                rune::register_thread_rest_hook(clear_subagent_calls_on_rest);
            }
        })
        .ok();
}

fn scan_subagent_calls(messages: &[Message], from: usize, out: &mut Vec<CachedSubagentCall>) {
    for (offset, m) in messages[from..].iter().enumerate() {
        let Message::Assistant(a) = m else { continue };
        let mi = from + offset;
        for p in &a.parts {
            if let Part::Tool(t) = p
                && matches!(t.name.as_str(), "task" | "subagent")
                && !(t.status == opencode_kit::model::ToolStatus::Error && t.payload.summary().meta_session_id().is_none())
                && let Some(child) = t.payload.summary().subagent_session()
            {
                let agent = t.payload.summary().agent_or_subagent_type();
                out.push(CachedSubagentCall {
                    mi,
                    child: child.to_owned(),
                    title: t.title(),
                    agent: agent.to_owned(),
                    ran: t.payload.summary().ran(),
                });
            }
        }
    }
}

fn store_running_cache(
    scope_key: ScopeKeyRef<'_>,
    key: (u64, u64, (u64, u64), u64),
    items: Rc<[Running]>,
    call_rans: Box<[Option<i64>]>,
    tick: u64,
) {
    RUNNING_CACHE.with_borrow_mut(|map| {
        let lookup: &dyn ScopeKeyParts = &scope_key;
        if let Some(entry) = map.get_mut(lookup) {
            entry.key = key;
            entry.items = items;
            entry.call_rans = call_rans;
            entry.last_used = tick;
            return;
        }
        evict_oldest_running(map, scope_key);
        map.insert(ScopeKey::from(scope_key), RunningCacheEntry { key, items, call_rans, last_used: tick });
    });
}

/// The sessions running below `id`, idle descendants whose tree still runs a background job,
/// and the idle intermediate ancestors that keep those rows in their real tree, oldest first,
/// named and dated by their latest call in `id`'s transcript when there is one
/// (`requests/background.ts`'s `subagents`, anomalyco/opencode#64790, #64951).
pub fn running_subagents(host: &dyn SubagentsHost, id: &str) -> Vec<Running> {
    running_subagents_rc(host, id).to_vec()
}

/// Shared-slice fast path for [`running_subagents`], avoiding per-poll `Vec<Running>` clones.
pub(crate) fn running_subagents_rc(host: &dyn SubagentsHost, id: &str) -> Rc<[Running]> {
    let running_set = host.running_sessions();
    let _ = host.shells();
    let _ = host.sessions();
    if running_set.is_empty() && jobs::running(host).next().is_none() {
        return empty_running();
    }
    let tick = SUBAGENT_LRU_TICK.get().wrapping_add(1);
    SUBAGENT_LRU_TICK.set(tick);
    let scope_key = ScopeKeyRef { host: host.host_cache_id(), server: host.server_scope(), session: id };
    let cache_key = host
        .transcript_version(id)
        .zip(host.running_sessions_version())
        .zip(host.session_infos_version())
        .zip(host.shells_version())
        .map(|(((tv, rv), sv), jv)| (tv, rv, sv, jv));
    if let Some(key) = cache_key {
        let hit = RUNNING_CACHE.with_borrow_mut(|map| {
            let lookup: &dyn ScopeKeyParts = &scope_key;
            let entry = map.get_mut(lookup)?;
            if entry.key != key {
                return None;
            }
            for (r, call_ran) in entry.items.iter().zip(entry.call_rans.iter()) {
                let info = host.session_info(&r.session);
                let now_started = if info.is_some_and(|i| i.created > 0) {
                    host.run_started(&r.session, *call_ran)
                } else {
                    0
                };
                let now_idle = !running_set.contains(r.session.as_str());
                if now_started != r.started || now_idle != r.idle {
                    return None;
                }
            }
            entry.last_used = tick;
            Some(Rc::clone(&entry.items))
        });
        if let Some(items) = hit {
            return items;
        }
    }
    let mut below: Vec<&str> = running_set.iter().map(String::as_str).collect();
    below.extend(jobs::running(host).flat_map(|j| ancestors(host, j.owner()).take(32)));
    below.sort_unstable();
    below.dedup();
    below.retain(|r| *r != id && descends(host, r, id));
    if below.is_empty() {
        let empty = empty_running();
        if let Some(key) = cache_key {
            store_running_cache(scope_key, key, Rc::clone(&empty), Box::default(), tick);
        }
        return empty;
    }
    // Keep idle intermediate ancestors between `id` and its active descendants so the
    // activity list can nest a running subagent under the subagent that started it even after
    // that parent has gone idle.
    let intermediate: Vec<&str> = below
        .iter()
        .flat_map(|r| ancestors(host, r).skip(1).take_while(|a| *a != id))
        .collect();
    if !intermediate.is_empty() {
        below.extend(intermediate);
        below.sort_unstable();
        below.dedup();
    }
    ensure_subagent_calls_rest_hook();
    let calls = SUBAGENT_CALLS.with_borrow_mut(|c| c.scan(host, id, |c| c.mi, scan_subagent_calls));
    let mut pairs: Vec<(Running, Option<i64>)> = below
        .into_iter()
        .map(|r| {
            let info = host.session_info(r);
            let call = calls.iter().rev().find(|c| c.child == r);
            let agent = call
                .map(|c| c.agent.as_str())
                .filter(|a| !a.is_empty())
                .or(info.map(|i| i.agent.as_str()))
                .unwrap_or("");
            let label = call
                .map(|c| c.title.clone())
                .filter(|l| !l.is_empty())
                .or(info.map(|i| i.title.to_string()))
                .unwrap_or_else(|| r.to_owned());
            let call_ran = call.and_then(|c| c.ran);
            let started = if info.is_some_and(|i| i.created > 0) { host.run_started(r, call_ran) } else { 0 };
            let depth = ancestors(host, r)
                .position(|a| a == id)
                .map_or(0, |steps| steps.saturating_sub(1).min(u8::MAX as usize) as u8);
            let idle = !running_set.contains(r);
            (Running { session: r.to_owned(), agent: agent.to_owned(), label, started, depth, idle }, call_ran)
        })
        .collect();
    pairs.sort_by(|(a, _), (b, _)| (a.started, &a.session).cmp(&(b.started, &b.session)));
    let (items, call_rans): (Vec<Running>, Vec<Option<i64>>) = pairs.into_iter().unzip();
    let out: Rc<[Running]> = Rc::from(items);
    if let Some(key) = cache_key {
        store_running_cache(scope_key, key, Rc::clone(&out), call_rans.into_boxed_slice(), tick);
    }
    out
}
