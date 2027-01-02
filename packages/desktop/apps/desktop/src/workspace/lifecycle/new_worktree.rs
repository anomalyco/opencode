//! Desktop host adapter for `opencode-feature-workspace-tools::new_worktree`
//! (`features/workspace-tools`) and kernel registration for `WorkspaceToolsFeature`.
//!
//! On split `wasm32` builds, `new_worktree`, `home_search`, and `shell/view/home/browse` sit
//! behind the shared `#[rune::split("workspace_tools")]` boundary in [`split`].

pub(crate) mod split;

pub use opencode_feature_workspace_tools::new_worktree::{NewWorktree, TriggerBranch};
use opencode_feature_workspace_tools::new_worktree::NewWorktreeHost;

use std::cell::Cell;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, Slot};
use opencode_kit::client::{Prompt, Request, Write};
use opencode_kit::model::{Project, SessionInfo};
use rune::{El, KeyEvent, Tracked, Tx};
use session_view::palette::Pal;

use crate::keymap::Bind;
use crate::settings::{StartIn, Worktree};
use crate::{App, Route, Source};

pub(crate) static NEW_WORKTREE: Slot<NewWorktree> = Slot::new();

/// Exact untracked input stamp gating `App::ensure_draft_worktrees` while a draft tab is active.
/// Includes `project_git` because `project_git(pid)` reads an out-of-band scoped store updated by
/// `parse_project` and `commit_projects` across windows, and `sandboxes` because `has_worktree_at`
/// queries `project_has_sandbox`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct DraftWorktreeStamp {
    route: u64,
    source: (u64, u64),
    server_links: u64,
    tabs: u64,
    default_dir: u64,
    checkout: (u64, u64),
    project_state: u64,
    projects: (u64, u64),
    project_git: u64,
    new_worktree: (u64, u64),
    sandboxes: u64,
}

#[derive(Default)]
struct DraftWorktreeStampCell(Cell<Option<DraftWorktreeStamp>>);

static DRAFT_WORKTREE_STAMP: Slot<DraftWorktreeStampCell> = Slot::new();

fn draft_worktree_stamp(s: &App) -> DraftWorktreeStamp {
    let slots = &s.kernel.slots;
    DraftWorktreeStamp {
        route: Tracked::version(&s.route),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        server_links: Tracked::version(&s.services.server_links),
        tabs: Tracked::version(&s.tabs),
        default_dir: Tracked::version(&s.default_dir),
        checkout: (Tracked::id(s.checkout.tracked()), s.checkout.version()),
        project_state: s.project_state.state_version(),
        projects: (Tracked::id(&s.projects), Tracked::version(&s.projects)),
        project_git: opencode_kit::model::project_git_version(),
        new_worktree: (slots.cell_id(&NEW_WORKTREE), slots.version(&NEW_WORKTREE)),
        sandboxes: opencode_kit::model::project_sandboxes_version(),
    }
}

fn record_draft_worktree_stamp(s: &App, stamp: DraftWorktreeStamp) {
    if let Some(cell) = s.kernel.slots.try_untracked(&DRAFT_WORKTREE_STAMP) {
        cell.0.set(Some(stamp));
    }
}

fn nw(s: &App) -> &NewWorktree {
    s.kernel.slots.get(&NEW_WORKTREE)
}

fn nw_mut(s: &mut App) -> &mut NewWorktree {
    s.kernel.slots.get_mut(&NEW_WORKTREE)
}

fn send_request_live(s: &App, req: Request) {
    if let Source::Live { requests: Some(r), .. } = &*s.source {
        let req = match req {
            Request::Projects { epoch: 0 } => Request::Projects {
                epoch: rune::Tracked::untracked(&s.stops).active_sync.next_projects_epoch(),
            },
            other => other,
        };
        let _sent = r.send(req);
    }
}

impl NewWorktreeHost for App {
    fn new_worktree(&self) -> &NewWorktree {
        nw(self)
    }

    fn new_worktree_mut(&mut self) -> &mut NewWorktree {
        nw_mut(self)
    }

