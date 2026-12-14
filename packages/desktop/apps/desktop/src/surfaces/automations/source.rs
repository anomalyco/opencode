//! Multi-server Automations polling, /automation capability check, and pause/resume/delete
//! mutations (packages/app/src/automations/source.ts, model.ts, opencode#66393).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::client::{AutomationEndpoint, Server};
use opencode_kit::model::{AutomationInfo, AutomationStatus};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::{App, Route};

mod entries;
mod mutate;
mod phase;
use super::AUTOMATIONS;
use entries::return_tab_dir;
pub use entries::{
    draft_target, entries, filtered_entries, multi_project, selected_entry, session_title,
};
pub use mutate::{is_failed, is_loading, is_running, mutate, seed_fixture};
use phase::{FetchEvent, WakeEvent, step_fetch, step_wake};
pub use phase::{FetchPhase, PollWake};

const RUNNING_INTERVAL_SECS: f64 = 1.0;
const OPEN_INTERVAL_SECS: f64 = 5.0;
const BG_INTERVAL_SECS: f64 = 30.0;

/// Input version stamp gating open and background Automations polling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollStamp {
    open: bool,
    runtime: u64,
    sidecar: u64,
    route: u64,
    settings_screen: u64,
    tabs: u64,
    home_return: u64,
    projects: (u64, u64),
    sessions: (u64, u64),
    checkout: u64,
    default_dir: u64,
    locale: usize,
    slot: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Pause,
    Resume,
    Run,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CmdOffer {
    Pending,
    Offered,
    Absent,
    Failed { last_at: f64 },
}

