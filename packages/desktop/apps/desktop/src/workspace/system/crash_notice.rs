//! Next-launch notice after an unexpected close, matching Desktop's recovery lifecycle
//! (`packages/desktop/src/main/windows/recovery-machine.ts`, `recovery.ts`).
//!
//! Shown once after Frame 1 and `storage::is_ready()`, non-modally in `status_toast`:
//! - One true sentence per recorded `last_exit::Reason` (`OutOfMemory`, `StackOverflow`, `Fatal`);
//!   an external kill (`Previous::Interrupted`) says nothing and never guesses.
//! - When two consecutive closes while restoring the same session opened Home instead, names the
//!   skipped session and offers `Open anyway` beside `Export logs`.
//! - States `"Your drafts and open tabs were restored."` only when this launch attached and
//!   replayed an existing draft journal and restored open tabs.
//! - Once dismissed (`×`, `Escape`, or `Open anyway`), stays `State::Dismissed`.

#[cfg(not(target_arch = "wasm32"))]
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::launch::last_exit::{self, PollPrevious, Previous, Reason};
#[cfg(not(target_arch = "wasm32"))]
use crate::status_toast::NativeButton;

#[cfg(not(target_arch = "wasm32"))]
const MAX_TITLE_CHARS: usize = 72;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedSession {
    pub server: ServerKey,
    pub id: String,
    pub title: String,
}

/// Recovery notice lifecycle (`packages/desktop/src/main/windows/recovery-machine.ts`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Waiting for `storage::is_ready()` and `last_exit::poll_previous()` after Frame 1.
    #[default]
    Waiting,
    /// `restore_ui` skipped restoring a session after two consecutive closes; waiting to present.
    WaitingSkipped(SkippedSession),
    /// Toast `toast_id` is about to bind or is currently shown in this window.
    Shown { toast_id: u64, reason: Reason, restored: bool, skipped: Option<SkippedSession> },
    /// No notice owed (`Clean` / `Interrupted` / already taken), or the user dismissed it.
    Dismissed,
}

/// Zero-sized lifecycle placeholder on `wasm32`, where `last_exit::poll_previous()` always returns
/// `PollPrevious::Taken` and no recovery toast can be shown.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Waiting,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    SkippedOnRestore(SkippedSession),
    Outcome { previous: Option<Previous>, restored: bool },
    ToastBound { id: u64 },
    OpenAnyway { id: u64 },
    ToastClosed { id: u64 },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Show { reason: Reason, restored: bool, skipped: Option<SkippedSession> },
    OpenSession { server: ServerKey, id: String, toast_id: u64 },
}

#[cfg(not(target_arch = "wasm32"))]
pub fn step(state: &mut State, event: Event) -> Option<Effect> {
    match (state.clone(), event) {
        (State::Waiting, Event::SkippedOnRestore(sk)) => set(state, State::WaitingSkipped(sk), None),
        (State::Waiting | State::WaitingSkipped(_), Event::Outcome { previous, restored }) => {
            let kept = match state {
                State::WaitingSkipped(sk) => Some(sk.clone()),
                _ => None,
            };
            match previous {
                Some(Previous::Ended { reason, opened_home, .. }) => {
                    let skipped = kept.filter(|_| opened_home);
                    set(state, State::Shown { toast_id: 0, reason, restored, skipped: skipped.clone() }, Some(Effect::Show { reason, restored, skipped }))
                }
                _ => set(state, State::Dismissed, None),
            }
        }
        (State::Shown { reason, restored, skipped, .. }, Event::ToastBound { id }) => set(state, State::Shown { toast_id: id, reason, restored, skipped }, None),
        (State::Shown { toast_id, skipped: Some(sk), .. }, Event::OpenAnyway { id }) if toast_id == id => {
            set(state, State::Dismissed, Some(Effect::OpenSession { server: sk.server, id: sk.id, toast_id }))
        }
        (State::Shown { toast_id, .. }, Event::ToastClosed { id }) if toast_id == id => set(state, State::Dismissed, None),
        _ => None,
    }
}

/// Moves `state` to `next` and returns `effect`.
#[cfg(not(target_arch = "wasm32"))]
fn set(state: &mut State, next: State, effect: Option<Effect>) -> Option<Effect> {
    *state = next;
    effect
}

pub(crate) static CRASH_NOTICE: opencode_kernel::Slot<State> = opencode_kernel::Slot::new();

#[cfg(not(target_arch = "wasm32"))]
pub fn note_skipped(state: &mut State, server: ServerKey, id: String, title: String) {
    let _ = step(state, Event::SkippedOnRestore(SkippedSession { server, id, title }));
}

#[cfg(not(target_arch = "wasm32"))]
pub fn toast_closed(s: &mut App, id: u64) {
    if !matches!(s.kernel.slots.untracked(&CRASH_NOTICE), State::Shown { toast_id, .. } if *toast_id == id) {
        return;
    }
    let _ = step(s.kernel.slots.get_mut(&CRASH_NOTICE), Event::ToastClosed { id });
}

