//! Live `App` source collector and per-window `NavSession` memo cache for New navigation
//! (`packages/app/src/shell/navigation/source.ts`, `opencode#67793`).

mod branches;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use opencode_kit::model::{Inbox, InternedDir, OptInternedStr, Pending, Project, SessionInfo, SharedStr};
use opencode_kit::path;
use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

pub(crate) use branches::branch_dirs;

use super::nav_key;
use super::view_model::{NavProject, NavServer, NavSession, SharedSlice, Status, SubagentView, UserSection, ViewInput};
use crate::tabs::pins::{self, PinItem};
use crate::{App, Route, TabStatus};

type ProjectStamp = ((u64, u64), (u64, u64), u64);

struct CachedSession {
    projects_stamp: ProjectStamp,
    raw_project: OptInternedStr,
    raw_dir: InternedDir,
    nav: Rc<NavSession>,
}

#[derive(Default)]
struct ServerSessionCache {
    projects_stamp: ProjectStamp,
    projects: Option<Rc<[NavProject]>>,
    by_id: FxHashMap<SharedStr, CachedSession>,
}

#[derive(Default)]
pub(crate) struct SessionCache {
    servers: FxHashMap<ServerKey, ServerSessionCache>,
    all_projects_key: Vec<(ServerKey, ProjectStamp)>,
    all_projects: Option<Rc<[NavProject]>>,
    subagents_ver: (u64, u64),
    subagents_map: Option<Rc<HashMap<String, SubagentView>>>,
    empty_subagents: Option<Rc<HashMap<String, SubagentView>>>,
    last_branch_sync: Option<branches::BranchSyncMark>,
}

#[cfg(feature = "perf-monitor")]
#[inline]
pub(super) fn rc_str_bytes(rc: &Rc<str>, seen_bytes: &mut HashSet<usize>) -> usize {
    if seen_bytes.insert(Rc::as_ptr(rc).cast::<()>().addr()) {
        (2 * std::mem::size_of::<usize>()).saturating_add(rc.len())
    } else {
        0
    }
}

#[cfg(feature = "perf-monitor")]
pub(super) fn nav_projects_rc_bytes(list: Option<&Rc<[NavProject]>>, seen_bytes: &mut HashSet<usize>) -> usize {
    let Some(rc) = list else { return 0 };
    if !seen_bytes.insert(Rc::as_ptr(rc).cast::<()>().addr()) {
        return 0;
    }
    rc.iter().fold(rc.len().saturating_mul(std::mem::size_of::<NavProject>()), |acc, p| {
        acc.saturating_add(rc_str_bytes(&p.id, seen_bytes)).saturating_add(rc_str_bytes(&p.name, seen_bytes))
    })
}

#[cfg(feature = "perf-monitor")]
pub(super) fn nav_session_rc_bytes(n: &Rc<NavSession>, seen_bytes: &mut HashSet<usize>) -> usize {
    if !seen_bytes.insert(Rc::as_ptr(n).addr()) {
        return 0;
    }
    std::mem::size_of::<NavSession>()
        .saturating_add(rc_str_bytes(&n.key, seen_bytes) + rc_str_bytes(&n.uid, seen_bytes))
        .saturating_add(n.id.heap_bytes(seen_bytes) + n.parent_id.heap_bytes(seen_bytes) + n.title.len())
        .saturating_add(n.directory.heap_bytes(seen_bytes) + rc_str_bytes(&n.project_name, seen_bytes))
        .saturating_add(n.project_id.as_ref().map_or(0, |s| rc_str_bytes(s, seen_bytes)))
        .saturating_add(n.branch.as_ref().map_or(0, |s| rc_str_bytes(s, seen_bytes)))
        .saturating_add(n.worktree.as_ref().map_or(0, |s| rc_str_bytes(s, seen_bytes)))
}

