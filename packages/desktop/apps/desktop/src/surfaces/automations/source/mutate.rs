//! Automation mutations (`pause`, `resume`, `run`, `delete`), fixture seeding, and view status queries.

use std::collections::BTreeMap;
use std::sync::Arc;

use opencode_kit::model::{AutomationInfo, AutomationStatus};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::super::{AUTOMATIONS, DeleteModal};
use super::{BgResult, CmdOffer, Entry, FetchPhase, MutatePhase, Operation, ServerState, spawn_bg};
use crate::App;

/// Whether `entry` is currently running (reported by the server or triggered via `Run now` before
/// the server's next list response arrives, `packages/app/src/automations/model.ts`, `opencode#68521`).
pub fn is_running(s: &App, entry: &Entry) -> bool {
    entry.row.running
        || matches!(
            &s.kernel.slots.get(&AUTOMATIONS).mutate,
            MutatePhase::Pending { key, op: Operation::Run } if *key == entry.key
        )
}

fn server_may_offer(srv: &ServerState) -> bool {
    !matches!(srv.phase, FetchPhase::Unsupported)
        && (srv.commands.is_empty() || srv.commands.values().any(|c| *c != CmdOffer::Absent))
}

pub fn is_loading(s: &App) -> bool {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active = crate::servers::runtime::active(s);
    if let Some(srv) = st.servers.get(active)
        && server_may_offer(srv)
    {
        return srv.phase.is_loading();
    }
    !st.servers.values().any(|srv| srv.phase.is_loaded())
        && st
            .servers
            .values()
            .any(|srv| srv.phase.is_loading() && server_may_offer(srv))
}

pub fn is_failed(s: &App) -> bool {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active = crate::servers::runtime::active(s);
    if let Some(srv) = st.servers.get(active)
        && server_may_offer(srv)
    {
        return srv.phase.is_failed();
    }
    !st.servers
        .values()
        .any(|srv| srv.phase.is_healthy_or_inflight())
        && st
            .servers
            .values()
            .any(|srv| srv.phase.is_failed() && server_may_offer(srv))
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
    let Some((server, epoch)) = st
        .servers
        .get(&entry.server)
        .and_then(|v| v.server.clone().map(|srv| (srv, v.epoch)))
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
                epoch,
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
            epoch: 0,
            cmd_gen: 0,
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
