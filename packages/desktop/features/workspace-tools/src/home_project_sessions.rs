//! Scoped session fetch for Home's selected project (`packages/app/src/home/sessions/queries.ts:44-96`,
//! `projectSessionsQuery`): quiet projects can be missing from the bounded server-wide
//! `/api/session?parentID=null&archived=false&order=desc&limit=500` index, so selecting a project on
//! Home queries each checkout directory directly and merges the returned root sessions into the Home list.

use opencode_kit::async_task::AsyncLatest;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::async_task::block_on_fast;
use opencode_kit::client::Server;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_search::query::percent_encode;
use rune::machine::{Attempt, Effects, Seq};
use rune::Waker;

use crate::home_search::HOME_SESSION_INDEX_LIMIT;

/// Cache key identifying one server + selected project checkout set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub server: ServerKey,
    pub scope: String,
    pub directories: Vec<String>,
    /// How many sessions to read from each directory; Home's **Load more** raises it.
    pub limit: usize,
}

/// Borrowed result of checking whether [`ProjectSessions`] needs a sync for a selected project
/// before fetching its server key or checkout directories from the host.
pub(crate) enum SyncNeed<'a> {
    No,
    Yes,
    /// `State::Idle` with `can_fetch`: sync only when `directories` is non-empty.
    IfNonEmptyDirs,
    /// Active/loaded/failed state with matching `scope` and non-empty cached directories: sync
    /// unless `server`, `limit` and `directories` (including order) match this target.
    UnlessMatches(&'a Target),
}

/// Explicit state machine for Home's selected-project session fetch.
#[derive(Clone, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    Loading {
        target: Target,
        attempt: Attempt,
    },
    /// Keeping prior sessions visible while refetching after a reconnect, remount, or directory update.
    Refreshing {
        target: Target,
        attempt: Attempt,
        sessions: Vec<SessionInfo>,
    },
    Loaded {
        target: Target,
        sessions: Vec<SessionInfo>,
    },
    /// Server disconnected or Home unmounted while sessions were shown: keep showing them and refetch on return/reconnect.
    Stale {
        target: Target,
        sessions: Vec<SessionInfo>,
    },
    /// Fetch failed for `target`; retries automatically on reconnect or next Home visit.
    Failed {
        target: Target,
    },
}

