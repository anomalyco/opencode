//! Home's server and project selection (`home/machine.ts`, ported transition for transition):
//! which server Home focuses and which of its used projects is selected, checked against the
//! servers Home lists, with the selected project's worktree listing demand beside it.

use std::borrow::Cow;

use opencode_kit::servers::key::ServerKey;
use rune_core::machine::{Attempt, Effects};

/// `layout.home.selection` (`HomeProjectSelection`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Selection {
    pub server: Option<ServerKey>,
    pub directory: Option<String>,
}

impl Selection {
    /// `selection(server, directory)` (`home/machine.ts:339-344`): no server is no selection, and
    /// an empty directory is none.
    pub fn new(server: Option<ServerKey>, directory: Option<String>) -> Selection {
        let Some(server) = server else { return Selection::default() };
        Selection { server: Some(server), directory: directory.filter(|d| !d.is_empty()) }
    }

    pub fn server(server: ServerKey) -> Selection {
        Selection { server: Some(server), directory: None }
    }

    /// `toggleHomeProjectSelection` (`shell/layout/helpers.ts:15-23`).
    pub fn toggle(&self, server: &ServerKey, directory: &str) -> Selection {
        if self.server.as_ref() == Some(server)
            && self.directory.as_deref().is_some_and(|d| same_directory_key(d) == same_directory_key(directory))
        {
            return Selection::server(server.clone());
        }
        Selection { server: Some(server.clone()), directory: Some(directory.to_owned()) }
    }
}

/// Whether a project's secondary checkout/worktree inventory has been loaded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Inventory {
    /// Worktree inventory has not loaded yet; an unmatched directory may still belong here.
    Pending,
    /// Worktree inventory is loaded, or the project cannot have secondary checkouts.
    #[default]
    Loaded,
    /// Worktree inventory listing failed; skipped during pending-probe traversal without retrying.
    Failed,
}

/// A used project (`HomeProjectItem`, `:6-9`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Project {
    pub id: String,
    pub worktree: String,
    /// Known secondary checkouts (linked worktrees or additional clones) of this project.
    pub directories: Vec<String>,
    /// Whether `directories` reflects the server's loaded worktree inventory.
    pub inventory: Inventory,
}

/// A server Home lists (`HomeServerSnapshot`, `:11-18`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerSnapshot {
    pub key: ServerKey,
    pub failed: bool,
    pub connected: bool,
    /// Its project list loaded, and an older build's directories for it are migrated.
    pub projects_ready: bool,
    pub used_projects: Vec<Project>,
    /// All projects known on the server (deduplicated by directory), checked as a fallback after
    /// `used_projects` so selecting or restoring a project outside `usedProjectIDs` is never
    /// silently dropped to "All projects".
    pub all_projects: Vec<Project>,
}

/// `HomeEnvSnapshot` (`:20-27`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Env {
    /// The stored layout, the stored servers and the plugins' servers have all loaded.
    pub hydrated: bool,
    pub stored: Selection,
    pub servers: Vec<ServerSnapshot>,
}

/// The selected project's worktree listing, once per connected server and project
/// (`HomeWorktreeSync`, `:29-38`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Worktrees {
    #[default]
    Idle,
    Listing { attempt: Attempt, server: ServerKey, project_id: String },
    Listed { server: ServerKey, project_id: String },
    Failed { server: ServerKey, project_id: String },
}

/// A project add whose result selects the project, unless the user selects something first.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Adding {
    pub attempt: Attempt,
    pub server: ServerKey,
}

/// What every live state keeps (`HomeSelectionBase`, `:40-48`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Base {
    pub issued: Attempt,
    /// The selection storage holds, as last read or written.
    pub stored: Selection,
    pub servers: Vec<ServerSnapshot>,
    pub adding: Option<Adding>,
    pub worktrees: Worktrees,
}

/// `HomeSelectionState` (`:50-70`):
/// - `Hydrating`: the layout or a server source hasn't loaded. Home shows the stored server when
///   listed, else the first, and writes nothing; a selection made meanwhile is `user`, which wins.
/// - `Verifying`: the server is listed; the directory waits for its projects and any pending
///   worktree inventory to be kept or cleared. Once all candidates settle without a match, Home
///   drops to `Ready` with no project (leaving storage untouched if any candidate failed so a
///   later sync or restart can still recover it).
/// - `Ready`: the server and its optional used project are checked against the loaded state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Hydrating { base: Base, user: Option<Selection> },
    Verifying { base: Base, server: ServerKey, directory: String },
    Ready { base: Base, server: ServerKey, project: Option<Project> },
    Disposed,
}

