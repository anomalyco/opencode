//! Unloaded draft/worktree state stashes and Home search load triggers for
//! `#[rune::split("workspace_tools")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use opencode_feature_workspace_tools::new_worktree::DraftWorktree;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use rune::{KeyEvent, Tracked, Tx};

use super::lazy::{request_cycle_location, request_load_inner, restore_phase_if_idle};
use super::pending::{
    PendingDraft, PendingExisting, PendingWorktrees, ServerOrigin, hash_str, upsert_capped,
};
use super::super::{draft_worktree_setting, last_used_destination_for, nw, set_last_used_destination_for};
use super::{WORKSPACE_TOOLS_SPLIT, WorkspaceToolsSplit, ready_module};
use crate::keymap::Bind;
use crate::servers::runtime::active;
use crate::surfaces::split::LoadPhase;
use crate::{App, Route};

fn record_pending_draft(s: &mut App, draft_id: String, schedule_load: bool) {
    let server_origin = ServerOrigin::capture_active(s);
    if !server_origin.is_live_and_signed_in() {
        return;
    }
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        let item = PendingDraft { server_origin, draft_id, base: None };
        upsert_capped(&mut st.lazy.pending_drafts, item, |a, b| {
            a.draft_id == b.draft_id && a.server_origin.requested == b.server_origin.requested
        });
    }
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    if schedule_load {
        request_load_inner(s, false, false, None);
    }
}

pub(in super::super) fn set_pending_draft_base(s: &mut App, base: Option<String>) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let server = s.checkout.active_untracked().clone();
    let updated = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| {
        let Some(entry) = st
            .lazy
            .pending_drafts
            .iter_mut()
            .find(|d| d.draft_id == draft_id && d.server_origin.requested == server)
        else {
            return false;
        };
        entry.base = base;
        true
    });
    if updated {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
}

pub(in super::super) fn forget_pending_draft(s: &mut App) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let server = s.checkout.active_untracked().clone();
    let removed = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_TOOLS_SPLIT).is_some_and(|st| {
        let before = st.lazy.pending_drafts.len();
        st.lazy
            .pending_drafts
            .retain(|d| !(d.draft_id == draft_id && d.server_origin.requested == server));
        st.lazy.pending_drafts.len() != before
    });
    if removed {
        s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
    }
}

pub(in super::super) fn has_pending_draft(s: &App) -> bool {
    let Route::Draft(id) = &*s.route else { return false };
    let server = active(s);
    s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT).lazy.pending_drafts.iter().any(|d| {
        d.draft_id == *id
            && d.server_origin.requested == *server
            && d.server_origin.is_live_and_signed_in()
    })
}

pub(in super::super) fn pending_draft_base(s: &App) -> Option<&str> {
    let Route::Draft(id) = &*s.route else { return None };
    let server = active(s);
    s.kernel
        .slots
        .get(&WORKSPACE_TOOLS_SPLIT)
        .lazy
        .pending_drafts
        .iter()
        .find(|d| {
            d.draft_id == *id
                && d.server_origin.requested == *server
                && d.server_origin.is_live_and_signed_in()
        })
        .and_then(|d| d.base.as_deref())
}

pub(in super::super) fn stash_worktrees_listed(
    s: &mut App,
    project: String,
    directories: Vec<String>,
    managed: Vec<String>,
) {
    let server_origin = ServerOrigin::capture_active(s);
    if !server_origin.is_live_and_signed_in() {
        return;
    }
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        let item = PendingWorktrees { server_origin, project, directories, managed };
        upsert_capped(&mut st.lazy.pending_worktrees, item, |a, b| {
            a.project == b.project && a.server_origin.requested == b.server_origin.requested
        });
    }
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
}

fn find_stashed_worktrees<'a>(
    st: &'a WorkspaceToolsSplit,
    server: &ServerKey,
    project: &str,
) -> Option<&'a PendingWorktrees> {
    st.lazy.pending_worktrees.iter().find(|w| {
        w.project == project
            && w.server_origin.requested == *server
            && w.server_origin.is_live_and_signed_in()
    })
}

pub(in super::super) fn has_stashed_worktrees(s: &App, project: &str) -> bool {
    let server = active(s);
    s.kernel
        .slots
        .try_untracked(&WORKSPACE_TOOLS_SPLIT)
        .is_some_and(|st| find_stashed_worktrees(st, server, project).is_some())
}

