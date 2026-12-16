//! Multi-server Automations polling, /automation capability check, and pause/resume/delete
//! mutations (packages/app/src/automations/source.ts, model.ts, opencode#66393).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::client::{AutomationEndpoint, Server};
use opencode_kit::model::{AutomationInfo, AutomationStatus};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::slash::{CommandRead, SlashHost};
use crate::{App, Route};

mod entries;
mod mutate;
use super::AUTOMATIONS;
use entries::return_tab_dir;
pub use entries::{
    draft_target, entries, filtered_entries, multi_project, selected_entry, session_title,
};
pub use mutate::{MutatePhase, Operation, is_running, mutate, seed_fixture};

const RUNNING_INTERVAL_SECS: f64 = 1.0;
const OPEN_INTERVAL_SECS: f64 = 5.0;
const BG_INTERVAL_SECS: f64 = 30.0;

static NEXT_CMD_GEN: AtomicU64 = AtomicU64::new(1);

fn next_cmd_gen() -> u64 {
    NEXT_CMD_GEN.fetch_add(1, Ordering::Relaxed)
}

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
    commands: u64,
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

#[derive(Clone, Debug, Default, PartialEq)]
pub enum FetchPhase {
    #[default]
    Idle,
    Pending {
        revalidate: bool,
    },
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
    pub cmd_gen: u64,
}

