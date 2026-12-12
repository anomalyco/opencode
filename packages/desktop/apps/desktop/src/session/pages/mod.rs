//! Latest-page prefetch into a bounded in-memory cache (as Desktop keeps none on disk; a restored
//! tab's first screen comes from the storage's session preview). Foreground and background read
//! lanes keep active clicks independent of speculative reads. Neither lane writes to disk.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, mpsc::{Receiver, Sender, channel}};
use std::time::Duration;
use rune::time::Instant;

use opencode_kit::{client::Server, model::{Message, WireMessagePage}};
use rune::Waker;

const STILL_TRYING: &str = "OpenCode isn't answering. Still trying.";
#[cfg(not(target_arch = "wasm32"))]
const ENTRIES: usize = 6;
#[cfg(target_arch = "wasm32")]
const ENTRIES: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const MEMORY_BYTES: usize = 16 << 20;
#[cfg(target_arch = "wasm32")]
const MEMORY_BYTES: usize = 4 << 20;
#[cfg(not(target_arch = "wasm32"))]
pub const WARM: usize = 2;
#[cfg(target_arch = "wasm32")]
pub const WARM: usize = 0;
const NEAR_TOP: f32 = 200.0;

mod bridge;
#[cfg(not(target_arch = "wasm32"))]
mod cache_ref;
pub(crate) mod cold_pack;
mod early;
mod machines;
mod ready;
mod shared;
mod shown;
mod sync;
mod worker;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use cache_ref::CacheRef;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use worker::effective_next_cursor;
pub(crate) use shown::{HOVER_PREFETCH, poll_hover_prefetch};
pub use early::Early;
pub use machines::{History, Key, LATEST, OpenEvent, Opening};
use machines::{HOLD, Histories, HistoryEffect, HistoryEvent, Stall};

/// Session-page prefetch pool, each session's history above its latest page, and older pages
/// on scroll.
#[derive(Default)]
pub struct State {
    pub(crate) sync: sync::Transcripts,
    pool: Option<Pages>,
    /// Each session's history, by (server, session) (`machines::History`).
    histories: Histories,
    /// The session whose timeline stands near its top, told by its scroll viewport.
    near_top: std::rc::Rc<std::cell::RefCell<String>>,
    /// Reactive signal bumped when `near_top` flips so `loading_older` rebuilds `timeline-area`.
    near_top_track: std::rc::Rc<rune::Tracked<()>>,
    /// Shared waker slot so `watch_top` closures built before `State::set` still wake the window.
    wake: std::rc::Rc<std::cell::RefCell<Option<Waker>>>,
    /// The calm "still trying" toast (`machines::Stall`).
    stall: Stall,
    stall_after: Option<Duration>,
    /// Sessions whose boot preview was an island above the latest page (its place's turn, not
    /// the way to the end; `restore::preview`), by the island's last message: history fills
    /// the gap under it before it reads above it.
    gaps: HashMap<String, String>,
    /// The newest pages read again that do not reach what is loaded yet (`bridge`).
    bridges: HashMap<String, bridge::Held>,
    /// Sessions that already triggered a one-shot cursor-less fallback after `400 InvalidCursorError`.
    cursor_recovered: HashSet<String>,
    /// Pre-revert message IDs to drop when the next `ReadOf::Newest` lands after an unloaded
    /// `session.revert.committed` boundary (`opencode#68219`).
    revert_replace: HashMap<String, HashSet<Box<str>>>,
    /// O(1) mirror of whether `histories` holds any timed entry (`Expanding`, `Filling`, or
    /// `Loading`) so steady `poll_pages` and `parked_readiness` skip scanning `histories`.
    has_timed: std::cell::Cell<bool>,
    /// Incremental 1-chunk-per-poll cooldown driver for cold transcript compression.
    /// Interior-mutable so bookkeeping-only `poll_cold_pack` ticks never call `DerefMut` on
    /// `Tracked<State>` (which `timeline-fade` subscribes to via `more_above`).
    cold_pack: std::cell::RefCell<cold_pack::Driver>,
}

/// How long the server may stay silent before the app says so.
const STALL_AFTER: Duration = Duration::from_secs(30);

impl State {
    #[cfg(feature = "frame-profile")]
    pub(crate) fn profile_take_requests(&self) -> usize {
        self.pool.as_ref().map_or(0, |p| p.with_queue_mut(0, |q| q.jobs.drain(..).count()))
    }

    pub fn set(&mut self, pages: Pages) {
        self.sync.clear();
        *self.wake.borrow_mut() = pages.wake.clone();
        self.histories.clear();
        self.clear_near_top(None);
        self.cursor_recovered.clear();
        self.revert_replace.clear();
        self.has_timed.set(false);
        for (id, h) in &self.bridges { pages.set_bridge_users(id.clone(), h.user_ids()); }
        self.pool = Some(pages);
    }

