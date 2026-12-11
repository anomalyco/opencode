//! What this window's user has seen, reported to the server so every client clears its unread
//! dot (`POST /api/session/:id/view`), as Desktop's `MarkSessionViewed`
//! (`packages/app/src/session/route.tsx`) and its per-root report
//! (`packages/app/src/shell/notifications/{notification.tsx,machine.ts}`) do.
//!
//! Viewed state is shared by every client, so only a focused window reports what its user has
//! seen. The routed session's root is reported whenever it has an idle mark it isn't viewed up
//! to, so a run finishing while it stays open is reported too.

use std::cell::RefCell;
use std::time::Duration;

use opencode_kernel::Slot;
use opencode_kit::client::{Ticket, TicketKind, Write};
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
use rune::Tx;
use rustc_hash::FxHashMap;

use crate::{App, Route, Source};

/// `VIEW_RETRY_DELAY`, `VIEW_RETRY_MAX_DELAY` and `VIEW_RETRY_LIMIT` (`shell/notifications/machine.ts`).
const RETRY_DELAY_MS: i64 = 250;
const RETRY_MAX_DELAY_MS: i64 = 5_000;
const RETRY_LIMIT: u32 = 6;

pub static VIEWING: Slot<Viewing> = Slot::new();

/// The window's routed session and whether its user has seen it (`session/viewed-machine.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Viewing {
    #[default]
    Nothing,
    /// Routed to `session`, but the window isn't focused or manual unread marks aren't loaded.
    Waiting { session: String },
    Viewed { session: String },
}

impl Viewing {
    /// Read-only check matching [`Self::step`]: `true` when `step` would leave `self` unchanged.
    fn matches(&self, session: Option<&str>, focused: bool, ready: bool) -> bool {
        match (self, session) {
            (Viewing::Nothing, None) => true,
            (Viewing::Viewed { session: s }, Some(id)) => s == id,
            (Viewing::Waiting { session: s }, Some(id)) => s == id && !(focused && ready),
            _ => false,
        }
    }

    /// `transitionSessionViewed`: `true` when the session has just been viewed.
    fn step(&mut self, session: Option<&str>, focused: bool, ready: bool) -> bool {
        let Some(session) = session else {
            *self = Viewing::Nothing;
            return false;
        };
        match self {
            Viewing::Viewed { session: s } if s == session => false,
            _ if focused && ready => {
                *self = Viewing::Viewed { session: session.to_owned() };
                true
            }
            Viewing::Waiting { session: s } if s == session => false,
            _ => {
                *self = Viewing::Waiting { session: session.to_owned() };
                false
            }
        }
    }
}

