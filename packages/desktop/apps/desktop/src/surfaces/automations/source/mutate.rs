//! Automations mutations (pause/resume/run/edit/delete) and fixture seeding.

use std::collections::BTreeMap;
use std::sync::Arc;

use opencode_kit::model::{AutomationExpiry, AutomationInfo, AutomationStatus, AutomationUpdate};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::super::DeleteModal;
use super::{AUTOMATIONS, BgResult, CmdOffer, Entry, FetchEvent, FetchPhase, ProbeToken, ServerState, spawn_bg, step_fetch};
use crate::App;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Pause,
    Resume,
    Run,
    Delete,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MutatePhase {
    #[default]
    Idle,
    Pending {
        key: String,
        server: ServerKey,
        token: ProbeToken,
        op: Operation,
    },
}

/// Whether `entry` is currently running (reported by the server or triggered via `Run now` before
/// the server's next list response arrives, `packages/app/src/automations/model.ts`, `opencode#68521`).
pub fn is_running(s: &App, entry: &Entry) -> bool {
    entry.row.running
        || matches!(
            &s.kernel.slots.get(&AUTOMATIONS).mutate,
            MutatePhase::Pending { key, op: Operation::Run, .. } if *key == entry.key
        )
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
    let Some((server, token)) = st
        .servers
        .get(&entry.server)
        .and_then(|v| v.server.clone().map(|srv| (srv, v.endpoint_token.clone())))
    else {
        return;
    };
    let (srv_key, id, key) = (
        entry.server.clone(),
        entry.row.id.clone(),
        entry.key.clone(),
    );
    let (results, has_results) = {
        let st = s.kernel.slots.get_mut(&AUTOMATIONS);
        st.mutate = MutatePhase::Pending {
            key,
            server: srv_key.clone(),
            token: token.clone(),
            op,
        };
        (Arc::clone(&st.results), Arc::clone(&st.has_results))
    };
    if !spawn_bg(
        "automation-mutate",
        results,
        has_results,
        (*s.waker).clone(),
        Box::pin(async move {
            let res = match op {
                Operation::Pause => server
                    .pause_automation(&id)
                    .await
                    .map(|o| o.map(Box::new))
                    .map_err(|e| e.to_string()),
                Operation::Resume => server
                    .resume_automation(&id)
                    .await
                    .map(|o| o.map(Box::new))
                    .map_err(|e| e.to_string()),
                Operation::Run => server
                    .run_automation(&id)
                    .await
                    .map(|o| o.map(Box::new))
                    .map_err(|e| e.to_string()),
                Operation::Delete => server
                    .delete_automation(&id)
                    .await
                    .map(|()| None)
                    .map_err(|e| e.to_string()),
            };
            BgResult::Mutated {
                server: srv_key,
                token,
                id,
                op,
                res,
            }
        }),
    ) {
        s.kernel.slots.get_mut(&AUTOMATIONS).mutate = MutatePhase::Idle;
    }
}

/// Sends an edit dialog's `update` for automation `id`; the answer lands as [`BgResult::Edited`].
/// False when there is no connection to send it on.
pub fn send_edit(s: &mut App, server: &ServerKey, id: String, update: AutomationUpdate, token: ProbeToken) -> bool {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let Some(conn) = st.servers.get(server).and_then(|v| v.server.clone()) else {
        return false;
    };
    let (results, has_results) = (Arc::clone(&st.results), Arc::clone(&st.has_results));
    spawn_bg(
        "automation-edit",
        results,
        has_results,
        (*s.waker).clone(),
        Box::pin(async move {
            let res = conn
                .update_automation(&id, &update)
                .await
                .map(|o| o.map(Box::new))
                .map_err(|e| e.message().map_or_else(|| e.to_string(), str::to_owned));
            BgResult::Edited { token, res }
        }),
    )
}

/// Puts a saved edit's row in place and refetches for the schedule the server worked out.
pub fn apply_edit(s: &mut App, server: &ServerKey, id: &str, row: Option<Box<AutomationInfo>>) {
    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
    let Some(srv) = st.servers.get_mut(server) else {
        return;
    };
    if let Some(row) = row
        && let Some(slot) = srv.rows.iter_mut().find(|r| r.id == id)
    {
        *slot = *row;
    }
    step_fetch(&mut srv.phase, FetchEvent::Mutated);
    st.note_rows_changed();
}

/// A fixture's edit: the row with `update` applied, its next run worked out in UTC.
pub fn fixture_edit(s: &App, server: &ServerKey, id: &str, update: &AutomationUpdate) -> Option<Box<AutomationInfo>> {
    let mut row = s.kernel.slots.get(&AUTOMATIONS).servers.get(server)?.rows.iter().find(|r| r.id == id)?.clone();
    let now = *s.now_ms;
    if let Some(name) = &update.name {
        row.name.clone_from(name);
    }
    if let Some(trigger) = &update.trigger {
        row.trigger = trigger.clone();
        row.next_due_at = super::super::edit::fixture_next_run(trigger, now);
    }
    if let Some(action) = &update.action {
        row.action = action.clone();
    }
    match &update.expires {
        Some(AutomationExpiry::Never) => row.expires = None,
        Some(AutomationExpiry::At(at)) => row.expires = super::super::format::parse_iso_instant(at, "UTC"),
        None => {}
    }
    row.time.updated = now;
    Some(Box::new(row))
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
    st.note_rows_changed();
    st.delete_modal = DeleteModal::Closed;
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
            endpoint_token: ProbeToken::new(),
            phase: FetchPhase::Loaded { last_at: *s.clock },
            rows,
            commands,
        },
    );
    let st = s.kernel.slots.get_mut(&AUTOMATIONS);
    st.fixture_mode = true;
    st.servers = servers;
    st.note_rows_changed();
    st.clear_entries_cache();
    st.query = Default::default();
    st.selected = None;
    st.show_done = false;
    st.folds = Default::default();
    st.mutate = MutatePhase::Idle;
    st.delete_modal = DeleteModal::Closed;
    st.edit = super::super::edit::Edit::Closed;
}
