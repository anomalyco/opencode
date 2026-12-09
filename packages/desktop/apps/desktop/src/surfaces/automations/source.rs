//! Multi-server Automations polling, /automation capability check, and pause/resume/delete
//! mutations (packages/app/src/automations/source.ts, model.ts, opencode#66393).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use opencode_kit::client::{AutomationEndpoint, Server};
use opencode_kit::model::{AutomationAction, AutomationInfo, AutomationStatus};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::{App, Route};

use super::format::{compare_automations, trigger_label};
use super::{AUTOMATIONS, DeleteModal};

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
    Armed { due: f64 },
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
        (PollWake::Armed { due: prev }, Some(due)) if prev > now + 1e-6 && prev <= due + 1e-6 => None,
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
    Loaded { last_at: f64 },
    Unsupported,
    Failed { last_at: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdOffer {
    Pending,
    Offered,
    Absent,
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
    Pending { key: String, op: Operation },
}

pub enum BgResult {
    List { server: ServerKey, res: Result<AutomationEndpoint<Vec<AutomationInfo>>, String> },
    Command { server: ServerKey, directory: String, offered: bool },
    Mutated { server: ServerKey, id: String, op: Operation, res: Result<Option<Box<AutomationInfo>>, String> },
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

/// The title of session `id` on `server`, when the app knows it: from the server the window works
/// against, or from an open tab.
pub fn session_title(s: &App, server: &ServerKey, id: &str) -> Option<String> {
    if server == crate::servers::runtime::active(s)
        && let Some(info) = s.session(id)
        && !info.title.trim().is_empty()
    {
        return Some(info.title.to_string());
    }
    s.tabs
        .iter()
        .find(|t| !t.is_draft() && t.server == *server && t.id == id && !t.title.trim().is_empty())
        .map(|t| t.title.clone())
}

pub fn entries(s: &App) -> Vec<Entry> {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active_srv = crate::servers::runtime::active(s);
    let mut out = Vec::new();
    for (srv_key, srv) in &st.servers {
        let on_active = srv_key == active_srv;
        for row in &srv.rows {
            let project_name = if on_active {
                s.projects
                    .iter()
                    .find(|p| p.id == row.project_id && (row.project_id != "global" || p.directory == row.directory))
                    .map(|p| p.name.clone())
            } else {
                None
            }
            // An unknown project's ID is a hash; its folder name reads better
            // (packages/app/src/automations/model.ts:projectName).
            .unwrap_or_else(|| {
                row.directory
                    .rsplit(['/', '\\'])
                    .find(|seg| !seg.is_empty())
                    .map_or_else(|| row.directory.clone(), str::to_owned)
            });
            let creator = row.session_id.as_deref().and_then(|id| session_title(s, srv_key, id));
            let recipient = match &row.action {
                AutomationAction::Prompt { to: opencode_kit::model::AutomationTarget::Session(id), .. } => session_title(s, srv_key, id),
                _ => None,
            };
            out.push(Entry {
                key: entry_key(srv_key, &row.id),
                server: srv_key.clone(),
                project_name,
                creator,
                recipient,
                trigger: trigger_label(row),
                row: row.clone(),
            });
        }
    }
    out.sort_by(|a, b| compare_automations(&a.row, &b.row));
    out
}

pub fn filtered_entries<'a>(s: &App, all: &'a [Entry]) -> Vec<&'a Entry> {
    let raw = s.kernel.slots.get(&AUTOMATIONS).query.text.trim();
    if raw.is_empty() {
        return all.iter().collect();
    }
    let needle = raw.to_lowercase();
    let mut hay = String::new();
    all.iter()
        .filter(|e| {
            hay.clear();
            let mut push = |part: &str| {
                if !part.is_empty() {
                    hay.push(' ');
                    hay.push_str(part);
                }
            };
            push(&e.row.name);
            push(&e.row.id);
            push(&e.trigger);
            push(&e.project_name);
            push(&e.row.directory);
            if let Some(c) = &e.creator { push(c); }
            if let Some(r) = &e.recipient { push(r); }
            if let Some(id) = &e.row.session_id { push(id); }
            if let AutomationAction::Prompt { to: opencode_kit::model::AutomationTarget::Session(id), .. } = &e.row.action { push(id); }
            if let opencode_kit::model::AutomationTrigger::Event { server, .. } = &e.row.trigger {
                push(server);
            }
            match &e.row.action {
                AutomationAction::Prompt { prompt, .. } => push(prompt),
                AutomationAction::Code { code, .. } => push(code),
                AutomationAction::Shell { command } => push(command),
            }
            hay.to_lowercase().contains(&needle)
        })
        .collect()
}

