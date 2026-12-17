//! Full text (better-search.md tier 2): message text kept on this device, searched by the storage
//! lane's tables (`opencode_storage::native::search`, STORAGE-4). They hold the copy of each
//! recently shown session (its last 200 messages), every tab's draft and the queued prompts, and
//! answer a query with up to 250 of the newest rows that match; `opencode_search::fulltext` ranks
//! them, two at most a session. The palette and Home's search each keep one, which asks for a
//! query of two characters or more; the newest question wins (`SearchSurface`).
//!
//! A profile without the tables (schema 2 off, `RUNE_STORAGE_V2`; storage in memory; the browser)
//! answers each question with an error: the palette and Home then search what official's do
//! (titles; Home's projects too), so they announce nothing.

use std::borrow::Cow;
#[cfg(target_arch = "wasm32")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::model::{Project, SessionInfo};
use opencode_search::SearchFold;
use opencode_search::fulltext::{Kind, Snippet};
use opencode_storage::Storage;

mod plain;
mod rank;
mod state;

use plain::collapse_ws;
use rank::{Stored, fulltext_rank};
pub use state::{ArchivedMode, QueryScope};
use state::{Coverage, Effect, Event, Last, ScopeRef, State};

/// The fewest characters a question has: one letter matches nearly every message.
const MIN_CHARS: usize = 2;
/// Rows a surface shows from full text, after its title matches.
pub const ROWS: usize = 20;

/// Object-safe host boundary for local full-text message search across the palette and Home surfaces.
pub trait FulltextHost: opencode_kernel::AppEnv {
    fn fulltext(&self) -> &Surfaces;
    fn fulltext_mut(&mut self) -> &mut Surfaces;

    /// Raw search query currently active on `which` (`""` when closed or not searching).
    fn surface_query(&self, which: Surface) -> &str;
    /// Active server key string (matches `search_meta.server`).
    fn active_server_key(&self) -> &str;
    /// Server key string searched by `which` (defaults to [`Self::active_server_key`]).
    fn surface_server_key(&self, which: Surface) -> Cow<'_, str> {
        let _ = which;
        Cow::Borrowed(self.active_server_key())
    }
    /// Whether the palette is currently searching archived sessions.
    fn palette_archived(&self) -> bool {
        false
    }
    /// Which archived states `which` is currently searching.
    fn surface_archived(&self, which: Surface) -> ArchivedMode {
        match which {
            Surface::Palette if self.palette_archived() => ArchivedMode::ArchivedOnly,
            Surface::Palette | Surface::Home => ArchivedMode::ActiveOnly,
        }
    }
    /// Active session id when it belongs to `server`.
    fn active_session_id_for(&self, server: &str) -> Option<&str> {
        (self.active_server_key() == server).then(|| self.active_session_id()).flatten()
    }
    /// Selected Home project id filter, if any.
    fn home_selected_id(&self) -> Option<String> {
        None
    }
    /// Selected Home project `(id, normalized_dir)` filter on `server`, if any.
    fn home_selected_for(&mut self, server: &str) -> Option<(String, Option<String>)> {
        (self.active_server_key() == server)
            .then(|| self.home_selected_id().map(|id| (id, None)))
            .flatten()
    }
    /// Normalizes a project directory for equality checks within a [`QueryScope`].
    fn project_dir_key<'a>(&self, dir: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(opencode_kit::path::trim(dir.trim()))
    }
    /// Runs `op` with `root_of`, `session`, `search_session`, and `project_for_session` scoped to
    /// `server` when it has a checked-out or parked window half. Returns `true` when `op` ran.
    fn with_server_scope(&mut self, server: &str, op: &mut dyn FnMut(&dyn FulltextHost)) -> bool;

    fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        id
    }
    fn session(&self, id: &str) -> Option<&SessionInfo>;
    fn search_session(&self, id: &str) -> Option<&SessionInfo>;
    fn project_for_session(&self, session: &SessionInfo) -> Option<&Project>;
    /// Fallback `(title, directory)` from an open tab matching `session_id` with a non-empty title.
    fn tab_title_and_dir(&self, session_id: &str) -> Option<(&str, &str)> {
        let _ = session_id;
        None
    }
    /// Fallback `(title, directory)` from an open non-draft tab on `server` matching `session_id`.
    fn tab_title_and_dir_for(&self, server: &str, session_id: &str) -> Option<(&str, &str)> {
        let _ = server;
        self.tab_title_and_dir(session_id)
    }

    /// Runs `op` against the process's [`Storage`] instance (immediately if open, else queued).
    fn with_storage(&self, op: Box<dyn FnOnce(&Storage) + Send>);
}

