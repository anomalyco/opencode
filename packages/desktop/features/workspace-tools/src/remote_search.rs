//! Debounced server-side title search for Home's session search
//! (`packages/app/src/home/sessions/{queries,search-machine,search}.ts`, `opencode#68892`):
//! queries `GET /api/session?parentID=null&search=<query>&archived=<bool>&limit=50` (scoped to
//! the selected project's directories or the whole server) so sessions older than the bounded
//! local index are still found from Home.

use std::collections::HashSet;

use opencode_kit::async_task::AsyncLatest;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::async_task::block_on_fast;
use opencode_kit::client::Server;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_search::query::percent_encode;
use rune::machine::{Attempt, Seq};
use rune::Waker;

use crate::home_search::looks_like_session_id;

/// Maximum title matches requested per directory / archived page (`HOME_SESSION_SEARCH_LIMIT`).
pub const HOME_SESSION_SEARCH_LIMIT: usize = 50;

/// Pause after typing before querying the server (`HOME_SESSION_SEARCH_DEBOUNCE_MS = 150`).
pub const HOME_SESSION_SEARCH_DEBOUNCE: f64 = 0.150;

/// Scope for one remote Home session search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTarget {
    pub server: ServerKey,
    pub scope: String,
    pub directories: Option<Vec<String>>,
    pub archived: bool,
}

/// Borrowed view of a [`RemoteTarget`] for allocation-free matching during polls.
#[derive(Clone, Copy)]
pub(crate) struct RemoteTargetRef<'a> {
    pub(crate) server: &'a ServerKey,
    pub(crate) scope: &'a str,
    pub(crate) directories: Option<&'a [String]>,
    pub(crate) archived: bool,
}

/// Debounced background server title search with placeholder retention across keystrokes on the
/// same `(scope, archived)`.
pub struct RemoteSearch {
    target: Option<RemoteTarget>,
    connected: bool,
    /// Latest trimmed query synced from the input.
    query: String,
    /// Query last dispatched to the server (`HomeSessionSearchState.remote`).
    dispatched: String,
    /// App-clock deadline when the debounce pause expires.
    due: Option<f64>,
    /// Currently in-flight server search attempt.
    in_flight: Option<Attempt>,
    /// `(scope, archived)` that `results` belong to (placeholder data stays while these match).
    results_key: Option<(String, bool)>,
    results: Vec<SessionInfo>,
    seq: Seq,
    worker: AsyncLatest<(Attempt, Option<Vec<SessionInfo>>)>,
}

impl Default for RemoteSearch {
    fn default() -> Self {
        Self {
            target: None,
            connected: false,
            query: String::new(),
            dispatched: String::new(),
            due: None,
            in_flight: None,
            results_key: None,
            results: Vec::new(),
            seq: Seq::default(),
            worker: AsyncLatest::default(),
        }
    }
}

impl RemoteSearch {
    pub fn set_waker(&mut self, waker: Waker) {
        self.worker = AsyncLatest::new(waker);
    }

    pub fn take_ready(&self) -> Option<(Attempt, Option<Vec<SessionInfo>>)> {
        self.worker.take()
    }

    pub fn due(&self) -> Option<f64> {
        self.due
    }

    /// True while a non-empty non-ID query is waiting out its debounce pause or fetching from the
    /// server (`selectSearchRemotePending || remote.isFetching`, `opencode#68892`).
    pub fn pending(&self, query: &str) -> bool {
        let q = query.trim();
        !q.is_empty()
            && !looks_like_session_id(q)
            && self.connected
            && (q != self.dispatched || self.in_flight.is_some())
    }

    /// Approximate heap bytes retained by Home's remote title-search cache (`target`, query
    /// buffers, `results_key`, and `results` capacity), deduplicating shared session interner
    /// handles via `seen_bytes`.
    pub fn estimated_bytes(
        &self,
        seen_bytes: &mut HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
    ) -> usize {
        let mut total = self
            .query
            .capacity()
            .saturating_add(self.dispatched.capacity())
            .saturating_add(self.results_key.as_ref().map_or(0, |(s, _)| s.capacity()))
            .saturating_add(self.results.capacity().saturating_mul(size_of::<SessionInfo>()));
        if let Some(target) = &self.target {
            total = total.saturating_add(target.scope.capacity());
            if let Some(dirs) = &target.directories {
                total = total.saturating_add(dirs.capacity().saturating_mul(size_of::<String>()));
                for dir in dirs {
                    total = total.saturating_add(dir.capacity());
                }
            }
        }
        for s in &self.results {
            total = total.saturating_add(session_bytes(s, seen_bytes));
        }
        total
    }

