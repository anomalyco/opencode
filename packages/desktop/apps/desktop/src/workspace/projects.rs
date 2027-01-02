//! Desktop host adapter for `opencode-feature-projects` (`features/projects`).
//!
//! Frame-0 state slots (`HOME_STATE`, `REMOTE_PICKER`), `ProjectsState`, `SavedProjects`, project
//! ordering/activity helpers, `apply_project_opened` (so `ensure_project_worktrees` sees newly
//! opened roots synchronously), and Home state synchronization stay eager in `main.wasm`. The
//! remote directory picker (`remote_picker` UI/key/pick entrypoints), project folder dialog,
//! session JSON import, project hide/close/settings actions, Home filter toggles, and cold
//! `ProjectsHost` hooks (`spawn_job`, `open_folder_dialog`, `open_file_dialog`,
//! `before_open_project_dialog`, `open_settings_project`) dispatch behind
//! `#[rune::split("switcher")]` via [`super::search::split`].

#[cfg(not(target_arch = "wasm32"))]
pub use opencode_feature_projects::folder_name;
pub use opencode_feature_projects::{
    ProjectSeed, ProjectsHost, ProjectsState, SavedProjects, clean_dir, cmp_projects_at, home,
    on_server, open_project_dir, preserve_project_activity, registration_finished,
    same_project_entry, unique_projects,
};
use opencode_feature_projects::{
    DefaultSelection, FileDialogDone, FolderDialogDone, ListedServer, ProjectsJob,
    REMOTE_PICKER_OVERLAY_ID, TabSummary, adopt_closed_project_ids, has_unresolved_closed_projects,
    init_used_projects, is_project_closed, last_used_project, migrate_closed_projects_by_dir,
    other_projects, project_at, project_for_session, touch_project, used_projects,
};

use opencode_kernel::{CommandEntry, EscapeLayer, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::{Request, Server};
use opencode_kit::model::{LocationInfo, Project, SessionInfo};
use opencode_kit::servers::{Route as KitRoute, ServerKey};
use opencode_servers::ServerConn;
use rune::{FileDialogOptions, Tracked, Tx};

use super::search::split::{self, Target};
use crate::pickers::PickerHost as _;
use crate::{App, Route, Source};

/// Session-import state types for memory accounting; `App::import_session` dispatches behind
/// `#[rune::split("switcher")]`.
#[cfg(feature = "perf-monitor")]
pub mod import {
    pub use opencode_feature_projects::import::State;
}

/// Remote directory picker types and split-aware entrypoints behind `#[rune::split("switcher")]`.
pub mod remote_picker {
    use std::rc::Rc;

    use opencode_feature_projects::ProjectsHost;
    pub(super) use opencode_feature_projects::remote_picker::Picker;
    pub use opencode_feature_projects::remote_picker::{OnCancel, OnPick};
    use opencode_kit::servers::ServerKey;
    use rune::Tx;

    use super::split;
    use crate::App;

    pub fn pick_settling(
        s: &mut App,
        server: &ServerKey,
        title: String,
        tx: &mut Tx,
        on_pick: OnPick,
        on_cancel: Option<OnCancel>,
    ) {
        split::pick_remote_dir(s, server, title, on_pick, on_cancel, tx);
    }

    pub fn pick_with(
        s: &mut App,
        server: &ServerKey,
        title: String,
        tx: &mut Tx,
        on_pick: impl Fn(&mut dyn ProjectsHost, String, &mut Tx) + 'static,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        if opencode_feature_projects::server_is_local(s, server) {
            opencode_feature_projects::add_project::open(s, server, title, tx, Rc::new(on_pick), None);
            return;
        }
        pick_settling(s, server, title, tx, Rc::new(on_pick), None);
    }
}

/// Opens the project folder chooser from Settings, routing behind `#[rune::split("switcher")]`.
pub fn open_project_dialog_in_settings(s: &mut App, tx: &mut Tx) {
    split::open_project_dialog(s, true, tx);
}

pub(crate) static REMOTE_PICKER: Slot<remote_picker::Picker> = Slot::new();
pub(crate) static HOME_STATE: Slot<home::Home> = Slot::new();
#[cfg(not(target_arch = "wasm32"))]
pub(crate) static ADD_PROJECT: Slot<opencode_feature_projects::add_project::Dialog> = Slot::new();

