//! Desktop's Inbox layout (`shell/titlebar/inbox-model.ts`, `inbox.tsx`, `inbox-working.ts`,
//! `inbox-branch-machine.ts`): every root session of every listed server with the state a person
//! acts on, sorted into the sidebar's groups. A plain projection of each server's session store:
//! the server the window works against read live (`App::sessions`, and the family's requests and
//! work from `session_status`), the others as of their last checkout (`snap`, which the runtime
//! runs as it leaves each). The inbox keeps only its own view state here.

use std::collections::HashMap;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::{App, Route};

mod archived;

use self::archived::{load_archived, needs_archived};
pub(crate) use self::archived::{ARCHIVED_LIMIT, Archive, parked_archived_readiness, reset_archived, retry_failed_archived};

/// What a root session needs from a person, across its subagent family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InboxStatus {
    /// A permission waits on you.
    Approval,
    /// A question or form waits on you.
    Input,
    /// Something in the family runs.
    Working,
    /// Parked ordinary prompts. No execution or second clock.
    Queued(usize),
    /// It finished, failed, and nobody has looked yet.
    Failed,
    /// It finished and nobody has looked yet.
    Done,
    /// Read and idle.
    Ready,
}

/// One root session in the inbox.
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    /// The server it's on.
    pub server: &'a ServerKey,
    pub session: &'a SessionInfo,
    active_ms: i64,
    pub status: InboxStatus,
    /// Wall-clock ms the row's age counts from.
    pub since: Option<i64>,
    /// Its project, on its server.
    pub project: Option<&'a Project>,
    /// It runs in a worktree of its project, not the project's own folder.
    pub worktree: bool,
    /// Its folder's git branch, once read.
    pub branch: Option<&'a str>,
}

impl Entry<'_> {
    /// The row's identity across servers (`${server}\0${session.id}`), as tabs name theirs.
    pub fn key(&self) -> String { crate::tabs::session_uid(self.server, &self.session.id) }
    /// Waiting on a person: a permission to decide or a question to answer (`inboxWaiting`, `inbox-model.ts`).
    pub fn waiting(&self) -> bool { matches!(self.status, InboxStatus::Approval | InboxStatus::Input) }
}

/// When the session's current run started (`workingSince`): none while the run it holds ended
/// (`time.idle` after `time.busy`) or the server never recorded one.
pub fn working_since(s: &SessionInfo) -> Option<i64> {
    let busy = s.busy.get()?;
    (!s.idle.is_some_and(|idle| idle > busy)).then_some(busy)
}

