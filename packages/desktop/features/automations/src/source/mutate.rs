//! Automations mutations (pause/resume/run/edit/delete) and fixture seeding.

use std::collections::BTreeMap;
use std::sync::Arc;

use opencode_kit::model::{AutomationExpiry, AutomationInfo, AutomationStatus, AutomationUpdate};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::super::DeleteModal;
use super::super::host::AutomationsHost;
use super::{BgResult, CmdOffer, Entry, FetchEvent, FetchPhase, ProbeToken, ServerState, spawn_bg, step_fetch};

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
pub fn is_running(s: &dyn AutomationsHost, entry: &Entry) -> bool {
    entry.row.running
        || matches!(
            &s.automations().mutate,
            MutatePhase::Pending { key, op: Operation::Run, .. } if *key == entry.key
        )
}

pub fn mutate(s: &mut dyn AutomationsHost, entry: &Entry, op: Operation, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        super::super::inspector_bridge::mutate(s, entry, op, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    mutate_impl(s, entry, op, tx);
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn mutate_impl(s: &mut dyn AutomationsHost, entry: &Entry, op: Operation, tx: &mut Tx) {
    let (idle, fixture_mode) = {
        let st = s.automations();
        (matches!(st.mutate, MutatePhase::Idle), st.fixture_mode)
    };
    if !idle {
        return;
    }
    if fixture_mode {
        apply_fixture_mutation(s, &entry.server, &entry.row.id, op);
        tx.instant();
        return;
    }
    #[cfg(target_arch = "wasm32")]
    let endpoint = super::super::inspector_bridge::server_endpoint(s, &entry.server);
    #[cfg(not(target_arch = "wasm32"))]
    let endpoint = s
        .automations()
        .servers
        .get(&entry.server)
        .and_then(|v| v.server.clone().map(|srv| (srv, v.endpoint_token.clone())));
    let Some((server, token)) = endpoint else {
        return;
    };
    let (srv_key, id, key) = (
        entry.server.clone(),
        entry.row.id.clone(),
        entry.key.clone(),
    );
    let (results, has_results) = {
        let st = s.automations_mut();
        st.mutate = MutatePhase::Pending {
            key,
            server: srv_key.clone(),
            token: token.clone(),
            op,
        };
        (Arc::clone(&st.results), Arc::clone(&st.has_results))
    };
    let task: opencode_kit::async_task::BoxFuture<'static, BgResult> = Box::pin(async move {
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
    });
    #[cfg(target_arch = "wasm32")]
    let spawned = super::super::inspector_bridge::spawn_bg("automation-mutate", results, has_results, s.waker(), task);
    #[cfg(not(target_arch = "wasm32"))]
    let spawned = spawn_bg("automation-mutate", results, has_results, s.waker(), task);
    if !spawned {
        s.automations_mut().mutate = MutatePhase::Idle;
    }
}

#[cfg(target_arch = "wasm32")]
impl MutatePhase {
    /// Returns the `automations`-owned edit-mutation callbacks registered once in `CoreOps` so
    /// `automations_edit` reaches `spawn_bg`, `BTreeMap`, and `step_fetch` indirectly instead of
    /// pinning them into `shared.wasm`.
    #[inline(never)]
    pub(crate) fn edit_core_ops() -> super::super::edit::split_bridge::MutateOps {
        super::super::edit::split_bridge::MutateOps {
            send_edit: send_edit_impl,
            apply_edit: apply_edit_impl,
            clone_row: clone_row_impl,
        }
    }
}

/// Sends an edit dialog's `update` for automation `id`; the answer lands as [`BgResult::Edited`].
/// False when there is no connection to send it on.
pub fn send_edit(s: &mut dyn AutomationsHost, server: &ServerKey, id: String, update: AutomationUpdate, token: ProbeToken) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        super::super::edit::split_bridge::send_edit(s, server, id, update, token)
    }
    #[cfg(not(target_arch = "wasm32"))]
    send_edit_impl(s, server, id, update, token)
}

