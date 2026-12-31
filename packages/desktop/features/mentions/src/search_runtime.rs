//! Drive mention searches and apply the replies from the active server.

use std::cell::Cell;

use opencode_kit::async_task::AsyncLatest;
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use opencode_search::case_fold::LowerQuery;
use opencode_search::query::percent_encode;
use rune::{Tx, WakeKey, Waker};

use crate::list::upsert_sessions;
use crate::{Mentions, MentionsHost, search, wire};

/// Unique even ASCII `WakeKey` (`b"mntn_srb"`, LSB `0`) for `@` mention search debounce and timeout wakes.
const MENTIONS_SEARCH_WAKE_KEY: WakeKey = WakeKey::new(0x6d6e_746e_5f73_7262);

/// Explicit gate tracking whether an [`AsyncLatest`] slot may still be running or holding an
/// untaken reply so idle polls skip `Mutex` locks without dropping completions.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FetchGate {
    #[default]
    Idle,
    InFlight,
}

enum FetchGateEvent {
    Armed,
    Settled,
    Cancelled,
}

fn step_fetch_gate(state: &mut FetchGate, event: FetchGateEvent) {
    *state = match event {
        FetchGateEvent::Armed => FetchGate::InFlight,
        FetchGateEvent::Settled | FetchGateEvent::Cancelled => FetchGate::Idle,
    };
}

/// [`AsyncLatest`] paired with a UI-thread [`FetchGate`] so idle checks and polls avoid locking
/// the inner slot mutex when no request is in flight or waiting to be taken.
pub(crate) struct FetchSlot<T: Send + 'static> {
    latest: AsyncLatest<T>,
    gate: Cell<FetchGate>,
    /// Earliest deadline currently armed on the window clock (`Cell` avoids adding fields to `Mentions`).
    armed_wake: Cell<Option<f64>>,
}

impl<T: Send + 'static> Default for FetchSlot<T> {
    fn default() -> Self {
        Self {
            latest: AsyncLatest::default(),
            gate: Cell::new(FetchGate::Idle),
            armed_wake: Cell::new(None),
        }
    }
}

impl<T: Send + 'static> FetchSlot<T> {
    fn step(&self, event: FetchGateEvent) {
        let mut gate = self.gate.get();
        step_fetch_gate(&mut gate, event);
        self.gate.set(gate);
    }

    pub(crate) fn has_wake(&self) -> bool {
        self.armed_wake.get().is_some()
    }

    pub(crate) fn disarm_wake(&self, key: WakeKey, tx: &mut Tx) {
        if self.armed_wake.take().is_some() {
            tx.cancel_wake(key);
        }
    }

    pub(crate) fn sync_wake(&self, key: WakeKey, due: Option<f64>, tx: &mut Tx) {
        let clock = tx.clock();
        if clock.is_finite()
            && let Some(at) = due.filter(|d| d.is_finite())
        {
            if self.armed_wake.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
                return;
            }
            self.armed_wake.set(Some(at));
            tx.wake_at_key(key, at);
            return;
        }
        self.disarm_wake(key, tx);
    }

    pub(crate) fn set_waker(&self, waker: Waker) {
        self.latest.set_waker(waker);
    }

    /// True when a request was started and has neither been cancelled nor observed settled and
    /// drained via [`Self::take`]. Zero locks.
    pub(crate) fn is_armed(&self) -> bool {
        self.gate.get() == FetchGate::InFlight
    }

    /// True when the underlying [`AsyncLatest`] is still waiting or running; returns `false`
    /// without locking when [`Self::is_armed`] is `false`.
    pub(crate) fn is_pending(&self) -> bool {
        self.is_armed() && self.latest.is_pending()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn request<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        self.step(FetchGateEvent::Armed);
        self.latest.request(input, work);
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn request<K, F, Fut>(&self, input: K, work: F)
    where
        K: Send + 'static,
        F: FnOnce(K) -> Fut + 'static,
        Fut: Future<Output = T> + 'static,
    {
        self.step(FetchGateEvent::Armed);
        self.latest.request(input, work);
    }

    pub(crate) fn cancel(&self) {
        if self.is_armed() {
            self.latest.cancel();
            self.step(FetchGateEvent::Cancelled);
        }
    }

    pub(crate) fn take(&self) -> Option<T> {
        if !self.is_armed() {
            return None;
        }
        if let Some(value) = self.latest.take() {
            self.step(FetchGateEvent::Settled);
            return Some(value);
        }
        if !self.latest.is_pending() {
            // Re-check `take()` after `!is_pending()` so a worker landing between the two locks
            // is never left unconsumed while the gate flips back to `Idle`.
            let value = self.latest.take();
            self.step(FetchGateEvent::Settled);
            return value;
        }
        None
    }
}

