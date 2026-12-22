//! Search sessions across servers (`shell/commands/session-search.tsx`): ⇧⌘F, ⌘O and the Inbox's
//! Archived button search every listed server that isn't down, each its own source, so a slow or
//! failing server never holds back or hides another's sessions. With two servers or more, a
//! session on a server other than the app's own reads "<project> · <server>"
//! (`palette.session.location`), and the rows merge newest first.
//!
//! The server the window works against runs through the palette's own source (`poll.rs`); each
//! other one is a [`Remote`]: the root sessions it had loaded when the search opened, and what its
//! server finds for the query.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kit::async_task::AsyncLatest;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::async_task::block_on_fast;
use opencode_kit::client::Server;
use opencode_kit::model::{OptTimestamp, Project, SessionInfo, SharedStr};
use opencode_kit::servers::ServerKey;
use opencode_search::case_fold::LowerQuery;
use opencode_search::query::upsert_latest;
use rune::{Tx, WakeKey};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::entries::{Action, Entry, Listed, MATCHES, RECENT_SESSIONS, asks_sessions};
use crate::{Reply, SwitcherHost, SwitcherMode, clean_dir, encode, is_automation, project_or_dir, search, title_of};

/// Newest matching root sessions fetched per parked server on an empty-query open, keeping the
/// opening frame off full cross-server cloning and recency-map construction.
const RECENT_REMOTE_SEEDS: usize = 16;
const _: () = assert!(RECENT_REMOTE_SEEDS >= RECENT_SESSIONS);
/// Delay (s) after opening before upgrading empty-query remote snapshots to their full lists so
/// the upgrade lands after both Frame 0 and the deferred local `session_snapshot` frame.
const REMOTE_SEEDS_UPGRADE_DELAY: f64 = 0.05;
/// Upper bound (s) past `due` to wait for `view_runs()` to advance before upgrading anyway,
/// guarding occluded or viewless hosts against stalling indefinitely.
const REMOTE_SEEDS_UPGRADE_MAX_WAIT: f64 = 0.25;
/// Replaceable, cancellable per-window wake key (`b"sw_rseed"`, LSB `0`) for deferred full
/// remote-seed warmup and remote search debounce/timeout wakes (merged by earliest deadline).
pub(crate) const REMOTE_SEEDS_WAKE_KEY: WakeKey = WakeKey::new(0x7377_5f72_7365_6564);

/// Loading phase of [`crate::Switcher::remotes`] snapshots across parked servers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum RemoteSeeds {
    /// Closed, or every open remote already carries its full root-session snapshot (including
    /// `stage_remotes` stories and modes without cross-server search).
    #[default]
    Ready,
    /// Opened on `open_frame` with only the newest [`RECENT_REMOTE_SEEDS`] roots per parked
    /// server; awaiting the first poll to arm [`REMOTE_SEEDS_WAKE_KEY`].
    RecentUnarmed { open_frame: u64 },
    /// Upgrade wake armed via [`REMOTE_SEEDS_WAKE_KEY`] for `due` (`tx.clock()` seconds).
    RecentArmed { open_frame: u64, due: f64 },
}

static NEXT_REMOTE_REV: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_remote_rev() -> u64 {
    NEXT_REMOTE_REV.fetch_add(1, Ordering::Relaxed)
}

/// Another server's initial snapshot supplied by the host when opening a cross-server session search.
pub struct RemoteSeed {
    pub server: ServerKey,
    /// What a row calls its server (`servers.tag`): `None` for the app's own.
    pub tag: Option<String>,
    pub conn: Server,
    /// Its root sessions loaded when the search opened.
    pub known: Vec<SessionInfo>,
    /// Clamped recency `(active_ms, idle)` indexed per session id from that server's `recent_page`.
    pub indexed: FxHashMap<SharedStr, (i64, i64)>,
    /// Its projects, for each row's name and avatar.
    pub projects: Vec<Project>,
    /// What Quick Open lists of them: this client's used projects, most recently active first,
    /// and the server's others.
    pub used: Vec<Project>,
    pub other: Vec<Project>,
}

