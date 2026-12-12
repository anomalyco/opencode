//! Effect runner, reply handler, and timer management for the OpenCode Go onboarding dialog
//! (`packages/app/src/onboarding/go-driver.tsx`, `anomalyco/opencode#70448`).

use std::collections::VecDeque;
use std::time::Duration;

use rune::Tx;

use crate::catalog::{self, SyncAfter};
use crate::{ConnectHost, ConnectJob, ConnectReply, ModalEvent};

use super::machine::{self, GoEffect, GoEvent, GoModelSelection, GoState};
use super::wire::{ConsolePollStatus, GoReply, GoRequest, GoUsageOutcome};
use super::{GoSignIn, LateRecheck, SignInPhase, spawn_go};

/// Continuation from `SyncAfter::GoOnboardingRefresh`.
pub(crate) fn on_refresh_complete(host: &mut dyn ConnectHost, session: u64, tx: &mut Tx) {
    let Some(go) = host.connect_mut().go_onboarding_mut() else {
        return;
    };
    if go.session != session {
        return;
    }
    go.synced = true;
    try_complete_activation(host, tx);
}

/// Continuation from `SyncAfter::GoOnboardingLateRefresh` (late activation after cancelled dialog).
pub(crate) fn on_late_refresh_complete(
    host: &mut dyn ConnectHost,
    generation: u64,
    scope: Option<String>,
    tx: &mut Tx,
) {
    if host.connect().go_session_seq != generation || host.connect().is_go_onboarding_open() {
        return;
    }
    let Some(scope) = scope.as_deref() else {
        return;
    };
    let current = current_selection(host);
    if let Some(model) = machine::select_go_model(host.models(), current.as_ref()) {
        host.select_go_model(&model.provider_id, &model.model_id, Some(scope), tx);
    }
}

