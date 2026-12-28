use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use rune::time::Instant;

use super::Link;
use crate::engine_log;
use crate::protocol::HostMsg;

/// How long a freshly attached engine may take to finish `CefRuntime::initialize()` and send
/// its first `EngineMsg::Ready`.
const CONNECT_DEADLINE: Duration = Duration::from_secs(30);

/// How long an already-ready engine may take to answer a request before the pane says it isn't
/// responding. Any message at all is an answer.
const ANSWER_DEADLINE: Duration = Duration::from_secs(5);

/// Whether a `CdpCall` may wait on a guest JavaScript promise past `ANSWER_DEADLINE`.
fn awaits_guest_promise(method: &str, params: &serde_json::Value) -> bool {
    matches!(method, "Runtime.evaluate" | "Runtime.callFunctionOn")
        && params.get("awaitPromise").and_then(serde_json::Value::as_bool) == Some(true)
}

/// Whether the engine answers `msg` with a message of its own soon.
pub(super) fn expects_answer(msg: &HostMsg) -> bool {
    if let HostMsg::CdpCall { method, params, .. } = msg {
        return !awaits_guest_promise(method, params);
    }
    matches!(
        msg,
        HostMsg::Hello { .. }
            | HostMsg::OpenTab { .. }
            | HostMsg::Navigate { .. }
            | HostMsg::Reload { .. }
            | HostMsg::SiteCookies { .. }
            | HostMsg::ClearSite { .. }
            | HostMsg::ListExtensions { .. }
            | HostMsg::UninstallExtension { .. }
            | HostMsg::ReloadExtension { .. }
            | HostMsg::ClickExtension { .. }
    )
}

/// Pending-answer deadline state for one sidecar socket connection.
#[derive(Clone, Copy, Default)]
enum AskState {
    #[default]
    BeforeHello,
    Connecting { since: Instant },
    Idle,
    Waiting { since: Instant },
    Hung,
    Over,
}

enum AskEvent {
    Asked(Instant),
    Heard,
    DeadlinePassed,
    Ended,
}

enum AskEffect {
    None,
    Notify,
    RecoverAndNotify,
    MarkHung { startup: bool },
}

impl AskState {
    fn step(&mut self, event: AskEvent) -> AskEffect {
        match (*self, event) {
            (Self::BeforeHello, AskEvent::Asked(since)) => {
                *self = Self::Connecting { since };
                AskEffect::Notify
            }
            (Self::Connecting { .. } | Self::BeforeHello | Self::Waiting { .. }, AskEvent::Heard) => {
                *self = Self::Idle;
                AskEffect::Notify
            }
            (Self::Connecting { .. }, AskEvent::DeadlinePassed) => {
                *self = Self::Hung;
                AskEffect::MarkHung { startup: true }
            }
            (Self::Idle, AskEvent::Asked(since)) => {
                *self = Self::Waiting { since };
                AskEffect::Notify
            }
            (Self::Hung, AskEvent::Heard) => {
                *self = Self::Idle;
                AskEffect::RecoverAndNotify
            }
            (Self::Waiting { .. }, AskEvent::DeadlinePassed) => {
                *self = Self::Hung;
                AskEffect::MarkHung { startup: false }
            }
            (_, AskEvent::Ended) => {
                *self = Self::Over;
                AskEffect::Notify
            }
            _ => AskEffect::None,
        }
    }
}

#[derive(Default)]
pub(super) struct Answers {
    state: Mutex<AskState>,
    changed: Condvar,
}

impl Answers {
    pub(super) fn ask(&self) {
        let eff = self.state.lock().unwrap_or_else(PoisonError::into_inner).step(AskEvent::Asked(Instant::now()));
        if matches!(eff, AskEffect::Notify) {
            self.changed.notify_all();
        }
    }

    /// Any message answers; one after the pane said the engine isn't responding takes that back.
    pub(super) fn heard(&self, link: &Link) {
        let effect = self.state.lock().unwrap_or_else(PoisonError::into_inner).step(AskEvent::Heard);
        if matches!(effect, AskEffect::Notify | AskEffect::RecoverAndNotify) {
            self.changed.notify_all();
        }
        if matches!(effect, AskEffect::RecoverAndNotify) {
            engine_log::log(link.profile.as_deref(), &format!("gen={} recovered-from-hung", link.generation));
            link.recover_hung();
        }
    }

    pub(super) fn end(&self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).step(AskEvent::Ended);
        self.changed.notify_all();
    }

    /// Sleeps until a request is asked, then until it's answered or its deadline passes.
    pub(super) fn watch(&self, link: &Link) {
        loop {
            let (startup, deadline) = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    let (since, deadline) = match *state {
                        AskState::Over => return,
                        AskState::BeforeHello | AskState::Idle | AskState::Hung => {
                            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
                            continue;
                        }
                        AskState::Connecting { since } => (since, CONNECT_DEADLINE),
                        AskState::Waiting { since } => (since, ANSWER_DEADLINE),
                    };
                    let left = deadline.saturating_sub(since.elapsed());
                    if !left.is_zero() {
                        state = self.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
                        continue;
                    }
                    if let AskEffect::MarkHung { startup } = state.step(AskEvent::DeadlinePassed) {
                        break (startup, deadline);
                    }
                }
            };
            engine_log::log(
                link.profile.as_deref(),
                &format!(
                    "gen={} hung stage={} deadline={}s{}",
                    link.generation,
                    if startup { "connecting" } else { "ready" },
                    deadline.as_secs(),
                    link.stderr_suffix(),
                ),
            );
            rune::marks::mark("browser.engine.hung");
            link.mark_hung();
        }
    }
}
