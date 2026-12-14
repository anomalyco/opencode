//! Start, advance, and finish commands on a browser RPC session.

use std::time::Duration;

use opencode_kit::browser_rpc::{AttachEvent, Command, Outcome, failure_code};
use rune::time::Instant;
use rune::{Tx, Waker};

use super::super::{hold, session::SessionAttachment};
use super::read::FrameCmdState;
use super::wake::{WakePolicy, WakePoll};
use super::{
    ActiveCommand, ExecPhase, StepOutcome, capture, dialog, engine_failure_outcome, files, input,
    nav, op_fail, profile, read, recover_engine, runs_without_engine, snapshot,
    verify_authorized_state, wake,
};
use crate::App;

const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_WAIT_CMD_TIMEOUT: Duration = Duration::from_secs(31);

fn record_started_step(
    att: &mut SessionAttachment,
    app: &mut App,
    connection_id: String,
    request_id: String,
    is_dialog: bool,
    now: Instant,
    step: StepOutcome,
) {
    match step {
        StepOutcome::Done(outcome) => finish_and_reply(att, app, &connection_id, request_id, outcome, now),
        StepOutcome::Pending(mut phase) => {
            let status = app.workspace_panes.browser.host.status();
            let (base_timeout, deadline, engine_wait) = phase_deadline(&phase, &status, now);
            if let ExecPhase::Wake(st) = &mut phase {
                st.deadline = st.deadline.max(deadline);
            }
            att.active_commands.push(ActiveCommand {
                connection_id,
                request_id,
                is_dialog,
                started_at: now,
                base_timeout,
                deadline,
                engine_wait,
                phase,
            });
        }
    }
}

/// Starts one fetched `experimental.browser` command for `att`.
/// Returns `true` when a synchronous dialog mutation completed and requires UI commit.
pub(in super::super) fn start_command(
    att: &mut SessionAttachment,
    app: &mut App,
    connection_id: String,
    request_id: String,
    cmd: Command,
    now: Instant,
    waker: Option<Waker>,
    tx: &mut Tx,
) -> bool {
    if !att.attach.is_request_in_flight(&connection_id, &request_id) {
        return false;
    }
    att.last_activity = now;
    // A crash or hang left the engine dead: this command spawns one fresh engine and waits for it,
    // instead of failing on the dead one's last stderr for the rest of the run. Every command
    // starts here, and nothing mid-command does, so a respawn that dies during this command
    // surfaces its own failure instead of retrying underneath the command.
    if should_recover_engine(att, app, &cmd) {
        recover_engine(app);
    }
    let current_epoch = app.workspace_panes.browser.host.renderer_epoch();
    let _ = att.sync_renderer_epoch_to(app, current_epoch);
    let _ = att.sync_tabs(app);
    let policy = wake::classify_command(&cmd);
    let target_hid = cmd.tab_id().and_then(|wid| att.resolve_tab(app, wid).ok());
    let (residency, unconfirmed_engine_tab) = target_hid
        .and_then(|hid| {
            app.workspace_panes.browser.host.tab(hid).map(|t| {
                (
                    Some(t.residency()),
                    !app.use_mock_browser() && t.has_engine_tab() && !t.engine_confirmed(),
                )
            })
        })
        .unwrap_or((None, false));
    let is_hibernated_or_waking = matches!(
        residency,
        Some(browser_pane::TabResidency::Hibernated { .. } | browser_pane::TabResidency::Waking)
    );
    let needs_engine_wake = is_hibernated_or_waking
        || (unconfirmed_engine_tab && !runs_without_engine(cmd.action_type().unwrap_or_default()));
    if let Some(hid) = target_hid {
        let should_hold = !matches!(residency, Some(browser_pane::TabResidency::Hibernated { .. }))
            || (policy == WakePolicy::DirectTarget && !cmd.is_inspect())
            || policy == WakePolicy::WakeBeforeDispatch;
        if should_hold {
            hold::acquire_now(att, app, hid);
        }
    }
    if policy == WakePolicy::WakeBeforeDispatch
        && needs_engine_wake
        && let Some(hid) = target_hid
    {
        if !cmd.is_inspect() && (cmd.generation.is_some() || cmd.target.is_some()) {
            finish_and_reply(
                att,
                app,
                &connection_id,
                request_id,
                Outcome::fail(
                    failure_code::DOCUMENT_CHANGED,
                    "The tab hibernated or is waking and must be re-inspected before running authorized actions. Refresh state and retry.",
                ),
                now,
            );
            return false;
        }
        let is_dialog = cmd.is_inspect() || cmd.action_type() == Some("tabs.focus");
        let step = wake::begin_wake(att, app, hid, cmd, now);
        record_started_step(att, app, connection_id, request_id, is_dialog, now, step);
        return false;
    }
    if cmd.is_inspect() {
        let step = read::start_inspect(att, app, cmd);
        record_started_step(att, app, connection_id, request_id, true, now, step);
        return false;
    }
    let is_dialog = cmd.action_type() == Some("dialog");
    let (step, dialog_mutated) = dispatch_command_after_wake(att, app, cmd, now, waker, tx);
    record_started_step(att, app, connection_id, request_id, is_dialog, now, step);
    dialog_mutated
}

