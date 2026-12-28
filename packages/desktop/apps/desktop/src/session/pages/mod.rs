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
pub(crate) const WARM: usize = 2;
#[cfg(target_arch = "wasm32")]
pub(crate) const WARM: usize = 0;

pub(crate) mod bridge;
#[cfg(not(target_arch = "wasm32"))]
mod cache_ref;
pub(crate) mod cold_pack;
mod early;
mod machines;
mod poll;
mod ready;
mod shared;
mod shown;
mod sync;
mod worker;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use cache_ref::CacheRef;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) use worker::effective_next_cursor;
pub(crate) use shown::{HOVER_PREFETCH, poll_hover_prefetch};
pub(crate) use early::Early;
pub(crate) use machines::{History, Key, LATEST, OpenEvent, Opening};
use machines::{HOLD, Histories, HistoryEffect, HistoryEvent, Stall};
use poll::ColdPackProbe;

/// Session-page prefetch pool, each session's history above its latest page, and older pages
/// on scroll.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) sync: sync::Transcripts,
    pool: Option<Pages>,
    /// Each session's history, by (server, session) (`machines::History`).
    histories: Histories,
    /// Explicit near-top pagination state machine (`NearTopState` in `cold_pack.rs`).
    near_top: std::rc::Rc<std::cell::RefCell<cold_pack::NearTopState>>,
    /// Reactive signal bumped when active `near_top` flips so `loading_older` rebuilds `timeline-area`.
    near_top_track: std::rc::Rc<rune::Tracked<()>>,
    /// Shared waker slot so `on_near_top_if` wakes the window before `State::set` completes.
    wake: std::rc::Rc<std::cell::RefCell<Option<Waker>>>,
    /// The calm "still trying" toast (`machines::Stall`).
    stall: Stall,
    stall_after: Option<Duration>,
    /// Sessions whose boot preview was an island above the latest page (its place's turn, not
    /// the way to the end; `restore::preview`), by the island's last message: history fills
    /// the gap under it before it reads above it.
    gaps: HashMap<String, String>,
    /// Last accepted newest page's tail. A known empty baseline is not unknown provenance.
    page_tails: HashMap<String, Option<String>>,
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
    /// Cached `(route_ver, tabs_ver, checkout_ver, pages_ver)` stamp skipping redundant
    /// `set_active` / `sync_protected_tabs` calls on steady `poll_pages` frames.
    sync_stamp: std::cell::Cell<Option<(u64, u64, u64, u64)>>,
    /// Cached probe of `cold_pack` readiness across idle `poll_pages` frames.
    cold_pack_probe: std::cell::Cell<ColdPackProbe>,
}

/// How long the server may stay silent before the app says so.
const STALL_AFTER: Duration = Duration::from_secs(30);

