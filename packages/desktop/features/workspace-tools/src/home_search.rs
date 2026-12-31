//! Session search from Home (`home/sessions/search.ts`, `home/sessions/view.tsx`):
//! - ⌘F on Home (and ⌘B opening Home from a session) focuses Home's session search.
//! - Typing filters Home's sessions by title and project name, and looks up a pasted `ses_…` id
//!   on the focused server (`GET /api/session/:id`), which heads the results while it's found.
//! - ↑ / ↓ step through matching rows, ↩ opens the highlighted session, Esc clears and blurs; a
//!   press outside the search clears it too, while Tab only moves focus on.

use std::cell::Cell;
use std::collections::HashMap;

use opencode_kit::async_task::AsyncLatest;
use opencode_kit::client::Server;
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_search::query::{Highlight, cycle};
use rune::machine::Attempt;
use rune::{Key, KeyEvent, TextEdit, Tx, WakeKey, Waker};

use crate::home_project_sessions::{SyncNeed, Target};
use crate::remote_search::{RemoteSearch, RemoteTarget, RemoteTargetRef};

mod machine;

pub use self::machine::{Effect, Event, Search, Status};

/// Home lists this many sessions at first, and this many more on each **Load more**
/// (`HOME_SESSION_LIMIT`, `packages/app/src/home/sessions/index.ts`).
pub const HOME_SESSION_LIMIT: usize = 64;

/// Per-directory index limit of the first page (`HOME_SESSION_INDEX_LIMIT = HOME_SESSION_LIMIT + SESSION_RECENT_LIMIT`,
/// `packages/app/src/home/sessions/index.ts:18`, `global-sync/types.ts:46`).
pub const HOME_SESSION_INDEX_LIMIT: usize = HOME_SESSION_LIMIT + 50;

/// Unique even ASCII `WakeKey` (`b"hm_srch0"`, LSB `0`) for Home exact-ID lookup timeouts.
const HOME_SEARCH_WAKE_KEY: WakeKey = WakeKey::new(0x686d_5f73_7263_6830);
/// Unique even ASCII `WakeKey` (`b"hm_rmte0"`, LSB `0`) for Home remote title-search debounces.
const HOME_REMOTE_WAKE_KEY: WakeKey = WakeKey::new(0x686d_5f72_6d74_6530);

fn sync_wake(slot: &Cell<Option<f64>>, key: WakeKey, due: Option<f64>, tx: &mut Tx) {
    if let Some(at) = due.filter(|d| d.is_finite()) {
        let clock = tx.clock();
        if slot.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
            return;
        }
        slot.set(Some(at));
        tx.wake_at_key(key, at);
        return;
    }
    if slot.take().is_some() {
        tx.cancel_wake(key);
    }
}

/// Whether a session title belongs to an automation folded away from Home's main list (`flow: …`).
pub fn is_automation(title: &str) -> bool {
    title.starts_with("flow:")
}

/// The list's order against the pointer (Kit's design; Desktop's list reorders under it).
#[derive(Default)]
pub enum HomeHold {
    /// The rows sit in their own order.
    #[default]
    Free,
    /// The pointer is on the list: `at` is each row's place and day as it came on.
    Holding { at: HashMap<String, (usize, usize)> },
    /// The pointer has left: the next poll lets the order go.
    Leaving { at: HashMap<String, (usize, usize)> },
}

impl HomeHold {
    /// Each row's held place and day, while the order holds.
    pub fn at(&self) -> Option<&HashMap<String, (usize, usize)>> {
        match self {
            HomeHold::Free => None,
            HomeHold::Holding { at } | HomeHold::Leaving { at } => Some(at),
        }
    }
}

/// How far **Load more** has grown Home's list, for the scope it was pressed in: any other scope
/// starts at its first page.
#[derive(Default)]
pub struct HomePages {
    scope: String,
    added: usize,
}

impl HomePages {
    /// How many of a person's sessions Home lists in `scope`.
    pub fn shown(&self, scope: &str) -> usize {
        HOME_SESSION_LIMIT + if self.scope == scope { self.added } else { 0 }
    }

