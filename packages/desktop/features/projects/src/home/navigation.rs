//! Project selection, server synchronization, and project-add effects for Home.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_servers::home::{self as machine, Selection};
use rune::Tx;
use rune::machine::Effects;

use super::{Adding, STORE, ServerView, StoreTarget, ensure_hydrated_host, visible_servers, write_store};
use crate::host::{ProjectsHost, on_server};
use crate::{cmp_projects, is_global_sentinel, try_open_project_dir, unique_projects, used_projects};

/// Borrows `(server, directory)` from steady-state selection variants without cloning, falling
/// back to [`machine::State::selection`] only while [`machine::State::Hydrating`].
#[inline]
pub(super) fn with_selection<R>(state: &machine::State, f: impl FnOnce(Option<&ServerKey>, Option<&str>) -> R) -> R {
    match state {
        machine::State::Disposed => f(None, None),
        machine::State::Verifying { server, directory, .. } => f(Some(server), Some(directory.as_str())),
        machine::State::Ready { server, project, .. } => f(Some(server), project.as_ref().map(|p| p.worktree.as_str())),
        machine::State::Hydrating { .. } => {
            let sel = state.selection();
            f(sel.server.as_ref(), sel.directory.as_deref())
        }
    }
}

/// What Home shows as selected (`selectHomeSelection`).
pub fn selection(host: &dyn ProjectsHost) -> Selection {
    host.home_state().machine.selection()
}

/// The server Home shows: the selection's, else the app's own.
pub fn server(host: &dyn ProjectsHost) -> ServerKey {
    selection(host).server.unwrap_or_else(ServerKey::sidecar)
}

/// Home's selected project, on the server the window works against.
///
/// Intentional divergence from `packages/app/src/home/model.ts:132-135`: checks `used_projects`
/// first and falls back to all server projects (`unique_projects`) so a selected project outside
/// this client's `usedProjectIDs` resolves instead of returning `None` and redirecting New
/// session to the last used folder.
pub fn selected(host: &dyn ProjectsHost) -> Option<&Project> {
    with_selection(&host.home_state().machine, |sel_server, raw_dir| {
        let raw_dir = raw_dir?;
        if sel_server.is_none_or(|s| *s != host.active_server()) {
            return None;
        }
        selected_in_dir(host, raw_dir)
    })
}

/// Resolves `raw_dir` with the exact precedence of checking [`used_projects`] then
/// [`unique_projects`] (exact directory before worktree, ordered by [`cmp_projects`], breaking
/// exact ties by earliest slice index) without allocating temporary project `Vec`s or sets.
fn selected_in_dir<'a>(host: &'a dyn ProjectsHost, raw_dir: &str) -> Option<&'a Project> {
    let projects = host.projects();
    if projects.is_empty() {
        return None;
    }
    // `used_projects` is a subsequence of `unique_projects`, so at most one deduplicated winner
    // exists for `raw_dir`: checking `used` then `unique` for an exact directory always returns
    // the earliest project rooted at `raw_dir` under [`cmp_projects`] (earliest-index on tie).
    let mut exact: Option<&'a Project> = None;
    for p in projects {
        if is_global_sentinel(p) {
            continue;
        }
        if exact.is_some_and(|b| cmp_projects(p, b).is_ge()) {
            continue;
        }
        if same_directory(&p.directory, raw_dir) {
            exact = Some(p);
        }
    }
    if exact.is_some() {
        return exact;
    }
    let trimmed = opencode_kit::path::trim(raw_dir.trim());
    let used_ids: &[String] = &host.project_state().used;
    let mut best_used: Option<&'a Project> = None;
    let mut best_any: Option<&'a Project> = None;
    for (i, p) in projects.iter().enumerate() {
        if is_global_sentinel(p) {
            continue;
        }
        if best_used.is_some_and(|b| cmp_projects(p, b).is_ge()) {
            continue;
        }
        if !host.has_worktree_at(p, trimmed) || !is_directory_winner(projects, i, p) {
            continue;
        }
        if is_used_directory(projects, used_ids, &p.directory) {
            best_used = Some(p);
        } else if best_used.is_none() && best_any.is_none_or(|b| cmp_projects(p, b).is_lt()) {
            best_any = Some(p);
        }
    }
    best_used.or(best_any)
}

