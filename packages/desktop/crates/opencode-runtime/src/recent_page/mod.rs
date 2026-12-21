//! Headless recent-session retention engine, trailing-edge reload state machine, and
//! keep-mask builder shared by OpenCode Rune hosts.
//!
//! Recent ranks the shared session records by the last list response. Projects and Customize
//! use the records' live server times (`shell/titlebar/recent-sessions-model.ts:397-417`,
//! `sidebar-organized.tsx:238-251`, `sidebar-customized.tsx:190-275`).

mod page;
mod prune;

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;
use std::time::Duration;

use opencode_kit::model::{OptTimestamp, SessionInfo, SharedStr};
use rune::Tracked;
use rune::time::Instant;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde_json::Value;

pub use page::{CleanReclaimStamp, Page};
use page::server_ms;
pub use prune::{
    PrunePolicy, ReclaimMode, SHRINK_HEADROOM, has_ancestor_in, needs_sessions_shrink,
    reserve_sessions_for_push, sessions_headroom, shrink_sessions_vec,
};
use prune::{MAX_UNREAD_ROOT_PINS, PARKED_NO_TAB_MAX_ROOTS, mark_ancestors, mark_family};

/// `recentReloadsOn`, recent-sessions-model.ts (#64503): reload page one only when a new root
/// session is created. Other changes (run ends, renames, archive) reach rows through live events.
pub fn reloads_on(ty: &str, data: &Value) -> bool {
    ty == "session.created" && data["parentID"].is_null()
}

/// One trailing-edge reload per server (`recent-sessions.tsx:133-146,319-322,334-344`).
#[derive(Default)]
pub enum Reload {
    #[default]
    BeforeFirstPage,
    Idle,
    Scheduled(Instant),
    /// Older listed roots were pruned while this server was parked (0-tab cap); refetch the full
    /// page once this server becomes the window's active foreground server.
    Truncated,
}

/// Input events for [`Reload::step`].
pub enum Event {
    Invalidate,
    Truncate,
    Poll { foreground: bool },
    Refresh,
    Listed,
}

/// Effects returned by [`Reload::step`] and [`ArmedReloads::poll`].
pub enum Effect {
    None,
    Wake(Duration),
    Fetch,
}

impl Reload {
    pub fn step(&mut self, event: Event, now: Instant) -> Effect {
        match event {
            Event::Invalidate | Event::Refresh | Event::Truncate
                if matches!(self, Self::BeforeFirstPage) => {}
            Event::Listed if matches!(self, Self::BeforeFirstPage | Self::Truncated) => {
                *self = Self::Idle;
            }
            Event::Listed => {}
            Event::Truncate => {
                if matches!(self, Self::Idle) {
                    *self = Self::Truncated;
                }
            }
            Event::Invalidate => *self = Self::Scheduled(now + Duration::from_millis(250)),
            Event::Refresh => *self = Self::Idle,
            Event::Poll { foreground } => match *self {
                Self::BeforeFirstPage | Self::Idle => {}
                Self::Truncated if foreground => {
                    *self = Self::Idle;
                    return Effect::Fetch;
                }
                Self::Truncated => {}
                Self::Scheduled(at) if now < at => return Effect::Wake(at - now),
                Self::Scheduled(_) => {
                    *self = Self::Idle;
                    return Effect::Fetch;
                }
            },
        }
        Effect::None
    }
}

/// Per-window/peer deduplication table for scheduled trailing-edge reload wake timers so
/// repeated polls before the deadline do not re-arm `tx.wake_after`.
#[derive(Default)]
pub struct ArmedReloads(Vec<(String, u64, Instant, f64)>);

impl ArmedReloads {
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// Advances `reload` for `(win, token)` and suppresses duplicate [`Effect::Wake`] results
    /// when the same deadline is already armed.
    pub fn poll(
        &mut self,
        reload: &mut Reload,
        target: (&str, u64),
        foreground: bool,
        now: Instant,
        clock: f64,
    ) -> Effect {
        let due_hint = match *reload {
            Reload::Scheduled(at) if now < at => Some(at),
            _ => None,
        };
        match reload.step(Event::Poll { foreground }, now) {
            Effect::Wake(delay) => {
                let due = due_hint.unwrap_or_else(|| now + delay);
                if self.arm(target, now, due, clock, delay) {
                    Effect::None
                } else {
                    Effect::Wake(delay)
                }
            }
            effect @ (Effect::Fetch | Effect::None) => {
                self.clear(target.0, target.1);
                effect
            }
        }
    }

