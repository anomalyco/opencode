//! Project selection, server synchronization, and project-add effects for Home.

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_servers::home::{self as machine, Selection};
use rune::Tx;
use rune::machine::Effects;

use super::{Adding, STORE, ServerView, StoreTarget, ensure_hydrated_host, visible_servers, write_store};
use crate::host::{ProjectsHost, on_server};
use crate::{try_open_project_dir, unique_projects, used_projects};

/// What Home shows as selected (`selectHomeSelection`).
pub fn selection(host: &dyn ProjectsHost) -> Selection {
    host.home_state().machine.selection()
}

/// The independent checkout selected while Home displays the shared project.
pub fn selected_checkout(host: &dyn ProjectsHost) -> Option<String> {
    let selection = selection(host);
    if selection.server.as_ref() == Some(&host.active_server()) {
        return selection.checkout;
    }
    None
}

/// The server Home shows: the selection's, else the app's own.
pub fn server(host: &dyn ProjectsHost) -> ServerKey {
    if host.project_navigation()
        && let Some((key, _)) = &host.home_state().last_project
        && host.home_state().servers.iter().any(|v| v.key == *key)
    {
        return key.clone();
    }
    selection(host).server.unwrap_or_else(ServerKey::sidecar)
}

/// Home's selected project, on the server the window works against.
///
/// Intentional divergence from `packages/app/src/home/model.ts:132-135`: checks `used_projects`
/// first and falls back to all server projects (`unique_projects`) so a selected project outside
/// this client's `usedProjectIDs` resolves instead of returning `None` and redirecting New
/// session to the last used folder.
pub fn selected(host: &dyn ProjectsHost) -> Option<&Project> {
    let sel = selection(host);
    if sel.server.as_ref() != Some(&host.active_server()) {
        return None;
    }
    let dir = machine::same_directory_key(sel.directory.as_deref()?);
    used_projects(host)
        .into_iter()
        .find(|p| machine::same_directory_key(&p.directory) == dir)
        .or_else(|| unique_projects(host).into_iter().find(|p| machine::same_directory_key(&p.directory) == dir))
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
    (host.home_sync_stamp(), topo, adding).hash(&mut h);
    h.finish()
}

fn machine_project(p: &Project) -> machine::Project {
    machine::Project { id: p.id.clone(), worktree: p.directory.clone() }
}

/// The servers Home lists, read from each (`env`), and the machine told.
pub(super) fn sync(host: &mut dyn ProjectsHost) {
    ensure_hydrated_host(host);
    let entries = visible_servers(host);
    let mut servers = Vec::with_capacity(entries.len());
    let mut all_by_server = Vec::with_capacity(entries.len());
    for e in entries {
        let key = e.key();
        let read = |h: &mut dyn ProjectsHost| {
            let hr: &dyn ProjectsHost = h;
            let used = used_projects(hr).into_iter().cloned().collect::<Vec<_>>();
            let all = unique_projects(hr).into_iter().map(machine_project).collect::<Vec<_>>();
            (used, all, loaded(hr, &key))
        };
        let (projects, all_projects, is_loaded) = on_server(host, &key, read).unwrap_or_default();
        servers.push(ServerView {
            label: host.server_label(&e.conn),
            health: host.server_health(&key),
            key,
            conn: e.conn,
            projects,
            loaded: is_loaded,
        });
        all_by_server.push(all_projects);
    }
    let (stored, version) = STORE.with_borrow(|st| (st.selection.clone(), st.version));
    let env = machine::Env {
        hydrated: !host.is_live() || host.server_sources_hydrated(),
        stored,
        servers: servers
            .iter()
            .zip(all_by_server)
            .map(|(v, all_projects)| machine::ServerSnapshot {
                key: v.key.clone(),
                failed: v.failed(),
                connected: v.loaded && !v.failed(),
                projects_ready: v.loaded,
                used_projects: v.projects.iter().map(machine_project).collect(),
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
    added(host);
    let topo = topology_stamp(host);
    host.home_state_mut().sync_stamp = Some((sync_stamp(host, topo), topo));
}

/// The server's first reads landed (or there's no server to read: a fixture).
fn loaded(host: &dyn ProjectsHost, key: &ServerKey) -> bool {
    !host.is_live() || host.is_server_connected(key)
}

fn run(host: &mut dyn ProjectsHost, fx: Effects<machine::Effect>, tx: &mut Tx) {
    for effect in fx {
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
                    let fx = step(host, machine::Event::ProjectAdded { attempt, project: None, checkout: None });
                    run(host, fx, tx);
                }
            }
            machine::Effect::WorktreesList { attempt, server, project_id } => {
                let _ = on_server(host, &server, |h| h.list_worktrees(&project_id));
                let fx = machine::step(&mut host.home_state_mut().machine, machine::Event::WorktreesListed { attempt });
                run(host, fx, tx);
            }
            machine::Effect::WorktreesRefresh { .. } => {}
        }
    }
}

/// Marks an in-flight [`add`] ready to settle on the next [`super::poll`] tick even while off-Home,
/// matching the reply strictly against the pending requested directory before resolving the
/// canonical project root so an unrelated parent-directory reply cannot settle the wrong attempt.
pub(crate) fn note_project_opened(
    host: &mut dyn ProjectsHost,
    requested: &str,
    opened_dir: &str,
    resolved_root: &str,
    checkout: Option<String>,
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
    let target = [resolved_root, opened_dir, directory.as_str()]
        .into_iter()
        .filter(|d| !d.is_empty())
        .find_map(|d| {
            let key = machine::same_directory_key(d);
            used.iter()
                .copied()
                .find(|p| machine::same_directory_key(&p.directory) == key)
                .or_else(|| {
                    used.iter()
                        .copied()
                        .filter(|p| p.id != "global" && opencode_kit::path::contains(&p.directory, d))
                        .max_by_key(|p| p.directory.len())
                })
                .map(|p| p.directory.clone())
        });
    let (attempt, server) = (*attempt, server.clone());
    let Some(target_dir) = target else {
        host.home_state_mut().adding = Adding::Idle;
        let fx = step(host, machine::Event::ProjectAdded { attempt, project: None, checkout: None });
        run(host, fx, tx);
        tx.instant();
        return;
    };
    host.home_state_mut().adding = Adding::Landed { attempt, server, directory: target_dir, checkout };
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
    let fx = step(host, machine::Event::ProjectAdded { attempt, project: None, checkout: None });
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
                let fx = step(host, machine::Event::ProjectAdded { attempt, project: None, checkout: None });
                run(host, fx, &mut Tx::default());
            }
        }
        Adding::Landed { attempt, server, directory, checkout } => {
            let server_view = host.home_state().servers.iter().find(|v| v.key == server);
            let target_trimmed = opencode_kit::path::trim(&directory);
            let project = server_view
                .filter(|v| !v.failed())
                .and_then(|v| {
                    v.projects
                        .iter()
                        .find(|p| opencode_kit::path::same(opencode_kit::path::trim(&p.directory), target_trimmed))
                })
                .map(machine_project);
            host.home_state_mut().adding = Adding::Idle;
            let fx = step(host, machine::Event::ProjectAdded { attempt, project, checkout });
            run(host, fx, &mut Tx::default());
        }
    }
}