/// The open list's searches follow its query (`context.changed`, `context.closed`), and the
/// directory's catalog is read once it opens.
pub fn sync_search(host: &mut dyn MentionsHost, tx: &mut Tx) {
    let Some(query) = host.mention_query().map(str::to_owned) else {
        let m = host.mentions();
        if matches!(m.search, search::Search::Closed)
            && !m.files_fetch.is_pending()
            && !m.sessions_fetch.is_pending()
            && m.search_server.is_none()
            && m.search_directory.is_none()
        {
            m.files_fetch.disarm_wake(MENTIONS_SEARCH_WAKE_KEY, tx);
            return;
        }
        let m = host.mentions_mut();
        m.close_search();
        m.files_fetch.disarm_wake(MENTIONS_SEARCH_WAKE_KEY, tx);
        return;
    };
    let now = tx.clock();
    let live = host.is_live();
    let server_key = host.server_key();
    let directory = host.active_directory();
    let (same_scope, just_opened, root) = {
        let m = host.mentions();
        let same_scope = m.search_server.as_ref().is_some_and(|s| host.same_peer_key(s, &server_key))
            && m.search_directory.as_deref() == Some(directory.as_str());
        let just_opened = matches!(m.search, search::Search::Closed) || !same_scope;
        let root = if live {
            let refs = m.references_for_matching(&server_key, &directory, |a, b| host.same_peer_key(a, b));
            crate::nested_reference(&query, refs).map_or(
                search::FileRoot::Workspace,
                |(r, _)| search::FileRoot::reference(r.name.clone(), r.path.clone()),
            )
        } else {
            search::FileRoot::Workspace
        };
        (same_scope, just_opened, root)
    };
    let files = live && !(matches!(root, search::FileRoot::Workspace) && host.catalog_stamp().is_some_and(|c| c.subagents));
    let effects = {
        let m = host.mentions_mut();
        if !same_scope {
            m.close_search();
            m.search_server = Some(server_key.clone());
            m.search_directory = Some(directory.clone());
        }
        search::step(
            &mut m.seq,
            &mut m.search,
            search::Event::Changed { query: &query, root, files, sessions: live, literal: false, now },
        )
    };
    run_search(host, &mut effects.into_iter(), tx);
    let Some(server) = host.live_server() else { return };
    // Only retry a `Catalog::Failed` read for the same directory when the `@` popover just opened,
    // never on every keystroke while it stays open. Check all matching peer aliases so equivalent
    // peers share one catalog entry instead of retaining stale independently keyed copies.
    let (skip_catalog, target_key, stale_aliases) = {
        let m = host.mentions();
        let mut skip = false;
        let mut peers: Vec<&ServerKey> = Vec::new();
        for (k, s) in &m.by_server {
            if !host.same_peer_key(k, &server_key) {
                continue;
            }
            peers.push(k);
            match &s.catalog {
                search::Catalog::Reading { directory: d, .. } | search::Catalog::Read { directory: d } if d == &directory => {
                    skip = true;
                    break;
                }
                search::Catalog::Failed { directory: d } if d == &directory && !just_opened => {
                    skip = true;
                    break;
                }
                _ => {}
            }
        }
        if skip {
            (true, server_key.clone(), Vec::new())
        } else {
            let target = peers
                .iter()
                .copied()
                .find(|k| **k == server_key)
                .or_else(|| peers.iter().copied().min())
                .cloned()
                .unwrap_or_else(|| server_key.clone());
            let aliases: Vec<ServerKey> = peers.into_iter().filter(|k| **k != target).cloned().collect();
            (false, target, aliases)
        }
    };
    if skip_catalog {
        return;
    }
    let m = host.mentions_mut();
    for alias in &stale_aliases {
        if let Some(entry) = m.by_server.get_mut(alias) {
            search::step_catalog(&mut m.seq, &mut entry.catalog, search::CatalogEvent::Invalidated { directory: Some(&directory) });
        }
    }
    for (k, entry) in &mut m.by_server {
        if *k != target_key && matches!(entry.catalog, search::Catalog::Reading { .. }) {
            search::step_catalog(&mut m.seq, &mut entry.catalog, search::CatalogEvent::Invalidated { directory: None });
        }
    }
    let entry = m.by_server.entry(target_key.clone()).or_default();
    let Some((attempt, dir)) = search::step_catalog(&mut m.seq, &mut entry.catalog, search::CatalogEvent::Wanted { directory: &directory, opened: just_opened }) else {
        return;
    };
    m.catalog_server = Some(target_key.clone());
    // `/api/skill` answers 503 until the server's plugins load, which `get_ready` waits out.
    // Older servers lack `/api/reference` (HTTP 404); treat 404 as an empty list instead of a
    // failed catalog load.
    m.catalog_fetch.request(dir, move |directory| async move {
        let at = format!("location%5Bdirectory%5D={}", percent_encode(&directory));
        let agents = server
            .get_json_with(&format!("/api/agent?{at}"), wire::parse_subagents_bytes)
            .await
            .ok();
        let skills = server
            .get_ready_json_with(&format!("/api/skill?{at}"), wire::parse_skills_bytes)
            .await
            .ok();
        let references = match server
            .get_json_with(&format!("/api/reference?{at}"), wire::parse_references_bytes)
            .await
        {
            Ok(list) => Some(list),
            Err(e) if e.status() == Some(404) => Some(Vec::new()),
            Err(_) => None,
        };
        (target_key, directory, attempt, agents, skills, references)
    });
}

