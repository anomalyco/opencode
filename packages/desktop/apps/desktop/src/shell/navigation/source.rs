//! Live `App` source collector and per-window `NavSession` memo cache for New navigation
//! (`packages/app/src/shell/navigation/source.ts`, `opencode#67793`).

use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use opencode_kit::model::{Inbox, Pending, Project, SessionInfo};
use opencode_kit::path;
use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

use super::groups::nav_key;
use super::view_model::{NavDraft, NavProject, NavServer, NavSession, Status, ViewInput};
use crate::tabs::pins::{self, PinItem};
use crate::{App, Route, TabStatus};

type ProjectStamp = ((u64, u64), (u64, u64), u64);

struct CachedSession {
    projects_stamp: ProjectStamp,
    raw_project: Box<str>,
    raw_dir: Box<str>,
    nav: Rc<NavSession>,
}

struct BranchSyncMark {
    view: Weak<super::view_model::ListView>,
    server: ServerKey,
    branches_id: (u64, u64),
    live: bool,
}

#[derive(Default)]
struct ServerSessionCache {
    projects_stamp: ProjectStamp,
    projects: Option<Rc<[NavProject]>>,
    by_id: FxHashMap<Box<str>, CachedSession>,
}

#[derive(Default)]
pub(crate) struct SessionCache {
    servers: FxHashMap<ServerKey, ServerSessionCache>,
    all_projects_key: Vec<(ServerKey, ProjectStamp)>,
    all_projects: Option<Rc<[NavProject]>>,
    last_branch_sync: Option<BranchSyncMark>,
}

#[cfg(feature = "perf-monitor")]
pub(super) fn nav_projects_rc_bytes(
    list: Option<&Rc<[NavProject]>>,
    seen_bytes: &mut HashSet<usize>,
) -> usize {
    let Some(rc) = list else { return 0 };
    if !seen_bytes.insert(Rc::as_ptr(rc).cast::<()>().addr()) {
        return 0;
    }
    rc.iter().fold(
        rc.len().saturating_mul(std::mem::size_of::<NavProject>()),
        |acc, p| acc.saturating_add(p.id.len()).saturating_add(p.name.len()),
    )
}

#[cfg(feature = "perf-monitor")]
pub(super) fn nav_session_rc_bytes(
    n: &Rc<NavSession>,
    seen_bytes: &mut HashSet<usize>,
) -> usize {
    if !seen_bytes.insert(Rc::as_ptr(n).addr()) {
        return 0;
    }
    std::mem::size_of::<NavSession>()
        .saturating_add(n.key.len() + n.uid.len() + n.id.capacity())
        .saturating_add(n.parent_id.heap_bytes(seen_bytes) + n.title.len() + n.directory.len())
        .saturating_add(n.project_id.as_deref().map_or(0, str::len) + n.project_name.len())
        .saturating_add(n.branch.as_deref().map_or(0, str::len) + n.worktree.as_deref().map_or(0, str::len))
}

impl SessionCache {
    /// Approximate owned heap bytes retained by this window's navigation session/project cache
    /// (excluding shared `ServerKey` `Arc<str>` backing bytes owned by the server registry).
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let mut total = nav_projects_rc_bytes(self.all_projects.as_ref(), seen_bytes)
            .saturating_add(self.all_projects_key.capacity().saturating_mul(std::mem::size_of::<(ServerKey, ProjectStamp)>()))
            .saturating_add(self.servers.capacity().saturating_mul(std::mem::size_of::<ServerKey>() + std::mem::size_of::<ServerSessionCache>() + 1));
        let bucket = std::mem::size_of::<Box<str>>() + std::mem::size_of::<CachedSession>() + 1;
        for sc in self.servers.values() {
            total = total
                .saturating_add(nav_projects_rc_bytes(sc.projects.as_ref(), seen_bytes))
                .saturating_add(sc.by_id.capacity().saturating_mul(bucket));
            for (k, c) in &sc.by_id {
                total = total
                    .saturating_add(k.len() + c.raw_project.len() + c.raw_dir.len())
                    .saturating_add(nav_session_rc_bytes(&c.nav, seen_bytes));
            }
        }
        total
    }
}

