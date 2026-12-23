//! One index of the root sessions' titles and projects, for the palette and Home's search,
//! kept with the server's shared data (`windows::peer`): every window of a server searches the
//! same one. A key only scans it. At 512 roots or more it is built on a worker while a surface
//! that searches is open (the palette, or Home's focused search) and the sessions changed since
//! (at most once a second while they keep changing), so opening a surface costs what it costs
//! at ten sessions; under 512 the first query builds it in place. A window at rest frees it
//! when nothing there searches and no window has asked it anything for `IDLE`.
//! Rows name their session by id, so an index a change behind still answers: a row whose
//! session has gone is skipped, and what a row shows is read from the session as it is now.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use opencode_kit::model::{Project, SessionInfo};
use rune::time::Instant;
use rune::{Latest, Tx, WakeKey, Waker};

use crate::{OpenFrame, Switcher, SwitcherHost, SwitcherMode};

mod built;
mod snapshot;
mod state;

use built::Built;
use snapshot::{recent_sessions, session_snapshot};
use state::{Demand, Effect, Event, State};

/// Roots at which the index is kept up on a worker rather than built by the query that needs it.
const EAGER: usize = 512;
/// The newest rows each list keeps ready for an empty query.
const RECENT: usize = 64;
/// Rows kept per first letter.
const FIRST: usize = 64;
/// While the sessions keep changing, a new build at most this often (s).
const SETTLE: f64 = 1.0;
/// An index no window has asked anything for this long goes when a window rests (s): a
/// window's rest comes after 10 s with nothing to do.
const IDLE: Duration = Duration::from_secs(10);
/// Evict a closed switcher's index after this long without queries even while a window stays
/// active (for example during long streaming turns where `App::rest` does not fire).
///
/// Multi-window / multi-server note: `SessionSearch` is shared per server across sibling windows
/// (`windows::peer`), and `poll` runs on the active server's swapped-in instance. An active
/// sibling window with a search surface open refreshes `used` on its polls; if a sibling window
/// sits completely idle for `IDLE_POLL` while this window keeps polling closed, the index retires
/// and the sibling rebuilds on its next poll or query (matching `Event::Rest`'s `IDLE` contract).
const IDLE_POLL: Duration = Duration::from_secs(30);

/// Delay (s) armed when deferring an empty-query opening-frame `session_snapshot`.
const OPEN_DEFER_DELAY: f64 = 0.016;
/// Maximum seconds from the first poll after open to keep deferring `session_snapshot` if
/// `view_runs()` does not advance (for example on an occluded or viewless host).
const OPEN_DEFER_MAX_WAIT: f64 = 0.05;
/// Replaceable, cancellable per-window wake key for deferred opening-frame snapshots (`"sw_idxdf"`).
pub(crate) const OPEN_DEFER_WAKE_KEY: WakeKey = WakeKey::new(0x7377_5f69_6478_6466);

/// Narrow object-safe host boundary for the shared root-session search index.
pub trait SessionSearchHost {
    fn switcher(&self) -> &Switcher;
    fn switcher_mut(&mut self) -> &mut Switcher;
    fn session_search(&self) -> &SessionSearch;
    fn session_search_mut(&mut self) -> &mut SessionSearch;
    fn sessions(&self) -> &[SessionInfo];
    /// Effective recency timestamp for ordering `session`.
    fn session_active_ms(&self, session: &SessionInfo) -> i64 {
        session.active_ms()
    }
    fn project_for_session(&self, session: &SessionInfo) -> Option<&Project>;
    /// Tracked `(id, version)` pair for the host's sessions list.
    fn sessions_version(&self) -> (u64, u64);
    /// Tracked `(id, version)` pair for the host's projects list.
    fn projects_version(&self) -> (u64, u64);
    fn home_search_active(&self) -> bool {
        false
    }
    fn view_runs(&self) -> u64 {
        2
    }
    fn clock(&self) -> f64;
    /// Shared peer waker for multi-window session index builds.
    fn peer_waker(&self) -> Option<Waker> {
        None
    }
}