impl App {
    /// The inbox's rows across every listed server, newest first (`createSessionInbox().entries`).
    /// A server that refused our credentials lists nothing until it signs in again.
    pub fn inbox_entries(&self) -> Vec<Entry<'_>> {
        let here = crate::servers::runtime::active(self);
        let mut list: Vec<Entry<'_>> = if crate::servers::registry::is_hidden(self, here) {
            Vec::new()
        } else {
            let mut resolver = super::snap::ProjectResolver::new(self);
            let marks = self.marks_snapshot();
            rune::Tracked::untracked(&self.sessions)
                .iter()
                .filter(|s| s.parent.is_none())
                .chain(self.inbox_archived().iter().filter(|a| self.session_untracked(&a.id).is_none()))
                .map(|s| self.inbox_entry_with(here, s, resolver.resolve(self, s), Some(&marks)))
                .collect()
        };
        list.sort_unstable_by(|a, b| b.active_ms.cmp(&a.active_ms).then_with(|| a.session.id.cmp(&b.session.id)));
        list
    }

    /// The row of root session `id` on `server` as it stands now (a row of `inbox_order`): one
    /// lookup, not the whole list.
    pub fn inbox_entry_of<'a>(&'a self, server: &ServerKey, id: &str) -> Option<Entry<'a>> {
        let here = crate::servers::runtime::active(self);
        if server != here {
            return None;
        }
        self.session_untracked(id)
            .or_else(|| self.inbox_archived().iter().find(|a| a.id == id))
            .map(|s| self.inbox_entry_with(here, s, self.project_for_session(s), None))
    }

    fn inbox_entry_with<'a>(
        &'a self,
        server: &'a ServerKey,
        session: &'a SessionInfo,
        project: Option<&'a Project>,
        marks: Option<&crate::session::meta::status::MarksSnapshot<'_>>,
    ) -> Entry<'a> {
        let (status, since) = self.inbox_status_with(session, marks);
        Entry {
            server,
            session,
            active_ms: self.recent_page.active_ms(session),
            status,
            since,
            project,
            worktree: is_worktree(project, &session.directory),
            branch: self.sidebar_inbox.branches.get(server, &session.directory),
        }
    }

    fn inbox_status_with(
        &self,
        session: &SessionInfo,
        marks: Option<&crate::session::meta::status::MarksSnapshot<'_>>,
    ) -> (InboxStatus, Option<i64>) {
        let root = session.id.as_str();
        let (permission, form) = marks.map_or_else(|| self.family_requests(root), |m| m.family_requests(root));
        let busy = || marks.map_or_else(|| self.family_busy(root), |m| m.family_busy(root));
        let job = marks.map_or_else(|| self.working_job(root), |m| m.working_job(root));
        let job_since = job.flatten();
        let queued = || marks.map_or_else(|| self.family_queued(root), |m| m.family_queued(root));
        let status = if permission.is_some() {
            InboxStatus::Approval
        } else if form.is_some() {
            InboxStatus::Input
        } else if busy() || job.is_some() {
            InboxStatus::Working
        } else if session.unread() || crate::session_menu::unread::manual(self, crate::servers::runtime::active(self), root) {
            if session.outcome_str() == Some("failed") { InboxStatus::Failed } else { InboxStatus::Done }
        } else if let count @ 1.. = queued() {
            InboxStatus::Queued(count)
        } else {
            InboxStatus::Ready
        };
        // A waiting session ages from the request it shows, not from one auto-accept answers.
        let since = match status {
            InboxStatus::Working => working_since(session).or(job_since),
            InboxStatus::Approval | InboxStatus::Input => {
                let request = if status == InboxStatus::Approval { permission } else { form };
                request.and_then(|id| self.sidebar_inbox.asked.get(id).copied()).or_else(|| working_since(session)).or(job_since).or(Some(session.updated))
            }
            _ => session.idle.or(Some(session.updated)),
        };
        (status, since)
    }

    /// Whether `e` is the open session, or the root of the open subagent, on its server.
    pub fn inbox_selected(&self, e: &Entry<'_>) -> bool {
        matches!(&*self.route, Route::Session { id, server } if !self.settings_open() && server == e.server && self.root_of(id) == e.session.id)
    }

    /// The newest archived root sessions of the server the window works against.
    pub(crate) fn inbox_archived(&self) -> &[SessionInfo] {
        self.sidebar_inbox.archives.get(crate::servers::runtime::active(self)).map_or(&[], |a| a.list.as_slice())
    }

    /// The server and session the row `key` names (`Entry::key`): a session of the server the
    /// window works against.
    pub fn inbox_target(&self, key: &str) -> (ServerKey, String) {
        let here = crate::servers::runtime::active(self);
        if let Some(info) = self.sessions.iter().chain(self.inbox_archived()).find(|s| crate::tabs::session_uid(here, &s.id) == key) {
            return (here.clone(), info.id.to_string());
        }
        (here.clone(), key.to_owned())
    }

    /// A row opens its session on its server and adds its tab
    /// (`packages/app/src/shell/titlebar/inbox-model.ts:407-409`, `opencode#66496`).
    pub fn open_inbox_session(&mut self, key: &str, tx: &mut Tx) {
        self.open_inbox_session_mode(key, crate::session::meta::open::OpenMode::Immediate, tx);
    }

    pub(crate) fn open_inbox_session_mode(&mut self, key: &str, mode: crate::session::meta::open::OpenMode, tx: &mut Tx) {
        let (server, id) = self.inbox_target(key);
        crate::servers::runtime::switch(self, &server);
        if !self.session_list_surface() && !self.tabs.iter().any(|t| t.is(&server, &id) && !t.is_draft()) {
            let (title, dir, archived) = self.session(&id).or_else(|| self.inbox_archived().iter().find(|a| a.id == id)).map(|s| (s.title.clone(), s.directory.clone(), s.is_archived())).unwrap_or_default();
            let mut tab = crate::tabs::Tab::session(id.clone(), title, dir).on(server);
            tab.archived = archived;
            self.tabs.push(tab);
            self.save_tabs();
        }
        self.open_mode(&id, mode, tx);
    }

    /// Runs `f` on the server of inbox row `key`, with its session's id.
    pub fn on_inbox_row(&mut self, key: &str, f: impl FnOnce(&mut App, &str)) {
        let (server, id) = self.inbox_target(key);
        crate::servers::runtime::with_server(self, &server, |s| f(s, &id));
    }
}

