//! What this window's user has seen, reported to the server so every client clears its unread
//! dot (`POST /api/session/:id/view`), as Desktop's `MarkSessionViewed`
//! (`packages/app/src/session/route.tsx`) and its per-root report
//! (`packages/app/src/shell/notifications/{notification.tsx,machine.ts}`) do.
//!
//! Viewed state is shared by every client, so only a focused window reports what its user has
//! seen. The routed session's root is reported whenever it has an idle mark it isn't viewed up
//! to, so a run finishing while it stays open is reported too. Pure state machines live in
//! `opencode_runtime::machines::viewed`.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use opencode_kernel::Slot;
use opencode_kit::client::{Ticket, TicketKind, Write};
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
pub use opencode_runtime::machines::viewed::Viewing;
use opencode_runtime::machines::viewed::{
    Effect, Event, ReportStore, RetryReadiness, RetryWake, ViewedBumps, ViewedVersionLookup,
};
use rune::Tx;

use crate::servers::runtime::same_peer_key;
use crate::{App, Route, Source};

pub static VIEWING: Slot<Viewing> = Slot::new();

/// Unique even ASCII `WakeKey` (`b"view_rtp"`, LSB `0`) for viewed-report retry backoff wakes.
const VIEWED_RETRY_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7669_6577_5f72_7470);

/// Per-window earliest retry deadline (`now_ms` ms) currently armed under
/// [`VIEWED_RETRY_WAKE_KEY`], populated lazily only while a retry backoff is active.
static RETRY_WAKE: Slot<Cell<RetryWake>> = Slot::new();

thread_local! {
    /// Per server and root session, shared by every window (they all run on the UI thread), so a
    /// failed report retries whichever window is looking.
    static REPORTS: RefCell<ReportStore> = RefCell::new(ReportStore::default());
    /// Exact count of entries in `REPORTS` currently in backoff, mirroring `ReportStore::pending_retries`
    /// so quiet ticks skip borrowing the `RefCell`.
    static PENDING_RETRY_COUNT: Cell<usize> = const { Cell::new(0) };
    static VIEWED_BUMPS: RefCell<ViewedBumps> = const { RefCell::new(ViewedBumps::new()) };
}