impl ProjectsHost for App {
    crate::kernel::impl_app_field_methods!(project_state => get: project_state, mut: project_state_mut -> ProjectsState);
    crate::kernel::impl_app_slot_methods! {
        HOME_STATE => get: home_state, mut: home_state_mut -> home::Home;
        REMOTE_PICKER => get: remote_picker, mut: remote_picker_mut -> remote_picker::Picker;
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn add_project(&self) -> &opencode_feature_projects::add_project::Dialog {
        self.kernel.slots.get(&ADD_PROJECT)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn add_project_mut(&mut self) -> &mut opencode_feature_projects::add_project::Dialog {
        self.kernel.slots.get_mut(&ADD_PROJECT)
    }
    crate::kernel::delegate_app_host_methods!(
        projects, projects_mut, project,
        sessions, sessions_mut_opt, session, session_active_ms,
        is_home_route, settings_open,
        active_server, live_server_ref, server_health,
        can_write, is_stage, switch_server, write_server,
        storage_read_write_json, toast_fail,
        format_wire_error_said, project_badge,
    );
    crate::kernel::forward_app_methods! {
        fn has_worktree_at(&self, project: &Project, dir: &str) -> bool;
        fn sort_projects(&mut self);
        fn draft_dir(&self) -> &str;
        fn close_settings(&mut self);
    }
    crate::kernel::forward_self_to!(crate::status_toast =>
        fn toast_waiting(&mut self, message: &str) -> u64 = waiting;
        fn toast_dismiss(&mut self, id: u64) = dismiss_id;
    );
    crate::kernel::forward_stateless_to!(crate::servers::registry =>
        fn server_label(&self, conn: &ServerConn) -> String = label;
        fn server_client(&self, conn: &ServerConn) -> Option<Server> = server_for;
    );

    fn set_project_active(&mut self, idx: usize, now: i64) {
        if Tracked::untracked(&self.projects).get(idx).is_none_or(|p| p.active == now) {
            return;
        }
        let id = Tracked::id(&self.projects);
        let before = Tracked::version(&self.projects);
        if let Some(p) = self.projects.get_mut(idx) {
            p.active = now;
        }
        let after = Tracked::version(&self.projects);
        crate::session_cost::record_project_active_only_bump(id, before, after);
    }

    fn has_listed_worktrees(&self, project_id: &str) -> bool {
        self.kernel.slots.get(&crate::new_worktree::NEW_WORKTREE).is_listed(project_id)
    }

    fn list_worktrees(&mut self, project_id: &str) -> bool {
        let Some(root) = self.project(project_id).map(|p| p.directory.clone()) else { return false };
        match &*self.source {
            Source::Live { requests: Some(r), .. } => {
                r.send(Request::Worktrees { project: project_id.to_owned(), root }).is_ok()
            }
            _ => false,
        }
    }

    fn ensure_transcript(&mut self, session_id: &str) {
        if self.live() || Tracked::untracked(&self.transcripts).contains_key(session_id) {
            return;
        }
        self.transcript_edits
            .edit_or_insert(&mut self.transcripts, session_id, |_, _| (None, ()));
    }

    fn default_selection(&self) -> DefaultSelection {
        let sel = self.selection();
        DefaultSelection { model: sel.model, agent: sel.agent }
    }

    fn tabs(&self) -> Vec<TabSummary> {
        self.tab_summaries()
    }

    fn home_dir(&self) -> &str {
        &self.home
    }

    fn default_dir(&self) -> &str {
        &self.default_dir
    }

    // Registering a project folder isn't an explicit choice of its main checkout.
    fn set_draft_dir(&mut self, dir: String) {
        self.update_draft_dir(dir);
    }

    fn set_default_dir(&mut self, dir: String) {
        *self.default_dir = dir;
    }

    fn current_route(&self) -> KitRoute {
        match &*self.route {
            Route::Home | Route::Automations => KitRoute::Home,
            Route::Draft(id) => KitRoute::Draft(id.clone()),
            Route::Session { server, id } => KitRoute::Session { server: server.clone(), session_id: id.clone() },
        }
    }

    fn own_server_base(&self) -> Option<String> {
        crate::servers::runtime::own_server().map(|o| o.base)
    }

    fn listed_servers(&self) -> Vec<ListedServer> {
        crate::servers::registry::list(self)
            .into_iter()
            .map(|e| ListedServer { conn: e.conn, name: e.name })
            .collect()
    }

    fn server_is_listed_in_runtime(&self, key: &ServerKey) -> bool {
        crate::servers::runtime::listed().iter().any(|l| l.key == *key)
    }

    fn server_label_of(&self, key: &ServerKey) -> String {
        crate::servers::registry::label_of(self, key)
    }

    fn is_server_connected(&self, key: &ServerKey) -> bool {
        matches!(self.launch.phase(key.as_str()), Some(crate::launch::Phase::Connected))
    }

    fn lists_saved_sessions(&self, key: &ServerKey) -> bool {
        self.launch.lists_saved(key.as_str())
    }

    fn server_sources_hydrated(&self) -> bool {
        crate::plugin_host::server_sources::pending_sources().is_empty()
    }

    fn home_topology_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        use rune::Tracked;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (
            crate::servers::version(),
            crate::servers::local_server_version(),
            crate::servers::runtime::version(),
            crate::servers::runtime::sidecar_stamp(),
            crate::plugin_host::server_sources::version(),
            crate::servers::health::version(),
            Tracked::untracked(&self.launch).connected_stamp(),
            matches!(Tracked::untracked(&self.source), Source::Live { .. }),
        )
            .hash(&mut h);
        h.finish()
    }

    fn home_sync_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        use rune::Tracked;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.home_topology_stamp().hash(&mut h);
        opencode_i18n::I18N.locale().hash(&mut h);
        if let Source::Live { server, .. } = Tracked::untracked(&self.source) {
            server.base.as_str().hash(&mut h);
        }
        (
            (Tracked::id(&self.projects), Tracked::version(&self.projects)),
            crate::session_cost::sessions_structural_version(self),
            (Tracked::id(&self.recent_page), Tracked::version(&self.recent_page)),
            self.project_state.home_sync_stamp(),
            (
                self.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
                self.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
            ),
            self.checkout.home_data_stamp(),
        )
            .hash(&mut h);
        h.finish()
    }

