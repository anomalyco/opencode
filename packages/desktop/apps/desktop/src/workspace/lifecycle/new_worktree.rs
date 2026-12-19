//! Desktop host adapter for `opencode-feature-workspace-tools::new_worktree`
//! (`features/workspace-tools`) and kernel registration for `WorkspaceToolsFeature`.

pub use opencode_feature_workspace_tools::new_worktree::*;

use std::cell::Cell;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, Slot};
use opencode_kit::client::{Prompt, Request, Write};
use opencode_kit::model::Project;
use rune::{El, KeyEvent, Tracked, Tx};
use session_view::palette::Pal;

use crate::keymap::Bind;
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

impl NewWorktreeHost for App {
    fn new_worktree(&self) -> &NewWorktree {
        self.kernel.slots.get(&NEW_WORKTREE)
    }

    fn new_worktree_mut(&mut self) -> &mut NewWorktree {
        self.kernel.slots.get_mut(&NEW_WORKTREE)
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

    fn draft_project(&self) -> Option<&Project> {
        App::draft_project(self)
    }

    fn projects(&self) -> &[Project] {
        &self.projects
    }

    fn project(&self, id: &str) -> Option<&Project> {
        App::project(self, id)
    }

    fn project_at(&self, dir: &str) -> Option<&Project> {
        App::project_at(self, dir)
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

    fn draft_worktree(&self) -> DraftWorktree {
        use crate::settings::{StartIn, Worktree};
        match (self.settings.start_in, self.settings.worktree) {
            (StartIn::Directory, _) | (StartIn::Project, Worktree::Default) => DraftWorktree::Default,
            (StartIn::Project, Worktree::New) => DraftWorktree::New,
            (StartIn::Project, Worktree::LastUsed) => DraftWorktree::LastUsed,
        }
    }

    fn last_used_destination(&self, project_id: &str) -> Option<&str> {
        let scope = crate::servers::runtime::active(self).scope().to_string();
        self.settings.last_used_for(&scope, project_id)
    }

    fn set_last_used_destination(&mut self, project_id: String, place: &str) {
        let scope = crate::servers::runtime::active(self).scope().to_string();
        let place = place.to_owned();
        self.change_settings(|s| {
            s.set_last_used_for(&scope, &project_id, place);
        });
    }

    fn send_request(&self, req: Request) {
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            r.send(req).ok();
        }
    }
}

impl App {
    pub fn draft_creates(&self) -> bool {
        opencode_feature_workspace_tools::new_worktree::draft_creates(self)
    }

    /// The checkout whose branch a new worktree starts from, or the draft folder otherwise.
    pub(crate) fn draft_branch_dir(&self) -> &str {
        if self.draft_creates() {
            opencode_feature_workspace_tools::new_worktree::source_dir(self)
        } else {
            self.draft_dir()
        }
    }

    pub(crate) fn draft_base(&self) -> Option<&str> {
        opencode_feature_workspace_tools::new_worktree::draft_base(self)
    }

    pub(crate) fn set_draft_base(&mut self, base: Option<String>) {
        opencode_feature_workspace_tools::new_worktree::set_draft_base(self, base);
    }

    pub fn choose_new_worktree(&mut self, project: &str, directory: String) {
        opencode_feature_workspace_tools::new_worktree::choose_new_worktree(self, project, directory);
    }

    pub(crate) fn draft_location_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        !crate::keys::is_bare_escape(ev, tx)
            && opencode_feature_workspace_tools::new_worktree::draft_location_key(self, ev, tx)
    }

    pub(crate) fn note_existing_worktree(&mut self, project: &str, dir: String) {
        opencode_feature_workspace_tools::new_worktree::note_existing_worktree(self, project, dir);
    }

    pub(crate) fn note_destination(&mut self, dir: &str, place: &str) {
        opencode_feature_workspace_tools::new_worktree::note_destination(self, dir, place);
    }

    pub(crate) fn apply_default_destination(&mut self) {
        opencode_feature_workspace_tools::new_worktree::apply_default_destination(self);
        if self.draft_creates() {
            let branch_dir = self.draft_branch_dir().to_owned();
            if branch_dir != self.draft_dir() {
                let server = crate::servers::runtime::active(self).clone();
                self.sidebar_inbox.branches.enqueue(&server, [branch_dir]);
            }
        }
    }

    pub(crate) fn forget_new_worktree(&mut self) {
        opencode_feature_workspace_tools::new_worktree::forget_new_worktree(self);
    }

    pub(crate) fn start_write(&self, session: String, prompt: Prompt) -> Write {
        opencode_feature_workspace_tools::new_worktree::start_write(self, session, prompt)
    }

