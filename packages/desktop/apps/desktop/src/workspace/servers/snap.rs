//! Cached per-server tab snapshots ([`Snap`]) taken when leaving a server checkout.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::FxHashMap;

use crate::layout_state::TabLayout;
use crate::{App, Source, TabStatus};

pub(crate) type CellVer = (u64, u64);

/// What a tab of a server the window isn't checked out on shows, as of its last checkout.
#[derive(Clone, Debug, Default)]
pub(super) struct Snap {
    pub(super) read_menu: Option<bool>,
    pub(super) status: Option<TabStatus>,
    pub(super) project: Option<Arc<Project>>,
    /// Its server has its session.
    pub(super) known: bool,
    /// Whether this tab's session family was actively busy (running, inbox pending, or permission)
    /// once `active_sync` settled, independent of foreground badge hiding (`status_here`).
    pub(super) busy: bool,
}

fn same_project(a: &Project, b: &Project) -> bool {
    let Project { id: a_id, name: a_name, directory: a_dir, active: a_active, icon: a_icon } = a;
    let Project { id: b_id, name: b_name, directory: b_dir, active: b_active, icon: b_icon } = b;
    a_id == b_id && a_name == b_name && a_dir == b_dir && a_active == b_active && a_icon == b_icon
}

impl PartialEq for Snap {
    fn eq(&self, other: &Self) -> bool {
        self.read_menu == other.read_menu
            && self.status == other.status
            && self.known == other.known
            && self.busy == other.busy
            && match (&self.project, &other.project) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || same_project(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

/// Core per-server cell version stamp shared by tab and Inbox snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CoreServerStamp {
    sessions: CellVer,
    projects: CellVer,
    running: CellVer,
    working_jobs: u64,
    requests: CellVer,
    pending: CellVer,
    inboxes: CellVer,
    settings: CellVer,
    new_worktree: CellVer,
    permission_sent: CellVer,
    menus: CellVer,
    project_sandboxes_ver: u64,
    unread_gen: u64,
}

impl CoreServerStamp {
    pub(crate) fn capture(s: &App) -> Self {
        Self {
            // Neither tab snapshots nor Inbox rows read `SessionInfo.cost`, so pure
            // `session.usage.updated` ticks must not invalidate parked or active snapshots.
            sessions: crate::session_cost::sessions_structural_version(s),
            projects: cell(&s.projects),
            running: cell(&s.running),
            working_jobs: s.working_jobs_version(s.checkout.active_untracked()),
            requests: cell(&s.requests),
            pending: cell(&s.pending),
            inboxes: cell(&s.inboxes),
            settings: cell(&s.settings),
            new_worktree: slot(s, &crate::new_worktree::NEW_WORKTREE),
            permission_sent: slot(s, &crate::permission::PERMISSION_SENT),
            menus: slot(s, &crate::session_menu::MENUS),
            project_sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
            unread_gen: crate::session_menu::unread::current_generation(),
        }
    }
}

/// Exact version stamp of every input read by [`snap_tabs`] for one checked-out server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TabSnapStamp {
    tabs: CellVer,
    route: CellVer,
    core: CoreServerStamp,
    synced: bool,
}

/// Input stamp for deciding whether `background` needs to refresh `inbox_model::snap` on `key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InboxSnapStamp {
    tab: TabSnapStamp,
    recent_page: CellVer,
    servers_ver: u64,
    branches: (u64, u64),
    asked_len: usize,
    asked_hash: u64,
}

fn hash_asked(asked: &HashMap<String, i64>) -> u64 {
    if asked.is_empty() { return 0; }
    asked.iter().fold(0u64, |acc, (k, v)| {
        let mut h = DefaultHasher::new();
        (k, v).hash(&mut h);
        acc ^ h.finish()
    })
}

