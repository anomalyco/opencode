//! Session deduplication, recency sorting, and top-`SESSIONS` ranking for the `@` mentions popover.

use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_search::case_fold::{LowerQuery, lower_query};

use crate::fuzzysort::rank_session_title;
use crate::wire::session_id_ok;
use crate::{Item, Kind, MentionsHost, SESSIONS};

const FLAG_OPEN_KNOWN: u8 = 1 << 0;
const FLAG_OPEN: u8 = 1 << 1;
const FLAG_UPDATED: u8 = 1 << 2;
const FLAG_OPEN_MASK: u8 = FLAG_OPEN_KNOWN | FLAG_OPEN;

/// Compares `a` and `b` by UTF-16 code units, using direct byte comparison when both are ASCII.
#[inline]
fn cmp_utf16(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        a.as_bytes().cmp(b.as_bytes())
    } else {
        a.encode_utf16().cmp(b.encode_utf16())
    }
}

/// Loaded root sessions and `extra` server matches satisfying `keep`, newest metadata winning.
/// `keep` must depend only on `s.id` so every record for a given ID is filtered identically.
fn dedup_roots_map<'a>(
    sessions: &'a [SessionInfo],
    extra: &'a [SessionInfo],
    keep: impl Fn(&'a SessionInfo) -> bool,
) -> HashMap<&'a str, &'a SessionInfo> {
    let cap = sessions.iter().filter(|s| s.parent.is_none()).count().saturating_add(extra.len());
    let mut by_id: HashMap<&'a str, &'a SessionInfo> = HashMap::with_capacity(cap);
    for s in sessions.iter().filter(|s| s.parent.is_none()).chain(extra) {
        if !keep(s) {
            continue;
        }
        match by_id.entry(s.id.as_str()) {
            Entry::Vacant(slot) => {
                slot.insert(s);
            }
            Entry::Occupied(mut slot) => {
                if s.updated >= slot.get().updated {
                    slot.insert(s);
                }
            }
        }
    }
    by_id
}

/// Loaded root sessions and `extra` server matches, newest metadata winning, newest first.
pub fn merged_roots<'a>(sessions: &'a [SessionInfo], extra: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
    let mut all: Vec<&'a SessionInfo> = dedup_roots_map(sessions, extra, |_| true).into_values().collect();
    // Newest idle activity first, then by id, a code unit at a time.
    all.sort_unstable_by(|a, b| {
        b.active_ms()
            .cmp(&a.active_ms())
            .then_with(|| cmp_utf16(a.id.as_str(), b.id.as_str()))
    });
    all
}

/// Sessions a mention can name: loaded roots and what the server found, newest first by
/// clamped recency (`MentionsHost::session_active_ms`), not the open one.
pub fn mention_sessions(host: &dyn MentionsHost) -> Vec<&SessionInfo> {
    let current = host.active_session_id();
    let server = host.server_key();
    let found = host.mentions().found_sessions_matching(&server, |a, b| host.same_peer_key(a, b));
    // Skip `merged_roots`'s raw-recency pre-sort: `host.session_active_ms` can differ from
    // `SessionInfo::active_ms`, and `session_id_ok` guarantees ASCII IDs whose byte order matches
    // UTF-16 code-unit order. Evaluate `session_active_ms` once per unique root rather than inside
    // the `O(S log S)` comparator.
    let by_id = dedup_roots_map(host.sessions(), found, |s| Some(s.id.as_str()) != current && session_id_ok(&s.id));
    let mut all: Vec<(i64, &SessionInfo)> = Vec::with_capacity(by_id.len());
    for s in by_id.into_values() {
        all.push((host.session_active_ms(s), s));
    }
    all.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.as_str().cmp(b.1.id.as_str())));
    all.into_iter().map(|(_, s)| s).collect()
}