    fn is_offline(&self) -> bool {
        crate::launch::offline(self)
    }

    fn with_server(&mut self, server: &ServerKey, f: &mut dyn FnMut(&mut dyn ProjectsHost)) -> bool {
        crate::servers::runtime::with_server(self, server, |s| f(s)).is_some()
    }

    fn retry_servers(&mut self, tx: &mut Tx) {
        crate::servers::health::retry(self, tx);
        if crate::launch::offline(self) {
            crate::launch::retry(self, tx);
        }
    }

    fn attended(&self) -> bool {
        crate::attended()
    }

    fn set_status(&mut self, status: String) {
        *self.diag.status = status;
    }

    fn before_open_project_dialog(&mut self) -> bool {
        split::before_open_project_dialog(self)
    }

    fn restore_composer_focus(&mut self) {
        if self.has_composer() && !crate::location_missing::replaces_composer(self) && self.fixture_run.stage.is_none() {
            self.composer.focused = true;
        }
    }

    fn open_folder_dialog(&mut self, options: FileDialogOptions, tx: &mut Tx, on_done: FolderDialogDone) {
        split::open_folder_dialog(self, options, tx, on_done);
    }

    fn open_file_dialog(&mut self, options: FileDialogOptions, tx: &mut Tx, on_done: FileDialogDone) {
        split::open_file_dialog(self, options, tx, on_done);
    }

    fn open_project_dialog(&mut self, tx: &mut Tx) {
        split::open_project_dialog(self, false, tx);
    }

    fn open_settings_project(&mut self, dir: &str, tx: &mut Tx) {
        split::open_settings_project(self, dir, tx);
    }