pub enum Event<'a> {
    LeftHome,
    Synced { target: Option<Target>, connected: bool },
    Resolved { attempt: Attempt, sessions: Option<Vec<SessionInfo>> },
    /// Locally removes `ids` from cached sessions on `server` without starting a refetch
    /// (used for optimistic delete hide before the server receives `DELETE`).
    Remove { server: &'a ServerKey, ids: &'a [String] },
    /// Updates a cached session's title in place on `server`.
    Renamed { server: &'a ServerKey, id: &'a str, title: &'a str },
    /// Marks cached sessions for `server` stale (cancelling any stale in-flight fetch) so the
    /// next Home poll refetches from the server (`projectSessionsQuery` invalidation).
    Invalidate { server: &'a ServerKey },
    /// Drops cached `Stale` sessions while off Home during periodic memory sweeps so up to
    /// `Target::limit` `SessionInfo` rows per directory are not retained indefinitely after leaving Home.
    SweepOffHome,
}

pub enum Effect {
    Fetch { attempt: Attempt, directories: Vec<String>, limit: usize },
    Cancel,
}

impl State {
    pub fn step(&mut self, seq: &mut Seq, event: Event<'_>) -> Effects<Effect> {
        match event {
            Event::LeftHome => match std::mem::take(self) {
                State::Loaded { target, sessions } | State::Stale { target, sessions } => {
                    *self = State::Stale { target, sessions };
                    Effects::none()
                }
                State::Refreshing { target, sessions, .. } => {
                    *self = State::Stale { target, sessions };
                    Effects::one(Effect::Cancel)
                }
                State::Loading { .. } => {
                    *self = State::Idle;
                    Effects::one(Effect::Cancel)
                }
                State::Failed { .. } | State::Idle => {
                    *self = State::Idle;
                    Effects::none()
                }
            },
            Event::Synced { target: None, .. } => {
                let had_in_flight = matches!(self, State::Loading { .. } | State::Refreshing { .. });
                *self = State::Idle;
                if had_in_flight { Effects::one(Effect::Cancel) } else { Effects::none() }
            }
            Event::Synced { target: Some(target), connected: false } => match std::mem::take(self) {
                State::Loaded { target: cur, sessions } | State::Stale { target: cur, sessions } if cur.scope == target.scope => {
                    *self = State::Stale { target: cur, sessions };
                    Effects::none()
                }
                State::Refreshing { target: cur, sessions, .. } if cur.scope == target.scope => {
                    *self = State::Stale { target: cur, sessions };
                    Effects::one(Effect::Cancel)
                }
                State::Loading { .. } | State::Refreshing { .. } => {
                    *self = State::Idle;
                    Effects::one(Effect::Cancel)
                }
                _ => {
                    *self = State::Idle;
                    Effects::none()
                }
            },
            Event::Synced { target: Some(target), connected: true } => {
                if target.directories.is_empty() {
                    let had_in_flight = matches!(self, State::Loading { .. } | State::Refreshing { .. });
                    *self = State::Idle;
                    return if had_in_flight { Effects::one(Effect::Cancel) } else { Effects::none() };
                }
                match std::mem::take(self) {
                    cur @ (State::Loading { .. } | State::Refreshing { .. } | State::Loaded { .. } | State::Failed { .. })
                        if cur.target() == Some(&target) =>
                    {
                        *self = cur;
                        Effects::none()
                    }
                    State::Stale { target: cur, sessions }
                    | State::Loaded { target: cur, sessions }
                    | State::Refreshing { target: cur, sessions, .. }
                        if cur.scope == target.scope =>
                    {
                        let attempt = seq.next();
                        let (dirs, limit) = (target.directories.clone(), target.limit);
                        *self = State::Refreshing { target, attempt, sessions };
                        Effects::one(Effect::Fetch { attempt, directories: dirs, limit })
                    }
                    _ => {
                        let attempt = seq.next();
                        let (dirs, limit) = (target.directories.clone(), target.limit);
                        *self = State::Loading { target, attempt };
                        Effects::one(Effect::Fetch { attempt, directories: dirs, limit })
                    }
                }
            }
            Event::Resolved { attempt, sessions } => match std::mem::take(self) {
                State::Loading { target, attempt: current } if current == attempt => {
                    *self = match sessions {
                        Some(sessions) => State::Loaded { target, sessions },
                        None => State::Failed { target },
                    };
                    Effects::none()
                }
                State::Refreshing { target, attempt: current, sessions: prev } if current == attempt => {
                    *self = match sessions {
                        Some(sessions) => State::Loaded { target, sessions },
                        None => State::Stale { target, sessions: prev },
                    };
                    Effects::none()
                }
                other => {
                    *self = other;
                    Effects::none()
                }
            },
            Event::Remove { server, ids } => {
                if !ids.is_empty() {
                    match self {
                        State::Loaded { target, sessions }
                        | State::Stale { target, sessions }
                        | State::Refreshing { target, sessions, .. }
                            if target.server == *server =>
                        {
                            sessions.retain(|s| !ids.iter().any(|id| id == &s.id));
                        }
                        _ => {}
                    }
                }
                Effects::none()
            }
            Event::Renamed { server, id, title } => {
                match self {
                    State::Loaded { target, sessions }
                    | State::Stale { target, sessions }
                    | State::Refreshing { target, sessions, .. }
                        if target.server == *server =>
                    {
                        if let Some(s) = sessions.iter_mut().find(|s| s.id == id)
                            && &*s.title != title
                        {
                            s.title = Box::from(title);
                        }
                    }
                    _ => {}
                }
                Effects::none()
            }
            Event::Invalidate { server } => match std::mem::take(self) {
                State::Loaded { target, sessions } if target.server == *server => {
                    *self = State::Stale { target, sessions };
                    Effects::none()
                }
                State::Refreshing { target, sessions, .. } if target.server == *server => {
                    *self = State::Stale { target, sessions };
                    Effects::one(Effect::Cancel)
                }
                State::Loading { target, .. } if target.server == *server => {
                    *self = State::Idle;
                    Effects::one(Effect::Cancel)
                }
                State::Failed { target } if target.server == *server => {
                    *self = State::Idle;
                    Effects::none()
                }
                other => {
                    *self = other;
                    Effects::none()
                }
            },
            Event::SweepOffHome => {
                if matches!(self, State::Stale { .. }) {
                    *self = State::Idle;
                }
                Effects::none()
            }
        }
    }

    fn target(&self) -> Option<&Target> {
        match self {
            State::Loading { target, .. }
            | State::Refreshing { target, .. }
            | State::Loaded { target, .. }
            | State::Stale { target, .. }
            | State::Failed { target } => Some(target),
            State::Idle => None,
        }
    }

    pub fn sessions_for(&self, scope: &str) -> &[SessionInfo] {
        match self {
            State::Loaded { target, sessions }
            | State::Stale { target, sessions }
            | State::Refreshing { target, sessions, .. }
                if target.scope == scope =>
            {
                sessions
            }
            _ => &[],
        }
    }

    /// Whether the server may hold older sessions of `scope` than those cached: the last read came
    /// back full, or a refetch that could settle it is still out.
    fn may_have_more(&self, scope: &str) -> bool {
        match self {
            State::Loaded { target, sessions } => target.scope == scope && sessions.len() >= target.limit,
            State::Refreshing { target, sessions, .. } | State::Stale { target, sessions } => {
                target.scope == scope && sessions.len() >= HOME_SESSION_INDEX_LIMIT
            }
            State::Idle | State::Loading { .. } | State::Failed { .. } => false,
        }
    }
}

/// Worker wrapper driving [`State`] off the UI thread.
pub struct ProjectSessions {
    state: State,
    seq: Seq,
    fetch: AsyncLatest<(Attempt, Option<Vec<SessionInfo>>)>,
}

impl Default for ProjectSessions {
    fn default() -> Self {
        Self { state: State::Idle, seq: Seq::default(), fetch: AsyncLatest::default() }
    }
}

impl Target {
    fn estimated_bytes(&self) -> usize {
        let mut total = self
            .scope
            .capacity()
            .saturating_add(self.directories.capacity().saturating_mul(size_of::<String>()));
        for dir in &self.directories {
            total = total.saturating_add(dir.capacity());
        }
        total
    }
}

impl ProjectSessions {
    /// Approximate heap bytes retained by Home's selected-project session cache (`state` target
    /// and `sessions` capacity, including stale/refreshing entries), deduplicating shared session
    /// interner handles via `seen_bytes`.
    pub fn estimated_bytes(
        &self,
        seen_bytes: &mut std::collections::HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut std::collections::HashSet<usize>) -> usize,
    ) -> usize {
        let (target, sessions) = match &self.state {
            State::Idle => return 0,
            State::Loading { target, .. } | State::Failed { target } => (target, None),
            State::Refreshing { target, sessions, .. }
            | State::Loaded { target, sessions }
            | State::Stale { target, sessions } => (target, Some(sessions)),
        };
        let mut total = target.estimated_bytes();
        if let Some(sessions) = sessions {
            total = total.saturating_add(sessions.capacity().saturating_mul(size_of::<SessionInfo>()));
            for s in sessions {
                total = total.saturating_add(session_bytes(s, seen_bytes));
            }
        }
        total
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.fetch = AsyncLatest::new(waker);
    }

    pub fn sessions_for(&self, scope: &str) -> &[SessionInfo] {
        self.state.sessions_for(scope)
    }

    /// Whether the server may hold older sessions of `scope` than those cached.
    pub fn may_have_more(&self, scope: &str) -> bool {
        self.state.may_have_more(scope)
    }

    /// True while an initial fetch for `scope` is in flight with no sessions cached yet.
    pub fn is_loading(&self, scope: &str) -> bool {
        self.loading_scope() == Some(scope)
    }

    /// Whether this cache currently tracks or holds sessions for `server`.
    pub fn affects(&self, server: &ServerKey) -> bool {
        self.state.target().is_some_and(|t| t.server == *server)
    }

    pub fn session(&self, id: &str) -> Option<&SessionInfo> {
        match &self.state {
            State::Loaded { sessions, .. } | State::Stale { sessions, .. } | State::Refreshing { sessions, .. } => {
                sessions.iter().find(|s| s.id == id)
            }
            _ => None,
        }
    }

    /// True when `leave_home` would change state or cancel an in-flight fetch.
    pub fn needs_leave_home(&self) -> bool {
        !matches!(self.state, State::Idle | State::Stale { .. })
    }

    /// True when [`Self::sweep_off_home`] would release cached `Stale` sessions.
    pub fn has_stale_sessions(&self) -> bool {
        matches!(self.state, State::Stale { .. })
    }

    /// Owning server of cached `Stale` sessions, if currently in `State::Stale`.
    pub fn stale_server(&self) -> Option<&ServerKey> {
        match &self.state {
            State::Stale { target, .. } => Some(&target.server),
            _ => None,
        }
    }

    /// Drains a completed background fetch without requiring `&mut self`.
    pub fn take_ready(&self) -> Option<(Attempt, Option<Vec<SessionInfo>>)> {
        self.fetch.take()
    }

    /// Classifies whether syncing a selected project (`target: Some(...)`) needs work, letting
    /// callers skip fetching `server` and `directories` (and skip constructing an owned [`Target`])
    /// when already settled.
    pub(crate) fn sync_need(&self, scope: &str, can_fetch: bool) -> SyncNeed<'_> {
        if !can_fetch {
            return match &self.state {
                State::Idle => SyncNeed::No,
                State::Stale { target: cur, .. } if cur.scope == scope => SyncNeed::No,
                _ => SyncNeed::Yes,
            };
        }
        match &self.state {
            State::Idle => SyncNeed::IfNonEmptyDirs,
            State::Stale { .. } => SyncNeed::Yes,
            State::Loading { target: cur, .. }
            | State::Refreshing { target: cur, .. }
            | State::Loaded { target: cur, .. }
            | State::Failed { target: cur } => {
                if cur.scope != scope || cur.directories.is_empty() {
                    SyncNeed::Yes
                } else {
                    SyncNeed::UnlessMatches(cur)
                }
            }
        }
    }

    /// True when `Event::Synced` for `(target, can_fetch)` would change state or trigger an effect.
    pub fn needs_sync(&self, target: Option<&Target>, can_fetch: bool) -> bool {
        let Some(t) = target else {
            return !matches!(self.state, State::Idle);
        };
        match self.sync_need(&t.scope, can_fetch) {
            SyncNeed::No => false,
            SyncNeed::Yes => true,
            SyncNeed::IfNonEmptyDirs => !t.directories.is_empty(),
            SyncNeed::UnlessMatches(cur) => cur.limit != t.limit || cur.server != t.server || cur.directories != t.directories,
        }
    }

    /// Cancels in-flight work and marks cached sessions stale when leaving Home (`refetchOnMount`).
    pub fn leave_home(&mut self) {
        for effect in self.state.step(&mut self.seq, Event::LeftHome) {
            if matches!(effect, Effect::Cancel) {
                self.fetch.cancel();
            }
        }
    }

    /// Releases cached `Stale` sessions while off Home (`State::Stale -> State::Idle`).
    /// Returns `true` when a `Stale` session list was dropped.
    pub fn sweep_off_home(&mut self) -> bool {
        if !self.has_stale_sessions() {
            return false;
        }
        self.state.step(&mut self.seq, Event::SweepOffHome);
        true
    }

    /// Removes `ids` locally from `server`'s cached project sessions without starting a refetch.
    /// Returns `true` when at least one cached row was removed.
    pub fn remove(&mut self, server: &ServerKey, ids: &[String]) -> bool {
        let before = self.current_len();
        self.state.step(&mut self.seq, Event::Remove { server, ids });
        self.current_len() != before
    }

    /// Updates a cached session's title in place on `server`. Returns `true` if it changed.
    pub fn rename(&mut self, server: &ServerKey, id: &str, title: &str) -> bool {
        let changed = self.session(id).is_some_and(|s| &*s.title != title);
        self.state.step(&mut self.seq, Event::Renamed { server, id, title });
        changed && self.session(id).is_some_and(|s| &*s.title == title)
    }

    /// Marks `server`'s cached project sessions stale and cancels any stale in-flight fetch so
    /// the next Home poll refetches from the server (`projectSessionsQuery` invalidation).
    pub fn invalidate(&mut self, server: &ServerKey) {
        for effect in self.state.step(&mut self.seq, Event::Invalidate { server }) {
            if matches!(effect, Effect::Cancel) {
                self.fetch.cancel();
            }
        }
    }

    /// Polls in-flight results and syncs the target to the currently selected Home project.
    /// Returns `true` when loaded sessions or loading state changed.
    pub fn poll(&mut self, target: Option<Target>, connected: bool, server: Option<Server>) -> bool {
        let fetched = self.fetch.take();
        self.poll_with(fetched, target, connected, server)
    }

    /// Variant of [`Self::poll`] taking a result already drained via [`Self::take_ready`].
    pub fn poll_with(
        &mut self,
        fetched: Option<(Attempt, Option<Vec<SessionInfo>>)>,
        target: Option<Target>,
        connected: bool,
        server: Option<Server>,
    ) -> bool {
        let before_loading = self.loading_scope().map(str::to_owned);
        let mut changed = false;
        if let Some((attempt, sessions)) = fetched {
            let before_len = self.current_len();
            self.state.step(&mut self.seq, Event::Resolved { attempt, sessions });
            let after_len = self.current_len();
            changed = before_len != after_len || after_len.is_some_and(|n| n > 0);
        }
        let can_fetch = connected && server.is_some();
        let effects = self.state.step(&mut self.seq, Event::Synced { target, connected: can_fetch });
        for effect in effects {
            match effect {
                Effect::Cancel => self.fetch.cancel(),
                Effect::Fetch { attempt, directories, limit } => {
                    let Some(server) = server.clone() else { continue };
                    self.fetch.request(directories, move |dirs| async move { (attempt, fetch_project_sessions(&server, &dirs, limit).await) });
                }
            }
        }
        changed || before_loading.as_deref() != self.loading_scope()
    }

    fn loading_scope(&self) -> Option<&str> {
        match &self.state {
            State::Loading { target, .. } => Some(target.scope.as_str()),
            _ => None,
        }
    }

    fn current_len(&self) -> Option<usize> {
        match &self.state {
            State::Loaded { sessions, .. } | State::Stale { sessions, .. } | State::Refreshing { sessions, .. } => Some(sessions.len()),
            _ => None,
        }
    }
}