/// Deduplicated index over `host.sessions()` roots, retaining zero cloned strings and lazily
/// caching `is_session_tab_open` and `session_active_ms` only for rows that survive filtering and
/// top-`SESSIONS` tier pruning.
///
/// Server-found search matches (`found`) are merged at query time without rebuilding this index,
/// and route or directory changes reuse it directly.
pub(super) struct BaseSessions {
    server: ServerKey,
    len: usize,
    stamp: (u64, u64),
    tabs: (u64, usize),
    has_open_cache: bool,
    /// Indices into `host.sessions()` for unique root sessions with `session_id_ok(&s.id)`.
    indices: Vec<usize>,
    /// Cached `host.session_active_ms` when the corresponding `FLAG_UPDATED` bit is set.
    updated: Vec<i64>,
    /// Per-row lazy-cache bitflags (`FLAG_*`).
    flags: Vec<u8>,
}

impl BaseSessions {
    pub(super) fn matches_server(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        same_peer(&self.server, server)
    }

    pub(super) fn sync<'a>(
        slot: &'a mut Option<Self>,
        server: &ServerKey,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
        sessions: &[SessionInfo],
        stamp: (u64, u64),
        tabs: (u64, usize),
    ) -> &'a mut Self {
        let valid = slot
            .as_ref()
            .is_some_and(|b| same_peer(&b.server, server) && b.len == sessions.len() && b.stamp == stamp);
        if !valid {
            *slot = None;
        }
        let base = slot.get_or_insert_with(|| Self::build(server.clone(), sessions, stamp, tabs));
        if base.tabs != tabs {
            if base.has_open_cache {
                for flag in &mut base.flags {
                    *flag &= !FLAG_OPEN_MASK;
                }
                base.has_open_cache = false;
            }
            base.tabs = tabs;
        }
        base
    }

    fn build(server: ServerKey, sessions: &[SessionInfo], stamp: (u64, u64), tabs: (u64, usize)) -> Self {
        let cap = sessions.iter().filter(|s| s.parent.is_none()).count();
        let mut by_id: HashMap<&str, (usize, i64)> = HashMap::with_capacity(cap);
        let mut indices: Vec<usize> = Vec::with_capacity(cap);
        for (idx, s) in sessions.iter().enumerate() {
            if s.parent.is_none() && session_id_ok(&s.id) {
                match by_id.entry(s.id.as_str()) {
                    Entry::Vacant(slot) => {
                        slot.insert((indices.len(), s.updated));
                        indices.push(idx);
                    }
                    Entry::Occupied(mut slot) => {
                        let (pos, prev_updated) = slot.get_mut();
                        if s.updated >= *prev_updated {
                            *prev_updated = s.updated;
                            indices[*pos] = idx;
                        }
                    }
                }
            }
        }
        let n = indices.len();
        Self {
            server,
            len: sessions.len(),
            stamp,
            tabs,
            has_open_cache: false,
            indices,
            updated: vec![0; n],
            flags: vec![0; n],
        }
    }

    pub(super) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        crate::bytes::server_key_bytes(&self.server, seen_bytes)
            .saturating_add(self.indices.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.updated.capacity().saturating_mul(size_of::<i64>()))
            .saturating_add(self.flags.capacity())
    }
}

/// Maps a session ID to a single `(word, mask)` probe in a 2048-bit stack filter used strictly as
/// a false-negative-free pre-check before probing the SipHash `HashMap` of server-found rows.
#[inline]
fn id_bloom(id: &str) -> (usize, u64) {
    let bytes = id.as_bytes();
    let len = bytes.len();
    let last = u32::from(bytes.get(len.wrapping_sub(1)).copied().unwrap_or(0));
    let prev = u32::from(bytes.get(len.wrapping_sub(2)).copied().unwrap_or(0));
    let prev2 = u32::from(bytes.get(len.wrapping_sub(3)).copied().unwrap_or(0));
    let h = last.wrapping_mul(0x9e37_79b1) ^ prev.wrapping_mul(0x85eb_ca77) ^ prev2.wrapping_mul(0xc2b2_ae3d);
    let h = h ^ (h >> 16);
    let word = (h & 31) as usize;
    let b0 = (h >> 5) & 63;
    let b1 = (h >> 11) & 63;
    (word, (1u64 << b0) | (1u64 << b1))
}