    fn draft_id(&self) -> Option<&str> {
        match &*self.route {
            Route::Draft(id) => Some(id.as_str()),
            _ => None,
        }
    }

    fn draft_dir(&self) -> &str {
        App::draft_dir(self)
    }

    fn set_draft_dir(&mut self, directory: String) {
        App::set_draft_dir(self, directory);
    }

    fn update_draft_dir(&mut self, directory: String) {
        App::update_draft_dir(self, directory);
    }

    fn draft_project(&self) -> Option<&Project> {
        App::draft_project(self)
    }

    fn project(&self, id: &str) -> Option<&Project> {
        App::project(self, id)
    }

    fn touch_project(&mut self, id: &str) {
        App::touch_project(self, id);
    }

    fn checkout_branch(&self, dir: &str) -> Option<&str> {
        self.sidebar_inbox.branches.get(crate::servers::runtime::active(self), dir)
    }

    fn enqueue_branch_dir(&mut self, directory: String) {
        let server = crate::servers::runtime::active(self).clone();
        self.sidebar_inbox.branches.enqueue(&server, [directory]);
    }

    fn settings_open(&self) -> bool {
        App::settings_open(self)
    }

    fn project_switcher_open(&self) -> bool {
        self.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).is_open()
    }

    fn is_stage(&self) -> bool {
        self.fixture_run.stage.is_some()
    }

    fn set_composer_focused(&mut self, focused: bool) {
        self.composer.focused = focused;
    }

    fn open_git_location(&mut self, base: bool, tx: &mut Tx) {
        App::open_git_location(self, base, tx);
    }

    fn mark_worktree_onboarding_used(&mut self) {
        crate::view::draft_location::mark_used(self);
    }

    fn invalidate_session_search(&mut self) {
        self.session_search.invalidate();
    }

    fn send_request(&self, req: Request) { send_request_live(self, req); }
}

pub fn forget_new_worktree(s: &mut App) {
    s.forget_new_worktree();
}