fn should_recover_engine(att: &SessionAttachment, app: &App, cmd: &Command) -> bool {
    let Some(ty) = cmd.action_type() else {
        return false;
    };
    if runs_without_engine(ty) {
        return false;
    }
    if ty == "preview" {
        return cmd
            .action
            .get("path")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| super::super::pending_previews::is_html_preview_request(att, app, p));
    }
    true
}

fn dispatch_command_after_wake(
    att: &mut SessionAttachment,
    app: &mut App,
    cmd: Command,
    now: Instant,
    waker: Option<Waker>,
    tx: &mut Tx,
) -> (StepOutcome, bool) {
    if read::needs_live_frame_verify(&cmd) {
        if let Err(outcome) = verify_authorized_state(att, app, &cmd, cmd.generation, None) {
            return (StepOutcome::Done(outcome), false);
        }
        if let Some(wire_id) = cmd.tab_id()
            && let Ok(host_id) = att.resolve_tab(app, wire_id)
            && matches!(app.workspace_panes.browser.host.status(), browser_pane::EngineStatus::Ready)
            && app.workspace_panes.browser.host.tab_open_in_engine(host_id)
        {
            let pending = read::queue_live_frame_refresh(att, app, host_id);
            if !pending.is_empty() {
                return (StepOutcome::Pending(ExecPhase::VerifyFrames(FrameCmdState { host_id, pending, cmd })), false);
            }
        }
    }
    if let Err(outcome) = verify_authorized_state(att, app, &cmd, cmd.generation, cmd.target.as_ref()) {
        return (StepOutcome::Done(outcome), false);
    }
    dispatch_verified_command(att, app, &cmd, now, waker, tx)
}

fn phase_deadline(
    phase: &ExecPhase,
    status: &browser_pane::EngineStatus,
    now: Instant,
) -> (Duration, Instant, nav::EngineWaitProgress) {
    let mut deadline = match phase {
        ExecPhase::Wake(w) => w.deadline,
        ExecPhase::Wait(w) => (w.deadline + Duration::from_secs(1)).min(now + MAX_WAIT_CMD_TIMEOUT),
        ExecPhase::WaitLoad(w) => w.deadline,
        ExecPhase::Profile(p)
            if matches!(p.stage, profile::ProfileStage::TraceStop { .. } | profile::ProfileStage::CpuStop { .. }) =>
        {
            now + Duration::from_secs(10)
        }
        _ => now + DEFAULT_CMD_TIMEOUT,
    };
    let base_timeout = deadline.saturating_duration_since(now);
    let mut engine_wait = nav::EngineWaitProgress::Idle;
    engine_wait.extend(status, now, now, base_timeout, &mut deadline);
    (base_timeout, deadline, engine_wait)
}

fn dispatch_verified_command(
    att: &mut SessionAttachment,
    app: &mut App,
    cmd: &Command,
    now: Instant,
    waker: Option<Waker>,
    tx: &mut Tx,
) -> (StepOutcome, bool) {
    if let Some(res) = dialog::try_start(att, app, cmd, tx) {
        return res;
    }
    let step = nav::try_start(att, app, cmd, now, tx)
        .or_else(|| snapshot::try_start(att, app, cmd))
        .or_else(|| read::try_start(att, app, cmd, now))
        .or_else(|| capture::try_start(att, app, cmd, waker))
        .or_else(|| input::try_start(att, app, cmd))
        .or_else(|| files::try_start(att, app, cmd))
        .or_else(|| profile::try_start(att, app, cmd, now))
        .unwrap_or_else(|| {
            let name = cmd.action_type().unwrap_or("unknown");
            StepOutcome::Done(Outcome::fail(
                failure_code::UNSUPPORTED,
                format!("browser.{name} is not supported yet by this desktop build."),
            ))
        });
    (step, false)
}