    /// Lists one page more in `scope`.
    pub fn load_more(&mut self, scope: String) {
        self.added = self.shown(&scope);
        self.scope = scope;
    }

    fn fetch_limit(&self, scope: &str) -> usize {
        self.shown(scope) + (HOME_SESSION_INDEX_LIMIT - HOME_SESSION_LIMIT)
    }
}

/// Object-safe host boundary for Home's session search state machine, lookup worker, and key navigation.
pub trait HomeSearchHost: opencode_kernel::AppEnv {
    fn home_search(&self) -> &HomeSearch;
    fn home_search_mut(&mut self) -> &mut HomeSearch;

    fn search_input(&self) -> &TextEdit;
    fn search_input_mut(&mut self) -> &mut TextEdit;

    fn is_home(&self) -> bool;
    fn settings_open(&self) -> bool {
        false
    }
    /// Whether Home search filters the list in place rather than opening a results panel (#64668).
    fn search_inline(&self) -> bool {
        false
    }
    /// Whether Home search should include archived sessions (`newNavigation && navigation.archived`, `opencode#68892`).
    fn search_archived(&self) -> bool {
        false
    }
    fn live_server(&self) -> Option<Server>;

    /// Server currently focused by Home.
    fn home_server(&self) -> ServerKey {
        ServerKey::sidecar()
    }
    /// Current Home search scope key (`"<server>\0<directory>"`) and whether the focused server is
    /// live and healthy.
    fn home_search_scope(&self) -> (String, bool);
    /// Currently selected Home project filter, if any.
    fn home_selected(&self) -> Option<&Project>;