/// The inbox's own state split into two `Tracked` cells: per-server `branches` (traded via
/// `swap_tracked` during `servers::runtime::Half::swap`) and window-scoped `state`.
#[derive(Default)]
pub struct SidebarInbox {
    pub branches: rune::Tracked<Branches>,
    state: rune::Tracked<SidebarInboxState>,
}

impl SidebarInbox {
    #[inline] pub(crate) fn state_tracked(&self) -> &rune::Tracked<SidebarInboxState> { &self.state }
    #[inline] pub(crate) fn state_untracked(&self) -> &SidebarInboxState { rune::Tracked::untracked(&self.state) }
}
impl std::ops::Deref for SidebarInbox {
    type Target = SidebarInboxState;
    #[inline] fn deref(&self) -> &SidebarInboxState { &self.state }
}
impl std::ops::DerefMut for SidebarInbox {
    #[inline] fn deref_mut(&mut self) -> &mut SidebarInboxState { &mut self.state }
}

/// Window-scoped inbox state (everything except per-server git `branches`).
#[derive(Default)]
pub struct SidebarInboxState {
    /// Wall-clock ms each open request arrived, by request id: a snapshot's requests have no
    /// time, live ones age from their event.
    pub asked: HashMap<String, i64>,
    /// Stamp of active and parked request cells at the last `prune_stale_asked` pass; kept behind
    /// `Cell` so steady ticks skip scanning `asked` without dirtying `Tracked<SidebarInboxState>`.
    asked_prune_stamp: std::cell::Cell<Option<u64>>,
    /// Each server's newest archived root sessions (its session list leaves them out), read
    /// while the window works against it.
    pub(crate) archives: HashMap<ServerKey, Archive>,
    /// The archives and unarchives sent and not answered yet.
    pub(crate) moves: super::moves::Moves,
    /// Another server's rows changed since the inbox last drew.
    pub(crate) redraw: bool,
}

/// Branch lookups each run git on the server, so a few at a time (`BRANCH_BATCH`).
pub use super::branches::Branches;

impl SidebarInboxState {

    /// A request arrived live at `at`.
    pub fn asked(&mut self, id: &str, at: i64) {
        self.asked.entry(id.to_owned()).or_insert_with(|| {
            self.asked_prune_stamp.set(None);
            at
        });
    }
}