impl SessionCache {
    /// Approximate owned heap bytes retained by this window's navigation session/project cache
    /// (excluding shared `ServerKey` `Arc<str>` backing bytes owned by the server registry).
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = nav_projects_rc_bytes(self.all_projects.as_ref(), seen_bytes)
            .saturating_add(self.all_projects_key.capacity().saturating_mul(std::mem::size_of::<(ServerKey, ProjectStamp)>()))
            .saturating_add(self.servers.capacity().saturating_mul(std::mem::size_of::<ServerKey>() + std::mem::size_of::<ServerSessionCache>() + 1));
        if let Some(map) = &self.subagents_map {
            total = total.saturating_add(super::subagents_rc_bytes(map, seen_bytes));
        }
        let bucket = std::mem::size_of::<SharedStr>() + std::mem::size_of::<CachedSession>() + 1;
        for sc in self.servers.values() {
            total = total
                .saturating_add(nav_projects_rc_bytes(sc.projects.as_ref(), seen_bytes))
                .saturating_add(sc.by_id.capacity().saturating_mul(bucket));
            for (k, c) in &sc.by_id {
                total = total
                    .saturating_add(k.heap_bytes(seen_bytes) + c.raw_project.heap_bytes(seen_bytes) + c.raw_dir.heap_bytes(seen_bytes))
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
            let Some(parent) = self.get(cur).and_then(|i| i.parent.as_deref()) else { break };
            if parent == cur { break; }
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
    running: &'a std::collections::HashSet<String>,
    requests: &'a std::collections::HashSet<(String, String)>,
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
    if info.is_projectless() { return None; }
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
            let exact = |p: &&Project| path::same(path::trim(&p.directory), dir);
            let worktree = |p: &&Project| has_worktree_at(new_worktree, p, dir);
            if let Some(p) = proj_by_id
                .get(info.project.as_str())
                .copied()
                .filter(|p| exact(p) || worktree(p))
                .or_else(|| projects.iter().find(exact))
                .or_else(|| projects.iter().find(worktree))
            {
                return Some(p);
            }
        }
        if !info.project.is_empty() && info.project != "global" && let Some(&p) = proj_by_id.get(info.project.as_str()) {
            return Some(p);
        }
        projects.iter().filter(|p| p.id != "global" && path::contains(&p.directory, dir)).max_by_key(|p| p.directory.len())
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
            .map(|p| NavProject { server: snap.server.clone(), id: Rc::from(p.id.as_str()), name: Rc::from(p.name.as_str()) })
            .collect::<Vec<_>>()
            .into();
        sc.projects = Some(built);
    }
    let sc_projects = sc.projects.clone();