/// Shared zero-clone snapshot of another server's sessions and projects for cross-server search.
#[derive(Clone)]
pub struct SharedRemoteSeed {
    pub server: ServerKey,
    /// What a row calls its server (`servers.tag`): `None` for the app's own.
    pub tag: Option<String>,
    pub conn: Server,
    /// Shared root sessions snapshot loaded when the search opened.
    pub known: Arc<[SessionInfo]>,
    /// Shared clamped recency `(active_ms, idle)` indexed per session id.
    pub indexed: Arc<FxHashMap<SharedStr, (i64, i64)>>,
    /// Shared projects slice, for each row's name and avatar.
    pub projects: Arc<[Project]>,
    /// Shared used projects for Quick Open (empty outside Quick Open).
    pub used: Arc<[Project]>,
    /// Shared other projects for Quick Open (empty outside Quick Open).
    pub other: Arc<[Project]>,
}

impl From<RemoteSeed> for SharedRemoteSeed {
    fn from(seed: RemoteSeed) -> Self {
        Self {
            server: seed.server,
            tag: seed.tag,
            conn: seed.conn,
            known: Arc::from(seed.known),
            indexed: Arc::new(seed.indexed),
            projects: Arc::from(seed.projects),
            used: Arc::from(seed.used),
            other: Arc::from(seed.other),
        }
    }
}

/// Another server's source.
pub(crate) struct Remote {
    pub server: ServerKey,
    /// What a row calls its server (`servers.tag`): None for the app's own.
    pub tag: Option<String>,
    conn: Server,
    /// Shared root sessions snapshot from when the search opened (`O(1)` `Arc::clone`).
    base_known: Arc<[SessionInfo]>,
    /// Delta sessions received from live remote search replies or local `set_archived` edits.
    extra_known: Vec<SessionInfo>,
    /// Shared clamped recency `(active_ms, idle)` indexed per session id (`mergeRootSessionIndex`).
    base_indexed: Arc<FxHashMap<SharedStr, (i64, i64)>>,
    /// Delta recency entries merged from live remote search replies.
    extra_indexed: FxHashMap<SharedStr, (i64, i64)>,
    /// Its projects, for each row's name and avatar.
    pub projects: Arc<[Project]>,
    /// Its used projects and the others, for Quick Open.
    pub used: Arc<[Project]>,
    pub other: Arc<[Project]>,
    /// Which of its sessions its server is asked for.
    asked: Listed,
    source: search::Source<()>,
    fetch: AsyncLatest<Reply<SessionInfo>>,
    /// Earliest deadline armed under [`REMOTE_SEEDS_WAKE_KEY`] (tracked on `remotes[0]`).
    wake_armed: Cell<Option<f64>>,
    /// Monotonic revision bumped on construction, live answers, and `set_archived` updates.
    pub(crate) rev: u64,
}

fn project_heap_bytes(p: &Project, seen_bytes: &mut HashSet<usize>) -> usize {
    p.id.capacity()
        .saturating_add(p.name.capacity())
        .saturating_add(p.directory.capacity())
        .saturating_add(p.icon.url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.override_url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.color.heap_bytes(seen_bytes))
}

fn shared_projects_bytes(projects: &Arc<[Project]>, seen_bytes: &mut HashSet<usize>) -> usize {
    let _: fn(&Vec<Project>, &mut HashSet<usize>) -> usize = crate::bytes::projects_vec_bytes;
    if projects.is_empty() || !seen_bytes.insert(Arc::as_ptr(projects).cast::<()>().addr()) {
        return 0;
    }
    let base = projects.len().saturating_mul(size_of::<Project>());
    projects.iter().fold(base, |acc, p| acc.saturating_add(project_heap_bytes(p, seen_bytes)))
}

fn indexed_map_bytes(map: &FxHashMap<SharedStr, (i64, i64)>, seen_bytes: &mut HashSet<usize>) -> usize {
    let mut total = map
        .capacity()
        .saturating_mul(size_of::<SharedStr>() + size_of::<(i64, i64)>() + 1);
    for id in map.keys() {
        total = total.saturating_add(id.heap_bytes(seen_bytes));
    }
    total
}

impl Remote {
    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    pub fn session(&self, id: &str) -> Option<&SessionInfo> {
        self.extra_known
            .iter()
            .find(|s| s.id == id)
            .or_else(|| self.base_known.iter().find(|s| s.id == id))
    }

