//! Project and location parsing (`/api/project`, `/api/location`).
//!
//! `Project` keeps its five fields so existing callers construct it unchanged; a project's extra
//! worktree directories (`sandboxes`) and per-project metadata live alongside it, partitioned by
//! active server scope ([`set_project_scope`] / [`with_project_scope`]) so multi-server clones of
//! the same Git repository never overwrite each other.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

mod wire;

use serde_json::Value;

use crate::model::{Project, ProjectIcon};
use crate::servers::ServerKey;
pub use wire::{
    VCS_TIMEOUT, WireProject, parse_active_session_ids_bytes, parse_branches_bytes,
    parse_location_bytes, parse_location_dirs_bytes, parse_location_vcs_bytes,
    parse_projects_wire_bytes, parse_vcs_bytes, parse_worktrees_pair_bytes,
};

/// What `GET /api/location` resolves a folder to: the folder itself, and the project it belongs
/// to (`project.id`, its checkout `project.directory`, and `project.canonical`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocationInfo {
    pub directory: String,
    pub project_id: String,
    pub project_directory: String,
    pub canonical: String,
}

impl LocationInfo {
    /// Streams `GET /api/location` JSON bytes directly into a [`LocationInfo`] without building a
    /// `serde_json::Value` DOM.
    pub fn parse_json_bytes(bytes: &[u8]) -> Result<Option<Self>, String> {
        wire::parse_location_bytes(bytes)
    }
}

/// Branch and provider metadata decoded from `GET /api/vcs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VcsHeadInfo {
    pub branch_current: Option<String>,
    pub branch_default: Option<String>,
    pub provider: Option<String>,
}

impl VcsHeadInfo {
    /// Streams `GET /api/vcs` JSON bytes directly into [`VcsHeadInfo`] without building a
    /// `serde_json::Value` DOM.
    pub fn parse_json_bytes(bytes: &[u8]) -> Result<Self, String> {
        wire::parse_vcs_head_bytes(bytes)
    }
}

/// Project VCS hints decoded from `GET /api/location` (`project.{id,canonical,vcs}`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocationVcsInfo {
    pub id: Option<String>,
    pub canonical: Option<String>,
    pub vcs: Option<String>,
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or("").to_owned()
}

fn opt_int_of(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as i64))
}

type ScopedMap<V> = HashMap<String, HashMap<String, V>>;

thread_local! {
    static PROJECT_SCOPE: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Sets this thread's active server scope key for project/worktree/VCS metadata lookups.
pub fn set_project_scope(scope: &str) {
    PROJECT_SCOPE.with_borrow_mut(|s| {
        if s != scope {
            s.clear();
            s.push_str(scope);
        }
    });
}

struct ProjectScopeGuard(Option<String>);

impl Drop for ProjectScopeGuard {
    #[inline(never)]
    fn drop(&mut self) {
        if let Some(prev) = self.0.take() {
            PROJECT_SCOPE.with_borrow_mut(|s| *s = prev);
        }
    }
}

#[inline(never)]
fn enter_project_scope(scope: &str) -> ProjectScopeGuard {
    let prev = PROJECT_SCOPE.with_borrow_mut(|s| {
        if s.as_str() == scope {
            None
        } else {
            Some(std::mem::replace(s, scope.to_owned()))
        }
    });
    ProjectScopeGuard(prev)
}

/// Runs `f` with `scope` bound as this thread's active server scope, restoring the previous scope
/// on exit or unwind.
#[inline]
pub fn with_project_scope<R>(scope: &str, f: impl FnOnce() -> R) -> R {
    let _guard = enter_project_scope(scope);
    f()
}

fn with_scope<R>(f: impl FnOnce(&str) -> R) -> R {
    PROJECT_SCOPE.with_borrow(|s| f(if s.is_empty() { ServerKey::SIDECAR } else { s.as_str() }))
}

fn scoped_entry<'a, V>(outer: &'a mut ScopedMap<V>, scope: &str) -> &'a mut HashMap<String, V> {
    if outer.contains_key(scope) {
        let Some(map) = outer.get_mut(scope) else {
            unreachable!();
        };
        map
    } else {
        outer.entry(scope.to_owned()).or_default()
    }
}