/// Whether `candidate` at `index` is the entry [`unique_projects`] keeps for its directory
/// (ordered by [`cmp_projects`], breaking exact ties by earliest index).
fn is_directory_winner(projects: &[Project], index: usize, candidate: &Project) -> bool {
    !is_global_sentinel(candidate)
        && !projects.iter().enumerate().any(|(j, other)| {
            !is_global_sentinel(other)
                && cmp_projects(other, candidate).then_with(|| j.cmp(&index)).is_lt()
                && same_directory(&other.directory, &candidate.directory)
        })
}

/// Whether `directory` belongs to [`used_projects`]'s directory set (matching each used ID to the
/// first project with that ID, matching [`used_projects`]).
fn is_used_directory(projects: &[Project], used_ids: &[String], directory: &str) -> bool {
    used_ids.iter().any(|id| {
        projects
            .iter()
            .find(|p| p.id == *id && !is_global_sentinel(p))
            .is_some_and(|p| same_directory(&p.directory, directory))
    })
}

/// Borrowed view matching [`machine::same_directory_key`] for POSIX paths and ASCII Windows/UNC
/// paths; returns `None` when Unicode case folding is required.
struct NormPath<'a> {
    bytes: &'a [u8],
    drive_slash: bool,
    norm_sep: bool,
    fold_ascii: bool,
}

impl<'a> NormPath<'a> {
    fn parse(path: &'a str) -> Option<Self> {
        let b = path.as_bytes();
        let norm_sep = b.get(1) == Some(&b':') || path.starts_with("\\\\");
        let trimmed = if norm_sep { path.trim_end_matches(['/', '\\']) } else { path.trim_end_matches('/') };
        let starts_slash = path.starts_with('/') || (norm_sep && path.starts_with('\\'));
        let (bytes, drive_slash) = if trimmed.is_empty() && starts_slash {
            (b"/".as_slice(), false)
        } else {
            let tb = trimmed.as_bytes();
            let bare_drive = tb.len() == 2 && tb[0].is_ascii_alphabetic() && tb[1] == b':';
            (tb, bare_drive)
        };
        let is_sep = |c: u8| c == b'/' || (norm_sep && c == b'\\');
        let windows_drive = bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (drive_slash || bytes.get(2).copied().is_some_and(is_sep));
        let unc = bytes.len() >= 2 && is_sep(bytes[0]) && is_sep(bytes[1]);
        let fold_ascii = windows_drive || unc;
        if fold_ascii && !bytes.is_ascii() {
            return None;
        }
        Some(Self { bytes, drive_slash, norm_sep, fold_ascii })
    }

    fn len(&self) -> usize {
        self.bytes.len() + usize::from(self.drive_slash)
    }

    fn byte_at(&self, i: usize) -> u8 {
        let mut c = self.bytes.get(i).copied().unwrap_or(b'/');
        if self.norm_sep && c == b'\\' {
            c = b'/';
        }
        if self.fold_ascii {
            c = c.to_ascii_lowercase();
        }
        c
    }

    fn eq_norm(&self, other: &Self) -> bool {
        self.len() == other.len() && (0..self.len()).all(|i| self.byte_at(i) == other.byte_at(i))
    }
}

/// Compares two paths by [`machine::same_directory_key`] without allocating on the common path.
fn same_directory(a: &str, b: &str) -> bool {
    match (NormPath::parse(a), NormPath::parse(b)) {
        (Some(na), Some(nb)) => na.eq_norm(&nb),
        _ => machine::same_directory_key(a) == machine::same_directory_key(b),
    }
}

/// Whether Home's active server has a persisted/provisional directory still awaiting verification
/// before matching a known project or clearing.
pub fn is_verifying(host: &dyn ProjectsHost) -> bool {
    let st = host.home_state();
    if !st.machine.is_pending_verification() {
        return false;
    }
    let active = host.active_server();
    if host.is_live() && st.servers.iter().any(|v| v.key == active && (v.failed() || v.sign_in_required())) {
        return false;
    }
    let sel = st.machine.selection();
    if sel.server.as_ref() != Some(&active) || sel.directory.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    matches!(st.machine, machine::State::Verifying { .. }) || selected(host).is_none()
}