/// Memoized per-server snapshot input stamps stored in `RefCell`s so cache hits/updates never
/// trigger `DerefMut` on `App::checkout` when no `Snap` entry changed. Keyed by the app's own
/// server keys, so Fx: these are probed on every background snapshot poll.
#[derive(Default)]
pub(super) struct Stamps {
    tabs: RefCell<FxHashMap<ServerKey, TabSnapStamp>>,
    inbox: RefCell<FxHashMap<ServerKey, InboxSnapStamp>>,
    snaps_digest: Cell<u64>,
    pruned_tabs: Cell<Option<CellVer>>,
}

impl Stamps {
    pub(super) fn forget(&self, key: &ServerKey) {
        self.tabs.borrow_mut().remove(key);
        self.inbox.borrow_mut().remove(key);
    }
}

#[inline]
pub(crate) fn cell<T>(t: &Tracked<T>) -> CellVer { (Tracked::id(t), Tracked::version(t)) }

#[inline]
fn slot<T: 'static>(s: &App, id: &'static opencode_kernel::Slot<T>) -> CellVer {
    (s.kernel.slots.cell_id(id), s.kernel.slots.version(id))
}

pub(super) fn tab_stamp(s: &App) -> TabSnapStamp {
    TabSnapStamp {
        tabs: cell(&s.tabs),
        route: cell(&s.route),
        core: CoreServerStamp::capture(s),
        synced: Tracked::untracked(&s.stops).active_sync.synced(),
    }
}

fn inbox_stamp(s: &App, tab: TabSnapStamp) -> InboxSnapStamp {
    let inbox = s.sidebar_inbox.state_untracked();
    InboxSnapStamp {
        tab,
        recent_page: cell(&s.recent_page),
        servers_ver: super::runtime::version(),
        branches: Tracked::untracked(&s.sidebar_inbox.branches).version(),
        asked_len: inbox.asked.len(),
        asked_hash: hash_asked(&inbox.asked),
    }
}

fn clear_inbox_stamp(s: &App, key: &ServerKey) {
    let inbox = &s.checkout.state_untracked().snap_stamps.inbox;
    let empty = inbox.borrow().is_empty();
    if !empty {
        inbox.borrow_mut().remove(key);
    }
}

fn record_inbox_snap(s: &App, key: &ServerKey, tab: TabSnapStamp) {
    if s.tab_layout() == TabLayout::Inbox {
        let next = inbox_stamp(s, tab);
        let mut map = s.checkout.state_untracked().snap_stamps.inbox.borrow_mut();
        if map.get(key) != Some(&next) {
            map.insert(key.clone(), next);
        }
    } else {
        clear_inbox_stamp(s, key);
    }
}

/// Non-swapping O(1) staleness check matching [`snap_background`]: true when this parked server
/// needs a tab or inbox snapshot refresh.
pub(super) fn is_parked_stale(
    s: &App,
    key: &ServerKey,
    half: &super::half::Half,
    cells: &crate::windows::peer::ParkedVaultCells,
) -> bool {
    let tab = TabSnapStamp {
        tabs: cell(&s.tabs),
        route: cell(&s.route),
        core: CoreServerStamp {
            sessions: cells.sessions_structural(s),
            projects: cells.projects,
            running: cells.running,
            working_jobs: s.working_jobs_version(key),
            requests: cells.requests,
            pending: cells.pending,
            inboxes: cells.inboxes,
            settings: cell(&s.settings),
            new_worktree: slot(s, &crate::new_worktree::NEW_WORKTREE),
            permission_sent: slot(s, &crate::permission::PERMISSION_SENT),
            menus: slot(s, &crate::session_menu::MENUS),
            project_sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
            unread_gen: crate::session_menu::unread::current_generation(),
        },
        synced: cells.synced,
    };
    let stamps = &s.checkout.state_untracked().snap_stamps;
    if stamps.tabs.borrow().get(key) != Some(&tab) {
        return true;
    }
    if s.tab_layout() == TabLayout::Inbox {
        let asked = &s.sidebar_inbox.state_untracked().asked;
        let cur_inbox = InboxSnapStamp {
            tab,
            recent_page: cells.recent_page,
            servers_ver: super::runtime::version(),
            branches: Tracked::untracked(&half.branches).version(),
            asked_len: asked.len(),
            asked_hash: hash_asked(asked),
        };
        stamps.inbox.borrow().get(key) != Some(&cur_inbox)
    } else {
        stamps.inbox.borrow().contains_key(key)
    }
}