#[derive(Clone, Copy)]
struct Candidate<'a> {
    session: &'a SessionInfo,
    local: bool,
    rank: u8,
    open: bool,
    updated: i64,
}

#[inline]
fn cmp_candidate(a: &Candidate<'_>, b: &Candidate<'_>) -> Ordering {
    b.local
        .cmp(&a.local)
        .then(a.rank.cmp(&b.rank))
        .then(b.open.cmp(&a.open))
        .then(b.updated.cmp(&a.updated))
        .then_with(|| a.session.id.as_str().cmp(b.session.id.as_str()))
}

/// Fixed-capacity sorted top-`SESSIONS` accumulator on the stack (zero heap allocation).
struct TopSessions<'a> {
    buf: [Option<Candidate<'a>>; SESSIONS],
    len: usize,
}

impl<'a> TopSessions<'a> {
    fn new() -> Self {
        Self { buf: [None; SESSIONS], len: 0 }
    }

    #[inline]
    fn is_full(&self) -> bool {
        self.len >= SESSIONS
    }

    #[inline]
    fn worst(&self) -> Option<Candidate<'a>> {
        if self.len == SESSIONS { self.buf.last().copied().flatten() } else { None }
    }

    fn insert(&mut self, cand: Candidate<'a>) {
        if self.len == SESSIONS {
            let Some(last) = self.buf.last_mut() else { return };
            if let Some(worst) = *last
                && cmp_candidate(&cand, &worst) != Ordering::Less
            {
                return;
            }
            *last = Some(cand);
        } else {
            self.buf[self.len] = Some(cand);
            self.len += 1;
        }
        let mut i = self.len - 1;
        while i > 0 {
            if let (Some(prev), Some(curr)) = (self.buf[i - 1], self.buf[i])
                && cmp_candidate(&curr, &prev) == Ordering::Less
            {
                self.buf.swap(i - 1, i);
                i -= 1;
            } else {
                break;
            }
        }
    }

    fn into_items(self, host: &dyn MentionsHost, untitled: &str) -> Vec<Item> {
        let mut out = Vec::with_capacity(self.len);
        for cand in self.buf.into_iter().take(self.len).flatten() {
            let s = cand.session;
            let title: &str = if s.title.is_empty() { untitled } else { &s.title };
            out.push(Item {
                key: ["session:", s.id.as_str()].concat(),
                kind: Kind::Session,
                content: ["@", title].concat(),
                label: title.to_owned(),
                description: rune::text::collapse_whitespace_owned(host.project_label(s)),
                recent: false,
            });
        }
        out
    }
}

struct Ranker<'a> {
    empty: bool,
    exact_id: Option<&'a str>,
    query_lower: &'a str,
    query_ascii: bool,
    longest_word: Option<LowerQuery<'a>>,
    untitled: &'a str,
    untitled_rank: Option<Option<u8>>,
}

impl<'a> Ranker<'a> {
    #[inline]
    fn rank(&mut self, s: &SessionInfo) -> Option<u8> {
        if self.empty || self.exact_id == Some(s.id.as_str()) {
            return Some(0);
        }
        if s.title.is_empty() {
            if let Some(cached) = self.untitled_rank {
                return cached;
            }
            let r = self.rank_str(self.untitled);
            self.untitled_rank = Some(r);
            return r;
        }
        self.rank_str(&s.title)
    }

