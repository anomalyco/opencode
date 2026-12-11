//! Live `App` source collector and per-window `NavSession` memo cache for New navigation
//! (`packages/app/src/shell/navigation/source.ts`, `opencode#67793`).

use std::collections::HashSet;
use std::rc::{Rc, Weak};

use opencode_kit::model::{Pending, Project, SessionInfo};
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
pub(crate) struct SessionCache {
    server: Option<ServerKey>,
    projects_stamp: ProjectStamp,
    projects: Option<Rc<[NavProject]>>,
    by_id: FxHashMap<Box<str>, CachedSession>,
    last_branch_sync: Option<BranchSyncMark>,
}

impl SessionCache {
    /// Approximate owned heap bytes retained by this window's navigation session/project cache
    /// (excluding shared `ServerKey` `Arc<str>` backing bytes owned by the server registry).
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let projects_bytes = self.projects.as_deref().map_or(0, |list| {
            list.iter().fold(
                list.len().saturating_mul(std::mem::size_of::<NavProject>()),
                |acc, p| acc.saturating_add(p.id.len()).saturating_add(p.name.len()),
            )
        });
        let bucket = std::mem::size_of::<Box<str>>() + std::mem::size_of::<CachedSession>() + 1;
        let mut total = projects_bytes.saturating_add(self.by_id.capacity().saturating_mul(bucket));
        for (k, c) in &self.by_id {
            let n = &c.nav;
            total = total
                .saturating_add(k.len())
                .saturating_add(c.raw_project.len())
                .saturating_add(c.raw_dir.len())
                .saturating_add(std::mem::size_of::<NavSession>())
                .saturating_add(n.key.len())
                .saturating_add(n.uid.len())
                .saturating_add(n.vkey.len())
                .saturating_add(n.id.capacity())
                .saturating_add(n.parent_id.heap_bytes(seen_bytes))
                .saturating_add(n.title.len())
                .saturating_add(n.directory.len())
                .saturating_add(n.project_id.as_deref().map_or(0, str::len))
                .saturating_add(n.project_name.len())
                .saturating_add(n.branch.as_deref().map_or(0, str::len))
                .saturating_add(n.worktree.as_deref().map_or(0, str::len));
        }
        total
    }
}

fn resolve_project<'a>(
    s: &'a App,
    info: &'a SessionInfo,
    proj_by_id: &FxHashMap<&'a str, &'a Project>,
    dir_cache: &mut FxHashMap<(&'a str, &'a str), Option<&'a Project>>,
) -> Option<&'a Project> {
    if !info.project.is_empty()
        && info.project != "global"
        && let Some(&p) = proj_by_id.get(info.project.as_str())
        && path::same(path::trim(&p.directory), path::trim(&info.directory))
    {
        return Some(p);
    }
    // Borrowed `(project, directory)` key: cache hits allocate nothing, misses insert once.
    *dir_cache.entry((info.project.as_str(), info.directory.as_str())).or_insert_with(|| s.project_for_session(info))
}