    fn arm(
        &mut self,
        (win, token): (&str, u64),
        now: Instant,
        due: Instant,
        clock: f64,
        delay: Duration,
    ) -> bool {
        if let Some(slot) = self.0.iter_mut().find(|(id, tok, _, _)| id == win && *tok == token) {
            if slot.2 == due && slot.3 > clock + 1e-3 && slot.3 - clock <= delay.as_secs_f64() + 0.5
            {
                return true;
            }
            slot.2 = due;
            slot.3 = clock + delay.as_secs_f64();
            return false;
        }
        if self.0.len() >= 16 {
            self.0.retain(|(_, _, d, _)| *d > now);
        }
        self.0.push((win.to_owned(), token, due, clock + delay.as_secs_f64()));
        false
    }

    fn clear(&mut self, win: &str, token: u64) {
        if !self.0.is_empty() {
            self.0.retain(|(id, tok, _, _)| !(id == win && *tok == token));
        }
    }
}

/// Order-independent 128-bit `(xor, wrapping_sum)` digest over string IDs via `FxHasher`.
pub fn unordered_id_sig<'a>(ids: impl IntoIterator<Item = &'a str>) -> (u64, u64) {
    ids.into_iter().fold((0u64, 0u64), |acc, s| {
        let mut x = FxHasher::default();
        x.write(s.as_bytes());
        let v = x.finish();
        (acc.0 ^ v, acc.1.wrapping_add(v))
    })
}

/// Returns the `(policy, keep_incoming)` pair for merging a freshly listed page of
/// `incoming_len` rows on an active or 0-tab parked server.
pub fn listed_policy(incoming_len: usize, parked_zero_tab: bool) -> (PrunePolicy, usize) {
    if parked_zero_tab {
        (
            PrunePolicy::for_reclaim(ReclaimMode::ParkedZeroTab),
            incoming_len.min(PARKED_NO_TAB_MAX_ROOTS),
        )
    } else {
        (PrunePolicy::listed(), incoming_len)
    }
}

/// Intermediate state produced by [`prepare_listed`] before host keep-mask evaluation.
pub struct PreparedList {
    pub incoming_len: usize,
    pub verify: Vec<String>,
    pub evicted: FxHashSet<SharedStr>,
    pub track_evicted: bool,
    /// Replaced or vanished-and-closed rows moved out of `sessions` (reusing its allocation) so
    /// hosts can defer proportional deallocation off the UI thread.
    pub discarded: Vec<SessionInfo>,
}

/// Replaces `recent_page` from `list`, preserving existing `SharedStr` ID allocations and max
/// `viewed` timestamps, moves retained rows from `sessions` into `list` while collecting replaced
/// and vanished-and-closed rows in [`PreparedList::discarded`] (queueing still-open vanished root
/// IDs in `verify`), and steps `recent_reload` with [`Event::Listed`].
pub fn prepare_listed(
    sessions: &mut Vec<SessionInfo>,
    recent_page: &mut Page,
    recent_reload: &mut Reload,
    list: &mut Vec<SessionInfo>,
    now: Instant,
    mut is_open: impl FnMut(&str) -> bool,
) -> PreparedList {
    let incoming_len = list.len();
    let complete = incoming_len < opencode_kit::client::SESSION_INDEX_LIMIT;
    let mut discarded = std::mem::take(sessions);
    let prev_listed: FxHashSet<SharedStr> = if discarded.is_empty() {
        FxHashSet::default()
    } else {
        recent_page.entries.keys().cloned().collect()
    };
    if !discarded.is_empty() && !list.is_empty() {
        // Borrow IDs from `discarded` (session IDs are trusted internal keys, matching
        // `Page::entries`) so the map stays trivially droppable with zero `SharedStr` clones.
        let mut viewed: FxHashMap<&str, (&SharedStr, OptTimestamp)> =
            FxHashMap::with_capacity_and_hasher(discarded.len(), Default::default());
        for s in &discarded {
            viewed
                .entry(s.id.as_str())
                .and_modify(|(_, v)| *v = s.viewed)
                .or_insert((&s.id, s.viewed));
        }
        for info in &mut *list {
            if let Some(&(existing_id, old)) = viewed.get(info.id.as_str()) {
                info.id = existing_id.clone();
                info.viewed = info.viewed.max(old);
            }
        }
    }
    recent_page.listed(list);
    let new_oldest = recent_page.range.map(|(min, _)| min);
    recent_reload.step(Event::Listed, now);
    let track_evicted = recent_page.has_sends_or_receipts();
    let mut evicted: FxHashSet<SharedStr> = FxHashSet::default();
    let mut verify = Vec::new();
    discarded.retain_mut(|old| {
        if recent_page.entries.contains_key(old.id.as_str()) {
            return true;
        }
        let vanished = old.parent.is_none()
            && !old.is_archived()
            && prev_listed.contains(old.id.as_str())
            && (complete || new_oldest.is_some_and(|oldest| server_ms(old) >= oldest));
        if vanished {
            if !is_open(old.id.as_str()) {
                if track_evicted {
                    evicted.insert(old.id.clone());
                }
                return true;
            }
            verify.push(old.id.to_string());
        }
        list.push(std::mem::take(old));
        false
    });
    PreparedList { incoming_len, verify, evicted, track_evicted, discarded }
}