static SANDBOX_VERSION: AtomicU64 = AtomicU64::new(0);
static GIT_VERSION: AtomicU64 = AtomicU64::new(0);

static SANDBOX_STORE: OnceLock<Mutex<ScopedMap<crate::path::Directories>>> = OnceLock::new();
static GIT_STORE: OnceLock<Mutex<ScopedMap<bool>>> = OnceLock::new();
static META_STORE: OnceLock<Mutex<ScopedMap<ProjectMeta>>> = OnceLock::new();
static VCS_STORE: OnceLock<Mutex<ScopedMap<bool>>> = OnceLock::new();
static PROJECT_VCS_STORE: OnceLock<Mutex<ScopedMap<bool>>> = OnceLock::new();

fn sandbox_store() -> &'static Mutex<ScopedMap<crate::path::Directories>> {
    SANDBOX_STORE.get_or_init(Default::default)
}

#[inline]
fn scoped_map_bytes<V>(
    cell: &OnceLock<Mutex<ScopedMap<V>>>,
    val_bytes: impl Fn(&V) -> usize,
) -> usize {
    scoped_map_bytes_inner(cell, &val_bytes)
}

#[inline(never)]
fn scoped_map_bytes_inner<V>(
    cell: &OnceLock<Mutex<ScopedMap<V>>>,
    val_bytes: &dyn Fn(&V) -> usize,
) -> usize {
    let Some(lock) = cell.get() else { return 0 };
    let outer = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut total = outer
        .capacity()
        .saturating_mul(size_of::<String>() + size_of::<HashMap<String, V>>() + 1);
    for (scope, map) in outer.iter() {
        total = total
            .saturating_add(scope.capacity())
            .saturating_add(map.capacity().saturating_mul(size_of::<String>() + size_of::<V>() + 1));
        for (k, v) in map.iter() {
            total = total.saturating_add(k.capacity()).saturating_add(val_bytes(v));
        }
    }
    total
}

pub(crate) fn estimated_bytes() -> usize {
    scoped_map_bytes(&GIT_STORE, |_| 0)
        .saturating_add(scoped_map_bytes(&VCS_STORE, |_| 0))
        .saturating_add(scoped_map_bytes(&PROJECT_VCS_STORE, |_| 0))
        .saturating_add(scoped_map_bytes(&SANDBOX_STORE, crate::path::Directories::estimated_bytes))
        .saturating_add(scoped_map_bytes(&META_STORE, |meta| {
            meta.name.capacity().saturating_add(meta.start.capacity())
        }))
}

/// Monotonic version bumped whenever [`set_project_sandboxes`] or [`add_project_sandbox`] changes
/// a project's worktree list.
pub fn project_sandboxes_version() -> u64 {
    SANDBOX_VERSION.load(Ordering::Acquire)
}

/// Monotonic version bumped whenever a project's cached Git flag changes in [`parse_project`] or
/// [`commit_projects`].
pub fn project_git_version() -> u64 {
    GIT_VERSION.load(Ordering::Acquire)
}

/// Non-canonical worktree directories the server reported on project `id` (`sandboxes`).
pub fn project_sandboxes(id: &str) -> Vec<String> {
    with_scope(|scope| {
        sandbox_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .and_then(|m| m.get(id))
            .map(|dirs| dirs.as_slice().to_vec())
            .unwrap_or_default()
    })
}

/// Membership for project resolution, without copying or scanning the picker inventory.
pub fn project_has_sandbox(id: &str, directory: &str) -> bool {
    with_scope(|scope| {
        sandbox_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .and_then(|m| m.get(id))
            .is_some_and(|dirs| dirs.contains(directory))
    })
}

/// The first matching sandbox in server spelling; only that directory is copied.
pub fn project_sandbox_at(id: &str, directory: &str) -> Option<String> {
    with_scope(|scope| {
        sandbox_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)?
            .get(id)?
            .get(directory)
            .map(str::to_owned)
    })
}