/// Notes the marks of the checked-out server's tabs, and their titles, for while it isn't.
/// Skips rebuilding tab snapshots when every tracked input matches the last [`TabSnapStamp`],
/// and skips `inbox_model::snap` while the window is not in `TabLayout::Inbox`.
pub(super) fn snap(s: &mut App) {
    let key = s.checkout.slot.active.clone();
    let (_, _, cur_tab) = refresh_tabs(s, &key, tab_stamp(s));
    let _ = prune_closed_snaps(s);
    if s.tab_layout() == TabLayout::Inbox {
        crate::inbox_model::snap(s);
        record_inbox_snap(s, &key, cur_tab);
    } else {
        clear_inbox_stamp(s, &key);
    }
}

/// Refreshes tab snapshots when stale and invokes `inbox_model::snap` only when a tracked input
/// changed during `background`, `redraw` fired, `asked` is non-empty, or the server has no
/// current inbox snapshot yet. Returns `true` when any tab title, directory, or cached [`Snap`]
/// actually changed.
pub(super) fn snap_background(
    s: &mut App,
    key: &ServerKey,
    before_tab: TabSnapStamp,
    before_inbox: (CellVer, CellVer),
    redraw: bool,
) -> bool {
    let after_tab = tab_stamp(s);
    let (tabs_stale, mut tabs_changed, cur_tab) = refresh_tabs(s, key, after_tab);
    tabs_changed |= prune_closed_snaps(s);
    let after_inbox = (cell(s.sidebar_inbox.state_tracked()), cell(&s.sidebar_inbox.branches));
    if s.tab_layout() == TabLayout::Inbox {
        let cur_inbox = inbox_stamp(s, cur_tab);
        let inbox_stale =
            s.checkout.state_untracked().snap_stamps.inbox.borrow().get(key) != Some(&cur_inbox);
        if redraw || tabs_stale || before_tab != after_tab || before_inbox != after_inbox || inbox_stale {
            crate::inbox_model::snap(s);
            record_inbox_snap(s, key, cur_tab);
        }
    } else {
        clear_inbox_stamp(s, key);
    }
    let nav_changed = s.settings.new_navigation_enabled()
        && s.settings.new_navigation.mode == opencode_feature_settings::new_navigation::NavMode::Sessions
        && s.shows_sidebar()
        && (tabs_stale || before_tab != after_tab || before_inbox != after_inbox);
    tabs_changed || nav_changed
}

fn refresh_tabs(s: &mut App, key: &ServerKey, stamp: TabSnapStamp) -> (bool, bool, TabSnapStamp) {
    if s.checkout.state_untracked().snap_stamps.tabs.borrow().get(key) == Some(&stamp) {
        return (false, false, stamp);
    }
    let diff = snap_tabs(s, key);
    let updated = if diff { tab_stamp(s) } else { stamp };
    s.checkout.state_untracked().snap_stamps.tabs.borrow_mut().insert(key.clone(), updated);
    (true, diff, updated)
}

