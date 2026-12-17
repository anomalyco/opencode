//! Desktop's Inbox layout (`shell/titlebar/inbox-model.ts`, `inbox.tsx`, `inbox-working.ts`,
//! `inbox-branch-machine.ts`): every root session of every listed server with the state a person
//! acts on, sorted into the sidebar's groups. A plain projection of each server's session store:
//! the server the window works against read live (`App::sessions`, and the family's requests and
//! work from `session_status`), the others as of their last checkout (`snap`, which the runtime
//! runs as it leaves each). The inbox keeps only its own view state here.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::layout_state::TabLayout;
use crate::{App, Route};

mod archived;
mod sections;

use self::archived::{load_archived, needs_archived};
pub(crate) use self::archived::{ARCHIVED_LIMIT, Archive, parked_archived_readiness, reset_archived, retry_failed_archived};
pub use self::sections::Sections;

/// Recent shows this many before Show more (`RECENT_LIMIT`).
pub const RECENT_LIMIT: usize = 10;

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

/// A root session of a server the window isn't checked out on, as of its last checkout.
#[derive(Clone, Debug)]
pub(super) struct Row {
    pub(super) session: SessionInfo,
    pub(super) status: InboxStatus,
    pub(super) since: Option<i64>,
    pub(super) project: Option<Arc<Project>>,
    pub(super) worktree: bool,
    /// Its folder's branch, once its server's `Branches` read it.
    pub(super) branch: Option<String>,
}