/// Records the non-canonical worktree directories for project `id` on the active server scope.
pub fn set_project_sandboxes(id: &str, sandboxes: Vec<String>) {
    if id.is_empty() {
        return;
    }
    if sandboxes.is_empty() {
        let changed = with_scope(|scope| {
            let mut outer = sandbox_store().lock().unwrap_or_else(PoisonError::into_inner);
            outer.get_mut(scope).is_some_and(|m| m.remove(id).is_some())
        });
        if changed {
            SANDBOX_VERSION.fetch_add(1, Ordering::Release);
        }
        return;
    }
    let unchanged = with_scope(|scope| {
        sandbox_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .and_then(|m| m.get(id))
            .is_some_and(|old| old.as_slice() == sandboxes)
    });
    let has_vcs = project_vcs(id).unwrap_or(true);
    if unchanged {
        with_scope(|scope| {
            let mut outer = vcs_store().lock().unwrap_or_else(PoisonError::into_inner);
            let vcs = scoped_entry(&mut outer, scope);
            for dir in sandboxes {
                vcs.insert(dir, has_vcs);
            }
        });
        return;
    }
    with_scope(|scope| {
        let mut outer = vcs_store().lock().unwrap_or_else(PoisonError::into_inner);
        let vcs = scoped_entry(&mut outer, scope);
        for dir in &sandboxes {
            if let Some(slot) = vcs.get_mut(dir) {
                *slot = has_vcs;
            } else {
                vcs.insert(dir.clone(), has_vcs);
            }
        }
    });
    let changed = with_scope(|scope| {
        let mut outer = sandbox_store().lock().unwrap_or_else(PoisonError::into_inner);
        let store = scoped_entry(&mut outer, scope);
        if let Some(slot) = store.get_mut(id) {
            if slot.as_slice() == sandboxes {
                false
            } else {
                *slot = sandboxes.into();
                true
            }
        } else {
            store.insert(id.to_owned(), sandboxes.into());
            true
        }
    });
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
    let added = with_scope(|scope| {
        let mut outer = sandbox_store().lock().unwrap_or_else(PoisonError::into_inner);
        let store = scoped_entry(&mut outer, scope);
        if let Some(entry) = store.get_mut(id) {
            if entry.contains(&sandbox) {
                false
            } else {
                entry.push(sandbox.clone());
                true
            }
        } else {
            store.entry(id.to_owned()).or_default().push(sandbox.clone());
            true
        }
    });
    let has_vcs = project_vcs(id).unwrap_or(true);
    record_directory_vcs(&sandbox, has_vcs);
    if added {
        SANDBOX_VERSION.fetch_add(1, Ordering::Release);
    }
}

fn git_store() -> &'static Mutex<ScopedMap<bool>> {
    GIT_STORE.get_or_init(Default::default)
}

/// Whether the server reported project `id` as a Git checkout (`vcs: "git"`): it can have
/// worktrees, and a new one can be made.
pub fn project_git(id: &str) -> bool {
    with_scope(|scope| {
        git_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .and_then(|m| m.get(id))
            .copied()
            .unwrap_or(false)
    })
}

/// The directories of `GET /api/worktree?projectID=`, other than the project's own `root`.
pub fn parse_worktrees(v: &Value, root: &str) -> Vec<String> {
    let items = v.get("data").unwrap_or(v).as_array().map_or(&[][..], Vec::as_slice);
    let root_trimmed = crate::path::trim(root);
    let mut dirs = crate::path::directories::PathDedup::default();
    for d in items.iter().filter_map(|i| i["directory"].as_str()) {
        let dt = crate::path::trim(d);
        if !crate::path::same(dt, root_trimmed) {
            dirs.insert_with(dt, || d.to_owned());
        }
    }
    dirs.into_vec()
}

/// The worktrees of a `GET /api/worktree` reply that OpenCode made (those with a `strategy`), the
/// project's own checkout left out: what Settings > Worktrees lists (`managedWorkspaceDirectories`,
/// `app/src/workspaces/paths.ts`).
pub fn parse_managed_worktrees(v: &Value, root: &str) -> Vec<String> {
    let items = v.get("data").unwrap_or(v).as_array().map_or(&[][..], Vec::as_slice);
    let root_trimmed = crate::path::trim(root);
    let mut dirs = crate::path::directories::PathDedup::default();
    for d in items
        .iter()
        .filter(|i| i["strategy"].is_string())
        .filter_map(|i| i["directory"].as_str())
    {
        let dt = crate::path::trim(d);
        if !crate::path::same(dt, root_trimmed) {
            dirs.insert_with(dt, || d.to_owned());
        }
    }
    dirs.into_vec()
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

fn meta_store() -> &'static Mutex<ScopedMap<ProjectMeta>> {
    META_STORE.get_or_init(Default::default)
}