    fn evict_ready_and_bridges(&mut self, keep: impl Fn(&str) -> bool, clean_weak: bool, sync_drop: bool) {
        let mut dropped = Vec::new();
        if let Some(pool) = &self.pool {
            pool.tabs_ver.set(u64::MAX);
            pool.with_queue_mut((), |q| {
                let mut i = 0;
                while i < q.ready.len() {
                    if keep(&q.ready[i].page().key.id) { i += 1; } else if let Some(e) = q.ready.remove(i) && e.is_loaded() { dropped.push(e); }
                }
                if clean_weak { q.taken_pending.retain(|w| w.strong_count() > 0); }
                q.protected_tabs.retain(|id| keep(id));
                q.bridge_users.retain(|id, _| keep(id));
            });
        }
        let dropped_bridges: Vec<_> = self.bridges.extract_if(|id, _| !keep(id)).map(|(_, h)| h).collect();
        if sync_drop { drop((dropped, dropped_bridges)); }
        else if !dropped.is_empty() || !dropped_bridges.is_empty() { opencode_ui::drop_off_ui((dropped, dropped_bridges)); }
        self.gaps.retain(|id, _| keep(id));
        self.cursor_recovered.retain(|id| keep(id));
        self.revert_replace.retain(|id, _| keep(id));
    }

    /// `App::rest`: keeps only pages, histories, gaps, and bridges for sessions `keep` names.
    pub fn rest(&mut self, keep: &dyn Fn(&str) -> bool) { self.rest_inner(keep, false); }

    pub(super) fn rest_inner(&mut self, keep: &dyn Fn(&str) -> bool, sync_drop: bool) {
        self.sync.retain(keep);
        let server = self.server().to_owned();
        self.evict_ready_and_bridges(keep, true, sync_drop);
        self.histories.retain(&server, keep);
        self.cold_pack.get_mut().retain(keep);
    }

    /// Drops one closed session's prefetched page, history, gap, and bridge immediately.
    pub fn forget(&mut self, id: &str) { self.forget_inner(id, false); }

    /// `wasm32` tab-hide variant: drops evicted loaded pages and reconnect bridges synchronously.
    #[cfg(target_arch = "wasm32")]
    pub fn forget_now(&mut self, id: &str) { self.forget_inner(id, true); }

    fn forget_inner(&mut self, id: &str, sync_drop: bool) {
        self.sync.forget(id);
        let server = self.server().to_owned();
        self.evict_ready_and_bridges(|k| k != id, false, sync_drop);
        self.histories.forget(&server, id);
        self.clear_near_top(Some(id));
        self.cold_pack.get_mut().forget(id);
    }

    /// The user messages of the pages in the reader's cache, which a tab shows when it opens.
    pub fn user_message_ids(&self) -> Vec<String> {
        let mut ids = self.pool.as_ref().map_or_else(Vec::new, |p| p.with_queue(Vec::new(), |q| ready::user_message_ids(&q.ready)));
        for held in self.bridges.values() { ids.extend(held.user_ids()); }
        ids
    }

    pub fn has_pool(&self) -> bool { self.pool.is_some() }

    /// Non-swapping O(1) tri-state readiness probe for parked servers (`poll_pages`).
    pub(crate) fn parked_readiness(
        &self,
        fp: Option<cold_pack::ParkedFingerprint>,
        routed: Option<&str>,
        stall_suppressed: bool,
        now_inst: Instant,
    ) -> crate::tick::ParkedReadiness {
        use crate::tick::ParkedReadiness;
        if self.pool.as_ref().is_some_and(Pages::has_pending_results) || routed.is_some_and(|id| *self.near_top.borrow() == id) {
            return ParkedReadiness::ReadyNow;
        }
        let silent = (!stall_suppressed).then(|| self.pool.as_ref().and_then(Pages::stalled_for)).flatten();
        let after = self.stall_after.unwrap_or(STALL_AFTER);
        let mut out = match (silent, self.stall) {
            (Some(d), Stall::Quiet) if d >= after => return ParkedReadiness::ReadyNow,
            (Some(d), Stall::Quiet) => ParkedReadiness::DueAt(now_inst + (after - d)),
            (None, Stall::Told { .. }) => return ParkedReadiness::ReadyNow,
            _ => ParkedReadiness::Idle,
        };
        if self.has_timed()
            && let Some(due) = self.histories.parked_next_due(self.server(), routed)
        {
            out = out.merge(ParkedReadiness::from_instant_due(due, now_inst));
        }
        if let Some(pfp) = fp {
            out = out.merge(self.cold_pack.borrow().parked_readiness(pfp, now_inst));
        }
        out
    }
    pub fn has_loaded(&self, id: &str) -> bool { self.pool.as_ref().is_some_and(|p| p.has_loaded(id)) }
    pub(crate) fn has_pending_or_ready(&self, id: &str) -> bool { self.pool.as_ref().is_some_and(|p| p.has_pending_or_ready(id)) }
    pub(crate) fn is_fetching_newest(&self, id: &str) -> bool { self.pool.as_ref().is_some_and(|p| p.is_fetching_newest(id)) }
    #[inline]
    fn has_timed(&self) -> bool { self.has_timed.get() }

    pub(crate) fn set_active(&self, id: Option<&str>) {
        if let Some(pool) = &self.pool { pool.set_active(id); }
    }
    /// The server the pool reads (its base URL; empty for a fixture's).
    pub(crate) fn server(&self) -> &str { self.pool.as_ref().map_or("", |p| p.server.as_str()) }

    pub(super) fn clear_near_top(&self, id: Option<&str>) {
        let mut near = self.near_top.borrow_mut();
        let hit = match id { Some(id) => *near == id, None => !near.is_empty() };
        if hit { near.clear(); drop(near); rune::Tracked::touch(self.near_top_track.as_ref()); }
    }

