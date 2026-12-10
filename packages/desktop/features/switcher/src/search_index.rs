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
use std::collections::HashMap;
use std::time::Duration;

use opencode_kit::model::SessionInfo;
use opencode_search::SearchArena;
use rune::time::Instant;
use rune::{Latest, Tx, Waker};

use crate::{SwitcherHost, SwitcherMode};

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
    /// Home: unarchived roots, in the project picked (none: all).
    Home { project: Option<String> },
}

#[derive(Clone, Copy)]
struct Row {
    active_ms: i64,
    archived: bool,
    automation: bool,
    /// Index into `Built::projects`; `u32::MAX` for none.
    project: u32,
}

/// The sessions as the UI thread copied them: each root's `title\0project` end to end, and its
/// id packed into one contiguous buffer (`id_data` + `id_ends`) to avoid per-session heap
/// allocations on the UI thread and inside `Built`.
/// An id is never matched: official matches a palette query against titles (`shell/commands/palette.ts:439-440`,
/// and the server's `title LIKE`, `core/src/session/store.ts:162`) and Home's against title and project
/// (`home/sessions/search.ts:80`); only Home looks a whole typed id up (`lookup`).
struct Snapshot {
    version: Version,
    text: String,
    id_data: String,
    id_ends: Vec<u32>,
    ends: Vec<u32>,
    rows: Vec<Row>,
    projects: Vec<Box<str>>,
}

type FirstLetterIndex = Box<[Box<[(i32, i64, u32)]>; 26]>;
type CachedAnswer = (Scope, String, Vec<(i32, i64, Box<str>)>);

pub(crate) struct Built {
    version: Version,
    id_data: Box<str>,
    id_ends: Box<[u32]>,
    rows: Box<[Row]>,
    projects: Box<[Box<str>]>,
    arena: SearchArena,
    /// Newest first, automations left out: `[unarchived, archived]`.
    recent: [Box<[u32]>; 2],
    /// The palette's best rows for each first letter typed (unarchived), made on the worker so a
    /// one-letter query doesn't rank every row on the key.
    first: Option<FirstLetterIndex>,
}