/// Project `id`'s name as given and startup script, as the server last reported them.
pub fn project_meta(id: &str) -> ProjectMeta {
    with_scope(|scope| {
        meta_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .and_then(|m| m.get(id))
            .cloned()
            .unwrap_or_default()
    })
}

fn vcs_store() -> &'static Mutex<ScopedMap<bool>> {
    VCS_STORE.get_or_init(Default::default)
}

fn project_vcs_store() -> &'static Mutex<ScopedMap<bool>> {
    PROJECT_VCS_STORE.get_or_init(Default::default)
}

fn project_vcs(id: &str) -> Option<bool> {
    with_scope(|scope| {
        project_vcs_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .and_then(|m| m.get(id))
            .copied()
    })
}

/// Records whether `directory` belongs to a version-controlled project on the active server scope.
pub fn record_directory_vcs(directory: &str, has_vcs: bool) {
    if directory.is_empty() {
        return;
    }
    with_scope(|scope| {
        let mut outer = vcs_store().lock().unwrap_or_else(PoisonError::into_inner);
        scoped_entry(&mut outer, scope).insert(directory.to_owned(), has_vcs);
    });
}

/// Whether the project or worktree the server lists at `directory`, or the nearest one holding it,
/// is under version control (`vcs` set, any provider): how Desktop's Review decides "no-vcs"
/// (`packages/gui-plugins/src/review/model.ts:229-231`). `/api/vcs` can't tell: until the server's
/// first read of the repository it answers `{ branch: {} }`, no provider and no branch. `None`
/// when no listed project or worktree holds `directory`.
pub fn directory_vcs(directory: &str) -> Option<bool> {
    let mut best = with_scope(|scope| {
        vcs_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .and_then(|map| {
                map.iter()
                    .filter(|(root, vcs)| {
                        if **vcs {
                            crate::path::contains(root, directory)
                        } else {
                            // Only match non-VCS roots (such as "global" `/` or `$HOME`) exactly so
                            // they never shadow cold Git worktrees from hitting the `/api/location` fallback.
                            crate::path::same(crate::path::trim(root), crate::path::trim(directory))
                        }
                    })
                    .max_by(|(ra, _), (rb, _)| {
                        crate::path::trim(ra)
                            .len()
                            .cmp(&crate::path::trim(rb).len())
                            .then_with(|| ra.as_str().cmp(rb.as_str()))
                    })
                    .map(|(root, vcs)| (crate::path::trim(root).len(), *vcs))
            })
    });
    let sandbox_match = with_scope(|scope| {
        sandbox_store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .and_then(|map| {
                map.iter()
                    .flat_map(|(id, dirs)| dirs.as_slice().iter().map(move |d| (id, d)))
                    .filter(|(_, root)| crate::path::contains(root, directory))
                    .max_by(|(id_a, ra), (id_b, rb)| {
                        crate::path::trim(ra)
                            .len()
                            .cmp(&crate::path::trim(rb).len())
                            .then_with(|| ra.as_str().cmp(rb.as_str()))
                            .then_with(|| id_a.as_str().cmp(id_b.as_str()))
                    })
                    .map(|(id, root)| (crate::path::trim(root).len(), id.clone()))
            })
    });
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
        let is_git = p["vcs"].as_str() == Some("git");
        let meta = ProjectMeta {
            name: p["name"].as_str().map(str::trim).unwrap_or("").to_owned(),
            start: p["commands"]["start"].as_str().unwrap_or("").to_owned(),
        };
        with_scope(|scope| {
            let mut outer = project_vcs_store().lock().unwrap_or_else(PoisonError::into_inner);
            scoped_entry(&mut outer, scope).insert(id.clone(), has_vcs);
        });
        let git_changed = with_scope(|scope| {
            let mut outer = git_store().lock().unwrap_or_else(PoisonError::into_inner);
            scoped_entry(&mut outer, scope)
                .insert(id.clone(), is_git)
                .unwrap_or(false)
                != is_git
        });
        if git_changed {
            GIT_VERSION.fetch_add(1, Ordering::Release);
        }
        with_scope(|scope| {
            let mut outer = meta_store().lock().unwrap_or_else(PoisonError::into_inner);
            scoped_entry(&mut outer, scope).insert(id.clone(), meta);
        });
    }
    let fallback = Some(crate::path::basename(&dir)).filter(|n| !n.is_empty()).unwrap_or(&dir);
    let name = p["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(fallback).to_owned();
    if let Some(items) = p["sandboxes"].as_array() {
        let dir_trimmed = crate::path::trim(&dir);
        let mut sandboxes = crate::path::directories::PathDedup::default();
        for s in items.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()) {
            let st = crate::path::trim(s);
            if !crate::path::same(st, dir_trimmed) {
                sandboxes.insert_with(st, || s.to_owned());
            }
        }
        let sandboxes = sandboxes.into_vec();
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
        // `time.active`, the order the server lists projects in (`desc(time_active), asc(id)`); keep
        // an explicit `0` and fall back to `time.updated` only when absent, null, or invalid.
        active: opt_int_of(&p["time"]["active"])
            .filter(|a| *a >= 0)
            .or_else(|| opt_int_of(&p["time"]["updated"]))
            .unwrap_or(0),
        icon: ProjectIcon::parse(&p["icon"]),
    })
}