enum SessionIndex<'a> {
    Active(&'a App),
    Map(FxHashMap<&'a str, &'a SessionInfo>),
    Empty,
}

impl<'a> SessionIndex<'a> {
    fn get(&self, id: &str) -> Option<&'a SessionInfo> {
        match self {
            Self::Active(s) => s.session_untracked(id),
            Self::Map(m) => m.get(id).copied(),
            Self::Empty => None,
        }
    }

    fn root_of<'b>(&self, id: &'b str) -> &'b str
    where
        'a: 'b,
    {
        let mut cur = id;
        for _ in 0..32 {
            let Some(parent) = self.get(cur).and_then(|i| i.parent.as_deref()) else {
                break;
            };
            if parent == cur {
                break;
            }
            cur = parent;
        }
        cur
    }
}

struct ServerSnapshot<'a> {
    server: &'a ServerKey,
    projects: &'a [Project],
    sessions: &'a [SessionInfo],
    archived_extra: &'a [SessionInfo],
    recent_page: &'a crate::recent_page::Page,
    running: &'a HashSet<String>,
    requests: &'a HashSet<(String, String)>,
    pending: &'a [Pending],
    inboxes: &'a HashMap<String, Inbox>,
    closed: &'a [String],
    branches: &'a crate::inbox_model::Branches,
    new_worktree: &'a crate::new_worktree::NewWorktree,
    projects_stamp: ProjectStamp,
    is_active: bool,
}

fn has_worktree_at(new_worktree: &crate::new_worktree::NewWorktree, project: &Project, dir: &str) -> bool {
    !path::same(dir, path::trim(&project.directory))
        && (new_worktree.has_listed_worktree(&project.id, dir)
            || opencode_kit::project::project_has_sandbox(&project.id, dir))
}

fn resolve_project_in<'a>(
    projects: &'a [Project],
    info: &'a SessionInfo,
    new_worktree: &crate::new_worktree::NewWorktree,
    proj_by_id: &FxHashMap<&'a str, &'a Project>,
    dir_cache: &mut FxHashMap<(&'a str, &'a str), Option<&'a Project>>,
) -> Option<&'a Project> {
    let dir = path::trim(info.directory.trim());
    if !info.project.is_empty()
        && info.project != "global"
        && let Some(&p) = proj_by_id.get(info.project.as_str())
        && path::same(path::trim(&p.directory), dir)
    {
        return Some(p);
    }
    // Borrowed `(project, directory)` key: cache hits allocate nothing, misses insert once.
    *dir_cache.entry((info.project.as_str(), info.directory.as_str())).or_insert_with(|| {
        if !dir.is_empty() {
            let at = |p: &&Project| {
                path::same(path::trim(&p.directory), dir) || has_worktree_at(new_worktree, p, dir)
            };
            if let Some(p) = proj_by_id
                .get(info.project.as_str())
                .copied()
                .filter(&at)
                .or_else(|| projects.iter().find(&at))
            {
                return Some(p);
            }
        }
        if !info.project.is_empty()
            && info.project != "global"
            && let Some(&p) = proj_by_id.get(info.project.as_str())
        {
            return Some(p);
        }
        projects
            .iter()
            .filter(|p| p.id != "global" && path::contains(&p.directory, dir))
            .max_by_key(|p| p.directory.len())
    })
}

fn auto_accepts_on<'a>(
    s: &App,
    snap: &ServerSnapshot<'a>,
    session_info: Option<&'a SessionInfo>,
    proj_by_id: &mut Option<FxHashMap<&'a str, &'a Project>>,
    dir_cache: &mut FxHashMap<(&'a str, &'a str), Option<&'a Project>>,
) -> bool {
    let scope = snap.server.scope();
    if scope.as_str().contains('\0') {
        return false;
    }
    let pid = session_info
        .and_then(|info| {
            let by_id = proj_by_id.get_or_insert_with(|| snap.projects.iter().map(|p| (p.id.as_str(), p)).collect());
            resolve_project_in(snap.projects, info, snap.new_worktree, by_id, dir_cache)
        })
        .map(|p| p.id.as_str());
    match pid {
        Some(id) if id.contains('\0') => false,
        Some(id) => s.settings.project_auto_accept_for(scope.as_str(), id).unwrap_or(s.settings.auto_accept),
        None => s.settings.auto_accept,
    }
}

