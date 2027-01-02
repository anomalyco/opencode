//! Opening and tracking projects (`⌘O`, `/api/location`, `/api/project`), Home across servers
//! ([`home`]), session JSON import ([`import`]), and the remote directory picker dialog
//! ([`remote_picker`]).
//!
//! All state transitions, project queries, Home polling, import flows, and remote directory
//! picker operations run on non-generic `&dyn ProjectsHost` / `&mut dyn ProjectsHost`. Thin
//! `H: ProjectsHost + 'static` generic wrappers exist strictly on `rune::El` view callbacks.

#![forbid(unsafe_code)]

pub mod home;
pub mod host;
pub mod import;
pub mod jobs;
pub mod remote_picker;
mod seed;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use opencode_kit::client::{DEFAULT_SERVER, Write};
use opencode_kit::model::{LocationInfo, OptParentId, OptTimestamp, Project, ProjectIcon, SessionInfo, SessionOutcome, SharedStr, intern_agent_opt, intern_directory, intern_model_opt, intern_project};
use opencode_kit::path;
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx};
use serde_json::{Map, Value, json};

pub use host::{
    DefaultSelection, FileDialogDone, FolderDialogDone, ListedServer, ProjectsHost, TabSummary, on_server,
};
#[cfg(not(target_arch = "wasm32"))]
pub use jobs::execute_local;
pub use jobs::{
    ProjectsJob, ProjectsReply, RemoteRequest, apply_import_reply, apply_remote_reply, apply_reply,
    execute_import, execute_job, execute_remote,
};
pub use seed::{
    ProjectSeed, SavedProjects, adopt_closed_project_ids, has_unresolved_closed_projects,
    init_used_projects, migrate_closed_projects_by_dir,
};

use host::storage_update_host;

/// Overlay stack identifier for the remote directory picker dialog (`opencode_kernel::OverlayStack`).
pub const REMOTE_PICKER_OVERLAY_ID: &str = "dialog.remote_picker";

/// Window-scoped project/sidebar UI state (everything except per-server `used` project IDs).
#[derive(Default)]
pub struct ProjectsInner {
    /// The folder whose registration owns the draft's location lookup.
    registration: Registration,
    /// Whether Home's compact project filter popover is open.
    pub home_menu_open: bool,
    /// The narrow Home's projects dropdown's width: its popover takes it (`sameWidth`).
    pub trigger_w: f32,
    /// Import session (`import`).
    pub import: import::Import,
    /// Counter for sessions opened in fixture mode.
    opened: u32,
    /// The retired Projects sidebar's saved state (`sidebar.organize`): kept so Home's lists
    /// keep project order and older builds round-trip cleanly.
    pub organize_collapsed: bool,
    pub organize_expanded: HashSet<String>,
    pub organize_order: BTreeMap<String, Vec<String>>,
}

#[derive(Default)]
enum Registration {
    #[default]
    Idle,
    Opening { server: ServerKey, directory: String },
}

enum RegistrationEvent<'a> {
    Started { server: ServerKey, directory: String },
    Finished { server: ServerKey, requested: &'a str },
}

impl ProjectsInner {
    pub fn registering(&self, key: &ServerKey, dir: &str) -> bool {
        matches!(&self.registration, Registration::Opening { server, directory } if server == key && path::same(directory, dir))
    }

    fn step_registration(&mut self, event: RegistrationEvent<'_>) {
        match event {
            RegistrationEvent::Started { server, directory } => self.registration = Registration::Opening { server, directory },
            RegistrationEvent::Finished { server, requested } if self.registering(&server, requested) => self.registration = Registration::Idle,
            RegistrationEvent::Finished { .. } => {}
        }
    }
}

pub fn registration_finished(host: &mut dyn ProjectsHost, requested: &str) {
    let server = host.active_server();
    host.project_state_mut().step_registration(RegistrationEvent::Finished { server, requested });
}

