//! Applies batched `AttachEffect` transitions from `browser_rpc` state machines to workers,
//! active commands, outbound state queues, connection router, MCP suppression, and tunnels.

use std::cell::Cell;

use opencode_kit::browser_rpc::AttachEffect;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::start_gate::drain_start_waiters;
use super::suppression::sync_mcp_suppression;
use super::{BROWSER_RPC, router, tunnel, workers};
use crate::App;

/// Explicit re-entrancy guard while `BrowserRpcState::sessions` is temporarily moved out of
/// `BROWSER_RPC` during `poll` step 4 or `apply_batch_effects`. Stored in an untracked `Cell` so
/// entering/exiting never bumps `BROWSER_RPC`'s reactive version or `current_mutation_epoch()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PollGuard {
    #[default]
    Idle,
    Polling,
    PollingDeferredReconcile,
}

impl PollGuard {
    #[inline]
    pub(super) const fn has_deferred_reconcile(self) -> bool {
        matches!(self, Self::PollingDeferredReconcile)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PollGuardEvent {
    Enter,
    DeferReconcile,
    Exit,
    ClearDeferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PollGuardEffect {
    None,
    /// Transitioned `Idle -> Polling`; caller owns the outermost exit.
    Entered,
    /// `on_browser_plugin_changed` arrived while `sessions` was moved out; caller must defer.
    Deferred,
    /// Outermost guard exited after a deferred plugin change arrived; caller must run
    /// `comes_back::on_browser_plugin_changed` once `sessions` is restored.
    RunDeferredReconcile,
}

/// Pure transition function for [`PollGuard`].
pub(super) fn step_poll_guard(state: &mut PollGuard, event: PollGuardEvent) -> PollGuardEffect {
    match (*state, event) {
        (PollGuard::Idle, PollGuardEvent::Enter) => {
            *state = PollGuard::Polling;
            PollGuardEffect::Entered
        }
        (PollGuard::Polling | PollGuard::PollingDeferredReconcile, PollGuardEvent::Enter) => {
            PollGuardEffect::None
        }
        (PollGuard::Idle, PollGuardEvent::DeferReconcile) => PollGuardEffect::None,
        (
            PollGuard::Polling | PollGuard::PollingDeferredReconcile,
            PollGuardEvent::DeferReconcile,
        ) => {
            *state = PollGuard::PollingDeferredReconcile;
            PollGuardEffect::Deferred
        }
        (PollGuard::Idle, PollGuardEvent::Exit) => PollGuardEffect::None,
        (PollGuard::Polling, PollGuardEvent::Exit) => {
            *state = PollGuard::Idle;
            PollGuardEffect::None
        }
        (PollGuard::PollingDeferredReconcile, PollGuardEvent::Exit) => {
            *state = PollGuard::Idle;
            PollGuardEffect::RunDeferredReconcile
        }
        (PollGuard::PollingDeferredReconcile, PollGuardEvent::ClearDeferred) => {
            *state = PollGuard::Polling;
            PollGuardEffect::None
        }
        (PollGuard::Idle | PollGuard::Polling, PollGuardEvent::ClearDeferred) => {
            PollGuardEffect::None
        }
    }
}

#[inline]
pub(super) fn step_poll_guard_cell(cell: &Cell<PollGuard>, event: PollGuardEvent) -> PollGuardEffect {
    let mut state = cell.get();
    let effect = step_poll_guard(&mut state, event);
    cell.set(state);
    effect
}

#[inline]
fn step_slot_poll_guard(app: &App, event: PollGuardEvent) -> PollGuardEffect {
    let Some(st) = app.kernel.slots.try_untracked(&BROWSER_RPC) else {
        return PollGuardEffect::None;
    };
    step_poll_guard_cell(&st.poll_guard, event)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollScopeState {
    Entered,
    Nested,
    Finished,
}

/// RAII scope guard that enters [`PollGuard`] via `untracked(&BROWSER_RPC)` and guarantees `Exit`
/// on drop (even on early return or panic), with zero `StateSlots::get_mut` version bumps.
pub(super) struct PollScope<'a> {
    app: &'a mut App,
    state: PollScopeState,
}

impl<'a> PollScope<'a> {
    pub(super) fn enter(app: &'a mut App) -> Self {
        let state = match step_slot_poll_guard(app, PollGuardEvent::Enter) {
            PollGuardEffect::Entered => PollScopeState::Entered,
            PollGuardEffect::None
            | PollGuardEffect::Deferred
            | PollGuardEffect::RunDeferredReconcile => PollScopeState::Nested,
        };
        Self { app, state }
    }

    #[inline]
    pub(super) fn app(&mut self) -> &mut App {
        self.app
    }

    pub(super) fn finish(mut self) -> PollGuardEffect {
        let prev = std::mem::replace(&mut self.state, PollScopeState::Finished);
        match prev {
            PollScopeState::Entered => step_slot_poll_guard(self.app, PollGuardEvent::Exit),
            PollScopeState::Nested | PollScopeState::Finished => PollGuardEffect::None,
        }
    }
}

impl Drop for PollScope<'_> {
    fn drop(&mut self) {
        if self.state == PollScopeState::Entered {
            self.state = PollScopeState::Finished;
            let _ = step_slot_poll_guard(self.app, PollGuardEvent::Exit);
        }
    }
}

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
    let guard_effect = {
        let mut scope = PollScope::enter(app);
        {
            let app = scope.app();
            let mut sessions =
                std::mem::take(&mut app.kernel.slots.get_mut(&BROWSER_RPC).sessions);
            let mut synced_conns: Vec<(router::SessionKey, u64, Option<String>)> =
                Vec::with_capacity(batch.len());
            for (key, effects) in batch {
                let Some(att) = sessions.get_mut(&key) else {
                    continue;
                };
                for effect in effects {
                    match effect {
                        AttachEffect::StartAttach { attempt, connection_id } => {
                            workers::attach(
                                att,
                                attempt,
                                connection_id,
                                worker_tx.clone(),
                                waker.clone(),
                            );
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
                                    .partition(|cmd| {
                                        request_ids.iter().any(|id| id == &cmd.request_id)
                                    });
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
                synced_conns.push((
                    key,
                    att.generation,
                    att.attach.connection_id().map(str::to_owned),
                ));
            }
            let st = app.kernel.slots.get_mut(&BROWSER_RPC);
            for (key, generation, conn) in synced_conns {
                st.router.sync_connection(&key, generation, conn.as_deref());
            }
            st.sessions = sessions;
        }
        scope.finish()
    };
    sync_mcp_suppression(app);
    tunnel::sync_remote_tunnels(app);
    drain_start_waiters(app);
    if matches!(guard_effect, PollGuardEffect::RunDeferredReconcile) {
        super::comes_back::on_browser_plugin_changed(app);
    }
}
