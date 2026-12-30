//! Reconciling client-side `usedProjectIDs` against migrated V1 `server.projects` worktrees,
//! `closedProjectIDs`, and live server projects/sessions (`opencode#66565`).

use std::cmp::Reverse;
use std::collections::HashSet;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::path;
use opencode_servers::home::same_directory_key;

use rune::Tracked;

use crate::{
    ProjectsHost, is_global_sentinel, load_closed_projects, load_persisted_used_projects, project_at,
    project_for_session, save_closed_projects, save_used_projects,
};

/// Saved client-side project membership read from `opencode.global.dat / server` for one server
/// scope (`usedProjectIDs` and migrated V1 `projects[scope][].worktree`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedProjects {
    /// Persisted `server.usedProjectIDs[scope]`: `None` when absent or unreadable (fresh profile
    /// or unmigrated V1 store), `Some(vec![])` when explicitly saved empty.
    pub used_ids: Option<Vec<String>>,
    /// Migrated V1 `server.projects[scope][].worktree` paths (preserved by
    /// `opencode_storage::native::seed::server::scrub_server_json`).
    pub legacy_worktrees: Vec<String>,
}

/// How [`init_used_projects`] seeds and optionally persists `project_state.used`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectSeed {
    /// Fixture / offline preview mode (never persists).
    Fixture,
    /// Cached startup list (`rune.launch.list`) shown before the live server answers:
    /// reconciles in memory without writing to `opencode.global.dat`.
    Cached(SavedProjects),
    /// Authoritative live server inventory (`apply_first` / live boot): reconciles and persists
    /// healed `usedProjectIDs` for concrete `LegacyWorktrees` matches when persistence is enabled.
    Live(SavedProjects),
}

/// Explicit source chosen when reconciling saved client-side project membership against the
/// server's live project and session inventory (`opencode#66565`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeedSource {
    /// Fixture mode: seed from open tabs, loaded sessions, or all fixture projects.
    Fixture,
    /// Persisted `usedProjectIDs` resolved cleanly (or was explicitly empty / only closed,
    /// or server projects are not yet loaded).
    Persisted,
    /// Migrated V1 `server.projects[scope][].worktree` entries matched live server projects.
    LegacyWorktrees,
    /// Non-empty persisted `usedProjectIDs` or legacy `server.projects` matched zero live server
    /// projects (e.g. stale V1 SHA-1 IDs after V1->V2 upgrade): recovered in memory from open tabs
    /// and loaded sessions (excluding `closedProjectIDs`), retaining unresolved persisted IDs
    /// without overwriting saved storage on boot.
    StaleFallback,
    /// Genuinely fresh profile with no persisted `usedProjectIDs` and no legacy worktrees:
    /// Home starts empty (`opencode#13626`, `opencode#60570`).
    FreshEmpty,
}

impl SeedSource {
    /// Whether reconciling from this source should persist `usedProjectIDs` on authoritative live
    /// boot. Only concrete `LegacyWorktrees` matches persist automatically; `StaleFallback` stays
    /// in memory only so an incomplete first `/api/project` or a deleted/re-rooted project does
    /// not permanently overwrite the user's saved list with every project that has a session.
    fn should_persist(self) -> bool {
        matches!(self, Self::LegacyWorktrees)
    }
}

struct Reconciled {
    source: SeedSource,
    used: Vec<String>,
}

struct ClosedIndex<'a> {
    ids: HashSet<&'a str>,
    dirs: HashSet<String>,
}

impl<'a> ClosedIndex<'a> {
    fn build(host: &dyn ProjectsHost, closed: &'a [String]) -> Self {
        let ids: HashSet<&'a str> = closed.iter().map(String::as_str).filter(|id| !id.is_empty()).collect();
        let dirs: HashSet<String> = host
            .projects()
            .iter()
            .filter(|p| ids.contains(p.id.as_str()))
            .map(|p| same_directory_key(&p.directory))
            .collect();
        Self { ids, dirs }
    }

    fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    fn contains_project(&self, project: &Project) -> bool {
        self.ids.contains(project.id.as_str()) || self.dirs.contains(&same_directory_key(&project.directory))
    }

