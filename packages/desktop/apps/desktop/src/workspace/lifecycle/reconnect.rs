//! A lost link after the app has connected: the event stream dropped, went silent past
//! [`STREAM_IDLE`], or a read or write failed on the way (a timeout, a refusal). Everything stays
//! on screen; once it has lasted [`QUIET`] a quiet session header label says so, and it leaves
//! the moment the server answers again (`Incoming::Reconnected` also resyncs). The stream thread
//! in `opencode_kit::client` retries on its own with backoff.
//!
//! One [`Link`] per server (`opencode_kit::servers::link`), many at once (`Links`), as OpenCode
//! Desktop keeps one event stream and one sync state per server
//! (`packages/app/src/runtime/server/server-sync/machine.ts`: `idle | disconnected |
//! awaiting-handshake | live`, and `packages/client/src/solid/connection.ts`). What the stream,
//! the other calls, the launch, the health probe and the OS say steps it; the header reads it.
//! Desktop shows nothing while a server is away; the header label is Kit's (`motion_gate` ALLOW).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use opencode_kit::client::Request;
use opencode_kit::model::{Message, Part, ToolStatus};
use opencode_kit::servers::link::{Event, Link};
use rune::{Tx, WakeKey, time::Instant};

use crate::{App, Route, Source};

/// A short drop says nothing; the stream thread retries after 1 s (official `reconnectDelay`).
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub const QUIET: f64 = opencode_kit::servers::link::QUIET;
/// Reopen after silence (`defaultIdleTimeout = 45_000`, `connection.ts:35`); tolerates two 15 s keepalives.
pub const STREAM_IDLE: Duration = Duration::from_secs(45);
const ACTIVE_RETRY_MIN: f64 = 0.25;
const ACTIVE_RETRY_MAX: f64 = 4.0;
const INDEX_RETRY_MAX: f64 = 2.0;
const IN_FLIGHT_LEASE: Duration = Duration::from_secs(30);
/// Even ASCII `WakeKey`s (LSB `0`): `act`/`ses`/`prj` retry backoff and `idl` `Link` grace ticks.
const RECONNECT_ACT_WAKE_KEY: WakeKey = WakeKey::new(0x7263_6e5f_6163_7430); // b"rcn_act0"
const RECONNECT_SES_WAKE_KEY: WakeKey = WakeKey::new(0x7263_6e5f_7365_7330); // b"rcn_ses0"
const RECONNECT_PRJ_WAKE_KEY: WakeKey = WakeKey::new(0x7263_6e5f_7072_6a30); // b"rcn_prj0"
const RECONNECT_IDL_WAKE_KEY: WakeKey = WakeKey::new(0x7263_6e5f_6964_6c30); // b"rcn_idl0"
const RETRY_WAKE_KEYS: [WakeKey; 3] = [RECONNECT_ACT_WAKE_KEY, RECONNECT_SES_WAKE_KEY, RECONNECT_PRJ_WAKE_KEY];

enum FetchSync<P = ()> {
    Idle { synced: bool },
    InFlight { payload: P, epoch: u64, started_at: Instant, owner: u64, attempts: u32, synced: bool },
    Retry { due: Instant, attempts: u32, synced: bool },
}

impl<P: Default> Default for FetchSync<P> { fn default() -> Self { Self::Idle { synced: false } } }

impl<P: Default> FetchSync<P> {
    fn synced(&self) -> bool {
        match *self {
            Self::Idle { synced } | Self::InFlight { synced, .. } | Self::Retry { synced, .. } => synced,
        }
    }

    fn start(&mut self, reset: bool, send: bool, owner: u64, now: Instant, next_epoch: impl FnOnce() -> u64) -> Option<u64> {
        let prev_synced = !reset && self.synced();
        if !send {
            if reset { *self = Self::Idle { synced: false }; }
            return None;
        }
        let attempts = match *self {
            Self::InFlight { started_at, .. } if !reset && now.saturating_duration_since(started_at) < IN_FLIGHT_LEASE => return None,
            Self::Retry { attempts, .. } if !reset => attempts,
            _ => 0,
        };
        let epoch = next_epoch();
        *self = Self::InFlight { payload: P::default(), epoch, started_at: now, owner, attempts, synced: prev_synced };
        Some(epoch)
    }

    fn matches_epoch(&self, epoch: u64) -> bool { matches!(*self, Self::InFlight { epoch: cur, .. } if cur == epoch) }

    fn settle(&mut self) -> P {
        match std::mem::replace(self, Self::Idle { synced: true }) {
            Self::InFlight { payload, .. } => payload,
            _ => P::default(),
        }
    }

    fn abandon(&mut self, mark_synced: bool) { *self = Self::Idle { synced: mark_synced || self.synced() }; }
    fn retry_due(&self) -> Option<Instant> { match *self { Self::Retry { due, .. } => Some(due), _ => None } }

    fn failed(&mut self, now: Instant, max_shift: u32, max_delay: f64) -> Instant {
        let attempts = match *self {
            Self::InFlight { attempts, .. } | Self::Retry { attempts, .. } => attempts,
            Self::Idle { .. } => 0,
        };
        let delay = Duration::from_secs_f64((ACTIVE_RETRY_MIN * f64::from(1u32 << attempts.min(max_shift))).min(max_delay));
        let due = now + delay;
        *self = Self::Retry { due, attempts: attempts.saturating_add(1), synced: self.synced() };
        due
    }