/// Read-only adapter forwarding `&dyn SwitcherHost` calls into `search_index` queries.
/// Only ever constructed behind a shared reference (`&SwitcherSearchHost(host)`), so the
/// `&mut self` methods are statically unreachable.
struct SwitcherSearchHost<'a>(&'a dyn SwitcherHost);

impl SessionSearchHost for SwitcherSearchHost<'_> {
    fn switcher(&self) -> &Switcher { self.0.switcher() }
    fn switcher_mut(&mut self) -> &mut Switcher { unreachable!("SwitcherSearchHost is read-only") }
    fn session_search(&self) -> &SessionSearch { self.0.session_search() }
    fn session_search_mut(&mut self) -> &mut SessionSearch { unreachable!("SwitcherSearchHost is read-only") }
    fn sessions(&self) -> &[SessionInfo] { self.0.sessions() }
    fn session_active_ms(&self, session: &SessionInfo) -> i64 { self.0.session_active_ms(session) }
    fn project_for_session(&self, session: &SessionInfo) -> Option<&Project> { self.0.project_for_session(session) }
    fn sessions_version(&self) -> (u64, u64) { self.0.sessions_version() }
    fn projects_version(&self) -> (u64, u64) { self.0.projects_version() }
    fn home_search_active(&self) -> bool { self.0.home_search_active() }
    fn view_runs(&self) -> u64 { self.0.view_runs() }
    fn clock(&self) -> f64 { self.0.clock() }
    fn peer_waker(&self) -> Option<Waker> { self.0.peer_waker() }
}

/// Load lifecycle mirrored from the host's `session_search` split driver.
///
/// Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-switcher` has no
/// `build.rs` `check-cfg` for `rune_wasm_split`. Native builds bypass the hook cell completely.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HookLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

/// Unindexed empty-query recency scan supplied by `switcher` so `session_search` keeps no static
/// call edge into `snapshot::recent_sessions` (or its `insert_top_k` / sorting monomorphizations).
type RecentSessionsFn = fn(&dyn SessionSearchHost, bool, usize) -> Vec<CachedHit>;

#[cfg(target_arch = "wasm32")]
type FindCachedFn = fn(&dyn SessionSearchHost, Scope, &str, usize, Option<RecentSessionsFn>) -> Arc<[CachedHit]>;

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
struct SearchIndexHooks {
    find_cached: FindCachedFn,
    is_building: fn(&dyn SessionSearchHost) -> bool,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static HOOKS: Cell<Option<SearchIndexHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<HookLoadState> = const { Cell::new(HookLoadState::Idle) };
    static REQUEST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_WAKE_SENT: Cell<bool> = const { Cell::new(false) };
    static LAST_ATTEMPTED_HASH: Cell<Option<u64>> = const { Cell::new(None) };
    static PENDING_QUERY_HASH: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Stable FNV-1a 64-bit hash used to deduplicate deferred `session_search` query loads.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn hash_query(q: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in q.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Registers the host wake callback invoked when an unloaded switcher issues a typed query.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn register_wake(wake: fn()) {
    REQUEST_WAKE.with(|c| c.set(Some(wake)));
}

/// Records the query hash associated with the currently attempted `session_search` load.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn set_attempted_query_hash(hash: Option<u64>) {
    LAST_ATTEMPTED_HASH.with(|c| c.set(hash));
    if hash.is_some() && PENDING_QUERY_HASH.with(Cell::get) == hash {
        PENDING_QUERY_HASH.with(|c| c.set(None));
    }
}

/// Mirrors the host's `session_search` chunk load phase into the switcher hook cell.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn set_load_state(state: HookLoadState) {
    let prev = LOAD_STATE.with(|c| c.replace(state));
    if prev != state {
        LOAD_WAKE_SENT.with(|c| c.set(false));
    }
    match state {
        HookLoadState::Idle | HookLoadState::Ready => {
            LAST_ATTEMPTED_HASH.with(|c| c.set(None));
            PENDING_QUERY_HASH.with(|c| c.set(None));
            LOAD_WAKE_SENT.with(|c| c.set(false));
        }
        HookLoadState::Failed { stale: true } => {
            PENDING_QUERY_HASH.with(|c| c.set(None));
        }
        HookLoadState::Loading | HookLoadState::Failed { stale: false } => {}
    }
}

