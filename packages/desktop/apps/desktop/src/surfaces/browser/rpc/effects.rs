//! Applies batched `AttachEffect` transitions from `browser_rpc` state machines to workers,
//! active commands, outbound state queues, connection router, MCP suppression, and tunnels.

use opencode_kit::browser_rpc::AttachEffect;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::start_gate::drain_start_waiters;
use super::suppression::sync_mcp_suppression;
use super::{BROWSER_RPC, router, tunnel, workers};
use crate::App;

pub(super) fn apply_batch_effects(
    app: &mut App,
    batch: Vec<((ServerKey, String), Vec<AttachEffect>)>,
    mut tx_opt: Option<&mut Tx>,
) {
    if batch.is_empty() {
        return;
    }
    let (worker_tx, waker) = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        (
            st.worker_tx.clone(),
            app.workspace_panes
                .browser
                .host
                .message_waker()
                .or_else(|| st.waker.clone()),
        )
    };
    let (prev_polling, mut sessions) = {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        (std::mem::replace(&mut st.polling, true), std::mem::take(&mut st.sessions))
    };
    let mut synced_conns: Vec<(router::SessionKey, u64, Option<String>)> =
        Vec::with_capacity(batch.len());
    for (key, effects) in batch {
        let Some(att) = sessions.get_mut(&key) else {
            continue;
        };
        for effect in effects {
            match effect {
                AttachEffect::StartAttach { attempt, connection_id } => {
                    workers::attach(att, attempt, connection_id, worker_tx.clone(), waker.clone());
                }
                // A Location the server has only just started lists no plugin until its plugins
                // have loaded (`pane.ts` `loaded`, opencode#65720).
                AttachEffect::ListPlugins { attempt } => {
                    workers::list_plugins(att, attempt, worker_tx.clone(), waker.clone())
                }
                AttachEffect::AbortAttach { attempt } => {
                    if att.attach_abort.as_ref().is_some_and(|(a, _)| *a == attempt)
                        && let Some((_, abort)) = att.attach_abort.take()
                    {
                        abort.abort();
                    }
                    att.stop_outbound();
                }
                AttachEffect::SendState { connection_id } => {
                    let (inv, hash) = att.sync_tabs(app);
                    att.enqueue_state(&connection_id, inv, hash);
                }
                AttachEffect::FetchCommand { connection_id, request_id } => {
                    workers::fetch_command(
                        att,
                        connection_id,
                        request_id,
                        worker_tx.clone(),
                        waker.clone(),
                    );
                }
                AttachEffect::CancelCommands { request_ids } => {
                    for id in &request_ids {
                        att.mark_cancelled(id);
                    }
                    let (cancelled, kept): (Vec<_>, Vec<_>) =
                        std::mem::take(&mut att.active_commands)
                            .into_iter()
                            .partition(|cmd| request_ids.iter().any(|id| id == &cmd.request_id));
                    att.active_commands = kept;
                    for mut cmd in cancelled {
                        cmd.cancel_cleanup(att, app, tx_opt.as_deref_mut());
                    }
                }
                AttachEffect::ActivateTunnel { .. }
                | AttachEffect::ScheduleTimer { .. }
                | AttachEffect::SettlePromptGates
                | AttachEffect::SetMcpSuppressed { .. } => {}
            }
        }
        synced_conns.push((key, att.generation, att.attach.connection_id().map(str::to_owned)));
    }
    let run_deferred = {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        for (key, generation, conn) in synced_conns {
            st.router.sync_connection(&key, generation, conn.as_deref());
        }
        st.sessions = sessions;
        st.polling = prev_polling;
        !prev_polling && std::mem::take(&mut st.reconcile_deferred)
    };
    sync_mcp_suppression(app);
    tunnel::sync_remote_tunnels(app);
    drain_start_waiters(app);
    if run_deferred {
        super::comes_back::on_browser_plugin_changed(app);
    }
}