#[derive(Clone, Debug, Default)]
pub struct ServerState {
    pub server: Option<Server>,
    pub phase: FetchPhase,
    /// Bumped whenever `server`'s endpoint or auth changes so late responses are ignored.
    pub epoch: u64,
    /// Bumped whenever cached `/automation` probes are invalidated so stale probes are ignored.
    pub cmd_gen: u64,
    pub rows: Vec<AutomationInfo>,
    pub commands: HashMap<String, CmdOffer>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MutatePhase {
    #[default]
    Idle,
    Pending {
        key: String,
        op: Operation,
    },
}

pub enum BgResult {
    List {
        server: ServerKey,
        epoch: u64,
        res: Result<AutomationEndpoint<Vec<AutomationInfo>>, String>,
    },
    Command {
        server: ServerKey,
        epoch: u64,
        cmd_gen: u64,
        directory: String,
        offered: Option<bool>,
    },
    Mutated {
        server: ServerKey,
        epoch: u64,
        id: String,
        op: Operation,
        res: Result<Option<Box<AutomationInfo>>, String>,
    },
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub key: String,
    pub server: ServerKey,
    pub project_name: String,
    /// The creating session's title, when the app knows it.
    pub creator: Option<String>,
    /// The prompted session's title, when the app knows it.
    pub recipient: Option<String>,
    pub trigger: String,
    pub row: AutomationInfo,
}

pub fn entry_key(server: &ServerKey, id: &str) -> String {
    format!("{}\0{id}", server.as_str())
}

fn matches_entry_key(server: &ServerKey, id: &str, key: &str) -> bool {
    let base = server.as_str();
    key.len() == base.len().saturating_add(1).saturating_add(id.len())
        && key.as_bytes().get(base.len()) == Some(&0)
        && key.starts_with(base)
        && key.ends_with(id)
}

pub(super) fn spawn_bg(
    name: &str,
    results: Arc<Mutex<Vec<BgResult>>>,
    has_results: Arc<AtomicBool>,
    waker: Option<rune::Waker>,
    run: impl FnOnce() -> BgResult + Send + 'static,
) -> bool {
    rune::task::spawn(name, move || {
        let msg = run();
        let locked = results.lock();
        if let Ok(mut q) = locked {
            q.push(msg);
        }
        has_results.store(true, Ordering::Release);
        if let Some(w) = waker {
            w();
        }
    })
    .is_ok()
}

/// Clears cached `/automation` command probes for `server` (scoped to `directory` plus default
/// `""` when known) on `command.updated` / `config.updated` so a cold-location probe made before
/// deferred plugin registration finishes cannot permanently stick as `CmdOffer::Absent`.
pub fn on_commands_changed(s: &mut App, server: &ServerKey, directory: Option<&str>) {
    let scoped = directory.filter(|d| !d.is_empty());
    let has_match = s
        .kernel
        .slots
        .untracked(&AUTOMATIONS)
        .servers
        .get(server)
        .is_some_and(|srv| match scoped {
            Some(dir) => srv.commands.contains_key(dir) || srv.commands.contains_key(""),
            None => !srv.commands.is_empty(),
        });
    if !has_match {
        return;
    }
    if let Some(srv) = s.kernel.slots.get_mut(&AUTOMATIONS).servers.get_mut(server) {
        srv.cmd_gen = srv.cmd_gen.wrapping_add(1);
        match scoped {
            Some(dir) => {
                srv.commands.remove(dir);
                srv.commands.remove("");
            }
            None => srv.commands.clear(),
        }
    }
}

/// Clears non-offered command probes when a server's SSE stream first opens, recovering from any
/// cold-location `/api/command` probe that raced plugin registration before the stream subscribed.
pub fn on_stream_opened(s: &mut App, server: &ServerKey) {
    let has_negative = s
        .kernel
        .slots
        .untracked(&AUTOMATIONS)
        .servers
        .get(server)
        .is_some_and(|srv| {
            srv.commands
                .values()
                .any(|c| matches!(c, CmdOffer::Absent | CmdOffer::Failed { .. }))
        });
    if !has_negative {
        return;
    }
    if let Some(srv) = s.kernel.slots.get_mut(&AUTOMATIONS).servers.get_mut(server) {
        srv.cmd_gen = srv.cmd_gen.wrapping_add(1);
        srv.commands
            .retain(|_, c| !matches!(c, CmdOffer::Absent | CmdOffer::Failed { .. }));
    }
}

/// Revalidates automations and clears cached command capabilities after an SSE reconnect.
pub fn on_server_reconnected(s: &mut App, server: &ServerKey) {
    let needs_update = s
        .kernel
        .slots
        .untracked(&AUTOMATIONS)
        .servers
        .get(server)
        .is_some_and(|srv| {
            !srv.commands.is_empty()
                || !matches!(srv.phase, FetchPhase::Idle | FetchPhase::Unsupported)
        });
    if !needs_update {
        return;
    }
    if let Some(srv) = s.kernel.slots.get_mut(&AUTOMATIONS).servers.get_mut(server) {
        srv.cmd_gen = srv.cmd_gen.wrapping_add(1);
        srv.commands.clear();
        step_fetch(&mut srv.phase, FetchEvent::Invalidate);
    }
}

pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    let landed: Vec<BgResult> = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        if st.has_results.load(Ordering::Relaxed) && st.has_results.swap(false, Ordering::AcqRel) {
            let locked = st.results.lock();
            locked
                .map(|mut q| std::mem::take(&mut *q))
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    let any_landed = !landed.is_empty();
    for msg in landed {
        match msg {
            BgResult::List { server, epoch, res } => {
                let matches_epoch = s
                    .kernel
                    .slots
                    .untracked(&AUTOMATIONS)
                    .servers
                    .get(&server)
                    .is_some_and(|srv| srv.epoch == epoch);
                if matches_epoch
                    && let Some(srv) = s
                        .kernel
                        .slots
                        .get_mut(&AUTOMATIONS)
                        .servers
                        .get_mut(&server)
                {
                    match res {
                        Ok(AutomationEndpoint::Supported(rows)) => {
                            let was_loading = srv.phase.is_loading();
                            let was_failed = srv.phase.is_failed();
                            let rows_changed = srv.rows != rows;
                            srv.rows = rows;
                            step_fetch(&mut srv.phase, FetchEvent::ListSupported { now });
                            changed |= rows_changed
                                || was_loading != srv.phase.is_loading()
                                || was_failed != srv.phase.is_failed();
                        }
                        Ok(AutomationEndpoint::Unsupported) => {
                            changed |= !srv.rows.is_empty()
                                || !matches!(srv.phase, FetchPhase::Unsupported);
                            srv.rows.clear();
                            step_fetch(&mut srv.phase, FetchEvent::ListUnsupported);
                        }
                        Err(_) => {
                            changed |= !srv.phase.is_failed();
                            step_fetch(&mut srv.phase, FetchEvent::ListFailed { now });
                        }
                    }
                }
            }
            BgResult::Command {
                server,
                epoch,
                cmd_gen,
                directory,
                offered,
            } => {
                let next = match offered {
                    Some(true) => CmdOffer::Offered,
                    Some(false) => CmdOffer::Absent,
                    None => CmdOffer::Failed { last_at: now },
                };
                let accept = s
                    .kernel
                    .slots
                    .untracked(&AUTOMATIONS)
                    .servers
                    .get(&server)
                    .is_some_and(|srv| {
                        srv.epoch == epoch
                            && srv.cmd_gen == cmd_gen
                            && srv.commands.get(&directory).copied() != Some(next)
                    });
                if accept
                    && let Some(srv) = s
                        .kernel
                        .slots
                        .get_mut(&AUTOMATIONS)
                        .servers
                        .get_mut(&server)
                {
                    srv.commands.insert(directory, next);
                    changed = true;
                }
            }
            BgResult::Mutated {
                server,
                epoch,
                id,
                op,
                res,
            } => {
                changed = true;
                s.kernel.slots.get_mut(&AUTOMATIONS).mutate = MutatePhase::Idle;
                match res {
                    Ok(updated) => {
                        if let Some(srv) = s
                            .kernel
                            .slots
                            .get_mut(&AUTOMATIONS)
                            .servers
                            .get_mut(&server)
                            && srv.epoch == epoch
                        {
                            if op == Operation::Delete {
                                srv.rows.retain(|r| r.id != id);
                            } else if let Some(slot) = srv.rows.iter_mut().find(|r| r.id == id) {
                                if let Some(row) = updated {
                                    *slot = *row;
                                } else if matches!(op, Operation::Pause | Operation::Resume) {
                                    slot.status = if op == Operation::Pause {
                                        AutomationStatus::Paused
                                    } else {
                                        AutomationStatus::Active
                                    };
                                }
                            }
                            step_fetch(&mut srv.phase, FetchEvent::Invalidate);
                        }
                    }
                    Err(err) => crate::status_toast::fail(
                        s,
                        opencode_i18n::t!("common.requestFailed"),
                        &err,
                    ),
                }
            }
        }
    }

    let open = *s.route == Route::Automations && !s.settings_open();
    let stamp_now = |s: &App| PollStamp {
        open,
        runtime: crate::servers::runtime::version(),
        sidecar: crate::servers::runtime::sidecar_stamp(),
        route: rune::Tracked::version(&s.route),
        settings_screen: s.kernel.slots.version(&crate::settings::SETTINGS_SCREEN),
        tabs: rune::Tracked::version(&s.tabs),
        home_return: rune::Tracked::version(&s.gestures.home_return_tab),
        projects: (
            rune::Tracked::id(&s.projects),
            rune::Tracked::version(&s.projects),
        ),
        sessions: if open {
            crate::session_cost::sessions_structural_version(s)
        } else {
            crate::session_cost::sessions_lineage_version(s)
        },
        checkout: s.checkout.version(),
        default_dir: rune::Tracked::version(&s.default_dir),
        locale: opencode_i18n::I18N.locale(),
        slot: s.kernel.slots.version(&AUTOMATIONS),
    };
    let stamp = stamp_now(s);
    let (refresh_selection, fixture_mode, entered_open, sidecar_changed) = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        let prev_stamp = st.poll_stamp.get();
        let stamp_changed = prev_stamp != Some(stamp);
        let due_passed = matches!(st.wake.get(), PollWake::Armed { due } if now + 1e-6 >= due);
        if !changed && !any_landed && !stamp_changed && !due_passed {
            return false;
        }
        let entered_open = prev_stamp.is_some_and(|p| !p.open && open);
        let sidecar_changed = prev_stamp.is_some_and(|p| p.sidecar != stamp.sidecar);
        // The visibility bit in PollStamp invalidates the projection on every reopen.
        // Hidden list and command results still update the source rows and capabilities above.
        (
            open && (stamp_changed || changed),
            st.fixture_mode,
            entered_open,
            sidecar_changed,
        )
    };
    if refresh_selection {
        let all = entries(s);
        let filtered = filtered_entries(s, &all);
        let want_sel = selected_entry(s, &filtered).map(|e| e.key.as_str());
        if s.kernel.slots.untracked(&AUTOMATIONS).selected.as_deref() != want_sel {
            s.kernel.slots.get_mut(&AUTOMATIONS).selected = want_sel.map(str::to_owned);
            changed = true;
        }
    }