impl Built {
    fn from(s: Snapshot, prepare: bool) -> Self {
        let mut arena = SearchArena::default();
        let mut start = 0;
        for &end in &s.ends {
            arena.push(&s.text[start..end as usize]);
            start = end as usize;
        }
        arena.compact();
        let mut order: Vec<u32> = (0..s.rows.len() as u32).filter(|&i| !s.rows[i as usize].automation).collect();
        order.sort_unstable_by_key(|&i| std::cmp::Reverse(s.rows[i as usize].active_ms));
        let recent = [false, true].map(|archived| {
            order
                .iter()
                .copied()
                .filter(|&i| s.rows[i as usize].archived == archived)
                .take(RECENT)
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        let mut built = Built {
            version: s.version,
            id_data: s.id_data.into_boxed_str(),
            id_ends: s.id_ends.into_boxed_slice(),
            rows: s.rows.into_boxed_slice(),
            projects: s.projects.into_boxed_slice(),
            arena,
            recent,
            first: None,
        };
        if prepare {
            let scope = Scope::Palette { archived: false };
            built.first = Some(Box::new(std::array::from_fn(|i| {
                let letter = char::from(b'a' + i as u8).to_string();
                built
                    .rank(&scope, &letter, FIRST)
                    .into_iter()
                    .map(|(score, updated, row)| (score, updated, row as u32))
                    .collect::<Vec<_>>()
                    .into_boxed_slice()
            })));
        }
        built
    }

    fn estimated_bytes(&self) -> usize {
        use std::mem::size_of;
        let projects = self.projects.iter().fold(
            self.projects.len().saturating_mul(size_of::<Box<str>>()),
            |a, p| a.saturating_add(p.len()),
        );
        let first = self.first.as_deref().map_or(0, |arr| {
            arr.iter().fold(size_of::<[Box<[(i32, i64, u32)]>; 26]>(), |a, b| {
                a.saturating_add(b.len().saturating_mul(size_of::<(i32, i64, u32)>()))
            })
        });
        self.id_data.len()
            .saturating_add(self.id_ends.len().saturating_mul(size_of::<u32>()))
            .saturating_add(self.rows.len().saturating_mul(size_of::<Row>()))
            .saturating_add(projects)
            .saturating_add(self.arena.allocated_bytes())
            .saturating_add(self.recent[0].len().saturating_add(self.recent[1].len()).saturating_mul(size_of::<u32>()))
            .saturating_add(first)
    }

    fn id(&self, i: usize) -> &str {
        let start = i.checked_sub(1).map_or(0, |p| self.id_ends[p] as usize);
        &self.id_data[start..self.id_ends[i] as usize]
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_large(&self) -> bool {
        self.rows.len() >= EAGER
    }

    /// Up to `limit` session ids for `q` in `scope`, best first (newest first for an empty query).
    fn query(&self, scope: &Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> {
        if q.trim().is_empty() {
            // Recent rows never list an archived session (`palette.ts:435-441`).
            let archived = match scope {
                Scope::CommandTitles | Scope::Sessions => false,
                Scope::Palette { archived } => *archived,
                Scope::Home { .. } => return Vec::new(),
            };
            return self.recent[usize::from(archived)].iter().take(limit).map(|&i| (0, self.rows[i as usize].active_ms, self.id(i as usize).into())).collect();
        }
        // One letter of a session search: the prepared rows, and the archived ones ranked here
        // (a row that isn't archived is passed over before it is scored), best first.
        if let (Scope::Sessions, Some(_), [b]) = (scope, &self.first, q.trim().as_bytes())
            && b.is_ascii_alphabetic()
            && limit <= FIRST
        {
            let mut hits = self.query(&Scope::Palette { archived: false }, q, limit);
            hits.extend(self.query(&Scope::Palette { archived: true }, q, limit));
            hits.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)));
            return hits;
        }
        if let (Scope::Palette { archived: false } | Scope::CommandTitles, Some(first), [b]) = (scope, &self.first, q.trim().as_bytes())
            && b.is_ascii_alphabetic()
            && limit <= FIRST
        {
            return first[usize::from(b.to_ascii_lowercase() - b'a')]
                .iter()
                .take(limit)
                .map(|&(score, updated, row)| (score, updated, self.id(row as usize).into()))
                .collect();
        }
        self.rank(scope, q, limit).into_iter().map(|(score, updated, i)| (score, updated, self.id(i).into())).collect()
    }

    fn rank(&self, scope: &Scope, q: &str, limit: usize) -> Vec<(i32, i64, usize)> {
        let project = match scope {
            Scope::Home { project: Some(p) } => Some(self.projects.iter().position(|x| &**x == p).map_or(u32::MAX - 1, |i| i as u32)),
            _ => None,
        };
        let within = |r: &Row| match scope {
            Scope::CommandTitles => !r.archived,
            Scope::Palette { archived } => r.archived == *archived,
            Scope::Sessions => true,
            Scope::Home { .. } => !r.archived && project.is_none_or(|p| r.project == p),
        };
        // The palette matches titles; Home titles and projects.
        let context = |i: usize| within(&self.rows[i]).then(|| (0, self.rows[i].active_ms));
        match scope {
            Scope::CommandTitles => self.arena.ranked_titles(q, limit, context),
            Scope::Palette { .. } | Scope::Sessions => self.arena.ranked_scored_in(q, limit, 1, context),
            Scope::Home { .. } => self.arena.ranked_scored_in(q, limit, 2, context),
        }
    }
}

/// The index's life: none yet (or freed); a build out on the worker (answering from the last one
/// meanwhile); built; or built and waiting out `SETTLE` before the next build. `used`: when a
/// surface last asked it something, by the wall clock (a window rests 10 s after its last frame,
/// while the app clock stands still).
#[derive(Default)]
enum State {
    #[default]
    Empty,
    Building { shown: Option<Built>, used: Instant },
    Ready { built: Built, at: f64, used: Instant },
    Settling { built: Built, due: f64, used: Instant },
}

/// How strongly the polling window needs the shared session index.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Demand {
    /// No search surface is open in this window.
    Closed,
    /// A search surface is open, below `EAGER` roots (keep warm; do not schedule a worker build).
    Open,
    /// A search surface is open after frame 1 with at least `EAGER` roots (build/refresh eagerly).
    Eager,
}

enum Event {
    /// A poll: the sessions' version now and this window's [`Demand`].
    Poll { version: Version, now: f64, wall: Instant, demand: Demand },
    Landed { built: Built, now: f64 },
    /// A small list's query built it in place.
    BuiltHere { built: Built, now: f64, wall: Instant },
    /// A surface asked it something.
    Asked { wall: Instant },
    /// The window rests; `open` is whether a search surface is currently open in this window.
    Rest { wall: Instant, open: bool },
}

enum Effect {
    Build,
    WakeAt(f64),
    /// The index went: cancel any in-flight build, clear cached answers, and drop the old index.
    Cancel(Option<Box<Built>>),
    /// Drop a replaced index outside the state transition.
    Retire(Box<Built>),
}