    pub(crate) fn estimated_bytes(
        &self,
        seen_bytes: &mut HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
    ) -> usize {
        let mut total = self.tag.as_ref().map_or(0, String::capacity);
        if !self.base_known.is_empty()
            && seen_bytes.insert(Arc::as_ptr(&self.base_known).cast::<()>().addr())
        {
            total = total.saturating_add(self.base_known.len().saturating_mul(size_of::<SessionInfo>()));
            for s in self.base_known.iter() {
                total = total.saturating_add(session_bytes(s, seen_bytes));
            }
        }
        total = total.saturating_add(self.extra_known.capacity().saturating_mul(size_of::<SessionInfo>()));
        for s in &self.extra_known {
            total = total.saturating_add(session_bytes(s, seen_bytes));
        }
        if !self.base_indexed.is_empty()
            && seen_bytes.insert(Arc::as_ptr(&self.base_indexed).cast::<()>().addr())
        {
            total = total.saturating_add(indexed_map_bytes(&self.base_indexed, seen_bytes));
        }
        total = total.saturating_add(indexed_map_bytes(&self.extra_indexed, seen_bytes));
        total
            .saturating_add(shared_projects_bytes(&self.projects, seen_bytes))
            .saturating_add(shared_projects_bytes(&self.used, seen_bytes))
            .saturating_add(shared_projects_bytes(&self.other, seen_bytes))
            .saturating_add(self.source.estimated_bytes(|_| 0))
    }

    /// Its copy of session `id` says `archived` now.
    pub(crate) fn set_archived(&mut self, id: &str, archived: Option<i64>) {
        let ts = OptTimestamp::from_option(archived);
        let mut touched = false;
        for s in self.extra_known.iter_mut().filter(|s| s.id == id) {
            s.set_archived(ts);
            touched = true;
        }
        if !touched {
            for s in self.base_known.iter().filter(|s| s.id == id) {
                let mut copy = s.clone();
                copy.set_archived(ts);
                self.extra_known.push(copy);
                touched = true;
            }
        }
        if touched {
            self.rev = next_remote_rev();
        }
    }

    /// The search was narrowed to another project: its next query is asked from the start.
    pub(crate) fn reset_query(&mut self) {
        self.fetch.cancel();
        self.source = search::Source::default();
    }

    pub fn loading(&self, q: &str) -> bool {
        self.source.query() != Some(q) || self.source.loading()
    }

    fn active_ms(&self, s: &SessionInfo) -> i64 {
        match self
            .extra_indexed
            .get(s.id.as_str())
            .or_else(|| self.base_indexed.get(s.id.as_str()))
        {
            Some(&(indexed_activity, indexed_idle)) if s.idle.unwrap_or(0) <= indexed_idle => indexed_activity,
            _ => s.active_ms(),
        }
    }
}

/// The searches take two servers or more to show a server's name.
pub fn tag(host: &dyn SwitcherHost, key: &ServerKey, servers: usize) -> Option<String> {
    let local = key.is_sidecar() && host.live_server().is_none_or(|s| s.is_local());
    (servers >= 2 && !local).then(|| host.server_label(key))
}

/// The servers the search reads besides the window's own: the visible ones that aren't down and
/// that the window has a half of.
pub(crate) fn open(host: &mut dyn SwitcherHost, open_frame: u64) -> (Vec<Remote>, RemoteSeeds) {
    let mode = host.switcher().mode;
    if !matches!(mode, SwitcherMode::All | SwitcherMode::Sessions | SwitcherMode::Archived | SwitcherMode::QuickOpen) || host.live_server().is_none() {
        return (Vec::new(), RemoteSeeds::Ready);
    }
    let asked = Listed::asked(mode);
    let waker = host.waker();
    let include_used = mode == SwitcherMode::QuickOpen || (host.unified_search() && mode != SwitcherMode::Commands);
    let remotes: Vec<Remote> = host
        .recent_remote_server_seeds(mode == SwitcherMode::Archived, include_used, RECENT_REMOTE_SEEDS)
        .into_iter()
        .map(|seed| remote(seed, asked, waker.clone()))
        .collect();
    let phase = if remotes.is_empty() { RemoteSeeds::Ready } else { RemoteSeeds::RecentUnarmed { open_frame } };
    (remotes, phase)
}