/// Clears any recorded unloaded-switcher query hash (called once no search surface wants load).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn clear_requested_query() {
    LAST_ATTEMPTED_HASH.with(|c| c.set(None));
    PENDING_QUERY_HASH.with(|c| c.set(None));
    LOAD_WAKE_SENT.with(|c| c.set(false));
}

/// Returns `true` when an unloaded switcher queued a typed query waiting for `session_search`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn has_requested_query() -> bool {
    PENDING_QUERY_HASH.with(|c| c.get().is_some())
}

/// Consumes the latest queued typed query hash recorded by an unloaded switcher.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn take_requested_query_hash() -> Option<u64> {
    PENDING_QUERY_HASH.with(Cell::take)
}

/// Installs the live `session_search` query hooks. On split `wasm32`, call solely from inside
/// `#[rune::split("session_search")]`; on unsplit `wasm32`, call eagerly before Frame 0.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub fn install_hooks() {
    HOOKS.with(|c| c.set(Some(SearchIndexHooks { find_cached: find_sessions_cached_inner, is_building })));
    LOAD_STATE.with(|c| c.set(HookLoadState::Ready));
    LAST_ATTEMPTED_HASH.with(|c| c.set(None));
    PENDING_QUERY_HASH.with(|c| c.set(None));
    LOAD_WAKE_SENT.with(|c| c.set(false));
}

#[cfg(target_arch = "wasm32")]
fn request_load_for_query(trimmed: &str) {
    let hash = hash_query(trimmed);
    match LOAD_STATE.with(Cell::get) {
        HookLoadState::Idle => {
            PENDING_QUERY_HASH.with(|c| c.set(Some(hash)));
            if !LOAD_WAKE_SENT.with(|c| c.replace(true))
                && let Some(wake) = REQUEST_WAKE.with(Cell::get)
            {
                wake();
            }
        }
        HookLoadState::Loading => {
            // Keep `LAST_ATTEMPTED_HASH` untouched so a query typed mid-load gets one retry
            // if the in-flight load settles transiently failed.
            let next = (LAST_ATTEMPTED_HASH.with(Cell::get) != Some(hash)).then_some(hash);
            PENDING_QUERY_HASH.with(|c| c.set(next));
        }
        HookLoadState::Failed { stale: false }
            if LAST_ATTEMPTED_HASH.with(Cell::get) != Some(hash)
                && PENDING_QUERY_HASH.with(|c| c.replace(Some(hash))) != Some(hash) =>
        {
            if let Some(wake) = REQUEST_WAKE.with(Cell::get) {
                wake();
            }
        }
        HookLoadState::Failed { .. } | HookLoadState::Ready => {}
    }
}

fn clear_open_frame(host: &mut dyn SessionSearchHost, tx: &mut Tx) {
    let was = host.switcher().open_frame;
    if matches!(was, OpenFrame::Ready) {
        return;
    }
    if matches!(was, OpenFrame::PendingArmed { .. }) {
        tx.cancel_wake(OPEN_DEFER_WAKE_KEY);
    }
    host.switcher_mut().open_frame = OpenFrame::Ready;
}

/// The sessions' and projects' cells and versions, and SessionSearch::invalidate's count.
type Version = (u64, u64, u64, u64, u64);

/// Frees a retired [`Built`] index off the UI thread on native builds via Rune's shared task pool
/// when large (`>= EAGER` rows), avoiding UI-thread stalls and dedicated OS thread spawns.
fn retire_built(built: Box<Built>) {
    #[cfg(not(target_arch = "wasm32"))]
    if built.is_large() {
        drop(rune::task::spawn("search-free", move || drop(built)));
        return;
    }
    drop(built);
}