/// Parses a direct session-ID query word (`ses_...`, `session:ses_...`, or `@session:ses_...`),
/// matching `packages/util/src/session-mention.ts::parseSessionID` (including `session:` after
/// `trigger()` strips the leading `@`) and rejecting whitespace/path chars.
pub(crate) fn parse_session_id_word(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("@session:").or_else(|| trimmed.strip_prefix("session:")) {
        return rest
            .strip_prefix("ses_")
            .filter(|s| s.len() == 26 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(|_| rest);
    }
    if trimmed.len() > 20
        && trimmed.starts_with("ses_")
        && !trimmed.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return Some(trimmed);
    }
    None
}

#[inline(never)]
fn run_search(host: &mut dyn MentionsHost, effects: &mut dyn Iterator<Item = search::Effect>, tx: &mut Tx) {
    let Some(server) = host.live_server() else {
        let (mut drop_files, mut drop_sessions) = (false, false);
        for effect in effects {
            match effect {
                search::Effect::WakeAt(_) => {}
                search::Effect::SearchFiles { .. } => drop_files = true,
                search::Effect::SearchSessions { .. } => drop_sessions = true,
            }
        }
        if drop_files || drop_sessions {
            let m = host.mentions_mut();
            if drop_files { m.files_fetch.cancel(); }
            if drop_sessions { m.sessions_fetch.cancel(); }
            search::step(&mut m.seq, &mut m.search, search::Event::Cancelled { files: drop_files, sessions: drop_sessions });
            m.files_fetch.sync_wake(MENTIONS_SEARCH_WAKE_KEY, m.search.next_due(), tx);
        } else {
            let m = host.mentions();
            m.files_fetch.sync_wake(MENTIONS_SEARCH_WAKE_KEY, m.search.next_due(), tx);
        }
        return;
    };
    let server_key = host.server_key();
    let directory = host.active_directory();
    for effect in effects {
        match effect {
            search::Effect::WakeAt(_) => {}
            search::Effect::SearchFiles { attempt, query, root } => {
                let (server, server_key, directory) = (server.clone(), server_key.clone(), directory.clone());
                match root {
                    search::FileRoot::Reference(r) => {
                        let sub = query
                            .strip_prefix(&r.alias)
                            .and_then(|rest| rest.strip_prefix('/'))
                            .unwrap_or(&query)
                            .to_owned();
                        host.mentions_mut().files_fetch.request(sub, move |sub| async move {
                            let found = list_reference_entries(&server, &directory, &r.path, &sub).await;
                            (server_key, directory, attempt, found)
                        });
                    }
                    search::FileRoot::Workspace => {
                        host.mentions_mut().files_fetch.request(query, move |query| async move {
                            let found = opencode_kit::servers::fs::find_paths(&server, &directory, &query, false, None).await.ok();
                            (server_key, directory, attempt, found)
                        });
                    }
                }
            }
            search::Effect::SearchSessions { attempt, word } => {
                let (server, server_key, directory) = (server.clone(), server_key.clone(), directory.clone());
                // Preserve original case from the active query because generated session IDs use
                // base62 suffixes (`packages/schema/src/identifier.ts`), while `search::word`
                // lowercases the search term (`mentionSearchWord`).
                let exact_id = host
                    .mention_query()
                    .and_then(|q| q.split(' ').next())
                    .and_then(parse_session_id_word)
                    .or_else(|| parse_session_id_word(&word))
                    .map(str::to_owned);
                host.mentions_mut().sessions_fetch.request(word, move |word| async move {
                    let path = format!("/api/session?parentID=null&archived=false&limit=50&search={}", percent_encode(&word));
                    let mut listed = server.fetch_sessions(&path).await.ok();
                    // Match `createServerSessionEntries` exact-ID lookup (`packages/app/src/composer/model.ts:212-233`).
                    let exact = match exact_id.as_deref() {
                        Some(id) => server.fetch_session(id).await.ok().filter(|s| !s.id.is_empty() && !s.is_archived()),
                        None => None,
                    };
                    if let Some(session) = exact {
                        listed.get_or_insert_with(Vec::new).push(session);
                    }
                    (server_key, directory, attempt, listed)
                });
            }
        }
    }
    let m = host.mentions();
    m.files_fetch.sync_wake(MENTIONS_SEARCH_WAKE_KEY, m.search.next_due(), tx);
}