    let open_on_server = (!snap.closed.is_empty()).then(|| match rune::Tracked::untracked(&s.route) {
        crate::Route::Session { server, id } if server == snap.server => Some(id.as_str()),
        _ => match &s.kernel.slots.untracked(&super::NEW_NAV).placed {
            super::Placed::Session { server, id } if server == snap.server => Some(id.as_str()),
            super::Placed::Session { .. } | super::Placed::Nothing => None,
        },
    }).flatten();
    let mut working_jobs = s.working_jobs_on(snap.server).peekable();
    let need_index = working_jobs.peek().is_some()
        || !snap.running.is_empty()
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
    let mut starts = crate::session::meta::status::working_starts(working_jobs, |id| index.root_of(id));
    busy_ids.extend(starts.keys().copied());
    for rid in snap.running {
        let root = index.root_of(rid);
        busy_ids.insert(rid.as_str());
        busy_ids.insert(root);
        if let Some(child) = index.get(rid) {
            if let Some(p) = child.parent.as_deref() {
                *running_by_parent.entry(p).or_default() += 1;
            }
            if root != rid.as_str() && let Some(started) = crate::inbox_model::working_since(child) {
                let slot = starts.entry(root).or_insert(None);
                *slot = Some(slot.map_or(started, |prev| prev.min(started)));
            }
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
    let mut nav_proj_by_id: Option<FxHashMap<&str, usize>> = None;
    let mut dir_cache: FxHashMap<(&'a str, &'a str), Option<&'a Project>> = FxHashMap::default();
    let mut requests_by_id: FxHashMap<&str, (bool, bool)> = FxHashMap::default();
    let mut family_attention_ids: FxHashSet<&str> = FxHashSet::default();
    if !snap.requests.is_empty() {
        let sent = s
            .kernel
            .slots
            .untracked(&crate::permission::PERMISSION_SENT)
            .for_server(snap.server);
        let mut pending_by_id: FxHashMap<&str, &Pending> =
            FxHashMap::with_capacity_and_hasher(snap.pending.len(), Default::default());
        for p in snap.pending {
            pending_by_id.entry(p.id()).or_insert(p);
        }
        for (session, req_id) in snap.requests {
            let (form, required) = match pending_by_id.get(req_id.as_str()).copied() {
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
            let target = if show_subagents && index.get(session).is_some_and(|i| !crate::view::is_automation(&i.title)) {
                session.as_str()
            } else {
                root
            };
            let slot = requests_by_id.entry(target).or_insert((false, false));
            if form { slot.1 = true; } else { slot.0 = true; }
        }
    }

    let current_root_id = open_on_server.map(|id| index.root_of(id));
    let mut tabs_by_id: FxHashMap<&str, &crate::tabs::Tab> = FxHashMap::default();
    for tab in rune::Tracked::untracked(&s.tabs).iter() {
        if !tab.is_draft() && tab.server == *snap.server {
            tabs_by_id.entry(tab.id.as_str()).or_insert(tab);
        }
    }
    let closed_ids: FxHashSet<&str> = if snap.closed.is_empty() {
        FxHashSet::default()
    } else {
        snap.closed.iter().map(String::as_str).collect()
    };
    let is_closed =
        |pid: &str| !closed_ids.is_empty() && !pid.is_empty() && closed_ids.contains(pid);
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
            // The open session counts as read only once it's marked read (`session_viewed::poll`, a
            // frame after the click): treating it as read on open moved its row out of Unread
            // inside the page switch, which lands at once.
            if snap.is_active {
                match s.status_from_marks_as(&tab.id, s.marks(&tab.id), false) {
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
                } else if attention {
                    Status::Approval
                } else if in_sessions && !muted && (info.unread() || manual_unread) {
                    if info.outcome_str() == Some("failed") { Status::Failed } else { Status::Unread }
                } else {
                    Status::Idle
                }
            }
        } else if busy_ids.contains(info.id.as_str()) || (snap.is_active && s.run_expected(&info.id)) {
            Status::Working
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
        // Running sorts by when the run started (`time.busy`), oldest first, so a row keeps its
        // place until it stops and starts again. Never `updated` (reorders on every change) and
        // never a stale `busy` from an ended run or `created`: before `session.execution.started`
        // arrives (e.g. optimistic `run_expected` or queued inbox), leaving `None` lets
        // `cmp_started` (`unwrap_or(i64::MAX)`) place it at the bottom instead of jumping from the
        // top once the server start lands.
        let run_since = (st == Status::Working)
            .then(|| {
                crate::inbox_model::working_since(info)
                    .or_else(|| starts.get(info.id.as_str()).copied().flatten())
            })
            .flatten();
        let activity = snap.recent_page.time(info);
        let archived = info.is_archived();
        // A timed hide holds until `hide::show_expired` clears it, so the row comes back on the
        // list's springs rather than the moment the minute turns.
        let hidden = crate::session_menu::preferences::hidden(snap.server, &info.id)
            || crate::session_menu::preferences::hidden_until(snap.server, &info.id).is_some();
        let hidden_at = crate::session_menu::preferences::hidden_at(snap.server, &info.id);
        let running_children = running_by_parent.get(info.id.as_str()).copied().unwrap_or(0);
        let branch_str = snap.branches.get(snap.server, &info.directory);
        let detached = branch_str.is_none() && snap.branches.is_detached(snap.server, &info.directory);

        if let Some(c) = sc.by_id.get_mut(info.id.as_str())
            && c.projects_stamp == snap.projects_stamp
            && c.raw_project == info.project
            && c.raw_dir == info.directory
        {
            // A closed project's sessions stay out of the list until used again, except the one on screen (`opencode#69108`).
            if c.nav.project_id.as_deref().is_some_and(is_closed) && current_root_id != Some(info.id.as_str()) {
                continue;
            }
            if c.nav.title == info.title
                && c.nav.parent_id == info.parent
                && c.nav.branch.as_deref() == branch_str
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
            let branch = if c.nav.branch.as_deref() == branch_str { c.nav.branch.clone() } else { branch_str.map(Rc::from) };
            let updated = Rc::new(NavSession {
                key: Rc::clone(&c.nav.key), uid: Rc::clone(&c.nav.uid), server: snap.server.clone(),
                id: c.nav.id.clone(), parent_id: info.parent.clone(), title: info.title.clone(),
                directory: c.nav.directory.share(), project_id: c.nav.project_id.clone(),
                project_name: Rc::clone(&c.nav.project_name), branch, detached, worktree: c.nav.worktree.clone(),
                running_children, status: st, request_since, run_since, activity, archived, hidden, hidden_at,
            });
            c.nav = Rc::clone(&updated);
            sessions.push(updated);
            continue;
        }

        let by_id = proj_by_id.get_or_insert_with(|| snap.projects.iter().map(|p| (p.id.as_str(), p)).collect());
        let project = resolve_project_in(snap.projects, info, snap.new_worktree, by_id, &mut dir_cache);
        let nav_proj = project.and_then(|p| {
            let list = sc_projects.as_deref()?;
            let map = nav_proj_by_id.get_or_insert_with(|| {
                list.iter().enumerate().map(|(idx, np)| (&*np.id, idx)).collect()
            });
            map.get(p.id.as_str()).and_then(|&idx| list.get(idx))
        });
        let projectless = info.is_projectless();
        let project_id: Option<Rc<str>> = nav_proj
            .map(|np| Rc::clone(&np.id))
            .or_else(|| project.map(|p| Rc::from(p.id.as_str())))
            .or_else(|| (!projectless && !info.project.is_empty() && info.project != "global").then(|| Rc::from(info.project.as_str())));
        if project_id.as_deref().is_some_and(is_closed) && current_root_id != Some(info.id.as_str()) {
            continue;
        }
        let project_name: Rc<str> = nav_proj
            .map(|np| Rc::clone(&np.name))
            .or_else(|| project.map(|p| Rc::from(p.name.as_str())))
            .unwrap_or_else(|| Rc::from(if projectless {
                opencode_i18n::t!("navigation.section.noProject")
            } else {
                path::basename(&info.directory)
            }));
        let worktree: Option<Rc<str>> = project
            .filter(|p| !path::same(path::trim(&p.directory), path::trim(&info.directory)))
            .map(|_| Rc::from(info.directory.as_str()));
        let (key, uid) = match sc.by_id.get(info.id.as_str()) {
            Some(prev) => (Rc::clone(&prev.nav.key), Rc::clone(&prev.nav.uid)),
            None => (
                Rc::from(nav_key(snap.server, &info.id)),
                Rc::from(crate::tabs::session_uid(snap.server, &info.id)),
            ),
        };
        let nav = Rc::new(NavSession {
            key,
            uid,
            server: snap.server.clone(),
            id: info.id.clone(),
            parent_id: info.parent.clone(),
            title: info.title.clone(),
            directory: info.directory.share(),
            project_id, project_name, branch: branch_str.map(Rc::from), detached, worktree,
            running_children, status: st, request_since, run_since, activity, archived, hidden, hidden_at,
        });
        sc.by_id.insert(
            info.id.clone(),
            CachedSession {
                projects_stamp: snap.projects_stamp,
                raw_project: info.project.clone(),
                raw_dir: info.directory.share(),
                nav: Rc::clone(&nav),
            },
        );
        sessions.push(nav);
    }

    sc.projects_stamp = snap.projects_stamp;
    let added = sessions.len() - before_len;
    if sc.by_id.len() > added.saturating_mul(2).max(64) {
        let live: FxHashSet<&str> = sessions[before_len..].iter().map(|n| n.id.as_str()).collect();
        sc.by_id.retain(|id, _| live.contains(id.as_str()));
    }
}

/// Shared navigation server-inclusion filter: excludes a disabled local sidecar, servers hidden
/// from Home unless still listed as visible (all-hidden fallback), and signed-out servers.
pub(super) struct ServerFilter {
    local_disabled: bool,
    hidden_servers: BTreeSet<ServerKey>,
    visible_keys: FxHashSet<ServerKey>,
}

impl ServerFilter {
    pub(super) fn new(s: &App) -> Self {
        Self::with_visible(|| crate::servers::registry::visible(s).into_iter().map(|e| e.key()).collect())
    }

    fn with_visible(visible: impl FnOnce() -> FxHashSet<ServerKey>) -> Self {
        let local_disabled = crate::servers::local_server_disabled();
        let hidden_servers = crate::projects::home::hidden();
        let visible_keys = if hidden_servers.is_empty() { FxHashSet::default() } else { visible() };
        Self { local_disabled, hidden_servers, visible_keys }
    }

    pub(super) fn includes(&self, key: &ServerKey) -> bool {
        !(key.is_sidecar() && self.local_disabled)
            && !(self.hidden_servers.contains(key) && !self.visible_keys.contains(key))
            && !crate::servers::runtime::signed_out(key)
    }
}

fn resolve_selected_with(
    s: &App,
    here: &ServerKey,
    show_subagents: bool,
    server_filter: &ServerFilter,
) -> Option<String> {
    if s.settings_open() {
        return None;
    }
    match rune::Tracked::untracked(&s.route) {
        Route::Session { server, id } if server_filter.includes(server) => {
            let target = if server == here {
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
            if rune::Tracked::untracked(&s.tabs)
                .iter()
                .find(|t| t.is_draft() && t.id == *id)
                .is_none_or(|t| server_filter.includes(&t.server)) =>
        {
            Some(format!("draft:{id}"))
        }
        Route::Session { .. } | Route::Draft(_) | Route::Home | Route::Automations => None,
    }
}

/// Resolves only `ViewInput.selected` for the pure-selection fast path in `cached_view`.
pub(super) fn resolve_selected(s: &App) -> Option<String> {
    let here = crate::servers::runtime::active(s);
    let server_filter = ServerFilter::new(s);
    let show_subagents = rune::Tracked::untracked(&s.settings).new_navigation.subagents;
    resolve_selected_with(s, here, show_subagents, &server_filter)
}

/// Builds a [`ViewInput`] from live [`App`] state across the active server and every visible,
/// non-signed-out parked server, reusing unchanged `Rc<NavSession>` entries from the window's
/// `NEW_NAV` cache so sidebar rebuilds on 1,500+ sessions avoid cloning unchanged strings or
/// re-running O(|sessions| * |tabs|) status scans.
pub fn collect_input(s: &App) -> ViewInput {
    let here = crate::servers::runtime::active(s).clone();
    let visible_entries = crate::servers::registry::visible(s);
    let server_filter = ServerFilter::with_visible(|| visible_entries.iter().map(|e| e.key()).collect());

    // Deduplicate saved/registry server keys and exclude signed-out, hidden, or disabled servers
    // consistently across `ViewInput.servers`, collected sessions/projects, drafts, and pins.
    let mut seen: FxHashSet<ServerKey> =
        FxHashSet::with_capacity_and_hasher(visible_entries.len() + 2, Default::default());
    let mut servers: Vec<NavServer> = Vec::with_capacity(visible_entries.len());
    let mut ordered_keys: Vec<ServerKey> = Vec::with_capacity(visible_entries.len());
    for entry in visible_entries {
        let key = entry.key();
        if !server_filter.includes(&key) || !seen.insert(key.clone()) {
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
        .filter(|&k| server_filter.includes(k) && seen.insert(k.clone()))
        .cloned()
        .collect();
    extras.sort_unstable();
    ordered_keys.extend(extras);

    let nav_state = super::state(s);
    let new_nav_ver = (s.kernel.slots.cell_id(&super::NEW_NAV), s.kernel.slots.version(&super::NEW_NAV));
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
                crate::session_cost::projects_structural_version(s),
                (
                    s.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
                    s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
                ),
                sandboxes_ver,
            );
            let snap = ServerSnapshot {
                server: &here, projects: rune::Tracked::untracked(&s.projects),
                sessions: rune::Tracked::untracked(&s.sessions), archived_extra,
                recent_page: rune::Tracked::untracked(&s.recent_page),
                running: rune::Tracked::untracked(&s.running), requests: rune::Tracked::untracked(&s.requests),
                pending: rune::Tracked::untracked(&s.pending), inboxes: rune::Tracked::untracked(&s.inboxes),
                closed: rune::Tracked::untracked(&s.project_state.closed),
                branches: rune::Tracked::untracked(&s.sidebar_inbox.branches),
                new_worktree: s.kernel.slots.untracked(&crate::new_worktree::NEW_WORKTREE),
                projects_stamp, is_active: true,
            };
            let sc = cache.servers.entry(here.clone()).or_default();
            collect_server(s, &snap, show_subagents, sc, &mut sessions);
            visited.insert(here.clone());
            next_projects_key.push((here.clone(), projects_stamp));
            continue;
        }
        let collected = s.checkout.with_parked_nav(key, |link, closed, branches, new_worktree, nw_ver| {
            link.with_nav_data(|projects, raw_sessions, recent_page, running, requests, pending, inboxes, projects_ver| {
                let projects_stamp: ProjectStamp = (
                    crate::session_cost::projects_structural_version_cell(projects_ver.0, projects_ver.1),
                    nw_ver,
                    sandboxes_ver,
                );
                let snap = ServerSnapshot {
                    server: key, projects, sessions: raw_sessions, archived_extra, recent_page,
                    running, requests, pending, inboxes, closed, branches, new_worktree,
                    projects_stamp, is_active: false,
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
    let subagents: Rc<HashMap<String, SubagentView>> = if !show_subagents {
        Rc::clone(cache.empty_subagents.get_or_insert_with(|| Rc::new(HashMap::new())))
    } else {
        match &cache.subagents_map {
            Some(map) if cache.subagents_ver == new_nav_ver => Rc::clone(map),
            _ => {
                let built: Rc<HashMap<String, SubagentView>> =
                    Rc::new(nav_state.subagents.iter().cloned().collect());
                cache.subagents_ver = new_nav_ver;
                cache.subagents_map = Some(Rc::clone(&built));
                built
            }
        }
    };
    drop(cache);

    let now = s.now_minute_ms();
    let drafts = super::drafts::collect_drafts_with(s, now, |key| server_filter.includes(key));

    let mut pin_keys = Vec::new();
    for item in &pins::state(s).doc.items {
        match item {
            PinItem::Session(r) if server_filter.includes(&r.server) => pin_keys.push(nav_key(&r.server, &r.session_id)),
            PinItem::Group(g) => {
                for r in &g.sessions {
                    if server_filter.includes(&r.server) {
                        pin_keys.push(nav_key(&r.server, &r.session_id));
                    }
                }
            }
            PinItem::Session(_) => {}
        }
    }

    let selected = resolve_selected_with(s, &here, show_subagents, &server_filter);

    sessions.retain(|row| !crate::plugin_host::services::session::owners::is_hidden(s, &row.id));
    for row in &mut sessions {
        if let Some(badge) = crate::plugin_host::services::session::owners::badge_of(s, &row.id) {
            let next = format!("{} [{badge}]", row.title);
            Rc::make_mut(row).title = next.into_boxed_str();
        }
    }
    // Project groups and a person's own sections fold in the persisted sections state
    // shared with Manual (`folded`, `Section::collapsed`), so a fold made here is
    // still folded after a relaunch (opencode#72347); the in-memory set carries only
    // the automatic sections and must not resurrect a persisted unfold, so project
    // and own-section ids are read from the persisted state alone.
    let sections = crate::tabs::sections::state(s);
    let mut collapsed: HashSet<String> = nav_state
        .collapsed
        .share()
        .iter()
        .filter(|id| !id.starts_with(crate::tabs::sections::model::GROUP) && !id.starts_with("section:"))
        .cloned()
        .collect();
    for folded in &sections.folded {
        collapsed.insert(if folded == crate::tabs::sections::model::GROUP {
            super::view_model::NO_PROJECT.to_owned()
        } else {
            folded.clone()
        });
    }
    for section in &sections.doc.sections {
        if section.collapsed {
            collapsed.insert(crate::tabs::sections::sessions::list_id(&section.id));
        }
    }

    ViewInput {
        sessions: SharedSlice::from(sessions),
        drafts: SharedSlice::from(drafts),
        pins: SharedSlice::from(pin_keys),
        selected,
        now,
        servers: SharedSlice::from(servers),
        projects,
        collapsed: Rc::new(collapsed),
        subagents,
        user_sections: crate::tabs::sections::state(s)
            .doc
            .sections
            .iter()
            .map(|x| UserSection { id: x.id.clone(), name: x.name.clone(), members: x.members.clone() })
            .collect(),
        group_order: crate::tabs::sections::state(s).group_order.iter().cloned().collect(),
    }
}