fn advance_active_phase(
    cmd: &mut ActiveCommand,
    status: &browser_pane::EngineStatus,
    now: Instant,
    step: StepOutcome,
) -> Option<Outcome> {
    match step {
        StepOutcome::Done(outcome) => Some(outcome),
        StepOutcome::Pending(mut next_phase) => {
            let (base_timeout, deadline, engine_wait) = phase_deadline(&next_phase, status, now);
            if let ExecPhase::Wake(st) = &mut next_phase {
                st.deadline = st.deadline.max(deadline);
            }
            cmd.started_at = now;
            cmd.base_timeout = base_timeout;
            cmd.deadline = deadline;
            cmd.engine_wait = engine_wait;
            cmd.phase = next_phase;
            None
        }
    }
}

/// Advances all in-flight non-blocking commands for `att`. Returns `(dialog_mutated, earliest_wake)`.
pub(in super::super) fn poll_commands(
    att: &mut SessionAttachment,
    app: &mut App,
    now: Instant,
    ref_counter: &mut u64,
    waker: Option<Waker>,
    tx: &mut Tx,
) -> (bool, Option<Instant>) {
    let mut dialog_mutated = false;
    let mut earliest: Option<Instant> = None;
    let cmds = std::mem::take(&mut att.active_commands);
    let mut still_running = Vec::with_capacity(cmds.len());
    let mut iter = cmds.into_iter();

    while let Some(mut cmd) = iter.next() {
        let host_id = cmd.phase.target_host_tab();
        let other_waking = || still_running.iter().chain(iter.as_slice()).any(|c| c.is_waking_tab(host_id));
        if !att.attach.is_request_in_flight(&cmd.connection_id, &cmd.request_id) {
            cmd.cancel_cleanup_with(att, app, Some(tx), other_waking());
            continue;
        }
        let mid_guard_fail = if !cmd.is_dialog {
            if let Some(site) = app.workspace_panes.browser.host.take_agent_passkey_refused(host_id) {
                Some(Outcome::fail(
                    failure_code::SIGN_IN_REQUIRED,
                    browser_pane::prompts::agent_passkey_refusal_message((!site.is_empty()).then_some(site.as_str())),
                ))
            } else if app.workspace_panes.browser.host.take_agent_file_chooser_blocked(host_id) {
                Some(op_fail(
                    "Agent actions cannot open a native file picker. Use browser.files.upload({ tabID, ref, paths }) for a file input.",
                ))
            } else if let Some(tab) = app.workspace_panes.browser.host.tab(host_id) {
                if tab.prompts.dialog.open().is_some() {
                    Some(op_fail(
                        "[browser.dialog_interrupted] A JavaScript dialog opened while the action was running. Answer or dismiss it with browser.dialog before continuing.",
                    ))
                } else {
                    tab.prompts.agent_auth_required.as_ref().map(|origin| {
                        Outcome::fail(
                            failure_code::SIGN_IN_REQUIRED,
                            format!("The site {origin} requires HTTP sign-in from the user in the browser pane."),
                        )
                    })
                }
            } else {
                Some(op_fail("Browser tab closed while the action was running."))
            }
        } else {
            None
        };

        let engine_status = app.workspace_panes.browser.host.status();
        cmd.engine_wait.extend(
            &engine_status,
            now,
            cmd.started_at,
            cmd.base_timeout,
            &mut cmd.deadline,
        );
        if let ExecPhase::Wake(st) = &mut cmd.phase {
            st.deadline = st.deadline.max(cmd.deadline);
        }
        let engine_fail = if matches!(cmd.phase, ExecPhase::Wake(_) | ExecPhase::WaitLoad(_)) {
            None
        } else {
            engine_failure_outcome(app)
        };
        let done = if let Some(fail) = mid_guard_fail.or(engine_fail) {
            cmd.cancel_cleanup_with(att, app, Some(tx), other_waking());
            Some(fail)
        } else if now >= cmd.deadline && !matches!(cmd.phase, ExecPhase::Wake(_) | ExecPhase::Wait(_) | ExecPhase::WaitLoad(_)) {
            cmd.cancel_cleanup_with(att, app, Some(tx), other_waking());
            Some(op_fail("Browser command timed out locally."))
        } else {
            match &mut cmd.phase {
                ExecPhase::Wake(st) => match wake::step_wake(att, app, st, now) {
                    WakePoll::Wait => None,
                    WakePoll::Failed(outcome) => Some(outcome),
                    WakePoll::Ready => {
                        let wake_cmd = st.cmd.clone();
                        let (step, dlg) = if st.inspect {
                            (read::start_inspect(att, app, wake_cmd), false)
                        } else {
                            dispatch_command_after_wake(att, app, wake_cmd, now, waker.clone(), tx)
                        };
                        dialog_mutated |= dlg;
                        let next_status = app.workspace_panes.browser.host.status();
                        advance_active_phase(&mut cmd, &next_status, now, step)
                    }
                },
                ExecPhase::Inspect(st) => read::step_inspect(att, app, st),
                ExecPhase::VerifyFrames(st) => {
                    match read::step_live_frame_refresh(att, app, st.host_id, &mut st.pending, None) {
                        Ok(false) => None,
                        Err(msg) => Some(op_fail(msg)),
                        Ok(true) => {
                            let verified_cmd = st.cmd.clone();
                            if let Err(o) = verify_authorized_state(
                                att,
                                app,
                                &verified_cmd,
                                verified_cmd.generation,
                                verified_cmd.target.as_ref(),
                            ) {
                                Some(o)
                            } else {
                                let (step, dlg) = dispatch_verified_command(att, app, &verified_cmd, now, waker.clone(), tx);
                                dialog_mutated |= dlg;
                                let next_status = app.workspace_panes.browser.host.status();
                                advance_active_phase(&mut cmd, &next_status, now, step)
                            }
                        }
                    }
                }
                ExecPhase::WaitLoad(st) => {
                    let out = nav::step_wait_load(att, app, st, now, tx);
                    cmd.deadline = cmd.deadline.max(st.deadline);
                    out
                }
                ExecPhase::Frames(st) => snapshot::step_frames(att, app, st),
                ExecPhase::Snapshot(st) => snapshot::step_snapshot(att, app, st, ref_counter),
                ExecPhase::Eval(st) => read::step_eval(att, app, st),
                ExecPhase::Wait(st) => read::step_wait(att, app, st, now),
                ExecPhase::Screenshot(st) => capture::step_screenshot(att, app, st, waker.clone()),
                ExecPhase::NetworkGet(st) => capture::step_network_get(att, app, st),
                ExecPhase::Input(st) => input::step_input(att, app, st, now),
                ExecPhase::Dialog(st) => {
                    let out = dialog::step_dialog(att, app, st);
                    if out.is_some() {
                        dialog_mutated = true;
                        tx.wake_after(Duration::ZERO);
                    }
                    out
                }
                ExecPhase::Upload(st) => files::step_upload(att, app, st),
                ExecPhase::Profile(st) => profile::step_profile(att, app, st, now),
            }
        };

        if let Some(outcome) = done {
            finish_and_reply(att, app, &cmd.connection_id, cmd.request_id, outcome, now);
        } else {
            let wake = cmd.phase.next_wake().map_or(cmd.deadline, |w| w.min(cmd.deadline));
            earliest = Some(earliest.map_or(wake, |cur| cur.min(wake)));
            still_running.push(cmd);
        }
    }

    att.active_commands = still_running;
    (dialog_mutated, earliest)
}

fn finish_and_reply(
    att: &mut SessionAttachment,
    app: &mut App,
    connection_id: &str,
    request_id: String,
    outcome: Outcome,
    now: Instant,
) {
    if !att.attach.is_request_in_flight(connection_id, &request_id) {
        return;
    }
    att.last_activity = now;
    // The tabs as the command left them go first, but only when they changed: an unchanged state is
    // one more request to the server before every result (official sends state on change too).
    let (state, hash) = att.sync_tabs(app);
    if !att.attach.step(AttachEvent::StateChanged { hash }, now).is_empty() {
        att.enqueue_state(connection_id, state, hash);
    }
    att.enqueue_result(connection_id, request_id.clone(), outcome);
    let _ = att.attach.step(AttachEvent::CommandFinished { request_id }, now);
}