/// Per-server `used` project IDs and window-scoped sidebar/Home project state, split into two
/// [`Tracked`] cells so per-server checkout swaps trade `used` with `std::mem::swap` without
/// bumping window-scoped UI state.
#[derive(Default)]
pub struct ProjectsState {
    /// Projects this client has opened or used, most recent first.
    pub used: Tracked<Vec<String>>,
    /// Projects closed from this client until used again (`server.closedProjectIDs`, `opencode#69108`).
    pub closed: Tracked<Vec<String>>,
    state: Tracked<ProjectsInner>,
}

impl Deref for ProjectsState {
    type Target = ProjectsInner;
    #[inline]
    fn deref(&self) -> &ProjectsInner {
        &self.state
    }
}

impl DerefMut for ProjectsState {
    #[inline]
    fn deref_mut(&mut self) -> &mut ProjectsInner {
        &mut self.state
    }
}

impl ProjectsState {
    /// Per-window cell ID of the sidebar/organize/Home project state.
    #[inline]
    pub fn state_id(&self) -> u64 { Tracked::id(&self.state) }

    /// Monotonic write version of the window-scoped sidebar/organize/Home project state.
    #[inline]
    pub fn state_version(&self) -> u64 {
        Tracked::version(&self.state)
    }

    /// Untracked read of the window-scoped sidebar/organize/Home project state.
    #[inline]
    pub fn state_untracked(&self) -> &ProjectsInner {
        Tracked::untracked(&self.state)
    }

    /// Untracked hash of the fields read by [`home::sync`] (`used`), so Home's sync stamp does
    /// not churn when per-server swaps restore identical values.
    pub fn home_sync_stamp(&self) -> u64 {
        let mut h = DefaultHasher::new();
        Tracked::untracked(&self.used).hash(&mut h);
        h.finish()
    }
}

pub fn clean_dir(raw: &str) -> String {
    path::trim(raw.trim()).to_owned()
}

pub fn folder_name(dir: &str) -> String {
    Some(path::basename(dir)).filter(|n| !n.is_empty()).unwrap_or(dir).to_owned()
}

fn synthetic_project_id(dir: &str) -> String {
    let mut h = DefaultHasher::new();
    dir.hash(&mut h);
    format!("local_{:016x}", h.finish())
}

/// Computes Desktop's `server.usedProjectIDs` scope key (`packages/app/src/runtime/server/scope.ts:25-30`).
fn used_projects_scope(host: &dyn ProjectsHost, server_base: &str) -> String {
    let active = host.active_server();
    if !active.is_sidecar() {
        return active.scope().to_string();
    }
    let own = host.own_server_base();
    let key = if own.as_deref() == Some(server_base) || server_base == DEFAULT_SERVER {
        ServerKey::sidecar()
    } else {
        ServerKey::new(server_base)
    };
    key.scope().to_string()
}

/// Reads saved closed project IDs for `server_base` from `opencode.global.dat` (`server.closedProjectIDs`).
pub fn load_closed_projects(host: &dyn ProjectsHost, server_base: &str) -> Vec<String> {
    let Some(v) = host.storage_read_json(home::GLOBAL, "server") else { return Vec::new() };
    let Some(list) = v["closedProjectIDs"].get(used_projects_scope(host, server_base)).and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()
}

/// Reads persisted `server.usedProjectIDs` for `server_base` without including in-memory fallbacks.
pub(crate) fn load_persisted_used_projects(host: &dyn ProjectsHost, server_base: &str) -> HashSet<String> {
    let Some(v) = host.storage_read_json(home::GLOBAL, "server") else { return HashSet::new() };
    let Some(list) = v["usedProjectIDs"].get(used_projects_scope(host, server_base)).and_then(Value::as_array) else {
        return HashSet::new();
    };
    list.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()
}