/// Collects one server's `NavProject`s (memoized per server) and appends its `NavSession`s into
/// `sessions`, reusing unchanged `Rc<NavSession>` entries from `sc`.
fn collect_server<'a>(
    s: &'a App,
    snap: &ServerSnapshot<'a>,
    show_subagents: bool,
    sc: &mut ServerSessionCache,
    sessions: &mut Vec<Rc<NavSession>>,
) {
    let projects_fresh = sc.projects.is_some() && sc.projects_stamp == snap.projects_stamp;
    if !projects_fresh {
        let built: Rc<[NavProject]> = snap
            .projects
            .iter()
            .map(|p| NavProject {
                server: snap.server.clone(),
                id: Box::from(p.id.as_str()),
                name: Box::from(p.name.as_str()),
            })
            .collect::<Vec<_>>()
            .into();
        sc.projects = Some(built);
    }

    let open_on_server = match rune::Tracked::untracked(&s.route) {
        Route::Session { server, id } if server == snap.server => Some(id.as_str()),
        _ => None,
    };
    let need_index = !snap.running.is_empty()
        || !snap.inboxes.is_empty()
        || !snap.pending.is_empty()
        || !snap.requests.is_empty()
        || !snap.archived_extra.is_empty()
        || open_on_server.is_some();
    let index = if snap.is_active {
        SessionIndex::Active(s)
    } else if need_index {
        let mut m = FxHashMap::with_capacity_and_hasher(snap.sessions.len(), Default::default());
        for info in snap.sessions {
            m.entry(info.id.as_str()).or_insert(info);
        }
        SessionIndex::Map(m)
    } else {
        SessionIndex::Empty
    };

    let mut running_by_parent: FxHashMap<&str, usize> =
        FxHashMap::with_capacity_and_hasher(snap.running.len(), Default::default());
    let mut busy_ids: FxHashSet<&str> =
        FxHashSet::with_capacity_and_hasher(snap.running.len().saturating_mul(2).saturating_add(4), Default::default());
    for rid in snap.running {
        busy_ids.insert(rid.as_str());
        busy_ids.insert(index.root_of(rid));
        if let Some(p) = index.get(rid).and_then(|i| i.parent.as_deref()) {
            *running_by_parent.entry(p).or_default() += 1;
        }
    }
    for (iid, inbox) in snap.inboxes {
        if !inbox.items.is_empty() || inbox.compaction.is_some() {
            busy_ids.insert(iid.as_str());
            busy_ids.insert(index.root_of(iid));
        }
    }
    for p in snap.pending {
        if matches!(p, Pending::Permission { .. }) {
            let ps = p.session();
            busy_ids.insert(ps);
            busy_ids.insert(index.root_of(ps));
        }
    }

    let mut proj_by_id: Option<FxHashMap<&'a str, &'a Project>> = None;
    let mut dir_cache: FxHashMap<(&'a str, &'a str), Option<&'a Project>> = FxHashMap::default();
    let mut requests_by_id: FxHashMap<&str, (bool, bool)> = FxHashMap::default();
    let mut family_attention_ids: FxHashSet<&str> = FxHashSet::default();
    if !snap.requests.is_empty() {
        let sent = s.kernel.slots.untracked(&crate::permission::PERMISSION_SENT);
        for (session, req_id) in snap.requests {
            let (form, required) = match snap.pending.iter().find(|p| p.id() == req_id) {
                Some(Pending::Form { .. }) => (true, false),
                Some(Pending::Permission { required, .. }) => (false, *required),
                None => (!req_id.starts_with("per"), false),
            };
            if !form
                && (sent.busy(req_id)
                    || (!required && auto_accepts_on(s, snap, index.get(session), &mut proj_by_id, &mut dir_cache)))
            {
                continue;
            }
            let root = index.root_of(session);
            family_attention_ids.insert(root);
            let target = if show_subagents
                && index.get(session).is_some_and(|i| !crate::view::is_automation(&i.title))
            {
                session.as_str()
            } else {
                root
            };
            let slot = requests_by_id.entry(target).or_insert((false, false));
            if form {
                slot.1 = true;
            } else {
                slot.0 = true;
            }
        }
    }

    let current_root_id = open_on_server.map(|id| index.root_of(id));
    let mut tabs_by_id: FxHashMap<&str, &crate::tabs::Tab> = FxHashMap::default();
    for tab in rune::Tracked::untracked(&s.tabs).iter() {
        if !tab.is_draft() && tab.server == *snap.server {
            tabs_by_id.entry(tab.id.as_str()).or_insert(tab);
        }
    }
    let is_closed = |pid: &str| !pid.is_empty() && snap.closed.iter().any(|c| c == pid);
    let before_len = sessions.len();
    let archived_extra = snap.archived_extra.iter().filter(|a| index.get(&a.id).is_none());

    for (info, in_sessions) in snap.sessions.iter().map(|i| (i, true)).chain(archived_extra.map(|a| (a, false))) {
        if crate::view::is_automation(&info.title) {
            continue;
        }
        let (has_perm, has_form) = requests_by_id.get(info.id.as_str()).copied().unwrap_or((false, false));
        let st = if has_perm {
            Status::Approval
        } else if has_form {
            Status::Question
        } else if let Some(&tab) = tabs_by_id.get(info.id.as_str()) {
            let muted = crate::session_menu::preferences::muted(snap.server, &info.id);
            if snap.is_active {
                match s.tab_status_of(tab) {
                    Some(TabStatus::Attention) => Status::Approval,
                    Some(TabStatus::Busy) => Status::Working,
                    Some(TabStatus::Failed) if !muted => Status::Failed,
                    Some(TabStatus::Unread) if !muted => Status::Unread,
                    _ => Status::Idle,
                }
            } else {
                let attention = family_attention_ids.contains(info.id.as_str());
                let busy = !attention && busy_ids.contains(info.id.as_str());
                let manual_unread = crate::session_menu::unread::manual(s, snap.server, &info.id);
                if busy {
                    Status::Working
                } else if open_on_server == Some(info.id.as_str()) && !manual_unread {
                    Status::Idle
                } else if attention {
                    Status::Approval
                } else if in_sessions && !muted && (info.unread() || manual_unread) {
                    if info.outcome_str() == Some("failed") { Status::Failed } else { Status::Unread }
                } else {
                    Status::Idle
                }
            }
        } else if busy_ids.contains(info.id.as_str()) {
            Status::Working
        } else if open_on_server == Some(info.id.as_str())
            && !crate::session_menu::unread::manual(s, snap.server, &info.id)
        {
            Status::Idle
        } else if in_sessions
            && !info.is_archived()
            && info.parent.is_none()
            && (info.unread() || crate::session_menu::unread::manual(s, snap.server, &info.id))
        {
            if crate::session_menu::preferences::muted(snap.server, &info.id) {
                Status::Idle
            } else if info.outcome_str() == Some("failed") {
                Status::Failed
            } else {
                Status::Unread
            }
        } else {
            Status::Idle
        };

        let request_since = matches!(st, Status::Approval | Status::Question).then_some(info.updated);
        let run_since = (st == Status::Working).then_some(info.updated);
        let activity = snap.recent_page.time(info);
        let archived = info.is_archived();
        let hidden = crate::session_menu::preferences::hidden(snap.server, &info.id);
        let hidden_at = crate::session_menu::preferences::hidden_at(snap.server, &info.id);
        let running_children = running_by_parent.get(info.id.as_str()).copied().unwrap_or(0);
        let branch: Option<Box<str>> = snap.branches.get(snap.server, &info.directory).map(Box::from);
        let detached = branch.is_none() && snap.branches.is_detached(snap.server, &info.directory);

        if let Some(c) = sc.by_id.get_mut(info.id.as_str())
            && c.projects_stamp == snap.projects_stamp
            && &*c.raw_project == info.project.as_str()
            && &*c.raw_dir == info.directory.as_str()
        {
            // A closed project's sessions stay out of the list until used again, except the one on screen (`opencode#69108`).
            if c.nav.project_id.as_deref().is_some_and(is_closed)
                && current_root_id != Some(info.id.as_str())
            {
                continue;
            }
            if c.nav.title == info.title
                && c.nav.parent_id == info.parent
                && c.nav.branch == branch
                && c.nav.detached == detached
                && c.nav.running_children == running_children
                && c.nav.status == st
                && c.nav.request_since == request_since
                && c.nav.run_since == run_since
                && c.nav.activity == activity
                && c.nav.archived == archived
                && c.nav.hidden == hidden
                && c.nav.hidden_at == hidden_at
            {
                sessions.push(Rc::clone(&c.nav));
                continue;
            }
            let updated = Rc::new(NavSession {
                key: c.nav.key.clone(), uid: c.nav.uid.clone(),
                server: snap.server.clone(), id: c.nav.id.clone(),
                parent_id: info.parent.clone(), title: info.title.clone(),
                directory: Box::from(info.directory.as_str()),
                project_id: c.nav.project_id.clone(), project_name: c.nav.project_name.clone(),
                branch, detached, worktree: c.nav.worktree.clone(),
                running_children, status: st, request_since, run_since, activity, archived, hidden, hidden_at,
            });
            c.nav = Rc::clone(&updated);
            sessions.push(updated);
            continue;
        }

        let by_id = proj_by_id.get_or_insert_with(|| snap.projects.iter().map(|p| (p.id.as_str(), p)).collect());
        let project = resolve_project_in(snap.projects, info, snap.new_worktree, by_id, &mut dir_cache);
        let project_id: Option<Box<str>> = project
            .map(|p| Box::from(p.id.as_str()))
            .or_else(|| (!info.project.is_empty() && info.project != "global").then(|| Box::from(info.project.as_str())));
        if project_id.as_deref().is_some_and(is_closed) && current_root_id != Some(info.id.as_str()) {
            continue;
        }
        let project_name: Box<str> = project
            .map(|p| Box::from(p.name.as_str()))
            .unwrap_or_else(|| Box::from(path::basename(&info.directory)));
        let worktree: Option<Box<str>> = project
            .filter(|p| !path::same(path::trim(&p.directory), path::trim(&info.directory)))
            .map(|_| Box::from(info.directory.as_str()));
        let key = nav_key(snap.server, &info.id).into_boxed_str();
        let uid = crate::tabs::session_uid(snap.server, &info.id).into_boxed_str();
        let nav = Rc::new(NavSession {
            key, uid, server: snap.server.clone(), id: info.id.to_string(),
            parent_id: info.parent.clone(), title: info.title.clone(),
            directory: Box::from(info.directory.as_str()),
            project_id, project_name, branch, detached, worktree,
            running_children, status: st, request_since, run_since, activity, archived, hidden, hidden_at,
        });
        sc.by_id.insert(
            Box::from(info.id.as_str()),
            CachedSession {
                projects_stamp: snap.projects_stamp,
                raw_project: Box::from(info.project.as_str()),
                raw_dir: Box::from(info.directory.as_str()),
                nav: Rc::clone(&nav),
            },
        );
        sessions.push(nav);
    }

    sc.projects_stamp = snap.projects_stamp;
    let added = sessions.len() - before_len;
    if sc.by_id.len() > added.saturating_mul(2).max(64) {
        let live: FxHashSet<&str> = sessions[before_len..].iter().map(|n| n.id.as_str()).collect();
        sc.by_id.retain(|id, _| live.contains(&**id));
    }
}