/// Home's selected checkout directory on the active server, when it resolves to a known project
/// and is not awaiting verification.
pub fn selected_directory(host: &dyn ProjectsHost) -> Option<String> {
    let sel = selection(host);
    if sel.server.as_ref() != Some(&host.active_server())
        || matches!(host.home_state().machine, machine::State::Verifying { .. })
        || selected(host).is_none()
    {
        return None;
    }
    sel.directory.filter(|d| !d.is_empty())
}

/// Its id.
pub fn selected_id(host: &dyn ProjectsHost) -> Option<String> {
    selected(host).map(|p| p.id.clone())
}

/// Home focuses server `key`, all of its projects (`focusServer`).
pub fn focus(host: &mut dyn ProjectsHost, key: &ServerKey) {
    send(host, machine::Event::ServerFocused(key.clone()));
}

/// A project row toggles its project on `server` (`project.toggled`).
pub fn toggle(host: &mut dyn ProjectsHost, server: &ServerKey, directory: &str) {
    send(host, machine::Event::ProjectToggled { server: server.clone(), directory: directory.to_owned() });
}

/// Another part of the app selects `directory` on `server` (a session's "Show in Home"): Home
/// takes it as an outside write.
pub fn show(host: &mut dyn ProjectsHost, server: &ServerKey, directory: Option<&str>) {
    let sel = Selection::new(Some(server.clone()), directory.map(str::to_owned));
    write_store(StoreTarget::Host(host), |st| st.selection = sel);
    sync(host);
}

/// Adds `directories` on `server` as projects; the first one's project is selected once it shows
/// (`home.project.add`).
pub fn add(host: &mut dyn ProjectsHost, server: &ServerKey, directories: Vec<String>, tx: &mut Tx) {
    let fx = step(host, machine::Event::ProjectAdd { server: server.clone(), directories });
    run(host, fx, tx);
}

/// Steps `event` after the servers' latest state, as Desktop's `send` does: a user action can
/// follow a server change in the same update.
fn send(host: &mut dyn ProjectsHost, event: machine::Event) {
    sync(host);
    let fx = step(host, event);
    run(host, fx, &mut Tx::default());
}

fn step(host: &mut dyn ProjectsHost, event: machine::Event) -> Effects<machine::Effect> {
    let fx = machine::step(&mut host.home_state_mut().machine, event);
    follow(host);
    fx
}

/// Keep the window checkout aligned with Home's focused server (`server(host)`, matching
/// `servers::runtime::desired`) while Home shows.
fn follow(host: &mut dyn ProjectsHost) {
    if !host.is_home_route() || host.settings_open() {
        return;
    }
    let want = server(host);
    if want != host.active_server() {
        host.switch_server(&want);
    }
}

/// Server-topology, health, connection, and Home-store stamp (constant across session switches).
pub(super) fn topology_stamp(host: &dyn ProjectsHost) -> u64 {
    let mut h = DefaultHasher::new();
    (host.home_topology_stamp(), STORE.with_borrow(|st| (st.hydrated, st.version))).hash(&mut h);
    h.finish()
}

/// Full stamp of every host and Home-store input that [`sync`] reads.
pub(super) fn sync_stamp(host: &dyn ProjectsHost, topo: u64) -> u64 {
    let mut h = DefaultHasher::new();
    let adding = match &host.home_state().adding {
        Adding::Idle => None,
        Adding::Waiting { attempt, .. } | Adding::Landed { attempt, .. } => Some(attempt.0),
    };
    (host.home_sync_stamp(), topo, adding, opencode_kit::project::project_sandboxes_version()).hash(&mut h);
    h.finish()
}

fn machine_project(
    p: &Project,
    landed: Option<(&str, &str)>,
    worktree: Option<String>,
    inventory: machine::Inventory,
) -> machine::Project {
    let mut directories = opencode_kit::project::project_sandboxes(&p.id);
    if let Some((project_id, dir)) = landed
        && project_id == p.id
        && !dir.is_empty()
    {
        let key = machine::same_directory_key(dir);
        if machine::same_directory_key(&p.directory) != key
            && !directories.iter().any(|d| machine::same_directory_key(d) == key)
        {
            directories.push(dir.to_owned());
        }
    }
    machine::Project {
        id: p.id.clone(),
        worktree: worktree.unwrap_or_else(|| p.directory.clone()),
        directories,
        inventory,
    }
}