/// A ranked row: the session, what matched and its line of context.
#[derive(Clone, Debug)]
pub struct Row {
    pub session: String,
    pub kind: Kind,
    /// The message that matched, when it's one of the session's (not a draft or a queued prompt).
    pub message: Option<String>,
    pub snippet: Snippet,
    /// The session's other rows that matched, left out.
    pub more: usize,
    /// The session as its tab (or storage) last saw it, when the list doesn't have it: offline, a
    /// session older than the loaded pages.
    pub fallback: Option<SessionInfo>,
}

/// What a surface shows from full text.
#[derive(Clone)]
pub enum Shown {
    Nothing,
    Rows(Arc<[Row]>),
    /// The profile has no search tables: message text isn't searched.
    Off,
}

/// The storage lane's answer to `(query, scope)`, as it lands.
struct Landed {
    generation: u64,
    query: String,
    scope: QueryScope,
    hits: Result<(Coverage, Vec<Stored>), String>,
}

/// Which surface asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Palette,
    Home,
}

fn same_shown(a: &Shown, b: &Shown) -> bool {
    match (a, b) {
        (Shown::Nothing, Shown::Nothing) | (Shown::Off, Shown::Off) => true,
        (Shown::Rows(ra), Shown::Rows(rb)) => Arc::ptr_eq(ra, rb),
        _ => false,
    }
}

#[derive(Default)]
pub struct FullText {
    state: State,
    /// True after [`Surfaces::stage`] until the first poll binds the surface's active scope.
    staged: bool,
    /// Monotonic counter incremented strictly when this surface's displayed rows/state change,
    /// never on no-op polls or transitions that retain the previous displayed rows.
    displayed_rev: u64,
    /// Answers from the storage thread, for the window's next poll.
    inbox: Arc<Mutex<Vec<Landed>>>,
    /// Lock-free flag mirroring `!inbox.is_empty()` so idle checks avoid locking the inbox mutex.
    has_inbox: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    surface: opencode_storage::native::search::SearchSurface,
    #[cfg(target_arch = "wasm32")]
    generation: AtomicU64,
}

impl FullText {
    fn is_current(&self, generation: u64) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.surface.current(generation)
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.generation.load(Ordering::Acquire) == generation
        }
    }

    fn cancel(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.surface.cancel();
        #[cfg(target_arch = "wasm32")]
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn step(&mut self, event: Event) -> Option<Effect> {
        let before = self.state.shown();
        let effect = self.state.step(event);
        if effect.is_some() {
            self.staged = false;
        }
        let after = self.state.shown();
        if !same_shown(&before, &after) {
            self.displayed_rev = self.displayed_rev.wrapping_add(1);
        }
        effect
    }
}

#[derive(Default)]
pub struct Surfaces {
    palette: FullText,
    home: FullText,
}

impl Surfaces {
    fn get(&self, which: Surface) -> &FullText {
        match which {
            Surface::Palette => &self.palette,
            Surface::Home => &self.home,
        }
    }

    fn get_mut(&mut self, which: Surface) -> &mut FullText {
        match which {
            Surface::Palette => &mut self.palette,
            Surface::Home => &mut self.home,
        }
    }

    pub fn shown(&self, which: Surface) -> Shown {
        self.get(which).state.shown()
    }

    /// Monotonic revision incremented only when `which`'s displayed results change.
    pub fn displayed_rev(&self, which: Surface) -> u64 {
        self.get(which).displayed_rev
    }

    /// True when neither full-text surface has an active/answered query or queued reply to drain.
    pub fn is_idle(&self) -> bool {
        matches!(self.palette.state, State::Idle)
            && matches!(self.home.state, State::Idle)
            && !self.palette.has_inbox.load(Ordering::Acquire)
            && !self.home.has_inbox.load(Ordering::Acquire)
    }

    pub fn indexing_history(&self, which: Surface) -> bool {
        matches!(self.get(which).state, State::Answered { coverage: Coverage::Partial, .. } | State::Asking { shown: Last::Rows(_, Coverage::Partial), .. })
    }