/// Builds a [`ViewInput`] from live [`App`] state across the active server and every visible,
/// non-signed-out parked server, reusing unchanged `Rc<NavSession>` entries from the window's
/// `NEW_NAV` cache so sidebar rebuilds on 1,500+ sessions avoid cloning unchanged strings or
/// re-running O(|sessions| * |tabs|) status scans.
pub fn collect_input(s: &App) -> ViewInput {
    let here = crate::servers::runtime::active(s).clone();
    let local_disabled = crate::servers::local_server_disabled();
    let hidden_servers = crate::projects::home::hidden();
    let visible_entries = crate::servers::registry::visible(s);
    let visible_keys: FxHashSet<ServerKey> = visible_entries.iter().map(|e| e.key()).collect();
    let server_included = |key: &ServerKey| -> bool {
        !(key.is_sidecar() && local_disabled)
            && !(hidden_servers.contains(key) && !visible_keys.contains(key))
            && !crate::servers::runtime::signed_out(key)
    };

    // Deduplicate saved/registry server keys and exclude signed-out, hidden, or disabled servers
    // consistently across `ViewInput.servers`, collected sessions/projects, drafts, and pins.
    let mut seen: FxHashSet<ServerKey> =
        FxHashSet::with_capacity_and_hasher(visible_entries.len() + 2, Default::default());
    let mut servers: Vec<NavServer> = Vec::with_capacity(visible_entries.len());
    let mut ordered_keys: Vec<ServerKey> = Vec::with_capacity(visible_entries.len());
    for entry in visible_entries {
        let key = entry.key();
        if !server_included(&key) || !seen.insert(key.clone()) {
            continue;
        }
        servers.push(NavServer { key: key.clone(), name: crate::servers::registry::label(&entry.conn) });
        ordered_keys.push(key);
    }

    let show_subagents = s.settings.new_navigation.subagents;
    let sandboxes_ver = opencode_kit::model::project_sandboxes_version();
    let archives = &s.sidebar_inbox.state_untracked().archives;

    // Visit servers in deterministic registry order (plus any unlisted checkout halves sorted by
    // key) so `ViewInput::same_as` stays stable across `with_server` rotations and server switches.
    let mut extras: Vec<ServerKey> = std::iter::once(&here)
        .chain(s.checkout.keys_untracked_ref())
        .filter(|&k| server_included(k) && seen.insert(k.clone()))
        .cloned()
        .collect();
    extras.sort_unstable();
    ordered_keys.extend(extras);

    let nav_state = super::state(s);
    let mut cache = nav_state.session_cache.borrow_mut();
    let mut sessions: Vec<Rc<NavSession>> = Vec::with_capacity(
        rune::Tracked::untracked(&s.sessions).len() + archives.values().map(|a| a.list.len()).sum::<usize>(),
    );
    let mut visited: FxHashSet<ServerKey> = FxHashSet::default();
    let mut next_projects_key: Vec<(ServerKey, ProjectStamp)> = Vec::with_capacity(ordered_keys.len());

    for key in &ordered_keys {
        let archived_extra: &[SessionInfo] = archives.get(key).map_or(&[], |a| a.list.as_slice());
        if *key == here {
            let projects_stamp: ProjectStamp = (
                (rune::Tracked::id(&s.projects), rune::Tracked::version(&s.projects)),
                (
                    s.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
                    s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
                ),
                sandboxes_ver,
            );
            let snap = ServerSnapshot {
                server: &here,
                projects: rune::Tracked::untracked(&s.projects),
                sessions: rune::Tracked::untracked(&s.sessions),
                archived_extra,
                recent_page: rune::Tracked::untracked(&s.recent_page),
                running: rune::Tracked::untracked(&s.running),
                requests: rune::Tracked::untracked(&s.requests),
                pending: rune::Tracked::untracked(&s.pending),
                inboxes: rune::Tracked::untracked(&s.inboxes),
                closed: rune::Tracked::untracked(&s.project_state.closed),
                branches: rune::Tracked::untracked(&s.sidebar_inbox.branches),
                new_worktree: s.kernel.slots.untracked(&crate::new_worktree::NEW_WORKTREE),
                projects_stamp,
                is_active: true,
            };
            let sc = cache.servers.entry(here.clone()).or_default();
            collect_server(s, &snap, show_subagents, sc, &mut sessions);
            visited.insert(here.clone());
            next_projects_key.push((here.clone(), projects_stamp));
            continue;
        }
        let collected = s.checkout.with_parked_nav(key, |link, closed, branches, new_worktree, nw_ver| {
            link.with_nav_data(|projects, raw_sessions, recent_page, running, requests, pending, inboxes, projects_ver| {
                let projects_stamp: ProjectStamp = (projects_ver, nw_ver, sandboxes_ver);
                let snap = ServerSnapshot {
                    server: key,
                    projects,
                    sessions: raw_sessions,
                    archived_extra,
                    recent_page,
                    running,
                    requests,
                    pending,
                    inboxes,
                    closed,
                    branches,
                    new_worktree,
                    projects_stamp,
                    is_active: false,
                };
                let sc = cache.servers.entry(key.clone()).or_default();
                opencode_kit::project::with_project_scope(key.as_str(), || {
                    collect_server(s, &snap, show_subagents, sc, &mut sessions);
                });
                projects_stamp
            })
        });
        if let Some(Some(projects_stamp)) = collected {
            visited.insert(key.clone());
            next_projects_key.push((key.clone(), projects_stamp));
        }
    }

    cache.servers.retain(|k, _| visited.contains(k));
    let projects: Rc<[NavProject]> = match &cache.all_projects {
        Some(all) if cache.all_projects_key == next_projects_key => Rc::clone(all),
        _ => {
            let total: usize = next_projects_key
                .iter()
                .filter_map(|(k, _)| cache.servers.get(k)?.projects.as_deref())
                .map(|p| p.len())
                .sum();
            let mut merged = Vec::with_capacity(total);
            for (k, _) in &next_projects_key {
                if let Some(list) = cache.servers.get(k).and_then(|sc| sc.projects.as_deref()) {
                    merged.extend(list.iter().cloned());
                }
            }
            let built: Rc<[NavProject]> = merged.into();
            cache.all_projects_key = next_projects_key;
            cache.all_projects = Some(Rc::clone(&built));
            built
        }
    };
    drop(cache);

    let drafts: Vec<NavDraft> = crate::view::inbox::draft_ids(s)
        .into_iter()
        .filter_map(|id| {
            let t = s.tabs.iter().find(|t| t.is_draft() && t.id == id)?;
            if !server_included(&t.server) {
                return None;
            }
            // Single-line draft preview (`packages/app/src/shell/navigation/source.ts:146`).
            let preview = crate::tabs::draft_title(s.draft_text(&t.id).as_deref());
            Some(NavDraft {
                key: format!("draft:{}", t.id).into_boxed_str(),
                uid: t.uid().into_boxed_str(),
                id: Box::from(t.id.as_str()),
                server: t.server.clone(),
                project_id: None,
                preview: preview.into_boxed_str(),
                updated: s.now_minute_ms(),
            })
        })
        .collect();

    let mut pin_keys = Vec::new();
    for item in &pins::state(s).doc.items {
        match item {
            PinItem::Session(r) => {
                if server_included(&r.server) {
                    pin_keys.push(nav_key(&r.server, &r.session_id));
                }
            }
            PinItem::Group(g) => {
                for r in &g.sessions {
                    if server_included(&r.server) {
                        pin_keys.push(nav_key(&r.server, &r.session_id));
                    }
                }
            }
        }
    }

    let selected = if s.settings_open() {
        None
    } else {
        match &*s.route {
            Route::Session { server, id } if server_included(server) => {
                let target = if *server == here {
                    if show_subagents && !s.session_untracked(id).is_some_and(|i| crate::view::is_automation(&i.title)) {
                        id.as_str()
                    } else {
                        s.root_of(id)
                    }
                } else {
                    id.as_str()
                };
                Some(nav_key(server, target))
            }
            Route::Draft(id)
                if s.tabs
                    .iter()
                    .find(|t| t.is_draft() && t.id == *id)
                    .is_none_or(|t| server_included(&t.server)) =>
            {
                Some(format!("draft:{id}"))
            }
            Route::Session { .. } | Route::Draft(_) | Route::Home | Route::Automations => None,
        }
    };

    ViewInput {
        sessions,
        drafts,
        pins: pin_keys,
        groups: nav_state.groups.doc.clone(),
        selected,
        now: s.now_minute_ms(),
        servers,
        projects,
        collapsed: nav_state.collapsed.clone(),
        expanded: nav_state.expanded.clone(),
        subagents: if show_subagents { nav_state.subagents.iter().cloned().collect() } else { HashMap::new() },
    }
}