/// Upgrades any recent-only remote snapshots to their full cached root-session slices while
/// preserving each remote's in-flight search source, fetch handle, and delta overrides.
/// Returns `true` when any remote's shared slice pointer or tag changed.
pub(crate) fn ensure_full(host: &mut dyn SwitcherHost, tx: &mut Tx) -> bool {
    let was = host.switcher().remote_seeds;
    if matches!(was, RemoteSeeds::Ready) {
        return false;
    }
    let was_armed = matches!(was, RemoteSeeds::RecentArmed { .. });
    let mode = host.switcher().mode;
    let include_used = mode == SwitcherMode::QuickOpen || (host.unified_search() && mode != SwitcherMode::Commands);
    let seeds = host.shared_remote_server_seeds(mode == SwitcherMode::Archived, include_used);
    let sw = host.switcher_mut();
    sw.remote_seeds = RemoteSeeds::Ready;
    fn same_slice<T>(a: &Arc<[T]>, b: &Arc<[T]>) -> bool {
        (a.is_empty() && b.is_empty()) || Arc::ptr_eq(a, b)
    }
    let mut rev_changed = false;
    for seed in seeds {
        if let Some(r) = sw.remotes.iter_mut().find(|r| r.server == seed.server) {
            let same = same_slice(&r.base_known, &seed.known)
                && Arc::ptr_eq(&r.base_indexed, &seed.indexed)
                && same_slice(&r.projects, &seed.projects)
                && same_slice(&r.used, &seed.used)
                && same_slice(&r.other, &seed.other)
                && r.tag == seed.tag;
            r.tag = seed.tag;
            r.conn = seed.conn;
            r.base_known = seed.known;
            r.base_indexed = seed.indexed;
            r.projects = seed.projects;
            r.used = seed.used;
            r.other = seed.other;
            if !same {
                r.rev = next_remote_rev();
                rev_changed = true;
            }
        }
    }
    sync_remote_wake(&sw.remotes, None, was_armed, tx);
    rev_changed
}

/// Ensures full remote snapshots are loaded before navigating or picking a non-empty query.
pub(crate) fn ensure_full_if_queried(host: &mut dyn SwitcherHost, tx: &mut Tx) {
    if !host.switcher().query().is_empty() && !matches!(host.switcher().remote_seeds, RemoteSeeds::Ready) {
        ensure_full(host, tx);
    }
}

fn remote(seed: SharedRemoteSeed, asked: Listed, waker: Option<rune::Waker>) -> Remote {
    Remote {
        server: seed.server,
        tag: seed.tag,
        conn: seed.conn,
        base_known: seed.known,
        extra_known: Vec::new(),
        base_indexed: seed.indexed,
        extra_indexed: FxHashMap::default(),
        projects: seed.projects,
        used: seed.used,
        other: seed.other,
        asked,
        source: search::Source::default(),
        fetch: waker.map_or_else(AsyncLatest::default, AsyncLatest::new),
        wake_armed: Cell::new(None),
        rev: next_remote_rev(),
    }
}

/// Stories: an open search reads `seeds` as its other servers, without asking them anything.
pub fn stage_remotes(host: &mut dyn SwitcherHost, seeds: Vec<RemoteSeed>) {
    let asked = Listed::asked(host.switcher().mode);
    let sw = host.switcher_mut();
    sw.remotes = seeds
        .into_iter()
        .map(|seed| remote(SharedRemoteSeed::from(seed), asked, None))
        .collect();
    sw.remote_seeds = RemoteSeeds::Ready;
}

/// What the window's own server's rows add: its name, once two servers or more are searched.
pub(crate) fn own_tag(host: &dyn SwitcherHost) -> Option<String> {
    let key = host.active_server();
    let count = host.switcher().remotes.len() + 1;
    tag(host, &key, count)
}

/// "<project> · <server>".
pub(crate) fn located(project: &str, tag: Option<&str>) -> String {
    match tag {
        Some(server) => opencode_i18n::t!("palette.session.location", project = project, server = server),
        None => project.to_owned(),
    }
}

