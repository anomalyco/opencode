//! Explicit state machine for retrying a session's last failed turn
//! (`POST /api/experimental/session/:id/retry`), gated on the server's `session_retry` flag.

use opencode_kernel::Slot;
use opencode_kit::client::{Ticket, TicketKind, Write};
use opencode_kit::model::SessionOutcome;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use rune::Tx;
use rustc_hash::FxHashMap;
use session_view::turn_errors::TurnRetryState;

use crate::App;

/// Per-session manual retry request phase.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Idle,
    /// `POST .../retry` is in flight; duplicate triggers are ignored.
    Requesting { attempt: u32 },
    /// The server accepted `attempt` (204); keep the button disabled until the matching
    /// `session.execution.*` SSE event or a reconnect arrives.
    Accepted { attempt: u32 },
}

pub(crate) enum Event {
    Request { attempt: u32 },
    Accepted { attempt: u32 },
    Rejected { attempt: u32 },
    ExecutionObserved,
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    None,
    Send { attempt: u32 },
    ReportFailure,
}

/// Pure transition for one session's manual retry request.
pub(crate) fn step(state: &mut State, event: Event) -> Effect {
    match (*state, event) {
        (State::Idle, Event::Request { attempt }) => {
            *state = State::Requesting { attempt };
            Effect::Send { attempt }
        }
        (State::Requesting { attempt: cur }, Event::Accepted { attempt }) if cur == attempt => {
            *state = State::Accepted { attempt };
            Effect::None
        }
        (State::Requesting { attempt: cur }, Event::Rejected { attempt }) if cur == attempt => {
            *state = State::Idle;
            Effect::ReportFailure
        }
        (State::Requesting { .. } | State::Accepted { .. }, Event::ExecutionObserved | Event::Reset) => {
            *state = State::Idle;
            Effect::None
        }
        _ => Effect::None,
    }
}

#[derive(Default)]
pub(crate) struct RetryStore {
    entries: FxHashMap<(ServerKey, Box<str>), State>,
    next_attempt: u32,
}

impl RetryStore {
    fn alloc_attempt(&mut self) -> u32 {
        self.next_attempt = self.next_attempt.wrapping_add(1).max(1);
        self.next_attempt
    }

    fn is_pending(&self, server: &ServerKey, session: &str) -> bool {
        self.entries
            .iter()
            .any(|((srv, sid), st)| srv == server && sid.as_ref() == session && *st != State::Idle)
    }

    fn apply(&mut self, server: &ServerKey, session: &str, event: Event) -> Effect {
        let key = (server.clone(), Box::<str>::from(session));
        let mut state = self.entries.get(&key).copied().unwrap_or_default();
        let effect = step(&mut state, event);
        if state == State::Idle {
            self.entries.remove(&key);
            if self.entries.is_empty() {
                self.entries.shrink_to_fit();
            }
        } else {
            self.entries.insert(key, state);
        }
        effect
    }
}

pub(crate) static RETRY: Slot<RetryStore> = Slot::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Eligibility {
    Disabled,
    Busy,
    Pending,
    Reverted,
    NotFailed,
    Ready,
}

fn is_busy(s: &App, session: &str) -> bool {
    rune::Tracked::untracked(&s.running).contains(session)
        || rune::Tracked::untracked(&s.stops).pending(session)
        || s.session_executing(session)
}

fn eligibility(s: &App, session: &str) -> Eligibility {
    let _paused = rune::tracked::Paused::new();
    if !crate::session::meta::flags::session_retry(s, session) {
        return Eligibility::Disabled;
    }
    let Some(info) = s.session_untracked(session) else {
        return Eligibility::NotFailed;
    };
    if is_busy(s, session) { return Eligibility::Busy; }
    if info.revert().is_some() { return Eligibility::Reverted; }
    if info.outcome != SessionOutcome::Failed { return Eligibility::NotFailed; }
    let server = crate::servers::runtime::active(s);
    if s.kernel.slots.try_untracked(&RETRY).is_some_and(|st| st.is_pending(server, session)) {
        return Eligibility::Pending;
    }
    Eligibility::Ready
}

/// Whether the `/retry` command is offered in the active session's `/` menu and command palette.
pub(crate) fn command_available(s: &App) -> bool {
    s.open_root_session()
        .is_some_and(|id| crate::session::meta::flags::session_retry(s, &id))
}

/// Whether any connected server advertises `session_retry` (hides the command from Settings ›
/// Shortcuts when the flag is off everywhere).
pub(crate) fn any_flag_enabled(s: &App) -> bool {
    command_available(s) || crate::session::meta::flags::any_server_flag(s, "session_retry")
}