    fn release_owner(&mut self, token: u64, now: Instant) -> bool {
        match *self {
            Self::InFlight { owner, attempts, synced, .. } if owner == token => {
                *self = Self::Retry { due: now, attempts, synced };
                true
            }
            _ => false,
        }
    }

    fn is_armed(&self) -> bool { !matches!(self, Self::Idle { .. }) }
    fn is_due(&self, now: Instant) -> bool {
        match *self {
            Self::Retry { due, .. } => now >= due,
            Self::InFlight { started_at, .. } => now.saturating_duration_since(started_at) >= IN_FLIGHT_LEASE,
            Self::Idle { .. } => false,
        }
    }
}

/// Sync state of `GET /api/session/active` and coalesced shared reconnect index reads (`Sessions`,
/// `Projects`) for one server (`packages/client/src/solid/data.ts:783-807`).
#[derive(Default)]
pub struct ActiveSync {
    active: FetchSync<HashMap<String, bool>>,
    sessions: FetchSync,
    projects: FetchSync,
    /// Monotonic dispatch generation stamped onto `Request::Sessions` and `Request::Active`
    /// so post-gap resyncs ignore pre-gap in-flight replies even when a pre-gap read fails.
    epoch: u64,
    /// Monotonic generation stamped onto `Request::Projects` and the minimum accepted reply.
    projects_sent: std::sync::atomic::AtomicU64,
    projects_floor: u64,
}

impl ActiveSync {
    pub fn synced(&self) -> bool { self.active.synced() }
    pub(crate) fn current_epoch(&self) -> u64 { self.epoch }
    pub(crate) fn next_projects_epoch(&self) -> u64 { self.projects_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1) }
    pub(crate) fn note_projects_opened(&mut self) { self.projects_floor = self.next_projects_epoch(); self.projects.settle(); }
    pub fn mark_boot_synced(&mut self) { let _ = self.active.settle(); }

    pub fn absorb(&mut self, from: ActiveSync) {
        if !self.synced() && from.synced() && !matches!(self.active, FetchSync::InFlight { .. }) {
            let _ = self.active.settle();
        }
    }

    pub fn note_execution(&mut self, sid: &str, started: bool) {
        if let FetchSync::InFlight { payload, .. } = &mut self.active {
            payload.insert(sid.to_owned(), started);
        }
    }

    pub fn landed(&mut self, epoch: u64) -> Option<HashMap<String, bool>> {
        self.active.matches_epoch(epoch).then(|| self.active.settle())
    }

    pub fn sessions_landed(&mut self, epoch: u64) -> bool {
        if epoch == 0 { return !matches!(self.sessions, FetchSync::InFlight { .. }); }
        if !self.sessions.matches_epoch(epoch) { return false; }
        self.sessions.settle();
        true
    }

    pub fn projects_landed(&mut self, epoch: u64) -> bool {
        if epoch < self.projects_floor { return false; }
        self.projects_floor = epoch;
        if !matches!(self.projects, FetchSync::InFlight { epoch: cur, .. } if cur > epoch) { self.projects.settle(); }
        true
    }

    pub(crate) fn release_owner(&mut self, token: u64) -> bool {
        let now = Instant::now();
        self.active.release_owner(token, now)
            | self.sessions.release_owner(token, now)
            | self.projects.release_owner(token, now)
    }

    fn any_armed(&self) -> bool { self.active.is_armed() || self.sessions.is_armed() || self.projects.is_armed() }
    fn any_due(&self, now: Instant) -> bool { self.active.is_due(now) || self.sessions.is_due(now) || self.projects.is_due(now) }
    fn retry_dues(&self) -> [Option<Instant>; 3] { [self.active.retry_due(), self.sessions.retry_due(), self.projects.retry_due()] }
}

/// Requests `/api/session/active`, collapsing duplicate in-flight reads while tracking concurrent
/// SSE execution deltas (`data.ts:783-807`).
pub fn request_active(s: &mut App, reset_synced: bool) {
    let live = matches!(&*s.source, Source::Live { requests: Some(_), .. });
    let owner = crate::windows::peer::token(s);
    let sync = &mut s.stops.active_sync;
    if let Some(epoch) = sync.active.start(reset_synced, live, owner, Instant::now(), || { sync.epoch = sync.epoch.wrapping_add(1); sync.epoch })
        && let Source::Live { requests: Some(r), .. } = &*s.source
    {
        r.send(Request::Active { epoch }).ok();
    }
}

/// Requests `/api/session` and `/api/project` on stream open or reconnect, collapsing in-flight reads.
pub fn request_shared(s: &mut App, reset: bool) {
    if !matches!(&*s.source, Source::Live { requests: Some(_), .. }) {
        return;
    }
    let (owner, now, sync) = (crate::windows::peer::token(s), Instant::now(), &mut s.stops.active_sync);
    let sessions_epoch = sync.sessions.start(reset, true, owner, now, || { sync.epoch = sync.epoch.wrapping_add(1); sync.epoch });
    let projects_epoch = sync.projects.start(reset, true, owner, now, || sync.projects_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1));
    if let Source::Live { requests: Some(r), .. } = &*s.source {
        if let Some(epoch) = sessions_epoch { r.send(Request::Sessions { epoch }).ok(); }
        if let Some(epoch) = projects_epoch { r.send(Request::Projects { epoch }).ok(); }
    }
}