/// Order-independent stamp of active and parked request cells; steady ticks run in `O(servers)`
/// (visiting each parked server) and skip scanning `asked` when unchanged.
fn asked_prune_stamp(s: &App, asked_len: usize) -> Option<u64> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut h = DefaultHasher::new();
    (rune::Tracked::id(&s.requests), rune::Tracked::version(&s.requests), asked_len, s.checkout.version()).hash(&mut h);
    let (mut parked_xor, mut parked_sum, mut parked_count, mut complete) = (0u64, 0u64, 0usize, true);
    s.checkout.for_each_parked(|store, _, _, _| {
        if !complete {
            return;
        }
        let Some(cells) = store.parked_vault_cells() else {
            complete = false;
            return;
        };
        let mut eh = DefaultHasher::new();
        cells.requests.hash(&mut eh);
        let token = eh.finish();
        parked_xor ^= token;
        parked_sum = parked_sum.wrapping_add(token);
        parked_count += 1;
    });
    if !complete {
        return None;
    }
    (parked_count, parked_xor, parked_sum).hash(&mut h);
    Some(h.finish())
}

/// Drops answered request timestamps once absent from the active server and every parked server,
/// taking `DerefMut` only when at least one entry is actually stale.
fn prune_stale_asked(s: &mut App) {
    let asked_len = {
        let state = s.sidebar_inbox.state_untracked();
        if state.asked.is_empty() {
            state.asked_prune_stamp.set(None);
            return;
        }
        state.asked.len()
    };
    let Some(stamp) = asked_prune_stamp(s, asked_len) else {
        return;
    };
    if s.sidebar_inbox.state_untracked().asked_prune_stamp.get() == Some(stamp) {
        return;
    }
    let stale = {
        let state = s.sidebar_inbox.state_untracked();
        let active_requests = rune::Tracked::untracked(&s.requests);
        let mut candidates: Vec<&str> = state
            .asked
            .keys()
            .map(String::as_str)
            .filter(|id| !active_requests.iter().any(|(_, r)| r.as_str() == *id))
            .collect();
        if !candidates.is_empty() {
            let mut complete = true;
            s.checkout.for_each_parked(|store, _, _, _| {
                if !complete || candidates.is_empty() {
                    return;
                }
                if store
                    .with_nav_data(|_, _, _, _, requests, _, _, _| {
                        candidates.retain(|id| !requests.iter().any(|(_, r)| r.as_str() == *id));
                    })
                    .is_none()
                {
                    complete = false;
                }
            });
            if !complete {
                return;
            }
        }
        candidates.into_iter().map(str::to_owned).collect::<Vec<String>>()
    };
    if !stale.is_empty() {
        let asked = &mut s.sidebar_inbox.asked;
        for id in stale {
            asked.remove(&id);
        }
    }
    let remaining = s.sidebar_inbox.state_untracked().asked.len();
    let post_stamp = if remaining == 0 {
        None
    } else if remaining == asked_len {
        Some(stamp)
    } else {
        asked_prune_stamp(s, remaining)
    };
    s.sidebar_inbox.state_untracked().asked_prune_stamp.set(post_stamp);
}

/// The inbox's clock: ages tick each second while something works and each minute otherwise,
/// and the shown rows' branches load. True when the sidebar should draw again.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    // Every poll comes here: the inbox is written only when an answered request leaves it.
    prune_stale_asked(s);
    let (has_candidate, draft_dir, to_observe) = collect_branch_work(s);
    let archived = needs_archived(s) && load_archived(s, now, tx);
    if !has_candidate {
        super::branches::sync_wake(&mut s.kernel.slots, None, now, tx);
        return archived;
    }
    archived | sync_branches(s, draft_dir, to_observe, now, tx)
}

