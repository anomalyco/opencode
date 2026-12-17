//! Per-server navigation snapshot collection and session timestamp projection.

use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::model::{Inbox, Pending, Project, SessionInfo};
use opencode_kit::path;
use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

use super::activity::session_activity;
use super::super::groups::nav_key;
use super::super::view_model::{NavProject, NavSession, Status};
use super::{CachedSession, ProjectStamp, ServerSessionCache};
use crate::{App, Route, TabStatus};

#[derive(Clone, Copy, Default)]
struct RequestState {
    permission: bool,
    form: bool,
    permission_since: Option<i64>,
    form_since: Option<i64>,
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

    /// `id` and its loaded ancestors, nearest first.
    fn self_and_ancestors<'b>(&self, id: &'b str) -> Vec<&'b str>
    where
        'a: 'b,
    {
        let mut out = Vec::with_capacity(4);
        let mut cur = id;
        for _ in 0..32 {
            out.push(cur);
            let Some(parent) = self.get(cur).and_then(|i| i.parent.as_deref()) else { break };
            if parent == cur { break; }
            cur = parent;
        }
        out
    }
}

pub(super) struct ServerSnapshot<'a> {
    pub(super) server: &'a ServerKey,
    pub(super) projects: &'a [Project],
    pub(super) sessions: &'a [SessionInfo],
    pub(super) archived_extra: &'a [SessionInfo],
    pub(super) recent_page: &'a crate::recent_page::Page,
    pub(super) running: &'a std::collections::HashSet<String>,
    pub(super) requests: &'a std::collections::HashSet<(String, String)>,
    pub(super) pending: &'a [Pending],
    pub(super) inboxes: &'a HashMap<String, Inbox>,
    pub(super) closed: &'a [String],
    pub(super) branches: &'a crate::inbox_model::Branches,
    pub(super) new_worktree: &'a crate::new_worktree::NewWorktree,
    pub(super) asked: &'a HashMap<String, i64>,
    pub(super) enabled: bool,
    pub(super) projects_stamp: ProjectStamp,
    pub(super) is_active: bool,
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
            let at = |p: &&Project| path::same(path::trim(&p.directory), dir) || has_worktree_at(new_worktree, p, dir);
            if let Some(p) = proj_by_id.get(info.project.as_str()).copied().filter(at).or_else(|| projects.iter().find(at)) {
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
pub(super) fn collect_server<'a>(
    s: &'a App,
    snap: &ServerSnapshot<'a>,
    show_subagents: bool,
    sc: &mut ServerSessionCache,
    sessions: &mut Vec<Rc<NavSession>>,
) {
    let mode = (snap.enabled, show_subagents);
    if sc.mode != mode {
        sc.by_id.clear();
        sc.mode = mode;
    }
    let projects_fresh = sc.projects.is_some() && sc.projects_stamp == snap.projects_stamp;
    if !projects_fresh {
        let built: Rc<[NavProject]> = snap
            .projects
            .iter()
            .map(|p| {
                let fallback = path::basename(&p.directory);
                let base = if fallback.is_empty() { p.directory.as_str() } else { fallback };
                let name = if p.name.is_empty() { base } else { p.name.as_str() };
                NavProject { server: snap.server.clone(), id: Rc::from(p.id.as_str()), name: Rc::from(name) }
            })
            .collect::<Vec<_>>()
            .into();
        sc.projects = Some(built);
    }
    let sc_projects = sc.projects.clone();
    // Enabled New navigation coordinates owner-server lookups on the active window's Branches so
    // parked-server rows read the same per-server metadata without swapping checkouts.
    let branch_cache = if snap.enabled {
        rune::Tracked::untracked(&s.sidebar_inbox.branches)
    } else {
        snap.branches
    };

    let open_on_server = match rune::Tracked::untracked(&s.route) {
        Route::Session { server, id } if server == snap.server => Some(id.as_str()),
        _ => None,
    };
    let has_jobs = s.working_jobs_on(snap.server).next().is_some();
    let need_index = has_jobs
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
    let mut running_descendants: FxHashMap<&str, usize> = FxHashMap::default();
    let mut busy_ids: FxHashSet<&str> =
        FxHashSet::with_capacity_and_hasher(snap.running.len().saturating_mul(2).saturating_add(4), Default::default());
    let mut legacy_starts: FxHashMap<&str, Option<i64>> = FxHashMap::default();
    let mut job_starts: FxHashMap<&str, Option<i64>> = FxHashMap::default();
    let mut propagated_starts: FxHashMap<&str, i64> = FxHashMap::default();
    if snap.enabled {
        // Like Electron's navigation source, only the busy session itself and its root run;
        // intermediate idle ancestors stay idle while still counting running descendants.
        for job in s.working_jobs_on(snap.server) {
            let owner = job.session_id.as_str();
            let root = index.root_of(owner);
            let started = (job.time.started > 0).then_some(job.time.started);
            for id in [owner, root] {
                busy_ids.insert(id);
                let slot = job_starts.entry(id).or_insert(None);
                if let Some(t) = started {
                    let prev = *slot;
                    *slot = Some(prev.map_or(t, |p| p.min(t)));
                }
            }
        }
        for rid in snap.running {
            let owner = rid.as_str();
            let info = index.get(owner);
            let start = info
                .and_then(crate::inbox_model::working_since)
                .or_else(|| job_starts.get(owner).copied().flatten())
                .or_else(|| info.map(|i| i.created).filter(|t| *t > 0));
            let root = index.root_of(owner);
            busy_ids.insert(owner);
            busy_ids.insert(root);
            let chain = index.self_and_ancestors(owner);
            for (pos, &id) in chain.iter().enumerate() {
                if pos > 0 {
                    *running_descendants.entry(id).or_default() += 1;
                }
                if let Some(t) = start {
                    let slot = propagated_starts.entry(id).or_insert(t);
                    if t < *slot {
                        *slot = t;
                    }
                }
            }
        }
        for (iid, inbox) in snap.inboxes {
            if !inbox.items.is_empty() || inbox.compaction.is_some() {
                let id = iid.as_str();
                busy_ids.insert(id);
                busy_ids.insert(index.root_of(id));
            }
        }
        for p in snap.pending {
            if matches!(p, Pending::Permission { .. }) {
                let ps = p.session();
                busy_ids.insert(ps);
                busy_ids.insert(index.root_of(ps));
            }
        }
    } else {
        legacy_starts = crate::session::meta::status::working_starts(s.working_jobs_on(snap.server), |id| index.root_of(id));
        busy_ids.extend(legacy_starts.keys().copied());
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
    }

    let mut proj_by_id: Option<FxHashMap<&'a str, &'a Project>> = None;
    let mut nav_proj_by_id: Option<FxHashMap<&str, usize>> = None;
    let mut dir_cache: FxHashMap<(&'a str, &'a str), Option<&'a Project>> = FxHashMap::default();
    let mut requests_by_id: FxHashMap<&str, RequestState> = FxHashMap::default();
    let mut family_attention_ids: FxHashSet<&str> = FxHashSet::default();
    if !snap.requests.is_empty() {
        let sent = s
            .kernel
            .slots
            .untracked(&crate::permission::PERMISSION_SENT)
            .for_server(snap.server);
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
            let target = if show_subagents && index.get(session).is_some_and(|i| !crate::view::is_automation(&i.title)) {
                session.as_str()
            } else {
                root
            };
            let slot = requests_by_id.entry(target).or_default();
            let since = if snap.enabled {
                snap.asked.get(req_id.as_str()).copied().filter(|t| *t > 0).or_else(|| {
                    let session_info = index.get(session);
                    session_info
                        .and_then(crate::inbox_model::working_since)
                        .or_else(|| job_starts.get(session.as_str()).copied().flatten())
                        .or_else(|| session_info.map(|i| i.created).filter(|t| *t > 0))
                })
            } else {
                None
            };
            if form {
                slot.form = true;
                if let Some(at) = since {
                    slot.form_since = Some(slot.form_since.map_or(at, |prev| prev.min(at)));
                }
            } else {
                slot.permission = true;
                if let Some(at) = since {
                    slot.permission_since = Some(slot.permission_since.map_or(at, |prev| prev.min(at)));
                }
            }
        }
    }

    let current_root_id = open_on_server.map(|id| index.root_of(id));
    // Enabled subagent trees keep the selected root's whole loaded family (selected session,
    // ancestors, loaded descendants and siblings) when its project is closed.
    let keep_family = snap.enabled && show_subagents;
    let mut tabs_by_id: FxHashMap<&str, &crate::tabs::Tab> = FxHashMap::default();
    if !snap.enabled {
        for tab in rune::Tracked::untracked(&s.tabs).iter() {
            if !tab.is_draft() && tab.server == *snap.server {
                tabs_by_id.entry(tab.id.as_str()).or_insert(tab);
            }
        }
    }
    let is_closed = |pid: &str| !pid.is_empty() && snap.closed.iter().any(|c| c == pid);
    let before_len = sessions.len();
    let archived_extra = snap.archived_extra.iter().filter(|a| index.get(&a.id).is_none());

    for (info, in_sessions) in snap.sessions.iter().map(|i| (i, true)).chain(archived_extra.map(|a| (a, false))) {
        if crate::view::is_automation(&info.title) {
            continue;
        }
        let request = requests_by_id.get(info.id.as_str()).copied().unwrap_or_default();
        let has_perm = request.permission;
        let has_form = !has_perm && request.form;
        let muted = crate::session_menu::preferences::muted(snap.server, &info.id);
        let manual_unread = crate::session_menu::unread::manual(s, snap.server, &info.id);
        let open_session = if snap.enabled {
            if show_subagents {
                open_on_server == Some(info.id.as_str())
            } else {
                current_root_id.is_some_and(|root| root == index.root_of(info.id.as_str()))
            }
        } else {
            open_on_server == Some(info.id.as_str())
        };
        let natural_unread = if snap.enabled {
            info.unread() && !crate::session_viewed::cleared(snap.server, info)
        } else {
            info.unread()
        };
        let st = if snap.enabled {
            if has_perm {
                Status::Approval
            } else if has_form {
                Status::Question
            } else if busy_ids.contains(info.id.as_str()) {
                Status::Working
            } else if open_session && !manual_unread {
                Status::Idle
            } else if in_sessions
                && !info.is_archived()
                && info.parent.is_none()
                && (natural_unread || manual_unread)
            {
                if muted {
                    Status::Idle
                } else if info.outcome_str() == Some("failed") {
                    Status::Failed
                } else {
                    Status::Unread
                }
            } else {
                Status::Idle
            }
        } else if has_perm {
            Status::Approval
        } else if has_form {
            Status::Question
        } else if let Some(&tab) = tabs_by_id.get(info.id.as_str()) {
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
                if busy {
                    Status::Working
                } else if open_session && !manual_unread {
                    Status::Idle
                } else if attention {
                    Status::Approval
                } else if in_sessions && !muted && (natural_unread || manual_unread) {
                    if info.outcome_str() == Some("failed") { Status::Failed } else { Status::Unread }
                } else {
                    Status::Idle
                }
            }
        } else if busy_ids.contains(info.id.as_str()) {
            Status::Working
        } else if open_session && !manual_unread {
            Status::Idle
        } else if in_sessions
            && !info.is_archived()
            && info.parent.is_none()
            && (natural_unread || manual_unread)
        {
            if muted {
                Status::Idle
            } else if info.outcome_str() == Some("failed") {
                Status::Failed
            } else {
                Status::Unread
            }
        } else {
            Status::Idle
        };

        let request_since = if snap.enabled {
            if matches!(st, Status::Approval | Status::Question) {
                let since = if st == Status::Approval { request.permission_since } else { request.form_since };
                // Stable fallback: updated changes while a session streams and must not reorder rows.
                Some(since.unwrap_or(info.created))
            } else {
                None
            }
        } else {
            matches!(st, Status::Approval | Status::Question).then_some(info.updated)
        };
        let run_since = (st == Status::Working).then(|| {
            if snap.enabled {
                crate::inbox_model::working_since(info)
                    .or_else(|| job_starts.get(info.id.as_str()).copied().flatten())
                    .or_else(|| propagated_starts.get(info.id.as_str()).copied())
                    .unwrap_or(info.created)
            } else {
                crate::inbox_model::working_since(info)
                    .or_else(|| legacy_starts.get(info.id.as_str()).copied().flatten())
                    .unwrap_or(info.updated)
            }
        });
        let activity = session_activity(snap.recent_page, info, snap.enabled);
        let archived = info.is_archived();
        let hidden = crate::session_menu::preferences::hidden(snap.server, &info.id);
        let hidden_at = crate::session_menu::preferences::hidden_at(snap.server, &info.id);
        let running_children = if snap.enabled {
            running_descendants.get(info.id.as_str()).copied().unwrap_or(0)
        } else {
            running_by_parent.get(info.id.as_str()).copied().unwrap_or(0)
        };
        let branch_str = branch_cache.get(snap.server, &info.directory);
        let detached = branch_str.is_none() && branch_cache.is_detached(snap.server, &info.directory);
        let keep_open = if keep_family {
            current_root_id.is_some_and(|root| root == index.root_of(info.id.as_str()))
        } else {
            current_root_id == Some(info.id.as_str())
        };

        if let Some(c) = sc.by_id.get_mut(info.id.as_str())
            && c.projects_stamp == snap.projects_stamp
            && c.raw_project == info.project
            && c.raw_dir == info.directory
        {
            // A closed project's sessions stay out of the list until used again, except the open session's family (`opencode#69108`).
            if c.nav.project_id.as_deref().is_some_and(is_closed) && !keep_open {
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
        if project_id.as_deref().is_some_and(is_closed) && !keep_open {
            continue;
        }
        let project_name: Rc<str> = nav_proj
            .map(|np| Rc::clone(&np.name))
            .filter(|name| !name.is_empty())
            .or_else(|| project.map(|p| {
                if p.name.is_empty() {
                    let fallback = path::basename(&p.directory);
                    Rc::from(if fallback.is_empty() { p.directory.as_str() } else { fallback })
                } else {
                    Rc::from(p.name.as_str())
                }
            }))
            .unwrap_or_else(|| {
                if projectless {
                    Rc::from(opencode_i18n::t!("navigation.section.noProject"))
                } else {
                    let fallback = path::basename(&info.directory);
                    Rc::from(if fallback.is_empty() { info.directory.as_str() } else { fallback })
                }
            });
        let worktree: Option<Rc<str>> = project
            .filter(|p| !path::same(path::trim(&p.directory), path::trim(&info.directory)))
            .map(|_| Rc::from(info.directory.as_str()));
        let nav = Rc::new(NavSession {
            key: Rc::from(nav_key(snap.server, &info.id)),
            uid: Rc::from(crate::tabs::session_uid(snap.server, &info.id)),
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