/// Builds a [`ViewInput`] from live [`App`] state, reusing unchanged `Rc<NavSession>` entries
/// from the window's `NEW_NAV` cache so sidebar rebuilds on 1,500+ sessions avoid cloning
/// unchanged strings or re-running O(|sessions| * |tabs|) status scans.
pub fn collect_input(s: &App) -> ViewInput {
    let here = crate::servers::runtime::active(s).clone();
    let servers: Vec<NavServer> = crate::servers::registry::list(s)
        .into_iter()
        .filter(|e| !crate::servers::registry::is_hidden(s, &e.key()))
        .map(|e| NavServer { key: e.key(), name: crate::servers::registry::label(&e.conn) })
        .collect();

    let mut running_by_parent: FxHashMap<&str, usize> =
        FxHashMap::with_capacity_and_hasher(s.running.len(), Default::default());
    let mut busy_ids: FxHashSet<&str> =
        FxHashSet::with_capacity_and_hasher(s.running.len().saturating_mul(2).saturating_add(4), Default::default());
    for rid in &s.running {
        busy_ids.insert(rid.as_str());
        busy_ids.insert(s.root_of(rid));
        if let Some(p) = s.session_untracked(rid).and_then(|i| i.parent.as_deref()) {
            *running_by_parent.entry(p).or_default() += 1;
        }
    }
    for (iid, inbox) in &s.inboxes {
        if !inbox.items.is_empty() || inbox.compaction.is_some() {
            busy_ids.insert(iid.as_str());
            busy_ids.insert(s.root_of(iid));
        }
    }
    for p in &s.pending {
        if matches!(p, Pending::Permission { .. }) {
            let ps = p.session();
            busy_ids.insert(ps);
            busy_ids.insert(s.root_of(ps));
        }
    }

    let show_subagents = s.settings.new_navigation.subagents;
    let mut requests_by_id: FxHashMap<&str, (bool, bool)> = FxHashMap::default();
    if !s.requests.is_empty() {
        let sent = s.kernel.slots.get(&crate::permission::PERMISSION_SENT);
        for (session, req_id) in &s.requests {
            let (form, required) = match s.pending.iter().find(|p| p.id() == req_id) {
                Some(Pending::Form { .. }) => (true, false),
                Some(Pending::Permission { required, .. }) => (false, *required),
                None => (!req_id.starts_with("per"), false),
            };
            if !form && (sent.busy(req_id) || (s.auto_accepts(session) && !required)) {
                continue;
            }
            let target = if show_subagents
                && s.session_untracked(session).is_some_and(|i| !crate::view::is_automation(&i.title))
            {
                session.as_str()
            } else {
                s.root_of(session)
            };
            let slot = requests_by_id.entry(target).or_insert((false, false));
            if form {
                slot.1 = true;
            } else {
                slot.0 = true;
            }
        }
    }

    let open_here_id = match &*s.route {
        Route::Session { server, id } if *server == here => Some(id.as_str()),
        _ => None,
    };
    let current_root_id = open_here_id.map(|id| s.root_of(id));
    let projects_stamp: ProjectStamp = (
        (rune::Tracked::id(&s.projects), rune::Tracked::version(&s.projects)),
        (
            s.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
            s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
        ),
        opencode_kit::model::project_sandboxes_version(),
    );

    let nav_state = super::state(s);
    let mut cache = nav_state.session_cache.borrow_mut();
    if cache.server.as_ref() != Some(&here) {
        cache.server = Some(here.clone());
        cache.projects = None;
        cache.by_id.clear();
        cache.last_branch_sync = None;
    }
    let projects_fresh = cache.projects_stamp == projects_stamp;
    let projects: Rc<[NavProject]> = match &cache.projects {
        Some(p) if projects_fresh => Rc::clone(p),
        _ => {
            let built: Rc<[NavProject]> = s
                .projects
                .iter()
                .map(|p| NavProject {
                    server: here.clone(),
                    id: Box::from(p.id.as_str()),
                    name: Box::from(p.name.as_str()),
                })
                .collect::<Vec<_>>()
                .into();
            cache.projects = Some(Rc::clone(&built));
            built
        }
    };
    let mut proj_by_id: Option<FxHashMap<&str, &Project>> = None;
    let mut dir_cache: FxHashMap<(&str, &str), Option<&Project>> = FxHashMap::default();

    // Chain the separately loaded archived roots (`inbox_archived()`) so New Navigation's
    // "Show archived" section stays populated with `archived=false` on `SESSION_INDEX_PATH`.
    let raw_sessions = rune::Tracked::untracked(&s.sessions);
    let archived_extra = s.inbox_archived().iter().filter(|a| s.session_untracked(&a.id).is_none());
    let mut sessions: Vec<Rc<NavSession>> = Vec::with_capacity(raw_sessions.len() + s.inbox_archived().len());
    let mut tabs_by_id: FxHashMap<&str, _> = FxHashMap::with_capacity_and_hasher(s.tabs.len(), Default::default());
    for tab in s.tabs.iter() {
        if !tab.is_draft() && tab.server == here {
            tabs_by_id.entry(tab.id.as_str()).or_insert(tab);
        }
    }

    for (info, in_sessions) in raw_sessions.iter().map(|i| (i, true)).chain(archived_extra.map(|a| (a, false))) {
        if crate::view::is_automation(&info.title) {
            continue;
        }
        let (has_perm, has_form) = requests_by_id.get(info.id.as_str()).copied().unwrap_or((false, false));
        let st = if has_perm {
            Status::Approval
        } else if has_form {
            Status::Question
        } else if let Some(&tab) = tabs_by_id.get(info.id.as_str()) {
            let muted = crate::session_menu::preferences::muted(&here, &info.id);
            match s.tab_status_of(tab) {
                Some(TabStatus::Attention) => Status::Approval,
                Some(TabStatus::Busy) => Status::Working,
                Some(TabStatus::Failed) if !muted => Status::Failed,
                Some(TabStatus::Unread) if !muted => Status::Unread,
                _ => Status::Idle,
            }
        } else if busy_ids.contains(info.id.as_str()) {
            Status::Working
        } else if open_here_id == Some(info.id.as_str()) && !crate::session_menu::unread::manual(s, &here, &info.id) {
            Status::Idle
        } else if in_sessions
            && !info.is_archived()
            && info.parent.is_none()
            && (info.unread() || crate::session_menu::unread::manual(s, &here, &info.id))
        {
            if crate::session_menu::preferences::muted(&here, &info.id) {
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
        let activity = s.recent_page.time(info);
        let archived = info.is_archived();
        let hidden = crate::session_menu::preferences::hidden(&here, &info.id);
        let hidden_at = crate::session_menu::preferences::hidden_at(&here, &info.id);
        let running_children = running_by_parent.get(info.id.as_str()).copied().unwrap_or(0);
        let branch: Option<Box<str>> = s.sidebar_inbox.branches.get(&here, &info.directory).map(Box::from);
        let detached = branch.is_none() && s.sidebar_inbox.branches.is_detached(&here, &info.directory);

        if let Some(c) = cache.by_id.get_mut(info.id.as_str())
            && c.projects_stamp == projects_stamp
            && &*c.raw_project == info.project.as_str()
            && &*c.raw_dir == info.directory.as_str()
        {
            // A closed project's sessions stay out of the list until used again, except the one on screen (`opencode#69108`).
            if c.nav.project_id.as_deref().is_some_and(|pid| s.is_project_closed(pid))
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
                key: c.nav.key.clone(),
                uid: c.nav.uid.clone(),
                vkey: c.nav.vkey.clone(),
                server: here.clone(),
                id: c.nav.id.clone(),
                parent_id: info.parent.clone(),
                title: info.title.clone(),
                directory: Box::from(info.directory.as_str()),
                project_id: c.nav.project_id.clone(),
                project_name: c.nav.project_name.clone(),
                branch,
                detached,
                worktree: c.nav.worktree.clone(),
                running_children,
                status: st,
                request_since,
                run_since,
                activity,
                archived,
                hidden,
                hidden_at,
            });
            c.nav = Rc::clone(&updated);
            sessions.push(updated);
            continue;
        }

        let by_id = proj_by_id.get_or_insert_with(|| s.projects.iter().map(|p| (p.id.as_str(), p)).collect());
        let project = resolve_project(s, info, by_id, &mut dir_cache);
        let project_id: Option<Box<str>> = project
            .map(|p| Box::from(p.id.as_str()))
            .or_else(|| (!info.project.is_empty() && info.project != "global").then(|| Box::from(info.project.as_str())));
        if project_id.as_deref().is_some_and(|pid| s.is_project_closed(pid))
            && current_root_id != Some(info.id.as_str())
        {
            continue;
        }
        let project_name: Box<str> = project
            .map(|p| Box::from(p.name.as_str()))
            .unwrap_or_else(|| Box::from(path::basename(&info.directory)));
        let worktree: Option<Box<str>> = project
            .filter(|p| !path::same(path::trim(&p.directory), path::trim(&info.directory)))
            .map(|_| Box::from(info.directory.as_str()));
        let key = nav_key(&here, &info.id).into_boxed_str();
        let uid = crate::tabs::session_uid(&here, &info.id).into_boxed_str();
        let vkey = format!("nav-vrow-{uid}").into_boxed_str();
        let nav = Rc::new(NavSession {
            key,
            uid,
            vkey,
            server: here.clone(),
            id: info.id.to_string(),
            parent_id: info.parent.clone(),
            title: info.title.clone(),
            directory: Box::from(info.directory.as_str()),
            project_id,
            project_name,
            branch,
            detached,
            worktree,
            running_children,
            status: st,
            request_since,
            run_since,
            activity,
            archived,
            hidden,
            hidden_at,
        });
        cache.by_id.insert(
            Box::from(info.id.as_str()),
            CachedSession {
                projects_stamp,
                raw_project: Box::from(info.project.as_str()),
                raw_dir: Box::from(info.directory.as_str()),
                nav: Rc::clone(&nav),
            },
        );
        sessions.push(nav);
    }

    cache.projects_stamp = projects_stamp;
    if cache.by_id.len() > sessions.len().saturating_mul(2).max(64) {
        let live: FxHashSet<&str> = sessions.iter().map(|n| n.id.as_str()).collect();
        cache.by_id.retain(|id, _| live.contains(&**id));
    }
    drop(cache);

    let drafts: Vec<NavDraft> = crate::view::inbox::draft_ids(s)
        .into_iter()
        .filter_map(|id| {
            let t = s.tabs.iter().find(|t| t.is_draft() && t.id == id)?;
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
            PinItem::Session(r) => pin_keys.push(nav_key(&r.server, &r.session_id)),
            PinItem::Group(g) => {
                for r in &g.sessions {
                    pin_keys.push(nav_key(&r.server, &r.session_id));
                }
            }
        }
    }

    let selected = if s.settings_open() {
        None
    } else {
        match &*s.route {
            Route::Session { server, id } => {
                let target = if show_subagents
                    && !s.session_untracked(id).is_some_and(|i| crate::view::is_automation(&i.title))
                {
                    id.as_str()
                } else {
                    s.root_of(id)
                };
                Some(nav_key(server, target))
            }
            Route::Draft(id) => Some(format!("draft:{id}")),
            Route::Home | Route::Automations => None,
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
        expanded_subagents: nav_state.expanded_subagents.clone(),
    }
}

/// Directories of rendered New navigation session rows that need git branches loaded when the
/// active row layout displays `RowItem::Branch` (`packages/app/src/shell/navigation/sidebar.tsx`,
/// `opencode#69105`).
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
    let (_, view) = super::cached_view(s);
    let server = crate::servers::runtime::active(s);
    let branches = rune::Tracked::untracked(&s.sidebar_inbox.branches);
    let branches_id = (rune::Tracked::id(&s.sidebar_inbox.branches), branches.version().0);
    let source = rune::Tracked::untracked(&s.source);
    let live = matches!(source, crate::Source::Live { .. });
    let nav_state = s.kernel.slots.untracked(&super::NEW_NAV);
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
            super::view_model::Row::Session(sr) => Some(sr.session.directory.to_string()),
            super::view_model::Row::Draft(_) => None,
        })
        .collect()
}
