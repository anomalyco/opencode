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

use opencode_kit::model::SessionInfo;
use rune::time::Instant;
use rune::{Latest, Tx, WakeKey, Waker};

use crate::{OpenFrame, SwitcherHost, SwitcherMode};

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

fn clear_open_frame(host: &mut dyn SwitcherHost, tx: &mut Tx) {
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

fn session_version(host: &dyn SwitcherHost) -> Version {
    let (s_id, s_ver) = host.sessions_version();
    let (p_id, p_ver) = host.projects_version();
    (s_id, s_ver, p_id, p_ver, host.session_search().generation.get())
}

/// A surface of this window searches the sessions: the palette (but for commands alone), or
/// Home's search while it has focus or text.
fn is_wanted(host: &dyn SwitcherHost) -> bool {
    let sw = host.switcher();
    let palette = sw.is_open() && sw.mode != SwitcherMode::Commands;
    palette || host.home_search_active()
}

/// A large list's index isn't built yet: a query waits for it (and the surface says so).
pub fn is_building(host: &dyn SwitcherHost) -> bool {
    host.sessions().len() >= EAGER && host.session_search().state.borrow().built().is_none()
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
pub fn rest(host: &mut dyn SwitcherHost) {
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
pub fn poll(host: &mut dyn SwitcherHost, now: f64, tx: &mut Tx) -> bool {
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
pub(crate) fn find_sessions_cached(host: &dyn SwitcherHost, scope: Scope, q: &str, limit: usize) -> Arc<[CachedHit]> {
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
    // The index borrow ends with this statement, so it never spans `recent_sessions`.
    let indexed = if use_built { ss.state.borrow().built().map(|b| b.query(&scope, q, limit)) } else { None };
    let hits: Arc<[CachedHit]> = Arc::from(match (indexed, &scope) {
        (Some(hits), _) => hits,
        (None, Scope::Palette { archived }) if empty => recent_sessions(host, *archived, limit),
        (None, Scope::CommandTitles | Scope::Sessions) if empty => recent_sessions(host, false, limit),
        (None, _) => Vec::new(),
    });
    let mut last = ss.last.borrow_mut();
    last.retain(|(s, _, _, _)| !same_surface(s, &scope));
    last.push((scope, q.to_owned(), answer_version, Arc::clone(&hits)));
    hits
}

/// Session ids for `q` in `scope`, with each one's score and recency: from the index as last
/// built (a small list builds it here first).
pub fn find_sessions(host: &dyn SwitcherHost, scope: Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> {
    find_sessions_cached(host, scope, q, limit).to_vec()
}

/// `id`'s session as it is now, if it is still a root.
pub fn search_session<'a>(host: &'a dyn SwitcherHost, id: &str) -> Option<&'a SessionInfo> {
    host.session(id).filter(|s| s.parent.is_none())
}