    pub fn project_worktrees(&self, project: &str, root: &str) -> Vec<String> {
        opencode_feature_workspace_tools::new_worktree::project_worktrees(self, project, root)
    }

    pub(crate) fn project_worktree_at(&self, project: &str, dir: &str) -> Option<String> {
        opencode_feature_workspace_tools::new_worktree::worktree_at(self, project, dir)
    }

    pub(crate) fn has_worktree_at(&self, project: &Project, dir: &str) -> bool {
        opencode_feature_workspace_tools::new_worktree::has_worktree_at(self, project, dir)
    }

    pub fn list_worktrees(&self, project: &str) {
        opencode_feature_workspace_tools::new_worktree::list_worktrees(self, project);
    }

    pub(crate) fn worktrees_listed(&mut self, project: String, directories: Vec<String>, managed: Vec<String>) -> bool {
        let pid = project.clone();
        opencode_feature_workspace_tools::new_worktree::worktrees_listed(self, project, directories, managed);
        crate::projects::home::note_worktrees_listed(self, &pid, true)
    }

    /// The worktrees OpenCode made for `project` (Settings > Worktrees).
    pub fn managed_worktrees(&self, project: &str) -> Vec<String> {
        opencode_feature_workspace_tools::new_worktree::managed_worktrees(self, project)
    }

    pub(crate) fn worktree_updated(&self, project: &str) {
        opencode_feature_workspace_tools::new_worktree::worktree_updated(self, project);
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
        if !self.new_worktree().is_listed(&pid) {
            self.list_worktrees(&pid);
        }
        let key = crate::servers::runtime::active(self).clone();
        let first = self.new_worktree_mut().mark_refreshed(key.as_str(), &pid);
        if !first && !(force && !known) {
            return;
        }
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
                        if s.worktrees_listed(pid, directories, managed) {
                            tx.wake_after(std::time::Duration::ZERO);
                        }
                    });
                }
            }) as crate::jobs::Apply
        });
    }

    pub(crate) fn ensure_project_worktrees(&mut self, pid: &str) {
        if !opencode_kit::model::project_git(pid) || self.new_worktree().is_listed(pid) {
            return;
        }
        let key = crate::servers::runtime::active(self).clone();
        let target = format!("list:{pid}");
        if !self.new_worktree().has_refreshed(key.as_str(), &target) {
            self.new_worktree_mut().mark_refreshed(key.as_str(), &target);
            self.list_worktrees(pid);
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
            if pid == "global" || self.new_worktree().is_listed(pid) || !opencode_kit::model::project_git(pid) {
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
        self.new_worktree_mut().mark_refreshed(key.as_str(), &dir_key);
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
                        s.send_request(Request::Projects);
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
        self.new_worktree_mut().forget_refreshed(&server);
    }

    pub(crate) fn branches_listed(&mut self, directory: &str, search: &str, generation: u64, branches: Option<Vec<String>>) -> bool {
        opencode_feature_workspace_tools::new_worktree::branches_listed(self, directory, search, generation, branches)
    }

    pub fn open_branch_picker(&mut self, tx: &mut Tx) {
        opencode_feature_workspace_tools::new_worktree::open_branch_picker(self, tx);
    }

    pub fn close_branch_picker(&mut self, tx: &mut Tx) {
        opencode_feature_workspace_tools::new_worktree::close_branch_picker(self, tx);
    }

    pub(crate) fn poll_branch_picker(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.ensure_draft_worktrees();
        opencode_feature_workspace_tools::new_worktree::poll_branch_picker(self, now, tx)
    }
}

pub fn trigger(s: &App, p: &Pal, current: TriggerBranch<'_>) -> El {
    opencode_feature_workspace_tools::new_worktree::trigger::<App>(s, p, current)
}

pub fn picker(s: &App, p: &Pal) -> Option<[El; 2]> {
    opencode_feature_workspace_tools::new_worktree::picker::<App>(s, p)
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
            .register_slot(&NEW_WORKTREE)
            .register_slot(&DRAFT_WORKTREE_STAMP)
            .register_slot(&crate::start_location::SERVER_DIRECTORIES)
            .register_slot(&crate::fulltext::FULLTEXT)
            .register_slot(&crate::home_search::HOME_SEARCH)
            .register_slot(&crate::rune_mcp::RUNE_MCP)
            .register_slot(&crate::rune_mcp::RUNE_MCP_STAMP);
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
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.worktree_picker")
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    picker(s, p).into_iter().flatten().collect()
                })
                .above(crate::view::home::browse::OVERLAY_ID),
        );
        builder.add_setup("workspace_tools.home_search_waker", |s, waker| s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).set_waker(waker));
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