    /// For session `id`'s timeline scroll viewport: standing near its top, the next poll reads
    /// the page before it.
    pub fn watch_top(&self, id: &str) -> impl Fn(rune::ScrollPos) + 'static {
        let (near, track, wake, id) = (self.near_top.clone(), self.near_top_track.clone(), self.wake.clone(), id.to_owned());
        move |at| {
            // Require a scrollable viewport off its bottom edge (`max > 0` and `offset + 1 < max`).
            let is = at.max[1] > 0.0 && at.offset[1] < NEAR_TOP && at.offset[1] + 1.0 < at.max[1];
            let mut n = near.borrow_mut();
            let flipped = if is && *n != id { *n = id.clone(); true } else if !is && *n == id { n.clear(); true } else { false };
            drop(n);
            if flipped {
                rune::Tracked::touch(track.as_ref());
                let wake = wake.borrow().clone();
                if let Some(wake) = wake { wake(); }
            }
        }
    }

    /// Whether `id`'s transcript has a gap under its boot preview still to read.
    pub fn gap(&self, id: &str) -> bool { self.gaps.contains_key(id) }
    /// Whether `id`'s first read is done: its latest page and the history behind it landed.
    pub fn first_read_done(&self, id: &str) -> bool {
        matches!(self.histories.get(self.server(), id), Some(History::Idle { .. } | History::Loading { .. } | History::Failed { .. } | History::Exhausted))
    }
    /// The session whose timeline stands near its top; empty when none does.
    pub fn near_top(&self) -> std::cell::Ref<'_, String> { self.near_top.borrow() }
    /// An older page for `id` has taken longer than the opening hold while scrolled near the top.
    pub fn loading_older(&self, id: &str) -> bool {
        rune::Tracked::token(self.near_top_track.as_ref()).record();
        *self.near_top.borrow() == id
            && matches!(self.histories.get(self.server(), id), Some(History::Loading { slow: true, .. }))
    }
    /// Whether a page before `id`'s oldest loaded message is still to read.
    pub fn more_above(&self, id: &str) -> bool {
        self.histories.get(self.server(), id).and_then(History::cursor).is_some()
    }
    /// Whether session `id`'s history state is awaiting a `Before(cursor)` page.
    pub(super) fn awaits_history(&self, id: &str, cursor: &str) -> bool { self.histories.awaits(self.server(), id, cursor) }
}

#[derive(Clone)]
pub struct Page {
    /// Connection freshness epoch under which this page was read.
    pub(crate) epoch: u64,
    /// Came from an explicit read, rather than a speculative prefetch.
    pub explicit_open: bool,
    pub key: Key,
    pub messages: Vec<Message>,
    pub cursor: Option<String>,
    /// Its messages' ids, kinds and times, in the server's order (context_window).
    pub stubs: Vec<crate::context_window::Stub>,
    /// How many messages the read asked for: a page with fewer is the session's first.
    pub asked: usize,
    pub history: bool,
    /// Which read it answers (`history` for every one but the newest page's).
    pub read_of: bridge::ReadOf,
    pub images: Vec<crate::attachments::PreparedImage>,
    pub(crate) bytes: usize,
    /// How the reader got it, for the open's trace.
    pub read: crate::telemetry::Read,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Lane { Speculative, Resident, Foreground }

struct Job {
    epoch: u64,
    key: Key,
    cursor: Option<String>,
    limit: usize,
    lane: Lane,
    had_resident: bool,
    one: bool,
    retry: worker::RetryState,
    preloaded: Option<(WireMessagePage, Instant, Instant)>,
    flight: Option<shared::PageFlight>,
}

impl Job {
    fn new(key: Key, lane: Lane, had_resident: bool, cursor: Option<String>, limit: usize) -> Self {
        Self { epoch: 0, key, cursor, limit, lane, had_resident, one: false, retry: worker::RetryState::Ready, preloaded: None, flight: None }
    }
    pub(super) fn one(key: Key, cursor: String) -> Self {
        Self { one: true, ..Self::new(key, Lane::Speculative, false, Some(cursor), 1) }
    }
    fn explicit_open(&self) -> bool { self.lane != Lane::Speculative || self.cursor.is_some() }
    fn active_key(&self) -> (u64, Key, Option<String>, bool) { (self.epoch, self.key.clone(), self.cursor.clone(), self.explicit_open()) }
}

/// Whether the open lane's reads are getting answers, or since when they began failing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LaneHealth { #[default] Healthy, Stalled { since: Instant } }
enum LaneHealthEvent { TransientFailure(Instant), Answered, Forgiven }

impl LaneHealth {
    fn step(&mut self, event: LaneHealthEvent) {
        match (*self, event) {
            (Self::Healthy, LaneHealthEvent::TransientFailure(since)) => *self = Self::Stalled { since },
            (Self::Stalled { .. }, LaneHealthEvent::TransientFailure(_)) => {}
            (_, LaneHealthEvent::Answered | LaneHealthEvent::Forgiven) => *self = Self::Healthy,
        }
    }

