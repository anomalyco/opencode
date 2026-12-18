//! Multi-server Automations polling, /automation capability check, and pause/resume/edit/delete
//! mutations (packages/app/src/automations/source.ts, model.ts, opencode#66393).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::client::{AutomationEndpoint, Server};
use opencode_kit::model::{AutomationInfo, AutomationStatus};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::slash::{CommandRead, SlashHost};
use crate::{App, Route};

mod entries;
mod mutate;
mod state;
use super::AUTOMATIONS;
pub(super) use entries::EntriesCache;
use entries::return_tab_dir;
pub use entries::{
    Entry, Projection, draft_target, entries, entry_key, filtered_entries, multi_project,
    projection, selected_entry, session_title,
};
pub use mutate::{MutatePhase, Operation, apply_edit, fixture_edit, is_running, mutate, seed_fixture, send_edit};
pub use state::{CmdOffer, FetchPhase, PollWake, ProbeToken};
use state::{
    FetchEffect, FetchEvent, SharedCommand, WakeEvent, fetch_would_change, step_fetch, step_wake,
};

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
    commands: u64,
    locale: usize,
    slot: u64,
}

#[derive(Clone, Debug)]
pub struct ServerState {
    pub server: Option<Server>,
    pub endpoint_token: ProbeToken,
    pub phase: FetchPhase,
    pub rows: Vec<AutomationInfo>,
    pub commands: HashMap<String, CmdOffer>,
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            server: None,
            endpoint_token: ProbeToken::new(),
            phase: FetchPhase::default(),
            rows: Vec::new(),
            commands: HashMap::new(),
        }
    }
}

pub enum BgResult {
    List {
        server: ServerKey,
        token: ProbeToken,
        res: Result<AutomationEndpoint<Vec<AutomationInfo>>, String>,
    },
    Command {
        server: ServerKey,
        directory: String,
        token: ProbeToken,
        offered: Option<bool>,
    },
    Mutated {
        server: ServerKey,
        token: ProbeToken,
        id: String,
        op: Operation,
        res: Result<Option<Box<AutomationInfo>>, String>,
    },
    /// An edit dialog's save, with the server's reason when it refused.
    Edited {
        token: ProbeToken,
        res: Result<Option<Box<AutomationInfo>>, String>,
    },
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
    run: opencode_kit::async_task::BoxFuture<'static, BgResult>,
) -> bool {
    opencode_kit::async_task::spawn_async(name, async move {
        let msg = run.await;
        if let Ok(mut q) = results.lock() { q.push(msg); }
        has_results.store(true, Ordering::Release);
        if let Some(w) = waker { w(); }
    })
    .is_ok()
}

fn server_may_offer(srv: &ServerState) -> bool {
    !matches!(srv.phase, FetchPhase::Unsupported)
        && (srv.commands.is_empty() || srv.commands.values().any(|c| *c != CmdOffer::Absent))
}

fn endpoint_live(listed: &[crate::servers::runtime::Listed], key: &ServerKey, cur: Option<&Server>) -> bool {
    let Some(cur) = cur else { return false };
    let matches = |l: &crate::servers::runtime::Listed| {
        !l.signed_out && cur.base == l.server.base && cur.auth_header() == l.server.auth_header()
    };
    listed.iter().find(|l| l.key == *key).map_or_else(
        || listed.iter().any(|l| crate::servers::runtime::same_peer_key(&l.key, key) && matches(l)),
        matches,
    )
}

/// Invalidates cached `/automation` command availability for `server` and, when `refresh_list`
/// is set, queues a list refresh without dirtying the tracked slot when nothing changes.
pub fn invalidate_commands(
    s: &mut App,
    server: &ServerKey,
    directory: Option<&str>,
    refresh_list: bool,
) {
    let event = if refresh_list {
        FetchEvent::InvalidateList
    } else {
        FetchEvent::InvalidateCommands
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
        drop_cmd || fetch_would_change(srv.phase, event)
    };
    if !dirty {
        return;
    }
    let Some(srv) = s.kernel.slots.get_mut(&AUTOMATIONS).servers.get_mut(server) else {
        return;
    };
    match directory {
        Some(dir) => {
            srv.commands.remove(dir);
        }
        None => srv.commands.clear(),
    }
    step_fetch(&mut srv.phase, event);
}