impl App {
    pub fn draft_creates(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().draft_creates)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.draft_creates)(self),
            None => split::stash::has_pending_draft(self) && split::stash::draft_git_unloaded(self),
        }
    }

    /// The checkout whose branch a new worktree starts from, or the draft folder otherwise.
    pub(crate) fn draft_branch_dir(&self) -> &str {
        if !self.draft_creates() { return self.draft_dir(); }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().source_dir)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.source_dir)(self),
            None => self.draft_project().map_or_else(|| self.draft_dir(), |p| p.directory.as_str()),
        }
    }

    pub(crate) fn draft_base(&self) -> Option<&str> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().draft_base)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.draft_base)(self),
            None => split::stash::pending_draft_base(self),
        }
    }

    pub(crate) fn set_draft_base(&mut self, base: Option<String>) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().set_draft_base)(self, base);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) { (m.set_draft_base)(self, base); } else { split::stash::set_draft_base_unloaded(self, base); }
    }

    pub fn choose_new_worktree(&mut self, project: &str, directory: String) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().choose_new_worktree)(self, project, directory);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) { (m.choose_new_worktree)(self, project, directory); } else { split::stash::choose_new_worktree_unloaded(self, project, directory); }
    }

    pub(crate) fn draft_location_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if crate::keys::is_bare_escape(ev, tx) { return false; }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().draft_location_key)(self, ev, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::ready_module(self) {
            Some(m) => (m.draft_location_key)(self, ev, tx),
            None => split::stash::draft_location_key_unloaded(self, ev, tx),
        }
    }

    pub(crate) fn note_existing_worktree(&mut self, project: &str, dir: String) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().note_existing_worktree)(self, project, dir);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) { (m.note_existing_worktree)(self, project, dir); } else { split::stash::note_existing_worktree_unloaded(self, project, dir); }
    }

    fn last_used_checkout(&self, project: &str) -> Option<&str> {
        let scope = crate::servers::runtime::active(self).scope();
        self.settings.last_used_for(scope.as_str(), project)
    }

    /// Resolve Last used from the session's project even after its checkout was removed.
    pub(crate) fn session_draft_dir(&self, session: &SessionInfo) -> String {
        if self.settings.worktree == Worktree::LastUsed
            && self.settings.start_in == StartIn::Project
            && let Some(project) = self.project_for_session(session)
            && self.last_used_checkout(&project.id).is_some()
        {
            return project.directory.clone();
        }
        session.directory.clone()
    }

    /// Remember explicit picks and confirmed starts, including worktrees created on send.
    pub(super) fn remember_checkout(&mut self, dir: &str) {
        let Some(project) = self.project_at(dir) else { return };
        let linked = self.has_worktree_at(project, dir);
        let id = project.id.clone();
        if linked {
            crate::view::draft_location::mark_used(self);
        }
        let place = if linked { dir } else { "default" };
        if self.last_used_checkout(&id) == Some(place) { return; }
        let scope = crate::servers::runtime::active(self).scope();
        self.change_settings(|cfg| cfg.set_last_used_for(scope.as_str(), &id, place.to_owned()));
    }

    pub fn set_draft_dir(&mut self, dir: String) {
        self.remember_checkout(&dir);
        self.update_draft_dir(dir);
    }

    /// Picking a project uses its saved destination without replacing it with the project root.
    pub(crate) fn set_draft_project(&mut self, dir: String) {
        self.update_draft_dir(dir);
        self.apply_default_destination();
    }

    /// The open draft follows a changed Worktree setting, from its project's main checkout.
    pub(crate) fn sync_draft_worktree(&mut self) {
        if self.settings.start_in != StartIn::Project { return; }
        let Route::Draft(id) = &*self.route else { return };
        let Some(server) = self.tabs.iter().find(|t| t.id == *id).map(|t| t.server.clone()) else { return };
        // Settings can be on another server's page while this draft is open.
        crate::servers::runtime::with_server(self, &server, |s| {
            if let Some(dir) = s.draft_project().map(|p| p.directory.clone()) {
                s.set_draft_project(dir);
            }
        });
    }

    fn restore_checkout(&mut self) {
        let Route::Draft(draft) = &*self.route else { return };
        let Some(project) = self.draft_project() else { return };
        let Some(saved) = self.last_used_checkout(&project.id) else { return };
        if !opencode_kit::path::is_absolute(saved) { return; }
        // A specific checkout supplied by the caller wins over the project's default.
        let dir = self.draft_dir();
        if dir != saved && !opencode_kit::path::same_directory(dir, &project.directory) { return; }
        let pid = project.id.clone();
        let root = project.directory.clone();
        let restore = (draft.clone(), saved.to_owned());
        if let Some(dir) = self.project_worktree_at(&pid, saved)
            && dir != self.draft_dir()
        {
            self.update_draft_dir(dir);
        }
        // The inventory can be cold at startup or stale after an external git worktree remove.
        self.refresh_worktrees(pid, root, Some(restore));
    }

    pub(crate) fn apply_default_destination(&mut self) {
        match (self.settings.start_in, self.settings.worktree) {
            (StartIn::Project, Worktree::LastUsed) => return self.restore_checkout(),
            (StartIn::Project, Worktree::New) if self.draft_project().is_some() => {}
            _ => return,
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().mark_new_worktree)(self);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) { (m.mark_new_worktree)(self); } else { split::stash::mark_new_worktree_unloaded(self); }
        if self.draft_creates() {
            let branch_dir = self.draft_branch_dir().to_owned();
            if branch_dir != self.draft_dir() {
                let server = crate::servers::runtime::active(self).clone();
                self.sidebar_inbox.branches.enqueue(&server, [branch_dir]);
            }
        }
    }

    pub(crate) fn forget_new_worktree(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().forget_new_worktree)(self);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) { (m.forget_new_worktree)(self); } else { split::stash::forget_new_worktree_unloaded(self); }
    }

    pub(crate) fn start_write(&self, session: String, prompt: Prompt) -> Write {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().start_write)(self, session, prompt) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.start_write)(self, session, prompt)
        } else {
            match self.draft_project().filter(|_| self.draft_creates()) {
                Some(project) => Write::StartInNewWorktree {
                    session,
                    project: project.id.clone(),
                    from: project.directory.clone(),
                    branch: self.draft_base().map(str::to_owned),
                    prompt,
                },
                None => Write::StartAs { session, directory: self.draft_dir().to_owned(), prompt },
            }
        }
    }

    pub fn project_worktrees(&self, project: &str, root: &str) -> Vec<String> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().project_worktrees)(self, project, root) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.project_worktrees)(self, project, root),
            None => split::stash::project_worktrees_unloaded(self, project, root),
        }
    }

    pub(crate) fn project_worktree_at(&self, project: &str, dir: &str) -> Option<String> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().worktree_at)(self, project, dir) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.worktree_at)(self, project, dir),
            None => split::stash::stashed_worktree_at(self, project, dir)
                .or_else(|| opencode_kit::project::project_sandbox_at(project, dir)),
        }
    }

    pub(crate) fn has_worktree_at(&self, project: &Project, dir: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().has_worktree_at)(self, project, dir) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.has_worktree_at)(self, project, dir),
            None => split::stash::has_worktree_at_unloaded(self, project, dir),
        }
    }

    pub fn list_worktrees(&self, project: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().list_worktrees)(self, project);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.list_worktrees)(self, project);
        } else if let Some(root) = self.project(project).map(|p| p.directory.clone()) {
            send_request_live(self, Request::Worktrees { project: project.to_owned(), root });
        }
    }

    pub(crate) fn worktrees_listed(&mut self, project: String, directories: Vec<String>, managed: Vec<String>) -> bool {
        let pid = project.clone();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().worktrees_listed)(self, project, directories, managed);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.worktrees_listed)(self, project, directories, managed);
        } else {
            split::stash::worktrees_listed_unloaded(self, project, directories, managed);
        }
        crate::projects::home::note_worktrees_listed(self, &pid, true)
    }

    /// The worktrees OpenCode made for `project` (Settings > Worktrees).
    pub fn managed_worktrees(&self, project: &str) -> Vec<String> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().managed_worktrees)(self, project) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.managed_worktrees)(self, project),
            None => split::stash::stashed_managed_worktrees(self, project),
        }
    }

    pub(crate) fn worktree_updated(&self, project: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().worktree_updated)(self, project);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.worktree_updated)(self, project);
        } else {
            self.list_worktrees(project);
            send_request_live(self, Request::Projects { epoch: 0 });
        }
    }

    /// Ensures the active session's Git project has its worktree inventory listed and refreshed
    /// (`packages/app/src/workspaces/location.tsx:81-87`: `worktrees.list(id)` + `worktrees.refresh(id)`),
    /// discovering linked Git worktrees even when created outside OpenCode.
    pub(crate) fn ensure_session_worktrees(&mut self, session_id: &str, force: bool) {
        if !self.live() || self.fixture_run.stage.is_some() {
            return;
        }
        let Some(info) = self.session(session_id) else { return };
        let dir = self.queue.starts.directory(&info.id).unwrap_or(&info.directory);
        let Some(project) = self.project_for_session_in(info, dir) else { return };
        if project.id == "global" || !opencode_kit::model::project_git(&project.id) {
            return;
        }
        let pid = project.id.clone();
        let root = project.directory.clone();
        let in_root = opencode_kit::path::same(opencode_kit::path::trim(&root), opencode_kit::path::trim(dir));
        let known = in_root || crate::view::location::worktree_name(self, Some(project), dir).is_some();
        if !nw(self).is_listed(&pid) {
            self.list_worktrees(&pid);
        }
        let key = crate::servers::runtime::active(self).clone();
        let first = nw_mut(self).mark_refreshed(key.as_str(), &pid);
        if !first && !(force && !known) {
            return;
        }
        self.refresh_worktrees(pid, root, None);
    }

    fn refresh_worktrees(&mut self, pid: String, root: String, restore: Option<(String, String)>) {
        let key = crate::servers::runtime::active(self).clone();
        self.job_async(move |srv| async move {
            let body = serde_json::json!({ "projectID": pid });
            let listed = if srv.write("POST", "/api/worktree/refresh", Some(body)).await.is_ok() {
                srv.get_json_with(
                    &format!("/api/worktree?projectID={}", crate::switcher::encode(&pid)),
                    |bytes| opencode_kit::project::parse_worktrees_pair_bytes(bytes, &root),
                )
                .await
                .ok()
            } else {
                None
            };
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if let Some((directories, managed)) = listed {
                    crate::servers::runtime::with_server(s, &key, |s| {
                        if s.worktrees_listed(pid.clone(), directories, managed) {
                            tx.wake_after(std::time::Duration::ZERO);
                        }
                        if let Some((draft, saved)) = restore
                            && (s.settings.start_in, s.settings.worktree) == (StartIn::Project, Worktree::LastUsed)
                            && matches!(&*s.route, Route::Draft(id) if *id == draft)
                            && let Some(tab) = s.tabs.iter().find(|t| t.id == draft && t.server == key)
                            && (tab.directory == saved || tab.directory == root)
                            && !s.draft_creates()
                            && s.last_used_checkout(&pid) == Some(saved.as_str())
                        {
                            let dir = s.project_worktree_at(&pid, &saved).unwrap_or(root);
                            if dir != tab.directory {
                                s.update_draft_dir(dir);
                            }
                        }
                    });
                }
            }) as crate::jobs::Apply
        });
    }

    pub(crate) fn ensure_project_worktrees(&mut self, pid: &str) {
        if !opencode_kit::model::project_git(pid) {
            return;
        }
        let key = crate::servers::runtime::active(self).clone();
        if !nw(self).is_listed(pid) {
            let target = format!("list:{pid}");
            if !nw(self).has_refreshed(key.as_str(), &target) {
                nw_mut(self).mark_refreshed(key.as_str(), &target);
                self.list_worktrees(pid);
            }
        }
        // The saved inventory misses worktrees created outside OpenCode (they only appear after a
        // session in the project ran `ensure_session_worktrees`). Discover once per run, on the
        // same `(server, project)` marker, so drafts and Settings open on a fresh list.
        if nw_mut(self).mark_refreshed(key.as_str(), pid)
            && let Some(project) = self.project(pid)
        {
            self.refresh_worktrees(pid.to_owned(), project.directory.clone(), None);
        }
    }

    /// Resolves an active `Route::Draft`'s owning project via `/api/location` when its directory is
    /// an unlisted external worktree, and lists that single project's worktrees without querying all
    /// `N` Git projects on the FIFO fetch thread.
    fn ensure_draft_worktrees(&mut self) {
        if !matches!(*Tracked::untracked(&self.route), Route::Draft(_))
            || !matches!(*Tracked::untracked(&self.source), Source::Live { .. })
            || self.fixture_run.stage.is_some()
        {
            return;
        }
        let stamp = draft_worktree_stamp(self);
        if self
            .kernel
            .slots
            .try_untracked(&DRAFT_WORKTREE_STAMP)
            .is_some_and(|cell| cell.0.get() == Some(stamp))
        {
            return;
        }
        if crate::reconnect::down(self) {
            record_draft_worktree_stamp(self, stamp);
            return;
        }
        let raw_dir = self.draft_dir();
        let dir = opencode_kit::path::trim(raw_dir.trim());
        if dir.is_empty() {
            record_draft_worktree_stamp(self, stamp);
            return;
        }
        let srv_key = crate::servers::runtime::active(self);
        // Write::OpenProject already resolves this directory and returns the project list.
        if self.project_state.state_untracked().registering(srv_key, dir) {
            record_draft_worktree_stamp(self, stamp);
            return;
        }
        if let Some(pid) = self
            .projects
            .iter()
            .find(|p| opencode_kit::path::same(opencode_kit::path::trim(&p.directory), dir))
            .or_else(|| self.projects.iter().find(|p| self.has_worktree_at(p, dir)))
            .map(|p| p.id.as_str())
        {
            if pid == "global" || nw(self).is_listed(pid) || !opencode_kit::model::project_git(pid) {
                record_draft_worktree_stamp(self, stamp);
                return;
            }
            self.ensure_project_worktrees(&pid.to_owned());
            let next = draft_worktree_stamp(self);
            record_draft_worktree_stamp(self, next);
            return;
        }
        if self.kernel.slots.untracked(&NEW_WORKTREE).has_refreshed(srv_key.as_str(), dir) {
            record_draft_worktree_stamp(self, stamp);
            return;
        }
        let key = srv_key.clone();
        let dir_owned = raw_dir.trim().to_owned();
        let dir_key = dir.to_owned();
        nw_mut(self).mark_refreshed(key.as_str(), &dir_key);
        let next = draft_worktree_stamp(self);
        record_draft_worktree_stamp(self, next);
        self.job_async(move |srv| async move {
            let resolved = srv.resolve_location(&dir_owned).await.ok();
            Box::new(move |s: &mut App, tx: &mut Tx| {
                let Some(loc) = resolved else { return };
                crate::servers::runtime::with_server(s, &key, |s| {
                    if loc.project_id.is_empty() || loc.project_id == "global" {
                        return;
                    }
                    let root = if loc.canonical.is_empty() { &loc.project_directory } else { &loc.canonical };
                    if !root.is_empty() && !opencode_kit::path::same(opencode_kit::path::trim(root), opencode_kit::path::trim(&dir_owned)) {
                        opencode_kit::model::add_project_sandbox(&loc.project_id, dir_owned.clone());
                    }
                    if s.project(&loc.project_id).is_none() {
                        send_request_live(s, Request::Projects { epoch: 0 });
                    } else {
                        s.ensure_project_worktrees(&loc.project_id);
                    }
                    if matches!(*s.route, Route::Draft(_))
                        && opencode_kit::path::same(opencode_kit::path::trim(s.draft_dir()), opencode_kit::path::trim(&dir_owned))
                    {
                        s.touch_project(&loc.project_id);
                    }
                    tx.instant();
                });
            }) as crate::jobs::Apply
        });
    }

    /// Clears cached per-project worktree refresh markers for the active server on reconnect.
    pub(crate) fn forget_refreshed_worktrees(&mut self) {
        let server = crate::servers::runtime::active(self).as_str().to_owned();
        nw_mut(self).forget_refreshed(&server);
    }

    pub(crate) fn branches_listed(&mut self, directory: &str, search: &str, generation: u64, branches: Option<Vec<String>>) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().branches_listed)(self, directory, search, generation, branches) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        split::ready_module(self).is_some_and(|m| (m.branches_listed)(self, directory, search, generation, branches))
    }

    pub fn open_branch_picker(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().open_branch_picker)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) { split::actions::dismiss_branch_picker(self, false, tx); (m.open_branch_picker)(self, tx); } else { split::actions::request_branch_picker(self, tx); }
    }

    pub fn close_branch_picker(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().close_branch_picker)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) { (m.close_branch_picker)(self, tx); }
            split::actions::dismiss_branch_picker(self, true, tx);
        }
    }

    pub(crate) fn poll_branch_picker(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.ensure_draft_worktrees();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().poll_branch_picker)(self, now, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let split_changed = split::lazy::poll(self, tx);
            let picker_changed = split::ready_module(self).is_some_and(|m| (m.poll_branch_picker)(self, now, tx));
            split_changed || picker_changed
        }
    }
}