    /// Server title matches for `(scope, archived)`, kept across keystrokes on the same scope
    /// until replacement matches arrive.
    pub fn results_for(&self, scope: &str, archived: bool) -> &[SessionInfo] {
        match &self.results_key {
            Some((s, a)) if s == scope && *a == archived => &self.results,
            _ => &[],
        }
    }

    pub fn session(&self, id: &str) -> Option<&SessionInfo> {
        self.results.iter().find(|s| s.id == id)
    }

    pub fn affects(&self, server: &ServerKey) -> bool {
        self.target.as_ref().is_some_and(|t| t.server == *server)
    }

    /// Removes `ids` locally from cached remote matches on `server`.
    pub fn remove(&mut self, server: &ServerKey, ids: &[String]) -> bool {
        if ids.is_empty() || !self.affects(server) {
            return false;
        }
        let before = self.results.len();
        self.results.retain(|s| !ids.iter().any(|id| id == &s.id));
        self.results.len() != before
    }

    /// Updates a cached remote match's title in place on `server`.
    pub fn rename(&mut self, server: &ServerKey, id: &str, title: &str) -> bool {
        if !self.affects(server) {
            return false;
        }
        if let Some(s) = self.results.iter_mut().find(|s| s.id == id)
            && &*s.title != title
        {
            s.title = Box::from(title);
            return true;
        }
        false
    }

    pub fn needs_clear(&self) -> bool {
        !self.query.is_empty()
            || !self.dispatched.is_empty()
            || self.due.is_some()
            || self.in_flight.is_some()
            || !self.results.is_empty()
            || self.results_key.is_some()
    }

    pub fn clear(&mut self) {
        if self.in_flight.take().is_some() {
            self.worker.cancel();
        }
        self.query.clear();
        if self.query.capacity() > 4096 {
            self.query.shrink_to(512);
        }
        self.dispatched.clear();
        if self.dispatched.capacity() > 4096 {
            self.dispatched.shrink_to(512);
        }
        self.due = None;
        self.results.clear();
        self.results_key = None;
    }

    /// Whether a trimmed `query` triggers a debounced server-side title search (non-empty and not
    /// a session ID).
    pub(crate) fn is_active_query(query: &str) -> bool {
        !query.is_empty() && !looks_like_session_id(query)
    }

    /// Borrowed equivalent of [`Self::needs_sync`] so callers can compare against the cached target
    /// without constructing an owned [`RemoteTarget`].
    pub(crate) fn needs_sync_ref(&self, query: &str, target: RemoteTargetRef<'_>, connected: bool, now: f64) -> bool {
        if !Self::is_active_query(query) {
            return self.needs_clear();
        }
        let target_matches = self.target.as_ref().is_some_and(|t| {
            t.server == *target.server
                && t.scope == target.scope
                && t.directories.as_deref() == target.directories
                && t.archived == target.archived
        });
        if self.query != query || !target_matches || self.connected != connected {
            return true;
        }
        self.due.is_some_and(|d| now + 1e-9 >= d)
    }

    /// True when `poll_with` would change state, start/cancel work, or arm a timer.
    pub fn needs_sync(&self, query: &str, target: &RemoteTarget, connected: bool, now: f64) -> bool {
        self.needs_sync_ref(
            query,
            RemoteTargetRef {
                server: &target.server,
                scope: &target.scope,
                directories: target.directories.as_deref(),
                archived: target.archived,
            },
            connected,
            now,
        )
    }