impl State {
    fn built(&self) -> Option<&Built> {
        match self {
            State::Empty => None,
            State::Building { shown, .. } => shown.as_ref(),
            State::Ready { built, .. } | State::Settling { built, .. } => Some(built),
        }
    }

    fn into_built(self) -> Option<Box<Built>> {
        match self {
            State::Empty => None,
            State::Building { shown, .. } => shown.map(Box::new),
            State::Ready { built, .. } | State::Settling { built, .. } => Some(Box::new(built)),
        }
    }

    fn step(&mut self, event: Event) -> Option<Effect> {
        match (std::mem::take(self), event) {
            (State::Empty, Event::Poll { demand: Demand::Eager, wall, .. }) => {
                *self = State::Building { shown: None, used: wall };
                Some(Effect::Build)
            }
            (State::Ready { built, at, .. }, Event::Poll { version, now, wall, demand: Demand::Eager }) if built.version != version => {
                if now >= at + SETTLE {
                    *self = State::Building { shown: Some(built), used: wall };
                    Some(Effect::Build)
                } else {
                    let due = at + SETTLE;
                    *self = State::Settling { built, due, used: wall };
                    Some(Effect::WakeAt(due))
                }
            }
            (State::Settling { built, due, .. }, Event::Poll { now, wall, demand: Demand::Eager, .. }) if now >= due => {
                *self = State::Building { shown: Some(built), used: wall };
                Some(Effect::Build)
            }
            (mut state, Event::Poll { wall, demand: Demand::Open | Demand::Eager, .. }) => {
                if let State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. } = &mut state {
                    *used = wall;
                }
                *self = state;
                None
            }
            (old @ (State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. }), Event::Poll { wall, demand: Demand::Closed, .. })
                if wall.duration_since(used) >= IDLE_POLL =>
            {
                Some(Effect::Cancel(old.into_built()))
            }
            (State::Building { shown, used }, Event::Landed { built, now }) => {
                *self = State::Ready { built, at: now, used };
                shown.map(|b| Effect::Retire(Box::new(b)))
            }
            (old, Event::BuiltHere { built, now, wall }) => {
                let used = match &old {
                    State::Empty => wall,
                    State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. } => *used,
                };
                *self = State::Ready { built, at: now, used };
                old.into_built().map(Effect::Retire)
            }
            (mut state, Event::Asked { wall }) => {
                if let State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. } = &mut state {
                    *used = wall;
                }
                *self = state;
                None
            }
            (old @ (State::Building { used, .. } | State::Ready { used, .. } | State::Settling { used, .. }), Event::Rest { wall, open: false })
                if wall.duration_since(used) >= IDLE =>
            {
                Some(Effect::Cancel(old.into_built()))
            }
            (state, _) => {
                *self = state;
                None
            }
        }
    }
}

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
            answers.iter().fold(answers.capacity().saturating_mul(std::mem::size_of::<CachedAnswer>()), |a, (scope, q, rows)| {
                let scope_b = match scope { Scope::Home { project: Some(p) } => p.capacity(), _ => 0 };
                let rows_b = rows.iter().fold(rows.capacity().saturating_mul(std::mem::size_of::<(i32, i64, Box<str>)>()), |r, (_, _, id)| r.saturating_add(id.len()));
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
        _ => a == b,
    }
}

/// `App::rest`: the index goes when nothing here searches and no window asked it anything
/// for `IDLE`; the next surface that searches builds it again.
pub fn rest(host: &mut dyn SwitcherHost) {
    let event = Event::Rest { wall: Instant::now(), open: is_wanted(host) };
    let ss = host.session_search_mut();
    if let Some(Effect::Cancel(retired)) = ss.state.get_mut().step(event) {
        ss.worker.cancel();
        clear_cached_answers(ss.last.get_mut());
        if let Some(old) = retired {
            retire_built(old);
        }
    }
}

/// The newest `limit` roots, for an empty query while a large list's index builds: one pass
/// over the sessions (about 1 ms at 100,000), kept for the frames after it.
fn recent_sessions(host: &dyn SwitcherHost, archived: bool, limit: usize) -> Vec<(i32, i64, Box<str>)> {
    let mut rows: Vec<(i64, &str)> = host
        .sessions()
        .iter()
        .filter(|s| s.parent.is_none() && s.archived.is_some() == archived && !crate::is_automation(&s.title))
        .map(|s| (host.session_active_ms(s), s.id.as_str()))
        .collect();
    if limit < rows.len() {
        rows.select_nth_unstable_by_key(limit, |r| std::cmp::Reverse(r.0));
        rows.truncate(limit);
    }
    rows.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    rows.into_iter().map(|(active, id)| (0, active, id.into())).collect()
}