impl Row {
    fn entry<'a>(&'a self, server: &'a ServerKey) -> Entry<'a> {
        Entry {
            server,
            session: &self.session,
            active_ms: self.session.updated,
            status: self.status,
            since: self.since,
            project: self.project.as_deref(),
            worktree: self.worktree,
            branch: self.branch.as_deref(),
        }
    }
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
        let listed = crate::servers::runtime::listed();
        let shown = |key: &ServerKey| key != here && !crate::servers::registry::is_hidden(self, key) && listed.iter().any(|l| l.key == *key && !l.signed_out);
        list.extend(self.sidebar_inbox.servers.iter().filter(|(key, _)| shown(key)).flat_map(|(server, rows)| rows.iter().map(move |r| r.entry(server))));
        // Ties follow listed server order (`inbox-model.ts:164-166`, `:228`, `opencode#67520`).
        let place = |e: &Entry<'_>| listed.iter().position(|l| l.key == *e.server).unwrap_or(usize::MAX);
        list.sort_unstable_by(|a, b| {
            b.active_ms
                .cmp(&a.active_ms)
                .then_with(|| place(a).cmp(&place(b)))
                .then_with(|| a.server.cmp(b.server))
                .then_with(|| a.session.id.cmp(&b.session.id))
        });
        list
    }

    /// The row of root session `id` on `server` as it stands now (a row of `inbox_order`): one
    /// lookup, not the whole list.
    pub fn inbox_entry_of<'a>(&'a self, server: &ServerKey, id: &str) -> Option<Entry<'a>> {
        let here = crate::servers::runtime::active(self);
        if server == here {
            return self.session_untracked(id)
                .or_else(|| self.inbox_archived().iter().find(|a| a.id == id))
                .map(|s| self.inbox_entry_with(here, s, self.project_for_session(s), None));
        }
        let (server, rows) = self.sidebar_inbox.servers.iter().find(|(key, _)| key == server)?;
        rows.iter().find(|r| r.session.id == id).map(|r| r.entry(server))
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

    /// A root session's state and when its age counts from, on the server the window works
    /// against.
    pub(super) fn inbox_status(&self, session: &SessionInfo) -> (InboxStatus, Option<i64>) {
        self.inbox_status_with(session, None)
    }

    fn inbox_status_with(
        &self,
        session: &SessionInfo,
        marks: Option<&crate::session::meta::status::MarksSnapshot<'_>>,
    ) -> (InboxStatus, Option<i64>) {
        let root = session.id.as_str();
        let (permission, form) = marks.map_or_else(|| self.family_requests(root), |m| m.family_requests(root));
        let busy = || marks.map_or_else(|| self.family_busy(root), |m| m.family_busy(root));
        let queued = || marks.map_or_else(|| self.family_queued(root), |m| m.family_queued(root));
        let status = if permission.is_some() {
            InboxStatus::Approval
        } else if form.is_some() {
            InboxStatus::Input
        } else if busy() {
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
            InboxStatus::Working => working_since(session),
            InboxStatus::Approval | InboxStatus::Input => {
                let request = if status == InboxStatus::Approval { permission } else { form };
                request.and_then(|id| self.sidebar_inbox.asked.get(id).copied()).or_else(|| working_since(session)).or(Some(session.updated))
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

    /// The Working shelf opens or shuts (`workingExpanded`).
    pub fn toggle_inbox_working(&mut self) { let w = &mut self.kernel.slots.get_mut(&crate::restore::RESTORE).inbox.working_expanded; *w = !*w; self.record_inbox_shown(); }
    /// Snoozed opens or shuts (`snoozedExpanded`).
    pub fn toggle_inbox_snoozed(&mut self) {
        let ui = &mut self.kernel.slots.get_mut(&crate::restore::RESTORE).inbox;
        ui.snoozed_expanded = !ui.snoozed_expanded;
        self.record_inbox_shown();
    }
    /// Archived opens or shuts (`archivedExpanded`).
    pub fn toggle_inbox_archived(&mut self) { let a = &mut self.kernel.slots.get_mut(&crate::restore::RESTORE).inbox.archived_expanded; *a = !*a; self.record_inbox_shown(); }
    /// Working sessions go to the shelf or into the list (`workingPlacement`).
    pub fn place_inbox_working(&mut self, at: crate::restore::WorkingPlacement) { self.kernel.slots.get_mut(&crate::restore::RESTORE).inbox.working_placement = at; self.record_inbox_shown(); }
    /// Show more / Show less under Recent (`recentExpanded`).
    pub fn toggle_inbox_recent(&mut self) { let r = &mut self.kernel.slots.get_mut(&crate::restore::RESTORE).inbox.recent_expanded; *r = !*r; self.record_inbox_shown(); }

    /// The server and session the inbox row `key` names (`Entry::key`): a session of the server
    /// the window works against when no row of another server has that key.
    pub fn inbox_target(&self, key: &str) -> (ServerKey, String) {
        let here = crate::servers::runtime::active(self);
        if let Some(info) = self.sessions.iter().chain(self.inbox_archived()).find(|s| crate::tabs::session_uid(here, &s.id) == key) {
            return (here.clone(), info.id.to_string());
        }
        let found = self.sidebar_inbox.servers.iter().find_map(|(server, rows)| rows.iter().find(|r| crate::tabs::session_uid(server, &r.session.id) == key).map(|r| (server.clone(), r.session.id.to_string())));
        found.unwrap_or_else(|| (here.clone(), key.to_owned()))
    }

    /// An inbox row opens its session on its server; outside the Inbox layout it also adds a tab
    /// (`packages/app/src/shell/titlebar/inbox-model.ts:407-409`, `opencode#66496`).
    pub fn open_inbox_session(&mut self, key: &str, tx: &mut Tx) {
        self.open_inbox_session_mode(key, crate::session::meta::open::OpenMode::Immediate, tx);
    }

    pub(crate) fn open_inbox_session_mode(&mut self, key: &str, mode: crate::session::meta::open::OpenMode, tx: &mut Tx) {
        let (server, id) = self.inbox_target(key);
        let (title, dir) = self.sidebar_inbox.servers.iter().find(|(k, _)| *k == server).and_then(|(_, rows)| rows.iter().find(|r| r.session.id == id)).map(|r| (r.session.title.clone(), r.session.directory.clone())).unwrap_or_default();
        crate::servers::runtime::switch(self, &server);
        if self.tab_layout() != crate::layout_state::TabLayout::Inbox && !self.tabs.iter().any(|t| t.is(&server, &id) && !t.is_draft()) {
            let (title, dir) = self.session(&id).or_else(|| self.inbox_archived().iter().find(|a| a.id == id)).map_or((title, dir), |s| (s.title.clone(), s.directory.clone()));
            self.tabs.push(crate::tabs::Tab::session(id.clone(), title, dir).on(server));
            self.save_tabs();
        }
        self.open_mode(&id, mode, tx);
        self.record_inbox_shown();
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
    /// The inbox's laid-out height: the Working shelf takes at most 40% of it. Kept behind `Cell`
    /// so vertical resize updates never dirty `Tracked<SidebarInboxState>` on every pixel.
    pub height: std::cell::Cell<f32>,
    /// Last applied 8 pt-quantized Working-shelf `max_h` bucket (`0` when height is unset or hidden).
    pub shelf_max_bucket: std::cell::Cell<u16>,
    /// Last minute bucket drawn by the inbox; kept untracked so 1 Hz working-age ticks stay inside
    /// `view::inbox`'s isolated `RetainedRegion` without invalidating `"sidebar-contents"`.
    tick_minute: std::cell::Cell<i64>,
    tick_wake: std::cell::Cell<TickWake>,
    pub(super) snooze_epoch: std::cell::Cell<u64>,
    pub(super) next_snooze_ms: std::cell::Cell<Option<i64>>,
    /// Each server's newest archived root sessions (its session list leaves them out), read
    /// while the window works against it.
    pub(crate) archives: HashMap<ServerKey, Archive>,
    /// The archives and unarchives sent and not answered yet.
    pub(crate) moves: super::moves::Moves,
    /// The root sessions of each server the window isn't checked out on, in listing order, as of
    /// its last checkout (`snap`), paired with a monotonic `other_servers_gen` counter bumped
    /// strictly on mutation so `other_servers_hash` stays O(1).
    pub(super) servers: ParkedServers,
    /// Version stamp of each server's last `snap`, skipping unchanged rebuilds during `runtime::poll`.
    /// Stored behind `RefCell` so no-op snapshots record their stamp without bumping `Tracked`.
    pub(super) snap_stamps: std::cell::RefCell<HashMap<ServerKey, super::snap::SnapStamp>>,
    /// `runtime::version()` at the last `servers` retain/sort pass, updated untracked when order holds.
    pub(super) servers_order_ver: std::cell::Cell<Option<u64>>,
    /// Another server's rows changed since the inbox last drew.
    pub(crate) redraw: bool,
    /// The rows in order, as last read (`inbox_order`), and the reading whose folders went
    /// to the branch reads.
    pub(crate) order: crate::inbox_order::Kept,
    enqueued: u64,
    /// A row scrolled to, focused once the scroll has built it (`view::inbox`).
    pub(crate) focus_next: Option<(String, bool)>,
    /// Last visible inbox order for the open non-archived session (`inbox.tsx:214`, `opencode#66558`).
    pub(crate) shown: Option<(String, Vec<String>)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum TickWake { #[default] Idle, Armed { due_ms: i64, due_clock: f64 } }

/// Branch lookups each run git on the server, so a few at a time (`BRANCH_BATCH`).
pub use super::branches::Branches;

/// Cached non-active-server inbox snapshots with an O(1) monotonic generation counter bumped
/// strictly when `servers` mutates (`DerefMut` / `IndexMut`), replacing per-poll string hashing.
#[derive(Default)]
pub(super) struct ParkedServers {
    list: Vec<(ServerKey, Vec<Row>)>,
    other_servers_gen: u64,
}

impl ParkedServers {
    #[inline]
    pub(crate) fn generation(&self) -> u64 {
        self.other_servers_gen
    }
}

impl std::ops::Deref for ParkedServers {
    type Target = Vec<(ServerKey, Vec<Row>)>;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.list
    }
}

impl std::ops::DerefMut for ParkedServers {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.other_servers_gen = self.other_servers_gen.wrapping_add(1);
        &mut self.list
    }
}

impl std::ops::Index<usize> for ParkedServers {
    type Output = (ServerKey, Vec<Row>);
    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        &self.list[index]
    }
}

impl std::ops::IndexMut<usize> for ParkedServers {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        self.other_servers_gen = self.other_servers_gen.wrapping_add(1);
        &mut self.list[index]
    }
}

impl<'a> IntoIterator for &'a ParkedServers {
    type Item = &'a (ServerKey, Vec<Row>);
    type IntoIter = std::slice::Iter<'a, (ServerKey, Vec<Row>)>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.list.iter()
    }
}