impl State {
    #[cfg(feature = "frame-profile")] pub(crate) fn profile_take_requests(&self) -> usize {
        self.pool.as_ref().map_or(0, |p| p.with_queue_mut(0, |q| q.jobs.drain(..).count()))
    }

    pub(crate) fn set(&mut self, pages: Pages) {
        self.sync.clear();
        self.page_tails.clear();
        *self.wake.borrow_mut() = pages.wake.clone();
        self.histories.clear();
        self.clear_near_top(None);
        self.cursor_recovered.clear();
        self.revert_replace.clear();
        self.has_timed.set(false);
        self.sync_stamp.set(None);
        self.cold_pack_probe.set(ColdPackProbe::Unknown);
        for (id, h) in &self.bridges { pages.set_bridge_users(id.clone(), h.user_ids()); }
        self.pool = Some(pages);
    }

    /// Keeps only pages, histories, gaps, and bridges for sessions `keep` names.
    fn rest_inner(&mut self, keep: &dyn Fn(&str) -> bool, sync_drop: bool) {
        self.sync.retain(keep);
        let server = self.server().to_owned();
        self.evict_ready_and_bridges(keep, sync_drop);
        self.histories.retain(&server, keep);
        self.cold_pack.get_mut().retain(keep);
        self.sync_stamp.set(None);
        self.cold_pack_probe.set(ColdPackProbe::Unknown);
    }

    /// Drops one closed session's prefetched page, history, gap, and bridge immediately.
    pub(crate) fn forget(&mut self, id: &str) { self.forget_inner(id, false); }

    /// `wasm32` tab-hide variant: drops evicted loaded pages and reconnect bridges synchronously.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn forget_now(&mut self, id: &str) { self.forget_inner(id, true); }

    fn forget_inner(&mut self, id: &str, sync_drop: bool) {
        self.sync.forget(id);
        let server = self.server().to_owned();
        self.evict_ready_and_bridges(|k| k != id, sync_drop);
        self.histories.forget(&server, id);
        self.clear_near_top(Some(id));
        self.cold_pack.get_mut().forget(id);
        self.sync_stamp.set(None);
        self.cold_pack_probe.set(ColdPackProbe::Unknown);
    }

    /// Visits every user message id held in the reader's cached pages and active reconnect bridges.
    pub(crate) fn visit_user_message_ids(&self, visit: &mut impl FnMut(&str)) {
        if let Some(p) = &self.pool {
            p.with_queue((), |q| ready::visit_user_message_ids(&q.ready, visit));
        }
        for m in self.bridge_messages() {
            if let Message::User { id, .. } = m {
                visit(id);
            }
        }
    }

    pub(crate) fn has_pool(&self) -> bool { self.pool.is_some() }

    /// Non-swapping O(1) tri-state readiness probe for parked servers (`poll_pages`).
    pub(crate) fn parked_readiness(
        &self,
        fp: Option<cold_pack::ParkedFingerprint>,
        routed: Option<&str>,
        stall_suppressed: bool,
        now_inst: Instant,
    ) -> crate::tick::ParkedReadiness {
        use crate::tick::ParkedReadiness;
        if self.pool.as_ref().is_some_and(Pages::has_pending_results) || routed.is_some_and(|id| self.near_top.borrow().wants_poll(id)) {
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
            out = out.merge(cold_pack::parked_readiness(&self.cold_pack.borrow(), pfp, now_inst));
        }
        out
    }
    pub(crate) fn has_loaded(&self, id: &str) -> bool { self.pool.as_ref().is_some_and(|p| p.has_loaded(id)) }
    pub(crate) fn has_pending_or_ready(&self, id: &str) -> bool { self.pool.as_ref().is_some_and(|p| p.has_pending_or_ready(id)) }
    pub(crate) fn is_fetching_newest(&self, id: &str) -> bool { self.pool.as_ref().is_some_and(|p| p.is_fetching_newest(id)) }
    #[inline]
    fn has_timed(&self) -> bool { self.has_timed.get() }

    pub(crate) fn set_active(&self, id: Option<&str>) {
        if let Some(pool) = &self.pool { pool.set_active(id); }
    }
    /// The server the pool reads (its base URL; empty for a fixture's).
    pub(crate) fn server(&self) -> &str { self.pool.as_ref().map_or("", |p| p.server.as_str()) }

    fn clear_near_top(&self, id: Option<&str>) {
        if self.near_top.borrow_mut().clear(id) { rune::Tracked::touch(self.near_top_track.as_ref()); }
    }
    fn note_page_landed(&self, id: &str, tx: &mut rune::Tx) {
        if self.near_top.borrow_mut().on_page_landed(id) {
            rune::Tracked::touch(self.near_top_track.as_ref());
            tx.wake_after(Duration::ZERO);
        }
    }

    /// Records raw `El::on_near_top_if` crossings for `id` alongside current `at_end_or_due`,
    /// returning `true` only when the active near-top flip alters the slow older-page indicator.
    pub(crate) fn set_near_top(&self, id: &str, raw_near: bool, at_end_or_due: bool) -> bool {
        let flipped = self.near_top.borrow_mut().on_raw(id, raw_near, at_end_or_due);
        if flipped {
            rune::Tracked::touch(self.near_top_track.as_ref());
            if let Some(wake) = self.wake.borrow().clone() { wake(); }
        }
        flipped && matches!(self.histories.get(self.server(), id), Some(History::Loading { slow: true, .. }))
    }

    /// Whether `id`'s transcript has a gap under its boot preview still to read.
    pub(crate) fn gap(&self, id: &str) -> bool { self.gaps.contains_key(id) }
    /// Whether a load still due for `id` (its first history, a gap, a bridge) will settle the
    /// window when it lands.
    pub(crate) fn awaiting_settle(&self, id: &str) -> bool {
        self.bridges.contains_key(id)
            || self.gaps.contains_key(id)
            || matches!(self.histories.get(self.server(), id), Some(History::Expanding { .. } | History::Filling { .. }))
    }
    /// Whether `id`'s first read is done: its latest page and the history behind it landed.
    pub(crate) fn first_read_done(&self, id: &str) -> bool {
        matches!(self.histories.get(self.server(), id), Some(History::Idle { .. } | History::Loading { .. } | History::Failed { .. } | History::Exhausted))
    }
    /// The session whose timeline stands actively near its top; empty when none does.
    pub(crate) fn near_top(&self) -> std::cell::Ref<'_, str> {
        std::cell::Ref::map(self.near_top.borrow(), cold_pack::NearTopState::active_str)
    }
    /// An older page for `id` has taken longer than the opening hold while scrolled near the top.
    pub(crate) fn loading_older(&self, id: &str) -> bool {
        rune::Tracked::token(self.near_top_track.as_ref()).record();
        self.near_top.borrow().is_active_for(id)
            && matches!(self.histories.get(self.server(), id), Some(History::Loading { slow: true, .. }))
    }
    /// Whether a page before `id`'s oldest loaded message is still to read.
    pub(crate) fn more_above(&self, id: &str) -> bool {
        self.histories.get(self.server(), id).and_then(History::cursor).is_some()
    }
    /// Whether session `id`'s history state is awaiting a `Before(cursor)` page.
    fn awaits_history(&self, id: &str, cursor: &str) -> bool { self.histories.awaits(self.server(), id, cursor) }
}