/// One root session's report (`ViewReportState`). `attempt` names one request, so a result for
/// a watermark a newer one replaced never settles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    Unreported { attempt: u32 },
    /// The request in flight, or the wait before a retry.
    Reporting { idle: i64, attempt: u32, failures: u32, leg: Leg },
    Reported { idle: i64, attempt: u32 },
    /// Gave up; a later view or the connection coming back starts it again.
    Failed { idle: i64, attempt: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leg {
    Sending,
    Backoff { due: i64 },
}

#[derive(Clone, Copy, Debug)]
enum Event {
    View { idle: i64 },
    Succeeded { attempt: u32 },
    Failed { attempt: u32, not_found: bool, now: i64 },
    Due { now: i64 },
    Connected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    Send { idle: i64, attempt: u32 },
    /// The session is gone from the server.
    Forget,
}

impl Report {
    /// `transitionViewReport`.
    fn step(&mut self, event: Event) -> Option<Effect> {
        match (*self, event) {
            // Only a newer watermark starts a new report; one that gave up starts over on any view.
            (Report::Reporting { idle, .. } | Report::Reported { idle, .. }, Event::View { idle: next }) if next <= idle => None,
            (Report::Failed { idle, .. }, Event::View { idle: next }) => self.report(idle.max(next)),
            (_, Event::View { idle }) => self.report(idle),
            (Report::Failed { idle, .. }, Event::Connected) => self.report(idle),
            (Report::Reporting { idle, attempt, .. }, Event::Succeeded { attempt: a }) if a == attempt => {
                *self = Report::Reported { idle, attempt };
                None
            }
            (Report::Reporting { attempt, .. }, Event::Failed { attempt: a, not_found: true, .. }) if a == attempt => {
                *self = Report::Unreported { attempt };
                Some(Effect::Forget)
            }
            (Report::Reporting { idle, attempt, failures, .. }, Event::Failed { attempt: a, now, .. }) if a == attempt => {
                if failures >= RETRY_LIMIT {
                    *self = Report::Failed { idle, attempt };
                    return None;
                }
                let failures = failures + 1;
                let delay = (RETRY_DELAY_MS << (failures - 1)).min(RETRY_MAX_DELAY_MS);
                *self = Report::Reporting { idle, attempt, failures, leg: Leg::Backoff { due: now + delay } };
                None
            }
            (Report::Reporting { idle, attempt, failures, leg: Leg::Backoff { due } }, Event::Due { now }) if due <= now => {
                *self = Report::Reporting { idle, attempt, failures, leg: Leg::Sending };
                Some(Effect::Send { idle, attempt })
            }
            _ => None,
        }
    }

    fn report(&mut self, idle: i64) -> Option<Effect> {
        let attempt = self.attempt() + 1;
        *self = Report::Reporting { idle, attempt, failures: 0, leg: Leg::Sending };
        Some(Effect::Send { idle, attempt })
    }

    fn attempt(self) -> u32 {
        match self {
            Report::Unreported { attempt } | Report::Reporting { attempt, .. } | Report::Reported { attempt, .. } | Report::Failed { attempt, .. } => attempt,
        }
    }

    fn due(self) -> Option<i64> {
        match self {
            Report::Reporting { leg: Leg::Backoff { due }, .. } => Some(due),
            _ => None,
        }
    }
}

thread_local! {
    /// Per server and root session, shared by every window (they all run on the UI thread), so a
    /// failed report retries whichever window is looking.
    static REPORTS: RefCell<FxHashMap<(ServerKey, String), Report>> = RefCell::new(FxHashMap::default());
}

fn dispatch(s: &mut App, root: &str, event: Event) {
    let key = (crate::servers::runtime::active(s).clone(), root.to_owned());
    let effect = REPORTS.with_borrow_mut(|reports| reports.entry(key.clone()).or_insert(Report::Unreported { attempt: 0 }).step(event));
    match effect {
        Some(Effect::Send { idle, attempt }) => {
            if !send(s, root, idle, attempt) {
                let now = *s.now_ms;
                dispatch(s, root, Event::Failed { attempt, not_found: false, now });
            }
        }
        // Desktop drops its copy (`data.session.forget`); the `session.deleted` that comes with it
        // takes the session out here, so only the report goes.
        Some(Effect::Forget) => {
            REPORTS.with_borrow_mut(|reports| reports.remove(&key));
        }
        None => {}
    }
}

/// Sends the report quietly: a window that can't write reports a failure rather than a toast.
fn send(s: &App, root: &str, idle: i64, attempt: u32) -> bool {
    let Source::Live { writes: Some(writes), allow_send: true, .. } = &*s.source else { return false };
    let ticket = Ticket { kind: TicketKind::View, session: root.to_owned(), attempt };
    writes.send(Write::Tracked { ticket, write: Box::new(Write::View { session: root.to_owned(), idle }) }).is_ok()
}

/// Reports `id`'s root as viewed up to its latest idle mark when it isn't viewed up to it yet
/// (`markViewed`). The window shows it read at once.
pub fn mark(s: &mut App, id: &str) {
    let root = s.root_of(id).to_owned();
    crate::notifications::seen(s, &root);
    let Some(idle) = s.session(&root).filter(|i| i.unread()).and_then(|i| i.idle.get()) else { return };
    let cell_id = rune::Tracked::id(&s.sessions);
    let before = rune::Tracked::version(&s.sessions);
    for info in s.sessions.iter_mut().filter(|i| i.id == root) {
        info.viewed = opencode_kit::model::OptTimestamp::some(idle);
    }
    let after = rune::Tracked::version(&s.sessions);
    crate::session_cost::record_non_cost_lineage_bump(s, cell_id, before, after);
    crate::windows::peer::touch(s);
    if matches!(*s.source, Source::Live { .. }) && s.fixture_run.stage.is_none() {
        dispatch(s, &root, Event::View { idle });
    }
}

/// A report's `Incoming::Settled`.
pub fn settled(s: &mut App, root: &str, attempt: u32, result: Result<Option<SessionInfo>, WireError>) {
    let event = match result {
        Ok(_) => Event::Succeeded { attempt },
        Err(e) => {
            let not_found = matches!(&e.kind, WireKind::Status { tag: Some(tag), .. } if tag == "SessionNotFoundError");
            Event::Failed { attempt, not_found, now: *s.now_ms }
        }
    };
    dispatch(s, root, event);
}

/// The server answers again: reports that gave up while it was away go again.
pub fn connected(s: &mut App) {
    let server = crate::servers::runtime::active(s).clone();
    let roots: Vec<String> = REPORTS.with_borrow(|reports| reports.keys().filter(|(k, _)| *k == server).map(|(_, r)| r.clone()).collect());
    for root in roots {
        dispatch(s, &root, Event::Connected);
    }
}

/// Explicit timer-arming state for viewed-report retries so each deadline is scheduled once.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum RetryWake {
    #[default]
    Idle,
    Armed(i64),
}