#[derive(Default)]
struct RetryWakes { due: [HashMap<ServerId, Instant>; 3], armed: [Option<(Instant, f64)>; 3] }

/// Arms the earliest pending retry deadline across servers for `RETRY_WAKE_KEYS[idx]`, or cancels it.
fn sync_retry_slot(s: &App, idx: usize, due: Option<Instant>, now: Instant, tx: &mut Tx, prune_other: bool) {
    let links = rune::Tracked::untracked(&s.services.server_links);
    let (bit, mask) = (1u8 << idx, links.wake_mask.get());
    if due.is_none() && mask & bit == 0 { return; }
    let (srv, clock) = (s.checkout.active_untracked().as_str(), tx.clock());
    let mut rw = links.retry_wakes.borrow_mut();
    let map = &mut rw.due[idx];
    match due {
        Some(d) => if let Some(v) = map.get_mut(srv) { *v = d; } else { map.insert(srv.to_owned(), d); },
        None => { map.remove(srv); }
    }
    if prune_other { map.retain(|k, d| k.as_str() == srv || *d > now); }
    let Some(d) = map.values().copied().min() else {
        rw.armed[idx] = None; links.wake_mask.set(mask & !bit); drop(rw); tx.cancel_wake(RETRY_WAKE_KEYS[idx]); return;
    };
    if rw.armed[idx].is_some_and(|(inst, clk)| inst == d && clock.is_finite() && clock + 0.005 < clk) { return; }
    let delay = d.saturating_duration_since(now); rw.armed[idx] = Some((d, clock + delay.as_secs_f64()));
    links.wake_mask.set(mask | bit); drop(rw); tx.wake_after_key(RETRY_WAKE_KEYS[idx], delay);
}
fn sync_retry_wakes(s: &App, live: bool, now: Instant, tx: &mut Tx, prune_other: bool) {
    let dues = if live { rune::Tracked::untracked(&s.stops).active_sync.retry_dues() } else { [None; 3] };
    for (idx, due) in dues.into_iter().enumerate() { sync_retry_slot(s, idx, due, now, tx, prune_other); }
}
/// Reconciles the checked-out server's retry wakes (including parked drains) without pruning others.
pub(crate) fn sync_current_retry_wakes(s: &App, tx: &mut Tx) {
    if rune::Tracked::untracked(&s.services.server_links).wake_mask.get() & 7 == 0 { return; }
    sync_retry_wakes(s, matches!(rune::Tracked::untracked(&s.source), Source::Live { requests: Some(_), .. }), Instant::now(), tx, false);
}

/// Records `Request::Active` failure for the current in-flight `epoch`; ignores stale pre-gap failures.
pub fn active_failed(s: &mut App, e: &opencode_kit::wire_error::WireError, epoch: u64, tx: &mut Tx) {
    if !rune::Tracked::untracked(&s.stops).active_sync.active.matches_epoch(epoch) { return; }
    call_failed(s, e, tx);
    let now = Instant::now();
    let due = if e.transient() { Some(s.stops.active_sync.active.failed(now, 4, ACTIVE_RETRY_MAX)) } else { s.stops.active_sync.active.abandon(true); None };
    sync_retry_slot(s, 0, due, now, tx, false);
}

/// Handles `Request::Sessions`/`Projects` failures for the matching in-flight `epoch` (`true` = handled).
pub fn shared_failed(s: &mut App, e: &opencode_kit::wire_error::WireError, epoch: u64, is_sessions: bool, tx: &mut Tx) -> bool {
    let sync = &rune::Tracked::untracked(&s.stops).active_sync;
    let slot_ref = if is_sessions { &sync.sessions } else { &sync.projects };
    if !slot_ref.matches_epoch(epoch) {
        let ad_hoc = if is_sessions { epoch == 0 } else { epoch >= sync.projects_floor && !matches!(slot_ref, FetchSync::InFlight { epoch: cur, .. } if epoch < *cur) };
        if !ad_hoc { return true; }
        if matches!(slot_ref, FetchSync::InFlight { .. }) { call_failed(s, e, tx); return false; }
    }
    call_failed(s, e, tx);
    let (idx, slot) = if is_sessions { (1, &mut s.stops.active_sync.sessions) } else { (2, &mut s.stops.active_sync.projects) };
    let now = Instant::now();
    let due = e.transient().then(|| slot.failed(now, 3, INDEX_RETRY_MAX));
    if due.is_none() { slot.abandon(false); }
    sync_retry_slot(s, idx, due, now, tx, false);
    due.is_some()
}

/// A server's key (`opencode_kit::servers::ServerKey`'s text: `"sidecar"`, an address, `wsl:…`).
pub type ServerId = String;

/// After a reconnect, the subagents read again: their step logs give way to the fresh page when
/// it lands, and the next list of running sessions may name subagents that started meanwhile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatchUp {
    #[default]
    Idle,
    /// The next list of running sessions is read for subagents that started while away.
    AwaitingActive,
}

/// Outage duration past which `Incoming::Reconnected` refreshes all picker catalogs (recovering
/// from server restarts or config changes while keeping brief transient reconnects lean).
const CATALOG_REFRESH_OUTAGE_SECS: f64 = 30.0;