/// Shares one `Arc<Project>` per distinct project across tabs in `snaps`, reusing any
/// unchanged `Arc<Project>` already stored in `s.checkout.state_untracked().snaps`.
fn share_snap_project(
    s: &App,
    proj: Option<&Project>,
    cache: &mut FxHashMap<usize, Arc<Project>>,
) -> Option<Arc<Project>> {
    let p = proj?;
    let addr = std::ptr::from_ref(p).addr();
    if let Some(arc) = cache.get(&addr) {
        return Some(Arc::clone(arc));
    }
    let arc = s
        .checkout
        .state_untracked()
        .snaps
        .values()
        .filter_map(|sn| sn.project.as_ref())
        .find(|existing| same_project(existing, p))
        .cloned()
        .unwrap_or_else(|| {
            let mut owned = p.clone();
            owned.shrink_to_fit();
            Arc::new(owned)
        });
    cache.insert(addr, Arc::clone(&arc));
    Some(arc)
}

fn snap_tabs(s: &mut App, key: &ServerKey) -> bool {
    let mut changed = false;
    let mut shared_projects: FxHashMap<usize, Arc<Project>> = FxHashMap::default();
    let synced = Tracked::untracked(&s.stops).active_sync.synced();
    let ids: Vec<String> = Tracked::untracked(&s.tabs)
        .iter()
        .filter(|t| !t.is_draft() && t.server == *key)
        .map(|t| t.id.clone())
        .collect();
    for id in &ids {
        if let Some((title, dir)) = s.session(id).map(|i| (i.title.to_string(), i.directory.clone()))
            && Tracked::untracked(&s.tabs)
                .iter()
                .any(|t| t.id == *id && t.server == *key && (t.title != title || t.directory != dir))
            && let Some(t) = s.tabs.iter_mut().find(|t| t.id == *id && t.server == *key)
        {
            t.title = title;
            t.directory = dir;
            changed = true;
        }
    }
    let snaps: Vec<(String, Snap)> = if ids.is_empty() {
        Vec::new()
    } else {
        let marks_snap = s.marks_snapshot();
        ids.into_iter()
            .map(|id| {
                let status = s.tab_status_with(&id, &marks_snap);
                let dir = Tracked::untracked(&s.tabs)
                    .iter()
                    .find(|t| t.id == id && t.server == *key)
                    .map_or("", |t| t.directory.as_str());
                let info = s.session(&id);
                let project = share_snap_project(
                    s,
                    info.and_then(|i| s.project_for_session(i)).or_else(|| s.project_at(dir)),
                    &mut shared_projects,
                );
                let (known, was_idle) = (info.is_some(), info.is_some_and(|i| i.idle.is_some()));
                let marks = marks_snap.marks_for_root(s.root_of(&id));
                let busy = synced && marks_snap.family_busy(&id);
                let read_menu = (!marks.attention && !marks.busy && (marks.unread || was_idle)).then_some(marks.unread);
                (id, Snap { status, project, known, read_menu, busy })
            })
            .collect()
    };
    for (id, snap) in snaps {
        changed |= upsert_snap(s, key, id, snap);
    }
    // A draft's project is its folder's on its own server (official
    // `packages/app/src/shell/titlebar/auto-tab-sections.tsx:39-42`): kept too, so its tab stays
    // in its group while the window works against another server.
    let drafts: Vec<(String, String)> = Tracked::untracked(&s.tabs)
        .iter()
        .filter(|t| t.is_draft() && t.server == *key)
        .map(|t| (t.id.clone(), t.directory.clone()))
        .collect();
    for (id, dir) in drafts {
        let project = share_snap_project(s, s.project_at(&dir), &mut shared_projects);
        changed |= upsert_snap(s, key, id, Snap { project, ..Snap::default() });
    }
    changed |= prune_closed_snaps(s);
    changed
}