    if fixture_mode {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        st.wake.set(PollWake::Idle);
        st.poll_stamp.set(Some(stamp_now(s)));
        return changed;
    }
    if sidecar_changed && !s.kernel.slots.untracked(&AUTOMATIONS).servers.is_empty() {
        for (key, srv) in &mut s.kernel.slots.get_mut(&AUTOMATIONS).servers {
            if crate::servers::runtime::is_local_sidecar(key) {
                srv.cmd_gen = srv.cmd_gen.wrapping_add(1);
                srv.commands.clear();
                changed |= step_fetch(&mut srv.phase, FetchEvent::ServerChanged);
            } else if srv.phase.is_failed()
                || srv
                    .commands
                    .values()
                    .any(|c| matches!(c, CmdOffer::Failed { .. }))
            {
                srv.cmd_gen = srv.cmd_gen.wrapping_add(1);
                srv.commands
                    .retain(|_, c| !matches!(c, CmdOffer::Failed { .. }));
                changed |= step_fetch(&mut srv.phase, FetchEvent::Invalidate);
            }
        }
    }
    if entered_open
        && s.kernel
            .slots
            .untracked(&AUTOMATIONS)
            .servers
            .values()
            .any(|srv| {
                !matches!(srv.phase, FetchPhase::Idle | FetchPhase::Unsupported)
                    || srv
                        .commands
                        .values()
                        .any(|c| matches!(c, CmdOffer::Failed { .. }))
                    || (!srv.commands.is_empty()
                        && !srv
                            .commands
                            .values()
                            .any(|c| matches!(c, CmdOffer::Offered | CmdOffer::Pending)))
            })
    {
        for srv in s.kernel.slots.get_mut(&AUTOMATIONS).servers.values_mut() {
            let clear_absent = !srv.commands.is_empty()
                && !srv
                    .commands
                    .values()
                    .any(|c| matches!(c, CmdOffer::Offered | CmdOffer::Pending));
            let clear_failed = srv
                .commands
                .values()
                .any(|c| matches!(c, CmdOffer::Failed { .. }));
            if clear_absent || clear_failed {
                srv.cmd_gen = srv.cmd_gen.wrapping_add(1);
                srv.commands.retain(|_, c| {
                    !matches!(c, CmdOffer::Failed { .. })
                        && !(clear_absent && *c == CmdOffer::Absent)
                });
            }
            let was_failed = srv.phase.is_failed();
            step_fetch(&mut srv.phase, FetchEvent::EnterTab);
            changed |= clear_failed || (was_failed && !srv.phase.is_failed());
        }
    }
    let listed = crate::servers::runtime::listed();
    // Poll faster while a run is in progress so its output appears soon after it finishes (`opencode#68521`).
    let refresh_window = |srv: &ServerState| -> Option<(f64, f64)> {
        let offered = srv.commands.values().any(|c| *c == CmdOffer::Offered);
        let interval = if open && srv.rows.iter().any(|r| r.running) {
            RUNNING_INTERVAL_SECS
        } else if open {
            OPEN_INTERVAL_SECS
        } else {
            BG_INTERVAL_SECS
        };
        srv.phase
            .refresh_window(open, !srv.rows.is_empty(), offered, interval)
    };
    let is_due = |srv: &ServerState| {
        srv.phase.is_due_now()
            || refresh_window(srv)
                .is_some_and(|(last_at, interval)| now + 1e-6 >= last_at + interval)
    };