/// Marks project `id` as used most recently by this client and saves the list in live mode.
pub fn touch_project(host: &mut dyn ProjectsHost, id: &str) {
    if id.is_empty() || host.project(id).is_some_and(is_global_sentinel) {
        return;
    }
    let now = host.now_ms();
    if let Some(idx) = host.projects().iter().position(|p| p.id == id)
        && host.projects()[idx].active < now
    {
        host.set_project_active(idx, now);
    }
    let (already_first, has_closed) = {
        let state = host.project_state();
        let used = Tracked::untracked(&state.used);
        (
            used.first().map(String::as_str) == Some(id) && !used[1..].iter().any(|x| x == id),
            !Tracked::untracked(&state.closed).is_empty(),
        )
    };
    let (was_closed, reopen_ids) = if has_closed {
        let reopen_ids: HashSet<String> = if let Some(dir) = host
            .project(id)
            .map(|p| opencode_servers::home::same_directory_cow(&p.directory))
        {
            host.projects()
                .iter()
                .filter(|p| {
                    p.id != id && opencode_servers::home::same_directory_cow(&p.directory) == dir
                })
                .map(|p| p.id.clone())
                .collect()
        } else {
            HashSet::new()
        };
        let closed = Tracked::untracked(&host.project_state().closed);
        let was_closed = closed.iter().any(|x| x == id || reopen_ids.contains(x));
        (was_closed, reopen_ids)
    } else {
        (false, HashSet::new())
    };
    if !already_first || was_closed {
        let st = host.project_state_mut();
        if !already_first {
            st.used.retain(|x| x != id);
            st.used.insert(0, id.to_owned());
        }
        if was_closed {
            st.closed.retain(|x| x != id && !reopen_ids.contains(x));
        }
        save_used_projects(host);
    }
}

/// Persists `project_state.used` and `project_state.closed` to `opencode.global.dat`
/// (`server.usedProjectIDs` and `server.closedProjectIDs`) when live and persistence is enabled.
pub fn save_used_projects(host: &mut dyn ProjectsHost) {
    let Some(base) = host.live_server().map(|s| s.base.clone()) else { return };
    if !host.persists() {
        return;
    }
    let scope = used_projects_scope(host, &base);
    let ids = host.project_state().used.to_vec();
    let closed_ids = host.project_state().closed.to_vec();
    storage_update_host(host, home::GLOBAL, "server", |m| {
        let used = m.entry("usedProjectIDs").or_insert_with(|| Value::Object(Map::new()));
        if let Some(used) = used.as_object_mut() {
            used.insert(scope.clone(), json!(ids));
        }
        let closed = m.entry("closedProjectIDs").or_insert_with(|| Value::Object(Map::new()));
        if let Some(closed) = closed.as_object_mut() {
            closed.insert(scope, json!(closed_ids));
        }
    });
}

/// Persists only `project_state.closed` (`server.closedProjectIDs`) so migrating superseded closed
/// IDs never commits an in-memory `StaleFallback` `used` list.
pub(crate) fn save_closed_projects(host: &mut dyn ProjectsHost) {
    let Some(base) = host.live_server().map(|s| s.base.clone()) else { return };
    if !host.persists() {
        return;
    }
    let scope = used_projects_scope(host, &base);
    let closed_ids = host.project_state().closed.to_vec();
    storage_update_host(host, home::GLOBAL, "server", |m| {
        let closed = m.entry("closedProjectIDs").or_insert_with(|| Value::Object(Map::new()));
        if let Some(closed) = closed.as_object_mut() {
            closed.insert(scope, json!(closed_ids));
        }
    });
}

/// Whether project `id` is closed on the active server until used again (`opencode#69108`).
pub fn is_project_closed(host: &dyn ProjectsHost, id: &str) -> bool {
    !id.is_empty() && host.project_state().closed.iter().any(|c| c == id)
}

/// Deterministic project recency order matching the server (`desc(time_active), asc(id)`),
/// breaking ties on shared IDs (such as `"global"`) by normalized directory then raw path.
#[inline]
pub fn cmp_projects(a: &Project, b: &Project) -> Ordering {
    cmp_projects_at(a, a.active, b, b.active)
}

/// Like [`cmp_projects`], comparing caller-supplied activity timestamps first (for example
/// `latest_session.max(project.active)`) before falling back to `active`, `id`, and directory.
#[inline]
pub fn cmp_projects_at(a: &Project, a_active: i64, b: &Project, b_active: i64) -> Ordering {
    b_active
        .cmp(&a_active)
        .then_with(|| b.active.cmp(&a.active))
        .then_with(|| a.id.cmp(&b.id))
        .then_with(|| {
            let da = opencode_servers::home::same_directory_cow(&a.directory);
            let db = opencode_servers::home::same_directory_cow(&b.directory);
            str::cmp(&da, &db)
        })
        .then_with(|| a.directory.cmp(&b.directory))
}

