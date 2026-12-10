//! Project and location parsing (`/api/project`, `/api/location`).
//!
//! `Project` keeps its five fields so existing callers construct it unchanged; a project's extra
//! worktree directories (`sandboxes`) live alongside it by project id, like `user_files`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use serde_json::Value;

use crate::model::{Project, ProjectIcon};

/// What `GET /api/location` resolves a folder to: the folder itself, and the project it belongs
/// to (`project.id`, its checkout `project.directory`, and `project.canonical`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocationInfo {
    pub directory: String,
    pub project_id: String,
    pub project_directory: String,
    pub canonical: String,
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or("").to_owned()
}

fn int_of(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0)
}

static SANDBOX_VERSION: AtomicU64 = AtomicU64::new(0);

static SANDBOX_STORE: OnceLock<Mutex<HashMap<String, crate::path::Directories>>> = OnceLock::new();
static GIT_STORE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
static META_STORE: OnceLock<Mutex<HashMap<String, ProjectMeta>>> = OnceLock::new();
static VCS_STORE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
static PROJECT_VCS_STORE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

fn sandbox_store() -> &'static Mutex<HashMap<String, crate::path::Directories>> {
    SANDBOX_STORE.get_or_init(Default::default)
}

fn bool_map_bytes(cell: &OnceLock<Mutex<HashMap<String, bool>>>) -> usize {
    let Some(lock) = cell.get() else { return 0 };
    let map = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut total = map.capacity().saturating_mul(size_of::<String>() + size_of::<bool>() + 1);
    for k in map.keys() {
        total = total.saturating_add(k.capacity());
    }
    total
}

pub(crate) fn estimated_bytes() -> usize {
    let mut total = bool_map_bytes(&GIT_STORE)
        .saturating_add(bool_map_bytes(&VCS_STORE))
        .saturating_add(bool_map_bytes(&PROJECT_VCS_STORE));
    if let Some(lock) = SANDBOX_STORE.get() {
        let map = lock.lock().unwrap_or_else(PoisonError::into_inner);
        total = total.saturating_add(
            map.capacity()
                .saturating_mul(size_of::<String>() + size_of::<crate::path::Directories>() + 1),
        );
        for (id, dirs) in map.iter() {
            total = total
                .saturating_add(id.capacity())
                .saturating_add(dirs.estimated_bytes());
        }
    }
    if let Some(lock) = META_STORE.get() {
        let map = lock.lock().unwrap_or_else(PoisonError::into_inner);
        total = total.saturating_add(
            map.capacity()
                .saturating_mul(size_of::<String>() + size_of::<ProjectMeta>() + 1),
        );
        for (id, meta) in map.iter() {
            total = total
                .saturating_add(id.capacity())
                .saturating_add(meta.name.capacity())
                .saturating_add(meta.start.capacity());
        }
    }
    total
}

/// Monotonic version bumped whenever [`set_project_sandboxes`] changes a project's worktree list.
pub fn project_sandboxes_version() -> u64 {
    SANDBOX_VERSION.load(Ordering::Acquire)
}

/// Non-canonical worktree directories the server reported on project `id` (`sandboxes`).
pub fn project_sandboxes(id: &str) -> Vec<String> {
    sandbox_store().lock().unwrap_or_else(PoisonError::into_inner).get(id).map(|dirs| dirs.as_slice().to_vec()).unwrap_or_default()
}

/// Membership for project resolution, without copying or scanning the picker inventory.
pub fn project_has_sandbox(id: &str, directory: &str) -> bool {
    sandbox_store().lock().unwrap_or_else(PoisonError::into_inner).get(id).is_some_and(|dirs| dirs.contains(directory))
}

/// The first matching sandbox in server spelling; only that directory is copied.
pub fn project_sandbox_at(id: &str, directory: &str) -> Option<String> {
    sandbox_store().lock().unwrap_or_else(PoisonError::into_inner).get(id)?.get(directory).map(str::to_owned)
}

/// Records the non-canonical worktree directories for project `id`.
pub fn set_project_sandboxes(id: &str, sandboxes: Vec<String>) {
    if id.is_empty() {
        return;
    }
    let dirs_for_vcs = sandboxes.clone();
    let changed = {
        let mut store = sandbox_store().lock().unwrap_or_else(PoisonError::into_inner);
        if sandboxes.is_empty() {
            store.remove(id).is_some()
        } else if store.get(id).is_some_and(|old| old.as_slice() == sandboxes) {
            false
        } else {
            store.insert(id.to_owned(), sandboxes.into());
            true
        }
    };
    if !dirs_for_vcs.is_empty() {
        let has_vcs = project_vcs(id).unwrap_or(true);
        let mut vcs = vcs_store().lock().unwrap_or_else(PoisonError::into_inner);
        for dir in dirs_for_vcs {
            vcs.insert(dir, has_vcs);
        }
    }
    if changed {
        SANDBOX_VERSION.fetch_add(1, Ordering::Release);
    }
}