    fn session(&self, id: &str) -> Option<&SessionInfo>;
    fn push_session(&mut self, session: SessionInfo);
    fn search_session(&self, id: &str) -> Option<&SessionInfo>;
    fn project_for_session(&self, session: &SessionInfo) -> Option<&Project>;
    /// Whether `session` belongs to `project` (`packages/app/src/home/sessions/records.ts:24-58`).
    fn session_in_project(&self, session: &SessionInfo, project: &Project) -> bool {
        self.project_for_session(session).is_some_and(|p| p.id == project.id)
    }
    /// Checkout and known worktree/sandbox directories for `project` (`projectSessionDirectories`).
    fn project_directories(&self, project: &Project) -> Vec<String> {
        vec![project.directory.clone()]
    }
    fn merged_roots(&self) -> Vec<&SessionInfo>;
    fn merged_roots_with<'a>(&'a self, extra: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
        let _ = extra;
        self.merged_roots()
    }

    fn find_home_sessions(&self, project_id: Option<&str>, query: &str, limit: usize) -> Vec<(i32, i64, Box<str>)>;
    fn session_search_building(&self) -> bool {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn fulltext_home_rows(&self) -> &[crate::fulltext::Row] {
        &[]
    }

    /// Closes conflicting pickers/popovers before focusing Home's search field.
    fn before_focus_home_search(&mut self) {}
    fn prefetch_session(&self, _id: &str) {}
    fn open_session(&mut self, id: &str, tx: &mut Tx);
    fn open_find_at(&mut self, query: &str, message: &str, tx: &mut Tx);
    /// Fallback key handler when Home's search input did not consume `ev` (`switcher_key || shortcut`).
    fn handle_fallback_key(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool {
        false
    }
}

pub struct HomeSearch {
    pub search: Search,
    active: Highlight,
    /// The Home row under the pointer: it shows its worktree and branch (`HomeSessionLocation`).
    pub hovered: Option<String>,
    /// Alt is held: every row shows its worktree and branch (`alt-hold.ts`, Desktop only).
    pub alt_held: bool,
    /// The list's order while the pointer is on it (`view::home::list`).
    pub hold: HomeHold,
    /// How many sessions the list shows (`view::home::list`).
    pub pages: HomePages,
    /// The exact match, as a list: what [`Search::exact`] holds, for readers that look sessions up.
    pub loaded: Vec<SessionInfo>,
    /// The id lookup on its worker: its attempt and what it found.
    lookup: AsyncLatest<(Attempt, Option<SessionInfo>)>,
    /// Scoped session fetch for the selected Home project (`projectSessionsQuery`).
    pub project_sessions: crate::home_project_sessions::ProjectSessions,
    /// Debounced server-side title search across all sessions (`homeSessionSearchQuery`, `opencode#68892`).
    pub remote_search: crate::remote_search::RemoteSearch,
    search_wake: Cell<Option<f64>>,
    remote_wake: Cell<Option<f64>>,
}

impl Default for HomeSearch {
    fn default() -> Self {
        HomeSearch {
            search: Search::default(),
            active: Highlight::default(),
            hovered: None,
            alt_held: false,
            hold: HomeHold::Free,
            pages: HomePages::default(),
            loaded: Vec::new(),
            lookup: AsyncLatest::default(),
            project_sessions: crate::home_project_sessions::ProjectSessions::default(),
            remote_search: crate::remote_search::RemoteSearch::default(),
            search_wake: Cell::new(None),
            remote_wake: Cell::new(None),
        }
    }
}

impl HomeSearch {
    pub fn set_waker(&mut self, waker: Waker) {
        self.lookup = AsyncLatest::new(waker.clone());
        self.project_sessions.set_waker(waker.clone());
        self.remote_search.set_waker(waker);
    }

    pub fn is_activated(&self, id: &str) -> bool {
        matches!(&self.active, Highlight::Chosen { key, by: opencode_search::query::Lit::Keys } if key == id)
    }

    pub fn activate(&mut self, id: String) {
        self.active.set(id);
    }

    /// The query changed: the first result lights (search-machine.ts:87).
    pub fn query_changed(&mut self) {
        self.active.clear();
    }

    /// Approximate heap bytes retained by Home's search state (`search`, `active`, `hovered`,
    /// `hold`, `loaded`, `project_sessions`, and `remote_search`), deduplicating shared session
    /// interner handles via `seen_bytes`.
    pub fn estimated_bytes(
        &self,
        seen_bytes: &mut std::collections::HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut std::collections::HashSet<usize>) -> usize,
    ) -> usize {
        let mut total = self
            .search
            .estimated_bytes(seen_bytes, session_bytes)
            .saturating_add(self.hovered.as_ref().map_or(0, String::capacity))
            .saturating_add(self.pages.scope.capacity())
            .saturating_add(self.loaded.capacity().saturating_mul(size_of::<SessionInfo>()))
            .saturating_add(self.project_sessions.estimated_bytes(seen_bytes, session_bytes))
            .saturating_add(self.remote_search.estimated_bytes(seen_bytes, session_bytes));
        if let Highlight::Chosen { key, .. } = &self.active {
            total = total.saturating_add(key.capacity());
        }
        if let Some(at) = self.hold.at() {
            total = total.saturating_add(
                at.capacity()
                    .saturating_mul(size_of::<String>() + size_of::<(usize, usize)>() + 1),
            );
            for key in at.keys() {
                total = total.saturating_add(key.capacity());
            }
        }
        for s in &self.loaded {
            total = total.saturating_add(session_bytes(s, seen_bytes));
        }
        total
    }

    /// Drops any exact-id search match (or in-flight lookup) matching `ids`.
    pub fn forget_exact(&mut self, ids: &[String]) -> bool {
        let before = self.search.mark();
        for effect in self.search.step(Event::Forget { ids }) {
            if matches!(effect, Effect::Abort) {
                self.lookup.cancel();
            }
        }
        let prev_len = self.loaded.len();
        self.loaded = self.search.exact().cloned().into_iter().collect();
        self.search.mark() != before || self.loaded.len() != prev_len
    }
}

/// Desktop's `looksLikeSessionID` (`packages/util/src/session-mention.ts:23-30`):
/// `value.length > 20 && value.startsWith("ses_")`, plus a deliberate safety guard beyond
/// official `parseSessionID` rejecting whitespace and URI path/query/fragment delimiters
/// (`/`, `?`, `#`).
pub fn looks_like_session_id(s: &str) -> bool {
    s.len() > 20
        && s.starts_with("ses_")
        && !s.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
}