/// The roots as the worker needs them. About 2-3 ms at 100,000 roots, once per build.
fn session_snapshot(host: &dyn SwitcherHost) -> Snapshot {
    let mut labels: HashMap<(&str, &str), (String, u32)> = HashMap::new();
    let mut projects: Vec<Box<str>> = Vec::new();
    let root_count = host.sessions().iter().filter(|s| s.parent.is_none()).count();
    let mut text = String::with_capacity(root_count.saturating_mul(64));
    let mut id_data = String::with_capacity(root_count.saturating_mul(32));
    let mut id_ends = Vec::with_capacity(root_count);
    let mut ends = Vec::with_capacity(root_count);
    let mut rows = Vec::with_capacity(root_count);
    for s in host.sessions().iter().filter(|s| s.parent.is_none()) {
        let (label, project) = labels.entry((s.project.as_str(), s.directory.as_str())).or_insert_with(|| {
            let project = host.project_for_session(s).map_or(u32::MAX, |p| match projects.iter().position(|x| x.as_ref() == p.id) {
                Some(i) => i as u32,
                None => {
                    projects.push(p.id.as_str().into());
                    projects.len() as u32 - 1
                }
            });
            (crate::project_label(host, s), project)
        });
        let title = opencode_ui::style::single_line_title(&s.title, opencode_i18n::t!("rune.session.untitled"));
        let Some(id_end) = id_data.len().checked_add(s.id.len()).and_then(|n| u32::try_from(n).ok()) else {
            break;
        };
        let Some(text_end) = text
            .len()
            .checked_add(title.len())
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_add(label.len()))
            .and_then(|n| u32::try_from(n).ok())
        else {
            break;
        };
        text.push_str(&title);
        text.push('\0');
        text.push_str(label);
        id_data.push_str(&s.id);
        id_ends.push(id_end);
        ends.push(text_end);
        rows.push(Row { active_ms: host.session_active_ms(s), archived: s.archived.is_some(), automation: crate::is_automation(&s.title), project: *project });
    }
    Snapshot { version: session_version(host), text, id_data, id_ends, ends, rows, projects }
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
    } else if host.view_runs() > 1 && host.sessions().len() >= EAGER {
        Demand::Eager
    } else {
        Demand::Open
    };
    let version = session_version(host);
    let effect = host.session_search_mut().state.get_mut().step(Event::Poll { version, now, wall: Instant::now(), demand });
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
        Some(Effect::WakeAt(due)) => tx.wake_at(due),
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
    changed
}

/// Session ids for `q` in `scope`, with each one's score and recency: from the index as last
/// built (a small list builds it here first).
pub fn find_sessions(host: &dyn SwitcherHost, scope: Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> {
    let ss = host.session_search();
    let version = session_version(host);
    let stale = ss.state.borrow().built().is_none_or(|b| b.version != version);
    if stale && host.sessions().len() < EAGER {
        let built = Built::from(session_snapshot(host), false);
        let retired = ss.state.borrow_mut().step(Event::BuiltHere { built, now: host.clock(), wall: Instant::now() });
        ss.last.borrow_mut().clear();
        if let Some(Effect::Retire(old)) = retired {
            retire_built(old);
        }
    }
    ss.state.borrow_mut().step(Event::Asked { wall: Instant::now() });
    let cached = ss.last.borrow().iter().find(|(s, query, _)| *s == scope && query == q).map(|(_, _, hits)| hits.clone());
    if let Some(hits) = cached {
        return hits;
    }
    // The index borrow ends with this statement, so it never spans `recent_sessions`.
    let indexed = ss.state.borrow().built().map(|b| b.query(&scope, q, limit));
    let hits = match (indexed, &scope) {
        (Some(hits), _) => hits,
        (None, Scope::Palette { archived }) if q.trim().is_empty() => recent_sessions(host, *archived, limit),
        (None, Scope::CommandTitles | Scope::Sessions) if q.trim().is_empty() => recent_sessions(host, false, limit),
        (None, _) => Vec::new(),
    };
    let mut last = ss.last.borrow_mut();
    last.retain(|(s, _, _)| !same_surface(s, &scope));
    last.push((scope, q.to_owned(), hits.clone()));
    hits
}

/// `id`'s session as it is now, if it is still a root.
pub fn search_session<'a>(host: &'a dyn SwitcherHost, id: &str) -> Option<&'a SessionInfo> {
    host.session(id).filter(|s| s.parent.is_none())
}
