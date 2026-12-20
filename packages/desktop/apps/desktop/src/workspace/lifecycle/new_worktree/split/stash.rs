//! Authoritative unloaded `NEW_WORKTREE` slot mutations (via minimal `SlotMutHost`), read-through
//! `&App` mirrors, and Home search / project-session load triggers for
//! `#[rune::split("workspace_tools")]` (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Writes go directly into `NEW_WORKTREE` via [`SlotMutHost`] so `NewWorktree::is_listed`,
//! `has_listed_worktree`, parked-server checkout swaps, and `soak.rs` pruning stay authoritative
//! without unsizing `App` into `dyn NewWorktreeHost` or replaying stale snapshots on chunk load.

#![deny(unsafe_code)]

use opencode_feature_workspace_tools::new_worktree::{
    self, DraftWorktree, NewWorktree, NewWorktreeHost,
};
use opencode_kit::client::Request;
use opencode_kit::model::Project;
use rune::{KeyEvent, Tracked, Tx};

use super::actions::request_cycle_location;
use super::lazy::{request_load_inner, restore_phase_if_idle};
use super::pending::{DraftMirror, ServerOrigin, WorktreesMirror, hash_str};
use super::super::{
    draft_worktree_setting, last_used_destination_for, nw, nw_mut, set_last_used_destination_for,
};
use super::{WORKSPACE_TOOLS_SPLIT, ready_module};
use crate::keymap::Bind;
use crate::servers::runtime::active;
use crate::surfaces::split::{LoadPhase, slot_failed_stale};
use crate::{App, Route};

/// Cooldown (seconds) before automatically retrying a transiently failed background fetch for the
/// same Home project-sessions scope.
pub(super) const PROJECT_SCOPE_RETRY_COOLDOWN: f64 = 15.0;

struct SlotMutHost<'a> {
    nw: &'a mut NewWorktree,
    draft_id: Option<&'a str>,
}

impl NewWorktreeHost for SlotMutHost<'_> {
    fn new_worktree(&self) -> &NewWorktree { self.nw }
    fn new_worktree_mut(&mut self) -> &mut NewWorktree { self.nw }
    fn draft_id(&self) -> Option<&str> { self.draft_id }
    fn draft_dir(&self) -> &str { "" }
    fn set_draft_dir(&mut self, _directory: String) {}
    fn draft_project(&self) -> Option<&Project> { None }
    fn projects(&self) -> &[Project] { &[] }
    fn project(&self, _id: &str) -> Option<&Project> { None }
    fn project_at(&self, _dir: &str) -> Option<&Project> { None }
    fn touch_project(&mut self, _id: &str) {}
    fn set_composer_focused(&mut self, _focused: bool) {}
    fn open_git_location(&mut self, _base: bool, _tx: &mut Tx) {}
    fn send_request(&self, _req: Request) {}
}

fn insert_new_worktree_draft(s: &mut App, server_origin: ServerOrigin, draft_id: String) {
    {
        let mut host = SlotMutHost { nw: nw_mut(s), draft_id: Some(&draft_id) };
        new_worktree::choose_new_worktree(&mut host, "", String::new());
    }
    let key = (server_origin.requested.clone(), draft_id);
    s.kernel
        .slots
        .get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT)
        .lazy
        .drafts_mirror
        .insert(key, DraftMirror { server_origin, base: None });
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
}

pub(in super::super) fn set_draft_base_unloaded(s: &mut App, base: Option<String>) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let server = s.checkout.active_untracked().clone();
    if ServerOrigin::capture_for(s, &server).is_none() {
        return;
    }
    {
        let mut host = SlotMutHost { nw: nw_mut(s), draft_id: Some(&draft_id) };
        new_worktree::set_draft_base(&mut host, base.clone());
    }
    let updated = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| {
        let Some(entry) = st.lazy.drafts_mirror.get_mut(&(server, draft_id)) else { return false };
        entry.base = base;
        true
    });
    if updated {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
}