impl Default for State {
    /// `INITIAL_HOME_SELECTION_STATE` (`:110-118`).
    fn default() -> State {
        State::Hydrating { base: Base::default(), user: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    EnvSynced(Env),
    ServerFocused(ServerKey),
    ProjectToggled { server: ServerKey, directory: String },
    ProjectAdd { server: ServerKey, directories: Vec<String> },
    ProjectAdded { attempt: Attempt, project: Option<Project> },
    WorktreesListed { attempt: Attempt },
    WorktreesFailed { attempt: Attempt },
    Disposed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    SelectionPersist(Selection),
    ProjectAdd { attempt: Attempt, server: ServerKey, directories: Vec<String> },
    WorktreesList { attempt: Attempt, server: ServerKey, project_id: String },
    WorktreesRefresh { server: ServerKey, project_id: String },
}

impl State {
    fn base(&self) -> Option<&Base> {
        match self {
            State::Hydrating { base, .. } | State::Verifying { base, .. } | State::Ready { base, .. } => Some(base),
            State::Disposed => None,
        }
    }

    fn base_mut(&mut self) -> Option<&mut Base> {
        match self {
            State::Hydrating { base, .. } | State::Verifying { base, .. } | State::Ready { base, .. } => Some(base),
            State::Disposed => None,
        }
    }

    fn with_base(&self, base: Base) -> State {
        match self {
            State::Hydrating { user, .. } => State::Hydrating { base, user: user.clone() },
            State::Verifying { server, directory, .. } => State::Verifying { base, server: server.clone(), directory: directory.clone() },
            State::Ready { server, project, .. } => State::Ready { base, server: server.clone(), project: project.clone() },
            State::Disposed => State::Disposed,
        }
    }

    /// Attempt of an in-flight worktree listing for `(server, project_id)`, if any.
    pub fn listing_attempt(&self, server: &ServerKey, project_id: &str) -> Option<Attempt> {
        match &self.base()?.worktrees {
            Worktrees::Listing { attempt, server: s, project_id: p } if s == server && p == project_id => Some(*attempt),
            _ => None,
        }
    }

    /// Whether the current selection is still awaiting hydration or project/worktree verification.
    pub fn is_pending_verification(&self) -> bool {
        matches!(self, State::Hydrating { .. } | State::Verifying { .. })
    }

    /// What Home shows as selected: always a listed server while there is one, and a used
    /// project's own path (`selectHomeSelection`, `:166-183`).
    pub fn selection(&self) -> Selection {
        match self {
            State::Disposed => Selection::default(),
            State::Verifying { server, directory, .. } => Selection { server: Some(server.clone()), directory: Some(directory.clone()) },
            State::Ready { server, project, .. } => Selection { server: Some(server.clone()), directory: project.as_ref().map(|p| p.worktree.clone()) },
            State::Hydrating { base, user } => {
                let target = user.as_ref().unwrap_or(&base.stored);
                let Some(entry) = base.servers.iter().find(|s| Some(&s.key) == target.server.as_ref()) else {
                    return base.servers.first().map(|s| Selection::server(s.key.clone())).unwrap_or_default();
                };
                let Some(dir) = &target.directory else { return Selection::server(entry.key.clone()) };
                Selection { server: Some(entry.key.clone()), directory: Some(find_project(entry, dir).map_or_else(|| dir.clone(), |p| p.worktree)) }
            }
        }
    }
}

/// `transitionHomeSelection` (`home/machine.ts:120-164`).
pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let Some(base) = state.base() else { return Effects::none() };
    match event {
        Event::Disposed => {
            *state = State::Disposed;
            Effects::none()
        }
        Event::EnvSynced(env) => synced(state, env),
        Event::ServerFocused(server) => choose(state, Selection::server(server)),
        Event::ProjectToggled { server, directory } => {
            let entry = base.servers.iter().find(|s| s.key == server);
            let Some((entry, project)) = entry.filter(|e| !e.failed).and_then(|e| Some((e, find_project(e, &directory)?))) else { return Effects::none() };
            let target = state.selection().toggle(&entry.key, &project.worktree);
            choose(state, target)
        }
        Event::ProjectAdd { server, directories } => {
            if directories.is_empty() {
                return Effects::none();
            }
            let Some(base) = state.base_mut() else { return Effects::none() };
            let attempt = Attempt(base.issued.0 + 1);
            base.issued = attempt;
            base.adding = Some(Adding { attempt, server: server.clone() });
            Effects::one(Effect::ProjectAdd { attempt, server, directories })
        }
        Event::ProjectAdded { attempt, project } => {
            let Some(adding) = base.adding.clone().filter(|a| a.attempt == attempt) else { return Effects::none() };
            match project {
                None => {
                    if let Some(base) = state.base_mut() {
                        base.adding = None;
                    }
                    Effects::none()
                }
                Some(project) => {
                    if !project.worktree.is_empty()
                        && let Some(base) = state.base_mut()
                        && let Some(entry) = base.servers.iter_mut().find(|s| s.key == adding.server)
                        && find_project(entry, &project.worktree).is_none()
                        && let Some(existing) = entry
                            .used_projects
                            .iter_mut()
                            .chain(entry.all_projects.iter_mut())
                            .find(|p| p.id == project.id && p.id != "global")
                    {
                        existing.directories.push(project.worktree.clone());
                    }
                    choose(state, Selection { server: Some(adding.server), directory: Some(project.worktree) })
                }
            }
        }
        Event::WorktreesListed { attempt } => {
            let Some(base) = state.base_mut() else { return Effects::none() };
            let Worktrees::Listing { attempt: a, server, project_id } = &base.worktrees else { return Effects::none() };
            if *a != attempt {
                return Effects::none();
            }
            let (server, project_id) = (server.clone(), project_id.clone());
            base.worktrees = Worktrees::Listed { server: server.clone(), project_id: project_id.clone() };
            Effects::one(Effect::WorktreesRefresh { server, project_id })
        }
        Event::WorktreesFailed { attempt } => {
            let Some(base) = state.base_mut() else { return Effects::none() };
            let Worktrees::Listing { attempt: a, server, project_id } = &base.worktrees else { return Effects::none() };
            if *a != attempt {
                return Effects::none();
            }
            let (server, project_id) = (server.clone(), project_id.clone());
            base.worktrees = Worktrees::Failed { server: server.clone(), project_id: project_id.clone() };
            if let Some(entry) = base.servers.iter_mut().find(|s| s.key == server) {
                for p in entry.used_projects.iter_mut().chain(entry.all_projects.iter_mut()) {
                    if p.id == project_id && p.inventory == Inventory::Pending {
                        p.inventory = Inventory::Failed;
                    }
                }
            }
            if let State::Verifying { base, server: vs, directory } = &*state
                && *vs == server
            {
                let (base, target) = (base.clone(), Selection { server: Some(vs.clone()), directory: Some(directory.clone()) });
                return place(state, base, target);
            }
            Effects::none()
        }
    }
}

/// `synced` (`:189-212`).
fn synced(state: &mut State, env: Env) -> Effects<Effect> {
    let Some(base) = state.base() else { return Effects::none() };
    let stored = Selection::new(env.stored.server.clone(), env.stored.directory.clone());
    if let State::Hydrating { user, .. } = &*state {
        let next = Base { servers: env.servers, stored: stored.clone(), ..base.clone() };
        // Until everything loaded, the stored server may be missing only because its source
        // hasn't reported yet.
        if !env.hydrated {
            let next = State::Hydrating { base: next, user: user.clone() };
            return finish(state, next, Effects::none());
        }
        let target = user.clone().unwrap_or(stored);
        return place(state, next, target);
    }
    // Another part of the app wrote the selection, such as a session's "Show in Home".
    let external = env.stored != base.stored;
    let next = Base {
        servers: env.servers,
        stored: if external { stored } else { base.stored.clone() },
        adding: if external { None } else { base.adding.clone() },
        ..base.clone()
    };
    let target = if external {
        next.stored.clone()
    } else if let State::Ready { server, project: None, .. } = &*state
        && next.stored.server.as_ref() == Some(server)
        && next.stored.directory.is_some()
    {
        // Re-check a directory kept in storage after a failed worktree listing so a later sync
        // recovers it once the missing inventory loads (or clears it once all candidates succeed).
        next.stored.clone()
    } else {
        state.selection()
    };
    place(state, next, target)
}

/// A selection the user made: it wins over a project add still running (`choose`, `:214-220`).
fn choose(state: &mut State, target: Selection) -> Effects<Effect> {
    let Some(base) = state.base() else { return Effects::none() };
    let base = Base { adding: None, ..base.clone() };
    if matches!(state, State::Hydrating { .. }) {
        let next = State::Hydrating { base, user: Some(Selection::new(target.server, target.directory)) };
        return finish(state, next, Effects::none());
    }
    place(state, base, target)
}

/// Checks `target` against the listed servers and writes what storage doesn't hold yet
/// (`place`, `:222-254`).
fn place(state: &mut State, base: Base, target: Selection) -> Effects<Effect> {
    // Home always lists a server; without one the selection stays as it is.
    let Some(first) = base.servers.first() else {
        let next = state.with_base(base);
        return finish(state, next, Effects::none());
    };
    let entry = base.servers.iter().find(|s| Some(&s.key) == target.server.as_ref());
    let (server, verify, project, keep_stored) = match (entry, &target.directory) {
        // The selected server is gone: its directory was its own, so only the first is kept.
        (None, _) => (first.key.clone(), None, None, false),
        (Some(e), None) => (e.key.clone(), None, None, false),
        (Some(e), Some(dir)) if !e.projects_ready => (e.key.clone(), Some(dir.clone()), None, false),
        (Some(e), Some(dir)) => match find_project(e, dir) {
            Some(found) => (e.key.clone(), None, Some(found), false),
            // Keep an unresolved directory provisional while any candidate project still has
            // pending worktree inventory. Once every candidate has settled without matching, drop
            // to Ready with no project selected so one failing project cannot wedge Home in
            // Verifying; if any candidate failed, leave storage intact for a later sync or restart.
            None if next_pending_worktree(e).is_some() => (e.key.clone(), Some(dir.clone()), None, false),
            None => (e.key.clone(), None, None, has_failed_worktree(e)),
        },
    };
    let mut next = match verify {
        Some(directory) => State::Verifying { base, server, directory },
        None => State::Ready { base, server, project },
    };
    let persisted = next.selection();
    let Some(b) = next.base_mut() else { return Effects::none() };
    if persisted == b.stored || (keep_stored && b.stored == target) {
        return finish(state, next, Effects::none());
    }
    b.stored = persisted.clone();
    finish(state, next, Effects::one(Effect::SelectionPersist(persisted)))
}

/// Starts the worktree demand when the selected used project changes or its server connects,
/// and drops it otherwise (`finish`, `:256-276`).
fn finish(state: &mut State, mut next: State, mut fx: Effects<Effect>) -> Effects<Effect> {
    let target = worktree_target(&next);
    if let Some(base) = next.base_mut() {
        let kept = match (&target, &base.worktrees) {
            (Some(_), Worktrees::Idle) => false,
            (
                Some((server, id)),
                Worktrees::Listing { server: s, project_id: p, .. }
                | Worktrees::Listed { server: s, project_id: p }
                | Worktrees::Failed { server: s, project_id: p },
            ) => s == server && p == id,
            (None, w) => *w == Worktrees::Idle,
        };
        if !kept {
            match target {
                None => base.worktrees = Worktrees::Idle,
                Some((server, project_id)) => {
                    let attempt = Attempt(base.issued.0 + 1);
                    base.issued = attempt;
                    base.worktrees = Worktrees::Listing { attempt, server: server.clone(), project_id: project_id.clone() };
                    fx.push(Effect::WorktreesList { attempt, server, project_id });
                }
            }
        }
    }
    *state = next;
    fx
}

/// `worktreeTarget` (`:278-288`). While verifying an unresolved directory after projects are
/// ready, yields the next project whose worktree inventory is still [`Inventory::Pending`] so the
/// inventory request needed to confirm or clear a persisted secondary checkout still fires.
fn worktree_target(state: &State) -> Option<(ServerKey, String)> {
    let current = state.selection();
    let entry = state.base()?.servers.iter().find(|s| Some(&s.key) == current.server.as_ref())?;
    let dir = current.directory.as_ref().filter(|_| entry.connected)?;
    if let Some(project) = find_project(entry, dir) {
        return Some((entry.key.clone(), project.id));
    }
    if matches!(state, State::Verifying { .. }) && entry.projects_ready {
        return next_pending_worktree(entry).map(|id| (entry.key.clone(), id.to_owned()));
    }
    None
}

fn next_pending_worktree(server: &ServerSnapshot) -> Option<&str> {
    server
        .used_projects
        .iter()
        .chain(server.all_projects.iter())
        .find(|p| p.inventory == Inventory::Pending)
        .map(|p| p.id.as_str())
}

fn has_failed_worktree(server: &ServerSnapshot) -> bool {
    server
        .used_projects
        .iter()
        .chain(server.all_projects.iter())
        .any(|p| p.inventory == Inventory::Failed)
}

/// `findProject` (`:333-337`): matched by `sameDirectory` (`packages/util/src/path.ts:60-72`).
///
/// Intentional divergence from `packages/app/src/home/machine.ts:333-337`: checks
/// `used_projects` first and falls back to `all_projects` so a known server project outside
/// `usedProjectIDs` stays selected instead of being silently cleared (which caused New session
/// to open in the wrong folder).
fn find_project(server: &ServerSnapshot, directory: &str) -> Option<Project> {
    let key = same_directory_key(directory);
    let projects = || server.used_projects.iter().chain(server.all_projects.iter());
    if let Some(p) = projects().find(|p| same_directory_key(&p.worktree) == key) {
        return Some(p.clone());
    }
    projects().find_map(|p| {
        let matched_dir = p.directories.iter().find(|d| same_directory_key(d) == key)?;
        Some(Project {
            id: p.id.clone(),
            worktree: matched_dir.clone(),
            directories: p.directories.clone(),
            inventory: p.inventory,
        })
    })
}

/// `comparablePath` (`packages/util/src/path.ts:51-57`): forward slashes for Windows paths, no
/// trailing slash except on roots.
pub fn comparable_path(path: &str) -> String {
    let windows = path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\");
    let value = if windows { path.replace('\\', "/") } else { path.to_owned() };
    let trimmed = value.trim_end_matches('/');
    if trimmed.is_empty() && value.starts_with('/') {
        return "/".to_owned();
    }
    let b = trimmed.as_bytes();
    if b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return format!("{trimmed}/");
    }
    trimmed.to_owned()
}