/// Read-only branch candidate scan for [`poll`]: checks borrowed `&str` directories against
/// `branches` before allocating `String`s, while still reporting `has_candidate = true` whenever
/// a Draft, Home, or navigation source is present so `sync_branches` can drain in-flight work.
fn collect_branch_work(s: &App) -> (bool, Option<String>, Vec<String>) {
    let route = rune::Tracked::untracked(&s.route);
    let is_draft = matches!(*route, crate::Route::Draft(_));
    let is_home = *route == crate::Route::Home;
    let mut has_candidate = is_draft;
    let mut draft_dir = None;
    let mut to_observe = Vec::new();
    if is_draft || is_home {
        let server = crate::servers::runtime::active(s);
        let branches = rune::Tracked::untracked(&s.sidebar_inbox.branches);
        if is_draft {
            // The new-session page names its folder's branch (`NewSessionBranch`); an explicit
            // draft on screen always loads its branch, while passive Home/Inbox rows stay on
            // `observe`.
            let dir = s.draft_branch_dir();
            if branches.needs_draft(server, Some(dir)) {
                draft_dir = Some(dir.to_owned());
            }
        } else {
            // Home row under the pointer (`hovered`) and Alt-held locations (`alt-hold.ts`) load branches too.
            let hs = s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH);
            if let Some(info) = hs
                .hovered
                .as_deref()
                .and_then(|id| s.session_untracked(id).or_else(|| hs.loaded.iter().find(|x| x.id == id)))
            {
                has_candidate = true;
                if branches.needs_observe(server, info.directory.as_str()) {
                    to_observe.push(info.directory.clone());
                }
            }
            if hs.alt_held {
                for info in s.home_sessions(None) {
                    has_candidate = true;
                    if branches.needs_observe(server, info.directory.as_str()) {
                        to_observe.push(info.directory.clone());
                    }
                }
            }
        }
    }
    let branches = rune::Tracked::untracked(&s.sidebar_inbox.branches);
    let (nav_candidate, nav_dirs) = crate::shell::navigation::source::branch_dirs(s, |server, dir| {
        branches.needs_observe(server, dir)
    });
    has_candidate |= nav_candidate;
    if !nav_dirs.is_empty() {
        if to_observe.is_empty() {
            to_observe = nav_dirs;
        } else {
            to_observe.extend(nav_dirs);
        }
    }
    (has_candidate, draft_dir, to_observe)
}

/// Read-only guard around `s.sidebar_inbox.branches` so idle polls never take `DerefMut` on
/// `s.sidebar_inbox` (which would invalidate the sidebar region every frame).
fn sync_branches(
    s: &mut App,
    draft_dir: Option<String>,
    to_observe: Vec<String>,
    now: f64,
    tx: &mut Tx,
) -> bool {
    let needs_poll = draft_dir.is_some()
        || !to_observe.is_empty()
        || !rune::Tracked::untracked(&s.sidebar_inbox.branches).is_work_quiet(
            crate::servers::runtime::active(s),
            rune::Tracked::untracked(&s.source),
            now,
        );
    if !needs_poll {
        let due = rune::Tracked::untracked(&s.sidebar_inbox.branches).earliest_due();
        super::branches::sync_wake(&mut s.kernel.slots, due, now, tx);
        return false;
    }
    let server = crate::servers::runtime::active(s).clone();
    if draft_dir.is_some() { s.sidebar_inbox.branches.enqueue_draft(&server, draft_dir); }
    if !to_observe.is_empty() { s.sidebar_inbox.branches.observe(&server, to_observe); }
    let waker = (*s.waker).clone();
    let changed = s.sidebar_inbox.branches.poll(&server, rune::Tracked::untracked(&s.source), waker.as_ref(), now);
    let due = rune::Tracked::untracked(&s.sidebar_inbox.branches).earliest_due();
    super::branches::sync_wake(&mut s.kernel.slots, due, now, tx);
    changed
}

#[cfg(feature = "perf-monitor")]
pub(crate) use super::snap::project_heap_bytes;

/// `runtime::poll`, for a server the window isn't checked out on: branches and archived roots load.
pub fn poll_branches(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    needs_archived(s) && load_archived(s, now, tx)
}

fn is_worktree(project: Option<&Project>, dir: &str) -> bool {
    project.is_some_and(|p| !opencode_kit::path::same(opencode_kit::path::trim(&p.directory), opencode_kit::path::trim(dir)))
}