/// Applies a [`GoReply`] on the UI thread.
pub(crate) fn apply_reply(host: &mut dyn ConnectHost, reply: GoReply, tx: &mut Tx) {
    match reply {
        GoReply::UsageRead { session, silent_intro, outcome } => {
            if !host.connect().go_onboarding().is_some_and(|go| go.session == session) {
                return;
            }
            match &outcome {
                GoUsageOutcome::Loaded(info) => {
                    if let Some(go) = host.connect_mut().go_onboarding_mut() {
                        go.signed_in_info = Some(info.clone());
                    }
                }
                GoUsageOutcome::SignedOut => {
                    if let Some(go) = host.connect_mut().go_onboarding_mut() {
                        go.signed_in_info = None;
                    }
                }
                GoUsageOutcome::Error => {}
            }
            if silent_intro {
                tx.instant();
                return;
            }
            let at = host.now_ms();
            let event = match outcome {
                GoUsageOutcome::SignedOut => GoEvent::Usage { at, info: None },
                GoUsageOutcome::Loaded(info) => GoEvent::Usage { at, info: Some(info) },
                GoUsageOutcome::Error => GoEvent::UsageError { at },
            };
            dispatch(host, event, tx);
        }
        GoReply::UsageReadLate { generation, dir, scope, outcome } => {
            if host.connect().go_session_seq != generation || host.connect().is_go_onboarding_open() {
                return;
            }
            if let GoUsageOutcome::Loaded(info) = outcome
                && info.go.is_some()
            {
                catalog::sync_catalogs_with(
                    host,
                    dir,
                    SyncAfter::GoOnboardingLateRefresh { generation, scope },
                );
            }
        }
        GoReply::PollUsageTimer { session, poll_gen } => {
            if !host
                .connect()
                .go_onboarding()
                .is_some_and(|go| go.session == session && go.poll_gen == poll_gen)
            {
                return;
            }
            let dir = host.connect().go_onboarding().and_then(|go| go.dir.clone());
            spawn_go(host, Duration::ZERO, GoRequest::ReadUsage { session, dir, silent_intro: false });
            arm_poll_timer(host);
        }
        GoReply::DeadlineTimer { session, deadline_gen } => {
            if !host
                .connect()
                .go_onboarding()
                .is_some_and(|go| go.session == session && go.deadline_gen == deadline_gen)
            {
                return;
            }
            let now = host.now_ms();
            dispatch(host, GoEvent::Tick { now }, tx);
        }
        GoReply::SignInPollTimer { session, sign_in_id } => {
            let phase = host
                .connect()
                .go_onboarding()
                .filter(|go| go.session == session && matches!(go.state, GoState::SigningIn { .. }))
                .and_then(|go| go.sign_in.as_ref())
                .filter(|s| s.id == sign_in_id)
                .map(|s| s.phase.clone());
            match phase {
                Some(SignInPhase::Complete) => {
                    let at = host.now_ms();
                    dispatch(host, GoEvent::SignInComplete { at }, tx);
                }
                Some(SignInPhase::Failed) => dispatch(host, GoEvent::SignInError, tx),
                _ => {}
            }
        }
        GoReply::ConsoleLoaded { session, sign_in_id, method_id, has_arm_field } => {
            let loaded = {
                let Some(go) = host.connect_mut().go_onboarding_mut() else { return };
                if go.session != session || go.sign_in.as_ref().is_none_or(|s| s.id != sign_in_id) {
                    return;
                }
                match method_id {
                    Some(method_id) => {
                        if let Some(s) = go.sign_in.as_mut() {
                            s.phase = SignInPhase::Starting;
                        }
                        Some((go.dir.clone(), method_id))
                    }
                    None => {
                        if let Some(s) = go.sign_in.as_mut() {
                            s.phase = SignInPhase::Failed;
                        }
                        None
                    }
                }
            };
            let Some((dir, method_id)) = loaded else {
                dispatch(host, GoEvent::SignInError, tx);
                return;
            };
            if !host.can_write() {
                dispatch(host, GoEvent::SignInError, tx);
                return;
            }
            let window_id = host.window_id().to_owned();
            let desktop_return = host.console_desktop_return();
            let arm = has_arm_field.then(|| host.go_onboarding_arm(dir.as_deref())).flatten();
            spawn_go(
                host,
                Duration::ZERO,
                GoRequest::StartConsoleOauth { session, sign_in_id, dir, method_id, window_id, desktop_return, arm },
            );
        }
        GoReply::ConsoleOauthStarted { session, sign_in_id, result } => {
            let auth = match result {
                Ok(auth) => auth,
                Err(_) => {
                    let valid = host
                        .connect()
                        .go_onboarding()
                        .is_some_and(|go| go.session == session && go.sign_in.as_ref().is_some_and(|s| s.id == sign_in_id));
                    if valid {
                        if let Some(s) = host.connect_mut().go_onboarding_mut().and_then(|go| go.sign_in.as_mut()) {
                            s.phase = SignInPhase::Failed;
                        }
                        dispatch(host, GoEvent::SignInError, tx);
                    }
                    return;
                }
            };
            let attempt_id = auth.attempt.clone();
            let url = auth.url.clone();
            let accepted = {
                if let Some(go) = host.connect_mut().go_onboarding_mut() {
                    if go.session == session && go.sign_in.as_ref().is_some_and(|s| s.id == sign_in_id) {
                        if let Some(s) = go.sign_in.as_mut() {
                            s.phase = SignInPhase::Waiting { auth, browser_failed: false, copied: false };
                        }
                        Ok(go.dir.clone())
                    } else {
                        Err(go.dir.clone())
                    }
                } else {
                    Err(None)
                }
            };
            let dir = match accepted {
                Ok(dir) => dir,
                Err(dir) => {
                    if host.can_write() {
                        spawn_go(host, Duration::ZERO, GoRequest::CancelConsoleOauth { dir, attempt_id });
                    }
                    return;
                }
            };
            let opened = !host.is_headless() && host.open_external(&url, tx);
            host.spawn_job(ConnectJob::Defer {
                reply: ConnectReply::GoOnboarding(Box::new(GoReply::BrowserOpened {
                    session,
                    sign_in_id,
                    attempt_id: attempt_id.clone(),
                    opened,
                })),
            });
            spawn_go(
                host,
                Duration::from_millis(machine::SIGN_IN_POLL_MS),
                GoRequest::PollConsoleOauth { session, sign_in_id, dir, attempt_id },
            );
        }
        GoReply::BrowserOpened { session, sign_in_id, attempt_id, opened } => {
            let Some(go) = host.connect_mut().go_onboarding_mut() else { return };
            if go.session != session {
                return;
            }
            if let Some(s) = go.sign_in.as_mut()
                && s.id == sign_in_id
                && let SignInPhase::Waiting { auth, browser_failed, .. } = &mut s.phase
                && auth.attempt == attempt_id
            {
                *browser_failed = !opened;
                tx.instant();
            }
        }
        GoReply::ConsoleOauthPolled { session, sign_in_id, attempt_id, status } => {
            let dir = {
                let Some(go) = host.connect().go_onboarding() else { return };
                if go.session != session || go.sign_in.as_ref().is_none_or(|s| s.id != sign_in_id) {
                    return;
                }
                go.dir.clone()
            };
            match status {
                ConsolePollStatus::Pending => {
                    spawn_go(
                        host,
                        Duration::from_millis(machine::SIGN_IN_POLL_MS),
                        GoRequest::PollConsoleOauth { session, sign_in_id, dir, attempt_id },
                    );
                }
                ConsolePollStatus::Complete => {
                    if let Some(s) = host.connect_mut().go_onboarding_mut().and_then(|go| go.sign_in.as_mut()) {
                        s.phase = SignInPhase::Complete;
                    }
                    let at = host.now_ms();
                    dispatch(host, GoEvent::SignInComplete { at }, tx);
                }
                ConsolePollStatus::Expired => {
                    if let Some(s) = host.connect_mut().go_onboarding_mut().and_then(|go| go.sign_in.as_mut()) {
                        s.phase = SignInPhase::Failed;
                    }
                    dispatch(host, GoEvent::SignInExpired, tx);
                }
                ConsolePollStatus::Failed => {
                    if let Some(s) = host.connect_mut().go_onboarding_mut().and_then(|go| go.sign_in.as_mut()) {
                        s.phase = SignInPhase::Failed;
                    }
                    dispatch(host, GoEvent::SignInError, tx);
                }
            }
        }
    }
}