    fn stalled_for(self, now: Instant) -> Option<Duration> {
        match self { Self::Healthy => None, Self::Stalled { since } => Some(now.saturating_duration_since(since)) }
    }
}

#[derive(Default)]
struct Queue {
    epoch: u64,
    active_session: Option<String>,
    jobs: VecDeque<Job>,
    active: HashSet<(u64, Key, Option<String>, bool)>,
    ready: VecDeque<ready::ReadyEntry>,
    protected_tabs: HashSet<String>,
    taken_pending: Vec<std::sync::Weak<Page>>,
    bridge_users: HashMap<String, Vec<String>>,
    failed: HashMap<Key, Instant>,
    /// When the open lane's reads began failing to get an answer; cleared by one that does.
    health: LaneHealth,
}

impl Queue {
    /// Marks warm ready pages stale-while-revalidate by advancing `epoch` instead of dropping
    /// cached bodies, so tab switches across SSE blips stay instant while revalidating.
    fn bump_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.active.clear();
        self.taken_pending.clear();
        for j in &mut self.jobs { j.epoch = self.epoch; j.retry = worker::RetryState::Ready; }
    }

    fn is_fetching_newest(&self, id: &str) -> bool {
        self.active.iter().any(|(e, k, c, exp)| *e == self.epoch && k.id == id && c.is_none() && *exp)
            || self.jobs.iter().any(|j| j.key.id == id && j.cursor.is_none() && j.explicit_open())
    }
}

/// Lifecycle of the shared reader queue: running until [`Pages`] drops.
enum QueueState { Running(Box<Queue>), Stopped }
enum QueueEvent { Stop, Health(LaneHealthEvent) }

impl Default for QueueState { fn default() -> Self { Self::Running(Box::default()) } }

impl QueueState {
    fn step(&mut self, event: QueueEvent) -> Option<Box<Queue>> {
        match (self, event) {
            (state @ Self::Running(_), QueueEvent::Stop) => match std::mem::replace(state, Self::Stopped) {
                Self::Running(old) => Some(old),
                Self::Stopped => None,
            },
            (Self::Running(q), QueueEvent::Health(ev)) => { q.health.step(ev); None }
            (Self::Stopped, _) => None,
        }
    }
}

/// Per-request fetch options for session message pages.
#[derive(Clone, Copy, Debug, Default)]
pub struct FetchOpts {
    /// True for explicit opened-session/history reads (opts into `media:` refs); false for
    /// speculative prefetches so unvisited projects are never activated on the server.
    pub explicit_open: bool,
    /// True only on single-message fallback (`limit=1` or `/message/<id>`) after a multi-message
    /// page exceeded the standard 32 MiB inline budget.
    pub single_message: bool,
}

use shared::SharedQueue;
type Shared = Arc<SharedQueue>;
pub(super) type DeliveredPage = (PageResult, Option<shared::PageFlight>);
pub(super) type WorkerIo = (Fetch, Sender<DeliveredPage>, Waker, Arc<rune::ImageCache>);
pub type Fetch = Arc<dyn Fn(&str, FetchOpts) -> Result<WireMessagePage, opencode_kit::wire_error::WireError> + Send + Sync>;
pub type PageOutcome = Result<Arc<Page>, (Key, bridge::ReadOf, bool, opencode_kit::wire_error::WireError)>;
pub type PageResult = (u64, PageOutcome);

pub struct Pages {
    shared: Shared,
    pool: worker::PoolHandle,
    results: Receiver<DeliveredPage>,
    fixture_results: Option<Receiver<PageResult>>,
    peeked: std::cell::RefCell<Option<DeliveredPage>>,
    /// Untracked UI-owner mirror of `Queue::active_session` so unchanged frames skip locking
    /// `self.shared` in [`Pages::set_active`].
    last_active: std::cell::RefCell<Option<Box<str>>>,
    tabs_ver: std::cell::Cell<u64>,
    wake: Option<Waker>,
    /// The server it reads (its base URL; empty for a fixture's or a test's).
    server: String,
    early: Option<Early>,
    io: Option<WorkerIo>,
}

impl Drop for Pages {
    fn drop(&mut self) {
        let old = self.shared.lock_mut().step(QueueEvent::Stop);
        drop(old);
    }
}

impl Pages {
    fn with_queue<R>(&self, default: R, f: impl FnOnce(&Queue) -> R) -> R {
        let guard = self.shared.lock();
        match &*guard { QueueState::Running(q) => f(q), QueueState::Stopped => default }
    }

    fn with_queue_mut<R>(&self, default: R, f: impl FnOnce(&mut Queue) -> R) -> R {
        let mut guard = self.shared.lock_mut();
        match &mut *guard { QueueState::Running(q) => f(q), QueueState::Stopped => default }
    }

    /// In-process delivery for deterministic stories/tests; no server or worker is started.
    pub(crate) fn fixture(ready: impl IntoIterator<Item = Arc<Page>>) -> (Self, Sender<PageResult>) {
        let (_unused, results) = channel();
        let (send, fixture_results) = channel();
        let mut q = Queue::default();
        q.ready.extend(ready.into_iter().map(|page| ready::ReadyEntry::Loaded { page, loaded_at: Instant::now() }));
        (Self { shared: SharedQueue::new(QueueState::Running(Box::new(q))), pool: worker::PoolHandle::none(), results, fixture_results: Some(fixture_results), peeked: std::cell::RefCell::new(None), last_active: std::cell::RefCell::new(None), tabs_ver: std::cell::Cell::new(u64::MAX), wake: None, server: String::new(), early: None, io: None }, send)
    }

    pub fn live(server: Server, wake: Waker, early: Option<Early>, images: Arc<rune::ImageCache>) -> Self {
        let base = server.base.clone();
        let mut pages = Self::new(early::fetch(server), wake, images);
        pages.server = base;
        pages.early = early;
        pages
    }