fn dispatch(s: &mut App, root: &str, event: Event) {
    let server = crate::servers::runtime::active(s).clone();
    let (key, effect) = REPORTS.with_borrow_mut(|reports| {
        let out = reports.step(server, root, event, same_peer_key);
        PENDING_RETRY_COUNT.set(reports.pending_retries());
        out
    });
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
            REPORTS.with_borrow_mut(|reports| {
                reports.remove(&key);
                PENDING_RETRY_COUNT.set(reports.pending_retries());
            });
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

fn record_viewed_only_bump(id: u64, before: u64, after: u64) {
    VIEWED_BUMPS.with_borrow_mut(|bumps| bumps.record(id, before, after));
}

/// Effective `(Tracked::id, version)` of `app.sessions` with pure `.viewed`-only bumps subtracted.
/// Any non-`.viewed` mutation advances the returned version; server swaps change `Tracked::id`.
pub(crate) fn sessions_version_excluding_viewed(app: &App) -> (u64, u64) {
    let id = rune::Tracked::id(&app.sessions);
    let ver = rune::Tracked::version(&app.sessions);
    match VIEWED_BUMPS.with_borrow(|bumps| bumps.lookup(id, ver)) {
        ViewedVersionLookup::Hit(effective) => (id, effective),
        ViewedVersionLookup::Stale(pos) => {
            VIEWED_BUMPS.with_borrow_mut(|bumps| bumps.drop_stale(pos));
            (id, ver)
        }
        ViewedVersionLookup::Miss => (id, ver),
    }
}

/// Updates `s.sessions[idx].viewed` in place, keeping cost, lineage, and plugin-visible
/// `Sessions.Changed` versions stable.
pub(crate) fn set_viewed_at(s: &mut App, idx: usize, viewed: opencode_kit::model::OptTimestamp) {
    let id = rune::Tracked::id(&s.sessions);
    let before = rune::Tracked::version(&s.sessions);
    s.write_session_meta_at(idx, |info| info.viewed = viewed);
    let after = rune::Tracked::version(&s.sessions);
    record_viewed_only_bump(id, before, after);
}

/// Reports `id`'s root as viewed up to its latest idle mark when it isn't viewed up to it yet
/// (`markViewed`). The window shows it read at once.
pub fn mark(s: &mut App, id: &str) {
    let root = s.root_of(id).to_owned();
    crate::notifications::seen(s, &root);
    let Some(idx) = s.session_index(&root) else { return };
    let Some(idle) = rune::Tracked::untracked(&s.sessions)
        .get(idx)
        .filter(|i| i.unread())
        .and_then(|i| i.idle.get())
    else {
        return;
    };
    set_viewed_at(s, idx, opencode_kit::model::OptTimestamp::some(idle));
    crate::windows::peer::touch(s);
    if matches!(*s.source, Source::Live { .. }) && s.fixture_run.stage.is_none() {
        dispatch(s, &root, Event::View { idle });
    }
}

/// Marks `id`'s root unread. The row changes when the server says so (`session.unviewed`).
pub fn unmark(s: &mut App, id: &str) {
    let root = s.root_of(id).to_owned();
    s.write(Write::Unview(root));
}

/// Whether the page shows `root`'s family on the checked-out server.
pub fn showing(s: &App, root: &str) -> bool {
    matches!(&*s.route, Route::Session { server, id } if server == crate::servers::runtime::active(s) && s.root_of(id) == root)
}

/// The server cleared when `root` was last viewed: it's unread until it's viewed again.
pub(crate) fn unviewed(s: &mut App, root: &str) -> bool {
    dispatch(s, root, Event::Unviewed);
    let Some(idx) = s.session_index(root) else { return false };
    if rune::Tracked::untracked(&s.sessions)[idx].viewed.is_none() {
        return false;
    }
    set_viewed_at(s, idx, opencode_kit::model::OptTimestamp::NONE);
    true
}

/// Takes in from fresh reads the sessions marked unread while this app wasn't connected. A read
/// from before this app's own report, still on its way, says nothing.
pub(crate) fn landed(s: &mut App, read: &[SessionInfo]) {
    let server = crate::servers::runtime::active(s).clone();
    for info in read {
        if info.viewed.is_none()
            && s.session_untracked(&info.id).is_some_and(|old| old.viewed.is_some())
            && !REPORTS.with_borrow(|reports| reports.reporting(&server, &info.id, same_peer_key))
        {
            unviewed(s, &info.id);
        }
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

/// Prunes settled/unreported entries for closed sessions (and dead servers when `single_window`)
/// on maintenance sweeps, preserving every in-flight `Reporting` entry, any live window's `Failed`
/// retry or server watermark, and every kept session.
pub(crate) fn prune_settled(
    single_window: bool,
    keep_server: &dyn Fn(&ServerKey) -> bool,
    keep_session: &dyn Fn(&str) -> bool,
) {
    if !single_window {
        // Multi-window mode: another live window may hold background tabs or server retries not
        // listed in this window's checkouts, so leave shared REPORTS entries intact until single-window.
        return;
    }
    REPORTS.with_borrow_mut(|reports| {
        reports.prune_settled(keep_server, keep_session);
        PENDING_RETRY_COUNT.set(reports.pending_retries());
    });
}

/// Approximate heap bytes retained by UI-thread `REPORTS` and `VIEWED_BUMPS`.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    let reports_bytes = REPORTS.with(|cell| cell.try_borrow().map_or(0, |r| r.estimated_bytes()));
    let bumps_bytes = VIEWED_BUMPS.with(|cell| cell.try_borrow().map_or(0, |b| b.estimated_bytes()));
    reports_bytes.saturating_add(bumps_bytes)
}

/// Clears window [`VIEWING`] state and shared `REPORTS` entries for `server` (or an aliased peer).
pub(crate) fn forget_server(app: &mut App, server: &ServerKey) {
    let clear_viewing = app.kernel.slots.try_untracked(&VIEWING).is_some_and(|v| match v {
        Viewing::Nothing => false,
        Viewing::Waiting { server: sv, .. } | Viewing::Viewed { server: sv, .. } => same_peer_key(sv, server),
    });
    if clear_viewing {
        let _ = app.kernel.slots.get_mut(&VIEWING).step(None, false, same_peer_key);
    }
    REPORTS.with_borrow_mut(|reports| {
        reports.forget_server(server, same_peer_key);
        PENDING_RETRY_COUNT.set(reports.pending_retries());
    });
}

/// The server answers again: reports that gave up while it was away go again.
pub fn connected(s: &mut App) {
    let server = crate::servers::runtime::active(s).clone();
    let roots = REPORTS.with_borrow(|reports| reports.roots_for(&server, same_peer_key));
    for root in roots {
        dispatch(s, &root, Event::Connected);
    }
}

/// Non-swapping O(1) tri-state readiness probe for parked servers (`session_viewed::poll_retries`),
/// surfacing future deadlines via `DueAt` so multi-server `RETRY_WAKE` never strands a server.
pub(crate) fn parked_readiness(
    server: &ServerKey,
    now_ms: i64,
    now_inst: rune::time::Instant,
) -> crate::tick::ParkedReadiness {
    use crate::tick::ParkedReadiness;
    if PENDING_RETRY_COUNT.get() == 0 {
        return ParkedReadiness::Idle;
    }
    match REPORTS.with_borrow(|reports| reports.readiness(server, now_ms, same_peer_key)) {
        RetryReadiness::Idle => ParkedReadiness::Idle,
        RetryReadiness::ReadyNow => ParkedReadiness::ReadyNow,
        RetryReadiness::DueAt(due) => ParkedReadiness::from_ms_due(due, now_ms, now_inst),
    }
}

fn readiness_due(reports: &ReportStore, server: &ServerKey, now: i64) -> Option<i64> {
    match reports.readiness(server, now, same_peer_key) {
        RetryReadiness::Idle => None,
        RetryReadiness::ReadyNow => Some(now),
        RetryReadiness::DueAt(due) => Some(due),
    }
}

/// Earliest pending retry deadline across the checked-out server (`active_due`) and every parked
/// server in this window, treating `ReadyNow` as immediate (`now`) so a parked server with a
/// future `DueAt` is never stranded when another parked server is `ReadyNow`.
fn earliest_window_due(s: &App, active_due: Option<i64>, now: i64) -> Option<i64> {
    if PENDING_RETRY_COUNT.get() == 0 {
        return None;
    }
    REPORTS.with_borrow(|reports| {
        let mut earliest = active_due;
        for key in s.checkout.keys_untracked_ref().skip(1) {
            if let Some(due) = readiness_due(reports, key, now) {
                earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
            }
        }
        earliest
    })
}

fn sync_retry_wake(s: &mut App, now: i64, earliest: Option<i64>, tx: &mut Tx) {
    let Some(due) = earliest else {
        if let Some(armed_wake) = s.kernel.slots.try_untracked(&RETRY_WAKE)
            && armed_wake.replace(RetryWake::Idle) != RetryWake::Idle
        {
            tx.cancel_wake(VIEWED_RETRY_WAKE_KEY);
        }
        return;
    };
    let armed_wake = s.kernel.slots.get_or_default_untracked(&RETRY_WAKE);
    if due > now && armed_wake.get() == RetryWake::Armed(due) {
        return;
    }
    armed_wake.set(RetryWake::Armed(due));
    let delay_ms = u64::try_from(due.saturating_sub(now)).unwrap_or(0);
    tx.wake_after_key(VIEWED_RETRY_WAKE_KEY, Duration::from_millis(delay_ms));
}

/// Each frame on a checked-out server: sends the reports whose retry is due.
pub fn poll_retries(s: &mut App, tx: &mut Tx) {
    if PENDING_RETRY_COUNT.get() == 0 {
        sync_retry_wake(s, 0, None, tx);
        return;
    }
    let now = *s.now_ms;
    let (due_now, earliest) = REPORTS.with_borrow(|reports| {
        reports.collect_due(crate::servers::runtime::active(s), now, same_peer_key)
    });
    let dispatched = !due_now.is_empty();
    for root in due_now {
        dispatch(s, &root, Event::Due { now });
    }
    if PENDING_RETRY_COUNT.get() == 0 {
        sync_retry_wake(s, now, None, tx);
        return;
    }
    let active_due = if dispatched {
        REPORTS.with_borrow(|reports| readiness_due(reports, crate::servers::runtime::active(s), now))
    } else {
        earliest
    };
    let window_due = earliest_window_due(s, active_due, now);
    sync_retry_wake(s, now, window_due, tx);
}

/// Each frame in the window: marks the routed session viewed while the window is focused
/// (`MarkSessionViewed`).
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    poll_retries(s, tx);
    let current = crate::servers::runtime::current();
    // The browser build gets no window focus events; its page is the window.
    // Settings covers the routed session, so leave it unread until Settings closes.
    let focused = (cfg!(target_arch = "wasm32") || s.window.focused) && !s.settings_open() && !s.window.is_settings();
    let (has_session, needs_step, unread) = {
        let session = match &*s.route {
            Route::Session { server, id } if same_peer_key(server, &current) => Some((server, id.as_str())),
            _ => None,
        };
        let needs_step = !s.kernel.slots.untracked(&VIEWING).matches(session, focused, same_peer_key);
        let unread = match session {
            Some((_, id)) if focused => s.session(s.root_of(id)).is_some_and(SessionInfo::unread),
            _ => false,
        };
        (session.is_some(), needs_step, unread)
    };
    let pending = s.kernel.slots.untracked(&VIEWING).has_pending();
    if !needs_step && !unread && !pending {
        return false;
    }
    if !has_session {
        return (needs_step || pending) && s.kernel.slots.get_mut(&VIEWING).step(None, focused, same_peer_key);
    }
    let (server, id) = match &*s.route {
        Route::Session { server, id } => (server.clone(), id.clone()),
        _ => unreachable!(),
    };
    let opened = needs_step && s.kernel.slots.get_mut(&VIEWING).step(Some((&server, &id)), focused, same_peer_key);
    if !focused {
        return opened;
    }
    let root = s.root_of(&id).to_owned();
    if opened {
        // Opening switched the page this frame, and a page switch lands at once: read it next
        // frame, so its row leaves Unread on the list's springs as Mark read's does.
        s.kernel.slots.get_mut(&VIEWING).set_pending(root);
        tx.wake_after(Duration::ZERO);
        return true;
    }
    // Each load opening it brings (its page, a cold or gapped transcript, its first history, a
    // bridge) settles the whole window as it lands, which would cut the row's exit from Unread:
    // wait for them (each landing wakes this poll), and for a frame that doesn't settle or snap.
    let pending_match = s.kernel.slots.untracked(&VIEWING).pending_match(&server, &id, &root, same_peer_key);
    let opening_active = s.opening.as_ref().is_some_and(|o| o.id == id && o.error().is_none());
    if pending_match.is_some() || opening_active {
        let open_failed = s.opening.as_ref().is_some_and(|o| o.id == id && o.error().is_some());
        let loading = !open_failed
            && (opening_active
                || (s.live() && !rune::Tracked::untracked(&s.transcripts).contains_key(&id))
                || s.launch.cold_transcripts.contains_key(&id)
                || s.transcript_edits.has_unhealed_gap(&id)
                || s.pages.awaiting_settle(&id));
        if loading || tx.commit.lands() || tx.commit.snaps() {
            if pending_match == Some(true) {
                s.kernel.slots.get_mut(&VIEWING).set_pending(root);
            }
            if !loading {
                tx.wake_after(Duration::ZERO);
            }
            return false;
        }
    }
    let cleared_open = pending && s.kernel.slots.get_mut(&VIEWING).take_pending(&server, &id, &root, same_peer_key);
    let unread = if cleared_open { s.session(&root).is_some_and(SessionInfo::unread) } else { unread };
    if unread {
        mark(s, &id);
    } else if cleared_open {
        crate::notifications::seen(s, &root);
    }
    cleared_open || unread
}