pub(in super::super) fn forget_new_worktree_unloaded(s: &mut App) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let server = s.checkout.active_untracked().clone();
    {
        let mut host = SlotMutHost { nw: nw_mut(s), draft_id: Some(&draft_id) };
        new_worktree::forget_new_worktree(&mut host);
    }
    let removed = s
        .kernel
        .slots
        .try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT)
        .is_some_and(|st| st.lazy.drafts_mirror.remove(&(server, draft_id)).is_some());
    if removed {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
}

pub(in super::super) fn has_pending_draft(s: &App) -> bool {
    let Route::Draft(id) = &*s.route else { return false };
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    if st.lazy.drafts_mirror.is_empty() {
        return false;
    }
    let server = active(s);
    st.lazy
        .drafts_mirror
        .iter()
        .any(|((srv, did), d)| srv == server && did == id && d.server_origin.matches_active(s))
}

pub(in super::super) fn pending_draft_base(s: &App) -> Option<&str> {
    let Route::Draft(id) = &*s.route else { return None };
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    if st.lazy.drafts_mirror.is_empty() {
        return None;
    }
    let server = active(s);
    st.lazy
        .drafts_mirror
        .iter()
        .find(|((srv, did), d)| srv == server && did == id && d.server_origin.matches_active(s))
        .and_then(|(_, d)| d.base.as_deref())
}

pub(in super::super) fn worktrees_listed_unloaded(
    s: &mut App,
    project: String,
    directories: Vec<String>,
    managed: Vec<String>,
) {
    let active_key = s.checkout.active_untracked().clone();
    let mirror = ServerOrigin::capture_for(s, &active_key).map(|server_origin| {
        (
            project.clone(),
            WorktreesMirror { server_origin, directories: directories.clone(), managed: managed.clone() },
        )
    });
    {
        let mut host = SlotMutHost { nw: nw_mut(s), draft_id: None };
        new_worktree::worktrees_listed(&mut host, project, directories, managed);
    }
    s.session_search.invalidate();
    if let Some((pid, entry)) = mirror {
        s.kernel
            .slots
            .get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT)
            .lazy
            .worktrees_mirror
            .insert((active_key, pid), entry);
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
}

pub(in super::super) fn note_existing_worktree_unloaded(s: &mut App, project: &str, dir: String) {
    let active_key = s.checkout.active_untracked().clone();
    if ServerOrigin::capture_for(s, &active_key).is_none() {
        return;
    }
    let mut host = SlotMutHost { nw: nw_mut(s), draft_id: None };
    new_worktree::note_existing_worktree(&mut host, project, dir);
}

fn find_worktrees_mirror<'a>(s: &'a App, project: &str) -> Option<&'a WorktreesMirror> {
    if !nw(s).is_listed(project) {
        return None;
    }
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    if st.lazy.worktrees_mirror.is_empty() {
        return None;
    }
    let server = active(s);
    st.lazy
        .worktrees_mirror
        .iter()
        .find(|((srv, pid), w)| srv == server && pid == project && w.server_origin.matches_active(s))
        .map(|(_, w)| w)
}

pub(in super::super) fn stashed_managed_worktrees(s: &App, project: &str) -> Vec<String> {
    find_worktrees_mirror(s, project).map_or_else(Vec::new, |w| w.managed.clone())
}

pub(in super::super) fn stashed_worktree_at(s: &App, project: &str, dir: &str) -> Option<String> {
    let target = opencode_kit::path::trim(dir);
    find_worktrees_mirror(s, project).and_then(|w| {
        w.directories
            .iter()
            .find(|d| opencode_kit::path::same(opencode_kit::path::trim(d), target))
            .cloned()
    })
}

pub(in super::super) fn draft_git_unloaded(s: &App) -> bool {
    s.draft_project().is_some_and(|p| opencode_kit::model::project_git(&p.id))
        || s.sidebar_inbox.branches.get(active(s), s.draft_dir()).is_some()
}

pub(in super::super) fn note_destination_unloaded(s: &mut App, dir: &str, place: &str) {
    let Some(id) = s.project_at(dir).map(|p| p.id.clone()) else { return };
    if last_used_destination_for(s, &id) != Some(place) {
        set_last_used_destination_for(s, id, place);
    }
}