/// The servers Home lists, read from each (`env`), and the machine told.
pub(super) fn sync(host: &mut dyn ProjectsHost) {
    ensure_hydrated_host(host);
    let landed = match &host.home_state().adding {
        Adding::Landed { server, project_id, directory, .. } => {
            Some((server.clone(), project_id.clone(), directory.clone()))
        }
        _ => None,
    };
    let has_failed = !host.home_state().worktrees_failed.is_empty();
    let entries = visible_servers(host);
    let mut servers = Vec::with_capacity(entries.len());
    let mut snap_by_server = Vec::with_capacity(entries.len());
    let mut sentinel_only_dirs = Vec::with_capacity(entries.len());
    for e in entries {
        let key = e.key();
        let health = host.server_health(&key);
        let server_failed = opencode_servers::health::is_failed(health.as_ref());
        let landed_for = landed.as_ref().filter(|(s, _, _)| *s == key).map(|(_, id, dir)| (id.as_str(), dir.as_str()));
        let failed_for: BTreeSet<String> = if has_failed && !server_failed {
            host.home_state()
                .worktrees_failed
                .iter()
                .filter(|(s, _)| *s == key)
                .map(|(_, id)| id.clone())
                .collect()
        } else {
            BTreeSet::new()
        };
        let read = |h: &mut dyn ProjectsHost| {
            let hr: &dyn ProjectsHost = h;
            let is_live = hr.is_live();
            let is_loaded = loaded(hr, &key);
            let inventory = |p: &Project| {
                if !is_live
                    || p.id == "global"
                    || !opencode_kit::project::project_git(&p.id)
                    || hr.has_listed_worktrees(&p.id)
                {
                    machine::Inventory::Loaded
                } else if is_loaded && failed_for.contains(&p.id) {
                    machine::Inventory::Failed
                } else {
                    machine::Inventory::Pending
                }
            };
            let used = used_projects(hr).into_iter().cloned().collect::<Vec<_>>();
            let used_snap = used.iter().map(|p| machine_project(p, landed_for, None, inventory(p))).collect::<Vec<_>>();
            let all_snap = unique_projects(hr).into_iter().map(|p| machine_project(p, landed_for, None, inventory(p))).collect::<Vec<_>>();
            let mut sentinel_dirs = HashSet::new();
            let mut project_dirs = HashSet::new();
            for p in hr.projects() {
                let dir = opencode_servers::home::same_directory_key(&p.directory);
                if is_global_sentinel(p) {
                    sentinel_dirs.insert(dir);
                } else {
                    project_dirs.insert(dir);
                }
            }
            sentinel_dirs.retain(|d| !project_dirs.contains(d));
            (used, used_snap, all_snap, is_loaded, sentinel_dirs)
        };
        let (projects, used_projects, all_projects, is_loaded, sentinel_dirs) = on_server(host, &key, read).unwrap_or_default();
        snap_by_server.push((used_projects, all_projects));
        sentinel_only_dirs.push((key.clone(), sentinel_dirs));
        servers.push(ServerView {
            label: host.server_label(&e.conn),
            health,
            key,
            conn: e.conn,
            projects,
            loaded: is_loaded,
        });
    }
    let (stored, version) = STORE.with_borrow(|st| (st.selection.clone(), st.version));
    let stored_cleared = stored.directory.as_deref().is_some_and(|dir| {
        let dir = opencode_servers::home::same_directory_key(dir);
        sentinel_only_dirs
            .iter()
            .any(|(server, dirs)| stored.server.as_ref() == Some(server) && dirs.contains(&dir))
    });
    let stored = if stored_cleared {
        let cleared = Selection { directory: None, ..stored };
        write_store(StoreTarget::Host(host), |st| st.selection = cleared.clone());
        cleared
    } else {
        stored
    };
    let version = if stored_cleared { STORE.with_borrow(|st| st.version) } else { version };
    if has_failed {
        host.home_state_mut().worktrees_failed.retain(|(srv, pid)| {
            servers.iter().zip(&snap_by_server).any(|(v, (used, all))| {
                v.key == *srv
                    && v.loaded
                    && !v.failed()
                    && used.iter().chain(all.iter()).any(|p| p.id == *pid && p.inventory == machine::Inventory::Failed)
            })
        });
    }
    let env = machine::Env {
        hydrated: !host.is_live() || host.server_sources_hydrated(),
        stored,
        servers: servers
            .iter()
            .zip(snap_by_server)
            .map(|(v, (used_projects, all_projects))| machine::ServerSnapshot {
                key: v.key.clone(),
                failed: v.failed(),
                connected: v.loaded && !v.failed(),
                projects_ready: v.loaded,
                used_projects,
                all_projects,
            })
            .collect(),
    };
    {
        let st = host.home_state_mut();
        st.servers = servers;
        st.seen = version;
    }
    let fx = step(host, machine::Event::EnvSynced(env));
    run(host, fx, &mut Tx::default());
    if let Some((attempt, ok)) = host.home_state_mut().worktrees_settled.take() {
        let event = if ok {
            machine::Event::WorktreesListed { attempt }
        } else {
            machine::Event::WorktreesFailed { attempt }
        };
        let fx = step(host, event);
        run(host, fx, &mut Tx::default());
    }
    added(host);
    let topo = topology_stamp(host);
    host.home_state_mut().sync_stamp = Some((sync_stamp(host, topo), topo));
}

