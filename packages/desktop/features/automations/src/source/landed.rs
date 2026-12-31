//! Applies completed background list, command-probe, mutation, and edit results.

use std::collections::HashMap;

use opencode_kit::client::AutomationEndpoint;
use opencode_kit::model::{AutomationInfo, AutomationOutcome, AutomationStatus};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::super::host::{AutomationsHost, ListedServer};
use super::super::{DETAIL_STRIP_LEN, RunTick, SettledRun, edit};
use super::state::{FetchEffect, FetchEvent, step_fetch};
use super::{BgResult, CmdOffer, MutatePhase, Operation, drop_server_runs, endpoint_live, entry_key};

const MAX_TICK_OUTPUT_BYTES: usize = 4 * 1024;
const MAX_TICK_OUTPUTS: usize = 8;

fn capped_output(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let end = trimmed.floor_char_boundary(MAX_TICK_OUTPUT_BYTES);
    Some(trimmed[..end].to_owned())
}

fn trim_old_outputs(ticks: &mut [RunTick]) {
    let clear_end = ticks.len().saturating_sub(MAX_TICK_OUTPUTS);
    for tick in &mut ticks[..clear_end] {
        tick.output = None;
    }
}

pub(crate) fn tick_from_row(row: &AutomationInfo) -> Option<RunTick> {
    let outcome = row.last_outcome?;
    let at_ms = row.last_run_at.unwrap_or(row.time.updated);
    Some(RunTick {
        at_ms,
        outcome,
        quiet: false,
        output: capped_output(row.last_output.as_deref()),
    })
}

/// Appends a newly finished run when `(last_run_at, last_outcome, run_count)` changed since the
/// last settled (non-running) snapshot, or when a repeated `Skipped`/`Disabled`/`Failed` bumped
/// `time.updated` without an edit. In-flight rows (`next.running`) are skipped because shell runs
/// advance `run_count` and `last_run_at` on launch while keeping the prior outcome until exit.
/// Returns how many oldest ticks were evicted so a pinned run index can shift.
fn record_row_run(
    key: &str,
    prev: Option<&AutomationInfo>,
    next: &AutomationInfo,
    recent: &mut HashMap<String, Vec<RunTick>>,
    settled: &mut HashMap<String, SettledRun>,
) -> usize {
    if next.running {
        return 0;
    }
    let cur = SettledRun {
        last_run_at: next.last_run_at,
        last_outcome: next.last_outcome,
        run_count: next.run_count,
        updated: next.time.updated,
    };
    let prev_settled = settled.insert(key.to_owned(), cur);
    let Some(outcome) = next.last_outcome else {
        return 0;
    };
    let Some(ticks) = recent.get_mut(key) else {
        if let Some(tick) = tick_from_row(next) {
            recent.insert(key.to_owned(), vec![tick]);
        }
        return 0;
    };
    let Some(old_s) = prev_settled else {
        if ticks.is_empty()
            && let Some(tick) = tick_from_row(next)
        {
            ticks.push(tick);
        }
        return 0;
    };
    let tuple_changed = (old_s.last_run_at, old_s.last_outcome, old_s.run_count)
        != (cur.last_run_at, cur.last_outcome, cur.run_count);
    let repeated_non_run = !tuple_changed
        && matches!(
            outcome,
            AutomationOutcome::Skipped | AutomationOutcome::Disabled | AutomationOutcome::Failed
        )
        && cur.updated > old_s.updated
        && prev.is_some_and(|old| {
            next.time.updated > old.time.updated
                && old.name == next.name
                && old.status == next.status
                && old.trigger == next.trigger
                && old.action == next.action
                && old.expires == next.expires
        });
    if !tuple_changed && !repeated_non_run {
        if prev.is_some_and(|old| old.last_output != next.last_output)
            && let Some(last) = ticks.last_mut()
        {
            last.output = capped_output(next.last_output.as_deref());
        }
        return 0;
    }
    let mut at_ms = if repeated_non_run {
        next.time.updated
    } else {
        next.last_run_at.unwrap_or(next.time.updated)
    };
    // On skipped or failed updates where `last_run_at` does not advance, `time.updated` carries
    // the newer observation timestamp.
    if !repeated_non_run
        && ticks
            .last()
            .is_some_and(|last| next.last_run_at == Some(last.at_ms) || at_ms < last.at_ms)
        && next.time.updated > at_ms
    {
        at_ms = next.time.updated;
    }
    ticks.push(RunTick {
        at_ms,
        outcome,
        quiet: false,
        output: capped_output(next.last_output.as_deref()),
    });
    let overflow = ticks.len().saturating_sub(DETAIL_STRIP_LEN);
    if overflow > 0 {
        ticks.drain(0..overflow);
    }
    trim_old_outputs(ticks);
    overflow
}

fn shift_selected_run(
    selected: Option<&str>,
    selected_run: &mut Option<usize>,
    key: &str,
    drained: usize,
) {
    if drained > 0 && selected == Some(key) {
        *selected_run = selected_run.and_then(|idx| idx.checked_sub(drained));
    }
}