pub(super) fn dispatch(host: &mut dyn ConnectHost, first: GoEvent, tx: &mut Tx) {
    let mut queue = VecDeque::new();
    queue.push_back(first);

    while let Some(event) = queue.pop_front() {
        let dir = host.connect().go_onboarding().and_then(|go| go.dir.clone());
        let resolved_arm = host.go_onboarding_arm(dir.as_deref());
        let (changed, effects, cancelled_recheck) = {
            let Some(go) = host.connect_mut().go_onboarding_mut() else {
                return;
            };
            if let Some(arm) = resolved_arm {
                go.ctx.arm = Some(arm);
            }
            let prev = go.state.clone();
            let (next, effects) = machine::transition(prev.clone(), &go.ctx, event);
            let changed = next != prev;
            let cancelled = matches!(next, GoState::Cancelled { .. }).then(|| LateRecheck {
                generation: go.session,
                server: go.server.clone(),
                dir: go.dir.clone(),
                scope: go.scope.clone(),
            });
            go.state = next;
            (changed, effects, cancelled)
        };

        for effect in effects {
            run_effect(host, effect, &mut queue, tx);
        }

        if let Some(recheck) = cancelled_recheck {
            host.connect_mut().late_recheck = Some(recheck);
            crate::apply_modal(host, ModalEvent::CloseGoOnboarding, tx);
            return;
        }

        if changed {
            arm_timers(host);
            tx.instant();
        }
    }
}

fn run_effect(host: &mut dyn ConnectHost, effect: GoEffect, queue: &mut VecDeque<GoEvent>, tx: &mut Tx) {
    match effect {
        GoEffect::StartSignIn => {
            let already_signed_in = host
                .connect()
                .go_onboarding()
                .is_some_and(|go| go.signed_in_info.is_some());
            if already_signed_in {
                queue.push_back(GoEvent::SignInComplete { at: host.now_ms() });
                return;
            }
            start_console_sign_in(host);
        }
        GoEffect::PollStatus { delay_ms } => {
            let status = host
                .connect()
                .go_onboarding()
                .filter(|go| matches!(go.state, GoState::SigningIn { .. }))
                .map(|go| {
                    let sign_in = go
                        .sign_in
                        .as_ref()
                        .map(|s| (s.id, matches!(s.phase, SignInPhase::Complete | SignInPhase::Failed)));
                    (go.session, sign_in)
                });
            match status {
                Some((_, None)) => start_console_sign_in(host),
                Some((session, Some((sign_in_id, true)))) => {
                    host.spawn_job(ConnectJob::Timer {
                        delay: Duration::from_millis(delay_ms),
                        reply: ConnectReply::GoOnboarding(Box::new(GoReply::SignInPollTimer {
                            session,
                            sign_in_id,
                        })),
                    });
                }
                _ => {}
            }
        }
        GoEffect::OpenCheckout { url } => {
            if !host.is_headless() {
                let _ = host.open_external(&url, tx);
            }
        }
        GoEffect::ReadUsage => {
            let Some((session, dir)) = host
                .connect()
                .go_onboarding()
                .map(|go| (go.session, go.dir.clone()))
            else {
                return;
            };
            if !host.is_live() {
                queue.push_back(GoEvent::Usage { at: host.now_ms(), info: None });
                return;
            }
            spawn_go(host, Duration::ZERO, GoRequest::ReadUsage { session, dir, silent_intro: false });
        }
        GoEffect::Refresh => {
            let Some((session, dir)) = host.connect_mut().go_onboarding_mut().map(|go| {
                go.synced = false;
                (go.session, go.dir.clone())
            }) else {
                return;
            };
            if !host.is_live() {
                on_refresh_complete(host, session, tx);
                return;
            }
            catalog::sync_catalogs_with(host, dir, SyncAfter::GoOnboardingRefresh { session });
        }
        GoEffect::SelectModel { model } => {
            if let Some(scope) = host.connect().go_onboarding().and_then(|go| go.scope.clone()) {
                host.select_go_model(&model.provider_id, &model.model_id, Some(&scope), tx);
            }
        }
        GoEffect::StopPolling => {
            let cancel_oauth = {
                let Some(go) = host.connect_mut().go_onboarding_mut() else {
                    return;
                };
                go.poll_gen = go.poll_gen.wrapping_add(1);
                let pending_attempt = go.sign_in.as_ref().and_then(|s| match &s.phase {
                    SignInPhase::Waiting { auth, .. } => Some(auth.attempt.clone()),
                    _ => None,
                });
                let is_pending = go.sign_in.as_ref().is_some_and(|s| {
                    matches!(s.phase, SignInPhase::Loading | SignInPhase::Starting | SignInPhase::Waiting { .. })
                });
                if is_pending {
                    go.sign_in = None;
                }
                pending_attempt.map(|attempt_id| (go.dir.clone(), attempt_id))
            };
            if let Some((dir, attempt_id)) = cancel_oauth
                && host.can_write()
            {
                spawn_go(host, Duration::ZERO, GoRequest::CancelConsoleOauth { dir, attempt_id });
            }
        }
    }
}