/// The server's first reads landed (or there's no server to read: a fixture).
fn loaded(host: &dyn ProjectsHost, key: &ServerKey) -> bool {
    !host.is_live() || host.is_server_connected(key)
}

fn run(host: &mut dyn ProjectsHost, fx: Effects<machine::Effect>, tx: &mut Tx) {
    let mut queue: VecDeque<machine::Effect> = fx.into_iter().collect();
    while let Some(effect) = queue.pop_front() {
        match effect {
            machine::Effect::SelectionPersist(sel) => {
                write_store(StoreTarget::Host(host), |st| st.selection = sel);
                host.home_state_mut().seen = STORE.with_borrow(|st| st.version);
            }
            machine::Effect::ProjectAdd { attempt, server, directories } => {
                let Some(first) = directories.first().cloned() else { continue };
                host.home_state_mut().adding = Adding::Waiting { attempt, server: server.clone(), directory: first };
                let started = on_server(host, &server, |h| {
                    let mut any = false;
                    for dir in &directories {
                        any |= try_open_project_dir(h, dir, false, tx);
                    }
                    any
                })
                .unwrap_or(false);
                if !started {
                    host.home_state_mut().adding = Adding::Idle;
                    queue.extend(step(host, machine::Event::ProjectAdded { attempt, project: None }));
                }
            }
            machine::Effect::WorktreesList { attempt, server, project_id } => {
                let started = on_server(host, &server, |h| h.list_worktrees(&project_id)).unwrap_or(false);
                if !started {
                    if host.is_live() {
                        host.home_state_mut().worktrees_failed.insert((server, project_id));
                    }
                    queue.extend(step(host, machine::Event::WorktreesFailed { attempt }));
                }
            }
            machine::Effect::WorktreesRefresh { .. } => {}
        }
    }
}

/// Records an async worktree-inventory outcome for `project_id` on the currently checked-out
/// server, returning `true` when Home should run a follow-up [`super::poll`] sync to advance
/// pending verification or settle the in-flight listing attempt.
pub fn note_worktrees_listed(host: &mut dyn ProjectsHost, project_id: &str, ok: bool) -> bool {
    let server = host.active_server();
    if !ok && host.has_listed_worktrees(project_id) {
        return false;
    }
    let st = host.home_state();
    let attempt = st.machine.listing_attempt(&server, project_id);
    let pending = st.machine.is_pending_verification();
    if attempt.is_none() && !pending && (!ok || st.worktrees_failed.is_empty()) {
        return false;
    }
    let key = (server, project_id.to_owned());
    let failed_changed = if ok {
        st.worktrees_failed.contains(&key)
    } else {
        !st.worktrees_failed.contains(&key)
    };
    if !failed_changed && attempt.is_none() && !(ok && pending) {
        return false;
    }
    let st = host.home_state_mut();
    if ok {
        st.worktrees_failed.remove(&key);
    } else {
        st.worktrees_failed.insert(key);
    }
    if let Some(attempt) = attempt {
        st.worktrees_settled = Some((attempt, ok));
    }
    st.sync_stamp = None;
    true
}