    pub fn new(fetch: Fetch, wake: Waker, images: Arc<rune::ImageCache>) -> Self {
        let shared = SharedQueue::new(QueueState::default());
        let (out, results) = channel();
        let io = (fetch, out, wake.clone(), images);
        let pool = worker::PoolHandle::register(&shared, &io);
        Self { shared, pool, results, fixture_results: None, peeked: std::cell::RefCell::new(None), last_active: std::cell::RefCell::new(None), tabs_ver: std::cell::Cell::new(u64::MAX), wake: Some(wake), server: String::new(), early: None, io: Some(io) }
    }

    /// Updates the currently routed session (`P0`) and cancels unstarted foreground jobs for tabs
    /// the reader left so rapid tab switches never queue or fetch abandoned clicks in the
    /// background.
    pub fn set_active(&self, id: Option<&str>) {
        {
            let mut last = self.last_active.borrow_mut();
            if last.as_deref() == id { return; }
            *last = id.map(Box::from);
        }
        let changed = self.with_queue_mut(false, |q| {
            if q.active_session.as_deref() == id { return false; }
            q.active_session = id.map(str::to_owned);
            worker::cancel_inactive_fg(q, id);
            true
        });
        if changed { self.pool.notify(); }
    }

    pub fn has_loaded(&self, id: &str) -> bool { self.with_queue(false, |q| q.ready.iter().any(|e| e.is_loaded() && e.page().key.id == id)) }
    pub(crate) fn is_fetching_newest(&self, id: &str) -> bool { self.with_queue(false, |q| q.is_fetching_newest(id)) }
    pub(crate) fn has_pending_or_ready(&self, id: &str) -> bool {
        self.with_queue(false, |q| {
            q.is_fetching_newest(id)
                || q.ready.iter().any(|e| matches!(e, ready::ReadyEntry::Loaded { page: p, .. } if p.epoch == q.epoch && p.key.id == id && p.explicit_open))
        })
    }
    pub(crate) fn clear_ready(&self) { self.with_queue_mut((), Queue::bump_epoch); }
    #[inline] pub(crate) fn epoch(&self) -> u64 { self.shared.epoch() }
    #[inline] pub(crate) fn is_stalled(&self) -> bool { self.shared.is_stalled() }

    /// Non-destructive O(1) readiness probe on `self.results` (peeks at most 1 result).
    pub(crate) fn has_pending_results(&self) -> bool {
        self.peeked.borrow().is_some()
            || self.results.try_recv().ok().is_some_and(|item| { *self.peeked.borrow_mut() = Some(item); true })
            || self.fixture_results.as_ref().and_then(|rx| rx.try_recv().ok()).is_some_and(|res| { *self.peeked.borrow_mut() = Some((res, None)); true })
    }

    #[inline]
    pub(super) fn try_recv_delivered(&self) -> Option<DeliveredPage> {
        self.peeked
            .borrow_mut()
            .take()
            .or_else(|| self.results.try_recv().ok())
            .or_else(|| self.fixture_results.as_ref().and_then(|rx| rx.try_recv().ok()).map(|r| (r, None)))
    }
    /// Memory is ready before the worker wakes the app, so a click racing that wake can paint.
    pub fn peek(&self, id: &str) -> Option<Arc<Page>> { self.with_queue_mut(None, |q| ready::peek(&mut q.ready, id)) }
    pub(super) fn adopt(&self, page: &Arc<Page>) { self.with_queue_mut((), |q| ready::adopt_arc(&mut q.ready, &q.protected_tabs, page)); }
    pub(super) fn consume_taken(&self, page: &Arc<Page>) -> bool { self.with_queue_mut(false, |q| ready::consume_taken(&mut q.taken_pending, page)) }
    pub(super) fn set_bridge_users(&self, id: String, uids: Vec<String>) {
        self.with_queue_mut((), |q| if uids.is_empty() { q.bridge_users.remove(&id); } else { q.bridge_users.insert(id, uids); });
    }
    pub(super) fn remove_bridge_users(&self, id: &str) { self.with_queue_mut((), |q| { q.bridge_users.remove(id); }); }
    fn take_for_open(&self, id: &str) -> ready::OpenCache { self.with_queue_mut(ready::OpenCache::Miss, |q| ready::take_for_open(&mut q.ready, &mut q.taken_pending, id)) }

    pub fn request(&self, key: Key, foreground: bool) { self.enqueue(Job::new(key, if foreground { Lane::Foreground } else { Lane::Speculative }, false, None, LATEST)); }
    /// Background refresh of a resident inactive transcript (`P2`): keeps `explicit_open` without
    /// starving `P0`/`P1` foreground opens.
    pub fn request_resident(&self, key: Key) { self.enqueue(Job::new(key, Lane::Resident, true, None, LATEST)); }
    /// The `limit` messages before `cursor`.
    pub fn history(&self, key: Key, cursor: String, limit: usize) { self.enqueue(Job::new(key, Lane::Speculative, false, Some(cursor), limit)); }