/// The other servers' sessions for `q`, as the palette's own rows (`createServerSessionEntries`).
pub(crate) fn remote_matches(host: &dyn SwitcherHost, q: &str, group: &'static str, listed: Listed) -> Vec<Entry> {
    let remotes = &host.switcher().remotes;
    if remotes.is_empty() {
        return Vec::new();
    }
    let trimmed = q.trim();
    let query = LowerQuery::new(trimmed);
    let exact_id = crate::parse_session_id(q);
    let untitled = if trimmed.is_empty() { "" } else { opencode_i18n::t!("rune.session.untitled") };
    let recent = crate::entries::recent_limit(host);
    let limit = (if trimmed.is_empty() { recent } else { MATCHES }).saturating_mul(remotes.len());
    // Match only title or session ID (`shell/commands/palette.ts:412-416`, `opencode#67779`),
    // borrowing `single_line_title` so non-matching rows never allocate titles or look up projects.
    let matched = |s: &SessionInfo| {
        let exact = exact_id == Some(s.id.as_str());
        if !(listed.has(s.is_archived()) || exact) {
            return false;
        }
        if trimmed.is_empty() {
            return !is_automation(&s.title);
        }
        exact
            || query.matches(&opencode_ui::style::single_line_title(&s.title, untitled))
            || query.matches(s.id.as_str())
    };
    let cmp = |a: &(i64, &SessionInfo), b: &(i64, &SessionInfo)| b.0.cmp(&a.0).then_with(|| a.1.id.as_str().cmp(b.1.id.as_str()));
    let mut out = Vec::new();
    // A search narrowed to a project reads that project's server alone.
    let filter = crate::scope::active(host);
    for r in remotes {
        if filter.is_some_and(|f| f.server != r.server) {
            continue;
        }
        let mut by_dir: FxHashMap<&str, &Project> = FxHashMap::with_capacity_and_hasher(r.projects.len(), Default::default());
        for p in r.projects.iter() {
            // Preserve `Iterator::find`'s first-match semantics on duplicate directories.
            by_dir.entry(opencode_kit::path::trim(p.directory.trim())).or_insert(p);
        }
        let keep = |s: &SessionInfo| matched(s) && filter.is_none_or(|f| in_project(&by_dir, s, &f.id));
        let rows: Vec<(i64, &SessionInfo)> = if trimmed.is_empty() {
            let cap = recent.min(r.base_known.len().saturating_add(r.extra_known.len()));
            let mut top = Vec::with_capacity(cap);
            if r.extra_known.is_empty() {
                for s in r.base_known.iter() {
                    if keep(s) {
                        crate::insert_top_k(&mut top, recent, (r.active_ms(s), s), cmp);
                    }
                }
            } else {
                let extra_ids: FxHashSet<&str> = r.extra_known.iter().map(|e| e.id.as_str()).collect();
                for s in r.extra_known.iter() {
                    if keep(s) {
                        crate::insert_top_k(&mut top, recent, (r.active_ms(s), s), cmp);
                    }
                }
                for s in r.base_known.iter() {
                    if keep(s) && !extra_ids.contains(s.id.as_str()) {
                        crate::insert_top_k(&mut top, recent, (r.active_ms(s), s), cmp);
                    }
                }
            }
            top
        } else {
            let mut rows: Vec<(i64, &SessionInfo)> = if r.extra_known.is_empty() {
                r.base_known.iter().filter(|s| keep(s)).map(|s| (r.active_ms(s), s)).collect()
            } else {
                let extra_ids: FxHashSet<&str> = r.extra_known.iter().map(|e| e.id.as_str()).collect();
                let mut merged: Vec<(i64, &SessionInfo)> = r.extra_known.iter().filter(|s| keep(s)).map(|s| (r.active_ms(s), s)).collect();
                for s in r.base_known.iter() {
                    if keep(s) && !extra_ids.contains(s.id.as_str()) {
                        merged.push((r.active_ms(s), s));
                    }
                }
                merged
            };
            // Match the original break-after-push limit so a full prior remote still yields its top row.
            let take = limit.saturating_sub(out.len()).max(1);
            if rows.len() > take {
                rows.select_nth_unstable_by(take, cmp);
                rows.truncate(take);
            }
            rows.sort_unstable_by(cmp);
            rows
        };
        if rows.is_empty() {
            continue;
        }
        let mut by_id: Option<FxHashMap<&str, &Project>> = None;
        out.reserve(rows.len());
        for (updated, ses) in rows {
            let (project_id, project) = project_of(r, &by_dir, &mut by_id, ses);
            out.push(Entry {
                key: format!("session:{}:{}", r.server, ses.id),
                action: Action::RemoteSession { server: r.server.clone(), id: ses.id.to_string() },
                title: title_of(ses),
                project: project_id,
                description: located(&project, r.tag.as_deref()),
                hint: None,
                chord: None,
                group,
                updated: Some(updated),
                open: host.is_tab_open(Some(&r.server), &ses.id),
                archived: ses.is_archived(),
            });
        }
    }
    out
}