    fn contains_id(&self, host: &dyn ProjectsHost, id: &str) -> bool {
        self.ids.contains(id) || host.project(id).is_some_and(|p| self.contains_project(p))
    }
}

struct LegacyMatches {
    unclosed: Vec<String>,
    any_closed: bool,
}

fn push_unique(seen: &mut HashSet<String>, out: &mut Vec<String>, ids: impl IntoIterator<Item = String>) {
    for id in ids {
        if !id.is_empty() && seen.insert(id.clone()) {
            out.push(id);
        }
    }
}

fn project_for_worktree<'a>(host: &'a dyn ProjectsHost, worktree: &str) -> Option<&'a Project> {
    let trimmed = path::trim(worktree.trim());
    if trimmed.is_empty() || path::is_scratch(trimmed) {
        return None;
    }
    let key = same_directory_key(trimmed);
    host.projects()
        .iter()
        .find(|p| !is_global_sentinel(p) && same_directory_key(&p.directory) == key)
        .or_else(|| {
            host.projects().iter().find(|p| {
                !is_global_sentinel(p)
                    && (host.has_worktree_at(p, trimmed)
                        || opencode_kit::project::project_sandboxes(&p.id)
                            .iter()
                            .any(|d| same_directory_key(d) == key))
            })
        })
}

fn match_legacy_worktrees(host: &dyn ProjectsHost, worktrees: &[String], closed: &ClosedIndex<'_>) -> LegacyMatches {
    let mut seen = HashSet::new();
    let mut unclosed = Vec::new();
    let mut any_closed = false;
    for worktree in worktrees {
        let Some(project) = project_for_worktree(host, worktree) else {
            continue;
        };
        if closed.contains_project(project) {
            any_closed = true;
            continue;
        }
        if seen.insert(project.id.clone()) {
            unclosed.push(project.id.clone());
        }
    }
    LegacyMatches { unclosed, any_closed }
}

fn recover_from_tabs_and_sessions(
    host: &dyn ProjectsHost,
    closed: &ClosedIndex<'_>,
    fallback_all: bool,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut used = Vec::new();
    let active = host.active_server();
    let tab_ids = host.tabs().into_iter().filter(|t| t.server == active).filter_map(|t| {
        host.session(&t.id)
            .and_then(|s| project_for_session(host, s))
            .or_else(|| project_at(host, &t.directory))
            .filter(|p| !is_global_sentinel(p) && !closed.contains_project(p))
            .map(|p| p.id.clone())
    });
    push_unique(&mut seen, &mut used, tab_ids);
    let mut sessions: Vec<&SessionInfo> = host.sessions().iter().collect();
    sessions.sort_by_key(|s| Reverse(host.session_active_ms(s)));
    let session_ids = sessions.into_iter().filter_map(|s| {
        project_for_session(host, s)
            .filter(|p| !is_global_sentinel(p) && !closed.contains_project(p))
            .map(|p| p.id.clone())
    });
    push_unique(&mut seen, &mut used, session_ids);
    if fallback_all && used.is_empty() {
        push_unique(
            &mut seen,
            &mut used,
            host.projects()
                .iter()
                .filter(|p| !is_global_sentinel(p) && !closed.contains_project(p))
                .map(|p| p.id.clone()),
        );
    }
    used
}