/// Every server's link (`opencode_kit::servers::link`), many at once, and post-reconnect catch-up.
#[derive(Default)]
pub struct Links {
    /// Each server's link that isn't online; one not listed is.
    states: HashMap<ServerId, Link>,
    /// Servers with an open `/api/event` SSE handshake that has not dropped, failed auth, or gone unanswered.
    stream_open: HashSet<ServerId>,
    /// Earliest `/api/event` drop timestamp per server (cleared on `StreamUp`) for the 30 s catalog refresh.
    stream_down_since: HashMap<ServerId, f64>,
    /// Last reported server version per server, to detect restarts on reconnect.
    server_versions: HashMap<ServerId, String>,
    /// What the launch and the health probe last said of each server, as the link last heard it.
    heard: HashMap<ServerId, Probe>,
    catch_up: HashMap<ServerId, CatchUp>,
    /// Subagents whose pages were asked for again after a reconnect, by server.
    refreshing: HashMap<ServerId, HashSet<String>>,
    /// Cached `(health, healthy_probe, runtime, checkout, launch, links)` versions for `probed()`.
    probe_stamp: Cell<Option<(u64, u64, u64, u64, u64, u64)>>,
    retry_wakes: RefCell<RetryWakes>,
    /// Bit `0..=2`: armed `RETRY_WAKE_KEYS`; bit `3`: armed `RECONNECT_IDL_WAKE_KEY` (cleared only in `poll`).
    wake_mask: Cell<u8>,
}

impl Links {
    /// Server `server`'s link as the header tells it.
    pub fn state(&self, server: &str) -> Link { self.states.get(server).cloned().unwrap_or(Link::Online) }
    /// A server that leaves this window forgets its link.
    pub fn forget(&mut self, server: &str) {
        self.states.remove(server); self.stream_open.remove(server); self.stream_down_since.remove(server);
        self.server_versions.remove(server); self.heard.remove(server); self.catch_up.remove(server);
        self.refreshing.remove(server);
        for map in &mut self.retry_wakes.get_mut().due { map.remove(server); }
    }
}

fn link_wake_at(link: &Link) -> Option<f64> {
    match *link {
        Link::Reopening { since, shown: false } | Link::Suspect { since, shown: false } => Some(since + opencode_kit::servers::link::QUIET),
        Link::Suspect { since, shown: true } => Some(since + opencode_kit::servers::link::SUSPECT_FOR),
        _ => None,
    }
}

fn sync_link_wake(links: &Links, tx: &mut Tx) {
    let mask = links.wake_mask.get();
    if let Some(at) = links.states.values().filter_map(link_wake_at).filter(|d| d.is_finite()).reduce(f64::min) {
        links.wake_mask.set(mask | 8);
        tx.wake_at_key(RECONNECT_IDL_WAKE_KEY, at);
    } else if mask & 8 != 0 { tx.cancel_wake(RECONNECT_IDL_WAKE_KEY); }
}

/// The server the window is checked out on (`servers::runtime`): the key the stream's lines and
/// replies it takes now come under.
fn server_of(s: &App) -> Option<ServerId> {
    crate::launch::window_server(s)
}

/// Steps server `server`'s link (`opencode_kit::servers::link`) and carries out what it asks.
pub fn step_link(s: &mut App, server: &str, event: opencode_kit::servers::link::Event, tx: &mut Tx) -> bool {
    use opencode_kit::servers::link::Effect;
    let mut state = s.services.server_links.state(server);
    let (was_online, was_ticking) = (state == Link::Online, state.ticks());
    let was_streaming = was_online && s.services.server_links.stream_open.contains(server);
    let was_signed_out = matches!(state, Link::SignedOut);
    let opened = matches!(event, Event::StreamUp);
    let stream_down = matches!(event, Event::StreamDown { .. });
    let call_intercepted = matches!(event, Event::CallIntercepted { .. });
    let probe_failed = matches!(event, Event::Unauthorized | Event::Unreachable { .. });
    let link_failed = stream_down || call_intercepted || matches!(event, Event::Unanswered { .. } | Event::NetworkChanged | Event::CallFailed { .. } | Event::FirstReadsSlow { .. });
    let stream_closed = probe_failed || matches!(event, Event::StreamDown { .. } | Event::Unanswered { .. });
    let effects = state.step(event);
    let signed_out = matches!(state, Link::SignedOut);
    if opened {
        s.services.server_links.stream_open.insert(server.to_owned());
        s.services.server_links.stream_down_since.remove(server);
    } else if stream_closed
        || (!call_intercepted
            && matches!(state, Link::Connecting | Link::Offline { .. } | Link::SignedOut | Link::Incompatible | Link::Intercepted { .. }))
    {
        s.services.server_links.stream_open.remove(server);
    }
    if !opened && !call_intercepted && let Link::Reopening { since, .. } | Link::Offline { since, .. } | Link::Intercepted { since } = state { s.services.server_links.stream_down_since.entry(server.to_owned()).or_insert(since); }
    let key = opencode_kit::servers::ServerKey::new(server);
    let (online_now, is_ticking) = (state == Link::Online, state.ticks());
    let streaming_now = online_now && s.services.server_links.stream_open.contains(server);
    if online_now {
        s.services.server_links.states.remove(server);
    } else {
        if (link_failed || probe_failed) && let Some(b) = crate::servers::health::settled_healthy(&key) {
            let cur = s.services.server_links.heard.get(server).copied().unwrap_or(Probe::Unknown);
            if !matches!(cur, Probe::Answering(a) if a >= b) && (link_failed || matches!(cur, Probe::Unknown | Probe::Answering(_))) { s.services.server_links.heard.insert(server.to_owned(), Probe::Answering(b)); }
        }
        if s.services.server_links.states.get(server) != Some(&state) { s.services.server_links.states.insert(server.to_owned(), state); }
    }
    // `health::streaming` requires an open `/api/event` SSE stream AND `Link::Online` so `/api/info` polling never stands down without SSE.
    if opened || stream_closed || was_streaming != streaming_now { crate::servers::health::streaming(s, &key, streaming_now, tx); }
    if stream_down && signed_out && !was_signed_out && !was_streaming { crate::servers::health::nudge(s, &key, tx); }
    let (mut changed, mut had_wake) = (false, false);
    for effect in effects {
        match effect {
            Effect::Repaint => { tx.instant(); changed = true; }
            Effect::WakeAt(_) => had_wake = true,
            Effect::Reconnect => { opencode_kit::client::Server::wake_reconnects(); crate::servers::health::nudge(s, &key, tx); }
        }
    }
    if had_wake || was_ticking || is_ticking { sync_link_wake(rune::Tracked::untracked(&s.services.server_links), tx); }
    if !was_online && online_now && crate::servers::runtime::active(s).as_str() == server { s.pump_outbox(); }
    changed
}