thread_local! {
    static RETRY_WAKE: std::cell::Cell<RetryWake> = const { std::cell::Cell::new(RetryWake::Idle) };
}

/// Non-swapping O(1) tri-state readiness probe for parked servers (`session_viewed::poll_retries`),
/// surfacing future deadlines via `DueAt` so multi-server `RETRY_WAKE` never strands a server.
pub(crate) fn parked_readiness(
    server: &opencode_kit::servers::ServerKey,
    now_ms: i64,
    now_inst: rune::time::Instant,
) -> crate::tick::ParkedReadiness {
    use crate::tick::ParkedReadiness;
    REPORTS.with_borrow(|reports| {
        let mut earliest: Option<i64> = None;
        for ((k, _), r) in reports {
            if k == server && let Some(due) = r.due() {
                if due <= now_ms {
                    return ParkedReadiness::ReadyNow;
                }
                earliest = Some(earliest.map_or(due, |e| e.min(due)));
            }
        }
        earliest.map_or(ParkedReadiness::Idle, |due| ParkedReadiness::from_ms_due(due, now_ms, now_inst))
    })
}

/// Each frame on a checked-out server: sends the reports whose retry is due.
pub fn poll_retries(s: &mut App, tx: &mut Tx) {
    let server = crate::servers::runtime::active(s);
    let now = *s.now_ms;
    let mut due_now: Vec<String> = Vec::new();
    let mut earliest: Option<i64> = None;
    REPORTS.with_borrow(|reports| {
        for ((k, root), r) in reports {
            if k == server && let Some(due) = r.due() {
                if due <= now {
                    due_now.push(root.clone());
                } else {
                    earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
                }
            }
        }
    });
    for root in due_now {
        dispatch(s, &root, Event::Due { now });
    }
    RETRY_WAKE.with(|cell| match (cell.get(), earliest) {
        (_, None) => cell.set(RetryWake::Idle),
        (RetryWake::Armed(prev), Some(due)) if prev > now && prev <= due => {}
        (_, Some(due)) => {
            cell.set(RetryWake::Armed(due));
            tx.wake_after(Duration::from_millis(u64::try_from(due - now).unwrap_or(0)));
        }
    });
}

/// Each frame in the window: marks the routed session viewed while the window is focused, and
/// clears its manual unread mark once it's first seen (`MarkSessionViewed`).
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    poll_retries(s, tx);
    let current = crate::servers::runtime::current();
    // The browser build gets no window focus events; its page is the window.
    // Settings covers the routed session, so leave it unread until Settings closes.
    let focused = (cfg!(target_arch = "wasm32") || s.window.focused) && !s.settings_open() && !s.window.is_settings();
    let ready = crate::session_menu::unread::ready(s);
    let (has_session, needs_step, unread) = {
        let session = match &*s.route {
            Route::Session { server, id } if *server == current => Some(id.as_str()),
            _ => None,
        };
        let needs_step = !s.kernel.slots.untracked(&VIEWING).matches(session, focused, ready);
        let unread = match session {
            Some(id) if focused => s.session(s.root_of(id)).is_some_and(SessionInfo::unread),
            _ => false,
        };
        (session.is_some(), needs_step, unread)
    };
    if !needs_step && !unread {
        return false;
    }
    if !has_session {
        return s.kernel.slots.get_mut(&VIEWING).step(None, focused, ready);
    }
    let id = match &*s.route {
        Route::Session { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    let opened = needs_step && s.kernel.slots.get_mut(&VIEWING).step(Some(&id), focused, ready);
    if !focused {
        return opened;
    }
    if opened {
        let root = s.root_of(&id).to_owned();
        crate::session_menu::unread::set(s, &current, &root, false);
    }
    let unread = if opened { s.session(s.root_of(&id)).is_some_and(SessionInfo::unread) } else { unread };
    if unread {
        mark(s, &id);
    } else if opened {
        let root = s.root_of(&id).to_owned();
        crate::notifications::seen(s, &root);
    }
    opened || unread
}