    fn open_draft_in(&mut self, server: &ServerKey, directory: &str, tx: &mut Tx) {
        let dir = clean_dir(directory);
        if let Route::Draft(id) = &*self.route
            && let Some(index) = self.tabs.iter().position(|t| t.id == *id)
        {
            let draft_id = id.clone();
            let switching = self.tabs[index].server != *server;
            if switching {
                self.tabs[index].set_server(server.clone());
            }
            if crate::servers::runtime::active(self) != server {
                crate::servers::runtime::switch(self, server);
            }
            if self.draft_dir() != dir {
                self.set_draft_project(dir);
            } else if switching {
                self.save_tabs();
            }
            if self.fixture_run.stage.is_none()
                && !crate::location_missing::replaces_composer(self)
                && crate::auto_focus_composer(tx)
            {
                self.composer.focused = true;
            }
            crate::shell::navigation::list::reveal_draft(self, &draft_id, tx);
            return;
        }
        crate::servers::runtime::switch(self, server);
        *self.default_dir = dir;
        self.new_draft_tab(tx);
    }

    fn session_location_picked(&mut self, attempt: rune::machine::Attempt, directory: Option<String>, tx: &mut Tx) {
        crate::location_missing::picker_settled(self, attempt, directory, tx);
    }

    fn open_session(&mut self, server: &ServerKey, id: &str, tx: &mut Tx) {
        crate::servers::runtime::with_server(self, server, |s| s.open(id, tx));
    }

    fn open_session_now(&mut self, id: &str, tx: &mut Tx) {
        if self.live() {
            self.open(id, tx);
        } else {
            self.open_now(id, tx);
        }
    }

    fn server_jobs_token(&self) -> Option<std::sync::Weak<()>> {
        Some(App::server_jobs_token(self))
    }

    fn spawn_job(&mut self, job: ProjectsJob) {
        split::spawn_projects_job(self, job);
    }
}

impl App {
    pub(crate) fn init_used_projects(&mut self, seed: ProjectSeed) {
        init_used_projects(self, seed);
    }

    pub(crate) fn adopt_closed_project_ids(&mut self, new_id: &str, old_ids: &[&str]) -> bool {
        adopt_closed_project_ids(self, new_id, old_ids)
    }

    pub(crate) fn migrate_closed_from_prior(&mut self, prior: &[Project]) -> bool {
        if prior.is_empty() || !has_unresolved_closed_projects(self) {
            return false;
        }
        let pairs: Vec<(String, String)> = prior.iter().map(|p| (p.id.clone(), p.directory.clone())).collect();
        migrate_closed_projects_by_dir(self, &pairs)
    }

    /// Fetches archived projects once on connect when `closedProjectIDs` holds IDs missing from the
    /// live project list, remapping legacy IDs archived after server normalization
    /// (`opencode#77253`) onto their replacement project at the same directory.
    pub(crate) fn reconcile_archived_closed_projects(&self) {
        if !self.persists() || !has_unresolved_closed_projects(self) {
            return;
        }
        self.job_async(|srv| async move {
            let archived = srv
                .get_json_with("/api/project?archived=true", opencode_kit::project::parse_projects_wire_bytes)
                .await
                .ok()
                .map(|rows| {
                    rows.into_iter()
                        .filter_map(opencode_kit::project::WireProject::into_archived_id_and_directory)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if migrate_closed_projects_by_dir(s, &archived) {
                    Tracked::touch(&s.projects);
                    tx.instant();
                }
            }) as crate::jobs::Apply
        });
    }

    pub(crate) fn touch_project(&mut self, id: &str) {
        touch_project(self, id);
    }

    pub fn used_projects(&self) -> Vec<&Project> {
        used_projects(self)
    }

    pub fn last_used_project(&self) -> Option<&Project> {
        last_used_project(self)
    }

    pub fn other_projects(&self) -> Vec<&Project> {
        other_projects(self)
    }

    pub fn is_project_closed(&self, id: &str) -> bool {
        is_project_closed(self, id)
    }

    pub fn hide_project(&mut self, id: &str, tx: &mut Tx) {
        split::hide_project(self, id, tx);
    }

    /// Closes every open tab belonging to project `id` on `server` and hides the project from this
    /// client until it is used again (`closeProject`, `project-sessions.ts`, `opencode#69108`).
    pub fn close_project(&mut self, server: &ServerKey, id: &str, tx: &mut Tx) {
        split::close_project(self, server, id, tx);
    }

    /// Opens Settings directly to project `id` on `server` (`opencode#69108`).
    pub fn open_project_settings(&mut self, server: &ServerKey, id: &str, tx: &mut Tx) {
        split::open_project_settings(self, server, id, tx);
    }