/// Server `server`'s link as the header tells it.
pub fn link_of(s: &App, server: &str) -> Link {
    s.services.server_links.state(server)
}

/// Arms the per-server stream-gap barrier and pre-gap anchors for every resident transcript so
/// deltas arriving after an SSE drop, unanswered check, or lifecycle resync wait for whole-text
/// reconciliation and cannot mask missed messages before a newest-page bridge.
pub fn arm_stream_gaps(s: &mut App) {
    let transcripts = rune::Tracked::untracked(&s.transcripts);
    if !transcripts.is_empty() {
        s.transcript_edits.arm_stream_gaps(transcripts);
    }
}

/// Records the server's currently reported version on `Incoming::Opened` so later reconnects can
/// detect a genuine server restart / version change.
pub fn note_server_version(s: &mut App, server: &opencode_kit::servers::ServerKey) {
    if let Some(ver) = opencode_servers::health::version(crate::servers::health::get(server).as_ref()) {
        s.services.server_links.server_versions.insert(server.as_str().to_owned(), ver.to_owned());
    }
}

/// Whether `Incoming::Reconnected` should run a full `picker_reads::refresh` instead of the lean
/// `ensure_active` path: true after a prolonged outage, offline/auth/proxy recovery, server
/// version change, or when loaded models/providers are empty.
pub fn should_refresh_catalogs(s: &mut App, server: &opencode_kit::servers::ServerKey) -> bool {
    let link = link_of(s, server.as_str());
    let prolonged_or_hard = matches!(
        link,
        Link::Offline { .. } | Link::SignedOut | Link::Intercepted { .. } | Link::Incompatible
    ) || matches!(link, Link::Reopening { since, .. } if *s.clock - since >= CATALOG_REFRESH_OUTAGE_SECS)
        || s.services.server_links.stream_down_since.get(server.as_str()).is_some_and(|&since| *s.clock - since >= CATALOG_REFRESH_OUTAGE_SECS);
    let version_changed = match opencode_servers::health::version(crate::servers::health::get(server).as_ref()) {
        Some(ver) => {
            let prev = s.services.server_links.server_versions.insert(server.as_str().to_owned(), ver.to_owned());
            prev.is_some_and(|old| old != ver)
        }
        None => false,
    };
    let empty_catalog = s.composer_ext.pickers.catalog.models.is_empty()
        || s.provider_infos(None).is_some_and(<[_]>::is_empty);
    prolonged_or_hard || version_changed || empty_catalog
}

/// The event stream dropped or failed to open (`Incoming::StreamDown`), with its typed error.
pub fn stream_down(s: &mut App, e: opencode_kit::wire_error::WireError, tx: &mut Tx) {
    crate::start_location::cancel_pending_new_session_for_current(s);
    s.stream_lost();
    let Some(server) = server_of(s) else { return };
    let now = *s.clock;
    // What was mid-text when it dropped grows again only from whole text (the barrier).
    arm_stream_gaps(s);
    *s.diag.status = e.to_string();
    step_link(s, &server, Event::StreamDown { now, error: Some(e) }, tx);
}

/// After a network change or a wake, the server didn't answer a check (`client::streams`):
/// offline now, said at once.
pub fn unanswered(s: &mut App, e: opencode_kit::wire_error::WireError, tx: &mut Tx) {
    crate::start_location::cancel_pending_new_session_for_current(s);
    s.stream_lost();
    let Some(server) = server_of(s) else { return };
    let now = *s.clock;
    arm_stream_gaps(s);
    *s.diag.status = e.to_string();
    step_link(s, &server, Event::Unanswered { now, error: Some(e) }, tx);
}

