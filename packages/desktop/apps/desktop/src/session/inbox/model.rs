//! Desktop's Inbox layout (`shell/titlebar/inbox-model.ts`, `inbox.tsx`, `inbox-working.ts`,
//! `inbox-branch-machine.ts`): every root session of every listed server with the state a person
//! acts on, sorted into the sidebar's groups. A plain projection of each server's session store:
//! the server the window works against read live (`App::sessions`, and the family's requests and
//! work from `session_status`), the others as of their last checkout (`snap`, which the runtime
//! runs as it leaves each). The inbox keeps only its own view state here.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::layout_state::TabLayout;
use crate::{App, Route, Source};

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

/// The sidebar's groups, in their order (`inbox.tsx` `sections`).
#[derive(Default)]
pub struct Sections<'a> {
    /// The open session when no group shows it (past Recent's cap): unheaded, first.
    pub current: Vec<Entry<'a>>,
    pub needs: Vec<Entry<'a>>,
    /// Pinned sessions in pin order, then settled ones newest first.
    pub recent: Vec<Entry<'a>>,
    /// How many of `recent` are pinned: they lead it, and Show more doesn't count them.
    pub pinned: usize,
    /// Recent has more settled sessions than `RECENT_LIMIT`.
    pub more: bool,
    /// On the shelf below the list, or a group between Recent and Archived (`workingPlacement`).
    pub working: Vec<Entry<'a>>,
    /// Selected session index in `working`, kept visible while collapsed (`opencode#66500`).
    pub selected_working: Option<usize>,
    /// Selected session index in `archived`, kept visible while collapsed (`opencode#67280`).
    pub selected_archived: Option<usize>,
    /// Archived sessions, newest archived first: listed under a header that folds.
    pub archived: Vec<Entry<'a>>,
}

fn peek_slice<'s, 'a>(items: &'s [Entry<'a>], expanded: bool, selected: Option<usize>) -> &'s [Entry<'a>] {
    if expanded { items } else if let Some(at) = selected.filter(|&i| i < items.len()) { &items[at..=at] } else { &[] }
}