#[derive(Clone)]
pub(crate) struct Page {
    /// Connection freshness epoch under which this page was read.
    pub(crate) epoch: u64,
    /// Came from an explicit read, rather than a speculative prefetch.
    pub(crate) explicit_open: bool,
    pub(crate) key: Key,
    pub(crate) messages: Vec<Message>,
    pub(crate) cursor: Option<String>,
    /// Its messages' ids, kinds and times, in the server's order (context_window).
    pub(crate) stubs: Vec<crate::context_window::Stub>,
    /// How many messages the read asked for: a page with fewer is the session's first.
    pub(crate) asked: usize,
    pub(crate) history: bool,
    /// Which read it answers (`history` for every one but the newest page's).
    pub(crate) read_of: bridge::ReadOf,
    pub(crate) images: Vec<crate::attachments::PreparedImage>,
    pub(crate) bytes: usize,
    /// How the reader got it, for the open's trace.
    pub(crate) read: crate::telemetry::Read,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Lane { Speculative, Resident, Foreground }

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
    fn one(key: Key, cursor: String) -> Self {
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
    pool_id: worker::PoolId,
    epoch: u64,
    active_session: Option<String>,
    jobs: VecDeque<Job>,
    active: HashSet<(u64, Key, Option<String>, bool)>,
    ready: ready::ReadyCache,
    protected_tabs: HashSet<String>,
    bridge_users: HashMap<String, Vec<String>>,
    failed: HashMap<Key, Instant>,
    /// When the open lane's reads began failing to get an answer; cleared by one that does.
    health: LaneHealth,
}

impl Queue {
    /// Marks warm ready pages stale-while-revalidate by advancing `epoch` instead of dropping
    /// cached bodies, so tab switches across SSE blips stay instant while revalidating.
    fn bump_epoch(&mut self) {
        let prev = self.epoch;
        self.epoch = self.epoch.wrapping_add(1);
        self.active.clear();
        for j in &mut self.jobs { j.epoch = self.epoch; j.retry = worker::RetryState::Ready; }
        worker::abort_epoch(self.pool_id, prev);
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
pub(crate) struct FetchOpts {
    /// True for explicit opened-session/history reads (opts into `media:` refs); false for
    /// speculative prefetches so unvisited projects are never activated on the server.
    pub(crate) explicit_open: bool,
    /// True only on single-message fallback (`limit=1` or `/message/<id>`) after a multi-message
    /// page exceeded the standard 32 MiB inline budget.
    pub(crate) single_message: bool,
}

use ready::{DeliveredOutcome, OwnedMessages, OwnedPage, from_fixture_result};
use shared::SharedQueue;
type Shared = Arc<SharedQueue>;
type DeliveredPage = ((u64, DeliveredOutcome), Option<shared::PageFlight>);
type WorkerIo = (Fetch, Sender<DeliveredPage>, Waker, Arc<rune::ImageCache>);
pub(crate) type Fetch = Arc<dyn Fn(&str, FetchOpts) -> opencode_kit::async_task::BoxFuture<'static, Result<WireMessagePage, opencode_kit::wire_error::WireError>> + Send + Sync>;
pub(crate) type PageOutcome = Result<Arc<Page>, (Key, bridge::ReadOf, bool, opencode_kit::wire_error::WireError)>;
pub(crate) type PageResult = (u64, PageOutcome);

pub(crate) struct Pages {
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
        if let Some(old) = self.shared.lock_mut().step(QueueEvent::Stop) {
            worker::abort_pool(old.pool_id);
        }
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
    #[cfg(any(all(not(target_arch = "wasm32"), feature = "stories"), feature = "frame-profile"))] pub(crate) fn fixture(ready: impl IntoIterator<Item = Arc<Page>>) -> (Self, Sender<PageResult>) {
        let (_unused, results) = channel();
        let (send, fixture_results) = channel();
        let mut q = Queue::default();
        for arc in ready {
            let page = Arc::try_unwrap(arc).unwrap_or_else(|p| (*p).clone());
            q.ready.entries.push_back(ready::ReadyEntry::Cached { entry: Box::new(OwnedPage { page, prepared: None }), loaded_at: Instant::now() });
        }
        (Self { shared: SharedQueue::new(QueueState::Running(Box::new(q))), pool: worker::PoolHandle::none(), results, fixture_results: Some(fixture_results), peeked: std::cell::RefCell::new(None), last_active: std::cell::RefCell::new(None), tabs_ver: std::cell::Cell::new(u64::MAX), wake: None, server: String::new(), early: None, io: None }, send)
    }

    pub(crate) fn live(server: Server, wake: Waker, early: Option<Early>, images: Arc<rune::ImageCache>) -> Self {
        let base = server.base.clone();
        let mut pages = Self::new(early::fetch(server), wake, images);
        pages.server = base;
        pages.early = early;
        pages
    }

    pub(crate) fn new(fetch: Fetch, wake: Waker, images: Arc<rune::ImageCache>) -> Self {
        let shared = SharedQueue::new(QueueState::default());
        let (out, results) = channel();
        let io = (fetch, out, wake.clone(), images);
        let pool = worker::PoolHandle::register(&shared, &io);
        Self { shared, pool, results, fixture_results: None, peeked: std::cell::RefCell::new(None), last_active: std::cell::RefCell::new(None), tabs_ver: std::cell::Cell::new(u64::MAX), wake: Some(wake), server: String::new(), early: None, io: Some(io) }
    }

    pub(crate) fn has_loaded(&self, id: &str) -> bool { self.with_queue(false, |q| q.ready.entries.iter().any(|e| e.is_loaded() && e.page().key.id == id)) }
    pub(crate) fn is_fetching_newest(&self, id: &str) -> bool { self.with_queue(false, |q| q.is_fetching_newest(id)) }
    pub(crate) fn has_pending_or_ready(&self, id: &str) -> bool {
        self.with_queue(false, |q| {
            q.is_fetching_newest(id)
                || q.ready.entries.iter().any(|e| e.is_loaded() && e.page().epoch == q.epoch && e.page().key.id == id && e.page().explicit_open)
        })
    }
    pub(crate) fn clear_ready(&self) { self.with_queue_mut((), Queue::bump_epoch); }
    #[inline] pub(crate) fn epoch(&self) -> u64 { self.shared.epoch() }
    #[inline] pub(crate) fn is_stalled(&self) -> bool { self.shared.is_stalled() }

    /// Non-destructive O(1) readiness probe on `self.results` (peeks at most 1 result).
    pub(crate) fn has_pending_results(&self) -> bool {
        self.peeked.borrow().is_some()
            || self.results.try_recv().ok().is_some_and(|item| { *self.peeked.borrow_mut() = Some(item); true })
            || self.fixture_results.as_ref().and_then(|rx| rx.try_recv().ok()).is_some_and(|res| { *self.peeked.borrow_mut() = Some(from_fixture_result(res)); true })
    }

    #[inline]
    fn try_recv_delivered(&self) -> Option<DeliveredPage> {
        self.peeked
            .borrow_mut()
            .take()
            .or_else(|| self.results.try_recv().ok())
            .or_else(|| self.fixture_results.as_ref().and_then(|rx| rx.try_recv().ok()).map(from_fixture_result))
    }
    /// Memory is ready before the worker wakes the app, so a click racing that wake can paint.
    pub(crate) fn peek(&self, id: &str) -> Option<Arc<Page>> { self.with_queue_mut(None, |q| ready::peek(&mut q.ready, id)) }
    fn take_delivery(&self, slot_id: u64) -> Option<ready::PendingDelivery> { self.with_queue_mut(None, |q| ready::take_delivery(&mut q.ready, slot_id)) }
    fn settle_unadopted_delivery(&self, slot_id: u64) {
        let mut evicted = Vec::new();
        self.with_queue_mut((), |q| ready::settle_unadopted_delivery(&mut q.ready, &q.protected_tabs, slot_id, ENTRIES, MEMORY_BYTES, &mut evicted));
        if !evicted.is_empty() { opencode_ui::drop_off_ui(evicted); }
    }
    fn cache_delivered(&self, entry: Box<OwnedPage>, loaded_at: Instant) {
        let mut evicted = Vec::new();
        self.with_queue_mut((), |q| ready::cache_delivered(&mut q.ready, &q.protected_tabs, q.epoch, entry, loaded_at, ENTRIES, MEMORY_BYTES, &mut evicted));
        if !evicted.is_empty() { opencode_ui::drop_off_ui(evicted); }
    }
    fn adopt_meta(&self, page: &Page) {
        let mut evicted = Vec::new();
        self.with_queue_mut((), |q| ready::adopt_meta(&mut q.ready, &q.protected_tabs, page, &mut evicted));
        if !evicted.is_empty() { opencode_ui::drop_off_ui(evicted); }
    }
    fn evict_ready(&self, id: &str) {
        let mut evicted = Vec::new();
        self.with_queue_mut((), |q| ready::evict_id(&mut q.ready, id, &mut evicted));
        if !evicted.is_empty() { opencode_ui::drop_off_ui(evicted); }
    }
    fn set_bridge_users(&self, id: String, uids: Vec<String>) {
        self.with_queue_mut((), |q| if uids.is_empty() { q.bridge_users.remove(&id); } else { q.bridge_users.insert(id, uids); });
    }
    fn remove_bridge_users(&self, id: &str) { self.with_queue_mut((), |q| { q.bridge_users.remove(id); }); }
    fn take_for_open(&self, id: &str) -> ready::OpenCache { self.with_queue_mut(ready::OpenCache::Miss, |q| ready::take_for_open(&mut q.ready, id)) }

    pub(crate) fn request(&self, key: Key, foreground: bool) { self.enqueue(Job::new(key, if foreground { Lane::Foreground } else { Lane::Speculative }, false, None, LATEST)); }
    /// Background refresh of a resident inactive transcript (`P2`): keeps `explicit_open` without
    /// starving `P0`/`P1` foreground opens.
    pub(crate) fn request_resident(&self, key: Key) { self.enqueue(Job::new(key, Lane::Resident, true, None, LATEST)); }
    /// The `limit` messages before `cursor`.
    pub(crate) fn history(&self, key: Key, cursor: String, limit: usize) { self.enqueue(Job::new(key, Lane::Speculative, false, Some(cursor), limit)); }
    /// Older page read for a reconnect bridge: runs on `Lane::Resident` so transient failures retry.
    fn bridge(&self, key: Key, cursor: String, limit: usize) { self.enqueue(Job::new(key, Lane::Resident, true, Some(cursor), limit)); }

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
                    #[cfg(not(target_arch = "wasm32"))] let _ = opencode_kit::async_task::block_on_fast(worker::read(&shared, &fetch, &out, &wake, &images, true, cb_job));
                    #[cfg(target_arch = "wasm32")] let _ = opencode_kit::async_task::spawn_async("session-pages", async move { let _ = worker::read(&shared, &fetch, &out, &wake, &images, true, cb_job).await; });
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
        if let Some(io) = &self.io { worker::pump_web(&self.shared, io); }
    }
}

fn now() -> Instant { Instant::now() }

#[inline]
fn is_timed_history(h: Option<&History>) -> bool {
    matches!(h, Some(History::Expanding { .. } | History::Filling { .. } | History::Loading { .. }))
}

impl crate::App {
    pub(crate) fn show_page(&mut self, page: &Page, tx: &mut rune::Tx) { self.show_page_with(page, None, false, tx); }