/// Retains elements of `list` whose entry in `keep` is `true`, recording dropped IDs into
/// `evicted` when `track_evicted` is `true` and appending removed rows to `discarded` when
/// provided so hosts can defer freeing them off the UI thread. Returns `true` if any unarchived
/// root was dropped.
pub fn apply_keep_mask(
    list: &mut Vec<SessionInfo>,
    keep: &[bool],
    evicted: &mut FxHashSet<SharedStr>,
    track_evicted: bool,
    mut discarded: Option<&mut Vec<SessionInfo>>,
) -> bool {
    let mut evicted_root = false;
    let mut i = 0usize;
    list.retain_mut(|s| {
        let k = keep[i];
        i += 1;
        if !k {
            evicted_root |= s.parent.is_none() && !s.is_archived();
            if track_evicted {
                evicted.insert(s.id.clone());
            }
            if let Some(out) = discarded.as_deref_mut() {
                out.push(std::mem::take(s));
            }
        }
        k
    });
    evicted_root
}

/// Drops dead session IDs from `recent_page.entries` and explicitly evicted session IDs from
/// `recent_page.{sends, receipts}` while keeping `range` intact, skipping any mutation to
/// `Tracked<Page>` when nothing needs pruning.
pub fn prune_recent_page_entries(
    recent_page: &mut Tracked<Page>,
    sessions: &Tracked<Vec<SessionInfo>>,
    evicted: &FxHashSet<SharedStr>,
) -> bool {
    let (prune_entries, prune_sends, prune_receipts) = {
        let page = Tracked::untracked(recent_page);
        let prune_entries = !page.entries.is_empty() && {
            let live: FxHashSet<&str> =
                Tracked::untracked(sessions).iter().map(|s| s.id.as_str()).collect();
            page.entries.keys().any(|id| !live.contains(id.as_str()))
        };
        let (prune_sends, prune_receipts) = page.has_evicted_sends(evicted);
        (prune_entries, prune_sends, prune_receipts)
    };
    if !prune_entries && !prune_sends && !prune_receipts {
        return false;
    }
    let live: FxHashSet<SharedStr> = if prune_entries {
        Tracked::untracked(sessions).iter().map(|s| s.id.clone()).collect()
    } else {
        FxHashSet::default()
    };
    let page = &mut **recent_page;
    if prune_entries {
        page.prune_dead_entries(&live);
    }
    page.prune_evicted_sends(evicted, prune_sends, prune_receipts);
    prune_entries
}

