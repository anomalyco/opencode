//! Plain-function-pointer vtable returned across the `#[rune::split("workspace_tools")]` boundary.
//!
//! Coercing `&App` / `&mut App` to `&dyn NewWorktreeHost` and `&dyn HomeSearchHost` (and
//! instantiating the `new_worktree` view generics and `shell/view/home/browse` rendering/filtering)
//! only happens inside [`build_module`], keeping those runtimes and trait vtables out of
//! `main.wasm` on split `wasm32` builds.

#![deny(unsafe_code)]

#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_workspace_tools::home_search::Status;
use opencode_feature_workspace_tools::new_worktree::TriggerBranch;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_workspace_tools::new_worktree::{NewWorktree, NewWorktreeHost};
use opencode_feature_workspace_tools::{home_search, new_worktree};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kit::client::Request;
use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Waker;
use rune::{Cx, El, KeyEvent, Tx};
use session_view::palette::Pal;

use crate::App;
use crate::view::home::browse;

#[cfg(feature = "perf-monitor")]
type HomeSearchEstimatedBytesFn =
    fn(&App, &mut HashSet<usize>, fn(&SessionInfo, &mut HashSet<usize>) -> usize) -> usize;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("workspace_tools")]`.
#[derive(Clone, Copy)]
pub(crate) struct WorkspaceToolsModule {
    pub(crate) draft_creates: fn(&App) -> bool,
    pub(crate) source_dir: fn(&App) -> &str,
    pub(crate) draft_base: fn(&App) -> Option<&str>,
    pub(crate) set_draft_base: fn(&mut App, Option<String>),
    pub(crate) choose_new_worktree: fn(&mut App, &str, String),
    pub(crate) draft_location_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) note_existing_worktree: fn(&mut App, &str, String),
    pub(crate) note_destination: fn(&mut App, &str, &str),
    pub(crate) apply_default_destination: fn(&mut App),
    pub(crate) forget_new_worktree: fn(&mut App),
    pub(crate) start_write: fn(&App, String, Prompt) -> Write,
    pub(crate) project_worktrees: fn(&App, &str, &str) -> Vec<String>,
    pub(crate) worktree_at: fn(&App, &str, &str) -> Option<String>,
    pub(crate) has_worktree_at: fn(&App, &Project, &str) -> bool,
    pub(crate) list_worktrees: fn(&App, &str),
    pub(crate) worktrees_listed: fn(&mut App, String, Vec<String>, Vec<String>),
    pub(crate) managed_worktrees: fn(&App, &str) -> Vec<String>,
    pub(crate) worktree_updated: fn(&App, &str),
    pub(crate) branches_listed: fn(&mut App, &str, &str, u64, Option<Vec<String>>) -> bool,
    pub(crate) open_branch_picker: fn(&mut App, &mut Tx),
    pub(crate) close_branch_picker: fn(&mut App, &mut Tx),
    pub(crate) poll_branch_picker: fn(&mut App, f64, &mut Tx) -> bool,
    pub(crate) trigger: for<'a> fn(&App, &Pal, TriggerBranch<'a>) -> El,
    pub(crate) picker: fn(&App, &Pal) -> Option<[El; 2]>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) restore_pending_draft: fn(&mut App, &str, Option<String>),

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) home_search_set_waker: fn(&mut App, Waker),
    #[cfg(feature = "perf-monitor")]
    pub(crate) home_search_estimated_bytes: HomeSearchEstimatedBytesFn,
    pub(crate) focus_home_search: fn(&mut App, &mut Tx),
    pub(crate) clear_home_search: fn(&mut App, bool, &mut Tx),
    pub(crate) home_sessions: for<'a> fn(&'a App, Option<&Project>) -> Vec<&'a SessionInfo>,
    pub(crate) home_search_results: for<'a> fn(&'a App, Option<&Project>) -> Vec<&'a SessionInfo>,
    pub(crate) home_roots: for<'a> fn(&'a App, Option<&Project>) -> Vec<&'a SessionInfo>,
    pub(crate) open_home_result: fn(&mut App, &str, &mut Tx),
    pub(crate) home_search_open: fn(&App) -> bool,
    pub(crate) home_search_loading: fn(&App) -> bool,
    pub(crate) home_search_active: fn(&App, &[String]) -> Option<String>,
    pub(crate) home_search_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) poll_home_search: fn(&mut App, &mut Tx) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) hide_home_project_sessions: fn(&mut App, &ServerKey, &[String]) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) invalidate_home_project_sessions: fn(&mut App, &ServerKey),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) rename_home_project_session: fn(&mut App, &ServerKey, &str, &str) -> bool,

    pub(crate) browse_open: fn(&mut App, &mut Tx),
    pub(crate) browse_history: fn(&mut App, &ServerKey, &Project, &mut Tx),
    pub(crate) browse_close: fn(&mut App, &mut Tx),
    pub(crate) browse_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) browse_view: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
}

fn source_dir_impl(s: &App) -> &str {
    new_worktree::source_dir(s)
}

fn draft_base_impl(s: &App) -> Option<&str> {
    new_worktree::draft_base(s)
}

fn trigger_impl(s: &App, p: &Pal, current: TriggerBranch<'_>) -> El {
    new_worktree::trigger::<App>(s, p, current)
}

fn home_sessions_impl<'a>(s: &'a App, selected: Option<&Project>) -> Vec<&'a SessionInfo> {
    home_search::home_sessions(s, selected)
}

fn home_search_results_impl<'a>(s: &'a App, selected: Option<&Project>) -> Vec<&'a SessionInfo> {
    home_search::home_search_results(s, selected)
}

fn home_roots_impl<'a>(s: &'a App, selected: Option<&Project>) -> Vec<&'a SessionInfo> {
    home_search::home_roots(s, selected).collect()
}

#[cfg(feature = "perf-monitor")]
fn home_search_estimated_bytes_impl(
    app: &App,
    seen_bytes: &mut HashSet<usize>,
    session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
) -> usize {
    app.kernel
        .slots
        .try_untracked(&crate::home_search::HOME_SEARCH)
        .map_or(0, |hs| hs.estimated_bytes(seen_bytes, session_bytes))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct PendingDraftHost<'a> {
    nw: &'a mut NewWorktree,
    draft_id: &'a str,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl NewWorktreeHost for PendingDraftHost<'_> {
    fn new_worktree(&self) -> &NewWorktree { self.nw }
    fn new_worktree_mut(&mut self) -> &mut NewWorktree { self.nw }
    fn draft_id(&self) -> Option<&str> { Some(self.draft_id) }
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

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn restore_pending_draft_impl(s: &mut App, draft_id: &str, base: Option<String>) {
    let nw = s.kernel.slots.get_mut(&super::super::NEW_WORKTREE);
    let mut host = PendingDraftHost { nw, draft_id };
    new_worktree::choose_new_worktree(&mut host, "", String::new());
    if base.is_some() {
        new_worktree::set_draft_base(&mut host, base);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn hide_home_project_sessions_impl(s: &mut App, server: &ServerKey, ids: &[String]) -> bool {
    let hs = s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH);
    let has_exact = hs.search.exact().is_some_and(|info| ids.iter().any(|id| id == &info.id))
        || hs.loaded.iter().any(|info| ids.iter().any(|id| id == &info.id))
        || matches!(&hs.search.status, Status::LookingUp { id, .. } if ids.iter().any(|g| g == id));
    if !hs.project_sessions.affects(server) && !hs.remote_search.affects(server) && !has_exact {
        return false;
    }
    let hs = s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH);
    hs.project_sessions.remove(server, ids) | hs.remote_search.remove(server, ids) | hs.forget_exact(ids)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn invalidate_home_project_sessions_impl(s: &mut App, server: &ServerKey) {
    if s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH).project_sessions.affects(server) {
        s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).project_sessions.invalidate(server);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn rename_home_project_session_impl(s: &mut App, server: &ServerKey, id: &str, title: &str) -> bool {
    let hs = s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH);
    if !hs.project_sessions.affects(server) && !hs.remote_search.affects(server) {
        return false;
    }
    let hs = s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH);
    hs.project_sessions.rename(server, id, title) | hs.remote_search.rename(server, id, title)
}

pub(super) fn build_module() -> WorkspaceToolsModule {
    WorkspaceToolsModule {
        draft_creates: |s| new_worktree::draft_creates(s),
        source_dir: source_dir_impl,
        draft_base: draft_base_impl,
        set_draft_base: |s, base| new_worktree::set_draft_base(s, base),
        choose_new_worktree: |s, project, directory| new_worktree::choose_new_worktree(s, project, directory),
        draft_location_key: |s, ev, tx| new_worktree::draft_location_key(s, ev, tx),
        note_existing_worktree: |s, project, dir| new_worktree::note_existing_worktree(s, project, dir),
        note_destination: |s, dir, place| new_worktree::note_destination(s, dir, place),
        apply_default_destination: |s| new_worktree::apply_default_destination(s),
        forget_new_worktree: |s| new_worktree::forget_new_worktree(s),
        start_write: |s, session, prompt| new_worktree::start_write(s, session, prompt),
        project_worktrees: |s, project, root| new_worktree::project_worktrees(s, project, root),
        worktree_at: |s, project, dir| new_worktree::worktree_at(s, project, dir),
        has_worktree_at: |s, project, dir| new_worktree::has_worktree_at(s, project, dir),
        list_worktrees: |s, project| new_worktree::list_worktrees(s, project),
        worktrees_listed: |s, project, directories, managed| new_worktree::worktrees_listed(s, project, directories, managed),
        managed_worktrees: |s, project| new_worktree::managed_worktrees(s, project),
        worktree_updated: |s, project| new_worktree::worktree_updated(s, project),
        branches_listed: |s, directory, search, generation, branches| new_worktree::branches_listed(s, directory, search, generation, branches),
        open_branch_picker: |s, tx| new_worktree::open_branch_picker(s, tx),
        close_branch_picker: |s, tx| new_worktree::close_branch_picker(s, tx),
        poll_branch_picker: |s, now, tx| new_worktree::poll_branch_picker(s, now, tx),
        trigger: trigger_impl,
        picker: new_worktree::picker::<App>,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        restore_pending_draft: restore_pending_draft_impl,

        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        home_search_set_waker: |s, w| s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).set_waker(w),
        #[cfg(feature = "perf-monitor")]
        home_search_estimated_bytes: home_search_estimated_bytes_impl,
        focus_home_search: |s, tx| home_search::focus_home_search(s, tx),
        clear_home_search: |s, keep_focus, tx| home_search::clear_home_search(s, keep_focus, tx),
        home_sessions: home_sessions_impl,
        home_search_results: home_search_results_impl,
        home_roots: home_roots_impl,
        open_home_result: |s, id, tx| home_search::open_home_result(s, id, tx),
        home_search_open: |s| home_search::home_search_open(s),
        home_search_loading: |s| home_search::home_search_loading(s),
        home_search_active: |s, ids| home_search::home_search_active(s, ids),
        home_search_key: |s, ev, tx| home_search::home_search_key(s, ev, tx),
        poll_home_search: |s, tx| home_search::poll_home_search(s, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        hide_home_project_sessions: hide_home_project_sessions_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        invalidate_home_project_sessions: invalidate_home_project_sessions_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        rename_home_project_session: rename_home_project_session_impl,

        browse_open: browse::open_impl,
        browse_history: browse::history_impl,
        browse_close: browse::close_impl,
        browse_key: browse::key_impl,
        browse_view: browse::view_impl,
    }
}