/// What a surface searches in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The ordinary command palette's title source (`palette.ts:localSessions`); unlike
    /// the dedicated fuzzy picker it offers only titles containing the search string.
    CommandTitles,
    /// The palette's sessions, or its archived ones.
    Palette { archived: bool },
    /// A typed session search: its sessions, the archived ones among them
    /// (`session-search.tsx:30` `includeArchived`).
    Sessions,
    /// A session tab narrowed to a project (`scope.rs`): its sessions, archived or not as
    /// `archived` says (None: both).
    Project { project: String, archived: Option<bool> },
    /// Home: unarchived roots, in the project picked (none: all).
    Home { project: Option<String> },
}

pub(crate) type CachedHit = (i32, i64, Box<str>);
type CachedAnswer = (Scope, String, Version, Arc<[CachedHit]>);

#[derive(Default)]
pub struct SessionSearch {
    state: RefCell<State>,
    worker: Latest<Built>,
    /// The last answer per surface, for the frames that ask again with the same query.
    last: RefCell<Vec<CachedAnswer>>,
    /// Bumped by what changes a label without writing the sessions or projects (a worktree).
    generation: Cell<u64>,
    /// Bumped each time a background index build lands, so cached regions invalidate cleanly.
    landed: Cell<u64>,
}

impl SessionSearch {
    pub fn set_waker(&mut self, waker: Waker) {
        self.worker.set_waker(waker);
    }

    /// What the rows show changed: the next poll (or a small list's next query) builds again.
    pub fn invalidate(&self) {
        self.generation.set(self.generation.get() + 1);
    }

    /// Monotonic stamp of landed background index builds and label invalidations.
    pub fn version(&self) -> (u64, u64) {
        (self.generation.get(), self.landed.get())
    }

    /// True when no search index is built, settling, or building.
    pub fn is_empty(&self) -> bool {
        matches!(*self.state.borrow(), State::Empty)
    }

    /// True when a background build is in flight or settling, or a built index has reached
    /// [`IDLE_POLL`] and needs a poll pass to retire it.
    pub fn has_pending_work(&self) -> bool {
        let used = {
            let state = self.state.borrow();
            match &*state {
                State::Empty => return false,
                State::Building { .. } | State::Settling { .. } => return true,
                State::Ready { used, .. } => *used,
            }
        };
        Instant::now().duration_since(used) >= IDLE_POLL
    }

    /// Non-blocking export-time estimate of heap bytes held by the built index and cached answers.
    pub fn estimated_bytes(&self) -> usize {
        let built = self.state.try_borrow().ok().and_then(|s| s.built().map(Built::estimated_bytes)).unwrap_or(0);
        let last = self.last.try_borrow().map_or(0, |answers| {
            answers.iter().fold(answers.capacity().saturating_mul(std::mem::size_of::<CachedAnswer>()), |a, (scope, q, _, rows)| {
                let scope_b = match scope { Scope::Home { project: Some(p) } | Scope::Project { project: p, .. } => p.capacity(), _ => 0 };
                let rows_b = rows.iter().fold(rows.len().saturating_mul(std::mem::size_of::<CachedHit>()), |r, (_, _, id)| r.saturating_add(id.len()));
                a.saturating_add(scope_b).saturating_add(q.capacity()).saturating_add(rows_b)
            })
        });
        built.saturating_add(last)
    }
}

fn session_version(host: &dyn SessionSearchHost) -> Version {
    let (s_id, s_ver) = host.sessions_version();
    let (p_id, p_ver) = host.projects_version();
    (s_id, s_ver, p_id, p_ver, host.session_search().generation.get())
}

