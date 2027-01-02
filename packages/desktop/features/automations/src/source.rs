//! Multi-server Automations polling, /automation capability check, and pause/resume/edit/delete
//! mutations (packages/app/src/automations/source.ts, model.ts, opencode#66393).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::client::{AutomationEndpoint, Server};
use opencode_kit::model::AutomationInfo;
use opencode_kit::servers::ServerKey;
use rune::{Tx, WakeKey};

mod entries;
mod landed;
mod mutate;
mod state;
use super::host::{AutomationsHost, ListedServer, PollInputs, SharedCommand};
pub(super) use entries::EntriesCache;
pub(crate) use entries::RowGroup;
pub use entries::{
    Entry, Projection, draft_target, entries, entry_key, filtered_entries, multi_project,
    projection, selected_entry, session_title,
};
pub(crate) use landed::tick_from_row;
#[cfg(feature = "stories")]
pub use mutate::seed_fixture_runs;
pub use mutate::{MutatePhase, Operation, apply_edit, fixture_edit, is_running, mutate, seed_fixture, send_edit};
pub use state::{CmdOffer, FetchPhase, PollWake, ProbeToken};
use state::{FetchEvent, WakeEffect, WakeEvent, fetch_would_change, step_fetch, step_wake};

const RUNNING_INTERVAL_SECS: f64 = 1.0;
const OPEN_INTERVAL_SECS: f64 = 5.0;
const POLL_WAKE_KEY: WakeKey = WakeKey::new(0x6175_746f_706f_6c6c);

/// Input version stamp gating Automations polling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollStamp {
    open: bool,
    active: bool,
    inputs: PollInputs,
    locale: usize,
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

pub(super) fn drop_server_runs<V>(map: &mut HashMap<String, V>, keys: &[ServerKey]) {
    map.retain(|k, _| {
        !k.split_once('\0')
            .is_some_and(|(srv, _)| keys.iter().any(|mk| mk.as_str() == srv))
    });
}