fn hash_snap_entry(server: &ServerKey, id: &str, snap: &Snap) -> u64 {
    let mut h = DefaultHasher::new();
    (server.as_str(), id, snap.read_menu, snap.status, snap.known, snap.busy).hash(&mut h);
    if let Some(p) = &snap.project {
        let Project { id, name, directory, active, icon } = p.as_ref();
        (
            true,
            id.as_str(),
            name.as_str(),
            directory.as_str(),
            *active,
            icon.url.as_str(),
            icon.override_url.as_str(),
            icon.color.as_str(),
        )
            .hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    h.finish()
}

/// Order-independent content hash of `s.checkout.state.snaps` (`read_menu`, `status`,
/// `project`, `known`, `busy`), maintained in O(1) only when a tab snapshot actually changes
/// (never bumped by cursor-only `s.checkout.touch()` switches).
#[inline]
pub(crate) fn snaps_digest(s: &App) -> u64 {
    s.checkout.state_untracked().snap_stamps.snaps_digest.get()
}

/// Content-hashed digest of the listed and saved server registries (endpoints, names, auth
/// presence, local-server toggle, and signed-out state), cached in O(1) until a server registry
/// or runtime version moves.
pub(crate) fn servers_semantic_digest() -> u64 {
    type Stamp = (u64, u64, u64, u64);
    thread_local! {
        static CACHE: Cell<Option<(Stamp, u64)>> = const { Cell::new(None) };
    }
    let stamp = (
        super::version(),
        super::runtime::version(),
        super::runtime::sidecar_stamp(),
        super::local_server_version(),
    );
    if let Some((cached, digest)) = CACHE.get()
        && cached == stamp
    {
        return digest;
    }
    let mut h = DefaultHasher::new();
    super::local_server_disabled().hash(&mut h);
    super::runtime::with_runtime_listed(|listed, own| {
        own.map(|o| (o.base.as_str(), o.auth_header(), o.is_local())).hash(&mut h);
        listed.len().hash(&mut h);
        for l in listed {
            (
                l.key.as_str(),
                l.name.as_str(),
                l.signed_out,
                l.server.base.as_str(),
                l.server.auth_header(),
                l.server.is_local(),
            )
                .hash(&mut h);
        }
    });
    let saved = super::list();
    saved.len().hash(&mut h);
    for x in &saved {
        (
            x.url.as_str(),
            x.username.as_deref(),
            x.password.as_deref(),
            x.name.as_deref(),
            x.label.as_deref(),
            x.auth_token,
        )
            .hash(&mut h);
    }
    let digest = h.finish();
    CACHE.set(Some((stamp, digest)));
    digest
}

/// Header connection-status classification for the active server's `Link` state.
/// Shared by [`active_server_semantic_stamp`], `session_state::status`, and the session header so
/// adding a new `Link` variant cannot drift across call sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LinkStatusKind {
    SignedOut,
    Incompatible,
    Intercepted,
    Offline,
    Slow,
    Reconnecting,
}

/// Classifies the active server's `Link` state without subscribing to monotonic `s.checkout.state`,
/// returning `None` when no header connection status should show.
pub(crate) fn active_link_status_kind(s: &App) -> Option<LinkStatusKind> {
    use opencode_kit::servers::link::Link;
    let key = s.checkout.active_untracked();
    match crate::reconnect::link_of(s, key.as_str()) {
        Link::SignedOut => Some(LinkStatusKind::SignedOut),
        Link::Incompatible => Some(LinkStatusKind::Incompatible),
        Link::Intercepted { .. } => Some(LinkStatusKind::Intercepted),
        Link::Offline { .. } => Some(LinkStatusKind::Offline),
        Link::Slow { .. } => Some(LinkStatusKind::Slow),
        Link::Reopening { shown: true, .. } | Link::Suspect { shown: true, .. } => {
            Some(LinkStatusKind::Reconnecting)
        }
        Link::Connecting
        | Link::Online
        | Link::Reopening { shown: false, .. }
        | Link::Suspect { shown: false, .. } => None,
    }
}