fn stashed_worktree_dirs(s: &App, project: &str) -> Option<Vec<String>> {
    let server = active(s);
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    find_stashed_worktrees(st, server, project).map(|w| w.directories.clone())
}

pub(in super::super) fn stashed_managed_worktrees(s: &App, project: &str) -> Vec<String> {
    let server = active(s);
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    find_stashed_worktrees(st, server, project).map_or_else(Vec::new, |w| w.managed.clone())
}

pub(in super::super) fn stashed_worktree_at(s: &App, project: &str, dir: &str) -> Option<String> {
    let server = active(s);
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    let target = opencode_kit::path::trim(dir);
    find_stashed_worktrees(st, server, project).and_then(|w| {
        w.directories
            .iter()
            .find(|d| opencode_kit::path::same(opencode_kit::path::trim(d), target))
            .cloned()
    })
}

pub(in super::super) fn stash_existing_worktree(s: &mut App, project: &str, dir: String) {
    let server_origin = ServerOrigin::capture_active(s);
    if !server_origin.is_live_and_signed_in() {
        return;
    }
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        let item = PendingExisting { server_origin, project: project.to_owned(), dir };
        upsert_capped(&mut st.lazy.pending_existing, item, |a, b| {
            a.project == b.project && a.server_origin.requested == b.server_origin.requested
        });
    }
    s.kernel.slots.touch(&WORKSPACE_TOOLS_SPLIT);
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
    s.set_draft_dir(directory);
    crate::view::draft_location::mark_used(s);
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => Some(id.clone()), _ => None };
    if let Some(draft_id) = draft_id {
        record_pending_draft(s, draft_id, true);
    }
    let dir = s.draft_dir().to_owned();
    note_destination_unloaded(s, &dir, "workspace");
    s.touch_project(project);
}

pub(in super::super) fn apply_default_destination_unloaded(s: &mut App) {
    let draft_id = match Tracked::untracked(&s.route) { Route::Draft(id) => id.clone(), _ => return };
    let dir = s.draft_dir().to_owned();
    let Some(project_id) = s.project_at(&dir).map(|p| p.id.clone()) else { return };
    let new = match draft_worktree_setting(s) {
        DraftWorktree::New => true,
        DraftWorktree::Default => false,
        DraftWorktree::LastUsed => last_used_destination_for(s, &project_id) == Some("workspace"),
    };
    if new {
        record_pending_draft(s, draft_id, false);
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
    if let Some(stashed) = stashed_worktree_dirs(s, project) {
        for dir in stashed { push_unique(dir); }
    }
    for dir in opencode_kit::model::project_sandboxes(project) { push_unique(dir); }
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
    !st.phase.is_failed()
        || (matches!(st.phase, LoadPhase::Failed { stale: false })
            && st.lazy.queued_home_hash.get().is_some())
}

pub(crate) fn maybe_schedule_home_query(s: &App, query: &str) {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return;
    }
    let st = s.kernel.slots.get(&WORKSPACE_TOOLS_SPLIT);
    let h = hash_str(trimmed);
    let can_start = (st.phase == LoadPhase::Idle && st.slot.is_idle())
        || (matches!(st.phase, LoadPhase::Failed { stale: false }) && st.lazy.last_home_hash != Some(h));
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
            match st.phase {
                LoadPhase::Idle => {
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
                LoadPhase::Initialized | LoadPhase::Failed { .. } => (false, false),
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

pub(crate) fn ensure_project_sessions_loaded(s: &mut App, scope: &str, tx: &mut Tx) {
    if ready_module(s).is_some() {
        return;
    }
    let h = hash_str(scope);
    let allow_retry = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_TOOLS_SPLIT);
        match st.phase {
            LoadPhase::Idle => {
                st.lazy.last_project_scope_hash = Some(h);
                false
            }
            LoadPhase::Failed { stale: false } if st.lazy.last_project_scope_hash != Some(h) => {
                st.lazy.last_project_scope_hash = Some(h);
                true
            }
            _ => return,
        }
    };
    request_load_inner(s, false, allow_retry, Some(tx));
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