pub fn focus_home_search(host: &mut dyn HomeSearchHost, tx: &mut Tx) {
    host.before_focus_home_search();
    {
        let edit = host.search_input_mut();
        edit.focused = true;
        let len = edit.text.len();
        edit.set_selection(0, len);
    }
    home_search_step(host, Event::Focused, tx);
    tx.instant();
}

pub fn clear_home_search(host: &mut dyn HomeSearchHost, keep_focus: bool, tx: &mut Tx) {
    home_search_step(host, Event::Closed, tx);
    host.search_input_mut().focused = keep_focus;
    if keep_focus {
        home_search_step(host, Event::Focused, tx);
    }
    tx.instant();
}

/// Steps the search's machine and carries out what it asks.
fn home_search_step(host: &mut dyn HomeSearchHost, event: Event<'_>, tx: &mut Tx) {
    let effects = host.home_search_mut().search.step(event);
    for effect in effects {
        match effect {
            Effect::Lookup { attempt, id } => {
                let Some(server) = host.live_server() else { continue };
                host.home_search_mut().lookup.request(id, move |id| async move {
                    let found = server.fetch_session(&id).await.ok();
                    // An archived session isn't one Home finds (`lookup`).
                    (attempt, found.filter(|s| !s.is_archived()))
                });
            }
            Effect::Abort => host.home_search_mut().lookup.cancel(),
            Effect::Clear => {
                let edit = host.search_input_mut();
                edit.clear();
                edit.cancel_composition();
                edit.focused = false;
                let hs = host.home_search_mut();
                hs.active.clear();
                hs.remote_search.clear();
            }
            Effect::Unhighlight => host.home_search_mut().active.clear(),
        }
    }
    let hs = host.home_search_mut();
    hs.loaded = hs.search.exact().cloned().into_iter().collect();
    sync_wake(&hs.search_wake, HOME_SEARCH_WAKE_KEY, hs.search.due(), tx);
    sync_wake(&hs.remote_wake, HOME_REMOTE_WAKE_KEY, hs.remote_search.due(), tx);
}

/// A person's root sessions Home lists for `selected` project, newest first: as many as
/// [`HomePages`] shows. An automation's sessions
/// fold away (`view::home::list`). Search never narrows them; it shows its matches in its own panel.
pub fn home_sessions<'a>(host: &'a dyn HomeSearchHost, selected: Option<&Project>) -> Vec<&'a SessionInfo> {
    let shown = host.home_search().pages.shown(&host.home_search_scope().0);
    home_roots(host, selected).filter(|s| !is_automation(&s.title)).take(shown).collect()
}