    fn enqueue(&self, mut job: Job) {
        let mut guard = self.shared.lock_mut();
        let QueueState::Running(q) = &mut *guard else { return };
        job.epoch = q.epoch;
        let explicit = job.explicit_open();
        let speculative = !explicit;
        q.failed.retain(|_, until| *until > Instant::now());
        if speculative && (q.failed.contains_key(&job.key) || (job.key.updated != 0 && ready::has_key(&q.ready, &job.key, q.epoch))) { return; }
        // A speculative in-flight read lacks explicit-open capabilities. It must not
        // swallow the foreground read when the reader selects its session.
        if q.active.contains(&(q.epoch, job.key.clone(), job.cursor.clone(), true))
            || (!explicit && q.active.contains(&(q.epoch, job.key.clone(), job.cursor.clone(), false))) { return; }
        job.flight = Some(self.shared.begin_flight());
        if job.lane == Lane::Foreground
            && job.cursor.is_none()
            && !job.one
            && let (Some(early), Some((fetch, out, wake, images))) = (&self.early, &self.io)
        {
            let path = format!("/api/session/{}/message?limit={}&order=desc", job.key.id, job.limit.max(1));
            let (shared, fetch, out, wake, images) = (self.shared.clone(), fetch.clone(), out.clone(), wake.clone(), images.clone());
            let cb_spec = (job.epoch, job.key.clone(), job.limit, job.had_resident);
            match early.claim(&path, move |asked| {
                let mut cb_job = Job::new(cb_spec.1, Lane::Foreground, cb_spec.3, None, cb_spec.2);
                cb_job.epoch = cb_spec.0;
                cb_job.flight = Some(shared.begin_flight());
                Box::new(move |answer, ended| {
                    if let Some(value) = answer { cb_job.preloaded = Some((value, asked, ended)); }
                    let _ = worker::read(&shared, &fetch, &out, &wake, &images, true, cb_job);
                })
            }) {
                early::Claim::Ready { value, asked, ended } => {
                    rune::marks::mark("session.read.sent");
                    job.preloaded = Some((value, asked, ended));
                }
                early::Claim::Attached => {
                    rune::marks::mark("session.read.sent");
                    q.jobs.retain(|j| !(j.key.id == job.key.id && j.cursor.is_none() && !j.one));
                    q.active.insert((job.epoch, job.key.clone(), None, true));
                    return;
                }
                early::Claim::Miss => {}
            }
        }
        if let Some(i) = q.jobs.iter().position(|j| j.key.id == job.key.id && j.cursor == job.cursor && j.one == job.one) {
            if let Some(mut old) = q.jobs.remove(i) {
                let promote = job.lane == Lane::Foreground;
                if (promote && old.lane != Lane::Foreground) || job.preloaded.is_some() { old.retry = worker::RetryState::Ready; }
                old.had_resident |= old.lane == Lane::Resident || job.lane == Lane::Resident || job.had_resident;
                old.lane = old.lane.max(job.lane);
                old.limit = old.limit.max(job.limit);
                if job.key.updated > old.key.updated { old.key = job.key; }
                if job.preloaded.is_some() { old.preloaded = job.preloaded; }
                if promote { q.jobs.push_back(old); } else { q.jobs.insert(i.min(q.jobs.len()), old); }
            }
        } else {
            // A pointer sweeping the list cannot leave an unbounded speculative backlog, and must
            // never evict an explicit history/bridge or resident read.
            if speculative
                && q.jobs.iter().filter(|j| !j.explicit_open()).count() >= ENTRIES
                && let Some(i) = q.jobs.iter().position(|j| !j.explicit_open())
            {
                q.jobs.remove(i);
            }
            q.jobs.push_back(job);
        }
        drop(guard);
        self.pool.notify();
        #[cfg(target_arch = "wasm32")]
        if let Some((fetch, out, wake, images)) = self.io.clone() {
            let shared = self.shared.clone();
            rune::task::spawn("session-pages", move || {
                for foreground in [true, false] {
                    while let Some(job) = worker::take_now(&shared, foreground) {
                        if !worker::read(&shared, &fetch, &out, &wake, &images, foreground, job) { return; }
                    }
                }
            }).ok();
        }
    }
}

fn now() -> Instant { Instant::now() }

#[inline]
fn is_timed_history(h: Option<&History>) -> bool {
    matches!(h, Some(History::Expanding { .. } | History::Filling { .. } | History::Loading { .. }))
}

impl crate::App {
    pub(crate) fn show_page(&mut self, page: &Page, tx: &mut rune::Tx) { self.show_page_with(page, None, tx); }

    pub(super) fn show_page_with(&mut self, page: &Page, owned: Option<Vec<Message>>, tx: &mut rune::Tx) {
        self.tail_page(&page.key.id);
        let shown = Instant::now();
        self.merge_page(page, owned, tx);
        crate::telemetry::page(&page.key.id, page.history, &page.read, (shown, Instant::now()));
    }