/// The other servers' searches are still out for the typed query.
pub(crate) fn remotes_searching(host: &dyn SwitcherHost, q: &str) -> bool {
    asks_sessions(host, q) && host.switcher().remotes.iter().any(|r| r.loading(q))
}

/// Arms [`REMOTE_SEEDS_WAKE_KEY`] at the earliest finite deadline across `seeds_due` and all
/// `remotes` (cancelling when none remain). Closing after `remote_seeds` reaches `Ready` leaves
/// at most one deadline to drain once or be replaced on reopen (`actions.rs` cancels `RecentArmed`).
fn sync_remote_wake(remotes: &[Remote], seeds_due: Option<f64>, force_cancel: bool, tx: &mut Tx) {
    let mut earliest = seeds_due.filter(|d| d.is_finite());
    for r in remotes {
        if let Some(due) = r.source.next_due().filter(|d| d.is_finite()) {
            earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
        }
    }
    let slot = remotes.first().map(|r| &r.wake_armed);
    if let Some(at) = earliest {
        let clock = tx.clock();
        if slot.is_some_and(|s| s.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits())) {
            return;
        }
        if let Some(s) = slot {
            s.set(Some(at));
        }
        tx.wake_at_key(REMOTE_SEEDS_WAKE_KEY, at);
        return;
    }
    if slot.is_some_and(|s| s.take().is_some()) || force_cancel {
        tx.cancel_wake(REMOTE_SEEDS_WAKE_KEY);
    }
}