/// Whether two [`Project`] rows represent the same project entry on a server.
///
/// Named/VCS projects match by `id`; shared `"global"` and empty-ID entries also compare by
/// normalized directory so distinct folders never overwrite or alias each other.
#[inline]
pub fn same_project_entry(a: &Project, b: &Project) -> bool {
    a.id == b.id
        && ((!a.id.is_empty() && a.id != "global")
            || opencode_servers::home::same_directory_cow(&a.directory)
                == opencode_servers::home::same_directory_cow(&b.directory))
}

/// Matches `ACTIVATE_INTERVAL` (`60_000` ms) in `packages/core/src/project.ts`: the window in
/// which the server throttles consecutive `Project.activate` writes.
const ACTIVATE_INTERVAL_MS: i64 = 60_000;

/// Keeps each incoming project's `active` timestamp monotonic with `existing` within
/// [`ACTIVATE_INTERVAL_MS`] so throttled server `Project.activate` writes and stale metadata
/// events do not snap a recently touched project backward, while larger drops (such as a client
/// clock ahead of the server or a same-identity reset/recreation) reconcile to the server value.
pub fn preserve_project_activity(existing: &[Project], incoming: &mut [Project]) {
    if existing.is_empty() || incoming.is_empty() {
        return;
    }
    for next in incoming {
        if next.active <= 0 {
            continue;
        }
        if let Some(prev_active) = existing
            .iter()
            .filter(|old| same_project_entry(old, next))
            .map(|old| old.active)
            .max()
            && prev_active > next.active
            && prev_active.saturating_sub(next.active) <= ACTIVATE_INTERVAL_MS
        {
            next.active = prev_active;
        }
    }
}

/// Whether `p` is the server's internal `"global"` pseudo-project rooted at the filesystem root
/// (a legacy row with `worktree = "/"`, `C:\` or a UNC share root). It is not a folder the user
/// opened, so project lists never show it and touching it is a no-op (`opencode#77180`); its
/// sessions still resolve to their real project by directory.
pub fn is_global_sentinel(p: &Project) -> bool {
    p.id == "global" && is_root_path(&p.directory)
}

/// Whether `path` is a filesystem root: POSIX `/`, a Windows drive root (`C:` or `C:\`), or a
/// UNC share root (`\\server\share`), ignoring trailing separators.
fn is_root_path(path: &str) -> bool {
    let path = path.trim_end_matches(['/', '\\']);
    if path.is_empty() {
        return true;
    }
    let bytes = path.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    let Some(rest) = path.strip_prefix("\\\\").or_else(|| path.strip_prefix("//")) else {
        return false;
    };
    let mut parts = rest.split(['/', '\\']);
    parts.next().is_some_and(|s| !s.is_empty())
        && parts.next().is_some_and(|s| !s.is_empty())
        && parts.next().is_none()
}

/// All projects on the server, most recently active first, one per directory
/// (`projects.unique()` in `packages/app/src/runtime/server/runtime.tsx`), without the
/// [`is_global_sentinel`] row.
pub fn unique_projects(host: &dyn ProjectsHost) -> Vec<&Project> {
    let mut by_activity: Vec<&Project> = host.projects().iter().filter(|p| !is_global_sentinel(p)).collect();
    by_activity.sort_by(|a, b| cmp_projects(a, b));
    let mut seen_dirs = HashSet::new();
    by_activity
        .into_iter()
        .filter(|p| seen_dirs.insert(opencode_servers::home::same_directory_key(&p.directory)))
        .collect()
}