/// Directories of rendered New navigation session rows on the active server that need git branches
/// loaded when the active row layout displays `RowItem::Branch`
/// (`packages/app/src/shell/navigation/sidebar.tsx`, `opencode#69105`).
///
/// Stateful per-window memoization for `inbox_model::poll`: remembers the last synced
/// `Weak<ListView>` + server/branches identity in `SessionCache`. On repeated polls of the same
/// snapshot, returns `Vec::new()` when `branches` is quiet, or a single empty-string sentinel
/// (`vec![String::new()]`, skipped by `Branches::needs_observe`) when `!branches.is_quiet(...)`
/// so `inbox_model::poll` still calls `sync_branches` to drain landed results and retries without
/// re-cloning every row directory.
pub(crate) fn branch_dirs(s: &App) -> Vec<String> {
    use opencode_feature_settings::new_navigation::NavMode;
    use opencode_feature_settings::row_layout::RowItem;
    if !s.settings.new_navigation_enabled()
        || s.settings.new_navigation.mode != NavMode::Sessions
        || s.tab_layout() == crate::layout_state::TabLayout::Inbox
    {
        return Vec::new();
    }
    let shows_branch = s
        .settings
        .new_navigation
        .shown_layout()
        .is_some_and(|l| [&l.line1, &l.line2, &l.line3].into_iter().any(|lane| lane.contains(&RowItem::Branch)));
    if !shows_branch {
        return Vec::new();
    }
    let nav_state = s.kernel.slots.untracked(&super::NEW_NAV);
    let server = crate::servers::runtime::active(s);
    let branches = rune::Tracked::untracked(&s.sidebar_inbox.branches);
    let source = rune::Tracked::untracked(&s.source);
    // Read the already-cached `ListView` from the last rendered sidebar frame rather than
    // triggering a full multi-server `super::cached_view(s)` projection inside `poll.react_shell`.
    let Some(view) = nav_state.view_cache.borrow().as_ref().map(|(_, _, _, list)| Rc::clone(list)) else {
        return if branches.is_quiet(server, source, *s.clock) {
            Vec::new()
        } else {
            vec![String::new()]
        };
    };
    let branches_id = (rune::Tracked::id(&s.sidebar_inbox.branches), branches.version().0);
    let live = matches!(source, crate::Source::Live { .. });
    let mut cache = nav_state.session_cache.borrow_mut();
    let already_synced = cache.last_branch_sync.as_ref().is_some_and(|prev| {
        prev.view.strong_count() > 0
            && std::ptr::eq(prev.view.as_ptr(), Rc::as_ptr(&view))
            && prev.server == *server
            && prev.branches_id == branches_id
            && prev.live == live
    });
    if already_synced {
        // Keep `inbox_model::poll` pumping `sync_branches` while background branch loads,
        // retries, or landed results are pending, without cloning every row directory.
        return if branches.is_quiet(server, source, *s.clock) {
            Vec::new()
        } else {
            vec![String::new()]
        };
    }
    cache.last_branch_sync = Some(BranchSyncMark {
        view: Rc::downgrade(&view),
        server: server.clone(),
        branches_id,
        live,
    });
    drop(cache);
    view.sections
        .iter()
        .flat_map(|sec| sec.rows.iter())
        .filter_map(|r| match r {
            super::view_model::Row::Session(sr) if sr.session.server == *server => {
                Some(sr.session.directory.to_string())
            }
            _ => None,
        })
        .collect()
}