/// The search panel's results (`search.ts`): sessions whose `"{title} {project}"` holds the
/// trimmed query, after the session a typed id found when it isn't one of them.
pub fn home_search_results<'a>(host: &'a dyn HomeSearchHost, selected: Option<&Project>) -> Vec<&'a SessionInfo> {
    let q = host.search_input().text.trim();
    if q.is_empty() {
        return vec![];
    }
    let archived = host.search_archived();
    let (scope, _) = host.home_search_scope();
    let fold = opencode_search::SearchFold::for_query(q);
    let needle = fold.fold(q);
    let project_id = selected.map(|p| p.id.as_str());
    // Multiple non-git folders share `id == "global"`: fetch a wider slice before directory filtering.
    let limit = if project_id == Some("global") { 200 } else { 50 };
    let mut records: Vec<&'a SessionInfo> = host
        .find_home_sessions(project_id, q, limit)
        .into_iter()
        .filter(|(score, _, _)| *score >= opencode_search::SUBSTRING)
        .filter_map(|(_, _, id)| host.search_session(&id))
        .filter(|s| (archived || !s.is_archived()) && selected.is_none_or(|proj| host.session_in_project(s, proj)))
        .take(50)
        .collect();
    // Merge server title matches (`homeSessionSearchQuery`, `opencode#68892`) through the live
    // store so renames/archives/deletes reflect immediately while placeholder data is filtered.
    for remote in host.home_search().remote_search.results_for(&scope, archived) {
        if records.len() >= 50 {
            break;
        }
        let s = host.search_session(&remote.id).unwrap_or(remote);
        let project_name = host.project_for_session(s).map_or("", |p| p.name.as_str());
        let matches_text = fold.fold(&s.title).contains(&needle)
            || (!project_name.is_empty() && fold.fold(project_name).contains(&needle));
        if (archived || !s.is_archived())
            && !records.iter().any(|r| r.id == s.id)
            && selected.is_none_or(|proj| host.session_in_project(s, proj))
            && matches_text
        {
            records.push(s);
        }
    }
    // Also match quiet-project sessions loaded by `project_sessions` outside the global index.
    if let Some(proj) = selected {
        for s in host.home_search().project_sessions.sessions_for(&scope) {
            if records.len() >= 50 {
                break;
            }
            if (archived || !s.is_archived())
                && !records.iter().any(|r| r.id == s.id)
                && host.session_in_project(s, proj)
                && fold.fold(&s.title).contains(&needle)
            {
                records.push(s);
            }
        }
    }
    // Then the sessions full text found, each with its line of context: any whose title holds the
    // query ahead of those only their messages match.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut text_only: Vec<&'a SessionInfo> = Vec::new();
        for r in host.fulltext_home_rows() {
            if !records.iter().chain(&text_only).any(|s| s.id == r.session)
                && let Some(s) = host.search_session(&r.session).or(r.fallback.as_ref())
                && selected.is_none_or(|proj| host.session_in_project(s, proj))
            {
                if fold.fold(&s.title).contains(&needle) { records.push(s) } else { text_only.push(s) }
            }
        }
        records.extend(text_only);
    }
    match host
        .home_search()
        .search
        .exact()
        .filter(|exact| !records.iter().any(|r| r.id == exact.id) && selected.is_none_or(|proj| host.session_in_project(exact, proj)))
    {
        Some(exact) => std::iter::once(exact).chain(records).collect(),
        None => records,
    }
}

pub fn home_roots<'a>(host: &'a dyn HomeSearchHost, selected: Option<&Project>) -> impl Iterator<Item = &'a SessionInfo> + use<'a> {
    let (scope, _) = host.home_search_scope();
    let extra = if selected.is_some() { host.home_search().project_sessions.sessions_for(&scope) } else { &[] };
    let selected = selected.cloned();
    host.merged_roots_with(extra)
        .into_iter()
        .filter(move |ses| !ses.is_archived() && selected.as_ref().is_none_or(|proj| host.session_in_project(ses, proj)))
}

/// Opens result `id`, closing the search; a session only its messages matched opens with Find
/// on the query at what matched.
pub fn open_home_result(host: &mut dyn HomeSearchHost, id: &str, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    let found = {
        let q = host.search_input().text.trim();
        crate::fulltext::found_message_in_rows(host.fulltext_home_rows(), host.session(id), id, q)
            .map(|message| (q.to_owned(), message))
    };
    clear_home_search(host, false, tx);
    host.open_session(id, tx);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((q, message)) = found {
        host.open_find_at(&q, &message, tx);
    }
}

/// Whether the results panel shows: while the search has focus and text (`selectSearchOpen`),
/// never while filtering Home's list in place.
pub fn home_search_open(host: &dyn HomeSearchHost) -> bool {
    !host.search_inline() && host.home_search().search.open() && !host.search_input().text.trim().is_empty()
}

/// Whether a typed id is being looked up, a remote server title search is pending/in-flight,
/// or a large list's index is still building, which shows the panel's loader (`searchLoading`).
pub fn home_search_loading(host: &dyn HomeSearchHost) -> bool {
    let q = host.search_input().text.trim();
    matches!(host.home_search().search.status, Status::LookingUp { .. })
        || (!q.is_empty() && (host.session_search_building() || host.home_search().remote_search.pending(q)))
}