fn server_base_url(s: &App, key: &opencode_kit::servers::ServerKey) -> Option<String> {
    if let Some(listed) = crate::servers::runtime::listed().into_iter().find(|l| l.key == *key)
        && let Some(http) = listed.conn.http()
    {
        return Some(http.url.clone());
    }
    if key.is_sidecar()
        && let Source::Live { server, .. } = &*s.source
    {
        return Some(server.base.clone());
    }
    None
}

/// Another call failed: an auth refusal (`401`/`403`) or SSO/proxy redirect (`3xx` / `2xx` HTML
/// login wall) immediately transitions `Link` and nudges server health even while SSE is still
/// open (without emitting a bogus `StreamDown`); link-level transport failures make the link suspect.
pub fn call_failed(s: &mut App, e: &opencode_kit::wire_error::WireError, tx: &mut Tx) {
    use opencode_kit::wire_error::WireKind;
    let Some(server) = server_of(s) else { return };
    let key = opencode_kit::servers::ServerKey::new(&server);
    match &e.kind {
        WireKind::Status { status: 401 | 403, .. } => {
            if let Some(url) = server_base_url(s, &key) {
                opencode_kit::servers::probe::clear_intercepted(&url);
            }
            s.services.server_links.heard.remove(&server);
            step_link(s, &server, Event::Unauthorized, tx);
            crate::servers::health::nudge(s, &key, tx);
        }
        WireKind::Redirected { .. } => {
            if let Some(url) = server_base_url(s, &key) {
                opencode_kit::servers::probe::note_intercepted(&url);
            }
            let now = *s.clock;
            s.services.server_links.heard.remove(&server);
            step_link(s, &server, Event::CallIntercepted { now }, tx);
            crate::servers::health::nudge(s, &key, tx);
        }
        _ if e.is_html_login_wall() => {
            if let Some(url) = server_base_url(s, &key) {
                opencode_kit::servers::probe::note_intercepted(&url);
            }
            let now = *s.clock;
            s.services.server_links.heard.remove(&server);
            step_link(s, &server, Event::CallIntercepted { now }, tx);
            crate::servers::health::nudge(s, &key, tx);
        }
        WireKind::Unreachable(_) | WireKind::TimedOut | WireKind::Dropped(_) => {
            let now = *s.clock;
            step_link(s, &server, Event::CallFailed { now }, tx);
        }
        _ => {}
    }
}

/// An attachment upload hit `401`/`403` or an SSO/proxy redirect (`3xx`/`2xx` HTML login wall) on
/// `server`: transition that server's `Link` and nudge health immediately even while SSE is open.
pub fn upload_auth_failed(s: &mut App, server: &opencode_kit::servers::ServerKey, _status: u16, redirected: bool) {
    let mut tx = Tx::default();
    s.services.server_links.heard.remove(server.as_str());
    if redirected {
        if let Some(url) = server_base_url(s, server) {
            opencode_kit::servers::probe::note_intercepted(&url);
        }
        let now = *s.clock;
        step_link(s, server.as_str(), Event::CallIntercepted { now }, &mut tx);
    } else {
        if let Some(url) = server_base_url(s, server) {
            opencode_kit::servers::probe::clear_intercepted(&url);
        }
        step_link(s, server.as_str(), Event::Unauthorized, &mut tx);
    }
    crate::servers::health::nudge(s, server, &mut tx);
}

/// The stream is back.
pub fn back(s: &mut App) {
    let Some(server) = server_of(s) else { return };
    step_link(s, &server, Event::StreamUp, &mut Tx::default());
}

/// The server answered something: a connecting, suspect, slow, or call-intercepted link is fine.
/// True when the header changed.
pub fn heard(s: &mut App) -> bool {
    let Some(server) = server_of(s) else { return false };
    if !matches!(
        s.services.server_links.state(&server),
        Link::Connecting | Link::Suspect { .. } | Link::Slow { .. } | Link::Intercepted { .. }
    ) {
        return false;
    }
    step_link(s, &server, Event::Heard, &mut Tx::default())
}

/// The window's server's link is anything but online: nothing should wait on it to answer.
pub fn down(s: &App) -> bool {
    link_of(s, crate::servers::runtime::active(s).as_str()) != Link::Online
}