pub fn trigger(s: &App, p: &Pal, current: TriggerBranch<'_>) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (split::eager_module().trigger)(s, p, current) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    match split::lazy::ready_tracked(s) {
        Some(m) => (m.trigger)(s, p, current),
        None => split::actions::unloaded_trigger(s, p, current),
    }
}

pub fn picker(s: &App, p: &Pal) -> Option<[El; 2]> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (split::eager_module().picker)(s, p) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    match split::lazy::ready_tracked(s) {
        Some(m) => (m.picker)(s, p).or_else(|| split::actions::pending_branch_picker_view(s, p)),
        None => split::actions::pending_branch_picker_view(s, p),
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("worktree-draft", |s| {
        let Some(project) = opencode_kit::model::parse_project(&serde_json::json!({
            "id":"rune", "name":"Rune", "canonical":"/workspace/rune", "vcs":"git"
        })) else { return };
        s.projects.push(project.clone());
        s.open_draft_tab();
        s.choose_new_worktree(&project.id, project.directory);
        s.set_draft_base(Some("release/desktop".into()));
    }),
]);

fn git_draft(s: &App) -> bool {
    matches!(*s.route, Route::Draft(_)) && s.draft_project().is_some_and(|p| opencode_kit::model::project_git(&p.id))
}

/// Kernel feature registration for new-worktree branch picker, client MCP, and Home session search.
pub struct WorkspaceToolsFeature;