/// The highlighted result's index while the panel shows: the one last pointed or stepped to,
/// else the first (`search.ts`'s `active`).
pub fn home_search_active(host: &dyn HomeSearchHost, results: &[&SessionInfo]) -> Option<usize> {
    if !home_search_open(host) || results.is_empty() {
        return None;
    }
    match &host.home_search().active {
        Highlight::Chosen { key, .. } => {
            results.iter().position(|s| s.id.as_str() == key.as_str()).or(Some(0))
        }
        Highlight::First => Some(0),
    }
}

pub fn home_search_key(host: &mut dyn HomeSearchHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if host.search_input().is_composing() {
        return false;
    }
    if ev.key == Key::Escape {
        clear_home_search(host, false, tx);
        return true;
    }
    let m = ev.mods;
    // Filtering in place, Enter opens the first match (`HomeSessionSearch`'s `searchInline`).
    if host.search_inline() && ev.key == Key::Enter && !m.shift && !m.alt && !m.cmd && !m.ctrl {
        let selected = host.home_selected().cloned();
        let first = home_search_results(host, selected.as_ref()).first().map(|s| s.id.clone());
        if let Some(id) = first {
            if host.session(&id).is_none()
                && let Some(ses) = host
                    .home_search()
                    .search
                    .exact()
                    .filter(|s| s.id == id)
                    .or_else(|| host.home_search().remote_search.session(&id))
                    .cloned()
            {
                host.push_session(ses);
            }
            open_home_result(host, &id, tx);
            return true;
        }
    }
    if home_search_open(host) {
        let nav_step = opencode_ui::popover::nav_step_tx(ev, false, tx);
        let is_enter = !m.alt && !m.cmd && !m.ctrl && !m.shift && ev.key == Key::Enter;
        if nav_step.is_some() || is_enter {
            let selected = host.home_selected().cloned();
            if let Some(step) = nav_step {
                let picked = {
                    let h: &dyn HomeSearchHost = &*host;
                    let results = home_search_results(h, selected.as_ref());
                    if results.is_empty() {
                        None
                    } else {
                        let from = home_search_active(h, &results);
                        results.get(cycle(results.len(), from, step)).map(|s| s.id.clone())
                    }
                };
                if let Some(picked) = picked {
                    host.home_search_mut().activate(picked.to_string());
                    host.prefetch_session(&picked);
                    tx.instant();
                    tx.scroll_into_view_in("home-search-list", format!("sr-{picked}"));
                    return true;
                }
            } else {
                let active = {
                    let h: &dyn HomeSearchHost = &*host;
                    let results = home_search_results(h, selected.as_ref());
                    home_search_active(h, &results).and_then(|i| results.get(i)).map(|s| s.id.clone())
                };
                if let Some(id) = active {
                    if host.session(&id).is_none()
                        && let Some(ses) = host
                            .home_search()
                            .search
                            .exact()
                            .filter(|s| s.id == id)
                            .or_else(|| host.home_search().remote_search.session(&id))
                            .cloned()
                    {
                        host.push_session(ses);
                    }
                    open_home_result(host, &id, tx);
                }
                return true;
            }
        }
    }
    host.handle_fallback_key(ev, tx)
}

/// Off Home nothing holds the list, and once the pointer has left it the rows glide to their
/// places on the layout spring. True when they move.
pub fn release_home_hold(host: &mut dyn HomeSearchHost, tx: &mut Tx) -> bool {
    let off = !host.is_home() || host.settings_open();
    let leaving = matches!(host.home_search().hold, HomeHold::Leaving { .. });
    if matches!(host.home_search().hold, HomeHold::Free) || !(off || leaving) {
        return false;
    }
    host.home_search_mut().hold = HomeHold::Free;
    tx.animated();
    !off
}

/// Owned inputs materialized only for the sub-machines that actually need to sync on this poll.
struct PollPlan {
    project: Option<(Option<Target>, Option<Server>)>,
    remote: Option<(RemoteTarget, bool, Option<Server>)>,
    query: String,
    scope: Option<String>,
    due: Option<f64>,
}