    /// Advances debounce, scope changes, and in-flight worker completion. Returns `true` when
    /// visible results or loading state changed.
    pub fn poll_with(
        &mut self,
        fetched: Option<(Attempt, Option<Vec<SessionInfo>>)>,
        query: &str,
        target: RemoteTarget,
        connected: bool,
        server: Option<Server>,
        now: f64,
    ) -> bool {
        let mut changed = false;
        if let Some((attempt, sessions)) = fetched
            && self.in_flight == Some(attempt)
        {
            self.in_flight = None;
            if let Some(list) = sessions {
                self.results = list;
                self.results_key = self.target.as_ref().map(|t| (t.scope.clone(), t.archived));
            }
            changed = true;
        }

        let active = Self::is_active_query(query);
        if !active {
            if self.needs_clear() {
                self.clear();
                changed = true;
            }
            self.target = Some(target);
            self.connected = connected;
            return changed;
        }

        let same_placeholder = self.results_key.as_ref().is_some_and(|(s, a)| *s == target.scope && *a == target.archived);
        let scope_changed = self.target.as_ref() != Some(&target);
        let query_changed = self.query != query;
        let reconnected = connected && !self.connected;
        let disconnected = !connected && self.connected;

        self.target = Some(target.clone());
        self.connected = connected;
        query.clone_into(&mut self.query);
        if self.query.capacity() > 4096 && self.query.len() < 512 {
            self.query.shrink_to(512);
        }

        if !same_placeholder && (!self.results.is_empty() || self.results_key.is_some()) {
            self.results.clear();
            self.results_key = None;
            changed = true;
        }

        if disconnected {
            if self.in_flight.take().is_some() {
                self.worker.cancel();
                changed = true;
            }
            self.due = None;
            return changed;
        }

        if scope_changed {
            if self.in_flight.take().is_some() {
                self.worker.cancel();
                changed = true;
            }
            self.dispatched.clear();
            if connected {
                self.due = Some(now + HOME_SESSION_SEARCH_DEBOUNCE);
                changed = true;
            }
        } else if (query_changed || reconnected) && connected && self.query != self.dispatched {
            self.due = Some(now + HOME_SESSION_SEARCH_DEBOUNCE);
            changed = true;
        }

        if connected
            && let Some(due) = self.due
            && now + 1e-9 >= due
        {
            self.due = None;
            if let Some(srv) = server
                && self.query != self.dispatched
            {
                let attempt = self.seq.next();
                self.dispatched.clone_from(&self.query);
                if self.dispatched.capacity() > 4096 && self.dispatched.len() < 512 {
                    self.dispatched.shrink_to(512);
                }
                self.in_flight = Some(attempt);
                let req = (self.query.clone(), target.directories, target.archived);
                self.worker.request(req, move |(q, dirs, archived)| async move {
                    (attempt, fetch_remote_search(&srv, &q, dirs.as_deref(), archived).await)
                });
                changed = true;
            }
        }

        changed
    }
}

async fn fetch_search_page(server: &Server, query: &str, dir: Option<&str>, archived: bool) -> Option<Vec<SessionInfo>> {
    let mut path = format!(
        "/api/session?parentID=null&search={}&archived={}&limit={HOME_SESSION_SEARCH_LIMIT}",
        percent_encode(query),
        if archived { "true" } else { "false" },
    );
    if let Some(d) = dir {
        path.push_str("&directory=");
        path.push_str(&percent_encode(d));
    }
    server
        .fetch_sessions(&path)
        .await
        .ok()
        .map(|sessions| sessions.into_iter().filter(|s| s.parent.is_none()).collect())
}

/// Fetches server title matches across selected project directories (or the whole server) and
/// active / archived pages concurrently on native (`searchHomeSessions`, `opencode#68892`).
async fn fetch_remote_search(
    server: &Server,
    query: &str,
    dirs: Option<&[String]>,
    archived: bool,
) -> Option<Vec<SessionInfo>> {
    let scopes: Vec<Option<&str>> = match dirs {
        Some(ds) if !ds.is_empty() => ds.iter().map(|d| Some(d.as_str())).collect(),
        _ => vec![None],
    };
    let pages: &[bool] = if archived { &[false, true] } else { &[false] };
    let requests: Vec<(Option<&str>, bool)> =
        scopes.into_iter().flat_map(|dir| pages.iter().map(move |&a| (dir, a))).collect();

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut any_ok = false;

    let mut collect = |res: Option<Vec<SessionInfo>>| {
        if let Some(list) = res {
            any_ok = true;
            for s in list {
                if seen.insert(s.id.clone()) {
                    out.push(s);
                }
            }
        }
    };

    #[cfg(not(target_arch = "wasm32"))]
    if requests.len() > 1 {
        let results: Vec<Option<Vec<SessionInfo>>> = std::thread::scope(|scope| {
            let handles: Vec<_> = requests
                .into_iter()
                .map(|(dir, a)| scope.spawn(move || block_on_fast(fetch_search_page(server, query, dir, a))))
                .collect();
            handles.into_iter().map(|h| h.join().ok().flatten()).collect()
        });
        for res in results {
            collect(res);
        }
        return any_ok.then_some(out);
    }

    for (dir, a) in requests {
        collect(fetch_search_page(server, query, dir, a).await);
    }
    any_ok.then_some(out)
}