/// Each poll: their answers land, a due debounce or timeout steps, and a new query goes out.
pub(crate) fn poll_remotes(host: &mut dyn SwitcherHost, now: f64, tx: &mut Tx) -> bool {
    if host.switcher().remotes.is_empty() {
        return false;
    }
    let mut upgraded_visible = false;
    let mut seeds_due = None;
    let phase = host.switcher().remote_seeds;
    if !matches!(phase, RemoteSeeds::Ready) {
        let typed = !host.switcher().query().is_empty();
        match phase {
            RemoteSeeds::Ready => {}
            RemoteSeeds::RecentUnarmed { open_frame } if !typed && now.is_finite() => {
                let due = now + REMOTE_SEEDS_UPGRADE_DELAY;
                host.switcher_mut().remote_seeds = RemoteSeeds::RecentArmed { open_frame, due };
                seeds_due = Some(due);
            }
            RemoteSeeds::RecentArmed { open_frame, due } if !typed && now.is_finite() && due.is_finite() => {
                if now + 1e-9 >= due {
                    let painted = host.view_runs() != open_frame;
                    let expired = now + 1e-9 >= due + REMOTE_SEEDS_UPGRADE_MAX_WAIT;
                    if painted || expired {
                        ensure_full(host, tx);
                    } else {
                        seeds_due = Some(now + REMOTE_SEEDS_UPGRADE_DELAY);
                    }
                } else {
                    seeds_due = Some(due);
                }
            }
            RemoteSeeds::RecentUnarmed { .. } | RemoteSeeds::RecentArmed { .. } => {
                upgraded_visible = ensure_full(host, tx) && typed;
            }
        }
    }
    let h: &dyn SwitcherHost = host;
    let picking = crate::scope::picking(h);
    let q = h.switcher().query();
    let mut landed: Vec<(usize, Reply<SessionInfo>)> = Vec::new();
    let mut needs_mut = false;
    for (idx, r) in h.switcher().remotes.iter().enumerate() {
        if let Some(reply) = r.fetch.take() {
            landed.push((idx, reply));
            needs_mut = true;
        }
        if !needs_mut && r.source.next_due().is_some_and(|due| now + 1e-9 >= due) {
            needs_mut = true;
        }
        if !needs_mut && !picking && r.source.query() != Some(q) {
            needs_mut = true;
        }
    }
    if !needs_mut {
        sync_remote_wake(&h.switcher().remotes, seeds_due, false, tx);
        return upgraded_visible;
    }
    let mut changed = upgraded_visible;
    let q = q.to_owned();
    if (host.switcher().mode == SwitcherMode::Archived || (host.switcher().mode == SwitcherMode::Sessions && host.unified_search()))
        && !matches!(host.switcher().remote_seeds, RemoteSeeds::Ready)
        && landed.iter().any(|(_, r)| matches!(&r.items, Ok(items) if !items.is_empty()))
    {
        ensure_full(host, tx);
        seeds_due = None;
    }
    let ask_base = asks_sessions(host, &q);
    let healthy: Vec<bool> = host.switcher().remotes.iter().map(|r| !host.server_health_failed(&r.server)).collect();
    let filter = crate::scope::active(host).cloned();
    let project = filter.as_ref().map(|f| f.id.as_str());
    let sw = host.switcher_mut();
    let mut seq = std::mem::take(&mut sw.seq);
    let mut landed = landed.into_iter().peekable();
    for (idx, (r, ok)) in sw.remotes.iter_mut().zip(healthy).enumerate() {
        let before = r.source.status();
        if let Some((_, reply)) = landed.next_if(|(i, _)| *i == idx) {
            let exact_id = crate::parse_session_id(&q);
            let event = match reply.items {
                Ok(sessions) => {
                    let roots: Vec<SessionInfo> = sessions
                        .into_iter()
                        .filter(|i| i.parent.is_none() || exact_id == Some(i.id.as_str()))
                        .collect();
                    for s in &roots {
                        let next_idle = s.idle.unwrap_or(0);
                        let base = r.base_indexed.get(s.id.as_str()).copied();
                        r.extra_indexed
                            .entry(s.id.clone())
                            .and_modify(|(t, idle)| {
                                if next_idle > *idle {
                                    *t = s.active_ms();
                                    *idle = next_idle;
                                }
                            })
                            .or_insert_with(|| match base {
                                Some((bt, bi)) if next_idle <= bi => (bt, bi),
                                _ => (s.active_ms(), next_idle),
                            });
                    }
                    if !roots.is_empty() {
                        // Seed `extra_known` with any newer base copy so `upsert_latest` preserves newest metadata.
                        let to_seed: Vec<SessionInfo> = {
                            let extra_ids: FxHashSet<&str> = r.extra_known.iter().map(|e| e.id.as_str()).collect();
                            let base_by_id: FxHashMap<&str, &SessionInfo> = r.base_known.iter().map(|b| (b.id.as_str(), b)).collect();
                            roots
                                .iter()
                                .filter(|s| !extra_ids.contains(s.id.as_str()))
                                .filter_map(|s| base_by_id.get(s.id.as_str()).copied().filter(|b| b.updated > s.updated))
                                .cloned()
                                .collect()
                        };
                        r.extra_known.extend(to_seed);
                        upsert_latest(&mut r.extra_known, roots, |s| s.id.clone(), |s| s.updated);
                        r.rev = next_remote_rev();
                    }
                    search::Event::Answered { attempt: reply.attempt, items: Vec::new() }
                }
                Err(()) => search::Event::Failed { attempt: reply.attempt },
            };
            let fx = search::step(&mut seq, &mut r.source, event);
            run(r, fx, project);
            changed = true;
        }
        let fx = search::step(&mut seq, &mut r.source, search::Event::Tick { now });
        run(r, fx, project);
        // `search::step` ignores same-query `Event::Query` even when `!ask`.
        if !picking && r.source.query() != Some(q.as_str()) {
            let ask = ask_base && ok && filter.as_ref().is_none_or(|f| f.server == r.server);
            let wait = !q.is_empty() && crate::parse_session_id(&q).is_none();
            let fx = search::step(&mut seq, &mut r.source, search::Event::Query { query: q.clone(), ask, wait, now });
            run(r, fx, project);
        }
        changed |= before != r.source.status();
    }
    sw.seq = seq;
    sync_remote_wake(&sw.remotes, seeds_due, false, tx);
    changed
}

fn run(r: &mut Remote, fx: rune::machine::Effects<search::Effect>, project: Option<&str>) {
    for effect in fx {
        match effect {
            search::Effect::WakeAt(_) => {}
            search::Effect::Cancel => r.fetch.cancel(),
            search::Effect::Fetch { attempt, query } => {
                let server = r.conn.clone();
                let asked = r.asked;
                let project = project.map(str::to_owned);
                r.fetch.request(query, move |q| async move { Reply { attempt, items: found(&server, &q, asked, project.as_deref()).await } });
            }
        }
    }
}