/// Keeps the search up with its field, focus, scope and lookup.
pub fn poll_home_search(host: &mut dyn HomeSearchHost, tx: &mut Tx) -> bool {
    let mut changed = release_home_hold(host, tx);
    // `Latest::take(&self)` uses interior mutability, avoiding a `Tracked` write when empty.
    if let Some((attempt, session)) = host.home_search().lookup.take() {
        home_search_step(host, Event::Resolved { attempt, session: session.map(Box::new) }, tx);
        tx.instant();
        changed = true;
    }
    // The search goes with Home (`disposed`): back on Home, it starts empty.
    if !host.is_home() {
        if host.home_search().project_sessions.needs_leave_home() {
            host.home_search_mut().project_sessions.leave_home();
        }
        if host.home_search().pages.added > 0 {
            host.home_search_mut().pages = HomePages::default();
        }
        if host.home_search().remote_search.needs_clear() {
            host.home_search_mut().remote_search.clear();
        }
        if host.home_search().search.focused || !host.home_search().search.query.is_empty() || !host.search_input().text.is_empty() {
            home_search_step(host, Event::Closed, tx);
            host.home_search_mut().search = Search::default();
        }
        let hs = host.home_search();
        sync_wake(&hs.search_wake, HOME_SEARCH_WAKE_KEY, None, tx);
        sync_wake(&hs.remote_wake, HOME_REMOTE_WAKE_KEY, None, tx);
        return changed;
    }
    if host.settings_open() {
        let hs = host.home_search();
        sync_wake(&hs.search_wake, HOME_SEARCH_WAKE_KEY, None, tx);
        sync_wake(&hs.remote_wake, HOME_REMOTE_WAKE_KEY, None, tx);
        return changed;
    }
    // Focus anywhere in the search keeps it open; leaving it by the keys (or while filtering
    // Home's list inline) keeps its text, and a press outside the popup clears it (`blur`, and
    // the document `pointerdown` that closes it).
    let within = host.search_input().focused || tx.focused() == Some("search-clear");
    if within != host.home_search().search.focused {
        let event = if within {
            Event::Focused
        } else if tx.focus_visible() || host.search_inline() {
            Event::Blurred
        } else {
            Event::Closed
        };
        home_search_step(host, event, tx);
        tx.instant();
        changed = true;
    }
    let (scope, connected) = host.home_search_scope();
    let fetched = host.home_search().project_sessions.take_ready();
    let remote_fetched = host.home_search().remote_search.take_ready();
    let now = host.clock();
    let archived = host.search_archived();
    let limit = host.home_search().pages.fetch_limit(&scope);
    let plan = {
        let h: &dyn HomeSearchHost = &*host;
        let selected = h.home_selected();
        let mut live_server: Option<Option<Server>> = None;
        let mut server: Option<ServerKey> = None;
        let mut directories: Option<Vec<String>> = None;
        let get_can_fetch = |live: &mut Option<Option<Server>>| {
            connected && live.get_or_insert_with(|| h.live_server()).is_some()
        };
        let project_sync = if fetched.is_some() {
            true
        } else if let Some(proj) = selected {
            let cf = get_can_fetch(&mut live_server);
            match h.home_search().project_sessions.sync_need(&scope, cf) {
                SyncNeed::No => false,
                SyncNeed::Yes => true,
                SyncNeed::IfNonEmptyDirs => !directories.get_or_insert_with(|| h.project_directories(proj)).is_empty(),
                SyncNeed::UnlessMatches(cur) => {
                    cur.limit != limit
                        || cur.server != *server.get_or_insert_with(|| h.home_server())
                        || cur.directories != *directories.get_or_insert_with(|| h.project_directories(proj))
                }
            }
        } else {
            h.home_search().project_sessions.needs_sync(None, false)
        };
        let query = h.search_input().text.trim();
        let remote_sync = if remote_fetched.is_some() {
            true
        } else if !RemoteSearch::is_active_query(query) {
            h.home_search().remote_search.needs_clear()
        } else {
            let cf = get_can_fetch(&mut live_server);
            if let Some(proj) = selected {
                directories.get_or_insert_with(|| h.project_directories(proj));
            }
            let target = RemoteTargetRef {
                server: server.get_or_insert_with(|| h.home_server()),
                scope: &scope,
                directories: directories.as_deref(),
                archived,
            };
            h.home_search().remote_search.needs_sync_ref(query, target, cf, now)
        };
        let s = &h.home_search().search;
        let search_sync = query != s.query || scope != s.scope || connected != s.connected;
        let due = s.due();
        let can_fetch = (remote_sync || (project_sync && selected.is_some())) && get_can_fetch(&mut live_server);
        let query = if remote_sync || search_sync { query.to_owned() } else { String::new() };
        let (project, remote, search_scope) = match (project_sync, remote_sync) {
            (false, false) => (None, None, search_sync.then_some(scope)),
            (true, false) => match selected {
                Some(proj) => {
                    let (pt_scope, search_scope) = if search_sync { (scope.clone(), Some(scope)) } else { (scope, None) };
                    let pt = Target {
                        server: server.unwrap_or_else(|| h.home_server()),
                        scope: pt_scope,
                        directories: directories.unwrap_or_else(|| h.project_directories(proj)),
                        limit,
                    };
                    (Some((Some(pt), live_server.flatten())), None, search_scope)
                }
                None => (Some((None, None)), None, search_sync.then_some(scope)),
            },
            (false, true) => {
                let (rt_scope, search_scope) = if search_sync { (scope.clone(), Some(scope)) } else { (scope, None) };
                let rt = RemoteTarget {
                    server: server.unwrap_or_else(|| h.home_server()),
                    scope: rt_scope,
                    directories: selected.map(|proj| directories.unwrap_or_else(|| h.project_directories(proj))),
                    archived,
                };
                (None, Some((rt, can_fetch, live_server.flatten())), search_scope)
            }
            (true, true) => {
                let srv = server.unwrap_or_else(|| h.home_server());
                let dirs = selected.map(|proj| directories.unwrap_or_else(|| h.project_directories(proj)));
                let pt = dirs.as_ref().map(|d| Target { server: srv.clone(), scope: scope.clone(), directories: d.clone(), limit });
                let (rt_scope, search_scope) = if search_sync { (scope.clone(), Some(scope)) } else { (scope, None) };
                let rt = RemoteTarget { server: srv, scope: rt_scope, directories: dirs, archived };
                let ls = live_server.flatten();
                let ps = if pt.is_some() { ls.clone() } else { None };
                (Some((pt, ps)), Some((rt, can_fetch, ls)), search_scope)
            }
        };
        PollPlan { project, remote, query, scope: search_scope, due }
    };
    if let Some((target, server)) = plan.project
        && host.home_search_mut().project_sessions.poll_with(fetched, target, connected, server)
    {
        tx.instant();
        changed = true;
    }
    if let Some((target, can_fetch, server)) = plan.remote
        && host.home_search_mut().remote_search.poll_with(remote_fetched, &plan.query, target, can_fetch, server, now)
    {
        tx.instant();
        changed = true;
    }
    let hs = host.home_search();
    sync_wake(&hs.remote_wake, HOME_REMOTE_WAKE_KEY, hs.remote_search.due(), tx);
    let needs_tick = plan.due.is_some_and(|d| now + 1e-9 >= d);
    if plan.scope.is_some() || needs_tick {
        let before = host.home_search().search.mark();
        if let Some(scope) = plan.scope {
            home_search_step(host, Event::Synced { query: &plan.query, scope: &scope, connected, now }, tx);
        }
        if needs_tick {
            home_search_step(host, Event::Tick { now }, tx);
        }
        changed |= host.home_search().search.mark() != before;
    } else {
        sync_wake(&host.home_search().search_wake, HOME_SEARCH_WAKE_KEY, plan.due, tx);
    }
    changed
}