fn dir_sessions_path(dir: &str, limit: usize) -> String {
    // Matches `projectSessionsQuery` (`packages/app/src/home/sessions/queries.ts:69-84`),
    // plus `archived=false` so archived sessions cannot crowd active ones out of the limit.
    format!(
        "/api/session?directory={}&parentID=null&archived=false&limit={limit}&order=desc",
        percent_encode(dir),
    )
}

async fn fetch_dir_sessions(server: &Server, path: &str) -> Option<Vec<SessionInfo>> {
    server
        .fetch_sessions(path)
        .await
        .ok()
        .map(|list| list.into_iter().filter(|s| s.parent.is_none() && !s.is_archived()).collect())
}

/// Fetches checkout directories concurrently (`Promise.allSettled` in
/// `packages/app/src/home/sessions/queries.ts:132-139`): scoped threads on native and
/// `Server::start_gets` pre-flight fan-out on `wasm32`.
async fn fetch_project_sessions(server: &Server, dirs: &[String], limit: usize) -> Option<Vec<SessionInfo>> {
    let paths: Vec<String> = dirs.iter().map(|dir| dir_sessions_path(dir, limit)).collect();
    let mut out = Vec::new();
    let mut any_ok = false;
    #[cfg(not(target_arch = "wasm32"))]
    if paths.len() > 1 {
        let results: Vec<Option<Vec<SessionInfo>>> = std::thread::scope(|scope| {
            let handles: Vec<_> = paths
                .iter()
                .map(|path| scope.spawn(move || block_on_fast(fetch_dir_sessions(server, path))))
                .collect();
            handles.into_iter().map(|h| h.join().ok().flatten()).collect()
        });
        for list in results.into_iter().flatten() {
            any_ok = true;
            out.extend(list);
        }
        return any_ok.then_some(out);
    }
    #[cfg(target_arch = "wasm32")]
    if paths.len() > 1 {
        let mut remaining: Vec<&str> = paths.iter().map(String::as_str).collect();
        server.start_gets(&remaining);
        // Drain every already-completed `start_gets` response (`gets_in`) before awaiting any
        // still-in-flight worktree so a slow worktree never causes faster prefetches to age out of
        // `ureq-web`'s `STARTED_KEEP` window while blocking on it.
        while !remaining.is_empty() {
            let mut pending = Vec::with_capacity(remaining.len());
            let mut drained_ready = false;
            for path in remaining {
                if server.gets_in(&[path]) {
                    drained_ready = true;
                    if let Some(list) = fetch_dir_sessions(server, path).await {
                        any_ok = true;
                        out.extend(list);
                    }
                } else {
                    pending.push(path);
                }
            }
            if !drained_ready {
                let mut iter = pending.into_iter();
                if let Some(path) = iter.next()
                    && let Some(list) = fetch_dir_sessions(server, path).await
                {
                    any_ok = true;
                    out.extend(list);
                }
                remaining = iter.collect();
            } else {
                remaining = pending;
            }
        }
        return any_ok.then_some(out);
    }
    for path in &paths {
        if let Some(list) = fetch_dir_sessions(server, path).await {
            any_ok = true;
            out.extend(list);
        }
    }
    any_ok.then_some(out)
}