fn reconcile(host: &dyn ProjectsHost, seed: &ProjectSeed, closed: &ClosedIndex<'_>) -> Reconciled {
    let saved = match seed {
        ProjectSeed::Fixture => {
            return Reconciled {
                source: SeedSource::Fixture,
                used: recover_from_tabs_and_sessions(host, closed, true),
            };
        }
        ProjectSeed::Cached(saved) | ProjectSeed::Live(saved) => saved,
    };

    let mut persisted_seen = HashSet::new();
    let mut persisted_unclosed = Vec::new();
    let mut persisted_non_empty = false;
    let mut persisted_live_dirs = HashSet::new();
    let mut persisted_live_count = 0usize;
    let mut persisted_stale_count = 0usize;

    if let Some(ids) = saved.used_ids.as_ref() {
        for id in ids {
            if id.is_empty() {
                continue;
            }
            persisted_non_empty = true;
            if closed.contains_id(host, id) {
                continue;
            }
            if persisted_seen.insert(id.clone()) {
                if let Some(project) = host.project(id) {
                    if is_global_sentinel(project) {
                        continue;
                    }
                    persisted_live_count += 1;
                    persisted_live_dirs.insert(same_directory_key(&project.directory));
                } else {
                    persisted_stale_count += 1;
                }
                persisted_unclosed.push(id.clone());
            }
        }
    }

    // Without loaded server projects we cannot tell whether persisted IDs are stale or match
    // legacy worktrees; preserve whatever `usedProjectIDs` had without writing back.
    if host.projects().is_empty() {
        return Reconciled {
            source: if saved.used_ids.is_some() { SeedSource::Persisted } else { SeedSource::FreshEmpty },
            used: persisted_unclosed,
        };
    }

    let has_legacy = !saved.legacy_worktrees.is_empty();
    let legacy = match_legacy_worktrees(host, &saved.legacy_worktrees, closed);

    // 1. At least one persisted project ID resolved to a live server project.
    if persisted_live_count > 0 {
        let mut used = persisted_unclosed;
        let mut added_legacy = false;
        for id in legacy.unclosed {
            let dir_key = host.project(&id).map(|p| same_directory_key(&p.directory));
            let dir_covered = dir_key.as_ref().is_some_and(|k| persisted_live_dirs.contains(k));
            if !dir_covered && persisted_seen.insert(id.clone()) {
                if let Some(k) = dir_key {
                    persisted_live_dirs.insert(k);
                }
                used.push(id);
                added_legacy = true;
            }
        }
        return Reconciled {
            source: if added_legacy { SeedSource::LegacyWorktrees } else { SeedSource::Persisted },
            used,
        };
    }

    // 2. Zero live matches from `usedProjectIDs`, but migrated V1 `server.projects` matched live
    //    unclosed server projects.
    if !legacy.unclosed.is_empty() {
        return Reconciled {
            source: SeedSource::LegacyWorktrees,
            used: legacy.unclosed,
        };
    }

    // 3. Every legacy worktree matched an explicitly closed project: keep them hidden.
    if legacy.any_closed {
        return Reconciled { source: SeedSource::Persisted, used: persisted_unclosed };
    }

    // 4. Non-empty persisted `usedProjectIDs` had stale/unmatched IDs, or legacy `server.projects`
    //    existed without explicit closed history: recover in memory from projects that own open
    //    tabs or loaded sessions (excluding `closedProjectIDs`), keeping unresolved persisted IDs
    //    first so a later boot or full `/api/project` list (even after a touch/hide save) still
    //    matches them.
    let needs_stale_recovery = persisted_stale_count > 0
        || (has_legacy && !persisted_non_empty && (saved.used_ids.is_none() || closed.is_empty()));
    if needs_stale_recovery {
        let recovered = recover_from_tabs_and_sessions(host, closed, false);
        if !recovered.is_empty() {
            push_unique(&mut persisted_seen, &mut persisted_unclosed, recovered);
            return Reconciled { source: SeedSource::StaleFallback, used: persisted_unclosed };
        }
    }

    // 5. Genuinely fresh profile (no `usedProjectIDs`, no legacy worktrees) or explicitly empty.
    Reconciled {
        source: if saved.used_ids.is_some() { SeedSource::Persisted } else { SeedSource::FreshEmpty },
        used: persisted_unclosed,
    }
}

/// Seeds `project_state.used` and `project_state.closed` from saved state, reconciling migrated
/// V1 `server.projects` worktrees and stale `usedProjectIDs` against live server data.
pub fn init_used_projects(host: &mut dyn ProjectsHost, seed: ProjectSeed) {
    let closed = host.live_server().map(|s| load_closed_projects(host, &s.base)).unwrap_or_default();
    let should_persist_live = matches!(seed, ProjectSeed::Live(_));
    let reconciled = {
        let h: &dyn ProjectsHost = host;
        let closed_index = ClosedIndex::build(h, &closed);
        reconcile(h, &seed, &closed_index)
    };
    {
        let st = host.project_state_mut();
        *st.used = reconciled.used;
        *st.closed = closed;
    }
    if should_persist_live && reconciled.source.should_persist() {
        save_used_projects(host);
    }
}