/// Projects this client has used, in the server's order (most recently active first), one per
/// directory: using any project of a folder lists that folder's current one
/// (`projects.used()` in `runtime/server/runtime.tsx`).
pub fn used_projects(host: &dyn ProjectsHost) -> Vec<&Project> {
    let projects = host.projects();
    let used_dirs: HashSet<String> = host
        .project_state()
        .used
        .iter()
        .filter_map(|id| projects.iter().find(|p| &p.id == id && !is_global_sentinel(p)))
        .map(|p| opencode_servers::home::same_directory_key(&p.directory))
        .collect();
    unique_projects(host)
        .into_iter()
        .filter(|p| used_dirs.contains(&opencode_servers::home::same_directory_key(&p.directory)))
        .collect()
}

/// The project this client used last (`projects.last()`, the `lastProjectID` each touch sets),
/// whatever the server's activity order says since.
pub fn last_used_project(host: &dyn ProjectsHost) -> Option<&Project> {
    let projects = host.projects();
    host.project_state().used.iter().find_map(|id| projects.iter().find(|p| &p.id == id && !is_global_sentinel(p)))
}

/// Server projects this client hasn't added or has hidden from its used list.
pub fn other_projects(host: &dyn ProjectsHost) -> Vec<&Project> {
    let used_dirs: HashSet<String> = used_projects(host).into_iter().map(|p| opencode_servers::home::same_directory_key(&p.directory)).collect();
    let mut seen = HashSet::new();
    host.projects()
        .iter()
        .filter(|p| {
            if is_global_sentinel(p) {
                return false;
            }
            let d = opencode_servers::home::same_directory_key(&p.directory);
            !used_dirs.contains(&d) && seen.insert(d)
        })
        .collect()
}

/// Returns Home's active checkout directory on `server` when it matches `project` or one of its
/// known secondary checkouts/sandboxes (comparing by `same_directory_key`).
fn selected_checkout_for_project(host: &dyn ProjectsHost, server: &ServerKey, project: &Project) -> Option<String> {
    let sel = home::selection(host);
    if sel.server.as_ref() != Some(server) {
        return None;
    }
    let selected_dir = sel.directory?;
    let sel_key = opencode_servers::home::same_directory_key(&selected_dir);
    if opencode_servers::home::same_directory_key(&project.directory) == sel_key
        || host.has_worktree_at(project, path::trim(selected_dir.trim()))
        || opencode_kit::project::project_sandboxes(&project.id)
            .iter()
            .any(|d| opencode_servers::home::same_directory_key(d) == sel_key)
    {
        return Some(selected_dir);
    }
    None
}

/// Removes project `id` from this client's used list (`HomeProjects` Close); the server keeps it.
/// Clears Home's selection back to all projects on the active server if the hidden project (or one
/// of its secondary checkouts) was selected.
pub fn hide_project(host: &mut dyn ProjectsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    let active_server = host.active_server();
    let (dir, was_selected) = {
        let h: &dyn ProjectsHost = host;
        let project = h.project(id);
        let dir = project.map(|p| opencode_servers::home::same_directory_key(&p.directory));
        let was_selected = project.is_some_and(|p| selected_checkout_for_project(h, &active_server, p).is_some());
        (dir, was_selected)
    };
    let drop_ids: HashSet<String> = host
        .projects()
        .iter()
        .filter(|p| p.id == id || dir.as_deref().is_some_and(|d| opencode_servers::home::same_directory_key(&p.directory) == d))
        .map(|p| p.id.clone())
        .collect();
    {
        let st = host.project_state_mut();
        st.used.retain(|x| !drop_ids.contains(x) && x != id);
        for cid in drop_ids.iter().map(String::as_str).chain(std::iter::once(id)) {
            if !cid.is_empty() && !st.closed.iter().any(|x| x == cid) {
                st.closed.push(cid.to_owned());
            }
        }
        st.home_menu_open = false;
    }
    save_used_projects(host);
    if was_selected {
        home::focus(host, &active_server);
    }
}