/// Takes in what the searches answered and the timers that came due; the open list's rows
/// land with this frame, without fading in or sliding.
pub fn poll(host: &mut dyn MentionsHost, tx: &mut Tx) -> bool {
    // Fast-return with zero mutex locks, clock reads, or `ServerKey` `Arc` clones when no search
    // is open, every fetch slot is idle, the fixture path index is not building, and no live `@`
    // query needs a deferred catalog read.
    let (search_open, any_fetch, fixture_building, has_wake) = {
        let m = host.mentions();
        (
            !matches!(m.search, search::Search::Closed),
            m.catalog_fetch.is_armed() || m.files_fetch.is_armed() || m.sessions_fetch.is_armed(),
            m.fixture_paths.borrow().is_building(),
            m.files_fetch.has_wake(),
        )
    };
    if !search_open
        && !any_fetch
        && !fixture_building
        && (host.mention_query().is_none() || !host.is_live())
    {
        if has_wake {
            host.mentions().files_fetch.disarm_wake(MENTIONS_SEARCH_WAKE_KEY, tx);
        }
        return false;
    }
    let now = tx.clock();
    // What arrived is taken without writing, and the mentions are written only when something did
    // or the search came due.
    let (catalog, files, sessions, due, indexed) = {
        let m = host.mentions();
        (
            m.catalog_fetch.take(),
            m.files_fetch.take(),
            m.sessions_fetch.take(),
            search_open && m.search.next_due().is_some_and(|due| now + 1e-9 >= due),
            fixture_building && m.fixture_paths.borrow_mut().poll(),
        )
    };
    if catalog.is_none() && files.is_none() && sessions.is_none() && !due {
        if indexed {
            host.mentions_mut().invalidate_cache();
        }
        let live = host.is_live();
        if !search_open && !live {
            if has_wake {
                host.mentions().files_fetch.disarm_wake(MENTIONS_SEARCH_WAKE_KEY, tx);
            }
            return indexed;
        }
        let has_query = host.mention_query().is_some();
        if !search_open && !has_query {
            if has_wake {
                host.mentions().files_fetch.disarm_wake(MENTIONS_SEARCH_WAKE_KEY, tx);
            }
            return indexed;
        }
        let active_server = host.server_key();
        let active_directory = host.active_directory();
        let scope_stale = search_open && {
            let m = host.mentions();
            !m.search_server.as_ref().is_some_and(|s| host.same_peer_key(s, &active_server))
                || m.search_directory.as_deref() != Some(active_directory.as_str())
        };
        let need_catalog = live
            && has_query
            && host.mentions().catalog_needs_read(&active_server, &active_directory, |a, b| host.same_peer_key(a, b))
            && host.live_server().is_some();
        if scope_stale || need_catalog {
            sync_search(host, tx);
            return true;
        }
        let m = host.mentions();
        m.files_fetch.sync_wake(MENTIONS_SEARCH_WAKE_KEY, m.search.next_due(), tx);
        return indexed;
    }
    let live = host.is_live();
    let active_server = host.server_key();
    let has_query = host.mention_query().is_some();
    let active_directory = host.active_directory();
    let (search_scope_matches, catalog_is_active, catalog_matches_search, files_match, sessions_match) = {
        let m = host.mentions();
        let search_scope_matches = m
            .search_server
            .as_ref()
            .is_some_and(|s| host.same_peer_key(s, &active_server))
            && m.search_directory.as_deref() == Some(active_directory.as_str());
        let catalog_is_active = catalog.as_ref().is_some_and(|(srv, ..)| host.same_peer_key(srv, &active_server));
        let catalog_matches_search = catalog_is_active
            && search_scope_matches
            && catalog.as_ref().is_some_and(|(srv, dir, ..)| {
                m.search_server.as_ref().is_some_and(|s| host.same_peer_key(s, srv))
                    && m.search_directory.as_deref() == Some(dir.as_str())
            });
        let matches_search = |srv: &ServerKey, dir: &str| {
            search_scope_matches
                && m.search_server.as_ref().is_some_and(|s| host.same_peer_key(s, srv))
                && host.same_peer_key(srv, &active_server)
                && m.search_directory.as_deref() == Some(dir)
                && dir == active_directory
        };
        let files_match = files.as_ref().is_some_and(|(srv, dir, ..)| matches_search(srv, dir));
        let sessions_match = sessions.as_ref().is_some_and(|(srv, dir, ..)| matches_search(srv, dir));
        (search_scope_matches, catalog_is_active, catalog_matches_search, files_match, sessions_match)
    };
    let needs_close = search_open && !search_scope_matches;
    if catalog.is_none() && !files_match && !sessions_match && !due && !needs_close {
        if indexed {
            host.mentions_mut().invalidate_cache();
        }
        let m = host.mentions();
        m.files_fetch.sync_wake(MENTIONS_SEARCH_WAKE_KEY, m.search.next_due(), tx);
        return indexed;
    }
    let catalog_aliases: Vec<ServerKey> = catalog.as_ref().map_or_else(Vec::new, |(srv, ..)| {
        host.mentions()
            .by_server
            .keys()
            .filter(|k| **k != *srv && host.same_peer_key(k, srv))
            .cloned()
            .collect()
    });
    let sessions_target = sessions_match.then(|| {
        let m = host.mentions();
        if m.by_server.contains_key(&active_server) {
            active_server.clone()
        } else {
            m.by_server
                .keys()
                .filter(|k| host.same_peer_key(k, &active_server))
                .min()
                .cloned()
                .unwrap_or_else(|| active_server.clone())
        }
    });
    let (changed, effects) = {
        let m = host.mentions_mut();
        let mut changed = indexed;
        let mut effects = Vec::new();
        if let Some((srv, dir, attempt, agents, skills, references)) = catalog {
            if !m.catalog_fetch.is_pending() {
                m.catalog_server = None;
            }
            // A failed read keeps what was there, as Desktop's location data does, rather than
            // settling on an empty list.
            let (got_agents, got_skills, got_refs) = (agents.is_some(), skills.is_some(), references.is_some());
            let failed = !got_agents || !got_skills || !got_refs;
            let mut next_root: Option<(String, search::FileRoot)> = None;
            let mut applied = false;
            if let Some(entry) = m.by_server.get_mut(&srv)
                && matches!(&entry.catalog, search::Catalog::Reading { directory: d, attempt: a } if *a == attempt && d == &dir)
            {
                if let Some(a) = agents {
                    entry.agents = a;
                    entry.agents_directory = Some(dir.clone());
                }
                if let Some(s) = skills {
                    entry.skills = s;
                    entry.skills_directory = Some(dir.clone());
                }
                if let Some(r) = references {
                    entry.references = r;
                    entry.references_directory = Some(dir.clone());
                    if catalog_matches_search
                        && let search::Search::Active { query, .. } = &m.search
                    {
                        let root = crate::nested_reference(query, &entry.references).map_or(
                            search::FileRoot::Workspace,
                            |(reference, _)| search::FileRoot::reference(reference.name.clone(), reference.path.clone()),
                        );
                        next_root = Some((query.clone(), root));
                    }
                }
                m.cache.get_mut().invalidate_catalog();
                changed |= catalog_is_active && dir == active_directory;
                search::step_catalog(&mut m.seq, &mut entry.catalog, search::CatalogEvent::Answered { attempt, failed });
                applied = true;
            }
            if applied {
                for alias in catalog_aliases {
                    if let Some(other) = m.by_server.get_mut(&alias) {
                        if got_agents {
                            other.agents.clear();
                            other.agents_directory = None;
                        }
                        if got_skills {
                            other.skills.clear();
                            other.skills_directory = None;
                        }
                        if got_refs {
                            other.references.clear();
                            other.references_directory = None;
                        }
                        search::step_catalog(&mut m.seq, &mut other.catalog, search::CatalogEvent::Invalidated { directory: None });
                    }
                }
            }
            if let Some((query, root)) = next_root {
                changed |= step_mention_reply(
                    m,
                    search::Event::Changed { query: &query, root, files: live, sessions: live, literal: false, now },
                    &mut effects,
                );
            }
        }
        if needs_close {
            m.close_search();
            changed = true;
        } else {
            if files_match
                && let Some((_, _, attempt, paths)) = files
            {
                changed |= step_mention_reply(m, search::Event::Files { attempt, paths }, &mut effects);
            }
            if sessions_match
                && let Some((_, _, attempt, list)) = sessions
            {
                if let Some(list) = list
                    && matches!(&m.search, search::Search::Active { sessions: search::Sessions::Loading { attempt: current, .. }, .. } if *current == attempt)
                {
                    let fresh_ids: std::collections::HashSet<opencode_kit::model::SharedStr> =
                        list.iter().map(|s| s.id.clone()).collect();
                    let target = sessions_target.unwrap_or_else(|| active_server.clone());
                    let found = &mut m.by_server.entry(target).or_default().found;
                    upsert_sessions(found, list);
                    crate::cap_found(found, crate::MAX_FOUND_PER_SERVER, &|id| fresh_ids.contains(id));
                    m.cache.get_mut().invalidate_sessions();
                    changed = true;
                }
                effects.extend(search::step(&mut m.seq, &mut m.search, search::Event::Sessions { attempt }));
            }
            if m.search.next_due().is_some_and(|due| now + 1e-9 >= due) {
                changed |= step_mention_reply(m, search::Event::Due { now }, &mut effects);
            }
        }
        (changed, effects)
    };
    if needs_close && has_query {
        sync_search(host, tx);
    } else {
        run_search(host, &mut effects.into_iter(), tx);
    }
    if changed && has_query {
        host.refresh_suggestions(tx);
        // Async results are not the keystroke that started the search.
        // This also covers a refresh that closes an empty whitespace query.
        tx.animated();
    }
    changed
}

