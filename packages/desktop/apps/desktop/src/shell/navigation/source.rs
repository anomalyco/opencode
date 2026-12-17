//! Live `App` source collector and per-window `NavSession` memo cache for New navigation
//! (`packages/app/src/shell/navigation/source.ts`, `opencode#67793`).

mod activity;
mod branches;
mod collect;
mod servers;

use std::collections::HashMap;
#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
use std::rc::Rc;

use opencode_kit::model::{InternedDir, OptInternedStr, SessionInfo, SharedStr};
use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

pub(crate) use activity::session_activity;
pub(crate) use branches::branch_dirs;
#[allow(unused_imports)]
pub(crate) use servers::{eligible_server_count, server_eligible};

use super::groups::{GroupsDoc, nav_key};
use super::view_model::{NavDraft, NavProject, NavSession, SharedSlice, SubagentView, ViewInput};
use crate::tabs::pins::{self, PinItem};
use crate::{App, Route};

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
    /// Enabled/subagents switch state; changing either invalidates cached NavSession rows.
    mode: (bool, bool),
    projects: Option<Rc<[NavProject]>>,
    by_id: FxHashMap<SharedStr, CachedSession>,
}

#[derive(Default)]
pub(crate) struct SessionCache {
    servers: FxHashMap<ServerKey, ServerSessionCache>,
    all_projects_key: Vec<(ServerKey, ProjectStamp)>,
    all_projects: Option<Rc<[NavProject]>>,
    groups_ver: (u64, u64),
    groups_doc: Option<Rc<GroupsDoc>>,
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
        if let Some(doc) = &self.groups_doc {
            total = total.saturating_add(super::groups_doc_rc_bytes(doc, seen_bytes));
        }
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

fn resolve_selected_with(
    s: &App,
    here: &ServerKey,
    show_subagents: bool,
    server_included: &dyn Fn(&ServerKey) -> bool,
) -> Option<String> {
    if s.settings_open() {
        return None;
    }
    match rune::Tracked::untracked(&s.route) {
        Route::Session { server, id } if server_included(server) => {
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
                .is_none_or(|t| server_included(&t.server)) =>
        {
            Some(format!("draft:{id}"))
        }
        Route::Session { .. } | Route::Draft(_) | Route::Landing | Route::Home | Route::Automations => None,
    }
}

/// Resolves only `ViewInput.selected` for the pure-selection fast path in `cached_view`.
pub(super) fn resolve_selected(s: &App) -> Option<String> {
    let here = crate::servers::runtime::active(s);
    let eligibility = servers::Eligibility::new(s);
    let server_included = |key: &ServerKey| eligibility.includes(key);
    let show_subagents = rune::Tracked::untracked(&s.settings).new_navigation.effective_subagents();
    resolve_selected_with(s, here, show_subagents, &server_included)
}

/// Builds a [`ViewInput`] from live [`App`] state across the active server and every visible,
/// non-signed-out parked server, reusing unchanged `Rc<NavSession>` entries from the window's
/// `NEW_NAV` cache so sidebar rebuilds on 1,500+ sessions avoid cloning unchanged strings or
/// re-running O(|sessions| * |tabs|) status scans.
pub fn collect_input(s: &App) -> ViewInput {
    let here = crate::servers::runtime::active(s).clone();
    let eligibility = servers::Eligibility::new(s);
    let server_included = |key: &ServerKey| eligibility.includes(key);
    // Deduplicate saved/registry server keys and exclude signed-out, hidden, or disabled servers
    // consistently across `ViewInput.servers`, collected sessions/projects, drafts, and pins.
    let (servers, ordered_keys) = eligibility.servers_and_keys(s);

    let nav_settings = &s.settings.new_navigation;
    let enabled = nav_settings.enabled;
    let show_subagents = nav_settings.effective_subagents();
    let sandboxes_ver = opencode_kit::model::project_sandboxes_version();
    let inbox_state = s.sidebar_inbox.state_untracked();
    let archives = &inbox_state.archives;
    let asked = &inbox_state.asked;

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
                (rune::Tracked::id(&s.projects), rune::Tracked::version(&s.projects)),
                (
                    s.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
                    s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
                ),
                sandboxes_ver,
            );
            let snap = collect::ServerSnapshot {
                server: &here, projects: rune::Tracked::untracked(&s.projects),
                sessions: rune::Tracked::untracked(&s.sessions), archived_extra,
                recent_page: rune::Tracked::untracked(&s.recent_page),
                running: rune::Tracked::untracked(&s.running), requests: rune::Tracked::untracked(&s.requests),
                pending: rune::Tracked::untracked(&s.pending), inboxes: rune::Tracked::untracked(&s.inboxes),
                closed: rune::Tracked::untracked(&s.project_state.closed),
                branches: rune::Tracked::untracked(&s.sidebar_inbox.branches),
                new_worktree: s.kernel.slots.untracked(&crate::new_worktree::NEW_WORKTREE),
                asked, enabled, projects_stamp, is_active: true,
            };
            let sc = cache.servers.entry(here.clone()).or_default();
            collect::collect_server(s, &snap, show_subagents, sc, &mut sessions);
            visited.insert(here.clone());
            next_projects_key.push((here.clone(), projects_stamp));
            continue;
        }
        let collected = s.checkout.with_parked_nav(key, |link, closed, branches, new_worktree, nw_ver| {
            link.with_nav_data(|projects, raw_sessions, recent_page, running, requests, pending, inboxes, projects_ver| {
                let projects_stamp: ProjectStamp = (projects_ver, nw_ver, sandboxes_ver);
                let snap = collect::ServerSnapshot {
                    server: key, projects, sessions: raw_sessions, archived_extra, recent_page,
                    running, requests, pending, inboxes, closed, branches, new_worktree,
                    asked, enabled, projects_stamp, is_active: false,
                };
                let sc = cache.servers.entry(key.clone()).or_default();
                opencode_kit::project::with_project_scope(key.as_str(), || {
                    collect::collect_server(s, &snap, show_subagents, sc, &mut sessions);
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
    let groups: Rc<GroupsDoc> = match &cache.groups_doc {
        Some(doc) if cache.groups_ver == new_nav_ver => Rc::clone(doc),
        Some(doc) if **doc == nav_state.groups.doc => {
            let reused = Rc::clone(doc);
            cache.groups_ver = new_nav_ver;
            reused
        }
        _ => {
            let built = Rc::new(nav_state.groups.doc.clone());
            cache.groups_ver = new_nav_ver;
            cache.groups_doc = Some(Rc::clone(&built));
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

    let drafts: Vec<NavDraft> = super::drafts::draft_ids(s)
        .into_iter()
        .filter_map(|id| {
            let t = s.tabs.iter().find(|t| t.is_draft() && t.id == id)?;
            if !server_included(&t.server) { return None; }
            // Single-line draft preview (`packages/app/src/shell/navigation/source.ts:146`).
            let preview = crate::tabs::draft_title(super::drafts::draft_text_untracked(s, &t.id));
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
            PinItem::Session(r) if server_included(&r.server) => pin_keys.push(nav_key(&r.server, &r.session_id)),
            PinItem::Group(g) => {
                for r in &g.sessions {
                    if server_included(&r.server) {
                        pin_keys.push(nav_key(&r.server, &r.session_id));
                    }
                }
            }
            PinItem::Session(_) => {}
        }
    }

    let selected = resolve_selected_with(s, &here, show_subagents, &server_included);

    ViewInput {
        sessions: SharedSlice::from(sessions),
        drafts: SharedSlice::from(drafts),
        pins: SharedSlice::from(pin_keys),
        groups,
        selected,
        now: s.now_minute_ms(),
        servers: SharedSlice::from(servers),
        projects,
        collapsed: nav_state.collapsed.share(),
        expanded: nav_state.expanded.share(),
        subagents,
    }
}