/// Ensures `sandbox` is recorded for project `id` immediately when a new worktree is created,
/// before the asynchronous worktree list refresh settles.
pub fn add_project_sandbox(id: &str, sandbox: String) {
    if id.is_empty() || sandbox.is_empty() {
        return;
    }
    let norm = |d: &str| {
        let d = d.trim_end_matches(['/', '\\']).replace('\\', "/");
        if cfg!(windows) { d.to_lowercase() } else { d }
    };
    let needle = norm(&sandbox);
    let added = {
        let mut store = sandbox_store().lock().unwrap_or_else(PoisonError::into_inner);
        let entry = store.entry(id.to_owned()).or_default();
        if entry.as_slice().iter().any(|existing| norm(existing) == needle) {
            false
        } else {
            entry.push(sandbox.clone());
            true
        }
    };
    let has_vcs = project_vcs(id).unwrap_or(true);
    record_directory_vcs(&sandbox, has_vcs);
    if added {
        SANDBOX_VERSION.fetch_add(1, Ordering::Release);
    }
}

fn git_store() -> &'static Mutex<HashMap<String, bool>> {
    GIT_STORE.get_or_init(Default::default)
}

/// Whether the server reported project `id` as a Git checkout (`vcs: "git"`): it can have
/// worktrees, and a new one can be made.
pub fn project_git(id: &str) -> bool {
    git_store().lock().unwrap_or_else(PoisonError::into_inner).get(id).copied().unwrap_or(false)
}

/// The directories of `GET /api/worktree?projectID=`, other than the project's own `root`.
pub fn parse_worktrees(v: &Value, root: &str) -> Vec<String> {
    let items = v.get("data").unwrap_or(v).as_array().cloned().unwrap_or_default();
    let mut dirs: Vec<String> = Vec::new();
    for d in items.iter().filter_map(|i| i["directory"].as_str()) {
        if crate::path::trim(d) != crate::path::trim(root) && !dirs.iter().any(|x| crate::path::trim(x) == crate::path::trim(d)) {
            dirs.push(d.to_owned());
        }
    }
    dirs
}

/// The worktrees of a `GET /api/worktree` reply that OpenCode made (those with a `strategy`), the
/// project's own checkout left out: what Settings > Worktrees lists (`managedWorkspaceDirectories`,
/// `app/src/workspaces/paths.ts`).
pub fn parse_managed_worktrees(v: &Value, root: &str) -> Vec<String> {
    let items = v.get("data").unwrap_or(v).as_array().cloned().unwrap_or_default();
    let mut dirs: Vec<String> = Vec::new();
    for d in items.iter().filter(|i| i["strategy"].is_string()).filter_map(|i| i["directory"].as_str()) {
        if crate::path::trim(d) != crate::path::trim(root) && !dirs.iter().any(|x| crate::path::trim(x) == crate::path::trim(d)) {
            dirs.push(d.to_owned());
        }
    }
    dirs
}

/// Parses one `Location.PublicInfo` reply from `GET /api/location`.
pub fn parse_location(v: &Value) -> Option<LocationInfo> {
    let v = v.get("data").unwrap_or(v);
    let directory = str_of(&v["directory"]);
    let project = &v["project"];
    let project_directory = str_of(&project["directory"]);
    if directory.is_empty() && project_directory.is_empty() {
        return None;
    }
    let canonical = {
        let c = str_of(&project["canonical"]);
        if c.is_empty() {
            if project_directory.is_empty() { directory.clone() } else { project_directory.clone() }
        } else {
            c
        }
    };
    Some(LocationInfo {
        directory: if directory.is_empty() { project_directory.clone() } else { directory },
        project_id: str_of(&project["id"]),
        project_directory: if project_directory.is_empty() { canonical.clone() } else { project_directory },
        canonical,
    })
}

/// What a project's settings edit (Settings › Projects › a project): its name as given (empty
/// when it goes by its folder's) and its worktree startup script (`commands.start`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectMeta {
    pub name: String,
    pub start: String,
}

fn meta_store() -> &'static Mutex<HashMap<String, ProjectMeta>> {
    META_STORE.get_or_init(Default::default)
}