    pub(super) fn merge_joined(&mut self, page: &Page, owned: Option<Vec<Message>>, tx: &mut rune::Tx) {
        let cur_epoch = self.pages.pool.as_ref().map_or(0, Pages::epoch);
        if page.explicit_open && !page.history && page.epoch == cur_epoch { self.pages.sync.server_read(&page.key.id); }
        // A page this window read goes into the server's copy, for its other windows too.
        crate::windows::peer::touch(self);
        if let Some(o) = &mut *self.opening && o.id == page.key.id && !page.history { o.step(OpenEvent::Received); }
        crate::session_state::known(self, &page.key.id, tx);
        self.composer_ext.attach.adopt(&page.images);
        let id = &page.key.id;
        let stale = self.page_key(id).updated > page.key.updated;
        let mut messages = owned.unwrap_or_else(|| page.messages.clone());
        self.note_start_page(id, messages.iter().any(|m| !matches!(m, Message::User { .. })), tx);
        let raw_len = messages.len();
        let added = messages.iter().filter(|m| !self.transcripts.get(id).is_some_and(|t| t.contains_id(m.id()))).count();
        let cold = self.launch.cold_transcripts.contains_key(id);
        let first_raw = cold.then(|| messages.first().map(|m| m.id().to_owned())).flatten();
        let echoes = &mut self.composer_ext.attach.echoes;
        let gaps = &mut self.pages.gaps;
        let stream_gaps = &mut self.kernel.slots.get_mut(&crate::events::STREAM_GAPS).0;
        let (first, delivered) = self.transcript_edits.edit_or_insert(&mut self.transcripts, id, |t, first| {
            let island = if page.history { gaps.get(id.as_str()).cloned() } else { None };
            let closed = island.as_deref().is_some_and(|isl| page.cursor.is_none() || messages.iter().any(|m| m.id() <= isl));
            if page.history && t.has_cold() { t.unpack_all(); }
            // Memory and older history must never rewind a live delta or local echo.
            if page.history || stale { messages.retain(|m| !t.contains_id(m.id())); }
            let before_reconcile = t.messages.len();
            crate::attachments::reconcile(echoes, t, &messages);
            let echo_dropped = t.messages.len() != before_reconcile;
            let delivered: Vec<_> = messages.iter().map(|m| m.id().to_owned()).collect();
            if cold && !page.history && added == raw_len && let (Some(last), Some(next)) = (t.messages.last(), first_raw.as_deref()) && next > last.id() {
                gaps.insert(id.clone(), last.id().to_owned());
            }
            let dirty = if page.history {
                match island {
                    Some(island) => {
                        let under = t.messages.iter().position(|m| m.id() == island).map_or(0, |i| i + 1);
                        let (newer, mut older): (Vec<_>, Vec<_>) = messages.into_iter().partition(|m| m.id() > island.as_str());
                        t.messages.splice(under..under, newer);
                        older.append(&mut t.messages);
                        t.messages = older;
                        if closed { gaps.remove(id.as_str()); }
                    }
                    None if !messages.is_empty() => {
                        let mut combined = Vec::with_capacity(messages.len() + t.messages.len());
                        combined.extend(messages); combined.append(&mut t.messages); t.messages = combined;
                    }
                    None => {}
                }
                0
            } else {
                match stream_gaps.get_mut(id.as_str()) {
                    Some(gapped) => { t.merge_caught(messages, gapped); 0 }
                    None => t.merge_from(messages),
                }
            };
            let dirty = if echo_dropped { 0 } else { dirty };
            ((dirty != usize::MAX).then_some(dirty), (first, delivered))
        });
        if first && !page.history {
            let srv = self.pages.server().to_owned();
            self.pages.histories.forget(&srv, id);
            self.pages.gaps.remove(id);
            self.pages.remove_bridge(id);
            self.pages.cursor_recovered.remove(id);
        }
        if !page.history && !stale && page.epoch == cur_epoch { crate::subagents::marks::note_transcript(self, id); }
        self.settle_inbox(id, &delivered);
        let active_srv = crate::servers::runtime::active(self).clone();
        crate::restore::clear_boot_preview(self, &active_srv, id);
        if cold { self.launch.cold_transcripts.remove(id); }
        // Seed `History::Expanding` before `land_place` projects rows so `more_above` stays
        // true across boot preview -> `LATEST` -> `Filling` -> `Idle` without flipping the
        // `"above"` spacer or row 0's top spacing.
        self.schedule_history(page, tx);
        // A timeline read up from its end (a place kept from the last run) isn't carried to it.
        if (first || cold) && self.route == crate::Route::here(id.clone()) { session_view::jump::settle(self, tx); }
        // A place coming back whose row this page brought lands in this commit
        // (`session_view::returning`); one still further up waits on for the next.
        if !self.land_place(id, tx) { self.timeline_fx.ends.progress(id); }
        if page.history {
            // A page whose oldest raw server message didn't move strictly earlier (or repeated its
            // own cursor) stops paging instead of looping (`history-machine.ts` `stalled`). Tracking
            // raw server `stubs` keeps paging across pages of non-rendered message types (`synthetic`,
            // `system`, `idle`) and when history re-enters on an already-populated shared transcript.
            let id = id.clone();
            if let bridge::ReadOf::Before(sent) = &page.read_of {
                let oldest = crate::context_window::oldest_position(&page.stubs);
                self.step_history(&id, HistoryEvent::Landed { sent, cursor: page.cursor.clone(), oldest, added }, tx);
            }
            // Where the page leaves the reader is reported next frame; read on only from there.
            self.pages.clear_near_top(Some(&id));
            self.context_window_landed(&id);
        }
        self.window_read(&page.key.id, &page.stubs, page.history, page.cursor.is_none() || page.stubs.len() < page.asked);
    }