/// Whether `project_state.closed` holds any project ID absent from the loaded live project list.
pub fn has_unresolved_closed_projects(host: &dyn ProjectsHost) -> bool {
    if host.projects().is_empty() {
        return false;
    }
    let closed = Tracked::untracked(&host.project_state().closed);
    closed.iter().any(|id| !id.is_empty() && id != "global" && host.project(id).is_none())
}

/// Carries client-side closed state forward when the server adopts legacy project IDs into
/// `new_id` (`worktree.resolved`, `opencode#77253`). Leaves `new_id` open if it is already in
/// `used`, dropping only the superseded IDs.
pub fn adopt_closed_project_ids(host: &mut dyn ProjectsHost, new_id: &str, old_ids: &[&str]) -> bool {
    if new_id.is_empty() || new_id == "global" {
        return false;
    }
    let is_old = |id: &str| !id.is_empty() && id != "global" && id != new_id && old_ids.contains(&id);
    let (matched, already_used) = {
        let st = host.project_state();
        let closed = Tracked::untracked(&st.closed);
        if closed.is_empty() {
            return false;
        }
        let matched = closed.iter().any(|c| is_old(c));
        let already_used = Tracked::untracked(&st.used).iter().any(|u| u == new_id);
        (matched, already_used)
    };
    if !matched {
        return false;
    }
    {
        let st = host.project_state_mut();
        st.closed.retain(|c| !is_old(c));
        if !already_used && !st.closed.iter().any(|c| c == new_id) {
            st.closed.push(new_id.to_owned());
        }
    }
    save_closed_projects(host);
    true
}

/// Remaps unresolved `closedProjectIDs` (such as legacy Git project IDs archived after server ID
/// normalization, `opencode#77253`) onto live projects sharing the same normalized directory in
/// `prior`. Leaves replacement IDs already persisted in `usedProjectIDs` open and writes only
/// `closedProjectIDs`.
pub fn migrate_closed_projects_by_dir(host: &mut dyn ProjectsHost, prior: &[(String, String)]) -> bool {
    if prior.is_empty() || !has_unresolved_closed_projects(host) {
        return false;
    }
    let persisted_used: HashSet<String> = if host.persists() {
        host.live_server()
            .map(|s| load_persisted_used_projects(host, &s.base))
            .unwrap_or_default()
    } else {
        Tracked::untracked(&host.project_state().used).iter().cloned().collect()
    };
    let (drop_old, add_new) = {
        let h: &dyn ProjectsHost = host;
        let closed = Tracked::untracked(&h.project_state().closed);
        let mut drop_old = HashSet::new();
        let mut add_new = Vec::new();
        let mut add_seen = HashSet::new();
        for cid in closed {
            if cid.is_empty() || cid == "global" || h.project(cid).is_some() {
                continue;
            }
            let Some((_, old_dir)) = prior.iter().find(|(id, _)| id == cid) else {
                continue;
            };
            let dir_key = same_directory_key(old_dir);
            if dir_key.is_empty() {
                continue;
            }
            let mut replaced = false;
            for p in h.projects() {
                if p.id.is_empty() || p.id == "global" || same_directory_key(&p.directory) != dir_key {
                    continue;
                }
                replaced = true;
                if !persisted_used.contains(&p.id) && add_seen.insert(p.id.clone()) {
                    add_new.push(p.id.clone());
                }
            }
            if replaced {
                drop_old.insert(cid.clone());
            }
        }
        (drop_old, add_new)
    };
    if drop_old.is_empty() && add_new.is_empty() {
        return false;
    }
    {
        let st = host.project_state_mut();
        st.closed.retain(|c| !drop_old.contains(c));
        for id in &add_new {
            if !st.closed.iter().any(|c| c == id) {
                st.closed.push(id.clone());
            }
        }
        if !add_new.is_empty()
            && Tracked::untracked(&st.used).iter().any(|u| add_new.iter().any(|a| a == u))
        {
            st.used.retain(|u| !add_new.iter().any(|a| a == u));
        }
    }
    save_closed_projects(host);
    true
}