/// Marks an in-flight [`add`] ready to settle on the next [`super::poll`] tick even while off-Home,
/// matching the reply strictly against the pending requested directory before resolving the
/// canonical project root so an unrelated parent-directory reply cannot settle the wrong attempt.
pub(crate) fn note_project_opened(
    host: &mut dyn ProjectsHost,
    requested: &str,
    opened_dir: &str,
    resolved_root: &str,
    tx: &mut Tx,
) {
    let hr: &dyn ProjectsHost = host;
    let Adding::Waiting { attempt, server, directory } = &hr.home_state().adding else { return };
    if *server != hr.active_server()
        || requested.is_empty()
        || !opencode_kit::path::same(opencode_kit::path::trim(requested), opencode_kit::path::trim(directory))
    {
        return;
    }
    let used = used_projects(hr);
    let target = [opened_dir, directory.as_str(), resolved_root]
        .into_iter()
        .filter_map(|d| {
            let trimmed = opencode_kit::path::trim(d.trim());
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .find_map(|trimmed| {
            let key = machine::same_directory_key(trimmed);
            if let Some(p) = used.iter().copied().find(|p| machine::same_directory_key(&p.directory) == key) {
                return Some((p.id.clone(), p.directory.clone()));
            }
            if let Some(p) = used.iter().copied().find(|p| hr.has_worktree_at(p, trimmed)) {
                return Some((p.id.clone(), trimmed.to_owned()));
            }
            used.iter()
                .copied()
                .filter(|p| p.id != "global" && opencode_kit::path::contains(&p.directory, trimmed))
                .max_by_key(|p| p.directory.len())
                .map(|p| (p.id.clone(), p.directory.clone()))
        });
    let (attempt, server) = (*attempt, server.clone());
    let Some((project_id, target_dir)) = target else {
        host.home_state_mut().adding = Adding::Idle;
        let fx = step(host, machine::Event::ProjectAdded { attempt, project: None });
        run(host, fx, tx);
        tx.instant();
        return;
    };
    host.home_state_mut().adding = Adding::Landed { attempt, server, project_id, directory: target_dir };
    tx.wake_after(std::time::Duration::ZERO);
}

/// Settles an in-flight Home [`add`] cleanly as failed when `Write::OpenProject` fails for the
/// matching server and directory, preventing `Adding::Waiting` from staying stuck or being cleared
/// by an unrelated failure on the same server.
pub fn note_project_open_failed(host: &mut dyn ProjectsHost, directory: &str, tx: &mut Tx) {
    let Adding::Waiting { attempt, server, directory: waiting } = host.home_state().adding.clone() else { return };
    if server != host.active_server()
        || directory.is_empty()
        || !opencode_kit::path::same(opencode_kit::path::trim(&waiting), opencode_kit::path::trim(directory))
    {
        return;
    }
    host.home_state_mut().adding = Adding::Idle;
    let fx = step(host, machine::Event::ProjectAdded { attempt, project: None });
    run(host, fx, tx);
    tx.instant();
}

/// Settles an in-flight Home project add once its matching `OpenProject` reply landed (or clears
/// it if its server disappeared/failed). Never settles `Adding::Waiting` prematurely from an
/// already-listed parent directory before `OpenProject` replies.
fn added(host: &mut dyn ProjectsHost) {
    match host.home_state().adding.clone() {
        Adding::Idle => {}
        Adding::Waiting { attempt, server, .. } => {
            if host.home_state().servers.iter().find(|v| v.key == server).is_none_or(ServerView::failed) {
                host.home_state_mut().adding = Adding::Idle;
                let fx = step(host, machine::Event::ProjectAdded { attempt, project: None });
                run(host, fx, &mut Tx::default());
            }
        }
        Adding::Landed { attempt, server, project_id, directory } => {
            let target_trimmed = opencode_kit::path::trim(&directory);
            let project = host
                .home_state()
                .servers
                .iter()
                .find(|v| v.key == server && !v.failed())
                .and_then(|v| {
                    v.projects
                        .iter()
                        .find(|p| opencode_kit::path::same(opencode_kit::path::trim(&p.directory), target_trimmed))
                        .or_else(|| v.projects.iter().find(|p| p.id == project_id && p.id != "global"))
                })
                .cloned();
            let landed = (project_id.as_str(), directory.as_str());
            let project = project.map(|p| {
                opencode_kit::project::with_project_scope(server.as_str(), || {
                    machine_project(&p, Some(landed), Some(directory.clone()), machine::Inventory::Loaded)
                })
            });
            host.home_state_mut().adding = Adding::Idle;
            let fx = step(host, machine::Event::ProjectAdded { attempt, project });
            run(host, fx, &mut Tx::default());
        }
    }
}
