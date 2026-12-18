//! What this window's user has seen, reported to the server so every client clears its unread
//! dot (`POST /api/session/:id/view`), as Desktop's `MarkSessionViewed`
//! (`packages/app/src/session/route.tsx`) and its per-root report
//! (`packages/app/src/shell/notifications/{notification.tsx,machine.ts}`) do.
//!
//! Viewed state is shared by every client, so only a focused window reports what its user has
//! seen. The routed session's root is reported whenever it has an idle mark it isn't viewed up
//! to, so a run finishing while it stays open is reported too.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::Duration;

use opencode_kernel::Slot;
use opencode_kit::client::{Ticket, TicketKind, Write};
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
use rune::Tx;
use rustc_hash::FxHashMap;

use crate::servers::runtime::same_peer_key;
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
    /// Routed to `(server, session)`, but the window isn't focused or manual unread marks aren't loaded.
    Waiting { server: ServerKey, session: String },
    /// Viewed; `pending_root` holds the root waiting for its post-open read once loads settle.
    Viewed { server: ServerKey, session: String, pending_root: Option<String> },
}

impl Viewing {
    fn same(srv: &ServerKey, id: &str, target: (&ServerKey, &str)) -> bool {
        id == target.1 && same_peer_key(srv, target.0)
    }

    fn has_pending(&self) -> bool {
        matches!(self, Viewing::Viewed { pending_root: Some(_), .. })
    }

    /// `Some(needs_rekey)` when a pending post-open read matches `(server, id)` or `root`.
    fn pending_match(&self, server: &ServerKey, id: &str, root: &str) -> Option<bool> {
        match self {
            Viewing::Viewed { server: sv, session: sid, pending_root: Some(r) }
                if same_peer_key(sv, server) && (r == root || r == id || sid.as_str() == id) =>
            {
                Some(r != root)
            }
            _ => None,
        }
    }

    fn set_pending(&mut self, root: String) {
        if let Viewing::Viewed { pending_root, .. } = self {
            *pending_root = Some(root);
        }
    }

    fn take_pending(&mut self, server: &ServerKey, id: &str, root: &str) -> bool {
        if let Viewing::Viewed { server: sv, session: sid, pending_root } = self {
            return pending_root
                .take()
                .is_some_and(|r| same_peer_key(sv, server) && (r == root || r == id || sid.as_str() == id));
        }
        false
    }

    /// Read-only check matching [`Self::step`]: `true` when `step` would leave `self` unchanged.
    fn matches(&self, target: Option<(&ServerKey, &str)>, focused: bool, ready: bool) -> bool {
        match (self, target) {
            (Viewing::Nothing, None) => true,
            (Viewing::Viewed { server, session, .. }, Some(t)) => Self::same(server, session, t),
            (Viewing::Waiting { server, session }, Some(t)) => Self::same(server, session, t) && !(focused && ready),
            _ => false,
        }
    }