fn start_console_sign_in(host: &mut dyn ConnectHost) {
    let info = {
        let Some(go) = host.connect_mut().go_onboarding_mut() else {
            return;
        };
        let prev_attempt = go.sign_in.take().and_then(|s| match s.phase {
            SignInPhase::Waiting { auth, .. } => Some(auth.attempt),
            _ => None,
        });
        go.sign_in_seq = go.sign_in_seq.wrapping_add(1);
        let sign_in_id = go.sign_in_seq;
        go.sign_in = Some(GoSignIn { id: sign_in_id, phase: SignInPhase::Loading });
        (go.session, sign_in_id, go.dir.clone(), prev_attempt)
    };
    let (session, sign_in_id, dir, prev_attempt) = info;
    if let Some(attempt_id) = prev_attempt
        && host.can_write()
    {
        spawn_go(host, Duration::ZERO, GoRequest::CancelConsoleOauth { dir: dir.clone(), attempt_id });
    }
    spawn_go(host, Duration::ZERO, GoRequest::LoadConsole { session, sign_in_id, dir });
}

fn arm_timers(host: &mut dyn ConnectHost) {
    arm_poll_timer(host);
    arm_deadline_timer(host);
}

fn arm_poll_timer(host: &mut dyn ConnectHost) {
    let poll_timer = {
        let Some(go) = host.connect_mut().go_onboarding_mut() else {
            return;
        };
        go.poll_gen = go.poll_gen.wrapping_add(1);
        machine::go_poll_delay(&go.state).map(|ms| (go.session, go.poll_gen, ms))
    };
    if let Some((session, poll_gen, delay_ms)) = poll_timer {
        host.spawn_job(ConnectJob::Timer {
            delay: Duration::from_millis(delay_ms),
            reply: ConnectReply::GoOnboarding(Box::new(GoReply::PollUsageTimer { session, poll_gen })),
        });
    }
}

fn arm_deadline_timer(host: &mut dyn ConnectHost) {
    let now = host.now_ms();
    let deadline_timer = {
        let Some(go) = host.connect_mut().go_onboarding_mut() else {
            return;
        };
        go.deadline_gen = go.deadline_gen.wrapping_add(1);
        go.state.next_deadline_ms().map(|due| {
            let wait_ms = due.saturating_sub(now).max(16) as u64;
            (go.session, go.deadline_gen, wait_ms)
        })
    };
    if let Some((session, deadline_gen, delay_ms)) = deadline_timer {
        host.spawn_job(ConnectJob::Timer {
            delay: Duration::from_millis(delay_ms),
            reply: ConnectReply::GoOnboarding(Box::new(GoReply::DeadlineTimer { session, deadline_gen })),
        });
    }
}

pub(super) fn try_complete_activation(host: &mut dyn ConnectHost, tx: &mut Tx) {
    let ready = host
        .connect()
        .go_onboarding()
        .is_some_and(|go| matches!(go.state, GoState::Activating { .. }) && go.synced);
    if !ready {
        return;
    }
    if machine::first_go_model(host.models()).is_none() {
        return;
    }
    let models = host.models().to_vec();
    let has_scope = host.connect().go_onboarding().is_some_and(|go| go.scope.is_some());
    let selection = has_scope.then(|| current_selection(host)).flatten();
    dispatch(host, GoEvent::ModelsSynced { models, selection }, tx);
}

fn current_selection(host: &dyn ConnectHost) -> Option<GoModelSelection> {
    let key = host.current_model_key()?;
    let (provider_id, model_id) = key.split_once(':')?;
    if provider_id.is_empty() || model_id.is_empty() {
        return None;
    }
    Some(GoModelSelection { provider_id: provider_id.to_owned(), model_id: model_id.to_owned() })
}