impl SidebarInboxState {
    /// The window clock stops during sleep. Rearm the wall-clock timer on the first poll back.
    pub(super) fn reset_tick_wake(&self) {
        self.tick_wake.set(TickWake::Idle);
    }

    /// O(1) generation stamp over the other servers' cached rows (`inbox_order`,
    /// `sidebar::list_stamp`), bumped only when `servers` mutates.
    pub(crate) fn other_servers_hash(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.servers.generation().hash(h);
    }

    /// Whether cached snapshots from non-active servers are present for multi-server Inbox.
    #[inline]
    pub(crate) fn has_other_servers(&self) -> bool {
        !self.servers.is_empty()
    }

    /// Whether any cached non-active server snapshot currently holds at least one row.
    #[inline]
    pub(crate) fn has_other_server_rows(&self) -> bool {
        self.servers.iter().any(|(_, rows)| !rows.is_empty())
    }

    /// Descending `(active_ms, settled_ts)` timestamps of cached non-active-server rows so
    /// `sidebar::list_stamp` detects whenever an active-server row overtakes a remote row.
    pub(crate) fn other_server_rank_bounds(&self) -> (Vec<i64>, Vec<i64>) {
        if self.servers.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let cap: usize = self.servers.iter().map(|(_, rows)| rows.len()).sum();
        let mut active = Vec::with_capacity(cap);
        let mut settled = Vec::with_capacity(cap);
        for (_, rows) in &self.servers {
            for r in rows {
                active.push(r.session.updated);
                settled.push(r.since.unwrap_or(0));
            }
        }
        active.sort_unstable_by(|a, b| b.cmp(a));
        settled.sort_unstable_by(|a, b| b.cmp(a));
        (active, settled)
    }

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
    // The new-session page names its folder's branch (`NewSessionBranch`); an explicit draft on
    // screen always loads its branch, while passive Home/Inbox rows stay on `observe`.
    let draft_dir = matches!(*s.route, crate::Route::Draft(_)).then(|| s.draft_dir().to_owned());
    // Home row under the pointer (`hovered`) and Alt-held locations (`alt-hold.ts`) load branches too.
    let (hovered, revealed) = if s.route == crate::Route::Home {
        let hs = s.kernel.slots.get(&crate::home_search::HOME_SEARCH);
        let hovered = hs.hovered.as_deref()
            .and_then(|id| s.session(id).or_else(|| hs.loaded.iter().find(|x| x.id == id)))
            .map(|i| i.directory.clone());
        let revealed = if hs.alt_held { s.home_sessions(None).iter().map(|i| i.directory.clone()).collect() } else { Vec::new() };
        (hovered, revealed)
    } else {
        (None, Vec::new())
    };
    let nav_dirs = crate::shell::navigation::source::branch_dirs(s);
    if s.tab_layout() != TabLayout::Inbox {
        let inbox = s.sidebar_inbox.state_untracked();
        inbox.reset_tick_wake();
        if inbox.next_snooze_ms.take().is_some() {
            // Rebuild on re-entry even if the deadline passed in another layout.
            inbox.snooze_epoch.set(inbox.snooze_epoch.get().wrapping_add(1));
        }
        let archived = needs_archived(s) && load_archived(s, now, tx);
        if draft_dir.is_none() && hovered.is_none() && revealed.is_empty() && nav_dirs.is_empty() { return archived; }
        return archived | sync_branches(s, draft_dir, hovered.into_iter().chain(revealed).chain(nav_dirs), now, tx);
    }
    // A working root's pending requests load in `session_status::poll`, promoting any waiting
    // run from Working to Needs attention reactively once `/permission` and `/form` land
    // (intentional latency improvement over official `packages/app/src/shell/titlebar/inbox.tsx:538, 731-734`,
    // which still gates rendering on its 10 s `inbox.loading()` settle machine).
    // Read first: writing the inbox's state every poll would build the sidebar again each frame.
    if s.sidebar_inbox.focus_next.is_some() && let Some((key, ring)) = s.sidebar_inbox.focus_next.take() {
        tx.focus(key, ring);
    }
    let mut changed = super::cutoff::reconcile_app(s);
    if s.sidebar_inbox.redraw {
        s.sidebar_inbox.redraw = false;
        changed = true;
    }
    changed |= load_archived(s, now, tx);
    let now_ms = *s.now_ms;
    let inbox = s.sidebar_inbox.state_untracked();
    if inbox.next_snooze_ms.get().is_some_and(|due| now_ms >= due) {
        inbox.snooze_epoch.set(inbox.snooze_epoch.get().wrapping_add(1));
        s.sidebar_inbox.redraw = true;
        changed = true;
    }
    let order = s.inbox_order();
    s.record_inbox_shown_with(&order);
    let working_sub_minute = order.rows.iter().enumerate().any(|(idx, r)| {
        r.working
            && !order.groups[crate::inbox_order::Group::Snoozed as usize].contains(&idx)
            && s.inbox_entry_of(&r.server, &r.id)
                .and_then(|e| e.since)
                .is_some_and(|since| now_ms.saturating_sub(since) < 60_000)
    });
    // The rows' folders go to the branch reads once per reading of the rows, not every poll.
    // Check untracked so idle polls never bump `Tracked`, and write through `DerefMut` when
    // `order.generation` advances so visible row-order changes always invalidate `sidebar-contents`.
    let dirs: Vec<String> = if s.sidebar_inbox.state_untracked().enqueued != order.generation {
        // Order changes include deadlines, server visibility and expiry. Idle frames do no scan.
        let due = super::snooze::next_expiry(s, now_ms);
        s.sidebar_inbox.state_untracked().next_snooze_ms.set(due);
        s.sidebar_inbox.enqueued = order.generation;
        order.rows.iter().map(|r| r.directory.clone()).collect()
    } else {
        Vec::new()
    };
    let minute = now_ms.div_euclid(60_000);
    let inbox_untracked = s.sidebar_inbox.state_untracked();
    if inbox_untracked.tick_minute.get() != minute {
        inbox_untracked.tick_minute.set(minute);
        changed = true;
    }
    let step = if working_sub_minute { 1000 } else { 60_000 };
    let next_due_ms = (now_ms.div_euclid(step) + 1) * step;
    let next_due_ms = inbox_untracked.next_snooze_ms.get().map_or(next_due_ms, |d| next_due_ms.min(d));
    let wake_cell = &inbox_untracked.tick_wake;
    if !matches!(wake_cell.get(), TickWake::Armed { due_ms, due_clock } if due_clock > now + 1e-6 && due_ms > now_ms && due_ms <= next_due_ms) {
        let wait_ms = (next_due_ms - now_ms).max(1) as u64;
        wake_cell.set(TickWake::Armed { due_ms: next_due_ms, due_clock: now + wait_ms as f64 / 1000.0 });
        tx.wake_after(Duration::from_millis(wait_ms));
    }
    changed | sync_branches(s, draft_dir, dirs.into_iter().chain(hovered).chain(revealed), now, tx)
}