fn prune_removed_runs<V>(server: &ServerKey, rows: &[AutomationInfo], map: &mut HashMap<String, V>) {
    let prefix = server.as_str();
    map.retain(|k, _| match k.split_once('\0') {
        Some((srv, id)) if srv == prefix => rows.iter().any(|r| r.id == id),
        _ => true,
    });
}

pub(super) fn apply(
    s: &mut dyn AutomationsHost,
    now: f64,
    tx: &mut Tx,
    landed: Vec<BgResult>,
    listed: &[ListedServer],
) -> bool {
    let mut changed = false;
    for msg in landed {
        match msg {
            BgResult::List { server, token, res } => {
                let accept = s
                    .automations_untracked()
                    .servers
                    .get(&server)
                    .is_some_and(|srv| {
                        srv.endpoint_token == token
                            && endpoint_live(s, listed, &server, srv.server.as_ref())
                    });
                if accept {
                    let st = s.automations_mut();
                    let recent = &mut st.recent_runs;
                    let settled = &mut st.settled_runs;
                    let selected = st.selected.as_deref();
                    let selected_run = &mut st.selected_run;
                    if let Some(srv) = st.servers.get_mut(&server) {
                        let (event, next_rows) = match res {
                            Ok(AutomationEndpoint::Supported(rows)) => {
                                let rows_changed = srv.rows != rows;
                                (FetchEvent::ListSupported { rows_changed, now }, Some(rows))
                            }
                            Ok(AutomationEndpoint::Unsupported) => (
                                FetchEvent::ListUnsupported {
                                    had_rows: !srv.rows.is_empty(),
                                },
                                None,
                            ),
                            Err(_) => (FetchEvent::ListFailed { now }, None),
                        };
                        match step_fetch(&mut srv.phase, event) {
                            FetchEffect::None => {}
                            FetchEffect::Changed => changed = true,
                            FetchEffect::ReplaceRows => {
                                if let Some(rows) = next_rows {
                                    for row in &rows {
                                        let prev = srv.rows.iter().find(|r| r.id == row.id);
                                        let key = entry_key(&server, &row.id);
                                        let drained = record_row_run(&key, prev, row, recent, settled);
                                        shift_selected_run(selected, selected_run, &key, drained);
                                    }
                                    prune_removed_runs(&server, &rows, recent);
                                    prune_removed_runs(&server, &rows, settled);
                                    srv.rows = rows;
                                }
                                st.rows_version = st.rows_version.wrapping_add(1);
                                changed = true;
                            }
                            FetchEffect::ClearRows => {
                                srv.rows.clear();
                                drop_server_runs(recent, std::slice::from_ref(&server));
                                drop_server_runs(settled, std::slice::from_ref(&server));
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
                let accept = s.automations_untracked().servers.get(&server).is_some_and(|srv| {
                    matches!(srv.commands.get(&directory), Some(CmdOffer::Pending(cur)) if cur == &token)
                        && endpoint_live(s, listed, &server, srv.server.as_ref())
                });
                if accept && let Some(srv) = s.automations_mut().servers.get_mut(&server) {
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
                    let st = s.automations_untracked();
                    let pending = matches!(
                        &st.mutate,
                        MutatePhase::Pending { server: cur, token: cur_tok, .. }
                            if s.same_peer_key(cur, &server) && cur_tok == &token
                    );
                    let srv_ok = st.servers.get(&server).is_some_and(|srv| {
                        srv.endpoint_token == token
                            && endpoint_live(s, listed, &server, srv.server.as_ref())
                    });
                    (pending, srv_ok)
                };
                if !matches_pending || !live_ok {
                    if matches_pending {
                        s.automations_mut().mutate = MutatePhase::Idle;
                        changed = true;
                    }
                    continue;
                }
                changed = true;
                let st = s.automations_mut();
                st.mutate = MutatePhase::Idle;
                match res {
                    Ok(updated) => {
                        let recent = &mut st.recent_runs;
                        let settled = &mut st.settled_runs;
                        let selected = st.selected.as_deref();
                        let selected_run = &mut st.selected_run;
                        if let Some(srv) = st.servers.get_mut(&server) {
                            let key = entry_key(&server, &id);
                            if op == Operation::Delete {
                                srv.rows.retain(|r| r.id != id);
                                recent.remove(&key);
                                settled.remove(&key);
                                if selected == Some(key.as_str()) {
                                    *selected_run = None;
                                }
                            } else if let Some(slot) = srv.rows.iter_mut().find(|r| r.id == id) {
                                if let Some(row) = updated {
                                    let drained = record_row_run(&key, Some(slot), &row, recent, settled);
                                    shift_selected_run(selected, selected_run, &key, drained);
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
                    Err(err) => {
                        s.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), err)
                    }
                }
            }
            BgResult::Edited { token, res } => {
                let event = match res {
                    Ok(row) => edit::Event::Saved { token, row },
                    Err(message) => edit::Event::Failed { token, message },
                };
                edit::dispatch(s, event, tx);
                changed = true;
            }
        }
    }
    changed
}