/// Resolves a raw `/api/fs/list` entry path against `base` using the server's path flavor so
/// POSIX filenames containing `\` are never split or collapsed as path separators.
fn resolve_listed_path(base: &str, raw: &str, windows: bool) -> String {
    if windows {
        return opencode_kit::servers::fs::absolute_path(raw, base);
    }
    let mut stack: Vec<&str> = Vec::new();
    if !raw.starts_with('/') {
        for seg in base.split('/').filter(|s| !s.is_empty()) {
            match seg {
                "." => {}
                ".." => {
                    stack.pop();
                }
                s => stack.push(s),
            }
        }
    }
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    format!("/{}", stack.join("/"))
}

/// Strips a POSIX directory prefix strictly on `/` boundaries, preserving literal `\` in names.
fn strip_posix_dir<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let dir = dir.trim_end_matches('/');
    if dir.is_empty() {
        return path.strip_prefix('/').filter(|rest| !rest.is_empty());
    }
    path.strip_prefix(dir)?.strip_prefix('/').filter(|rest| !rest.is_empty())
}

/// Validates that a resolved entry path is a direct child of `current_dir` and stays strictly
/// inside `reference_path`, returning `(direct_name, relative_to_reference)`.
fn direct_reference_child<'a>(
    absolute: &'a str,
    current_dir: &str,
    reference_path: &str,
    windows: bool,
) -> Option<(&'a str, &'a str)> {
    let (direct, rel) = if windows {
        (
            opencode_kit::path::strip_dir(absolute, current_dir)?,
            opencode_kit::path::strip_dir(absolute, reference_path)?,
        )
    } else {
        (strip_posix_dir(absolute, current_dir)?, strip_posix_dir(absolute, reference_path)?)
    };
    // `wire.rs` encodes via `encode_path`, which splits on `\`, so skip POSIX names containing `\`.
    if direct.is_empty() || direct == "." || direct == ".." || direct.contains(['/', '\\']) {
        return None;
    }
    let escaped = if windows {
        rel.split(['/', '\\']).any(|seg| seg == "..")
    } else {
        rel.contains('\\') || rel.split('/').any(|seg| seg == "..")
    };
    if rel.is_empty() || escaped {
        return None;
    }
    Some((direct, rel))
}