/// Semantic stamp of the window's active server properties (`ServerKey`, live/write/local flags,
/// endpoint base, connection link status, signed-out state, listed name, and health) without
/// subscribing to monotonic `s.checkout.state` so multi-server tab switches keep per-session
/// headers warm.
pub(crate) fn active_server_semantic_stamp(s: &App) -> u64 {
    let key = s.checkout.active_untracked();
    let mut h = DefaultHasher::new();
    let (is_live, allow_send, is_local, base) = match Tracked::untracked(&s.source) {
        Source::Live { server, allow_send, .. } => {
            (true, *allow_send, server.is_local(), server.base.as_str())
        }
        Source::Fixture => (false, false, false, ""),
    };
    let link_kind = active_link_status_kind(s);
    let local_disabled = key.is_sidecar() && super::local_server_disabled();
    (
        key.as_str(),
        is_live,
        allow_send,
        is_local,
        base,
        link_kind,
        super::runtime::signed_out(key),
        local_disabled,
        s.fixture_run.stage.is_none(),
        super::health::get(key),
    )
        .hash(&mut h);
    super::runtime::with_runtime_listed(|listed, _| {
        listed
            .iter()
            .find(|l| l.key == *key)
            .map(|l| (l.name.as_str(), l.signed_out))
            .hash(&mut h);
    });
    h.finish()
}

fn upsert_snap(s: &mut App, key: &ServerKey, id: String, next: Snap) -> bool {
    let snap_key = (key.clone(), id);
    let prev_hash = match s.checkout.state_untracked().snaps.get(&snap_key) {
        Some(existing) if *existing == next => return false,
        Some(existing) => hash_snap_entry(&snap_key.0, &snap_key.1, existing),
        None => 0,
    };
    let next_hash = hash_snap_entry(&snap_key.0, &snap_key.1, &next);
    let digest = &s.checkout.state_untracked().snap_stamps.snaps_digest;
    digest.set(digest.get() ^ prev_hash ^ next_hash);
    s.checkout.state.snaps.insert(snap_key, next);
    true
}

/// Evicts cached [`Snap`] entries for `key` that no longer have an open tab, XORing each removed
/// entry out of `snaps_digest` and leaving `s.checkout.state` untouched when nothing is pruned.
pub(super) fn prune_closed_for_server(s: &mut App, key: &ServerKey) -> bool {
    prune_closed_where(s, |srv, id, tabs| {
        srv == key && !tabs.iter().any(|t| t.server == *key && t.id == id)
    })
}

/// Evicts every cached [`Snap`] whose `(server, id)` no longer has an open tab (active, parked,
/// or gone server), gated on `s.tabs`'s [`CellVer`] so unchanged ticks do O(1) work and leave
/// `s.checkout.state` untouched when nothing is pruned.
pub(super) fn prune_closed_snaps(s: &mut App) -> bool {
    let tabs_ver = cell(&s.tabs);
    if s.checkout.state_untracked().snap_stamps.pruned_tabs.get() == Some(tabs_ver) {
        return false;
    }
    let pruned = prune_closed_where(s, |srv, id, tabs| {
        !tabs.iter().any(|t| t.server == *srv && t.id == id)
    });
    s.checkout.state_untracked().snap_stamps.pruned_tabs.set(Some(tabs_ver));
    pruned
}

fn prune_closed_where(
    s: &mut App,
    mut drop_entry: impl FnMut(&ServerKey, &str, &[crate::tabs::Tab]) -> bool,
) -> bool {
    let to_remove: Vec<(ServerKey, String)> = {
        let snaps = &s.checkout.state_untracked().snaps;
        if snaps.is_empty() {
            return false;
        }
        let tabs = Tracked::untracked(&s.tabs);
        snaps.keys().filter(|(srv, id)| drop_entry(srv, id.as_str(), tabs.as_slice())).cloned().collect()
    };
    if to_remove.is_empty() {
        return false;
    }
    let state = &mut *s.checkout.state;
    for snap_key in to_remove {
        if let Some(old) = state.snaps.remove(&snap_key) {
            let digest = &state.snap_stamps.snaps_digest;
            digest.set(digest.get() ^ hash_snap_entry(&snap_key.0, &snap_key.1, &old));
        }
    }
    true
}