/// A Home project row: selects project `id` of the server the window works against, or, when
/// it's selected, goes back to all of the server's projects (`project.toggled`, matching
/// `packages/app/src/shell/layout/helpers.ts:15-23`).
pub fn toggle_home_project(host: &mut dyn ProjectsHost, id: &str, tx: &mut Tx) {
    tx.instant();
    let server = host.active_server();
    let dir = {
        let h: &dyn ProjectsHost = host;
        h.project(id)
            .map(|p| selected_checkout_for_project(h, &server, p).unwrap_or_else(|| p.directory.clone()))
    };
    if let Some(dir) = dir {
        home::toggle(host, &server, &dir);
    }
    host.project_state_mut().home_menu_open = false;
}

/// All projects: Home focuses the server it shows (`server.focused`).
pub fn clear_home_project(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    tx.instant();
    let server = home::server(host);
    home::focus(host, &server);
    host.project_state_mut().home_menu_open = false;
}

/// Resolves the project that owns `dir`: exact root or worktree sandbox first, then longest
/// containing project root.
pub fn project_at<'a>(host: &'a dyn ProjectsHost, dir: &str) -> Option<&'a Project> {
    if path::is_scratch(dir) { return None; }
    project_exactly_at(host, dir, "").or_else(|| {
        // An explicitly chosen nested repo shouldn't briefly wear its parent's name.
        if host.project_state().state_untracked().registering(&host.active_server(), dir) {
            return None;
        }
        project_containing(host, dir)
    })
}

/// Resolves a session's project (`projectForSession` in Desktop): a project rooted exactly at
/// its directory first (so `"global"` folders and moved repos whose sessions keep an old
/// project ID resolve as the server does now), then `session.project`, and only then a
/// project whose root merely contains the directory, so a parent folder like `~/code` that
/// was once opened never claims every repo under it.
pub fn project_for_session<'a>(host: &'a dyn ProjectsHost, s: &SessionInfo) -> Option<&'a Project> {
    project_for_session_in(host, s, &s.directory)
}

/// Like [`project_for_session`], resolving against an explicit `dir` (such as a starting
/// session's queued directory). Matches `sessionProject` / `SessionLocation`
/// (`packages/app/src/session/model.ts:129-135`, `session-identity-header.tsx:131-135`,
/// `opencode#67144`): a `"global"` project only matches when its root equals `dir`.
pub fn project_for_session_in<'a>(host: &'a dyn ProjectsHost, s: &SessionInfo, dir: &str) -> Option<&'a Project> {
    if s.project.starts_with("scratch-") || path::is_scratch(dir) { return None; }
    let by_id = || (!s.project.is_empty() && s.project != "global").then(|| host.project(&s.project)).flatten();
    project_exactly_at(host, dir, &s.project)
        .or_else(by_id)
        .or_else(|| project_containing(host, dir))
}

/// The project rooted at `dir` (preferred) or with it as a sandbox/worktree, preferring `id` when several match.
fn project_exactly_at<'a>(host: &'a dyn ProjectsHost, dir: &str, id: &str) -> Option<&'a Project> {
    let dir = path::trim(dir.trim());
    if dir.is_empty() {
        return None;
    }
    // Prefer an explicit `id` match, then an exact checkout root, and only then a worktree/sandbox
    // match so a more-recently-active project listing `dir` as a worktree cannot claim a folder
    // registered as its own project.
    let exact = |p: &&Project| path::same(path::trim(&p.directory), dir);
    let worktree = |p: &&Project| host.has_worktree_at(p, dir);
    host.project(id)
        .filter(|p| exact(p) || worktree(p))
        .or_else(|| host.projects().iter().find(exact))
        .or_else(|| host.projects().iter().find(worktree))
}

fn project_containing<'a>(host: &'a dyn ProjectsHost, dir: &str) -> Option<&'a Project> {
    let dir = clean_dir(dir);
    // `"global"` (often rooted at `/`) never claims subdirectories (`session/model.ts:135`, `workspaces/paths.ts:96`, `opencode#67144`).
    host.projects()
        .iter()
        .filter(|p| p.id != "global" && path::contains(&p.directory, &dir))
        .max_by_key(|p| p.directory.len())
}