/// Lists entries inside a referenced directory by walking directory entries via raw `/api/fs/list`
/// in the active location—never activating a separate location, corrupting POSIX backslashes, or
/// leaking workspace files (symlinked directories are followed one typed segment at a time).
async fn list_reference_entries(
    server: &Server,
    directory: &str,
    reference_path: &str,
    sub: &str,
) -> Option<Vec<String>> {
    let (raw_subdir, leaf) = sub.rsplit_once('/').unwrap_or(("", sub));
    let windows = opencode_kit::path::windows(reference_path);
    let is_abs = if windows { opencode_kit::path::is_absolute(raw_subdir) } else { raw_subdir.starts_with('/') };
    let escaped = if windows {
        raw_subdir.split(['/', '\\']).any(|seg| seg == "..")
    } else {
        raw_subdir.split('/').any(|seg| seg == "..")
    };
    if is_abs || escaped || (!windows && (reference_path.contains('\\') || raw_subdir.contains('\\'))) {
        return Some(Vec::new());
    }
    let segments: Vec<&str> = if windows {
        raw_subdir.split(['/', '\\']).filter(|seg| !seg.is_empty() && *seg != ".").collect()
    } else {
        raw_subdir.split('/').filter(|seg| !seg.is_empty() && *seg != ".").collect()
    };

    let mut current_dir = reference_path.to_owned();
    let mut entries = opencode_kit::servers::fs::list_entries(server, directory, &current_dir).await.ok()??;

    for segment in &segments {
        let next = entries.iter().find_map(|(raw, is_dir)| {
            if !*is_dir {
                return None;
            }
            let abs = resolve_listed_path(directory, raw, windows);
            let (name, _) = direct_reference_child(&abs, &current_dir, reference_path, windows)?;
            (name == *segment).then_some(abs)
        });
        let Some(next_dir) = next else {
            return Some(Vec::new());
        };
        current_dir = next_dir;
        entries = match opencode_kit::servers::fs::list_entries(server, directory, &current_dir).await {
            Ok(Some(listed)) => listed,
            _ => return Some(Vec::new()),
        };
    }

    let needle = LowerQuery::new(leaf);
    let mut paths = Vec::new();
    for (raw, is_dir) in entries {
        let abs = resolve_listed_path(directory, &raw, windows);
        let Some((name, rel)) = direct_reference_child(&abs, &current_dir, reference_path, windows) else {
            continue;
        };
        if !needle.matches(name) {
            continue;
        }
        let mut path = rel.to_owned();
        if is_dir {
            path.push(if windows { '\\' } else { '/' });
        }
        paths.push(path);
        if paths.len() >= crate::FILE_LIMIT {
            break;
        }
    }
    Some(paths)
}

fn step_mention_reply(m: &mut Mentions, ev: search::Event<'_>, effects: &mut Vec<search::Effect>) -> bool {
    let (changed, next) = search::step_changed(&mut m.seq, &mut m.search, ev);
    effects.extend(next);
    changed
}