fn send_edit_impl(s: &mut dyn AutomationsHost, server: &ServerKey, id: String, update: AutomationUpdate, token: ProbeToken) -> bool {
    let st = s.automations();
    let Some(conn) = st.servers.get(server).and_then(|v| v.server.clone()) else {
        return false;
    };
    let (results, has_results) = (Arc::clone(&st.results), Arc::clone(&st.has_results));
    spawn_bg(
        "automation-edit",
        results,
        has_results,
        s.waker(),
        Box::pin(async move {
            let res = conn
                .update_automation(&id, &update)
                .await
                .map(|o| o.map(Box::new))
                .map_err(|e| match e.message() {
                    Some(msg) => msg.to_owned(),
                    None => e.to_string(),
                });
            BgResult::Edited { token, res }
        }),
    )
}

/// Puts a saved edit's row in place and refetches for the schedule the server worked out.
pub fn apply_edit(s: &mut dyn AutomationsHost, server: &ServerKey, id: &str, row: Option<Box<AutomationInfo>>) {
    #[cfg(target_arch = "wasm32")]
    {
        super::super::edit::split_bridge::apply_edit(s, server, id, row);
    }
    #[cfg(not(target_arch = "wasm32"))]
    apply_edit_impl(s, server, id, row);
}

fn apply_edit_impl(s: &mut dyn AutomationsHost, server: &ServerKey, id: &str, row: Option<Box<AutomationInfo>>) {
    let st = s.automations_mut();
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

fn clone_row_impl(s: &dyn AutomationsHost, server: &ServerKey, id: &str) -> Option<AutomationInfo> {
    s.automations().servers.get(server)?.rows.iter().find(|r| r.id == id).cloned()
}

/// A fixture's edit: the row with `update` applied, its next run worked out in UTC.
pub fn fixture_edit(s: &dyn AutomationsHost, server: &ServerKey, id: &str, update: &AutomationUpdate) -> Option<Box<AutomationInfo>> {
    #[cfg(target_arch = "wasm32")]
    let mut row = super::super::edit::split_bridge::clone_row(s, server, id)?;
    #[cfg(not(target_arch = "wasm32"))]
    let mut row = clone_row_impl(s, server, id)?;
    let now = s.now_ms();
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
        Some(AutomationExpiry::At(at)) => {
            #[cfg(target_arch = "wasm32")]
            let expires = super::super::edit::split_bridge::parse_iso_instant(at, "UTC");
            #[cfg(not(target_arch = "wasm32"))]
            let expires = super::super::format::parse_iso_instant(at, "UTC");
            row.expires = expires;
        }
        None => {}
    }
    row.time.updated = now;
    Some(Box::new(row))
}

fn apply_fixture_mutation(s: &mut dyn AutomationsHost, server: &ServerKey, id: &str, op: Operation) {
    let now_ms = s.now_ms();
    let update = |rows: &mut Vec<AutomationInfo>| {
        if op == Operation::Delete {
            rows.retain(|r| r.id != id);
        } else if let Some(r) = rows.iter_mut().find(|r| r.id == id) {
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
    };
    #[cfg(target_arch = "wasm32")]
    let found = super::super::inspector_bridge::with_server_rows_mut(s, server, update);
    #[cfg(not(target_arch = "wasm32"))]
    let found = match s.automations_mut().servers.get_mut(server) {
        Some(srv) => {
            update(&mut srv.rows);
            true
        }
        None => false,
    };
    if !found {
        return;
    }
    let st = s.automations_mut();
    st.note_rows_changed();
    st.delete_modal = DeleteModal::Closed;
}

pub fn seed_fixture(s: &mut dyn AutomationsHost, rows: Vec<AutomationInfo>, offered_dirs: &[&str]) {
    let key = s.active_server().clone();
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
            phase: FetchPhase::Loaded { last_at: s.clock() },
            rows,
            commands,
        },
    );
    let st = s.automations_mut();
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