    pub fn poll_pages(&mut self, tx: &mut rune::Tx) -> bool {
        let active_route = match rune::Tracked::untracked(&self.route) {
            crate::Route::Session { id, server } if server == crate::servers::runtime::active(self) => Some(id.as_str()),
            _ => None,
        };
        rune::Tracked::untracked(&self.pages).set_active(active_route);
        rune::Tracked::untracked(&self.pages).sync_protected_tabs(rune::Tracked::version(&self.tabs), crate::servers::runtime::active(self), rune::Tracked::untracked(&self.tabs));
        let mut changed = false;
        let bounded = !crate::headless() || crate::harness_writes();
        let (mut started, mut cached_epoch, mut shown, mut seen) = (None, None, 0usize, 0usize);
        loop {
            // Cap adoption to 1 page per frame and wake immediately so multi-page landings slice cleanly.
            if bounded && (shown >= 1 || seen >= 32 || (seen > 0 && started.is_some_and(|s: Instant| s.elapsed() >= Duration::from_millis(3)))) {
                tx.wake_after(Duration::ZERO);
                break;
            }
            let Some(((epoch, result), _flight)) = self.pages.pool.as_ref().and_then(Pages::try_recv_delivered) else { break };
            let current_epoch = *cached_epoch.get_or_insert_with(|| self.pages.pool.as_ref().map_or(0, Pages::epoch));
            if bounded && started.is_none() { started = Some(Instant::now()); }
            seen += 1;
            let taken = result.as_ref().ok().is_some_and(|p| self.pages.pool.as_ref().is_some_and(|pool| pool.consume_taken(p)));
            if epoch != current_epoch { changed |= self.discard_obsolete_page(result, tx); continue; }
            // A late speculative response cannot rewind a transcript reconciled by an
            // explicit read while the speculative lane was still in flight.
            if let Ok(page) = &result && !page.explicit_open && self.pages.sync.live(&page.key.id) { continue; }
            if let Ok(page) = &result {
                // A prefetched page warms the cache. Resident transcripts also receive it
                // below, so a later tab visit can reuse it without reading again.
                changed |= self.judge_sends_by_page(&page.key.id, &page.messages);
                self.check_sends();
                if taken { continue; }
            }
            match result {
                Ok(page) if self.route == crate::Route::here(page.key.id.clone()) || self.opening.as_ref().is_some_and(|o| o.id == page.key.id) || self.transcripts.contains_key(&page.key.id) => {
                    self.land_polled_page(page, tx); shown += 1; changed = true;
                }
                Ok(page) if !page.history && self.page_key(&page.key.id).updated <= page.key.updated => {
                    changed |= crate::subagents::marks::note_messages(self, &page.key.id, &page.messages);
                }
                Err((key, bridge::ReadOf::Newest, _, error)) => {
                    let is_opening = self.opening.as_ref().is_some_and(|o| o.id == key.id);
                    let is_routed = self.route == crate::Route::here(key.id.clone());
                    let is_404 = error.status() == Some(404);
                    if is_404 && (is_opening || is_routed || self.services.session_states.get(crate::servers::runtime::active(self).as_str(), &key.id).is_some()) {
                        if is_opening { *self.opening = None; }
                        if rune::Tracked::untracked(&self.queue.starts).has_rollback(&key.id) { changed |= is_opening; } else { changed |= crate::session_state::missing(self, &key.id, tx); }
                    } else if is_opening {
                        *self.diag.status = error.to_string();
                        // What the timeline's loading row says: why, from the typed error (`crate::errors`).
                        let server = crate::servers::runtime::label(crate::servers::runtime::active(self));
                        let why = crate::errors::UserError::from_wire("Couldn't load this session", &server, &error).description().replace('\n', " ");
                        if let Some(o) = &mut *self.opening {
                            o.step(match error.kind { opencode_kit::wire_error::WireKind::PartialOutput { head, .. } => OpenEvent::Partial(why, head), _ => OpenEvent::Failed(why) });
                        }
                        changed = true;
                    } else if is_routed {
                        self.pages.remove_bridge(&key.id);
                        // A busy server is waited out; only silence that lasts is told (below).
                        if error.transient() { eprintln!("opencode-rune: session read failed: {error}"); } else { crate::status_toast::failed_wire(self, "Couldn't load this session", &error); changed = true; }
                    }
                }
                Err((key, bridge::ReadOf::Before(cursor), _, error)) => changed |= self.before_page_failed(key, cursor, error, tx),
                _ => {}
            }
        }
        // Run after draining `pool.results` so a ready page in the channel unwraps uniquely instead of cloning.
        if !bounded || shown == 0 { changed |= self.read_shown_session(tx); }
        changed |= self.poll_open(tx);
        changed |= self.tell_stall();
        // Each timed history (the first page's wait, a slow or stuck older page).
        if rune::Tracked::untracked(&self.pages).has_timed() {
            let server = rune::Tracked::untracked(&self.pages).server().to_owned();
            let timed = rune::Tracked::untracked(&self.pages).histories.timed(&server);
            rune::Tracked::untracked(&self.pages).has_timed.set(false);
            let mut any_timed = false;
            for id in timed {
                let routed = *rune::Tracked::untracked(&self.route) == crate::Route::here(id.clone());
                let expanding = matches!(
                    rune::Tracked::untracked(&self.pages).histories.get(&server, &id),
                    Some(History::Expanding { .. })
                );
                if routed || !expanding {
                    changed |= self.step_history(&id, HistoryEvent::Tick { now: Instant::now() }, tx);
                    any_timed |= is_timed_history(rune::Tracked::untracked(&self.pages).histories.get(&server, &id));
                } else {
                    any_timed = true;
                }
            }
            if any_timed {
                rune::Tracked::untracked(&self.pages).has_timed.set(true);
            }
        }
        changed | self.load_older(tx) | self.poll_cold_pack(tx)
    }
}