pub fn selected_entry<'a>(s: &App, filtered: &[&'a Entry]) -> Option<&'a Entry> {
    let sel = s.kernel.slots.get(&AUTOMATIONS).selected.as_deref();
    sel.and_then(|k| filtered.iter().copied().find(|e| e.key == k))
        .or_else(|| filtered.first().copied())
}

pub fn multi_project(all: &[Entry]) -> bool {
    let set: HashSet<&str> = all.iter().map(|e| e.project_name.as_str()).collect();
    set.len() > 1
}

/// Whether `entry` is currently running (reported by the server or triggered via `Run now` before
/// the server's next list response arrives, `packages/app/src/automations/model.ts`, `opencode#68521`).
pub fn is_running(s: &App, entry: &Entry) -> bool {
    entry.row.running
        || matches!(
            &s.kernel.slots.get(&AUTOMATIONS).mutate,
            MutatePhase::Pending { key, op: Operation::Run } if *key == entry.key
        )
}

pub fn is_loading(s: &App) -> bool {
    s.kernel.slots.get(&AUTOMATIONS).servers.values().any(|srv| matches!(srv.phase, FetchPhase::Pending))
}

pub fn is_failed(s: &App) -> bool {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    st.servers.values().any(|srv| {
        matches!(srv.phase, FetchPhase::Failed { .. })
            && srv.commands.values().any(|c| *c == CmdOffer::Offered)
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
        if let Some(dir) = s.last_used_project().map(|p| p.directory.as_str()).filter(|d| !d.is_empty()) {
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
        if srv.commands.get(&entry.row.directory) == Some(&CmdOffer::Offered)
            || srv.commands.get("") == Some(&CmdOffer::Offered)
        {
            return Some((entry.server.clone(), entry.row.directory.clone()));
        }
        return None;
    }
    let active = crate::servers::runtime::active(s);
    let pick = |key: &ServerKey, srv: &ServerState| -> Option<String> {
        if let Some((d, _)) = srv.commands.iter().find(|(d, c)| !d.is_empty() && **c == CmdOffer::Offered) {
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
    st.servers.iter().find_map(|(k, srv)| pick(k, srv).map(|d| (k.clone(), d)))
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
    let Some(server) = st.servers.get(&entry.server).and_then(|v| v.server.clone()) else { return };
    let (srv_key, id, key) = (entry.server.clone(), entry.row.id.clone(), entry.key.clone());
    let (results, has_results) = {
        let st = s.kernel.slots.get_mut(&AUTOMATIONS);
        st.mutate = MutatePhase::Pending { key, op };
        (Arc::clone(&st.results), Arc::clone(&st.has_results))
    };
    let waker = (*s.waker).clone();
    if rune::task::spawn("automation-mutate", move || {
        let res = match op {
            Operation::Pause => server.pause_automation(&id).map(|o| o.map(Box::new)).map_err(|e| e.to_string()),
            Operation::Resume => server.resume_automation(&id).map(|o| o.map(Box::new)).map_err(|e| e.to_string()),
            Operation::Run => server.run_automation(&id).map(|o| o.map(Box::new)).map_err(|e| e.to_string()),
            Operation::Delete => server.delete_automation(&id).map(|()| None).map_err(|e| e.to_string()),
        };
        if let Ok(mut q) = results.lock() {
            q.push(BgResult::Mutated { server: srv_key, id, op, res });
        }
        has_results.store(true, Ordering::Release);
        if let Some(w) = waker {
            w();
        }
    })
    .is_err()
    {
        s.kernel.slots.get_mut(&AUTOMATIONS).mutate = MutatePhase::Idle;
    }
}

fn apply_fixture_mutation(s: &mut App, server: &ServerKey, id: &str, op: Operation) {
    let now_ms = *s.now_ms;
    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
    let Some(srv) = st.servers.get_mut(server) else { return };
    match op {
        Operation::Pause => {
            if let Some(r) = srv.rows.iter_mut().find(|r| r.id == id) {
                r.status = AutomationStatus::Paused;
                r.time.updated = now_ms;
            }
        }
        Operation::Resume => {
            if let Some(r) = srv.rows.iter_mut().find(|r| r.id == id) {
                r.status = AutomationStatus::Active;
                r.time.updated = now_ms;
            }
        }
        Operation::Run => {
            if let Some(r) = srv.rows.iter_mut().find(|r| r.id == id) {
                r.run_count += 1;
                r.last_run_at = Some(now_ms);
                r.time.updated = now_ms;
            }
        }
        Operation::Delete => {
            srv.rows.retain(|r| r.id != id);
        }
    }
    st.delete_modal = DeleteModal::Closed;
}

pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    let landed: Vec<BgResult> = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        if st.has_results.swap(false, Ordering::AcqRel) {
            st.results.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    let any_landed = !landed.is_empty();
    for msg in landed {
        match msg {
            BgResult::List { server, res } => {
                let st = s.kernel.slots.get_mut(&AUTOMATIONS);
                if let Some(srv) = st.servers.get_mut(&server) {
                    match res {
                        Ok(AutomationEndpoint::Supported(rows)) => {
                            let rows_changed = srv.rows != rows || !matches!(srv.phase, FetchPhase::Loaded { .. });
                            srv.rows = rows;
                            srv.phase = FetchPhase::Loaded { last_at: now };
                            changed |= rows_changed;
                        }
                        Ok(AutomationEndpoint::Unsupported) => {
                            let was_changed = !srv.rows.is_empty() || !matches!(srv.phase, FetchPhase::Unsupported);
                            srv.rows.clear();
                            srv.phase = FetchPhase::Unsupported;
                            changed |= was_changed;
                        }
                        Err(_) => {
                            let was_changed = !matches!(srv.phase, FetchPhase::Failed { .. });
                            srv.phase = FetchPhase::Failed { last_at: now };
                            changed |= was_changed;
                        }
                    }
                }
            }
            BgResult::Command { server, directory, offered } => {
                let next = if offered { CmdOffer::Offered } else { CmdOffer::Absent };
                let prev = s
                    .kernel
                    .slots
                    .untracked(&AUTOMATIONS)
                    .servers
                    .get(&server)
                    .and_then(|srv| srv.commands.get(&directory).copied());
                if prev != Some(next) {
                    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
                    if let Some(srv) = st.servers.get_mut(&server) {
                        srv.commands.insert(directory, next);
                        changed = true;
                    }
                }
            }
            BgResult::Mutated { server, id, op, res } => {
                changed = true;
                {
                    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
                    st.mutate = MutatePhase::Idle;
                }
                match res {
                    Ok(updated) => {
                        let st = s.kernel.slots.get_mut(&AUTOMATIONS);
                        if let Some(srv) = st.servers.get_mut(&server) {
                            match op {
                                Operation::Delete => srv.rows.retain(|r| r.id != id),
                                Operation::Run => {
                                    if let Some(row) = updated
                                        && let Some(slot) = srv.rows.iter_mut().find(|r| r.id == id)
                                    {
                                        *slot = *row;
                                    }
                                }
                                Operation::Pause | Operation::Resume => {
                                    if let Some(row) = updated {
                                        if let Some(slot) = srv.rows.iter_mut().find(|r| r.id == id) {
                                            *slot = *row;
                                        }
                                    } else if let Some(slot) = srv.rows.iter_mut().find(|r| r.id == id) {
                                        slot.status = if op == Operation::Pause {
                                            AutomationStatus::Paused
                                        } else {
                                            AutomationStatus::Active
                                        };
                                    }
                                }
                            }
                            srv.phase = FetchPhase::Idle;
                        }
                    }
                    Err(err) => {
                        crate::status_toast::fail(s, opencode_i18n::t!("common.requestFailed"), &err);
                    }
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
        projects: (rune::Tracked::id(&s.projects), rune::Tracked::version(&s.projects)),
        sessions: (rune::Tracked::id(&s.sessions), rune::Tracked::version(&s.sessions)),
        checkout: s.checkout.version(),
        default_dir: rune::Tracked::version(&s.default_dir),
        locale: opencode_i18n::I18N.locale(),
        slot: s.kernel.slots.version(&AUTOMATIONS),
    };
    let stamp = stamp_now(s);
    let (stamp_changed, any_rows, has_sel, fixture_mode) = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        let stamp_changed = st.poll_stamp.get() != Some(stamp);
        let due_passed = matches!(st.wake.get(), PollWake::Armed { due } if now + 1e-6 >= due);
        if !changed && !any_landed && !stamp_changed && !due_passed {
            return false;
        }
        (stamp_changed, st.servers.values().any(|srv| !srv.rows.is_empty()), st.selected.is_some(), st.fixture_mode)
    };
    if any_rows && ((open && stamp_changed) || changed) {
        let all = entries(s);
        let filtered = filtered_entries(s, &all);
        let want_sel = selected_entry(s, &filtered).map(|e| e.key.as_str());
        if s.kernel.slots.untracked(&AUTOMATIONS).selected.as_deref() != want_sel {
            s.kernel.slots.get_mut(&AUTOMATIONS).selected = want_sel.map(str::to_owned);
            changed = true;
        }
    } else if !any_rows && has_sel {
        s.kernel.slots.get_mut(&AUTOMATIONS).selected = None;
        changed = true;
    }

    if fixture_mode {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        st.wake.set(PollWake::Idle);
        st.poll_stamp.set(Some(stamp_now(s)));
        return changed;
    }
    let listed = crate::servers::runtime::listed();
    // Poll faster while a run is in progress so its output appears soon after it finishes (`opencode#68521`).
    let interval_for = |srv: &ServerState| -> f64 {
        if open && srv.rows.iter().any(|r| r.running) {
            RUNNING_INTERVAL_SECS
        } else if open {
            OPEN_INTERVAL_SECS
        } else {
            BG_INTERVAL_SECS
        }
    };
    let active_dir = match &*s.route {
        Route::Session { id, .. } => s.session(id).map(|i| i.directory.clone()),
        Route::Draft(_) => Some(s.draft_dir().to_owned()),
        Route::Home | Route::Automations => None,
    };
    let active_srv = crate::servers::runtime::active(s).clone();
    // Probe at most one already-warm location per server when Automations opens (return tab or
    // server default `""`), plus the single currently selected automation's directory — never
    // every `used_projects()`, tab, or row directory, which would boot every cold project
    // location (and its stdio MCP servers) in parallel.
    let warm_active_dir = open.then(|| return_tab_dir(s, &active_srv)).flatten();
    let selected_dir: Option<(ServerKey, String)> = if open {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        st.selected.as_deref().and_then(|sel_key| {
            st.servers.iter().find_map(|(k, srv)| {
                srv.rows
                    .iter()
                    .find(|r| matches_entry_key(k, &r.id, sel_key))
                    .filter(|r| !r.directory.is_empty())
                    .map(|r| (k.clone(), r.directory.clone()))
            })
        })
    } else {
        None
    };

    let is_due = |srv: &ServerState| -> bool {
        let offered = srv.commands.values().any(|c| *c == CmdOffer::Offered);
        let interval = interval_for(srv);
        match srv.phase {
            FetchPhase::Idle => true,
            FetchPhase::Loaded { last_at } if (!srv.rows.is_empty() || offered) && now - last_at >= interval => true,
            FetchPhase::Failed { last_at } if offered && now - last_at >= interval => true,
            _ => false,
        }
    };

    let probe_dir_for = |key: &ServerKey, srv: &ServerState| -> Option<String> {
        if *key == active_srv
            && let Some(d) = active_dir.as_deref().filter(|d| !d.is_empty())
            && !srv.commands.contains_key(d)
        {
            return Some(d.to_owned());
        }
        if !open {
            return None;
        }
        if let Some((sk, sd)) = &selected_dir
            && sk == key
            && !srv.commands.contains_key(sd)
            && srv.commands.get("") != Some(&CmdOffer::Offered)
        {
            return Some(sd.clone());
        }
        if !srv.commands.values().any(|c| matches!(c, CmdOffer::Offered | CmdOffer::Pending)) {
            let fallback = if *key == active_srv {
                warm_active_dir.as_deref().unwrap_or("")
            } else {
                ""
            };
            if !srv.commands.contains_key(fallback) {
                return Some(fallback.to_owned());
            }
        }
        None
    };

    // Inspect untracked first so idle polls never bump the Tracked slot or allocate collections.
    let needs_mut = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        st.servers.keys().any(|k| !listed.iter().any(|l| !l.signed_out && l.key == *k))
            || listed.iter().filter(|l| !l.signed_out).any(|item| {
                let Some(srv) = st.servers.get(&item.key) else {
                    return true;
                };
                if srv
                    .server
                    .as_ref()
                    .is_none_or(|cur| cur.base != item.server.base || cur.auth_header() != item.server.auth_header())
                {
                    return true;
                }
                is_due(srv) || probe_dir_for(&item.key, srv).is_some()
            })
    };

    let mut to_fetch: Vec<(ServerKey, Server)> = Vec::new();
    let mut to_check_cmd: Vec<(ServerKey, Server, String)> = Vec::new();

    if needs_mut {
        let st = s.kernel.slots.get_mut(&AUTOMATIONS);
        st.servers.retain(|k, _| listed.iter().any(|l| !l.signed_out && l.key == *k));

        for item in &listed {
            if item.signed_out {
                continue;
            }
            let srv = st.servers.entry(item.key.clone()).or_default();
            srv.server = Some(item.server.clone());

            if is_due(srv) {
                srv.phase = FetchPhase::Pending;
                to_fetch.push((item.key.clone(), item.server.clone()));
            }

            if let Some(d) = probe_dir_for(&item.key, srv) {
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
            let (results, has_results, waker, key_back) =
                (Arc::clone(&results), Arc::clone(&has_results), waker.clone(), key.clone());
            if rune::task::spawn("automations-list", move || {
                let res = server.list_automations().map_err(|e| e.to_string());
                if let Ok(mut q) = results.lock() {
                    q.push(BgResult::List { server: key, res });
                }
                has_results.store(true, Ordering::Release);
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
            && let Some(srv) = s.kernel.slots.get_mut(&AUTOMATIONS).servers.get_mut(&key_back)
            {
                srv.phase = FetchPhase::Idle;
                spawn_failed = true;
            }
        }

        for (key, server, directory) in to_check_cmd {
            let (results, has_results, waker, key_back, dir_back) =
                (Arc::clone(&results), Arc::clone(&has_results), waker.clone(), key.clone(), directory.clone());
            if rune::task::spawn("automations-cmd", move || {
                let offered = server.has_slash_command(&directory, "automation").unwrap_or(false);
                if let Ok(mut q) = results.lock() {
                    q.push(BgResult::Command { server: key, directory, offered });
                }
                has_results.store(true, Ordering::Release);
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
            && let Some(srv) = s.kernel.slots.get_mut(&AUTOMATIONS).servers.get_mut(&key_back)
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
        .values()
        .filter_map(|srv| {
            let offered = srv.commands.values().any(|c| *c == CmdOffer::Offered);
            let interval = interval_for(srv);
            match srv.phase {
                FetchPhase::Loaded { last_at } if !srv.rows.is_empty() || offered => Some(last_at + interval),
                FetchPhase::Failed { last_at } if offered => Some(last_at + interval),
                _ => None,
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
    let mut commands = HashMap::new();
    for d in offered_dirs {
        commands.insert((*d).to_owned(), CmdOffer::Offered);
    }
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