/// Retry button state for `session`'s latest error row (untracked; hashed via `shown_extras`).
pub(crate) fn view_state(s: &App, session: &str) -> TurnRetryState {
    match eligibility(s, session) {
        Eligibility::Ready => TurnRetryState::Ready,
        Eligibility::Pending => TurnRetryState::Pending,
        Eligibility::Disabled | Eligibility::Busy | Eligibility::Reverted | Eligibility::NotFailed => {
            TurnRetryState::Hidden
        }
    }
}

/// Runs `/retry` (or the command palette entry) on the open root session, showing a short toast
/// when the session cannot be retried right now.
pub(crate) fn run_command(s: &mut App, tx: &mut Tx) {
    let Some(session) = s.open_root_session() else { return };
    trigger_inner(s, &session, true, tx);
}

/// Handles a press on the latest error row's `Retry` button.
pub(crate) fn trigger(s: &mut App, session: &str, tx: &mut Tx) {
    trigger_inner(s, session, false, tx);
}

fn trigger_inner(s: &mut App, session: &str, announce_ineligible: bool, tx: &mut Tx) {
    let reason = match eligibility(s, session) {
        Eligibility::Ready => None,
        Eligibility::Disabled => return,
        Eligibility::Pending => Some(opencode_i18n::t!("rune.retry.retrying")),
        Eligibility::Busy => Some(opencode_i18n::t!("rune.retry.busy")),
        Eligibility::Reverted => Some(opencode_i18n::t!("rune.retry.reverted")),
        Eligibility::NotFailed => Some(opencode_i18n::t!("rune.retry.nothingToRetry")),
    };
    if let Some(msg) = reason {
        if announce_ineligible {
            crate::status_toast::say(s, msg, "");
        }
        return;
    }
    let server = crate::servers::runtime::active(s).clone();
    let effect = {
        let store = s.kernel.slots.get_mut(&RETRY);
        let attempt = store.alloc_attempt();
        store.apply(&server, session, Event::Request { attempt })
    };
    let Effect::Send { attempt } = effect else { return };
    // Match `compact`: commit any uncommitted composer model pick for the open root session first.
    let is_open_root = s.active_session_id() == Some(session)
        && s.session_untracked(session).is_some_and(|i| i.parent.is_none());
    let model = if is_open_root {
        crate::pickers::PickerHost::picked_choice(s).1
    } else {
        None
    };
    let ticket = Ticket { kind: TicketKind::Retry, session: session.to_owned(), attempt };
    let write = Write::Tracked {
        ticket,
        write: Box::new(Write::Retry { session: session.to_owned(), model: model.clone() }),
    };
    if s.write(write) {
        if let Some(m) = model {
            s.composer_ext.pickers.note_switched(session, m);
        }
    } else {
        // `App::write` already surfaced the read-only or disconnected toast.
        let _ = s.kernel.slots.get_mut(&RETRY).apply(&server, session, Event::Rejected { attempt });
    }
    tx.instant();
}

/// Handles `Incoming::Settled` for [`TicketKind::Retry`].
pub(crate) fn settled(s: &mut App, session: &str, attempt: u32, result: Result<(), WireError>) {
    let server = crate::servers::runtime::active(s).clone();
    if !s.kernel.slots.try_untracked(&RETRY).is_some_and(|st| st.is_pending(&server, session)) {
        return;
    }
    let event = match &result {
        Ok(()) => Event::Accepted { attempt },
        Err(_) => Event::Rejected { attempt },
    };
    let effect = s.kernel.slots.get_mut(&RETRY).apply(&server, session, event);
    if effect == Effect::ReportFailure
        && let Err(err) = result
    {
        crate::status_toast::failed_wire(s, opencode_i18n::t!("rune.retry.failed"), &err);
    }
}

/// Clears pending retry state once the server reports `session.execution.started`, a terminal
/// event, or `session.deleted`.
pub(crate) fn on_execution_event(s: &mut App, session: &str) -> bool {
    let server = crate::servers::runtime::active(s);
    if !s.kernel.slots.try_untracked(&RETRY).is_some_and(|st| st.is_pending(server, session)) {
        return false;
    }
    let server = server.clone();
    let _ = s.kernel.slots.get_mut(&RETRY).apply(&server, session, Event::ExecutionObserved);
    true
}

/// Clears pending retry state for `server` after an SSE reconnect so a missed start event cannot
/// leave the button disabled.
pub(crate) fn reset_server(s: &mut App, server: &ServerKey) {
    let has_any = s
        .kernel
        .slots
        .try_untracked(&RETRY)
        .is_some_and(|st| st.entries.keys().any(|(srv, _)| srv == server));
    if !has_any {
        return;
    }
    let store = s.kernel.slots.get_mut(&RETRY);
    store.entries.retain(|(srv, _), st| {
        if srv == server {
            let _ = step(st, Event::Reset);
        }
        *st != State::Idle
    });
    if store.entries.is_empty() {
        store.entries.shrink_to_fit();
    }
}