    /// `transitionSessionViewed`: `true` when the session has just been viewed.
    fn step(&mut self, target: Option<(&ServerKey, &str)>, focused: bool, ready: bool) -> bool {
        let Some((server, session)) = target else {
            *self = Viewing::Nothing;
            return false;
        };
        match self {
            Viewing::Viewed { server: sv, session: s, .. } if Self::same(sv, s, (server, session)) => false,
            _ if focused && ready => {
                *self = Viewing::Viewed { server: server.clone(), session: session.to_owned(), pending_root: None };
                true
            }
            Viewing::Waiting { server: sv, session: s } if Self::same(sv, s, (server, session)) => false,
            _ => {
                *self = Viewing::Waiting { server: server.clone(), session: session.to_owned() };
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
    /// Exact count of entries in `REPORTS` whose `Report::due()` is `Some(_)`.
    static PENDING_RETRY_COUNT: Cell<usize> = const { Cell::new(0) };
}

fn dec_pending_retry() {
    let count = PENDING_RETRY_COUNT.get();
    debug_assert!(count > 0);
    PENDING_RETRY_COUNT.set(count.saturating_sub(1));
}

fn adjust_pending_retry(was_due: bool, is_due: bool) {
    match (was_due, is_due) {
        (false, true) => PENDING_RETRY_COUNT.set(PENDING_RETRY_COUNT.get() + 1),
        (true, false) => dec_pending_retry(),
        _ => {}
    }
}

fn dispatch(s: &mut App, root: &str, event: Event) {
    let server = crate::servers::runtime::active(s).clone();
    let (key, effect) = REPORTS.with_borrow_mut(|reports| {
        #[cfg(not(target_arch = "wasm32"))]
        let key = (server, root.to_owned());
        #[cfg(target_arch = "wasm32")]
        let key = {
            let mut k = (server, root.to_owned());
            if !reports.contains_key(&k)
                && let Some((found, _)) = reports.keys().find(|(srv, r)| r == root && same_peer_key(srv, &k.0))
            {
                k.0 = found.clone();
            }
            k
        };
        let entry = reports.entry(key.clone()).or_insert(Report::Unreported { attempt: 0 });
        let was_due = entry.due().is_some();
        let effect = entry.step(event);
        adjust_pending_retry(was_due, entry.due().is_some());
        (key, effect)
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
                if reports.remove(&key).is_some_and(|r| r.due().is_some()) {
                    dec_pending_retry();
                }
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

/// Bounded per-`Tracked::id(&sessions)` capacity for UI-thread-shared `.viewed`-only bump counts.
const MAX_VIEWED_BUMP_CELLS: usize = 128;

thread_local! {
    /// Per-`Tracked::id(&sessions)` counter of pure `SessionInfo.viewed`-only version bumps so
    /// plugin `Sessions.Changed` / `Dep::Sessions` sweeps (which never read `.viewed`) stay warm
    /// across `session_viewed::mark` and `"session.viewed"` SSE echoes while still advancing on
    /// every other `sessions` mutation or server checkout swap.
    static VIEWED_BUMPS: RefCell<VecDeque<(u64, u64, u64)>> = const { RefCell::new(VecDeque::new()) };
}

fn record_viewed_only_bump(id: u64, before: u64, after: u64) {
    let delta = after.wrapping_sub(before);
    if delta == 0 {
        return;
    }
    VIEWED_BUMPS.with_borrow_mut(|entries| {
        if let Some(pos) = entries.iter().position(|(cid, _, _)| *cid == id) {
            let (_, last_ver, bumps) = &mut entries[pos];
            if before < *last_ver {
                entries.swap_remove_back(pos);
            } else {
                *last_ver = after;
                *bumps = bumps.wrapping_add(delta);
            }
        } else {
            if entries.len() >= MAX_VIEWED_BUMP_CELLS {
                entries.pop_front();
            }
            entries.push_back((id, after, delta));
        }
    });
}

enum ViewedVersionLookup {
    Hit(u64),
    Stale(usize),
    Miss,
}

/// Effective `(Tracked::id, version)` of `app.sessions` with pure `.viewed`-only bumps subtracted.
/// Any non-`.viewed` mutation advances the returned version; server swaps change `Tracked::id`.
pub(crate) fn sessions_version_excluding_viewed(app: &App) -> (u64, u64) {
    let id = rune::Tracked::id(&app.sessions);
    let ver = rune::Tracked::version(&app.sessions);
    let lookup = VIEWED_BUMPS.with_borrow(|entries| {
        let Some(pos) = entries.iter().position(|(cid, _, _)| *cid == id) else {
            return ViewedVersionLookup::Miss;
        };
        let (_, last_ver, bumps) = entries[pos];
        if ver >= last_ver {
            ViewedVersionLookup::Hit(ver.wrapping_sub(bumps))
        } else {
            ViewedVersionLookup::Stale(pos)
        }
    });
    match lookup {
        ViewedVersionLookup::Hit(effective) => (id, effective),
        ViewedVersionLookup::Stale(pos) => {
            VIEWED_BUMPS.with_borrow_mut(|entries| {
                entries.swap_remove_back(pos);
            });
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
    let Some(idle) = s.session(&root).filter(|i| i.unread()).and_then(|i| i.idle.get()) else { return };
    let cell_id = rune::Tracked::id(&s.sessions);
    let before = rune::Tracked::version(&s.sessions);
    for info in s.sessions.iter_mut().filter(|i| i.id == root) {
        info.viewed = opencode_kit::model::OptTimestamp::some(idle);
    }
    let after = rune::Tracked::version(&s.sessions);
    crate::session_cost::record_non_cost_lineage_bump(s, cell_id, before, after);
    record_viewed_only_bump(cell_id, before, after);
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
        reports.retain(|(srv, sid), report| {
            let keep = matches!(report, Report::Reporting { .. })
                || (keep_server(srv) && (matches!(report, Report::Failed { .. }) || keep_session(sid)));
            if !keep && report.due().is_some() {
                dec_pending_retry();
            }
            keep
        });
        if reports.is_empty() {
            if reports.capacity() > 0 {
                reports.shrink_to_fit();
            }
        } else if reports.capacity() > reports.len().max(16).saturating_mul(2) {
            let len = reports.len();
            reports.shrink_to(len);
        }
    });
}

/// Approximate heap bytes retained by UI-thread `REPORTS` and `VIEWED_BUMPS`.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    let reports_bytes = REPORTS.with(|cell| {
        let Ok(reports) = cell.try_borrow() else { return 0 };
        let mut total = reports
            .capacity()
            .saturating_mul(size_of::<(ServerKey, String)>() + size_of::<Report>() + 1);
        for (_, sid) in reports.keys() {
            total = total.saturating_add(sid.capacity());
        }
        total
    });
    let bumps_bytes = VIEWED_BUMPS.with(|cell| {
        cell.try_borrow()
            .map_or(0, |b| b.capacity().saturating_mul(size_of::<(u64, u64, u64)>()))
    });
    reports_bytes.saturating_add(bumps_bytes)
}

/// Clears window [`VIEWING`] state and shared `REPORTS` entries for `server` (or an aliased peer).
pub(crate) fn forget_server(app: &mut App, server: &ServerKey) {
    let clear_viewing = app.kernel.slots.try_untracked(&VIEWING).is_some_and(|v| match v {
        Viewing::Nothing => false,
        Viewing::Waiting { server: sv, .. } | Viewing::Viewed { server: sv, .. } => same_peer_key(sv, server),
    });
    if clear_viewing {
        let _ = app.kernel.slots.get_mut(&VIEWING).step(None, false, false);
    }
    REPORTS.with_borrow_mut(|reports| {
        let before = reports.len();
        reports.retain(|(k, _), report| {
            let keep = !same_peer_key(k, server);
            if !keep && report.due().is_some() {
                dec_pending_retry();
            }
            keep
        });
        if reports.len() != before {
            if reports.is_empty() && reports.capacity() > 0 {
                reports.shrink_to_fit();
            } else if reports.capacity() > reports.len().max(16).saturating_mul(2) {
                let len = reports.len();
                reports.shrink_to(len);
            }
        }
    });
}

/// The server answers again: reports that gave up while it was away go again.
pub fn connected(s: &mut App) {
    let server = crate::servers::runtime::active(s).clone();
    let roots: Vec<String> = REPORTS.with_borrow(|reports| reports.keys().filter(|(k, _)| same_peer_key(k, &server)).map(|(_, r)| r.clone()).collect());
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
    if PENDING_RETRY_COUNT.get() == 0 {
        return ParkedReadiness::Idle;
    }
    REPORTS.with_borrow(|reports| {
        let mut earliest: Option<i64> = None;
        for ((k, _), r) in reports {
            if same_peer_key(k, server) && let Some(due) = r.due() {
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
    if PENDING_RETRY_COUNT.get() == 0 {
        if RETRY_WAKE.get() != RetryWake::Idle {
            RETRY_WAKE.set(RetryWake::Idle);
        }
        return;
    }
    let server = crate::servers::runtime::active(s);
    let now = *s.now_ms;
    let mut due_now: Vec<String> = Vec::new();
    let mut earliest: Option<i64> = None;
    REPORTS.with_borrow(|reports| {
        for ((k, root), r) in reports {
            if same_peer_key(k, server) && let Some(due) = r.due() {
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
            Route::Session { server, id } if same_peer_key(server, &current) => Some((server, id.as_str())),
            _ => None,
        };
        let needs_step = !s.kernel.slots.untracked(&VIEWING).matches(session, focused, ready);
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
        return (needs_step || pending) && s.kernel.slots.get_mut(&VIEWING).step(None, focused, ready);
    }
    let (server, id) = match &*s.route {
        Route::Session { server, id } => (server.clone(), id.clone()),
        _ => unreachable!(),
    };
    let opened = needs_step && s.kernel.slots.get_mut(&VIEWING).step(Some((&server, &id)), focused, ready);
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
    let pending_match = s.kernel.slots.untracked(&VIEWING).pending_match(&server, &id, &root);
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
    let cleared_open = pending && s.kernel.slots.get_mut(&VIEWING).take_pending(&server, &id, &root);
    if cleared_open {
        crate::session_menu::unread::set(s, &current, &root, false);
    }
    let unread = if cleared_open { s.session(&root).is_some_and(SessionInfo::unread) } else { unread };
    if unread {
        mark(s, &id);
    } else if cleared_open {
        crate::notifications::seen(s, &root);
    }
    cleared_open || unread
}
