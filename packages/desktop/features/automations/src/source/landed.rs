//! Applies completed background list, command-probe, mutation, and edit results.

use opencode_kit::client::AutomationEndpoint;
use opencode_kit::model::AutomationStatus;
use rune::Tx;

use super::super::edit;
use super::super::host::{AutomationsHost, ListedServer};
use super::state::{FetchEffect, FetchEvent, step_fetch};
use super::{BgResult, CmdOffer, MutatePhase, Operation, endpoint_live};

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
                                    srv.rows = rows;
                                }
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