pub(in super::super) fn choose_new_worktree_unloaded(s: &mut App, project: &str, directory: String) {
    let active_key = s.checkout.active_untracked().clone();
    let Some(server_origin) = ServerOrigin::capture_for(s, &active_key) else { return };
    s.set_draft_dir(directory);
    crate::view::draft_location::mark_used(s);
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => Some(id.clone()), _ => None };
    if let Some(draft_id) = draft_id {
        insert_new_worktree_draft(s, server_origin, draft_id);
        request_load_inner(s, false, false, None);
    }
    let dir = s.draft_dir().to_owned();
    note_destination_unloaded(s, &dir, "workspace");
    s.touch_project(project);
}

pub(in super::super) fn apply_default_destination_unloaded(s: &mut App) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let active_key = s.checkout.active_untracked().clone();
    let Some(server_origin) = ServerOrigin::capture_for(s, &active_key) else { return };
    let dir = s.draft_dir().to_owned();
    let Some(project_id) = s.project_at(&dir).map(|p| p.id.clone()) else { return };
    let new = match draft_worktree_setting(s) {
        DraftWorktree::New => true,
        DraftWorktree::Default => false,
        DraftWorktree::LastUsed => last_used_destination_for(s, &project_id) == Some("workspace"),
    };
    if new {
        insert_new_worktree_draft(s, server_origin, draft_id);
    }
}

pub(in super::super) fn project_worktrees_unloaded(s: &App, project: &str, root: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let trimmed_root = opencode_kit::path::trim(root);
    let mut push_unique = |dir: String| {
        let trimmed = opencode_kit::path::trim(&dir);
        if !opencode_kit::path::same(trimmed, trimmed_root)
            && !out.iter().any(|cur| opencode_kit::path::same(opencode_kit::path::trim(cur), trimmed))
        {
            out.push(dir);
        }
    };
    if let Some(mirror) = find_worktrees_mirror(s, project) {
        for dir in &mirror.directories {
            push_unique(dir.clone());
        }
    }
    for dir in opencode_kit::model::project_sandboxes(project) {
        push_unique(dir);
    }
    out
}

pub(in super::super) fn has_worktree_at_unloaded(s: &App, project: &Project, dir: &str) -> bool {
    let root = opencode_kit::path::trim(&project.directory);
    let dir = opencode_kit::path::trim(dir.trim());
    !opencode_kit::path::same(dir, root)
        && (nw(s).has_listed_worktree(&project.id, dir)
            || opencode_kit::project::project_has_sandbox(&project.id, dir))
}

pub(in super::super) fn draft_location_key_unloaded(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !matches!(*s.route, Route::Draft(_))
        || s.settings_open()
        || s.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).is_open()
        || s.draft_project().is_none_or(|p| !opencode_kit::model::project_git(&p.id))
    {
        return false;
    }
    let base = Bind::BranchChoose.matches_tx(ev, tx);
    if base || Bind::LocationSelect.matches_tx(ev, tx) {
        s.open_git_location(base, tx);
        return true;
    }
    if Bind::LocationCycle.matches_tx(ev, tx) {
        tx.instant();
        request_cycle_location(s, ev, tx);
        return true;
    }
    false
}

pub(crate) fn is_home_search_loading(s: &App) -> bool {
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    if st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry() {
        return true;
    }
    match (st.phase, slot_failed_stale(&st.slot)) {
        (LoadPhase::Idle, None) => true,
        (LoadPhase::Idle | LoadPhase::Failed { stale: false }, Some(false)) => {
            st.lazy.queued_home_hash.get().is_some()
        }
        _ => false,
    }
}

pub(crate) fn maybe_schedule_home_query(s: &App, query: &str) {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return;
    }
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    let h = hash_str(trimmed);
    let can_start = match (st.phase, slot_failed_stale(&st.slot)) {
        (LoadPhase::Idle, None) => st.slot.is_idle(),
        (LoadPhase::Idle | LoadPhase::Failed { stale: false }, Some(false)) => {
            st.lazy.last_home_hash != Some(h)
        }
        _ => false,
    };
    if can_start && st.lazy.queued_home_hash.get() != Some(h) {
        st.lazy.queued_home_hash.set(Some(h));
        s.later(Box::new(move |app: &mut App, tx: &mut Tx| {
            ensure_home_query_hash(app, h, Some(tx));
        }));
    }
}