    pub fn rows(&self, which: Surface) -> &[Row] {
        match &self.get(which).state {
            State::Asking { shown: Last::Rows(rows, _), .. } | State::Answered { rows, .. } => rows,
            _ => &[],
        }
    }

    /// Shows `rows` on `which` as the whole answer for `query`, as if storage had found them
    /// (stories and fixtures, which have no search tables).
    pub fn stage(&mut self, which: Surface, query: &str, rows: Vec<Row>) {
        let ft = self.get_mut(which);
        ft.cancel();
        ft.state = State::Answered {
            query: query.to_owned(),
            scope: QueryScope::default(),
            rows: Arc::from(rows),
            coverage: Coverage::Complete,
        };
        ft.staged = true;
        ft.displayed_rev = ft.displayed_rev.wrapping_add(1);
    }

    pub fn row(&self, which: Surface, id: &str) -> Option<(Arc<[Row]>, usize)> {
        let Shown::Rows(rows) = self.shown(which) else { return None };
        let at = rows.iter().position(|r| r.session == id)?;
        Some((rows, at))
    }
}

/// What `which` shows from full text for its query now.
pub fn fulltext(host: &dyn FulltextHost, which: Surface) -> Shown {
    host.fulltext().shown(which)
}

pub fn indexing_history(host: &dyn FulltextHost, which: Surface) -> bool {
    host.fulltext().indexing_history(which)
}

/// The query each surface searches now, empty while it searches nothing.
fn fulltext_query(host: &dyn FulltextHost, which: Surface) -> Cow<'_, str> {
    collapse_ws(host.surface_query(which))
}

/// Asks each surface's question when its query changed, and lands the answers: true when
/// what shows changed.
pub fn poll_fulltext(host: &mut dyn FulltextHost) -> bool {
    let mut changed = false;
    for which in [Surface::Palette, Surface::Home] {
        let (has_inbox, q_short, staged) = {
            let q = fulltext_query(host, which);
            let ft = host.fulltext().get(which);
            let has_inbox = ft.has_inbox.load(Ordering::Acquire);
            let q_short = state::too_short(&q);
            if !has_inbox && matches!(ft.state, State::Idle) && q_short {
                continue;
            }
            (has_inbox, q_short, ft.staged)
        };
        let home_server = (which == Surface::Home && (has_inbox || !q_short || staged))
            .then(|| host.surface_server_key(which).into_owned());
        let (project, project_dir) = home_server
            .as_deref()
            .and_then(|srv| host.home_selected_for(srv))
            .map_or((None, None), |(id, dir)| (Some(id), dir));
        let (matched, typed, bind_staged) = {
            let q = fulltext_query(host, which);
            let ft = host.fulltext().get(which);
            let has_inbox = ft.has_inbox.load(Ordering::Acquire);
            let server = match &home_server {
                Some(s) => Cow::Borrowed(s.as_str()),
                None => host.surface_server_key(which),
            };
            let archived = host.surface_archived(which);
            let want = ScopeRef {
                server: &server,
                archived,
                project: project.as_deref(),
                project_dir: project_dir.as_deref(),
            };
            let matched = if has_inbox {
                let landed = {
                    let mut guard = ft.inbox.lock().unwrap_or_else(|e| e.into_inner());
                    let items = std::mem::take(&mut *guard);
                    ft.has_inbox.store(false, Ordering::Release);
                    items
                };
                landed.into_iter().rev().find(|a| {
                    a.query == *q && a.scope.matches(want) && ft.is_current(a.generation)
                })
            } else {
                None
            };
            if ft.staged && ft.state.query() == &*q {
                (None, None, Some(QueryScope { server: server.into_owned(), archived, project, project_dir }))
            } else {
                // `Event::Landed` only transitions states whose `(query, scope)` already matches
                // `(q, scope)` (and keeps both), so `needs_typed` is unchanged whether or not
                // `matched` lands.
                let typed = ft
                    .state
                    .needs_typed(&q, want)
                    .then(|| (q.into_owned(), QueryScope { server: server.into_owned(), archived, project, project_dir }));
                (matched, typed, None)
            }
        };
        if let Some(scope) = bind_staged {
            let ft = host.fulltext_mut().get_mut(which);
            ft.staged = false;
            if let State::Answered { scope: current, .. } = &mut ft.state {
                *current = scope;
            }
            continue;
        }
        if let Some(Landed { query, scope, hits, .. }) = matched {
            let rows = hits.map(|(coverage, hits)| (coverage, fulltext_rank(host, &scope, &query, hits)));
            host.fulltext_mut().get_mut(which).step(Event::Landed { query, scope, rows });
            changed = true;
        }
        let Some((query, scope)) = typed else {
            continue;
        };
        let (effect, rev_changed) = {
            let ft = host.fulltext_mut().get_mut(which);
            let rev_before = ft.displayed_rev;
            let effect = ft.step(Event::Typed { query, scope });
            (effect, ft.displayed_rev != rev_before)
        };
        if rev_changed {
            changed = true;
        }
        match effect {
            Some(Effect::Ask { query, scope }) => {
                host.fulltext().get(which).cancel();
                fulltext_ask(host, which, query, scope);
            }
            Some(Effect::Cancel) => {
                host.fulltext().get(which).cancel();
                changed = true;
            }
            None => {}
        }
    }
    changed
}