/// Finalizes `recent_page` and `recent_reload` after storing a merged session list. Pass
/// `Some(evicted_root)` for a 0-tab parked server to also prune dead `recent_page` entries and
/// mark the reload [`Reload::Truncated`] when a root or recent entry was dropped.
pub fn finish_listed_page(
    recent_page: &mut Tracked<Page>,
    recent_reload: &mut Reload,
    sessions: &Tracked<Vec<SessionInfo>>,
    evicted: &FxHashSet<SharedStr>,
    truncate_if_parked: Option<bool>,
    now: Instant,
) {
    if let Some(evicted_root) = truncate_if_parked {
        let dropped_recent = prune_recent_page_entries(recent_page, sessions, evicted);
        if evicted_root || dropped_recent {
            recent_reload.step(Event::Truncate, now);
        }
    } else {
        let (prune_sends, prune_receipts) =
            Tracked::untracked(recent_page).has_evicted_sends(evicted);
        if prune_sends || prune_receipts {
            recent_page.prune_evicted_sends(evicted, prune_sends, prune_receipts);
        }
    }
}

/// Retains `sessions` according to `keep`, trims slack, prunes dead/evicted `recent_page`
/// entries, and marks `recent_reload` [`Reload::Truncated`] when a 0-tab parked server drops an
/// unarchived root or recent-page entry.
pub fn commit_reclaim_prune(
    sessions: &mut Tracked<Vec<SessionInfo>>,
    recent_page: &mut Tracked<Page>,
    recent_reload: &mut Reload,
    keep: &[bool],
    parked_zero_tab: bool,
    now: Instant,
) {
    let track_evicted = Tracked::untracked(recent_page).has_sends_or_receipts();
    let mut evicted: FxHashSet<SharedStr> = FxHashSet::default();
    // Keep retain and shrink as two separate `DerefMut`s to match the exact `Tracked::version`
    // bump count of `sessions.retain(...)` followed by `shrink_sessions_vec(&mut sessions, ...)`.
    let evicted_root = apply_keep_mask(&mut **sessions, keep, &mut evicted, track_evicted, None);
    shrink_sessions_vec(&mut **sessions, parked_zero_tab);
    let dropped_recent = prune_recent_page_entries(recent_page, sessions, &evicted);
    if parked_zero_tab && (evicted_root || dropped_recent) {
        recent_reload.step(Event::Truncate, now);
    }
}

/// Stack-owned builder for the retention keep mask over `list`, allowing hosts to mark pinned
/// sessions and family seeds directly into the pre-indexed buffers without intermediate `Vec`s.
pub struct KeepMaskBuilder<'a> {
    list: &'a [SessionInfo],
    id_to_idx: HashMap<&'a str, usize>,
    protected: Vec<bool>,
    family_seeds: Vec<bool>,
    family_seed_ids: HashSet<&'a str>,
}

impl<'a> KeepMaskBuilder<'a> {
    /// Indexes `list` and protects the incoming prefix (`keep_incoming` of `incoming_len` rows,
    /// selecting the newest unarchived roots when `keep_incoming < incoming_len`).
    pub fn new(
        list: &'a [SessionInfo],
        recent_page: &Page,
        incoming_len: usize,
        keep_incoming: usize,
    ) -> Self {
        let len = list.len();
        let mut id_to_idx: HashMap<&'a str, usize> = HashMap::with_capacity(len);
        for (i, s) in list.iter().enumerate() {
            id_to_idx.entry(s.id.as_str()).or_insert(i);
        }
        let mut protected = vec![false; len];
        let family_seeds = vec![false; len];
        let family_seed_ids: HashSet<&'a str> = HashSet::new();
        let incoming_end = incoming_len.min(len);
        if keep_incoming >= incoming_end {
            protected[..incoming_end].fill(true);
        } else if keep_incoming > 0 {
            let mut incoming_roots: Vec<usize> = (0..incoming_end)
                .filter(|&i| list[i].parent.is_none() && !list[i].is_archived())
                .collect();
            if incoming_roots.len() > keep_incoming {
                incoming_roots.select_nth_unstable_by_key(keep_incoming, |&i| {
                    (Reverse(recent_page.time(&list[i])), list[i].id.as_str(), i)
                });
                incoming_roots.truncate(keep_incoming);
            }
            for i in incoming_roots {
                protected[i] = true;
            }
        }
        Self { list, id_to_idx, protected, family_seeds, family_seed_ids }
    }

    /// Protects the single row matching `id` (plus its ancestors during [`Self::finish`]).
    #[inline]
    pub fn mark_one(&mut self, id: &str) {
        if let Some(&idx) = self.id_to_idx.get(id) {
            self.protected[idx] = true;
        }
    }