/// Opens the project folder chooser (`⌘O`, "Open project") for the active server — the native OS
/// folder dialog when the server shares this computer's filesystem, or [`remote_picker`] otherwise
/// (WSL, SSH, remote HTTP, or another loopback port) — registers the chosen folder without eagerly
/// creating a blank server session, and opens a Draft tab in it
/// (`packages/app/src/workspaces/selection/picker.tsx:29-76`).
pub fn open_project_dialog(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    open_project_dialog_mode(host, false, tx);
}

/// Like [`open_project_dialog`], keeping Settings open while picking and navigating to the chosen
/// project's General settings page after picking (Settings › Projects › `+ Add project`).
pub fn open_project_dialog_in_settings(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    open_project_dialog_mode(host, true, tx);
}

fn open_project_dialog_mode(host: &mut dyn ProjectsHost, stay_in_settings: bool, tx: &mut Tx) {
    tx.instant();
    let server = host.active_server();
    let restore_composer = !stay_in_settings && host.before_open_project_dialog();
    host.project_state_mut().home_menu_open = false;
    let title: String = opencode_i18n::t!("command.project.open").into();
    let target = server.clone();
    let on_pick: remote_picker::OnPick = Rc::new(move |h, dir, tx| {
        tx.instant();
        if h.active_server() != target {
            h.switch_server(&target);
        }
        open_project_dir(h, &dir, false, tx);
        if stay_in_settings {
            h.open_settings_project(&dir, tx);
        } else {
            if h.settings_open() {
                h.close_settings();
            }
            h.open_draft_in(&target, &dir, tx);
        }
    });
    let on_cancel: Option<remote_picker::OnCancel> = restore_composer.then(|| {
        Rc::new(|h: &mut dyn ProjectsHost, _tx: &mut Tx| {
            h.restore_composer_focus();
        }) as remote_picker::OnCancel
    });
    remote_picker::pick_settling(host, &server, title, tx, on_pick, on_cancel);
}

/// Adds `raw_dir` as a project and, when `start_session` is true, opens a new session in it.
pub fn open_project_dir(host: &mut dyn ProjectsHost, raw_dir: &str, start_session: bool, tx: &mut Tx) {
    let _ = try_open_project_dir(host, raw_dir, start_session, tx);
}

/// Like [`open_project_dir`], returning `false` if the directory was empty or the live server
/// write could not be queued (so Home's `Adding::Waiting` settles immediately instead of sticking).
pub fn try_open_project_dir(host: &mut dyn ProjectsHost, raw_dir: &str, start_session: bool, tx: &mut Tx) -> bool {
    let dir = clean_dir(raw_dir);
    if dir.is_empty() {
        return false;
    }
    host.set_draft_dir(dir.clone());
    if host.is_live() && !host.is_stage() {
        if host.write_server(Write::OpenProject { directory: dir.clone(), start_session }) {
            let server = host.active_server();
            host.project_state_mut().step_registration(RegistrationEvent::Started { server, directory: dir });
            host.set_status("Opening project…".into());
            return true;
        }
        return false;
    }
    tx.instant();
    let id = ensure_local_project(host, &dir, None);
    let resolved = host.project(&id).map_or_else(|| dir.clone(), |p| p.directory.clone());
    touch_project(host, &id);
    home::note_project_opened(host, &dir, &dir, &resolved, tx);
    host.sort_projects();
    if start_session {
        let ses = make_fixture_session(host, &id, &dir);
        let sid = ses.id.clone();
        host.ensure_transcript(&sid);
        if let Some(sessions) = host.sessions_mut() {
            sessions.insert(0, ses);
        }
        host.sort_projects();
        host.open_session_now(&sid, tx);
    }
    true
}