/// Normalization key for `containsDirectory` / `sameDirectory` (`packages/util/src/path.ts:60-72`):
/// applies `comparable_path` and lowercases Windows drive (`^[a-z]:/`) and UNC (`//`) paths so
/// `C:\Repos\x` and `c:\repos\x` compare equal while POSIX paths stay case-sensitive.
pub fn same_directory_key(path: &str) -> String {
    let mut key = comparable_path(path);
    let b = key.as_bytes();
    let windows_drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/';
    if !(windows_drive || key.starts_with("//")) {
        return key;
    }
    // ASCII paths fold in place (identical to `to_lowercase` for ASCII) without a second
    // allocation; non-ASCII paths keep the full Unicode fold.
    if key.is_ascii() {
        key.make_ascii_lowercase();
        key
    } else {
        key.to_lowercase()
    }
}

/// Borrow-when-normalized counterpart to [`same_directory_key`], returning byte-identical output
/// across POSIX, Windows drive, and UNC paths without allocating when no slash replacement,
/// drive-root slash insertion, or case folding is required.
pub fn same_directory_cow(path: &str) -> Cow<'_, str> {
    let b = path.as_bytes();
    let windows = b.get(1) == Some(&b':') || path.starts_with("\\\\");
    if windows && b.contains(&b'\\') {
        return Cow::Owned(same_directory_key(path));
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        return Cow::Borrowed("/");
    }
    let tb = trimmed.as_bytes();
    if tb.len() == 2 && tb[1] == b':' && tb[0].is_ascii_alphabetic() {
        return if b.len() == 3 && b[2] == b'/' && tb[0].is_ascii_lowercase() {
            Cow::Borrowed(path)
        } else {
            Cow::Owned(same_directory_key(path))
        };
    }
    let windows_drive = tb.len() >= 3 && tb[0].is_ascii_alphabetic() && tb[1] == b':' && tb[2] == b'/';
    if !(windows_drive || trimmed.starts_with("//")) || tb.iter().all(|c| c.is_ascii() && !c.is_ascii_uppercase()) {
        Cow::Borrowed(trimmed)
    } else {
        Cow::Owned(same_directory_key(path))
    }
}