/// Read-only guard around `s.sidebar_inbox.branches` so idle polls never take `DerefMut` on
/// `s.sidebar_inbox` (which would invalidate the sidebar region every frame).
fn sync_branches(
    s: &mut App,
    draft_dir: Option<String>,
    observe_dirs: impl IntoIterator<Item = String>,
    now: f64,
    tx: &mut Tx,
) -> bool {
    let (needs_draft, to_observe, needs_poll) = {
        let (server, branches) = (crate::servers::runtime::active(s), rune::Tracked::untracked(&s.sidebar_inbox.branches));
        let needs_draft = branches.needs_draft(server, draft_dir.as_deref());
        let to_observe: Vec<_> = observe_dirs.into_iter().filter(|dir| branches.needs_observe(server, dir)).collect();
        let needs_poll = needs_draft || !to_observe.is_empty() || !branches.is_quiet(server, &s.source, now);
        (needs_draft, to_observe, needs_poll)
    };
    if !needs_poll { return false; }
    let server = crate::servers::runtime::active(s).clone();
    if needs_draft { s.sidebar_inbox.branches.enqueue_draft(&server, draft_dir); }
    if !to_observe.is_empty() { s.sidebar_inbox.branches.observe(&server, to_observe); }
    let waker = (*s.waker).clone();
    s.sidebar_inbox.branches.poll(&server, &s.source, waker.as_ref(), now, tx)
}