pub(super) fn spawn_bg(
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

pub(super) fn endpoint_live(
    s: &dyn AutomationsHost,
    listed: &[ListedServer],
    key: &ServerKey,
    cur: Option<&Server>,
) -> bool {
    let Some(cur) = cur else { return false };
    let matches = |l: &ListedServer| {
        !l.signed_out && cur.base == l.server.base && cur.auth_header() == l.server.auth_header()
    };
    listed.iter().find(|l| l.key == *key).map_or_else(
        || listed.iter().any(|l| s.same_peer_key(&l.key, key) && matches(l)),
        matches,
    )
}

/// Invalidates cached `/automation` command availability for `server` and, when `refresh_list`
/// is set, queues a list refresh without dirtying the tracked slot when nothing changes.
pub fn invalidate_commands(
    s: &mut dyn AutomationsHost,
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
        let st = s.automations_untracked();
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
    let Some(srv) = s.automations_mut().servers.get_mut(server) else {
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
pub fn forget_server(s: &mut dyn AutomationsHost, server: &ServerKey, permanent: bool) {
    let (matching_keys, has_modal, has_mutate, has_edit, has_pending_reveal) = {
        let Some(st) = s.try_automations_untracked() else {
            return;
        };
        let keys: Vec<ServerKey> = st
            .servers
            .keys()
            .filter(|k| s.same_peer_key(k, server))
            .cloned()
            .collect();
        let pending_reveal = st
            .pending_reveal
            .as_deref()
            .and_then(|k| k.split_once('\0'))
            .is_some_and(|(srv, _)| {
                srv == server.as_str() || keys.iter().any(|mk| mk.as_str() == srv)
            });
        (
            keys,
            matches!(
                &st.delete_modal,
                super::DeleteModal::Confirm { server: cur, .. } if s.same_peer_key(cur, server)
            ),
            matches!(
                &st.mutate,
                MutatePhase::Pending { server: cur, .. } if s.same_peer_key(cur, server)
            ),
            st.edit.server().is_some_and(|cur| s.same_peer_key(cur, server)),
            pending_reveal,
        )
    };
    let has_server = !matching_keys.is_empty();
    if !has_server && !has_modal && !has_mutate && !has_edit && !has_pending_reveal {
        return;
    }
    let st = s.automations_mut();
    if has_server {
        if permanent {
            for key in &matching_keys {
                st.servers.remove(key);
            }
        } else {
            for key in &matching_keys {
                if let Some(srv) = st.servers.get_mut(key) {
                    srv.server = None;
                    srv.endpoint_token = ProbeToken::new();
                    srv.phase = FetchPhase::Idle;
                    srv.rows.clear();
                    srv.commands.clear();
                }
            }
        }
        drop_server_runs(&mut st.recent_runs, &matching_keys);
        drop_server_runs(&mut st.settled_runs, &matching_keys);
        st.note_rows_changed();
        st.clear_entries_cache();
    }
    if has_pending_reveal {
        st.pending_reveal = None;
    }
    if has_mutate {
        st.mutate = MutatePhase::Idle;
    }
    if has_edit {
        st.edit = super::edit::Edit::Closed;
    }
    if has_modal {
        st.delete_modal = super::DeleteModal::Closed;
        s.on_overlay_closed(super::DELETE_OVERLAY_ID);
    }
}

pub fn is_loading(s: &dyn AutomationsHost) -> bool {
    let st = s.automations();
    let active = s.active_server();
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

pub fn is_failed(s: &dyn AutomationsHost) -> bool {
    let st = s.automations();
    let active = s.active_server();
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

pub fn poll(s: &mut dyn AutomationsHost, now: f64, tx: &mut Tx) -> bool {
    let landed: Vec<BgResult> = {
        let st = s.automations_untracked();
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
    let listed = any_landed.then(|| s.listed_servers());
    let mut changed = if any_landed {
        landed::apply(s, now, tx, landed, listed.as_deref().unwrap_or(&[]))
    } else {
        false
    };

    let open = s.is_automations_open();
    let active = open && tx.window_visible();
    let stamp_now = |s: &dyn AutomationsHost| PollStamp {
        open,
        active,
        inputs: s.poll_inputs(open),
        locale: opencode_i18n::I18N.locale_untracked(),
    };
    let stamp = stamp_now(s);
    let (refresh_selection, check_sessions, fixture_mode, revalidate, check_unseen_server) = {
        let st = s.automations_untracked();
        let prev_stamp = st.poll_stamp.get();
        let stamp_changed = prev_stamp != Some(stamp);
        let due_passed = matches!(st.wake.get(), PollWake::Armed { due } if now + 1e-6 >= due);
        if !changed && !any_landed && !stamp_changed && !due_passed {
            return false;
        }
        let revalidate =
            prev_stamp.is_some_and(|p| (!p.open && open) || p.inputs.sidecar != stamp.inputs.sidecar);
        let check_sessions =
            prev_stamp.is_none_or(|p| !p.open || p.inputs.sessions != stamp.inputs.sessions);
        // Preserve a requested selection (e.g. `open_by_id` from Session details) missing from
        // loaded rows until its server's (or, without a server prefix, every server's) initial
        // fetch or revalidation resolves, even when another server responds first or stale cached
        // rows remain on the requested server.
        let (defer_selection, check_unseen_server) = if open
            && !st.fixture_mode
            && (stamp_changed || changed)
            && let Some(sel) = st.selected.as_deref()
        {
            let awaiting = |srv: &ServerState| {
                matches!(
                    srv.phase,
                    FetchPhase::Idle | FetchPhase::Pending | FetchPhase::PendingRevalidate
                ) || (revalidate && fetch_would_change(srv.phase, FetchEvent::Revalidate))
            };
            match sel.split_once('\0') {
                Some((sel_srv, sel_id)) => {
                    match st.servers.iter().find(|(k, _)| k.as_str() == sel_srv) {
                        Some((_, srv)) => {
                            (!srv.rows.iter().any(|r| r.id == sel_id) && awaiting(srv), None)
                        }
                        None => (false, Some(sel_srv.to_owned())),
                    }
                }
                None => (st.servers.values().any(awaiting), None),
            }
        } else {
            (false, None)
        };
        // The open/active bits in PollStamp invalidate the projection on reopen and resume
        // polling when a hidden, minimized, or occluded window becomes visible again.
        // In-flight list, command, mutation, and edit results still land above while closed.
        (
            open && !defer_selection && (stamp_changed || changed),
            check_sessions,
            st.fixture_mode,
            revalidate,
            check_unseen_server,
        )
    };
    let listed = if listed.is_none() && refresh_selection && check_unseen_server.is_some() {
        Some(s.listed_servers())
    } else {
        listed
    };
    let unseen_listed = check_unseen_server.as_deref().is_some_and(|sel_srv| {
        listed
            .as_deref()
            .is_some_and(|ls| ls.iter().any(|l| !l.signed_out && l.key.as_str() == sel_srv))
    });
    if refresh_selection && !unseen_listed {
        changed |= entries::sync_selection(s, check_sessions);
    }

    if fixture_mode {
        let next_stamp = stamp_now(s);
        let st = s.automations_untracked();
        if matches!(st.wake.replace(PollWake::Idle), PollWake::Armed { .. }) {
            tx.cancel_wake(POLL_WAKE_KEY);
        }
        st.poll_stamp.set(Some(next_stamp));
        return changed;
    }
    if revalidate
        && s.automations_untracked().servers.values().any(|srv| {
            fetch_would_change(srv.phase, FetchEvent::Revalidate)
                || srv.commands.values().any(|c| *c != CmdOffer::Offered)
        })
    {
        for srv in s.automations_mut().servers.values_mut() {
            step_fetch(&mut srv.phase, FetchEvent::Revalidate);
            srv.commands.retain(|_, c| *c == CmdOffer::Offered);
        }
        changed = true;
    }
    let listed = listed.unwrap_or_else(|| s.listed_servers());
    // Poll only while Automations is open in a visible window; poll faster while a run is in
    // progress so its output appears soon after it finishes (`opencode#68521`).
    let refresh_window = |srv: &ServerState| -> Option<(f64, f64)> {
        if !active {
            return None;
        }
        let interval = if srv.rows.iter().any(|r| r.running) {
            RUNNING_INTERVAL_SECS
        } else {
            OPEN_INTERVAL_SECS
        };
        match srv.phase {
            FetchPhase::Loaded { last_at } | FetchPhase::Failed { last_at } => {
                Some((last_at, interval))
            }
            _ => None,
        }
    };
    let is_due = |srv: &ServerState| {
        active
            && (matches!(srv.phase, FetchPhase::Idle)
                || refresh_window(srv).is_some_and(|(last_at, interval)| now - last_at >= interval))
    };

    let active_srv = s.active_server().clone();
    // Probe at most one already-warm location per server when Automations opens (return tab or
    // server default `""`), plus the single currently selected automation's directory — never
    // every `used_projects()`, tab, or row directory, which would boot every cold project
    // location (and its stdio MCP servers) in parallel.
    let warm_active_dir = open.then(|| s.return_tab_dir(&active_srv)).flatten();
    let active_dir = s.active_route_dir(&active_srv);
    let prefetch_ready = s.slash_prefetch_ready();
    let shared_dir = if s.is_automations_route() {
        warm_active_dir.as_deref()
    } else if prefetch_ready {
        active_dir.as_deref()
    } else {
        None
    };
    // Read the scoped slot even on a cache hit or a newly listed server. Only defer to
    // prefetch while it can supply the answer; a failed read falls back to our own probe.
    let shared = shared_dir
        .and_then(|dir| s.shared_automation_command(&active_srv, dir, prefetch_ready));
    let cached = shared.and_then(|offer| match offer {
        SharedCommand::Offered => Some(CmdOffer::Offered),
        SharedCommand::Absent => Some(CmdOffer::Absent),
        SharedCommand::Pending => None,
    });
    let selected_dir: Option<(ServerKey, String)> = open
        .then(|| {
            let st = s.automations_untracked();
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
        if !active {
            return (None, None);
        }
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
    let (unlisted_keys, drop_delete, drop_mutate, drop_edit, needs_item_mut) = {
        let st = s.automations_untracked();
        let is_listed =
            |k: &ServerKey| listed.iter().any(|l| !l.signed_out && s.same_peer_key(&l.key, k));
        let unlisted: Vec<ServerKey> =
            st.servers.keys().filter(|k| !is_listed(k)).cloned().collect();
        let is_replaced_peer = |server: &ServerKey| {
            listed.iter().filter(|l| !l.signed_out).any(|item| {
                st.servers
                    .get(&item.key)
                    .and_then(|srv| srv.server.as_ref())
                    .is_some_and(|cur| {
                        cur.base != item.server.base
                            || cur.auth_header() != item.server.auth_header()
                    })
                    && s.same_peer_key(server, &item.key)
            })
        };
        let drop_server = |server: &ServerKey| !is_listed(server) || is_replaced_peer(server);
        let drop_delete = matches!(
            &st.delete_modal,
            super::DeleteModal::Confirm { server, .. } if drop_server(server)
        );
        let drop_mutate = matches!(
            &st.mutate,
            MutatePhase::Pending { server, .. } if drop_server(server)
        );
        let drop_edit = st.edit.server().is_some_and(drop_server);
        let needs_item_mut = unlisted.is_empty()
            && !drop_delete
            && !drop_mutate
            && !drop_edit
            && listed.iter().filter(|l| !l.signed_out).any(|item| {
                let Some(srv) = st.servers.get(&item.key) else {
                    return true;
                };
                srv.server.as_ref().is_none_or(|cur| {
                    cur.base != item.server.base || cur.auth_header() != item.server.auth_header()
                }) || is_due(srv)
                    || (item.key == active_srv
                        && cached.as_ref().is_some_and(|offer| {
                            shared_dir.is_some_and(|dir| srv.commands.get(dir) != Some(offer))
                        }))
                    || probe_action(&item.key, srv).0.is_some()
            });
        (unlisted, drop_delete, drop_mutate, drop_edit, needs_item_mut)
    };
    let needs_mut =
        !unlisted_keys.is_empty() || drop_delete || drop_mutate || drop_edit || needs_item_mut;

    let mut close_delete_overlay = false;
    let (mut to_fetch, mut to_check_cmd) = (Vec::new(), Vec::new());
    if needs_mut {
        let st = s.automations_mut();
        if !unlisted_keys.is_empty() {
            for key in &unlisted_keys {
                st.servers.remove(key);
            }
            drop_server_runs(&mut st.recent_runs, &unlisted_keys);
            drop_server_runs(&mut st.settled_runs, &unlisted_keys);
            st.note_rows_changed();
            st.clear_entries_cache();
            changed = true;
        }
        if drop_delete {
            st.delete_modal = super::DeleteModal::Closed;
            close_delete_overlay = true;
            changed = true;
        }
        if drop_mutate {
            st.mutate = MutatePhase::Idle;
            changed = true;
        }
        if drop_edit {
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
                drop_server_runs(&mut st.recent_runs, std::slice::from_ref(&item.key));
                drop_server_runs(&mut st.settled_runs, std::slice::from_ref(&item.key));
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
        }
    }
    if close_delete_overlay {
        s.on_overlay_closed(super::DELETE_OVERLAY_ID);
    }

    let mut spawn_failed = false;
    if !to_fetch.is_empty() || !to_check_cmd.is_empty() {
        let (results, has_results) = {
            let st = s.automations_untracked();
            (Arc::clone(&st.results), Arc::clone(&st.has_results))
        };
        let waker = s.poll_waker();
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
            ) && let Some(srv) = s.automations_mut().servers.get_mut(&key_back)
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
            ) && let Some(srv) = s.automations_mut().servers.get_mut(&key_back)
            {
                srv.commands.remove(&dir_back);
                spawn_failed = true;
            }
        }
    }

    // Arm at most one wake for the earliest server that will actually become due next.
    let want_due = if active {
        s.automations_untracked()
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
            .reduce(f64::min)
    } else {
        None
    };
    let next_stamp = (!spawn_failed).then(|| stamp_now(s));
    let st = s.automations_untracked();
    let mut wake = st.wake.get();
    match step_wake(&mut wake, WakeEvent::Sync { now, want_due }) {
        WakeEffect::None => {}
        WakeEffect::Arm(due) => tx.wake_at_key(POLL_WAKE_KEY, due),
        WakeEffect::Cancel => tx.cancel_wake(POLL_WAKE_KEY),
    }
    st.wake.set(wake);
    st.poll_stamp.set(next_stamp);

    changed
}