/// Commits sidecar VCS, Git, metadata, and sandbox stores for a streamed `/api/project` response
/// under the active thread scope (batching each store mutex to at most one lock acquisition per
/// response) and returns the decoded [`Project`] rows.
pub fn commit_projects(mut raw: Vec<WireProject>) -> Vec<Project> {
    if raw.is_empty() {
        return Vec::new();
    }
    let any_id = raw.iter().any(|w| !w.project.id.is_empty());
    let any_sandboxes = raw.iter().any(|w| !w.project.id.is_empty() && !w.sandboxes.is_empty());
    with_scope(|scope| {
        let mut git_changed = false;
        if any_id {
            {
                let mut outer = project_vcs_store().lock().unwrap_or_else(PoisonError::into_inner);
                let store = scoped_entry(&mut outer, scope);
                for w in &raw {
                    if !w.project.id.is_empty() {
                        store.insert(w.project.id.clone(), w.has_vcs);
                    }
                }
            }
            {
                let mut outer = git_store().lock().unwrap_or_else(PoisonError::into_inner);
                let store = scoped_entry(&mut outer, scope);
                for w in &raw {
                    if !w.project.id.is_empty()
                        && store
                            .insert(w.project.id.clone(), w.is_git)
                            .unwrap_or(false)
                            != w.is_git
                    {
                        git_changed = true;
                    }
                }
            }
            {
                let mut outer = meta_store().lock().unwrap_or_else(PoisonError::into_inner);
                let store = scoped_entry(&mut outer, scope);
                for w in &mut raw {
                    if !w.project.id.is_empty() {
                        store.insert(w.project.id.clone(), std::mem::take(&mut w.meta));
                    }
                }
            }
        }
        let mut changed = 0u64;
        if any_sandboxes {
            let mut outer = sandbox_store().lock().unwrap_or_else(PoisonError::into_inner);
            let store = scoped_entry(&mut outer, scope);
            for w in &raw {
                if w.project.id.is_empty() || w.sandboxes.is_empty() {
                    continue;
                }
                if !store.get(&w.project.id).is_some_and(|old| old.as_slice() == w.sandboxes) {
                    store.insert(w.project.id.clone(), w.sandboxes.clone().into());
                    changed += 1;
                }
            }
        }
        {
            let mut outer = vcs_store().lock().unwrap_or_else(PoisonError::into_inner);
            let vcs = scoped_entry(&mut outer, scope);
            for w in &mut raw {
                vcs.insert(w.project.directory.clone(), w.has_vcs);
                if !w.project.id.is_empty() {
                    for dir in w.sandboxes.drain(..) {
                        vcs.insert(dir, w.has_vcs);
                    }
                }
            }
        }
        if git_changed {
            GIT_VERSION.fetch_add(1, Ordering::Release);
        }
        if changed > 0 {
            SANDBOX_VERSION.fetch_add(changed, Ordering::Release);
        }
    });
    raw.into_iter().map(|w| w.project).collect()
}