impl Feature<App> for WorkspaceToolsFeature {
    fn id(&self) -> &'static str {
        "feature.workspace_tools"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&split::WORKSPACE_TOOLS_SPLIT)
            .register_slot(&NEW_WORKTREE)
            .register_slot(&DRAFT_WORKTREE_STAMP)
            .register_slot(&crate::start_location::SERVER_DIRECTORIES)
            .register_slot(&crate::home_search::HOME_SEARCH)
            .register_slot(&crate::rune_mcp::RUNE_MCP)
            .register_slot(&crate::rune_mcp::RUNE_MCP_STAMP);
        #[cfg(not(target_arch = "wasm32"))]
        builder.register_slot(&crate::fulltext::FULLTEXT);
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.location.select",
                opencode_i18n::key!("session.location.worktree"),
                crate::commands::order::SESSION_LOCATION_SELECT,
                |s, tx| s.open_git_location(false, tx),
            )
            .bind_id(Bind::LocationSelect.id())
            .when(git_draft),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.branch.choose",
                opencode_i18n::key!("command.session.branch.choose"),
                crate::commands::order::SESSION_BRANCH_CHOOSE,
                |s, tx| s.open_git_location(true, tx),
            )
            .bind_id(Bind::BranchChoose.id())
            .when(git_draft),
        );
        let worktree_overlay = opencode_kernel::OverlayRegistration::<App>::new("overlay.worktree_picker")
            .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                let p = &crate::palette::pal(s.dark(cx));
                picker(s, p).into_iter().flatten().collect()
            })
            .above(crate::view::home::browse::OVERLAY_ID);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let worktree_overlay = worktree_overlay
            .with_is_open(split::actions::is_branch_picker_overlay_open)
            .with_key(split::actions::branch_picker_pending_key)
            .with_dismiss(split::actions::dismiss_branch_picker_overlay);
        builder.register_overlay(worktree_overlay);
        builder.add_setup("workspace_tools.home_search_waker", |s, waker| {
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).set_waker(waker.clone());
            split::setup_waker(s, waker);
        });
        builder.add_setup("workspace_tools.rune_mcp", |s, waker| {
            s.setup_rune_mcp(waker);
            rune::marks::mark("mcp.setup");
        });
        builder.schedule(
            crate::tick::stage::DERIVE_SEARCH,
            "workspace_tools.home_search",
            |s, _, tx| s.poll_home_search(tx),
        );
        builder.schedule(
            crate::tick::stage::DERIVE_COMPOSER,
            "workspace_tools.branch_picker",
            |s, now, tx| s.poll_branch_picker(now, tx),
        );
        // Known: reads `mcp_tools_generation` updated by `plugin_host.poll` (`contrib::sync`).
        builder
            .schedule(
                crate::tick::stage::REACT_PANELS,
                "workspace_tools.rune_mcp",
                |s, _, tx| crate::rune_mcp::poll(s, tx),
            )
            .after("plugin_host.poll");
    }
}