    #[inline]
    fn rank_str(&self, title: &str) -> Option<u8> {
        let title_ascii = title.is_ascii();
        if !self.query_ascii && title_ascii {
            return None;
        }
        // Reject non-matching Unicode pairs without entering `rank_session_title`'s 4-alloc path.
        if !(self.query_ascii && title_ascii)
            && let Some(filter) = &self.longest_word
            && !filter.matches(title)
        {
            return None;
        }
        rank_session_title(title, self.query_lower)
    }
}

#[inline]
fn consider<'a>(
    top: &mut TopSessions<'a>,
    host: &dyn MentionsHost,
    s: &'a SessionInfo,
    local: bool,
    rank: u8,
    cache: Option<(&mut u8, &mut i64, &mut bool)>,
) {
    let tier = top.worst().map(|w| (w.open, w.local.cmp(&local).then(rank.cmp(&w.rank))));
    if let Some((_, Ordering::Greater)) = tier {
        return;
    }
    let (open, updated) = match cache {
        Some((flags, cached_updated, has_open_cache)) => {
            let open = if *flags & FLAG_OPEN_KNOWN != 0 {
                *flags & FLAG_OPEN != 0
            } else {
                let is_open = host.is_session_tab_open(&s.id);
                if is_open {
                    *flags |= FLAG_OPEN_KNOWN | FLAG_OPEN;
                } else {
                    *flags |= FLAG_OPEN_KNOWN;
                }
                *has_open_cache = true;
                is_open
            };
            if let Some((worst_open, t)) = tier
                && t.then(worst_open.cmp(&open)) == Ordering::Greater
            {
                return;
            }
            let updated = if *flags & FLAG_UPDATED != 0 {
                *cached_updated
            } else {
                let ms = host.session_active_ms(s);
                *cached_updated = ms;
                *flags |= FLAG_UPDATED;
                ms
            };
            (open, updated)
        }
        None => {
            let open = host.is_session_tab_open(&s.id);
            if let Some((worst_open, t)) = tier
                && t.then(worst_open.cmp(&open)) == Ordering::Greater
            {
                return;
            }
            (open, host.session_active_ms(s))
        }
    };
    top.insert(Candidate { session: s, local, rank, open, updated });
}