pub(crate) fn ensure_home_query_loaded(s: &mut App, query: &str, tx: &mut Tx) {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return;
    }
    ensure_home_query_hash(s, hash_str(trimmed), Some(tx));
}

fn ensure_home_query_hash(s: &mut App, query_hash: u64, tx: Option<&mut Tx>) {
    if ready_module(s).is_some() {
        return;
    }
    let active_query = *Tracked::untracked(&s.route) == Route::Home
        && !Tracked::untracked(&s.search).text.trim().is_empty();
    let (should_request, touched) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        if st.lazy.queued_home_hash.get() == Some(query_hash) {
            st.lazy.queued_home_hash.set(None);
        }
        if !active_query {
            let had = st.lazy.pending_home_query;
            st.lazy.pending_home_query = false;
            if had {
                restore_phase_if_idle(st);
            }
            (false, had)
        } else {
            let slot_transient_fail = slot_failed_stale(&st.slot) == Some(false);
            match st.phase {
                LoadPhase::Idle if !slot_transient_fail || st.lazy.last_home_hash != Some(query_hash) => {
                    st.lazy.last_home_hash = Some(query_hash);
                    st.lazy.pending_home_query = true;
                    (true, false)
                }
                LoadPhase::Failed { stale: false } if st.lazy.last_home_hash != Some(query_hash) => {
                    st.lazy.last_home_hash = Some(query_hash);
                    st.lazy.pending_home_query = true;
                    (true, false)
                }
                LoadPhase::Requested { .. } => {
                    st.lazy.last_home_hash = Some(query_hash);
                    st.lazy.pending_home_query = true;
                    st.lazy.explicit_request = true;
                    (false, false)
                }
                LoadPhase::Idle | LoadPhase::Initialized | LoadPhase::Failed { .. } => (false, false),
            }
        }
    };
    if touched {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
    if should_request {
        request_load_inner(s, true, true, tx);
    }
}

fn scope_cooldown_ready(failed: Option<(u64, f64)>, hash: u64, now: f64) -> bool {
    match failed {
        None => true,
        Some((prev_h, failed_at)) => {
            prev_h != hash
                || !failed_at.is_finite()
                || !now.is_finite()
                || now - failed_at >= PROJECT_SCOPE_RETRY_COOLDOWN
        }
    }
}

pub(crate) fn ensure_project_sessions_loaded(s: &mut App, scope: &str, tx: &mut Tx) {
    if ready_module(s).is_some() {
        return;
    }
    let h = hash_str(scope);
    let now = tx.clock();
    let allow_retry = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        let slot_transient_fail = slot_failed_stale(&st.slot) == Some(false);
        match st.phase {
            LoadPhase::Idle if !slot_transient_fail => {
                st.lazy.pending_project_scope_hash = Some(h);
                false
            }
            LoadPhase::Idle | LoadPhase::Failed { stale: false }
                if scope_cooldown_ready(st.lazy.failed_project_scope, h, now) =>
            {
                st.lazy.pending_project_scope_hash = Some(h);
                st.lazy.failed_project_scope = None;
                true
            }
            LoadPhase::Requested { .. } => {
                st.lazy.pending_project_scope_hash = Some(h);
                return;
            }
            _ => return,
        }
    };
    request_load_inner(s, false, allow_retry, Some(tx));
}

pub(crate) fn clear_project_scope_failure(s: &mut App) {
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT) {
        st.lazy.pending_project_scope_hash = None;
        st.lazy.failed_project_scope = None;
    }
}

pub(crate) fn cancel_pending_home_search(s: &mut App) {
    let changed = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| {
        let had = st.lazy.pending_home_query
            || st.lazy.last_home_hash.is_some()
            || st.lazy.queued_home_hash.get().is_some();
        st.lazy.pending_home_query = false;
        st.lazy.last_home_hash = None;
        st.lazy.queued_home_hash.set(None);
        if had {
            restore_phase_if_idle(st);
        }
        had
    });
    if changed {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
}