/// Applies `Incoming::ProjectOpened` from the server write worker.
pub fn apply_project_opened(
    host: &mut dyn ProjectsHost,
    requested: &str,
    location: LocationInfo,
    mut projects: Vec<Project>,
    session: Option<SessionInfo>,
    tx: &mut Tx,
) {
    tx.instant();
    registration_finished(host, requested);
    preserve_project_activity(host.projects(), &mut projects);
    *host.projects_mut() = projects;
    let dir = clean_dir(if location.directory.is_empty() { &location.project_directory } else { &location.directory });
    let root = clean_dir(if location.canonical.is_empty() { &dir } else { &location.canonical });
    let project_id = if !location.project_id.is_empty()
        && location.project_id != "global"
        && host.projects().iter().any(|p| p.id == location.project_id)
    {
        location.project_id.clone()
    } else {
        ensure_local_project(host, if root == "/" { &dir } else { &root }, Some(&location.project_id))
    };
    // Register secondary checkouts (e.g. a second clone sharing the same Git project ID) on the
    // project's checkout root rather than collapsing them onto the canonical primary worktree.
    let checkout_root = if location.project_id != "global" && project_id != "global" {
        let proj_dir = clean_dir(&location.project_directory);
        if proj_dir.is_empty() || proj_dir == "/" { dir.clone() } else { proj_dir }
    } else {
        dir.clone()
    };
    if !dir.is_empty()
        && !checkout_root.is_empty()
        && host
            .project(&project_id)
            .is_some_and(|p| !path::same(path::trim(&p.directory), path::trim(&checkout_root)))
    {
        opencode_kit::project::add_project_sandbox(&project_id, checkout_root.clone());
    }
    // The picker already installed the draft. Only adopt a canonicalized path if the
    // user is still on that folder; a late reply mustn't reset a later choice.
    if !dir.is_empty() && dir != requested && path::same(host.draft_dir(), requested) {
        host.set_draft_dir(dir.clone());
    }
    let resolved = host
        .project(&project_id)
        .map_or_else(|| if root == "/" { dir.clone() } else { root.clone() }, |p| p.directory.clone());
    touch_project(host, &project_id);
    home::note_project_opened(host, requested, &checkout_root, &resolved, tx);
    let server_label = host
        .live_server()
        .map(|s| s.base.trim_start_matches("http://").to_owned())
        .unwrap_or_else(|| DEFAULT_SERVER.trim_start_matches("http://").to_owned());
    host.set_status(format!("Live · {server_label}"));
    if let Some(mut info) = session {
        if info.project.is_empty() || info.project == "global" {
            info.project = intern_project(&project_id);
        }
        if info.directory.is_empty() {
            info.directory = intern_directory(&dir);
        }
        let sid = info.id.clone();
        host.ensure_transcript(&sid);
        if let Some(sessions) = host.sessions_mut() {
            match sessions.iter_mut().find(|s| s.id == sid) {
                Some(old) => *old = info,
                None => sessions.insert(0, info),
            }
        }
        host.sort_projects();
        host.open_session_now(&sid, tx);
    } else {
        host.sort_projects();
    }
}

fn ensure_local_project(host: &mut dyn ProjectsHost, dir: &str, preferred_id: Option<&str>) -> String {
    if let Some(existing) = project_at(host, dir) {
        return existing.id.clone();
    }
    let id = preferred_id
        .filter(|id| !id.is_empty() && *id != "global")
        .map(str::to_owned)
        .unwrap_or_else(|| synthetic_project_id(dir));
    let name = folder_name(dir);
    let active = host.now_ms();
    host.projects_mut().push(Project {
        id: id.clone(),
        name,
        directory: dir.to_owned(),
        active,
        icon: ProjectIcon::default(),
    });
    id
}

fn make_fixture_session(host: &mut dyn ProjectsHost, project_id: &str, directory: &str) -> SessionInfo {
    let opened = {
        let st = host.project_state_mut();
        st.opened += 1;
        st.opened
    };
    let selection = host.default_selection();
    let now = host.now_ms();
    SessionInfo {
        id: SharedStr::from(format!("ses_fxopen{opened:04}aaaaaaaaaaaaaa")),
        parent: OptParentId::NONE,
        project: intern_project(project_id),
        title: Box::default(),
        directory: intern_directory(directory),
        updated: now,
        model: intern_model_opt(selection.model),
        cost: 0.0,
        idle: OptTimestamp::NONE,
        viewed: OptTimestamp::some(now),
        agent: intern_agent_opt(&selection.agent),
        created: now,
        outcome: SessionOutcome::None,
        cold: None,
        ..Default::default()
    }
}