/// What `server` finds for `q` among the sessions `asked` for: its root sessions whose titles
/// match, 50 of them, and the session a pasted id names (`looksLikeSessionID`), which finds its
/// session even when no title matches. Asked for both, the archived ones are a page of their own:
/// archiving moves a session's time, so one list would let sessions archived lately crowd the
/// others out of its 50; and that page failing drops only the archived rows
/// (`session-search.tsx:34-42`). Err when the list failed and no id was found
/// (`palette.ts:344-347`).
async fn fetch_page(server: &Server, q: &str, archived: bool, project: Option<&str>) -> Result<Vec<SessionInfo>, ()> {
    let scope = project.map(|id| format!("&project={}", encode(id))).unwrap_or_default();
    server
        .fetch_sessions(&format!("/api/session?parentID=null&archived={archived}&limit=50&search={}{scope}", encode(q)))
        .await
        .map_err(|_| ())
}

async fn fetch_exact(server: &Server, q: &str) -> Option<SessionInfo> {
    let id = crate::parse_session_id(q)?;
    server.fetch_session(id).await.ok()
}

/// Narrowed to `project`, each page holds that project's sessions alone (`scope.rs`).
pub(crate) async fn found(server: &Server, q: &str, asked: Listed, project: Option<&str>) -> Result<Vec<SessionInfo>, ()> {
    let (listed, exact) = match asked {
        Listed::Active => (fetch_page(server, q, false, project).await, fetch_exact(server, q).await),
        Listed::Archived => (fetch_page(server, q, true, project).await, fetch_exact(server, q).await),
        // A page has no threads: one request after another.
        #[cfg(target_arch = "wasm32")]
        Listed::Both => {
            let listed = match fetch_page(server, q, false, project).await {
                Ok(mut active) => {
                    active.extend(fetch_page(server, q, true, project).await.unwrap_or_default());
                    Ok(active)
                }
                Err(()) => Err(()),
            };
            (listed, fetch_exact(server, q).await)
        }
        // Both pages and the id at once, as official's `Promise.all`.
        #[cfg(not(target_arch = "wasm32"))]
        Listed::Both => std::thread::scope(|scope| {
            let archived = scope.spawn(|| block_on_fast(fetch_page(server, q, true, project)));
            let named = scope.spawn(|| block_on_fast(fetch_exact(server, q)));
            let active = block_on_fast(fetch_page(server, q, false, project));
            let archived = archived.join().unwrap_or(Err(())).unwrap_or_default();
            (active.map(|mut active| {
                active.extend(archived);
                active
            }), named.join().unwrap_or(None))
        }),
    };
    if listed.is_err() && exact.is_none() {
        return Err(());
    }
    let mut sessions: Vec<SessionInfo> = exact.into_iter().collect();
    sessions.extend(listed.unwrap_or_default());
    Ok(sessions)
}

/// Whether `ses` is project `id`'s, as [`project_of`] names its project.
fn in_project(by_dir: &FxHashMap<&str, &Project>, ses: &SessionInfo, id: &str) -> bool {
    match by_dir.get(opencode_kit::path::trim(ses.directory.trim())) {
        Some(p) => p.id == id,
        None => ses.project != "global" && ses.project.as_str() == id,
    }
}

/// The project a row names: one rooted at the session's folder, else the session's own project,
/// else its folder's name (`projectForSession`).
fn project_of<'r>(
    r: &'r Remote,
    by_dir: &FxHashMap<&'r str, &'r Project>,
    by_id: &mut Option<FxHashMap<&'r str, &'r Project>>,
    ses: &SessionInfo,
) -> (String, String) {
    // Keep `crate::clean_dir` referenced while `lib.rs` stays untouched in this change.
    let _: fn(&str) -> String = clean_dir;
    let dir = opencode_kit::path::trim(ses.directory.trim());
    let project = by_dir.get(dir).copied().or_else(|| {
        if ses.project == "global" {
            return None;
        }
        let map = by_id.get_or_insert_with(|| {
            let mut map = FxHashMap::with_capacity_and_hasher(r.projects.len(), Default::default());
            for p in r.projects.iter() {
                map.entry(p.id.as_str()).or_insert(p);
            }
            map
        });
        map.get(ses.project.as_str()).copied()
    });
    (project.map(|p| p.id.clone()).unwrap_or_default(), project_or_dir(project, &ses.directory))
}