/// Drops cached automations, closes any open delete or edit dialog, and clears pending mutation
/// state for `server` (or an aliased peer) on removal or connection replacement.
pub fn forget_server(s: &mut App, server: &ServerKey, permanent: bool) {
    let same = crate::servers::runtime::same_peer_key;
    let (has_server, has_modal, has_mutate, has_edit) = {
        let Some(st) = s.kernel.slots.try_untracked(&AUTOMATIONS) else {
            return;
        };
        (
            st.servers.keys().any(|k| same(k, server)),
            matches!(
                &st.delete_modal,
                super::DeleteModal::Confirm { server: cur, .. } if same(cur, server)
            ),
            matches!(
                &st.mutate,
                MutatePhase::Pending { server: cur, .. } if same(cur, server)
            ),
            st.edit.server().is_some_and(|cur| same(cur, server)),
        )
    };
    if !has_server && !has_modal && !has_mutate && !has_edit {
        return;
    }
    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
    if has_server {
        if permanent {
            st.servers.retain(|k, _| !same(k, server));
        } else {
            for (k, srv) in &mut st.servers {
                if same(k, server) {
                    srv.server = None;
                    srv.endpoint_token = ProbeToken::new();
                    srv.phase = FetchPhase::Idle;
                    srv.rows.clear();
                    srv.commands.clear();
                }
            }
        }
        st.note_rows_changed();
        st.clear_entries_cache();
    }
    if has_mutate {
        st.mutate = MutatePhase::Idle;
    }
    if has_edit {
        st.edit = super::edit::Edit::Closed;
    }
    if has_modal {
        st.delete_modal = super::DeleteModal::Closed;
        opencode_kernel::AppOverlays::on_overlay_closed(s, super::DELETE_OVERLAY_ID);
    }
}

pub fn is_loading(s: &App) -> bool {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active = crate::servers::runtime::active(s);
    let waiting = |phase: FetchPhase| {
        matches!(phase, FetchPhase::Idle | FetchPhase::Pending | FetchPhase::PendingRevalidate)
    };
    if let Some(srv) = st.servers.get(active)
        && server_may_offer(srv)
    {
        return waiting(srv.phase);
    }
    !st.servers.values().any(|srv| matches!(srv.phase, FetchPhase::Loaded { .. }))
        && st.servers.values().any(|srv| waiting(srv.phase) && server_may_offer(srv))
}

pub fn is_failed(s: &App) -> bool {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active = crate::servers::runtime::active(s);
    if let Some(srv) = st.servers.get(active)
        && server_may_offer(srv)
    {
        return matches!(srv.phase, FetchPhase::Failed { .. });
    }
    !st.servers.values().any(|srv| {
        matches!(srv.phase, FetchPhase::Loaded { .. } | FetchPhase::Pending | FetchPhase::PendingRevalidate)
    }) && st
        .servers
        .values()
        .any(|srv| matches!(srv.phase, FetchPhase::Failed { .. }) && server_may_offer(srv))
}

pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let same = crate::servers::runtime::same_peer_key;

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
    let listed = any_landed.then(crate::servers::runtime::listed);
    for msg in landed {
        let cur_listed = listed.as_deref().unwrap_or(&[]);
        match msg {
            BgResult::List { server, token, res } => {
                let accept = s
                    .kernel
                    .slots
                    .untracked(&AUTOMATIONS)
                    .servers
                    .get(&server)
                    .is_some_and(|srv| {
                        srv.endpoint_token == token && endpoint_live(cur_listed, &server, srv.server.as_ref())
                    });
                if accept {
                    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
                    if let Some(srv) = st.servers.get_mut(&server) {
                        let (event, next_rows) = match res {
                            Ok(AutomationEndpoint::Supported(rows)) => {
                                let rows_changed = srv.rows != rows;
                                (FetchEvent::ListSupported { rows_changed, now }, Some(rows))
                            }
                            Ok(AutomationEndpoint::Unsupported) => {
                                (FetchEvent::ListUnsupported { had_rows: !srv.rows.is_empty() }, None)
                            }
                            Err(_) => (FetchEvent::ListFailed { now }, None),
                        };
                        match step_fetch(&mut srv.phase, event) {
                            FetchEffect::None => {}
                            FetchEffect::Changed => changed = true,
                            FetchEffect::ReplaceRows => {
                                if let Some(rows) = next_rows { srv.rows = rows; }
                                st.rows_version = st.rows_version.wrapping_add(1);
                                changed = true;
                            }
                            FetchEffect::ClearRows => {
                                srv.rows.clear();
                                st.rows_version = st.rows_version.wrapping_add(1);
                                changed = true;
                            }
                        }
                    }
                }
            }
            BgResult::Command {
                server,
                directory,
                token,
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
                        matches!(srv.commands.get(&directory), Some(CmdOffer::Pending(cur)) if cur == &token)
                            && endpoint_live(cur_listed, &server, srv.server.as_ref())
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
                token,
                id,
                op,
                res,
            } => {
                let (matches_pending, live_ok) = {
                    let st = s.kernel.slots.untracked(&AUTOMATIONS);
                    let pending = matches!(
                        &st.mutate,
                        MutatePhase::Pending { server: cur, token: cur_tok, .. }
                            if same(cur, &server) && cur_tok == &token
                    );
                    let srv_ok = st.servers.get(&server).is_some_and(|srv| {
                        srv.endpoint_token == token && endpoint_live(cur_listed, &server, srv.server.as_ref())
                    });
                    (pending, srv_ok)
                };
                if !matches_pending || !live_ok {
                    if matches_pending {
                        s.kernel.slots.get_mut(&AUTOMATIONS).mutate = MutatePhase::Idle;
                        changed = true;
                    }
                    continue;
                }
                changed = true;
                let st = s.kernel.slots.get_mut(&AUTOMATIONS);
                st.mutate = MutatePhase::Idle;
                match res {
                    Ok(updated) => {
                        if let Some(srv) = st.servers.get_mut(&server) {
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
                            step_fetch(&mut srv.phase, FetchEvent::Mutated);
                            st.rows_version = st.rows_version.wrapping_add(1);
                        }
                    }
                    Err(err) => crate::status_toast::fail(
                        s,
                        opencode_i18n::t!("common.requestFailed"),
                        &err,
                    ),
                }
            }
            BgResult::Edited { token, res } => {
                let event = match res {
                    Ok(row) => super::edit::Event::Saved { token, row },
                    Err(message) => super::edit::Event::Failed { token, message },
                };
                super::edit::dispatch(s, event, tx);
                changed = true;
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
            fetch_would_change(srv.phase, FetchEvent::Revalidate)
                || srv.commands.values().any(|c| *c != CmdOffer::Offered)
        })
    {
        for srv in s.kernel.slots.get_mut(&AUTOMATIONS).servers.values_mut() {
            step_fetch(&mut srv.phase, FetchEvent::Revalidate);
            srv.commands.retain(|_, c| *c == CmdOffer::Offered);
        }
        changed = true;
    }
    let listed = listed.unwrap_or_else(crate::servers::runtime::listed);
    // Poll faster while a run is in progress so its output appears soon after it finishes (`opencode#68521`).
    // In the background, leave zero-row servers quiet until `/automation` is confirmed offered.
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
            FetchPhase::Loaded { last_at } if open || !srv.rows.is_empty() || offered => {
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
        Route::Session { server, id } if same(server, &active_srv) => {
            s.session_untracked(id).map(|i| i.directory.clone())
        }
        Route::Draft(id) => rune::Tracked::untracked(&s.tabs)
            .iter()
            .find(|t| t.is_draft() && t.id == *id && same(&t.server, &active_srv))
            .map(|t| t.directory.clone()),
        Route::Session { .. } | Route::Home | Route::Automations => None,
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
            SharedCommand::Offered
        } else {
            SharedCommand::Absent
        }),
        CommandRead::Pending if prefetch_ready => Some(SharedCommand::Pending),
        CommandRead::Pending | CommandRead::Failed => None,
    });
    let cached = shared.and_then(|offer| match offer {
        SharedCommand::Offered => Some(CmdOffer::Offered),
        SharedCommand::Absent => Some(CmdOffer::Absent),
        SharedCommand::Pending => None,
    });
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
        let check = |d: &str, wait: &mut Option<f64>| match srv.commands.get(d) {
            None => Some(d.to_owned()),
            Some(CmdOffer::Failed { last_at }) if open => {
                let due = *last_at + OPEN_INTERVAL_SECS;
                if now >= due {
                    Some(d.to_owned())
                } else {
                    *wait = Some(wait.map_or(due, |w| w.min(due)));
                    None
                }
            }
            Some(
                CmdOffer::Failed { .. }
                | CmdOffer::Pending(_)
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
            if !srv.commands.values().any(|c| matches!(c, CmdOffer::Offered | CmdOffer::Pending(_))) {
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
    let is_listed = |k: &ServerKey| listed.iter().any(|l| !l.signed_out && same(&l.key, k));
    let needs_mut = {
        let st = s.kernel.slots.untracked(&AUTOMATIONS);
        st.servers.keys().any(|k| !is_listed(k))
            || matches!(&st.delete_modal, super::DeleteModal::Confirm { server, .. } if !is_listed(server))
            || matches!(&st.mutate, MutatePhase::Pending { server, .. } if !is_listed(server))
            || st.edit.server().is_some_and(|server| !is_listed(server))
            || listed.iter().filter(|l| !l.signed_out).any(|item| {
                let Some(srv) = st.servers.get(&item.key) else {
                    return true;
                };
                srv.server.as_ref().is_none_or(|cur| {
                    cur.base != item.server.base || cur.auth_header() != item.server.auth_header()
                }) || is_due(srv)
                    || (item.key == active_srv && cached.as_ref().is_some_and(|offer| {
                        shared_dir.is_some_and(|dir| srv.commands.get(dir) != Some(offer))
                    }))
                    || probe_action(&item.key, srv).0.is_some()
            })
    };

    let mut close_delete_overlay = false;
    let (mut to_fetch, mut to_check_cmd) = (Vec::new(), Vec::new());
    if needs_mut {
        let st = s.kernel.slots.get_mut(&AUTOMATIONS);
        let before_len = st.servers.len();
        st.servers.retain(|k, _| is_listed(k));
        if st.servers.len() != before_len {
            st.note_rows_changed();
            st.clear_entries_cache();
            changed = true;
        }
        if matches!(&st.delete_modal, super::DeleteModal::Confirm { server, .. } if !is_listed(server)) {
            st.delete_modal = super::DeleteModal::Closed;
            close_delete_overlay = true;
            changed = true;
        }
        if matches!(&st.mutate, MutatePhase::Pending { server, .. } if !is_listed(server)) {
            st.mutate = MutatePhase::Idle;
            changed = true;
        }
        if st.edit.server().is_some_and(|server| !is_listed(server)) {
            st.edit = super::edit::Edit::Closed;
            changed = true;
        }
        for item in listed.iter().filter(|l| !l.signed_out) {
            let srv = st.servers.entry(item.key.clone()).or_default();
            let replaced = srv.server.as_ref().is_some_and(|cur| {
                cur.base != item.server.base || cur.auth_header() != item.server.auth_header()
            });
            srv.server = Some(item.server.clone());
            if replaced {
                srv.endpoint_token = ProbeToken::new();
                srv.phase = FetchPhase::Idle;
                srv.rows.clear();
                srv.commands.clear();
                st.rows_version = st.rows_version.wrapping_add(1);
                changed = true;
            }
            if item.key == active_srv && let (Some(dir), Some(offer)) = (shared_dir, cached.as_ref())
                && srv.commands.get(dir) != Some(offer)
            {
                srv.commands.insert(dir.to_owned(), offer.clone());
                changed = true;
            }
            if is_due(srv) {
                step_fetch(&mut srv.phase, FetchEvent::Start);
                to_fetch.push((item.key.clone(), item.server.clone(), srv.endpoint_token.clone()));
            }
            if let Some(d) = probe_action(&item.key, srv).0 {
                let token = ProbeToken::new();
                srv.commands.insert(d.clone(), CmdOffer::Pending(token.clone()));
                to_check_cmd.push((item.key.clone(), item.server.clone(), d, token));
            }
            if replaced {
                if matches!(&st.mutate, MutatePhase::Pending { server, .. } if same(server, &item.key)) {
                    st.mutate = MutatePhase::Idle;
                }
                if matches!(&st.delete_modal, super::DeleteModal::Confirm { server, .. } if same(server, &item.key)) {
                    st.delete_modal = super::DeleteModal::Closed;
                    close_delete_overlay = true;
                }
                if st.edit.server().is_some_and(|server| same(server, &item.key)) {
                    st.edit = super::edit::Edit::Closed;
                }
            }
        }
    }
    if close_delete_overlay {
        opencode_kernel::AppOverlays::on_overlay_closed(s, super::DELETE_OVERLAY_ID);
    }

    let mut spawn_failed = false;
    if !to_fetch.is_empty() || !to_check_cmd.is_empty() {
        let (results, has_results) = {
            let st = s.kernel.slots.untracked(&AUTOMATIONS);
            (Arc::clone(&st.results), Arc::clone(&st.has_results))
        };
        let waker = s.launch.inbox_wake.clone().or_else(|| (*s.waker).clone());
        for (key, server, token) in to_fetch {
            let key_back = key.clone();
            if !spawn_bg(
                "automations-list",
                Arc::clone(&results),
                Arc::clone(&has_results),
                waker.clone(),
                Box::pin(async move { BgResult::List {
                    server: key,
                    token,
                    res: server.list_automations().await.map_err(|e| e.to_string()),
                } }),
            ) && let Some(srv) = s
                .kernel
                .slots
                .get_mut(&AUTOMATIONS)
                .servers
                .get_mut(&key_back)
            {
                step_fetch(&mut srv.phase, FetchEvent::SpawnFailed);
                spawn_failed = true;
            }
        }
        for (key, server, directory, token) in to_check_cmd {
            let (key_back, dir_back) = (key.clone(), directory.clone());
            if !spawn_bg(
                "automations-cmd",
                Arc::clone(&results),
                Arc::clone(&has_results),
                waker.clone(),
                Box::pin(async move {
                    let offered = server.has_slash_command(&directory, "automation").await.ok();
                    BgResult::Command {
                        server: key,
                        directory,
                        token,
                        offered,
                    }
                }),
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