/// A surface of this window searches the sessions: the palette (but for commands alone), or
/// Home's search while it has focus or text.
fn is_wanted(host: &dyn SessionSearchHost) -> bool {
    let sw = host.switcher();
    let palette = sw.is_open() && sw.mode != SwitcherMode::Commands;
    palette || host.home_search_active()
}

/// A large list's index isn't built yet: a query waits for it (and the surface says so).
pub fn is_building(host: &dyn SessionSearchHost) -> bool {
    host.sessions().len() >= EAGER && host.session_search().state.borrow().built().is_none()
}

/// Switcher-side building check routed through the `wasm32` hook cell so `switcher.wasm` keeps
/// no direct static edge into `search_index::is_building`.
pub(crate) fn is_building_for_switcher(host: &dyn SwitcherHost) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(hooks) = HOOKS.with(Cell::get) {
            return (hooks.is_building)(&SwitcherSearchHost(host));
        }
        let state = LOAD_STATE.with(Cell::get);
        !matches!(state, HookLoadState::Failed { .. })
            || (matches!(state, HookLoadState::Failed { stale: false }) && has_requested_query())
    }
    #[cfg(not(target_arch = "wasm32"))]
    is_building(&SwitcherSearchHost(host))
}

fn clear_cached_answers(last: &mut Vec<CachedAnswer>) {
    last.clear();
    last.shrink_to_fit();
}

/// Keeps at most one cached answer per surface so switching `Scope::Home { project }` filters
/// does not accumulate stale entries across every project clicked.
fn same_surface(a: &Scope, b: &Scope) -> bool {
    match (a, b) {
        (Scope::Home { .. }, Scope::Home { .. }) => true,
        (Scope::Project { archived: a, .. }, Scope::Project { archived: b, .. }) => a == b,
        _ => a == b,
    }
}

/// `App::rest`: the index goes when nothing here searches and no window asked it anything
/// for `IDLE`; the next surface that searches builds it again.
pub fn rest(host: &mut dyn SessionSearchHost) {
    let event = Event::Rest { wall: Instant::now(), open: is_wanted(host) };
    let canceled = {
        let ss = host.session_search_mut();
        if let Some(Effect::Cancel(retired)) = ss.state.get_mut().step(event) {
            ss.worker.cancel();
            clear_cached_answers(ss.last.get_mut());
            if let Some(old) = retired {
                retire_built(old);
            }
            true
        } else {
            false
        }
    };
    if canceled {
        host.switcher().index_wake_due.set(None);
    }
}