    fn show_page_with(&mut self, page: &Page, owned: Option<OwnedMessages>, from_cache: bool, tx: &mut rune::Tx) {
        self.tail_page(&page.key.id);
        let shown = Instant::now();
        self.merge_page(page, owned, from_cache, tx);
        crate::telemetry::page(&page.key.id, page.history, &page.read, (shown, Instant::now()));
    }

    fn merge_joined(&mut self, page: &Page, owned: Option<OwnedMessages>, from_cache: bool, tx: &mut rune::Tx) {
        self.merge_joined_with(page, owned, from_cache, false, tx);
    }

    fn merge_joined_with(&mut self, page: &Page, mut owned: Option<OwnedMessages>, from_cache: bool, shared_cursor: bool, tx: &mut rune::Tx) {
        let id = &page.key.id;
        let cur_epoch = self.pages.pool.as_ref().map_or(0, Pages::epoch);
        let stale_cache = !page.explicit_open
            || (from_cache && (page.epoch != cur_epoch || self.page_key(id).updated > page.key.updated));
        if !page.history && !from_cache && let Some(pool) = &self.pages.pool { pool.adopt_meta(page); }
        if page.explicit_open && !page.history && !from_cache && page.epoch == cur_epoch { self.pages.sync.server_read(id); }
        // A page this window read goes into the server's copy, for its other windows too.
        crate::windows::peer::touch(self);
        if let Some(o) = &mut *self.opening && o.id == *id && !page.history { o.step(OpenEvent::Received); }
        crate::session_state::known(self, id, tx);
        self.composer_ext.attach.adopt(&page.images);
        let slice = owned.as_ref().map_or(page.messages.as_slice(), OwnedMessages::as_slice);
        // ReadOf::One, older history, speculative reads and stream edits cannot move this
        // boundary. Use the page, never t.messages.last(): a later event can already be there.
        if !page.history && !stale_cache && page.epoch == cur_epoch {
            if let Some(last) = slice.last().filter(|m| !m.id().is_empty()) {
                self.pages.page_tails.insert(id.clone(), Some(last.id().to_owned()));
            } else if page.cursor.is_none() {
                self.pages.page_tails.insert(id.clone(), None);
            }
        }
        self.note_start_page(id, slice.iter().any(|m| !matches!(m, Message::User { .. })), tx);
        let raw_len = slice.len();
        let added = slice.iter().filter(|m| !self.transcripts.get(id).is_some_and(|t| t.contains_id(m.id()))).count();
        let cold = self.launch.cold_transcripts.contains_key(id);
        let unsent = rune::Tracked::untracked(&self.unsent);
        let echoes = &mut self.composer_ext.attach.echoes;
        let gaps = &mut self.pages.gaps;
        let had_gap = !page.history && !stale_cache && self.transcript_edits.has_unhealed_gap(id);
        let (first, delivered, prepended) = self.transcript_edits.edit_or_insert_with_gap(&mut self.transcripts, id, |t, first, stream_gap| {
            // Fast path: adopt worker-prepared `Transcript` directly into an empty hot transcript
            // with zero `Vec<Message>` clone, zero `shrink_to_fit`, and zero UI-thread index rebuild.
            if !page.history && !t.has_cold() && t.messages.is_empty() && matches!(owned, Some(OwnedMessages::Prepared(_))) {
                let Some(OwnedMessages::Prepared(prepared)) = owned.take() else { unreachable!() };
                crate::attachments::reconcile(echoes, t, &prepared.messages);
                let delivered: Vec<_> = prepared.messages.iter().map(|m| m.id().to_owned()).collect();
                let dirty = if stale_cache {
                    t.adopt_prepared(prepared)
                } else {
                    match stream_gap { Some(gapped) => t.merge_caught_prepared(prepared, gapped), None => t.adopt_prepared(prepared) }
                };
                return ((dirty != usize::MAX).then_some(dirty), (first, delivered, 0usize));
            }
            let mut messages = owned.take().map_or_else(|| page.messages.clone(), OwnedMessages::into_vec);
            let island = if page.history { gaps.get(id.as_str()).cloned() } else { None };
            // Avoid unconditional `t.unpack_all()` on history prepend: unpack only the overlapping
            // cold suffix when an island/ID intersects a cold chunk; disjoint older history pages
            // prepend directly before `cold.chunks()[0]` with zero decompression.
            let mut unpacked_cold = false;
            if page.history && t.has_cold() && island.is_some() {
                let earliest = island.as_deref().and_then(|isl| t.cold.chunk_index_of(isl)).into_iter()
                    .chain(messages.iter().filter_map(|m| t.cold.chunk_index_of(m.id()))).min();
                if let Some(idx) = earliest { unpacked_cold = t.unpack_from(idx) > 0; }
            }
            let overlap_at = island.as_deref().and_then(|isl| {
                let end = t.messages.iter().position(|m| m.id() == isl).map_or(t.messages.len(), |i| i + 1);
                messages.iter().position(|m| m.id() == isl || t.messages[..end].iter().any(|o| o.id() == m.id()))
            });
            let closed = island.is_some() && (page.cursor.is_none() || overlap_at.is_some());
            // Memory and older history must never rewind a live delta or local echo.
            let mut split_older = Vec::new();
            let mut seen_new = HashSet::new();
            if page.history && island.is_some() {
                if let Some(at) = overlap_at {
                    let newer = messages.split_off(at);
                    split_older = std::mem::replace(&mut messages, newer);
                    split_older.retain(|m| !t.contains_id(m.id()) && (m.id().is_empty() || seen_new.insert(m.id().to_owned())));
                }
                messages.retain(|m| !t.contains_id(m.id()) && (m.id().is_empty() || seen_new.insert(m.id().to_owned())));
            } else if page.history || (stale_cache && !cold) {
                messages.retain(|m| !t.contains_id(m.id()) && (m.id().is_empty() || seen_new.insert(m.id().to_owned())));
            }
            let before_reconcile = t.messages.len();
            crate::attachments::reconcile(echoes, t, &messages);
            if !split_older.is_empty() { crate::attachments::reconcile(echoes, t, &split_older); }
            let echo_dropped = t.messages.len() != before_reconcile;
            let delivered: Vec<_> = split_older.iter().chain(messages.iter()).map(|m| m.id().to_owned()).collect();
            let lifted = if !page.history && unsent.has_unresolved_for_session(id) { crate::send_failed::lift_unresolved_echoes(unsent, t, &messages) } else { Vec::new() };
            let disjoint_preview = cold && !page.history && !t.messages.is_empty() && !messages.is_empty() && !messages.iter().any(|m| t.contains_id(m.id()));
            if cold && !page.history && added == raw_len && page.cursor.is_some() && let Some(last) = t.messages.last() {
                gaps.insert(id.clone(), last.id().to_owned());
            }
            let mut prepended = 0usize;
            let dirty = if page.history {
                let prev_len = t.messages.len();
                let mut cold_prepended = false;
                match island {
                    Some(island) => {
                        let under = t.messages.iter().position(|m| m.id() == island).map_or(0, |i| i + 1);
                        t.messages.splice(under..under, messages);
                        if t.messages.len() != prev_len { t.bump_structural_rev(); }
                        if !split_older.is_empty() {
                            if t.has_cold() {
                                if t.prepend_cold_messages(&split_older) { cold_prepended = true; }
                                else if t.merge_from(split_older) != usize::MAX { unpacked_cold = true; }
                            } else { t.prepend_hot_messages(split_older); }
                        }
                        if closed { gaps.remove(id.as_str()); }
                    }
                    None if !messages.is_empty() => {
                        // A shared bridge page can belong inside a sparse transcript.
                        // Blind prepend would turn a later hit into a false earlier witness.
                        if shared_cursor {
                            if t.merge_from(messages) != usize::MAX { unpacked_cold = true; }
                        } else if t.has_cold() {
                            if t.prepend_cold_messages(&messages) { cold_prepended = true; }
                            else if t.merge_from(messages) != usize::MAX { unpacked_cold = true; }
                        } else { let n = t.prepend_hot_messages(messages); if prev_len > 0 { prepended = n; } }
                    }
                    None => {}
                }
                if unpacked_cold || cold_prepended || t.messages.len() != prev_len { 0 } else { usize::MAX }
            } else if disjoint_preview {
                if !stale_cache && let Some(gapped) = stream_gap {
                    let unseen = gapped.remove(opencode_kit::model::UNSEEN);
                    for m in &messages {
                        let Message::Assistant(new) = m else { continue };
                        let open = new.completed.is_none() && !new.has_error();
                        if unseen && open { gapped.insert(new.id.clone()); }
                        if !open { gapped.remove(&new.id); }
                    }
                }
                let from = t.messages.len();
                t.messages.extend(messages);
                t.bump_structural_rev();
                from
            } else if stale_cache {
                if messages.is_empty() { usize::MAX } else { t.merge_missing(messages) }
            } else {
                match stream_gap {
                    Some(gapped) => { t.merge_caught(messages, gapped); 0 }
                    None => t.merge_from(messages),
                }
            };
            let lifted_any = !lifted.is_empty();
            if lifted_any { t.messages.extend(lifted); t.bump_structural_rev(); }
            let pure = if first || echo_dropped || lifted_any { 0 } else { prepended };
            let dirty = if pure > 0 { None } else if echo_dropped || lifted_any { Some(0) } else { (dirty != usize::MAX).then_some(dirty) };
            (dirty, (first, delivered, pure))
        });
        if !first && prepended > 0 { self.transcript_edits.record_prepend(id, prepended); }
        if first && !page.history {
            let srv = self.pages.server().to_owned();
            self.pages.histories.forget(&srv, id);
            self.pages.gaps.remove(id);
            self.pages.remove_bridge(id);
            self.pages.cursor_recovered.remove(id);
        }
        if !page.history && !stale_cache {
            self.transcript_edits.clear_gap_anchor(id);
            crate::reconnect::page_in(self, id);
            if page.epoch == cur_epoch { crate::subagents::marks::note_transcript(self, id); }
        }
        self.settle_inbox(id, &delivered);
        let active_srv = crate::servers::runtime::active(self).clone();
        crate::restore::clear_boot_preview(self, &active_srv, id);
        if cold { self.launch.cold_transcripts.remove(id); }
        if rune::Tracked::untracked(&self.unsent).has_unresolved_for_session(id) { self.show_outbox(); }
        // Seed `History::Expanding` before `land_place` projects rows so `more_above` stays
        // true across boot preview -> `LATEST` -> `Filling` -> `Idle` without flipping the
        // `"above"` spacer or row 0's top spacing.
        self.schedule_history(page, tx);
        if (first || cold || had_gap) && self.route == crate::Route::here(id.clone()) { session_view::line_reveal::settle(self, tx); if first || cold { session_view::jump::settle(self, tx); } else { session_view::jump::settle_in_place(self, tx); } }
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
                let gap_open = self.pages.gaps.contains_key(&id);
                self.step_history(&id, HistoryEvent::Landed { sent, cursor: page.cursor.clone(), oldest, added, gap_open, now: Instant::now() }, tx);
            }
            // Wait one frame for layout/anchoring before reconciling proximity for the next page.
            self.pages.note_page_landed(&id, tx);
            self.context_window_landed(&id);
        }
        if rune::Tracked::untracked(&self.timeline_fx.ends).due(id) { tx.wake_after(Duration::ZERO); }
        self.window_read(&page.key.id, &page.stubs, page.history, page.cursor.is_none() || page.stubs.len() < page.asked);
    }
}