impl<'a> Sections<'a> {
    /// Reachable rows under `ui`: collapsed Working (`#66500`) and Archived (`#67280`) peek their selected row.
    pub fn rows(&self, ui: crate::restore::InboxUi) -> Vec<&Entry<'a>> {
        let working = peek_slice(&self.working, ui.working_expanded, self.selected_working);
        let archived = peek_slice(&self.archived, ui.archived_expanded, self.selected_archived);
        let list = self.current.iter().chain(&self.needs).chain(&self.recent);
        match ui.working_placement {
            crate::restore::WorkingPlacement::Shelf => list.chain(archived).chain(working).collect(),
            crate::restore::WorkingPlacement::Inline => list.chain(working).chain(archived).collect(),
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
            rune::Tracked::untracked(&self.sessions)
                .iter()
                .filter(|s| s.parent.is_none())
                .chain(self.inbox_archived().iter().filter(|a| self.session_untracked(&a.id).is_none()))
                .map(|s| self.inbox_entry_with(here, s, resolver.resolve(self, s)))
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
                .map(|s| self.inbox_entry_with(here, s, self.project_for_session(s)));
        }
        let (server, rows) = self.sidebar_inbox.servers.iter().find(|(key, _)| key == server)?;
        rows.iter().find(|r| r.session.id == id).map(|r| r.entry(server))
    }

    fn inbox_entry_with<'a>(&'a self, server: &'a ServerKey, session: &'a SessionInfo, project: Option<&'a Project>) -> Entry<'a> {
        let (status, since) = self.inbox_status(session);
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
        let root = session.id.as_str();
        let (permission, form) = self.family_requests(root);
        let status = if permission.is_some() {
            InboxStatus::Approval
        } else if form.is_some() {
            InboxStatus::Input
        } else if self.family_busy(root) {
            InboxStatus::Working
        } else if !session.unread() && !crate::session_menu::unread::manual(self, crate::servers::runtime::active(self), root) {
            InboxStatus::Ready
        } else if session.outcome_str() == Some("failed") {
            InboxStatus::Failed
        } else {
            InboxStatus::Done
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

    /// The groups the sidebar shows (`SidebarInbox`'s `sections`).
    pub fn inbox_sections(&self) -> Sections<'_> {
        let ui = self.kernel.slots.get(&crate::restore::RESTORE).inbox;
        self.inbox_sections_with(ui.recent_expanded, ui.archived_expanded)
    }

    /// [`App::inbox_sections`] with Recent and Archived shut or open (`expanded`, `archived`)
    /// whatever the window's toggles say.
    pub fn inbox_sections_with(&self, expanded: bool, archived: bool) -> Sections<'_> {
        let list = self.inbox_entries();
        // Pins are shared with the other sidebar layouts. They lead Recent in their own order,
        // whatever the session's state (`inbox.tsx` `sections`).
        let pins = &crate::tabs::pins::state(self).doc;
        let rank = |e: &Entry<'_>| pins.refs().position(|r| r.server == *e.server && r.session_id == e.session.id);
        let mut top: Vec<(usize, Entry<'_>)> = list.iter().filter_map(|e| rank(e).map(|at| (at, *e))).collect();
        top.sort_unstable_by_key(|(at, _)| *at);
        // An automation's sessions (Flow's) stay out of it; the open one still shows, as `current`.
        let rest: Vec<Entry<'_>> = list.iter().filter(|e| rank(e).is_none() && !crate::view::is_automation(&e.session.title)).copied().collect();
        let active = || rest.iter().filter(|e| !e.session.is_archived()).copied();
        // An archived session that asks for something joins Needs attention until it's answered,
        // then goes back to Archived (`inbox.tsx` `sections`, opencode#66327).
        let mut needs: Vec<_> = rest.iter().filter(|e| e.waiting()).copied().collect();
        needs.sort_unstable_by(|a, b| {
            a.since
                .unwrap_or(i64::MAX)
                .cmp(&b.since.unwrap_or(i64::MAX))
                .then_with(|| b.active_ms.cmp(&a.active_ms))
                .then_with(|| a.server.cmp(b.server))
                .then_with(|| a.session.id.cmp(&b.session.id))
        });
        let mut settled: Vec<(usize, Entry<'_>)> = active()
            .filter(|e| matches!(e.status, InboxStatus::Done | InboxStatus::Failed | InboxStatus::Ready) && super::cutoff::passes(e.session, e.since, super::cutoff::for_server(self, e.server)))
            .enumerate()
            .collect();
        fn settled_cmp((ia, a): &(usize, Entry<'_>), (ib, b): &(usize, Entry<'_>)) -> std::cmp::Ordering {
            b.since.unwrap_or(0).cmp(&a.since.unwrap_or(0)).then_with(|| ia.cmp(ib))
        }
        let more = settled.len() > RECENT_LIMIT;
        if !expanded && more {
            settled.select_nth_unstable_by(RECENT_LIMIT, settled_cmp);
            settled.truncate(RECENT_LIMIT);
        }
        settled.sort_unstable_by(settled_cmp);
        let pinned = top.len();
        let recent: Vec<_> = top.into_iter().map(|(_, e)| e).chain(settled.into_iter().map(|(_, e)| e)).collect();
        // `time.updated` moves with every message of a run, so Working keeps run-start order.
        let mut working: Vec<_> = active().filter(|e| e.status == InboxStatus::Working).collect();
        working.sort_unstable_by(|a, b| {
            let start = |e: &Entry<'_>| working_since(e.session).unwrap_or(i64::MAX);
            start(a).cmp(&start(b)).then_with(|| a.session.id.cmp(&b.session.id))
        });
        let mut filed: Vec<_> = rest.iter().filter(|e| e.session.is_archived() && !e.waiting() && (self.inbox_selected(e) || super::cutoff::archived_passes(e.session, super::cutoff::for_server(self, e.server)))).copied().collect();
        filed.sort_unstable_by(|a, b| {
            b.session
                .archived()
                .unwrap_or(0)
                .cmp(&a.session.archived().unwrap_or(0))
                .then_with(|| b.active_ms.cmp(&a.active_ms))
                .then_with(|| a.server.cmp(b.server))
                .then_with(|| a.session.id.cmp(&b.session.id))
        });
        let selected_archived = filed.iter().position(|e| self.inbox_selected(e));
        let listed = peek_slice(&filed, archived, selected_archived);
        let shown = |e: &Entry<'_>| [&needs[..], &recent[..], &working[..], listed].iter().any(|g| g.iter().any(|x| x.server == e.server && x.session.id == e.session.id));
        let selected_working = working.iter().position(|e| self.inbox_selected(e));
        let current = list.iter().find(|e| self.inbox_selected(e)).filter(|e| !shown(e)).copied().into_iter().collect();
        Sections { current, needs, recent, pinned, more, working, selected_working, selected_archived, archived: filed }
    }

    /// The Working shelf opens or shuts (`workingExpanded`).
    pub fn toggle_inbox_working(&mut self) { let w = &mut self.kernel.slots.get_mut(&crate::restore::RESTORE).inbox.working_expanded; *w = !*w; self.record_inbox_shown(); }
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
    /// The inbox's laid-out height: the Working shelf takes at most 40% of it.
    pub height: f32,
    /// The age labels' last tick: seconds while something works, minutes otherwise.
    tick: i64,
    tick_wake: std::cell::Cell<TickWake>,
    /// Each server's newest archived root sessions (its session list leaves them out), read
    /// while the window works against it.
    pub(crate) archives: HashMap<ServerKey, Archive>,
    /// The archives and unarchives sent and not answered yet.
    pub(crate) moves: super::moves::Moves,
    /// The root sessions of each server the window isn't checked out on, in listing order, as of
    /// its last checkout (`snap`).
    pub(super) servers: Vec<(ServerKey, Vec<Row>)>,
    /// Version stamp of each server's last `snap`, skipping unchanged rebuilds during `runtime::poll`.
    pub(super) snap_stamps: HashMap<ServerKey, super::snap::SnapStamp>,
    /// `runtime::version()` at the last `servers` retain/sort pass.
    pub(super) servers_order_ver: Option<u64>,
    /// Another server's rows changed since the inbox last drew.
    pub(crate) redraw: bool,
    /// The first load, which shows Desktop's loader in the inbox's place.
    settle: Settle,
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

const SETTLE_TIMEOUT_MS: i64 = 10_000;

/// Whether the reveal timer (`SETTLE_TIMEOUT_MS`) has started (`timerArmed` in `inbox-settle-machine.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RevealTimer { #[default] Unarmed, Armed { since: i64 } }

/// The inbox's first load (`packages/app/src/shell/titlebar/inbox-settle-machine.ts`): settles
/// once the session list is in and every working root's requests are read, or when the timeout
/// passes; once settled it stays settled, so a session starting later never blanks it. Unlike
/// Desktop, `session_status::RequestReads` owns pending-request fetches, so `heard` lives only
/// in `Loading` and drops on settle (and there is no `Disposed` variant).
#[derive(Clone, Debug)]
enum Settle { Loading { timer: RevealTimer, heard: Heard }, Settled }
impl Default for Settle {
    fn default() -> Self { Self::Loading { timer: RevealTimer::Unarmed, heard: Heard::default() } }
}

enum SettleEvent<'a> { HeardSessions, HeardPending(&'a str), Sync { live: bool, working: &'a [String], now: i64 } }
enum SettleEffect { None, PendingAdded, WakeAfter(Duration), Settled }

impl Settle {
    fn step(&mut self, event: SettleEvent<'_>) -> SettleEffect {
        match (self, event) {
            (Self::Loading { heard, .. }, SettleEvent::HeardSessions) => { heard.sessions = true; SettleEffect::None }
            (Self::Loading { heard, .. }, SettleEvent::HeardPending(s)) => {
                if heard.read.insert(s.to_owned()) { SettleEffect::PendingAdded } else { SettleEffect::None }
            }
            (state @ Self::Loading { .. }, SettleEvent::Sync { live, working, now }) => {
                let Self::Loading { timer, heard } = state else { unreachable!() };
                let since = match *timer {
                    RevealTimer::Unarmed if !live => { *state = Self::Settled; return SettleEffect::Settled; }
                    RevealTimer::Unarmed => { *timer = RevealTimer::Armed { since: now }; now }
                    RevealTimer::Armed { since } => since,
                };
                if !(heard.sessions && working.iter().all(|id| heard.read.contains(id))) && now - since < SETTLE_TIMEOUT_MS {
                    return SettleEffect::WakeAfter(Duration::from_millis((since + SETTLE_TIMEOUT_MS - now).max(1) as u64));
                }
                *state = Self::Settled;
                SettleEffect::Settled
            }
            (Self::Settled, _) => SettleEffect::None,
        }
    }
}

/// What the first load waits on: the session list, and which sessions' pending requests are read.
#[derive(Clone, Debug, Default)]
struct Heard { sessions: bool, read: HashSet<String> }

type ArchivedSlot = Arc<Mutex<Option<Result<Vec<SessionInfo>, ()>>>>;

/// How many archived root sessions one server page fetches.
pub(crate) const ARCHIVED_LIMIT: usize = 50;

/// A server's archived root sessions as last read, and the read.
#[derive(Default)]
pub(crate) struct Archive {
    pub(crate) list: Vec<SessionInfo>,
    fetch: ArchivedFetch,
}

/// One-shot fetch of the newest archived root sessions (`ARCHIVED_LIMIT`): mirrors [`Branches`]'s
/// bounded backoff retries (`BRANCH_RETRY_LIMIT`) on failure before resting as `Failed`.
#[derive(Default)]
enum ArchivedFetch { #[default] Idle, Loading { failures: u32, started_ms: i64, landed: ArchivedSlot }, Retrying { failures: u32, due: f64 }, Loaded, Failed }
enum ArchivedEvent { Poll { now: f64, now_ms: i64 }, Landed { result: Result<Vec<SessionInfo>, ()>, now: f64 }, SpawnFailed, Reset }
enum ArchivedEffect { Spawn(ArchivedSlot), WakeAfter(Duration), Loaded { list: Vec<SessionInfo>, started_ms: i64 } }

impl ArchivedFetch {
    fn begin(&mut self, failures: u32, started_ms: i64) -> Option<ArchivedEffect> {
        let slot: ArchivedSlot = Arc::new(Mutex::new(None));
        *self = Self::Loading { failures, started_ms, landed: Arc::clone(&slot) };
        Some(ArchivedEffect::Spawn(slot))
    }

    fn step(&mut self, event: ArchivedEvent) -> Option<ArchivedEffect> {
        match (std::mem::take(self), event) {
            (Self::Idle, ArchivedEvent::Poll { now_ms, .. }) => self.begin(0, now_ms),
            (Self::Retrying { failures, due }, ArchivedEvent::Poll { now, now_ms }) if due <= now + 1e-9 => self.begin(failures, now_ms),
            (Self::Retrying { failures, due }, ArchivedEvent::Poll { now, .. }) => {
                *self = Self::Retrying { failures, due };
                Some(ArchivedEffect::WakeAfter(Duration::from_secs_f64((due - now).max(0.0))))
            }
            (Self::Loading { failures, started_ms, .. }, ArchivedEvent::Landed { result, now }) => match result {
                Ok(list) => { *self = Self::Loaded; Some(ArchivedEffect::Loaded { list, started_ms }) }
                Err(()) if failures >= BRANCH_RETRY_LIMIT => { *self = Self::Failed; None }
                Err(()) => {
                    let delay = (BRANCH_RETRY_DELAY * f64::from(1u32 << failures)).min(BRANCH_RETRY_MAX_DELAY);
                    *self = Self::Retrying { failures: failures + 1, due: now + delay };
                    Some(ArchivedEffect::WakeAfter(Duration::from_secs_f64(delay)))
                }
            },
            (Self::Loading { failures: 0, .. }, ArchivedEvent::SpawnFailed) | (_, ArchivedEvent::Reset) => { *self = Self::Idle; None }
            (Self::Loading { failures, .. }, ArchivedEvent::SpawnFailed) => { *self = Self::Retrying { failures, due: 0.0 }; None }
            (state, _) => { *self = state; None }
        }
    }
}

/// Branch lookups each run git on the server, so a few at a time (`BRANCH_BATCH`).
pub use super::branches::Branches;
use super::branches::{BRANCH_RETRY_DELAY, BRANCH_RETRY_LIMIT, BRANCH_RETRY_MAX_DELAY};

impl SidebarInboxState {
    /// What of the other servers' rows a row's place depends on (`inbox_order`).
    pub(crate) fn other_servers_hash(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        for (server, rows) in &self.servers {
            server.hash(h);
            rows.len().hash(h);
            for r in rows {
                (&r.session.id, &r.session.title, r.session.updated, r.session.archived(), r.status, r.since).hash(h);
            }
        }
    }

    /// Whether cached snapshots from non-active servers are present for multi-server Inbox.
    #[inline]
    pub(crate) fn has_other_servers(&self) -> bool {
        !self.servers.is_empty()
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
    pub fn asked(&mut self, id: &str, at: i64) { self.asked.entry(id.to_owned()).or_insert(at); }
    /// Whether the inbox still shows its loader.
    pub fn loading(&self) -> bool { matches!(self.settle, Settle::Loading { .. }) }
    /// The server's session list arrived.
    pub fn heard_sessions(&mut self) { self.settle.step(SettleEvent::HeardSessions); }
    pub fn settled(&self) -> bool { matches!(self.settle, Settle::Settled) }
    /// A session's pending requests arrived.
    pub fn heard_pending(&mut self, session: &str) -> bool { matches!(self.settle.step(SettleEvent::HeardPending(session)), SettleEffect::PendingAdded) }

    /// Starts or finishes the first load at `now` (wall ms), waiting on the requests of the
    /// `working` roots: a source with nothing to wait for (a fixture) settles at once. True when
    /// the loader goes.
    fn settle(&mut self, live: bool, working: &[String], now: i64, tx: &mut Tx) -> bool {
        match self.settle.step(SettleEvent::Sync { live, working, now }) {
            SettleEffect::WakeAfter(after) => { tx.wake_after(after); false }
            SettleEffect::Settled => true,
            SettleEffect::None | SettleEffect::PendingAdded => false,
        }
    }
}

/// The first load's settling, now rather than at the next poll.
pub fn settle_now(s: &mut App, tx: &mut Tx) -> bool {
    if s.sidebar_inbox.settled() { return false; }
    let (live, working) = (s.live(), s.inbox_request_ids());
    s.sidebar_inbox.settle(live, &working, *s.now_ms, tx)
}

/// The inbox's clock: ages tick each second while something works and each minute otherwise,
/// and the shown rows' branches load. True when the sidebar should draw again.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    // Every poll comes here: the inbox is written only when an answered request leaves it.
    if s.sidebar_inbox.asked.keys().any(|id| !s.requests.iter().any(|(_, r)| r == id)) {
        s.sidebar_inbox.asked.retain(|id, _| s.requests.iter().any(|(_, r)| r == id));
    }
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
        s.sidebar_inbox.state_untracked().tick_wake.set(TickWake::Idle);
        let archived = needs_archived(s) && load_archived(s, now, tx);
        if draft_dir.is_none() && hovered.is_none() && revealed.is_empty() && nav_dirs.is_empty() { return archived; }
        return archived | sync_branches(s, draft_dir, hovered.into_iter().chain(revealed).chain(nav_dirs), now, tx);
    }
    // A working root's pending requests load in `session_status::poll`, so a run waiting on a
    // person shows in Needs attention rather than Working (`inbox-settle-machine`).
    // Read first: writing the inbox's state every poll would build the sidebar again each frame.
    if s.sidebar_inbox.focus_next.is_some() && let Some((key, ring)) = s.sidebar_inbox.focus_next.take() {
        tx.focus(key, ring);
    }
    let mut changed = super::cutoff::reconcile_app(s) | settle_now(s, tx);
    if s.sidebar_inbox.redraw {
        s.sidebar_inbox.redraw = false;
        changed = true;
    }
    changed |= load_archived(s, now, tx);
    s.record_inbox_shown();
    let order = s.inbox_order();
    let working = order.rows.iter().any(|r| r.working);
    // The rows' folders go to the branch reads once per reading of the rows, not every poll.
    let dirs: Vec<String> = if s.sidebar_inbox.enqueued != order.generation {
        s.sidebar_inbox.enqueued = order.generation;
        order.rows.iter().map(|r| r.directory.clone()).collect()
    } else {
        Vec::new()
    };
    let step = if working { 1000 } else { 60_000 };
    let tick = s.now_ms.div_euclid(step);
    if s.sidebar_inbox.tick != tick {
        s.sidebar_inbox.tick = tick;
        changed = true;
    }
    let next_due_ms = (tick + 1) * step;
    let wake_cell = &s.sidebar_inbox.state_untracked().tick_wake;
    if !matches!(wake_cell.get(), TickWake::Armed { due_ms, due_clock } if due_clock > now + 1e-6 && due_ms <= next_due_ms) {
        let wait_ms = (next_due_ms - *s.now_ms).max(1) as u64;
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
        let (server, branches) = (crate::servers::runtime::active(s), &s.sidebar_inbox.branches);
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

/// Reads the newest archived root sessions once (`ARCHIVED_LIMIT`), retrying on failure with
/// bounded backoff, and takes them in. True when they land.
fn load_archived(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let here = crate::servers::runtime::active(s);
    // Read first: every poll comes here, and a write to the inbox draws the sidebar again.
    let (landed, resting) = match s.sidebar_inbox.archives.get(here).map(|a| &a.fetch) {
        Some(ArchivedFetch::Loading { landed, .. }) => (landed.lock().unwrap_or_else(|e| e.into_inner()).take(), true),
        None | Some(ArchivedFetch::Idle) => (None, false),
        Some(ArchivedFetch::Retrying { due, .. }) => (None, *due > now + 1e-9),
        Some(ArchivedFetch::Loaded | ArchivedFetch::Failed) => (None, true),
    };
    if let Some(result) = landed {
        let here = here.clone();
        let archive = s.sidebar_inbox.archives.entry(here).or_default();
        return match archive.fetch.step(ArchivedEvent::Landed { result, now }) {
            Some(ArchivedEffect::Loaded { list, started_ms }) => {
                // Keep sessions archived locally while the read ran ahead of the fresh server page.
                let mut next: Vec<SessionInfo> = archive.list.drain(..).filter(|a| a.archived().is_some_and(|t| t >= started_ms) && !list.iter().any(|r| r.id == a.id)).collect();
                next.extend(list);
                archive.list = next;
                true
            }
            Some(ArchivedEffect::WakeAfter(after)) => { tx.wake_after(after); false }
            _ => false,
        };
    }
    if resting { return false; }
    let Source::Live { server, requests: Some(_), .. } = &*s.source else { return false };
    let (here, server, wake, now_ms) = (here.clone(), server.clone(), (*s.waker).clone(), *s.now_ms);
    let archive = s.sidebar_inbox.archives.entry(here).or_default();
    match archive.fetch.step(ArchivedEvent::Poll { now, now_ms }) {
        Some(ArchivedEffect::Spawn(slot)) => {
            if rune::task::spawn("inbox-archived", move || {
                let path = format!("/api/session?parentID=null&archived=true&order=desc&limit={ARCHIVED_LIMIT}");
                let result = server.get(&path).map(|v| opencode_kit::model::parse_sessions(&v)).map_err(|_| ());
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
                if let Some(w) = wake { w(); }
            }).is_err() { archive.fetch.step(ArchivedEvent::SpawnFailed); }
        }
        Some(ArchivedEffect::WakeAfter(after)) => tx.wake_after(after),
        _ => {}
    }
    false
}

fn needs_archived(s: &App) -> bool { s.tab_layout() == TabLayout::Inbox || (s.settings.new_navigation_enabled() && s.settings.new_navigation.archived) }

pub(crate) fn reset_archived(s: &mut App) {
    let here = crate::servers::runtime::active(s).clone();
    if let Some(a) = s.sidebar_inbox.archives.get_mut(&here) { a.fetch.step(ArchivedEvent::Reset); }
}

/// Clears a permanently-failed archived fetch when the server stream opens (`Incoming::Opened`),
/// so a slow sidecar boot doesn't leave archived sessions stuck empty.
pub(crate) fn retry_failed_archived(s: &mut App) {
    let here = crate::servers::runtime::active(s).clone();
    if let Some(a) = s.sidebar_inbox.archives.get_mut(&here) && matches!(a.fetch, ArchivedFetch::Failed) {
        a.fetch.step(ArchivedEvent::Reset);
    }
}

pub(crate) use super::snap::project_heap_bytes;
pub use super::snap::snap;

/// Non-swapping tri-state readiness check for parked-server archived-root fetches (`load_archived`).
pub(crate) fn parked_archived_readiness(
    s: &App, key: &ServerKey, source: &Source, now: f64, now_inst: rune::time::Instant,
) -> crate::tick::ParkedReadiness {
    use crate::tick::ParkedReadiness as R;
    if !needs_archived(s) { return R::Idle; }
    let live = matches!(source, Source::Live { requests: Some(_), .. });
    match s.sidebar_inbox.archives.get(key).map(|a| &a.fetch) {
        Some(ArchivedFetch::Loading { landed, .. }) if landed.lock().unwrap_or_else(|e| e.into_inner()).is_some() => R::ReadyNow,
        Some(ArchivedFetch::Retrying { due, .. }) if live => R::from_clock_due(*due, now, now_inst),
        None | Some(ArchivedFetch::Idle) if live => R::ReadyNow,
        _ => R::Idle,
    }
}

/// `runtime::poll`, for a server the window isn't checked out on: branches and archived roots load.
pub fn poll_branches(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let archived = needs_archived(s) && load_archived(s, now, tx);
    if archived { snap(s); }
    if s.tab_layout() != TabLayout::Inbox || s.sidebar_inbox.branches.is_quiet(crate::servers::runtime::active(s), &s.source, now) {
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

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [("layout-inbox", scene)]);