/// Keeps a large list's index up: lands a build, and starts the next when the sessions changed.
pub fn poll(host: &mut dyn SessionSearchHost, now: f64, tx: &mut Tx) -> bool {
    let landed = host.session_search_mut().worker.take();
    let changed = landed.is_some();
    if let Some(built) = landed {
        let ss = host.session_search_mut();
        let retired = ss.state.get_mut().step(Event::Landed { built, now });
        ss.last.get_mut().clear();
        ss.landed.set(ss.landed.get().wrapping_add(1));
        if let Some(Effect::Retire(old)) = retired {
            retire_built(old);
        }
    }
    // After the first frame, only for lists large enough to need it, while a surface searches.
    let demand = if !is_wanted(host) {
        Demand::Closed
    } else {
        let view_run = host.view_runs();
        if view_run > 1 && host.sessions().len() >= EAGER {
            let sw = host.switcher();
            let defer_open = sw.is_open()
                && sw.mode != SwitcherMode::Commands
                && sw.query().is_empty()
                && !host.home_search_active()
                && now.is_finite()
                && match sw.open_frame {
                    OpenFrame::Ready => false,
                    OpenFrame::PendingUnarmed { view_run: opened } => view_run == opened,
                    OpenFrame::PendingArmed { view_run: opened, due, .. } => {
                        view_run == opened && due.is_finite() && now + 1e-9 < due
                    }
                };
            if defer_open { Demand::DeferOpen } else { Demand::Eager }
        } else {
            Demand::Open
        }
    };
    if demand != Demand::DeferOpen {
        clear_open_frame(host, tx);
    }
    // `State::Empty` ignores closed polls; skip version reads and `Instant::now()`.
    if !changed && demand == Demand::Closed && host.session_search().is_empty() {
        host.switcher().set_index_wake(None, tx);
        return false;
    }
    let version = session_version(host);
    let effect = host.session_search_mut().state.get_mut().step(Event::Poll { version, now, wall: Instant::now(), demand });
    if !matches!(effect, Some(Effect::WakeNext)) {
        clear_open_frame(host, tx);
    }
    let mut settle_due = None;
    match effect {
        Some(Effect::Build) => {
            let snapshot = session_snapshot(host);
            // The index is the server's: whichever of its windows turns next lands it.
            let waker = host.peer_waker();
            let ss = host.session_search_mut();
            if let Some(w) = waker {
                ss.worker.set_waker(w);
            }
            ss.worker.request(snapshot, |s| Built::from(s, true));
        }
        Some(Effect::WakeAt(due)) => settle_due = Some(due),
        Some(Effect::WakeNext) => match host.switcher().open_frame {
            OpenFrame::PendingUnarmed { view_run: opened } => {
                let due = now + OPEN_DEFER_MAX_WAIT;
                let wake_at = (now + OPEN_DEFER_DELAY).min(due);
                tx.wake_at_key(OPEN_DEFER_WAKE_KEY, wake_at);
                host.switcher_mut().open_frame = OpenFrame::PendingArmed { view_run: opened, due, wake_at };
            }
            OpenFrame::PendingArmed { view_run: opened, due, wake_at } if now + 1e-9 >= wake_at => {
                let next_wake = (now + OPEN_DEFER_DELAY).min(due);
                tx.wake_at_key(OPEN_DEFER_WAKE_KEY, next_wake);
                host.switcher_mut().open_frame = OpenFrame::PendingArmed { view_run: opened, due, wake_at: next_wake };
            }
            OpenFrame::Ready | OpenFrame::PendingArmed { .. } => {}
        },
        Some(Effect::Cancel(retired)) => {
            let ss = host.session_search_mut();
            ss.worker.cancel();
            clear_cached_answers(ss.last.get_mut());
            if let Some(old) = retired {
                retire_built(old);
            }
        }
        Some(Effect::Retire(old)) => retire_built(old),
        None => {}
    }
    if settle_due.is_none()
        && matches!(demand, Demand::Eager | Demand::DeferOpen)
        && let State::Settling { due, .. } = &*host.session_search().state.borrow()
        && now < *due
    {
        settle_due = Some(*due);
    }
    host.switcher().set_index_wake(settle_due, tx);
    changed
}