/// Marks the header past [`QUIET`] for ticking server links, applies changed launch/health probes, and retries due sync slots.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let now = *s.clock;
    let mut changed = probed(s, tx);
    let has_ticking = rune::Tracked::untracked(&s.services.server_links).states.values().any(Link::ticks);
    if has_ticking {
        let ticking: Vec<ServerId> = rune::Tracked::untracked(&s.services.server_links)
            .states.iter().filter(|(_, l)| l.ticks()).map(|(k, _)| k.clone()).collect();
        for server in ticking { changed |= step_link(s, &server, Event::Tick { now }, tx); }
    }
    let links = rune::Tracked::untracked(&s.services.server_links);
    let mask = links.wake_mask.get();
    if mask & 8 != 0 && (!has_ticking || !links.states.values().any(Link::ticks)) { links.wake_mask.set(mask & !8); tx.cancel_wake(RECONNECT_IDL_WAKE_KEY); }
    // `&mut s.stops` rebuilds composer-dock readers: skip `Instant::now()` unless armed or a retry wake is set.
    let live = matches!(rune::Tracked::untracked(&s.source), Source::Live { requests: Some(_), .. });
    let armed = live && rune::Tracked::untracked(&s.stops).active_sync.any_armed();
    let had_retry = mask & 7 != 0 || (live && rune::Tracked::untracked(&s.stops).active_sync.retry_dues().iter().any(Option::is_some));
    if let Some(now_inst) = (armed || had_retry).then(Instant::now) {
        if armed && rune::Tracked::untracked(&s.stops).active_sync.any_due(now_inst) {
            let owner = crate::windows::peer::token(s);
            let sync = &mut s.stops.active_sync;
            let active_epoch = if sync.active.is_due(now_inst) { sync.active.start(false, true, owner, now_inst, || { sync.epoch = sync.epoch.wrapping_add(1); sync.epoch }) } else { None };
            let sessions_epoch = if sync.sessions.is_due(now_inst) { sync.sessions.start(false, true, owner, now_inst, || { sync.epoch = sync.epoch.wrapping_add(1); sync.epoch }) } else { None };
            let projects_epoch = if sync.projects.is_due(now_inst) { sync.projects.start(false, true, owner, now_inst, || sync.projects_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1)) } else { None };
            if let Source::Live { requests: Some(r), .. } = &*s.source {
                if let Some(epoch) = active_epoch { r.send(Request::Active { epoch }).ok(); }
                if let Some(epoch) = sessions_epoch { r.send(Request::Sessions { epoch }).ok(); }
                if let Some(epoch) = projects_epoch { r.send(Request::Projects { epoch }).ok(); }
            }
            if active_epoch.is_some() || sessions_epoch.is_some() || projects_epoch.is_some() { crate::windows::peer::touch(s); }
        }
        if had_retry { sync_retry_wakes(s, live, now_inst, tx, true); }
    }
    changed
}

/// What the launch and the health probe say of a server, for its link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    Unknown,
    Answering(u64),
    SignedOut,
    Incompatible,
    Unreachable,
}

/// Every checked-out or parked server's launch and health answers, into its link when they
/// change. A probe that finds nothing doesn't outvote a stream that's up.
fn probed(s: &mut App, tx: &mut Tx) -> bool {
    use crate::view::server_unavailable::{self as unavailable, Cover};
    let health_ver = crate::servers::health::version();
    let healthy_ver = crate::servers::health::healthy_probe_version();
    let runtime_ver = crate::servers::runtime::version();
    let checkout_ver = s.checkout.version();
    let launch_ver = rune::Tracked::version(&s.launch);
    let links_ver = rune::Tracked::version(&s.services.server_links);
    let stamp = (health_ver, healthy_ver, runtime_ver, checkout_ver, launch_ver, links_ver);
    if rune::Tracked::untracked(&s.services.server_links).probe_stamp.get() == Some(stamp) {
        return false;
    }
    let now = *s.clock;
    let mut changed = false;
    let active_key = crate::servers::runtime::active(s).clone();
    for key in s.checkout.keys() {
        let server = key.as_str().to_owned();
        let healthy = crate::servers::health::settled_healthy(&key);
        // Only treat launch's Offline phase as authoritative over a healthy probe for the active
        // server (or when the server is Unlisted); a parked server's healthy probe clears it.
        let launch_offline = s.launch.phase(&server).is_some_and(|p| {
            matches!(p, crate::launch::Phase::Unlisted) || (key == active_key && p.offline())
        });
        let probe = match unavailable::cover(&key) {
            Some(Cover::SignedOut) => Probe::SignedOut,
            Some(Cover::Incompatible) => Probe::Incompatible,
            None if launch_offline || unavailable::unreachable(&key) => Probe::Unreachable,
            None => healthy.map_or(Probe::Unknown, Probe::Answering),
        };
        let prev = s.services.server_links.heard.get(&server).copied().unwrap_or(Probe::Unknown);
        if prev == probe { continue; }
        let event = match probe {
            Probe::SignedOut => Event::Unauthorized,
            Probe::Incompatible => Event::Healthy { compatible: false },
            Probe::Answering(_) => Event::Healthy { compatible: true },
            // Heard only once the stream is down too, so asked again each poll until then.
            Probe::Unreachable if matches!(link_of(s, &server), Link::Online | Link::Suspect { .. }) => continue,
            Probe::Unreachable => Event::Unreachable { now },
            Probe::Unknown => { if !matches!(prev, Probe::Answering(_)) { s.services.server_links.heard.insert(server, probe); } continue; }
        };
        s.services.server_links.heard.insert(server.clone(), probe);
        changed |= step_link(s, &server, event, tx);
    }
    let after = (
        crate::servers::health::version(),
        crate::servers::health::healthy_probe_version(),
        crate::servers::runtime::version(),
        s.checkout.version(),
        rune::Tracked::version(&s.launch),
        rune::Tracked::version(&s.services.server_links),
    );
    rune::Tracked::untracked(&s.services.server_links).probe_stamp.set(Some(after));
    changed
}

