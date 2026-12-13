//! Multi-server Automations polling, /automation capability check, and pause/resume/delete
//! mutations (packages/app/src/automations/source.ts, model.ts, opencode#66393).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::client::{AutomationEndpoint, Server};
use opencode_kit::model::{AutomationInfo, AutomationStatus};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::{App, Route};

mod entries;
use super::{AUTOMATIONS, DeleteModal};
pub use entries::{entries, filtered_entries, multi_project, selected_entry, session_title};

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

/// Explicit timer-arming state machine for automations polling so each due deadline is
/// scheduled once instead of pushing a fresh relative `wake_after` on every poll (which creates a
/// self-sustaining idle wake echo chamber).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PollWake {
    #[default]
    Idle,
    Armed {
        due: f64,
    },
}

enum WakeEvent {
    Sync { now: f64, want_due: Option<f64> },
}

fn step_wake(state: &mut PollWake, event: WakeEvent) -> Option<f64> {
    let WakeEvent::Sync { now, want_due } = event;
    match (*state, want_due) {
        (_, None) => {
            *state = PollWake::Idle;
            None
        }
        (PollWake::Armed { due: prev }, Some(due)) if prev > now + 1e-6 && prev <= due + 1e-6 => {
            None
        }
        (_, Some(due)) => {
            *state = PollWake::Armed { due };
            Some(due)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Pause,
    Resume,
    Run,
    Delete,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum FetchPhase {
    #[default]
    Idle,
    Pending,
    Loaded {
        last_at: f64,
    },
    Unsupported,
    Failed {
        last_at: f64,
    },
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
        res: Result<AutomationEndpoint<Vec<AutomationInfo>>, String>,
    },
    Command {
        server: ServerKey,
        directory: String,
        offered: Option<bool>,
    },
    Mutated {
        server: ServerKey,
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

fn spawn_bg(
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

/// Whether `entry` is currently running (reported by the server or triggered via `Run now` before
/// the server's next list response arrives, `packages/app/src/automations/model.ts`, `opencode#68521`).
pub fn is_running(s: &App, entry: &Entry) -> bool {
    entry.row.running
        || matches!(&s.kernel.slots.get(&AUTOMATIONS).mutate, MutatePhase::Pending { key, op: Operation::Run } if *key == entry.key)
}

pub fn is_loading(s: &App) -> bool {
    s.kernel
        .slots
        .get(&AUTOMATIONS)
        .servers
        .values()
        .any(|srv| matches!(srv.phase, FetchPhase::Pending))
}

pub fn is_failed(s: &App) -> bool {
    s.kernel
        .slots
        .get(&AUTOMATIONS)
        .servers
        .values()
        .any(|srv| {
            matches!(srv.phase, FetchPhase::Failed { .. })
                && (srv.commands.is_empty()
                    || srv.commands.values().any(|c| *c != CmdOffer::Absent))
        })
}

fn return_tab_dir(s: &App, server: &ServerKey) -> Option<String> {
    let uid = s.gestures.home_return_tab.as_deref()?;
    let tab = s.tab(uid).filter(|t| t.server == *server)?;
    let dir = s
        .session(&tab.id)
        .map(|i| i.directory.as_str())
        .filter(|d| !d.is_empty())
        .unwrap_or(tab.directory.as_str());
    (!dir.is_empty()).then(|| dir.to_owned())
}

fn default_draft_dir(s: &App, server: &ServerKey) -> Option<String> {
    if let Some(dir) = return_tab_dir(s, server) {
        return Some(dir);
    }
    if server == crate::servers::runtime::active(s) {
        if let Some(dir) = s
            .last_used_project()
            .map(|p| p.directory.as_str())
            .filter(|d| !d.is_empty())
        {
            return Some(dir.to_owned());
        }
        if let Some(dir) = crate::start_location::server_directory(s).filter(|d| !d.is_empty()) {
            return Some(dir.to_owned());
        }
        return (!s.default_dir.is_empty()).then(|| (*s.default_dir).clone());
    }
    s.tabs
        .iter()
        .find(|t| t.server == *server && !t.directory.is_empty())
        .map(|t| t.directory.clone())
}

pub fn draft_target(s: &App, selected: Option<&Entry>) -> Option<(ServerKey, String)> {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    if let Some(entry) = selected {
        let srv = st.servers.get(&entry.server)?;
        let offered = srv.commands.get(&entry.row.directory) == Some(&CmdOffer::Offered)
            || srv.commands.get("") == Some(&CmdOffer::Offered);
        return offered.then(|| (entry.server.clone(), entry.row.directory.clone()));
    }
    let active = crate::servers::runtime::active(s);
    let pick = |key: &ServerKey, srv: &ServerState| -> Option<String> {
        if let Some((d, _)) = srv
            .commands
            .iter()
            .find(|(d, c)| !d.is_empty() && **c == CmdOffer::Offered)
        {
            return Some(d.clone());
        }
        if srv.commands.get("") == Some(&CmdOffer::Offered) {
            return default_draft_dir(s, key);
        }
        None
    };
    if let Some(dir) = st.servers.get(active).and_then(|srv| pick(active, srv)) {
        return Some((active.clone(), dir));
    }
    st.servers
        .iter()
        .find_map(|(k, srv)| pick(k, srv).map(|d| (k.clone(), d)))
}

pub fn mutate(s: &mut App, entry: &Entry, op: Operation, tx: &mut Tx) {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    if !matches!(st.mutate, MutatePhase::Idle) {
        return;
    }
    if st.fixture_mode {
        apply_fixture_mutation(s, &entry.server, &entry.row.id, op);
        tx.instant();
        return;
    }
    let Some(server) = st.servers.get(&entry.server).and_then(|v| v.server.clone()) else {
        return;
    };
    let (srv_key, id, key) = (
        entry.server.clone(),
        entry.row.id.clone(),
        entry.key.clone(),
    );
    let (results, has_results) = {
        let st = s.kernel.slots.get_mut(&AUTOMATIONS);
        st.mutate = MutatePhase::Pending { key, op };
        (Arc::clone(&st.results), Arc::clone(&st.has_results))
    };
    if !spawn_bg(
        "automation-mutate",
        results,
        has_results,
        (*s.waker).clone(),
        move || {
            let res = match op {
                Operation::Pause => server
                    .pause_automation(&id)
                    .map(|o| o.map(Box::new))
                    .map_err(|e| e.to_string()),
                Operation::Resume => server
                    .resume_automation(&id)
                    .map(|o| o.map(Box::new))
                    .map_err(|e| e.to_string()),
                Operation::Run => server
                    .run_automation(&id)
                    .map(|o| o.map(Box::new))
                    .map_err(|e| e.to_string()),
                Operation::Delete => server
                    .delete_automation(&id)
                    .map(|()| None)
                    .map_err(|e| e.to_string()),
            };
            BgResult::Mutated {
                server: srv_key,
                id,
                op,
                res,
            }
        },
    ) {
        s.kernel.slots.get_mut(&AUTOMATIONS).mutate = MutatePhase::Idle;
    }
}

fn apply_fixture_mutation(s: &mut App, server: &ServerKey, id: &str, op: Operation) {
    let now_ms = *s.now_ms;
    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
    let Some(srv) = st.servers.get_mut(server) else {
        return;
    };
    if op == Operation::Delete {
        srv.rows.retain(|r| r.id != id);
    } else if let Some(r) = srv.rows.iter_mut().find(|r| r.id == id) {
        match op {
            Operation::Pause => r.status = AutomationStatus::Paused,
            Operation::Resume => r.status = AutomationStatus::Active,
            Operation::Run => {
                r.run_count += 1;
                r.last_run_at = Some(now_ms);
            }
            Operation::Delete => unreachable!(),
        }
        r.time.updated = now_ms;
    }
    st.delete_modal = DeleteModal::Closed;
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
            BgResult::List { server, res } => {
                if let Some(srv) = s
                    .kernel
                    .slots
                    .get_mut(&AUTOMATIONS)
                    .servers
                    .get_mut(&server)
                {
                    match res {
                        Ok(AutomationEndpoint::Supported(rows)) => {
                            changed |=
                                srv.rows != rows || !matches!(srv.phase, FetchPhase::Loaded { .. });
                            srv.rows = rows;
                            srv.phase = FetchPhase::Loaded { last_at: now };
                        }
                        Ok(AutomationEndpoint::Unsupported) => {
                            changed |= !srv.rows.is_empty()
                                || !matches!(srv.phase, FetchPhase::Unsupported);
                            srv.rows.clear();
                            srv.phase = FetchPhase::Unsupported;
                        }
                        Err(_) => {
                            changed |= !matches!(srv.phase, FetchPhase::Failed { .. });
                            srv.phase = FetchPhase::Failed { last_at: now };
                        }
                    }
                }
            }
            BgResult::Command {
                server,
                directory,
                offered,
            } => {
                let next = match offered {
                    Some(true) => CmdOffer::Offered,
                    Some(false) => CmdOffer::Absent,
                    None => CmdOffer::Failed { last_at: now },
                };
                let prev = s
                    .kernel
                    .slots
                    .untracked(&AUTOMATIONS)
                    .servers
                    .get(&server)
                    .and_then(|srv| srv.commands.get(&directory).copied());
                if prev != Some(next)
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
                            srv.phase = FetchPhase::Idle;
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
    let (refresh_selection, fixture_mode, retry_failed) = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        let prev_stamp = st.poll_stamp.get();
        let stamp_changed = prev_stamp != Some(stamp);
        let due_passed = matches!(st.wake.get(), PollWake::Armed { due } if now + 1e-6 >= due);
        if !changed && !any_landed && !stamp_changed && !due_passed {
            return false;
        }
        let retry_failed =
            prev_stamp.is_some_and(|p| (!p.open && open) || p.sidecar != stamp.sidecar);
        // The visibility bit in PollStamp invalidates the projection on every reopen.
        // Hidden list and command results still update the source rows and capabilities above.
        (open && (stamp_changed || changed), st.fixture_mode, retry_failed)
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
    if retry_failed
        && s.kernel.slots.untracked(&AUTOMATIONS).servers.values().any(|srv| {
            matches!(srv.phase, FetchPhase::Failed { .. })
                || srv.commands.values().any(|c| matches!(c, CmdOffer::Failed { .. }))
        })
    {
        for srv in s.kernel.slots.get_mut(&AUTOMATIONS).servers.values_mut() {
            if matches!(srv.phase, FetchPhase::Failed { .. }) {
                srv.phase = FetchPhase::Idle;
            }
            srv.commands.retain(|_, c| !matches!(c, CmdOffer::Failed { .. }));
        }
        changed = true;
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
        match srv.phase {
            FetchPhase::Loaded { last_at } if !srv.rows.is_empty() || offered => {
                Some((last_at, interval))
            }
            FetchPhase::Failed { last_at }
                if open
                    || offered
                    || srv.commands.is_empty()
                    || srv.commands.values().any(|c| !matches!(c, CmdOffer::Absent)) =>
            {
                Some((last_at, interval))
            }
            _ => None,
        }
    };
    let is_due = |srv: &ServerState| {
        matches!(srv.phase, FetchPhase::Idle)
            || refresh_window(srv).is_some_and(|(last_at, interval)| now - last_at >= interval)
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

    let cmd_interval = if open { OPEN_INTERVAL_SECS } else { BG_INTERVAL_SECS };
    let probe_action = |key: &ServerKey, srv: &ServerState| -> (Option<String>, Option<f64>) {
        let mut wait: Option<f64> = None;
        let check = |d: &str, wait: &mut Option<f64>| match srv.commands.get(d).copied() {
            None => Some(d.to_owned()),
            Some(CmdOffer::Failed { last_at }) => {
                let due = last_at + cmd_interval;
                if now >= due {
                    Some(d.to_owned())
                } else {
                    *wait = Some(wait.map_or(due, |w| w.min(due)));
                    None
                }
            }
            Some(CmdOffer::Pending | CmdOffer::Offered | CmdOffer::Absent) => None,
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
            if !srv.commands.values().any(|c| matches!(c, CmdOffer::Offered | CmdOffer::Pending)) {
                let fallback = if *key == active_srv {
                    warm_active_dir.as_deref().unwrap_or("")
                } else {
                    ""
                };
                if let Some(dir) = check(fallback, &mut wait) {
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
            srv.server = Some(item.server.clone());
            if is_due(srv) {
                srv.phase = FetchPhase::Pending;
                to_fetch.push((item.key.clone(), item.server.clone()));
            }
            if let Some(d) = probe_action(&item.key, srv).0 {
                srv.commands.insert(d.clone(), CmdOffer::Pending);
                to_check_cmd.push((item.key.clone(), item.server.clone(), d));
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
        for (key, server) in to_fetch {
            let key_back = key.clone();
            if !spawn_bg(
                "automations-list",
                Arc::clone(&results),
                Arc::clone(&has_results),
                waker.clone(),
                move || BgResult::List {
                    server: key,
                    res: server.list_automations().map_err(|e| e.to_string()),
                },
            ) && let Some(srv) = s
                .kernel
                .slots
                .get_mut(&AUTOMATIONS)
                .servers
                .get_mut(&key_back)
            {
                srv.phase = FetchPhase::Idle;
                spawn_failed = true;
            }
        }
        for (key, server, directory) in to_check_cmd {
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

pub fn seed_fixture(s: &mut App, rows: Vec<AutomationInfo>, offered_dirs: &[&str]) {
    let key = crate::servers::runtime::active(s).clone();
    let commands = offered_dirs
        .iter()
        .map(|d| ((*d).to_owned(), CmdOffer::Offered))
        .collect();
    let mut servers = BTreeMap::new();
    servers.insert(
        key,
        ServerState {
            server: None,
            phase: FetchPhase::Loaded { last_at: *s.clock },
            rows,
            commands,
        },
    );
    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
    st.fixture_mode = true;
    st.servers = servers;
    st.query = Default::default();
    st.selected = None;
    st.show_done = false;
    st.folds = Default::default();
    st.mutate = MutatePhase::Idle;
    st.delete_modal = DeleteModal::Closed;
}