/// `searchSessions`: not the open session; a bare `@` offers this project's, a query any whose
/// title words it starts (or whose id matches an exact session-ID query); this project's first,
/// then the closer match, those in a tab, the newest; at most 5.
pub(super) fn search_sessions<'a>(
    host: &dyn MentionsHost,
    base: &mut BaseSessions,
    host_sessions: &'a [SessionInfo],
    found: &'a [SessionInfo],
    route: Option<&str>,
    directory: &str,
    query: &str,
) -> Vec<Item> {
    let project = host.project_id_at(directory);
    let is_local = |s: &SessionInfo| {
        project.as_deref().is_none_or(|id| id == s.project.as_str()) || s.directory.as_str() == directory
    };
    let untitled = opencode_i18n::t!("rune.session.untitled");
    let query_lower_cow = lower_query(query);
    let query_lower: &str = query_lower_cow.as_ref();
    let mut ranker = Ranker {
        empty: query.is_empty(),
        exact_id: crate::parse_session_id_word(query),
        query_lower,
        query_ascii: query_lower.is_ascii(),
        longest_word: (!query.is_empty())
            .then(|| query_lower.split(' ').max_by_key(|w| w.len()).filter(|w| !w.is_empty()).map(LowerQuery::new))
            .flatten(),
        untitled,
        untitled_rank: None,
    };
    let mut found_bloom = [0u64; 32];
    let mut found_map: HashMap<&'a str, (&'a SessionInfo, bool)> = if found.is_empty() {
        HashMap::new()
    } else {
        let mut map: HashMap<&'a str, (&'a SessionInfo, bool)> = HashMap::with_capacity(found.len());
        for f in found {
            if Some(f.id.as_str()) == route || !session_id_ok(&f.id) {
                continue;
            }
            match map.entry(f.id.as_str()) {
                Entry::Vacant(slot) => {
                    let (w, m) = id_bloom(f.id.as_str());
                    found_bloom[w] |= m;
                    slot.insert((f, false));
                }
                Entry::Occupied(mut slot) => {
                    if f.updated >= slot.get().0.updated {
                        slot.get_mut().0 = f;
                    }
                }
            }
        }
        map
    };
    let mut top = TopSessions::new();
    let BaseSessions { indices, updated, flags, has_open_cache, .. } = base;
    let has_found = !found_map.is_empty();
    // Pass 1: local sessions only, while marking any `found` entry older than a loaded root
    // (regardless of locality) so Pass 2 never visits a stale duplicate.
    for pos in 0..indices.len() {
        let Some(s) = host_sessions.get(indices[pos]) else { continue };
        if Some(s.id.as_str()) == route {
            continue;
        }
        if has_found {
            let (w, m) = id_bloom(s.id.as_str());
            if (found_bloom[w] & m) == m
                && let Some((f, superseded)) = found_map.get_mut(s.id.as_str())
            {
                if f.updated >= s.updated {
                    continue;
                }
                *superseded = true;
            }
        }
        if !is_local(s) {
            continue;
        }
        if let Some(rank) = ranker.rank(s) {
            consider(&mut top, host, s, true, rank, Some((&mut flags[pos], &mut updated[pos], has_open_cache)));
        }
    }
    if has_found {
        for &(f, superseded) in found_map.values() {
            if superseded || !is_local(f) {
                continue;
            }
            if let Some(rank) = ranker.rank(f) {
                consider(&mut top, host, f, true, rank, None);
            }
        }
    }
    // A bare `@` offers only this project's sessions; a full local top-`SESSIONS` strictly beats
    // every non-local session regardless of rank, open status, or recency.
    if ranker.empty || top.is_full() {
        return top.into_items(host, untitled);
    }
    // Pass 2: non-local sessions when fewer than `SESSIONS` local rows matched.
    for pos in 0..indices.len() {
        let Some(s) = host_sessions.get(indices[pos]) else { continue };
        if Some(s.id.as_str()) == route || is_local(s) {
            continue;
        }
        if has_found {
            let (w, m) = id_bloom(s.id.as_str());
            if (found_bloom[w] & m) == m
                && let Some((f, superseded)) = found_map.get(s.id.as_str())
                && !*superseded
                && f.updated >= s.updated
            {
                continue;
            }
        }
        if let Some(rank) = ranker.rank(s) {
            consider(&mut top, host, s, false, rank, Some((&mut flags[pos], &mut updated[pos], has_open_cache)));
        }
    }
    if has_found {
        for &(f, superseded) in found_map.values() {
            if superseded || is_local(f) {
                continue;
            }
            if let Some(rank) = ranker.rank(f) {
                consider(&mut top, host, f, false, rank, None);
            }
        }
    }
    top.into_items(host, untitled)
}

/// Top-`SESSIONS` local root sessions for an empty `@` query on `wasm32` before
/// `mentions_search` loads, avoiding `BaseSessions`, `Ranker`, `case_fold`, and `fuzzysort`.
#[cfg(target_arch = "wasm32")]
pub(super) fn empty_sessions(
    host: &dyn MentionsHost,
    host_sessions: &[SessionInfo],
    found: &[SessionInfo],
    route: Option<&str>,
    directory: &str,
) -> Vec<Item> {
    let project = host.project_id_at(directory);
    let is_local = |s: &SessionInfo| {
        project.as_deref().is_none_or(|id| id == s.project.as_str()) || s.directory.as_str() == directory
    };
    let untitled = opencode_i18n::t!("rune.session.untitled");
    let mut top = TopSessions::new();
    for s in dedup_roots_map(host_sessions, found, |s| Some(s.id.as_str()) != route && session_id_ok(&s.id)).into_values() {
        if is_local(s) {
            consider(&mut top, host, s, true, 0, None);
        }
    }
    top.into_items(host, untitled)
}