#[cfg(feature = "perf-monitor")]
pub(crate) use super::snap::project_heap_bytes;
pub use super::snap::snap;

/// `runtime::poll`, for a server the window isn't checked out on: branches and archived roots load.
pub fn poll_branches(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let archived = needs_archived(s) && load_archived(s, now, tx);
    if archived { snap(s); }
    if s.tab_layout() != TabLayout::Inbox || rune::Tracked::untracked(&s.sidebar_inbox.branches).is_quiet(crate::servers::runtime::active(s), &s.source, now) {
        return archived;
    }
    let (server, waker) = (crate::servers::runtime::active(s).clone(), (*s.waker).clone());
    archived | s.sidebar_inbox.branches.poll(&server, &s.source, waker.as_ref(), now, tx)
}

/// The age beside a row: "now" under a minute ("12s" while working), then m, h, d.
pub fn age(status: InboxStatus, since: Option<i64>, now_ms: i64) -> Option<String> {
    let seconds = ((now_ms - since?) / 1000).max(0);
    Some(match seconds {
        s if s < 60 && status == InboxStatus::Working => opencode_i18n::plural!("sidebar.inbox.elapsed.seconds", s),
        s if s < 60 => opencode_i18n::t!("sidebar.inbox.time.now").into(),
        s if s < 3600 => opencode_i18n::plural!("sidebar.inbox.elapsed.minutes", s / 60),
        s if s < 86_400 => opencode_i18n::plural!("sidebar.inbox.elapsed.hours", s / 3600),
        s => opencode_i18n::plural!("sidebar.inbox.elapsed.days", s / 86_400),
    })
}