/// Shared handle to cached session ids for `q` in `scope`, with each one's score and recency:
/// from the index as last built (a small list builds it here first). Uses `Arc` so [`SessionSearch`]
/// keeps its `Send` auto-trait and callers share cached hits in `O(1)` without cloning `Box<str>` ids.
fn find_sessions_cached_inner(
    host: &dyn SessionSearchHost,
    scope: Scope,
    q: &str,
    limit: usize,
    recent: Option<RecentSessionsFn>,
) -> Arc<[CachedHit]> {
    let ss = host.session_search();
    let version = session_version(host);
    let empty = q.trim().is_empty();
    let small = host.sessions().len() < EAGER;
    let stale = ss.state.borrow().built().is_none_or(|b| b.version != version);
    if stale && !empty && small {
        let built = Built::from(session_snapshot(host), false);
        let retired = ss.state.borrow_mut().step(Event::BuiltHere { built, now: host.clock(), wall: Instant::now() });
        ss.last.borrow_mut().clear();
        if let Some(Effect::Retire(old)) = retired {
            retire_built(old);
        }
    }
    ss.state.borrow_mut().step(Event::Asked { wall: Instant::now() });
    // Skip reading a stale `Built` on empty queries for small lists so we never rebuild
    // `session_snapshot` on the open frame and still return fresh `recent_sessions`.
    let use_built = !(empty && stale && small);
    let answer_version = if use_built { ss.state.borrow().built().map_or(version, |b| b.version) } else { version };
    let cached = ss
        .last
        .borrow()
        .iter()
        .find(|(s, query, ver, _)| *s == scope && query == q && *ver == answer_version)
        .map(|(_, _, _, hits)| Arc::clone(hits));
    if let Some(hits) = cached {
        return hits;
    }
    // The index borrow ends with this statement, so it never spans the recency fallback.
    let indexed = if use_built { ss.state.borrow().built().map(|b| b.query(&scope, q, limit)) } else { None };
    let hits: Arc<[CachedHit]> = Arc::from(match (indexed, &scope) {
        (Some(hits), _) => hits,
        (None, Scope::Palette { archived }) if empty => {
            let Some(fallback) = recent else { return Arc::from(Vec::new()) };
            fallback(host, *archived, limit)
        }
        (None, Scope::CommandTitles | Scope::Sessions) if empty => {
            let Some(fallback) = recent else { return Arc::from(Vec::new()) };
            fallback(host, false, limit)
        }
        (None, _) => Vec::new(),
    });
    let mut last = ss.last.borrow_mut();
    last.retain(|(s, _, _, _)| !same_surface(s, &scope));
    last.push((scope, q.to_owned(), answer_version, Arc::clone(&hits)));
    hits
}

/// Switcher-side cached query routed through the `wasm32` hook cell so `switcher.wasm` keeps
/// no direct static edge into the index builder/query implementation; serves `recent_sessions`
/// for empty queries while unloaded, passes it as the fallback callback once loaded, and
/// schedules a chunk load on non-empty queries.
pub(crate) fn find_sessions_cached(host: &dyn SwitcherHost, scope: Scope, q: &str, limit: usize) -> Arc<[CachedHit]> {
    #[cfg(target_arch = "wasm32")]
    {
        let adapter = SwitcherSearchHost(host);
        if let Some(hooks) = HOOKS.with(Cell::get) {
            return (hooks.find_cached)(&adapter, scope, q, limit, Some(recent_sessions));
        }
        let trimmed = q.trim();
        if trimmed.is_empty() {
            if LOAD_STATE.with(Cell::get) == HookLoadState::Loading {
                PENDING_QUERY_HASH.with(|c| c.set(None));
            }
            let rows = match scope {
                Scope::Palette { archived } => recent_sessions(&adapter, archived, limit),
                Scope::CommandTitles | Scope::Sessions => recent_sessions(&adapter, false, limit),
                Scope::Project { .. } | Scope::Home { .. } => Vec::new(),
            };
            return Arc::from(rows);
        }
        request_load_for_query(trimmed);
        Arc::from(Vec::new())
    }
    #[cfg(not(target_arch = "wasm32"))]
    find_sessions_cached_inner(&SwitcherSearchHost(host), scope, q, limit, Some(recent_sessions))
}

/// Session ids for `q` in `scope`, with each one's score and recency: from the index as last
/// built (a small list builds it here first). On `wasm32`, an unindexed empty query returns
/// empty without invoking `recent_sessions` so the scan stays inside `switcher` (palette callers
/// use `find_sessions_cached`, and `Scope::Home` already returns empty).
pub fn find_sessions(host: &dyn SessionSearchHost, scope: Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> {
    #[cfg(target_arch = "wasm32")]
    let recent: Option<RecentSessionsFn> = None;
    #[cfg(not(target_arch = "wasm32"))]
    let recent: Option<RecentSessionsFn> = Some(recent_sessions);
    find_sessions_cached_inner(host, scope, q, limit, recent).to_vec()
}

/// `id`'s session as it is now, if it is still a root.
pub fn search_session<'a>(host: &'a dyn SwitcherHost, id: &str) -> Option<&'a SessionInfo> {
    host.session(id).filter(|s| s.parent.is_none())
}