/// Project `id`'s name as given and startup script, as the server last reported them.
pub fn project_meta(id: &str) -> ProjectMeta {
    meta_store().lock().unwrap_or_else(PoisonError::into_inner).get(id).cloned().unwrap_or_default()
}

fn vcs_store() -> &'static Mutex<HashMap<String, bool>> {
    VCS_STORE.get_or_init(Default::default)
}

fn project_vcs_store() -> &'static Mutex<HashMap<String, bool>> {
    PROJECT_VCS_STORE.get_or_init(Default::default)
}

fn project_vcs(id: &str) -> Option<bool> {
    project_vcs_store().lock().unwrap_or_else(PoisonError::into_inner).get(id).copied()
}

/// Records whether `directory` belongs to a version-controlled project.
pub fn record_directory_vcs(directory: &str, has_vcs: bool) {
    if directory.is_empty() {
        return;
    }
    vcs_store().lock().unwrap_or_else(PoisonError::into_inner).insert(directory.to_owned(), has_vcs);
}

/// Whether the project or worktree the server lists at `directory`, or the nearest one holding it,
/// is under version control (`vcs` set, any provider): how Desktop's Review decides "no-vcs"
/// (`packages/gui-plugins/src/review/model.ts:229-231`). `/api/vcs` can't tell: until the server's
/// first read of the repository it answers `{ branch: {} }`, no provider and no branch. `None`
/// when no listed project or worktree holds `directory`.
pub fn directory_vcs(directory: &str) -> Option<bool> {
    let mut best = vcs_store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|(root, vcs)| {
            if **vcs {
                crate::path::contains(root, directory)
            } else {
                // Only match non-VCS roots (such as "global" `/` or `$HOME`) exactly so
                // they never shadow cold Git worktrees from hitting the `/api/location` fallback.
                crate::path::same(crate::path::trim(root), crate::path::trim(directory))
            }
        })
        .max_by_key(|(root, _)| crate::path::trim(root).len())
        .map(|(root, vcs)| (crate::path::trim(root).len(), *vcs));
    let sandbox_match = sandbox_store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .flat_map(|(id, dirs)| dirs.as_slice().iter().map(move |d| (id, d)))
        .filter(|(_, root)| crate::path::contains(root, directory))
        .max_by_key(|(_, root)| crate::path::trim(root).len())
        .map(|(id, root)| (crate::path::trim(root).len(), id.clone()));
    if let Some((len, proj_id)) = sandbox_match
        && best.is_none_or(|(best_len, _)| len > best_len)
    {
        best = Some((len, project_vcs(&proj_id).unwrap_or(true)));
    }
    best.map(|(_, vcs)| vcs)
}

/// Parses one `Project.Info` object from `/api/project` or a `project.updated` event.
pub fn parse_project(p: &Value) -> Option<Project> {
    let dir = p["canonical"].as_str().or_else(|| p["worktree"].as_str()).unwrap_or("").to_owned();
    if dir.is_empty() {
        return None;
    }
    let has_vcs = p["vcs"].as_str().is_some_and(|v| !v.is_empty());
    record_directory_vcs(&dir, has_vcs);
    let id = str_of(&p["id"]);
    if !id.is_empty() {
        project_vcs_store().lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), has_vcs);
        git_store().lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), p["vcs"].as_str() == Some("git"));
        let meta = ProjectMeta { name: p["name"].as_str().map(str::trim).unwrap_or("").to_owned(), start: p["commands"]["start"].as_str().unwrap_or("").to_owned() };
        meta_store().lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), meta);
    }
    let fallback = Some(crate::path::basename(&dir)).filter(|n| !n.is_empty()).unwrap_or(&dir);
    let name = p["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(fallback).to_owned();
    if let Some(items) = p["sandboxes"].as_array() {
        let mut sandboxes: Vec<String> = items
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty() && !crate::path::same(crate::path::trim(s), crate::path::trim(&dir)))
            .map(str::to_owned)
            .collect();
        sandboxes.dedup();
        // Official `sync.tsx:130-134`: wire project payloads carry empty `sandboxes: []` and
        // supply worktrees via `/api/worktree`, so an empty array must not erase a loaded list.
        if !sandboxes.is_empty() {
            set_project_sandboxes(&id, sandboxes);
        }
    }
    Some(Project {
        id,
        name,
        directory: dir,
        // `time.active`, the order the server lists projects in (`desc(time_active), asc(id)`); a
        // server from before it had one has `time.updated`.
        active: Some(int_of(&p["time"]["active"])).filter(|a| *a > 0).unwrap_or_else(|| int_of(&p["time"]["updated"])),
        icon: ProjectIcon::parse(&p["icon"]),
    })
}