#[cfg(not(target_arch = "wasm32"))]
fn fulltext_ask(host: &dyn FulltextHost, which: Surface, query: String, scope: QueryScope) {
    use opencode_storage::native::search::Scope;
    let ft = host.fulltext().get(which);
    let (surface, inbox, has_inbox, wake) =
        (ft.surface.clone(), ft.inbox.clone(), ft.has_inbox.clone(), host.waker());
    let storage_scope = Scope {
        server: Some(scope.server.clone()),
        session: None,
        include_archived: scope.archived.include_archived(),
    };
    host.with_storage(Box::new(move |storage| {
        let asked = query.clone();
        let asked_scope = scope;
        surface.query_live(storage, query, storage_scope, move |generation, result| {
            let hits = result
                .map(|(coverage, hits)| {
                    let coverage = match coverage {
                        opencode_storage::native::search::Coverage::Complete => Coverage::Complete,
                        opencode_storage::native::search::Coverage::Partial => Coverage::Partial,
                    };
                    (
                        coverage,
                        hits.into_iter()
                            .map(|h| Stored {
                                server: h.server,
                                session: h.session,
                                entity: h.entity,
                                kind: h.kind,
                                title: h.title,
                                body: h.body,
                                updated_ms: h.updated_ms,
                            })
                            .collect(),
                    )
                })
                .map_err(|e| e.to_string());
            {
                let mut guard = inbox.lock().unwrap_or_else(|e| e.into_inner());
                guard.push(Landed { generation, query: asked.clone(), scope: asked_scope.clone(), hits });
                has_inbox.store(true, Ordering::Release);
            }
            if let Some(w) = &wake {
                w();
            }
        });
    }));
}

/// The browser keeps no search tables.
#[cfg(target_arch = "wasm32")]
fn fulltext_ask(host: &dyn FulltextHost, which: Surface, query: String, scope: QueryScope) {
    let ft = host.fulltext().get(which);
    let mut guard = ft.inbox.lock().unwrap_or_else(|e| e.into_inner());
    let generation = ft.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    guard.push(Landed { generation, query, scope, hits: Err("no search tables in the browser".into()) });
    ft.has_inbox.store(true, Ordering::Release);
}

/// `which`'s full text rows now (none while it shows nothing or is off).
pub fn fulltext_rows(host: &dyn FulltextHost, which: Surface) -> &[Row] {
    host.fulltext().rows(which)
}

/// The message to open session `id` at from `which`'s results for `query`: the one that
/// matched, when only its messages did (its title doesn't hold the query).
pub fn found_message(host: &dyn FulltextHost, which: Surface, id: &str, query: &str) -> Option<String> {
    found_message_in_rows(fulltext_rows(host, which), host.session(id), id, query)
}

/// Resolves the matching message ID for `id` from `rows` when `session`'s title does not contain `query`.
pub fn found_message_in_rows(rows: &[Row], session: Option<&SessionInfo>, id: &str, query: &str) -> Option<String> {
    let q = query.trim();
    let fold = SearchFold::for_query(q);
    let row = rows.iter().find(|r| r.session == id)?;
    let titled = session.is_some_and(|s| fold.fold(&s.title).contains(&fold.fold(q)));
    row.message.clone().filter(|_| !titled)
}

/// The row for `id` among `which`'s full text rows.
pub fn fulltext_row(host: &dyn FulltextHost, which: Surface, id: &str) -> Option<(Arc<[Row]>, usize)> {
    host.fulltext().row(which, id)
}