    /// Protects `id` and its entire connected family (including descendants under unloaded seeds).
    #[inline]
    pub fn mark_family(&mut self, id: &'a str) {
        mark_family(
            id,
            &self.id_to_idx,
            &mut self.protected,
            &mut self.family_seeds,
            &mut self.family_seed_ids,
        );
    }

    /// Protects every not-yet-protected row in `list` satisfying `pred`.
    pub fn mark_matching(&mut self, mut pred: impl FnMut(&SessionInfo) -> bool) {
        for (i, s) in self.list.iter().enumerate() {
            if !self.protected[i] && pred(s) {
                self.protected[i] = true;
            }
        }
    }

    /// Completes retention selection: recent archived roots (`archived_limit`), cycle-safe O(N)
    /// family closure, newest `max_roots` unarchived roots, bounded unread roots (manual first),
    /// and remaining `max_sessions` capacity filled with archived roots, expanded children, and
    /// (when `!prune_orphan_subagents`) completed subagents.
    #[inline]
    pub fn finish<'b>(
        self,
        recent_page: &Page,
        policy: PrunePolicy,
        archived_limit: usize,
        is_manual_unread: impl Fn(&str) -> bool,
        expanded_parents: impl FnOnce() -> HashSet<&'b str>,
    ) -> Vec<bool> {
        let mut expanded_parents = Some(expanded_parents);
        self.finish_inner(
            recent_page,
            policy,
            archived_limit,
            &is_manual_unread,
            &mut || expanded_parents.take().map_or_else(HashSet::new, |f| f()),
        )
    }

    #[inline(never)]
    fn finish_inner<'b>(
        self,
        recent_page: &Page,
        policy: PrunePolicy,
        archived_limit: usize,
        is_manual_unread: &dyn Fn(&str) -> bool,
        expanded_parents: &mut dyn FnMut() -> HashSet<&'b str>,
    ) -> Vec<bool> {
        let Self { list, id_to_idx, mut protected, family_seeds, mut family_seed_ids } = self;
        let len = list.len();
        let parent_idx: Vec<Option<usize>> = list
            .iter()
            .map(|s| s.parent.as_deref().and_then(|p| id_to_idx.get(p).copied()))
            .collect();
        let mut archived_roots: Vec<usize> =
            (0..len).filter(|&i| list[i].parent.is_none() && list[i].is_archived()).collect();
        if archived_roots.len() > archived_limit {
            archived_roots.select_nth_unstable_by_key(archived_limit, |&i| {
                let s = &list[i];
                (Reverse(s.archived().unwrap_or(0)), Reverse(s.active_ms()), i)
            });
            archived_roots.truncate(archived_limit);
        }
        for i in archived_roots {
            protected[i] = true;
        }
        // Cycle-safe, arbitrary-depth O(N) family traversal: resolve each loaded seed up to its
        // topmost loaded ancestor (also recording any unloaded parent ID into `family_seed_ids`),
        // then memoize ancestor reachability across all nodes so descendants at any depth or under
        // an unloaded open/running/pinned parent stay 100% protected.
        let mut family_roots = vec![false; len];
        let mut walked = vec![false; len];
        for start in 0..len {
            if !family_seeds[start] {
                continue;
            }
            family_roots[start] = true;
            let mut cur = start;
            while let Some(p) = parent_idx[cur] {
                if walked[cur] {
                    break;
                }
                walked[cur] = true;
                cur = p;
            }
            family_roots[cur] = true;
            if let Some(missing_parent) = list[cur].parent.as_deref() {
                family_seed_ids.insert(missing_parent);
            }
        }
        // State codes: 0 = unknown, 1 = visiting (cycle guard), 2 = outside family, 3 = in family.
        let mut state = vec![0u8; len];
        for i in 0..len {
            if family_roots[i] || family_seed_ids.contains(list[i].id.as_str()) {
                state[i] = 3;
            }
        }
        let mut path: Vec<usize> = Vec::new();
        for start in 0..len {
            if state[start] != 0 {
                continue;
            }
            path.clear();
            let mut cur = start;
            let verdict = loop {
                if state[cur] == 3 {
                    break 3u8;
                }
                if state[cur] == 2 || state[cur] == 1 {
                    break 2u8;
                }
                if list[cur].parent.as_deref().is_some_and(|p| family_seed_ids.contains(p)) {
                    path.push(cur);
                    break 3u8;
                }
                state[cur] = 1;
                path.push(cur);
                match parent_idx[cur] {
                    Some(p) => cur = p,
                    None => break 2u8,
                }
            };
            for &node in &path {
                state[node] = verdict;
            }
        }
        for i in 0..len {
            if state[i] == 3 {
                protected[i] = true;
            }
        }
        mark_ancestors(&parent_idx, &mut protected);
        // Always preserve the newest `policy.max_roots` unarchived roots independently of pins,
        // running sessions, pending requests, or unread backlogs so protected older roots can
        // never evict fresh roots within the retention window (`250` on 0-tab parked servers).
        let mut newest_roots: Vec<usize> =
            (0..len).filter(|&i| list[i].parent.is_none() && !list[i].is_archived()).collect();
        if newest_roots.len() > policy.max_roots {
            newest_roots.select_nth_unstable_by_key(policy.max_roots, |&i| {
                (Reverse(recent_page.time(&list[i])), list[i].id.as_str(), i)
            });
            newest_roots.truncate(policy.max_roots);
        }
        for i in newest_roots {
            protected[i] = true;
        }
        // Bound unread root pinning outside `SESSION_INDEX_LIMIT` (and within `policy.max_roots` on
        // 0-tab parked servers), prioritizing manual unread marks before recency-ordered auto unread.
        let unread_cap = policy.max_roots.min(MAX_UNREAD_ROOT_PINS);
        let protected_unread = (0..len)
            .filter(|&i| {
                protected[i]
                    && list[i].parent.is_none()
                    && ((!list[i].is_archived() && list[i].unread())
                        || is_manual_unread(&list[i].id))
            })
            .count();
        let unread_budget = unread_cap.saturating_sub(protected_unread);
        if unread_budget > 0 {
            let mut unread_roots: Vec<(bool, usize)> = (0..len)
                .filter_map(|i| {
                    if protected[i] || list[i].parent.is_some() {
                        return None;
                    }
                    let manual = is_manual_unread(&list[i].id);
                    (manual || (!list[i].is_archived() && list[i].unread())).then_some((manual, i))
                })
                .collect();
            if unread_roots.len() > unread_budget {
                unread_roots.select_nth_unstable_by_key(unread_budget, |&(manual, i)| {
                    (Reverse(manual), Reverse(recent_page.time(&list[i])), list[i].id.as_str(), i)
                });
                unread_roots.truncate(unread_budget);
            }
            for (_, i) in unread_roots {
                protected[i] = true;
            }
        }
        // Fill remaining capacity with archived roots and completed children. Reclaim
        // keeps children of explicitly expanded parents even without an open tab, but
        // unlike open tabs these branches still count against the session budget.
        let protected_count = protected.iter().filter(|&&k| k).count();
        let extra_budget = policy.max_sessions.saturating_sub(protected_count);
        if extra_budget > 0 {
            let expanded = expanded_parents();
            let mut unprotected: Vec<usize> = (0..len)
                .filter(|&i| {
                    !protected[i]
                        && ((list[i].parent.is_none() && list[i].is_archived())
                            || list[i].parent.as_deref().is_some_and(|p| expanded.contains(p))
                            || (!policy.prune_orphan_subagents
                                && (list[i].parent.is_some() || list[i].is_archived())))
                })
                .collect();
            if unprotected.len() > extra_budget {
                unprotected.select_nth_unstable_by_key(extra_budget, |&i| {
                    let s = &list[i];
                    let tier: u8 = if s.parent.is_some() { 2 } else { 1 };
                    (tier, Reverse(s.active_ms()), i)
                });
                unprotected.truncate(extra_budget);
            }
            let mut added_child = false;
            for i in unprotected {
                protected[i] = true;
                added_child |= parent_idx[i].is_some();
            }
            // Re-walk ancestors when any subagent entered via `extra_budget` so a grandchild is
            // never retained without its parent (`session.deleted` cascade stays intact).
            if added_child {
                mark_ancestors(&parent_idx, &mut protected);
            }
        }
        protected
    }
}