    pub fn toggle_home_project(&mut self, id: &str, tx: &mut Tx) {
        split::toggle_home_project(self, id, tx);
    }

    pub fn clear_home_project(&mut self, tx: &mut Tx) {
        split::clear_home_project(self, tx);
    }

    pub fn project_at(&self, dir: &str) -> Option<&Project> {
        project_at(self, dir)
    }

    pub fn project_for_session(&self, s: &SessionInfo) -> Option<&Project> {
        project_for_session(self, s)
    }

    pub fn project_for_session_in(&self, s: &SessionInfo, dir: &str) -> Option<&Project> {
        opencode_feature_projects::project_for_session_in(self, s, dir)
    }

    pub fn open_project_dialog(&mut self, tx: &mut Tx) {
        split::open_project_dialog(self, false, tx);
    }

    pub fn open_project_dir(&mut self, raw_dir: &str, start_session: bool, tx: &mut Tx) {
        open_project_dir(self, raw_dir, start_session, tx);
    }

    pub(crate) fn apply_project_opened(
        &mut self,
        requested: &str,
        location: LocationInfo,
        projects: Vec<Project>,
        session: Option<SessionInfo>,
        tx: &mut Tx,
    ) {
        let opened_dir = clean_dir(if location.directory.is_empty() { &location.project_directory } else { &location.directory });
        let opened_root = clean_dir(if location.canonical.is_empty() { &opened_dir } else { &location.canonical });
        let pid = location.project_id.clone();
        let reply_server = crate::servers::runtime::active(self).clone();
        opencode_feature_projects::apply_project_opened(self, requested, location, projects, session, tx);
        // The worktree setting only applies to a known project, which a just-added folder is from here.
        if opencode_kit::path::same(self.draft_dir(), &opened_dir) {
            self.apply_default_destination();
        }
        let settings_matches = self.settings_open()
            && self.kernel.slots.get(&crate::settings::SETTINGS_PAGES).server.key == reply_server;
        if settings_matches
            && let crate::settings::pages::Page::Project(cur_dir, tab) =
                self.kernel.slots.get(&crate::settings::SETTINGS_PAGES).page.clone()
        {
            // Non-Git folders report `project_id == "global"` (rooted at `/`): keep `opened_dir`
            // instead of resolving `self.project("global")` to `/`.
            let target = if !pid.is_empty() && pid != "global" {
                self.project(&pid)
                    .map(|p| p.directory.clone())
                    .unwrap_or_else(|| if opened_root == "/" { opened_dir.clone() } else { opened_root.clone() })
            } else {
                opened_dir.clone()
            };
            if !target.is_empty()
                && ((!requested.is_empty() && opencode_kit::path::same(opencode_kit::path::trim(&cur_dir), opencode_kit::path::trim(requested)))
                    || opencode_kit::path::same(opencode_kit::path::trim(&cur_dir), opencode_kit::path::trim(&opened_dir))
                    || opencode_kit::path::same(opencode_kit::path::trim(&cur_dir), opencode_kit::path::trim(&target))
                    || (pid != "global" && opencode_kit::path::contains(&target, &cur_dir)))
            {
                let project_st = &mut self.kernel.slots.get_mut(&crate::settings::SETTINGS_PAGES).project;
                project_st.server = None;
                project_st.dir.clear();
                self.open_settings_page(crate::settings::pages::Page::Project(target, tab), tx);
            }
        }
    }

    pub fn home_selected(&self) -> Option<&Project> {
        home::selected(self)
    }

    pub fn home_selected_id(&self) -> Option<String> {
        home::selected_id(self)
    }

    pub(crate) fn import_session(&mut self, directory: &str, tx: &mut Tx) {
        split::import_session(self, directory, tx);
    }
}

pub(crate) fn before_open_project_dialog_impl(s: &mut App) -> bool {
    // Carry the palette's focus origin across both Open and Dispatching: closing the palette
    // returns focus to the composer before the command runs (`palette.ts:210-219`,
    // `dialog-machine.ts:20-27,167-181,229-253`, `workspaces/selection/picker.tsx:30-37,58-75`).
    let restore_composer = s.composer.focused
        || s.kernel.slots.get(&crate::switcher::SWITCHER).restore_composer()
        || s.composer_ext.pickers.open().is_some();
    s.close_picker(false);
    s.close_switcher(false);
    s.close_project_switcher(false);
    s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = None;
    crate::pill_menu::dismiss(s);
    s.composer.focused = false;
    restore_composer
}