    let active_dir = match &*s.route {
        Route::Session { id, .. } => s.session_untracked(id).map(|i| i.directory.clone()),
        Route::Draft(_) => Some(s.draft_dir().to_owned()),
        Route::Home | Route::Automations => None,
    };
    let active_srv = crate::servers::runtime::active(s).clone();
    // Probe at most one already-warm location per server when Automations opens (return tab or
    // server default `""`), plus the single currently selected automation's directory — never
    // every `used_projects()`, tab, or row directory, which would boot every cold project
    // location (and its stdio MCP servers) in parallel.
    let warm_active_dir = open.then(|| return_tab_dir(s, &active_srv)).flatten();
    let selected_dir: Option<(ServerKey, String)> = open
        .then(|| {
            let st = s.kernel.slots.untracked(&AUTOMATIONS);
            let sel_key = st.selected.as_deref()?;
            st.servers.iter().find_map(|(k, srv)| {
                srv.rows
                    .iter()
                    .find(|r| matches_entry_key(k, &r.id, sel_key))
                    .filter(|r| !r.directory.is_empty())
                    .map(|r| (k.clone(), r.directory.clone()))
            })
        })
        .flatten();

    let probe_action = |key: &ServerKey, srv: &ServerState| -> (Option<String>, Option<f64>) {
        let mut wait: Option<f64> = None;
        let check = |d: &str, wait: &mut Option<f64>| match srv.commands.get(d).copied() {
            None => Some(d.to_owned()),
            Some(CmdOffer::Failed { last_at }) if open => {
                let due = last_at + OPEN_INTERVAL_SECS;
                if now + 1e-6 >= due {
                    Some(d.to_owned())
                } else {
                    *wait = Some(wait.map_or(due, |w| w.min(due)));
                    None
                }
            }
            Some(
                CmdOffer::Failed { .. } | CmdOffer::Pending | CmdOffer::Offered | CmdOffer::Absent,
            ) => None,
        };
        if *key == active_srv
            && let Some(d) = active_dir.as_deref().filter(|d| !d.is_empty())
            && let Some(dir) = check(d, &mut wait)
        {
            return (Some(dir), wait);
        }
        if open {
            if let Some((sk, sd)) = &selected_dir
                && sk == key
                && srv.commands.get("") != Some(&CmdOffer::Offered)
                && let Some(dir) = check(sd.as_str(), &mut wait)
            {
                return (Some(dir), wait);
            }
            if !srv
                .commands
                .values()
                .any(|c| matches!(c, CmdOffer::Offered | CmdOffer::Pending))
            {
                if *key == active_srv
                    && let Some(warm) = warm_active_dir.as_deref()
                    && let Some(dir) = check(warm, &mut wait)
                {
                    return (Some(dir), wait);
                }
                if let Some(dir) = check("", &mut wait) {
                    return (Some(dir), wait);
                }
            }
        }
        (None, wait)
    };