/// `--stream-audit <file>` (the resilience harness's stream cuts): each poll where the open
/// session's newest reply shows other text than the last, one JSON line with it, so the harness
/// can check every text shown was a start of the final one.
#[cfg(not(target_arch = "wasm32"))]
pub fn audit(s: &App) {
    use std::io::Write;
    static FILE: std::sync::OnceLock<Option<std::sync::Mutex<(std::fs::File, String)>>> = std::sync::OnceLock::new();
    let Some(file) = FILE.get_or_init(|| crate::arg("--stream-audit").and_then(|p| std::fs::File::create(p).ok()).map(|f| std::sync::Mutex::new((f, String::new())))) else { return };
    let Route::Session { id, .. } = &*s.route else { return };
    let Some(Message::Assistant(a)) = s.transcripts.get(id).and_then(|t| t.messages.iter().rev().find(|m| matches!(m, Message::Assistant(_)))) else { return };
    let text: String = a.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.as_cow()) } else { None }).collect();
    let mut f = file.lock().unwrap_or_else(|e| e.into_inner());
    if f.1 == text { return; }
    let line = serde_json::json!({ "t": *s.clock, "msg": a.id, "done": a.completed.is_some(), "text": text });
    writeln!(f.0, "{line}").ok();
    f.1 = text;
}
#[cfg(target_arch = "wasm32")] pub fn audit(_s: &App) {}

/// After a reconnect, reads again what the lost link may have hidden: the pages of the open
/// session's subagents that were running, so their rows say where they are now, not where they
/// were (or "Starting").
pub fn catch_up(s: &mut App) {
    let Some(server) = server_of(s) else { return };
    s.services.server_links.catch_up.insert(server.clone(), CatchUp::AwaitingActive);
    s.services.server_links.refreshing.remove(&server);
    let Route::Session { id: open, .. } = &*s.route else { return };
    let root = s.root_of(open);
    let mut kids: Vec<String> = s.running.iter().filter(|id| id.as_str() != root && s.descends(id, root)).cloned().collect();
    for id in [root, open.as_str()] {
        for m in s.transcripts.get(id).map_or(&[][..], |t| &t.messages[..]) {
            let Message::Assistant(a) = m else { continue };
            for p in &a.parts {
                if let Part::Tool(t) = p
                    && matches!(t.status, ToolStatus::Running | ToolStatus::Pending)
                    && matches!(t.name.as_str(), "task" | "subagent")
                    && let Some(child) = t.payload.summary().subagent_session()
                {
                    kids.push(child.to_owned());
                }
            }
        }
    }
    for id in kids {
        refresh(s, &server, id);
    }
}

fn refresh(s: &mut App, server: &str, id: String) {
    if s.queue.starts.has(&id) || !matches!(&*s.source, Source::Live { requests: Some(_), .. }) {
        return;
    }
    if !s.services.server_links.refreshing.entry(server.to_owned()).or_default().insert(id.clone()) {
        return;
    }
    if s.pages.has_pool() {
        s.reload_session(&id);
    } else if let Source::Live { requests: Some(r), .. } = &*s.source {
        crate::windows::peer::watch_session(s, &id);
        r.send(Request::Session(id)).ok();
    }
}

/// Whether `id` is a subagent currently awaiting a post-reconnect page refresh.
pub(crate) fn is_refreshing(s: &App, id: &str) -> bool {
    let Some(server) = server_of(s) else { return false };
    rune::Tracked::untracked(&s.services.server_links)
        .refreshing
        .get(&server)
        .is_some_and(|ids| ids.contains(id))
}

/// The server's running sessions: families we don't know are looked up, and right after a
/// reconnect each running subagent's page is read too.
pub fn active(s: &mut App, ids: &[String]) {
    let Some(server) = server_of(s) else { return };
    let catching_up = s.services.server_links.catch_up.remove(&server) == Some(CatchUp::AwaitingActive);
    let mut missing: Vec<String> = ids.iter().filter_map(|id| s.missing_ancestor(id)).collect();
    missing.sort();
    missing.dedup();
    for id in missing {
        s.fetch_info(&id);
    }
    if catching_up {
        let kids: Vec<String> = ids.iter().filter(|id| s.session(id).is_none_or(|i| i.parent.is_some())).cloned().collect();
        for id in kids {
            refresh(s, &server, id);
        }
    }
}

/// A page landed: a subagent read again after a reconnect shows its latest step from it.
pub fn page_in(s: &mut App, id: &str) {
    let Some(server) = server_of(s) else { return };
    if s.services.server_links.refreshing.get_mut(&server).is_some_and(|ids| ids.remove(id)) {
        s.forget_agent_steps(id);
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story {
    use crate::App;
    use crate::stories::{Story, Trigger, replay};

    use super::{Event, Link, step_link};

    /// The open session, its stream down long enough to say so.
    fn reconnecting(s: &mut App) {
        crate::open_scene(s);
        s.finish_stream();
        let server = super::server_of(s).unwrap_or_default();
        let now = *s.clock;
        step_link(s, &server, Event::StreamDown { now: now - super::QUIET, error: None }, &mut rune::Tx::default());
        step_link(s, &server, Event::Tick { now }, &mut rune::Tx::default());
        debug_assert_eq!(s.services.server_links.state(&server), Link::Reopening { since: now - super::QUIET, shown: true });
    }

    const KEYS: &[Trigger] = &[
        replay(|s, _| {
            let server = super::server_of(s).unwrap_or_default();
            let now = *s.clock;
            step_link(s, &server, Event::StreamDown { now, error: None }, &mut rune::Tx::default());
        }),
        Trigger { key: 'b', label: "Stream back", run: |s, _| super::back(s) },
    ];

    rune_register::register!(crate::stories::STORY_LIST: Story = [Story::session("Session/Reconnecting", KEYS)]);
    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [("reconnecting", reconnecting)]);
}