pub(crate) fn open_folder_dialog_impl(options: FileDialogOptions, tx: &mut Tx, on_done: FolderDialogDone) {
    tx.open_folder(options, move |s: &mut App, result, tx| {
        on_done(s, result.map_err(|e| e.to_string()), tx);
    });
}

pub(crate) fn open_file_dialog_impl(options: FileDialogOptions, tx: &mut Tx, on_done: FileDialogDone) {
    tx.open_file(options, move |s: &mut App, result, tx| {
        on_done(s, result.map_err(|e| e.to_string()), tx);
    });
}

pub(crate) fn open_settings_project_impl(s: &mut App, dir: &str, tx: &mut Tx) {
    let dir = clean_dir(dir);
    if dir.is_empty() {
        return;
    }
    s.open_settings_page(
        crate::settings::pages::Page::Project(dir, crate::settings::pages::project::Tab::General),
        tx,
    );
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn spawn_job_impl(s: &mut App, job: ProjectsJob) {
    #[cfg(not(target_arch = "wasm32"))]
    use opencode_feature_projects::execute_local;
    use opencode_feature_projects::{apply_reply, execute_import, execute_remote};
    match job {
        ProjectsJob::ImportSession { attempt, payload, token } => {
            s.job_async(move |srv| async move {
                let reply = execute_import(&srv, attempt, payload, token).await;
                Box::new(move |s: &mut App, tx: &mut Tx| apply_reply(s, reply, tx)) as crate::jobs::Apply
            });
        }
        ProjectsJob::Remote { server, request } => {
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground_async(async move {
                let reply = execute_remote(&server, request).await;
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| apply_reply(s, reply, tx)));
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        ProjectsJob::Local { home, start, request } => {
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground(move || {
                let reply = execute_local(home, start, request);
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| apply_reply(s, reply, tx)));
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        ProjectsJob::Clone { attempt, url, target, control } => {
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground(move || {
                let env = crate::servers::sidecar::login_env();
                let reply = opencode_feature_projects::execute_clone(attempt, url, target, control, env);
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| apply_reply(s, reply, tx)));
            });
        }
    }
}

pub(crate) fn hide_project_impl(s: &mut App, id: &str, tx: &mut Tx) {
    let removed_dir = s.project(id).map(|p| p.directory.clone());
    let server = crate::plugin_host::services::session::server_id(crate::servers::runtime::active(s));
    opencode_feature_projects::hide_project(s, id, tx);
    rune::Tracked::touch(&s.projects);
    if let Some(dir) = removed_dir {
        crate::plugin_host::workspace_removed(&server, &dir);
    }
}

pub(crate) fn close_project_impl(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    let Some(proj_dir) = crate::servers::runtime::with_server(s, server, |s| s.project(id).map(|p| p.directory.clone())).flatten() else {
        return;
    };
    let target_key = opencode_servers::home::same_directory_key(&proj_dir);
    let matching_uids: Vec<String> = s
        .tabs
        .iter()
        .filter(|t| t.server == *server)
        .filter(|t| {
            let face = crate::view::tab_strip::face(s, t);
            face.project.is_some_and(|p| p.id == id || opencode_servers::home::same_directory_key(&p.directory) == target_key)
                || opencode_servers::home::same_directory_key(&t.directory) == target_key
        })
        .map(|t| t.uid())
        .collect();
    for uid in matching_uids {
        s.close_tab(&uid, tx);
    }
    crate::servers::runtime::with_server(s, server, |s| hide_project_impl(s, id, tx));
}

pub(crate) fn open_project_settings_impl(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    let Some(dir) = crate::servers::runtime::with_server(s, server, |s| s.project(id).map(|p| p.directory.clone())).flatten() else {
        return;
    };
    if *server != *crate::servers::runtime::active(s) {
        crate::servers::runtime::switch(s, server);
    }
    tx.instant();
    crate::settings::open_settings_on_server(
        s,
        server.clone(),
        crate::settings::pages::Page::Project(dir, crate::settings::pages::project::Tab::General),
        tx,
    );
}


/// Kernel feature registration for project tracking, Home, import, and remote directory picker.
pub struct ProjectsFeature;

impl Feature<App> for ProjectsFeature {
    fn id(&self) -> &'static str {
        "feature.projects"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&REMOTE_PICKER)
            .register_slot(&HOME_STATE);
        #[cfg(not(target_arch = "wasm32"))]
        builder.register_slot(&ADD_PROJECT);
        #[cfg(not(target_arch = "wasm32"))]
        builder.add_command(
            CommandEntry::<App>::from_key(
                "open-project",
                opencode_i18n::key!("command.project.open"),
                crate::commands::order::OPEN_PROJECT,
                |s, tx| s.open_project_dialog(tx),
            ),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "project.copyID",
                opencode_i18n::key!("command.project.copyID"),
                crate::commands::order::COPY_PROJECT,
                |s, tx| {
                    let id = s.active_session_id().and_then(|id| s.session(id)).map(|i| i.project.as_str().to_owned());
                    s.copy_id(id, tx);
                },
            )
            .when(|s| s.active_session_id().and_then(|id| s.session(id)).is_some_and(|i| !i.project.is_empty())),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(crate::view::home::browse::OVERLAY_ID)
                .with_is_open(|s| !matches!(s.kernel.slots.get(&HOME_STATE).browser, crate::view::home::browse::Browser::Closed))
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    crate::view::home::browse::view(s, p, cx)
                })
                .with_key(crate::view::home::browse::key)
                .above("overlay.add_menu")
                .with_dismiss(crate::view::home::browse::close),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new("overlay.home_projects")
                .with_is_open(|s| s.route == Route::Home && s.project_state.home_menu_open)
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    crate::view::home::home_projects_popover(s, p).into_iter().flatten().collect()
                })
                .above("overlay.worktree_picker"),
        );
        builder.register_escape_layer(EscapeLayer::new(
            "escape.home_menu",
            crate::overlays::escape_band::PAGE_POPOVER,
            |s| s.project_state.home_menu_open,
            |s, _, tx| {
                tx.instant();
                s.project_state.home_menu_open = false;
            },
        ));
        builder.register_overlay(
            OverlayRegistration::<App>::new(REMOTE_PICKER_OVERLAY_ID)
                .with_is_open(|s| split::is_open(s, Target::RemotePicker))
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    split::render(s, cx, Target::RemotePicker)
                })
                .above(crate::settings::PROVIDER_REMOVAL_OVERLAY_ID)
                .with_key(|s, ev, tx| split::key(s, ev, tx, Target::RemotePicker))
                .with_dismiss(|s, tx| split::dismiss(s, tx, Target::RemotePicker)),
        );
        #[cfg(not(target_arch = "wasm32"))]
        builder.register_overlay(
            OverlayRegistration::<App>::new(opencode_feature_projects::add_project::OVERLAY_ID)
                .with_is_open(|s| s.kernel.slots.get(&ADD_PROJECT).is_open())
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    opencode_feature_projects::add_project::view(s, p, cx)
                })
                .above(crate::settings::PROVIDER_REMOVAL_OVERLAY_ID)
                .after_key(REMOTE_PICKER_OVERLAY_ID)
                .with_key(|s, ev, tx| opencode_feature_projects::add_project::key(s, ev, tx))
                .with_dismiss(|s, tx| opencode_feature_projects::add_project::dismiss(s, tx)),
        );
        // Known/precaution: reads `checkout`, `servers::runtime::sidecar_stamp`, and listed server state.
        builder
            .schedule(crate::tick::stage::INGEST_SERVERS, "projects.home", |s, _, tx| {
                split::poll_projects(s, tx) | home::poll(s, tx)
            })
            .after("servers.health");
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("remote-folders", |s| opencode_feature_projects::remote_picker::open_preview(s)),
    ("add-project", |s| s.open_project_dialog(&mut Tx::default())),
    ("add-project-error", |s| {
        s.open_project_dialog(&mut Tx::default());
        opencode_feature_projects::add_project::submit(s, &mut Tx::default());
    }),
]);