    // Inspect untracked first so idle polls never bump the Tracked slot or allocate collections.
    let needs_mut = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        st.servers
            .keys()
            .any(|k| !listed.iter().any(|l| !l.signed_out && l.key == *k))
            || listed.iter().filter(|l| !l.signed_out).any(|item| {
                let Some(srv) = st.servers.get(&item.key) else {
                    return true;
                };
                srv.server.as_ref().is_none_or(|cur| {
                    cur.base != item.server.base || cur.auth_header() != item.server.auth_header()
                }) || is_due(srv)
                    || probe_action(&item.key, srv).0.is_some()
            })
    };

    let (mut to_fetch, mut to_check_cmd) = (Vec::new(), Vec::new());
    if needs_mut {
        let st = s.kernel.slots.get_mut(&AUTOMATIONS);
        st.servers
            .retain(|k, _| listed.iter().any(|l| !l.signed_out && l.key == *k));
        for item in listed.iter().filter(|l| !l.signed_out) {
            let srv = st.servers.entry(item.key.clone()).or_default();
            let target_changed = srv.server.as_ref().is_some_and(|cur| {
                cur.base != item.server.base || cur.auth_header() != item.server.auth_header()
            });
            if target_changed {
                srv.epoch = srv.epoch.wrapping_add(1);
                srv.cmd_gen = srv.cmd_gen.wrapping_add(1);
                srv.rows.clear();
                srv.commands.clear();
                step_fetch(&mut srv.phase, FetchEvent::ServerChanged);
                changed = true;
            }
            srv.server = Some(item.server.clone());
            if is_due(srv) {
                step_fetch(&mut srv.phase, FetchEvent::StartFetch);
                to_fetch.push((item.key.clone(), srv.epoch, item.server.clone()));
            }
            if let Some(d) = probe_action(&item.key, srv).0 {
                srv.commands.insert(d.clone(), CmdOffer::Pending);
                to_check_cmd.push((
                    item.key.clone(),
                    srv.epoch,
                    srv.cmd_gen,
                    item.server.clone(),
                    d,
                ));
            }
        }
    }

    let mut spawn_failed = false;
    if !to_fetch.is_empty() || !to_check_cmd.is_empty() {
        let (results, has_results) = {
            let st = s.kernel.slots.untracked(&AUTOMATIONS);
            (Arc::clone(&st.results), Arc::clone(&st.has_results))
        };
        let waker = s.launch.inbox_wake.clone().or_else(|| (*s.waker).clone());
        for (key, epoch, server) in to_fetch {
            let key_back = key.clone();
            if !spawn_bg(
                "automations-list",
                Arc::clone(&results),
                Arc::clone(&has_results),
                waker.clone(),
                move || BgResult::List {
                    server: key,
                    epoch,
                    res: server.list_automations().map_err(|e| e.to_string()),
                },
            ) && let Some(srv) = s
                .kernel
                .slots
                .get_mut(&AUTOMATIONS)
                .servers
                .get_mut(&key_back)
                && srv.epoch == epoch
            {
                step_fetch(&mut srv.phase, FetchEvent::SpawnFailed);
                spawn_failed = true;
            }
        }
        for (key, epoch, cmd_gen, server, directory) in to_check_cmd {
            let (key_back, dir_back) = (key.clone(), directory.clone());
            if !spawn_bg(
                "automations-cmd",
                Arc::clone(&results),
                Arc::clone(&has_results),
                waker.clone(),
                move || {
                    let offered = server.has_slash_command(&directory, "automation").ok();
                    BgResult::Command {
                        server: key,
                        epoch,
                        cmd_gen,
                        directory,
                        offered,
                    }
                },
            ) && let Some(srv) = s
                .kernel
                .slots
                .get_mut(&AUTOMATIONS)
                .servers
                .get_mut(&key_back)
                && srv.epoch == epoch
                && srv.cmd_gen == cmd_gen
            {
                srv.commands.remove(&dir_back);
                spawn_failed = true;
            }
        }
    }

    // Arm at most one wake for the earliest server that will actually become due next.
    let want_due = s
        .kernel
        .slots
        .untracked(&AUTOMATIONS)
        .servers
        .iter()
        .filter_map(|(k, srv)| {
            let list_due = refresh_window(srv).map(|(last_at, interval)| last_at + interval);
            let cmd_due = probe_action(k, srv).1;
            match (list_due, cmd_due) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        })
        .reduce(f64::min);
    let st = s.kernel.slots.untracked(&AUTOMATIONS);
    let mut wake = st.wake.get();
    if let Some(due) = step_wake(&mut wake, WakeEvent::Sync { now, want_due }) {
        tx.wake_at(due);
    }
    st.wake.set(wake);
    st.poll_stamp.set((!spawn_failed).then(|| stamp_now(s)));

    changed
}