pub(super) fn is_worktree(project: Option<&Project>, dir: &str) -> bool {
    project.is_some_and(|p| !opencode_kit::path::same(opencode_kit::path::trim(&p.directory), opencode_kit::path::trim(dir)))
}

/// The layout's test scene: Home with the fixture's sessions in the Inbox, one in each state. The
/// fixture already has a permission waiting, two runs and two unread; this adds a question
/// waiting, a failed run and when the runs started.
#[cfg(not(target_arch = "wasm32"))]
fn scene(s: &mut App) {
    *s.layout = crate::layout_state::Shell::at_rest(TabLayout::Inbox);
    s.settings.tab_layout = TabLayout::Inbox;
    let now = *s.now_ms;
    s.requests.insert(("ses_fx0003aaaaaaaaaaaaaaaaaa".into(), "que_fx0001".into()));
    for (id, busy) in [("ses_fx0006aaaaaaaaaaaaaaaaaa", 95_000), ("ses_fx0018aaaaaaaaaaaaaaaaaa", 12_000)] {
        if let Some(info) = s.sessions.iter_mut().find(|i| i.id == id) { info.busy = opencode_kit::model::OptTimestamp::some(now - busy); }
    }
    if let Some(info) = s.sessions.iter_mut().find(|i| i.id == "ses_fx0007aaaaaaaaaaaaaaaaaa") { info.set_outcome(Some("failed")); }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [("layout-inbox", scene)]);