pub enum BgResult {
    List {
        server: ServerKey,
        res: Result<AutomationEndpoint<Vec<AutomationInfo>>, String>,
    },
    Command {
        server: ServerKey,
        directory: String,
        cmd_gen: u64,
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

fn server_may_offer(srv: &ServerState) -> bool {
    !matches!(srv.phase, FetchPhase::Unsupported)
        && (srv.commands.is_empty() || srv.commands.values().any(|c| *c != CmdOffer::Absent))
}

/// Invalidates cached `/automation` command availability for `server` and, when `refresh_list`
/// is set, queues a list refresh without dirtying the tracked slot when nothing changes.
pub fn invalidate_commands(
    s: &mut App,
    server: &ServerKey,
    directory: Option<&str>,
    refresh_list: bool,
) {
    let next_phase = |phase: &FetchPhase| match phase {
        FetchPhase::Unsupported => Some(FetchPhase::Idle),
        FetchPhase::Loaded { .. } if refresh_list => Some(FetchPhase::Idle),
        FetchPhase::Pending { revalidate: false } if refresh_list => {
            Some(FetchPhase::Pending { revalidate: true })
        }
        _ => None,
    };
    let dirty = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        let Some(srv) = st.servers.get(server) else {
            return;
        };
        let drop_cmd = match directory {
            Some(dir) => srv.commands.contains_key(dir),
            None => !srv.commands.is_empty(),
        };
        drop_cmd || next_phase(&srv.phase).is_some()
    };
    if !dirty {
        return;
    }
    let Some(srv) = s.kernel.slots.get_mut(&AUTOMATIONS).servers.get_mut(server) else {
        return;
    };
    let dropped = match directory {
        Some(dir) => srv.commands.remove(dir).is_some(),
        None => {
            let had = !srv.commands.is_empty();
            srv.commands.clear();
            had
        }
    };
    if dropped {
        srv.cmd_gen = next_cmd_gen();
        srv.commands.retain(|_, c| *c != CmdOffer::Pending);
    }
    if let Some(phase) = next_phase(&srv.phase) {
        srv.phase = phase;
    }
}

pub fn is_loading(s: &App) -> bool {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active = crate::servers::runtime::active(s);
    if let Some(srv) = st.servers.get(active)
        && server_may_offer(srv)
    {
        return matches!(srv.phase, FetchPhase::Idle | FetchPhase::Pending { .. });
    }
    !st.servers
        .values()
        .any(|srv| matches!(srv.phase, FetchPhase::Loaded { .. }))
        && st.servers.values().any(|srv| {
            matches!(srv.phase, FetchPhase::Idle | FetchPhase::Pending { .. })
                && server_may_offer(srv)
        })
}

pub fn is_failed(s: &App) -> bool {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active = crate::servers::runtime::active(s);
    if let Some(srv) = st.servers.get(active)
        && server_may_offer(srv)
    {
        return matches!(srv.phase, FetchPhase::Failed { .. });
    }
    !st.servers
        .values()
        .any(|srv| matches!(srv.phase, FetchPhase::Loaded { .. } | FetchPhase::Pending { .. }))
        && st
            .servers
            .values()
            .any(|srv| matches!(srv.phase, FetchPhase::Failed { .. }) && server_may_offer(srv))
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
                    if matches!(srv.phase, FetchPhase::Pending { revalidate: true }) {
                        if let Ok(AutomationEndpoint::Supported(rows)) = res {
                            srv.rows = rows;
                        }
                        srv.phase = FetchPhase::Idle;
                        changed = true;
                    } else {
                        match res {
                            Ok(AutomationEndpoint::Supported(rows)) => {
                                changed |= srv.rows != rows
                                    || !matches!(srv.phase, FetchPhase::Loaded { .. });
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
            }
            BgResult::Command {
                server,
                directory,
                cmd_gen,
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
                        srv.cmd_gen == cmd_gen
                            && matches!(srv.commands.get(&directory), Some(CmdOffer::Pending))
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
        commands: s.kernel.slots.version(&crate::add_menu::ADD_MENU),
        locale: opencode_i18n::I18N.locale(),
        slot: s.kernel.slots.version(&AUTOMATIONS),
    };
    let stamp = stamp_now(s);
    let (refresh_selection, fixture_mode, revalidate) = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        let prev_stamp = st.poll_stamp.get();
        let stamp_changed = prev_stamp != Some(stamp);
        let due_passed = matches!(st.wake.get(), PollWake::Armed { due } if now + 1e-6 >= due);
        if !changed && !any_landed && !stamp_changed && !due_passed {
            return false;
        }
        let revalidate =
            prev_stamp.is_some_and(|p| (!p.open && open) || p.sidecar != stamp.sidecar);
        // The visibility bit in PollStamp invalidates the projection on every reopen.
        // Hidden list and command results still update the source rows and capabilities above.
        (open && (stamp_changed || changed), st.fixture_mode, revalidate)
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
    if revalidate
        && s.kernel.slots.untracked(&AUTOMATIONS).servers.values().any(|srv| {
            matches!(
                srv.phase,
                FetchPhase::Loaded { .. }
                    | FetchPhase::Failed { .. }
                    | FetchPhase::Pending { revalidate: false }
            ) || srv.commands.values().any(|c| *c != CmdOffer::Offered)
        })
    {
        for srv in s.kernel.slots.get_mut(&AUTOMATIONS).servers.values_mut() {
            match srv.phase {
                FetchPhase::Loaded { .. } | FetchPhase::Failed { .. } => {
                    srv.phase = FetchPhase::Idle;
                }
                FetchPhase::Pending { revalidate: false } => {
                    srv.phase = FetchPhase::Pending { revalidate: true };
                }
                FetchPhase::Idle
                | FetchPhase::Pending { revalidate: true }
                | FetchPhase::Unsupported => {}
            }
            let before = srv.commands.len();
            srv.commands.retain(|_, c| *c == CmdOffer::Offered);
            if srv.commands.len() != before {
                srv.cmd_gen = next_cmd_gen();
            }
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
            FetchPhase::Loaded { last_at }
                if open || !srv.rows.is_empty() || server_may_offer(srv) =>
            {
                Some((last_at, interval))
            }
            FetchPhase::Failed { last_at } if open || offered => Some((last_at, interval)),
            _ => None,
        }
    };
    let is_due = |srv: &ServerState| {
        matches!(srv.phase, FetchPhase::Idle)
            || refresh_window(srv).is_some_and(|(last_at, interval)| now - last_at >= interval)
    };

    let active_srv = crate::servers::runtime::active(s).clone();
    // Probe at most one already-warm location per server when Automations opens (return tab or
    // server default `""`), plus the single currently selected automation's directory — never
    // every `used_projects()`, tab, or row directory, which would boot every cold project
    // location (and its stdio MCP servers) in parallel.
    let warm_active_dir = open.then(|| return_tab_dir(s, &active_srv)).flatten();
    let active_dir = match &*s.route {
        Route::Session { id, .. } => s.session_untracked(id).map(|i| i.directory.clone()),
        Route::Draft(_) => Some(s.draft_dir().to_owned()),
        Route::Home | Route::Automations => None,
    };
    let prefetch_ready = s.slash_prefetch_ready();
    let shared_dir = if *s.route == Route::Automations {
        warm_active_dir.as_deref()
    } else if prefetch_ready {
        active_dir.as_deref()
    } else {
        None
    };
    // Read the scoped slot even on a cache hit or a newly listed server. Only defer to
    // prefetch while it can supply the answer; a failed read falls back to our own probe.
    let shared = shared_dir.and_then(|dir| match s.slash().command_read(&active_srv, dir) {
        CommandRead::Loaded(commands) => Some(if commands.iter().any(|c| c.name == "automation") {
            CmdOffer::Offered
        } else {
            CmdOffer::Absent
        }),
        CommandRead::Pending if prefetch_ready => Some(CmdOffer::Pending),
        CommandRead::Pending | CommandRead::Failed => None,
    });
    let cached = shared.filter(|offer| *offer != CmdOffer::Pending);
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
                if now >= due {
                    Some(d.to_owned())
                } else {
                    *wait = Some(wait.map_or(due, |w| w.min(due)));
                    None
                }
            }
            Some(
                CmdOffer::Failed { .. }
                | CmdOffer::Pending
                | CmdOffer::Offered
                | CmdOffer::Absent,
            ) => None,
        };
        if *key == active_srv
            && shared.is_none()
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
                    || (item.key == active_srv && cached.is_some_and(|offer| {
                        shared_dir.is_some_and(|dir| srv.commands.get(dir) != Some(&offer))
                    }))
                    || probe_action(&item.key, srv).0.is_some()
            })
    };

    let (mut to_fetch, mut to_check_cmd) = (Vec::new(), Vec::new());
    if needs_mut {
        let st = s.kernel.slots.get_mut(&AUTOMATIONS);
        st.servers
            .retain(|k, _| listed.iter().any(|l| !l.signed_out && l.key == *k));
        for item in listed.iter().filter(|l| !l.signed_out) {
            let srv = st.servers.entry(item.key.clone()).or_insert_with(|| ServerState {
                cmd_gen: next_cmd_gen(),
                ..ServerState::default()
            });
            srv.server = Some(item.server.clone());
            if item.key == active_srv && let (Some(dir), Some(offer)) = (shared_dir, cached)
                && srv.commands.get(dir) != Some(&offer)
            {
                srv.commands.insert(dir.to_owned(), offer);
                changed = true;
            }
            if is_due(srv) {
                srv.phase = FetchPhase::Pending { revalidate: false };
                to_fetch.push((item.key.clone(), item.server.clone()));
            }
            if let Some(d) = probe_action(&item.key, srv).0 {
                srv.commands.insert(d.clone(), CmdOffer::Pending);
                to_check_cmd.push((item.key.clone(), item.server.clone(), d, srv.cmd_gen));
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
        for (key, server, directory, cmd_gen) in to_check_cmd {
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
                        cmd_gen,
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