#[cfg(not(target_arch = "wasm32"))]
pub fn open_anyway(s: &mut App, id: u64, tx: &mut Tx) {
    if let Some(Effect::OpenSession { server, id: sid, toast_id }) = step(s.kernel.slots.get_mut(&CRASH_NOTICE), Event::OpenAnyway { id }) {
        crate::status_toast::dismiss_id(s, toast_id);
        crate::servers::runtime::switch(s, &server);
        s.open(&sid, tx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn poll(s: &mut App) -> bool {
    if !matches!(s.kernel.slots.untracked(&CRASH_NOTICE), State::Waiting | State::WaitingSkipped(_)) || !crate::storage::is_ready() {
        return false;
    }
    let missing_title = match s.kernel.slots.untracked(&CRASH_NOTICE) {
        State::WaitingSkipped(sk) if sk.title.trim().is_empty() => Some((sk.server.clone(), sk.id.clone())),
        _ => None,
    };
    if let Some((server, id)) = missing_title {
        match lookup_session_title(s, &server, &id) {
            Some(found) => {
                if let State::WaitingSkipped(sk) = s.kernel.slots.get_mut(&CRASH_NOTICE) { sk.title = found }
            }
            None if crate::launch::waiting(s) => return false,
            None => {}
        }
    }
    let previous = match last_exit::poll_previous() {
        PollPrevious::Opening => return false,
        PollPrevious::Ready(p) => Some(p),
        PollPrevious::Taken => None,
    };
    let restored = crate::storage::drafts_replayed() && !s.tabs.is_empty();
    let Some(Effect::Show { reason, restored, skipped }) = step(s.kernel.slots.get_mut(&CRASH_NOTICE), Event::Outcome { previous, restored }) else {
        return false;
    };
    let title = t!("rune.crash.title").to_owned();
    let description = match (reason, &skipped) {
        (Reason::OutOfMemory, None) => t!("rune.crash.outOfMemory").to_owned(),
        (Reason::StackOverflow, None) => t!("rune.crash.stackOverflow").to_owned(),
        (Reason::Fatal, None) => t!("rune.crash.fatal").to_owned(),
        (Reason::OutOfMemory, Some(sk)) => t!("rune.crash.outOfMemory.skipped", session = display_session_name(s, sk)),
        (Reason::StackOverflow, Some(sk)) => t!("rune.crash.stackOverflow.skipped", session = display_session_name(s, sk)),
        (Reason::Fatal, Some(sk)) => t!("rune.crash.fatal.skipped", session = display_session_name(s, sk)),
    };
    let restored_line = restored.then(|| t!("rune.crash.restored").to_owned());
    let buttons = if skipped.is_some() { vec![NativeButton::OpenSkippedSession, NativeButton::ExportLogs] } else { vec![NativeButton::ExportLogs] };
    let id = crate::status_toast::crash_notice(s, title, description, restored_line, buttons);
    let _ = step(s.kernel.slots.get_mut(&CRASH_NOTICE), Event::ToastBound { id });
    true
}

#[cfg(not(target_arch = "wasm32"))]
fn lookup_session_title(s: &App, server: &ServerKey, id: &str) -> Option<String> {
    let find_title = |sessions: &[opencode_kit::model::SessionInfo]| {
        sessions
            .iter()
            .find(|x| x.id == id && !x.title.trim().is_empty())
            .map(|x| x.title.trim().to_owned())
    };
    s.tabs
        .iter()
        .find(|t| t.is(server, id) && !t.title.trim().is_empty())
        .map(|t| t.title.trim().to_owned())
        .or_else(|| {
            if crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)) {
                find_title(s.sessions.as_slice())
            } else {
                let resolved = s.checkout.resolve_server(server);
                let target = resolved.as_ref().unwrap_or(server);
                s.checkout
                    .with_parked_nav(target, |link, _, _, _, _| {
                        link.with_home_data(|_, sessions, _, _, _| find_title(sessions))
                    })
                    .flatten()
                    .flatten()
            }
        })
}

#[cfg(not(target_arch = "wasm32"))]
fn display_session_name(s: &App, sk: &SkippedSession) -> String {
    let mut raw = if !sk.title.trim().is_empty() { sk.title.trim().to_owned() } else { lookup_session_title(s, &sk.server, &sk.id).unwrap_or_else(|| t!("rune.session.untitled").to_owned()) };
    if raw.len() <= MAX_TITLE_CHARS {
        return raw;
    }
    let mut it = raw.char_indices();
    if let Some((cut, _)) = it.nth(MAX_TITLE_CHARS - 1) && it.next().is_some() {
        raw.truncate(cut);
        raw.push('…');
    }
    raw
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn note_skipped(_state: &mut State, _server: ServerKey, _id: String, _title: String) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn toast_closed(_s: &mut App, _id: u64) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn open_anyway(_s: &mut App, _id: u64, _tx: &mut Tx) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn poll(_s: &mut App) -> bool {
    false
}
