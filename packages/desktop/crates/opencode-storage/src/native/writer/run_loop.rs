//! Drives the storage thread: queued commands, timers, search work, and idle collection.

use std::io::Write as _;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use rune_core::machine::Attempt;

use super::durability::WalEvent;
use super::reserve::Reservation;
use super::rows::{self, cmd_name, slow};
use super::{HandoffWrite, Msg, Stamp, Writer, ran, stats, with_unsynced};
use crate::machine::draft_gc::{self, BLOB_GRACE_MS, DraftGcEvent, STARTUP_COLLECT_DELAY_MS};
use crate::machine::write_behind::WriteBehindEvent;
use crate::native::{SharedQueue, boot_record, handoff_packet, import, lock_queue, schema, search};
use crate::{FlushReason, Loaded};

/// Quiet delay before running background FTS5 indexing after a commit dirties a draft or copy;
/// an active search query promotes `Cooling` to `Pending` immediately.
const SEARCH_INDEX_DELAY: Duration = Duration::from_secs(45);
/// Idle grace period before `opencode-storage` releases SQLite's page cache (`PRAGMA shrink_memory`)
/// and drains its thread-local allocator heap via `rune_core::task::idle()`.
const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
/// Minimum interval between consecutive `rune_core::task::idle()` runs on `opencode-storage`.
const IDLE_COLLECT_MIN_GAP: Duration = Duration::from_secs(30);

/// Explicit state machine tracking whether `opencode-storage` has done work since its last idle
/// thread-heap collection (with a `30 s` minimum gap matching `rune_core::task::Tidy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleHeap {
    Clean { last: Option<Instant> },
    Dirty { last: Option<Instant> },
    Cooling { last: Option<Instant>, deadline: Instant },
}

enum IdleHeapEvent { Work, Idle { now: Instant } }
enum IdleHeapStep { None, WaitUntil(Instant), Collect }

fn step_idle_heap(state: &mut IdleHeap, event: IdleHeapEvent) -> IdleHeapStep {
    match (*state, event) {
        (IdleHeap::Clean { last } | IdleHeap::Dirty { last } | IdleHeap::Cooling { last, .. }, IdleHeapEvent::Work) => {
            *state = IdleHeap::Dirty { last };
            IdleHeapStep::None
        }
        (IdleHeap::Dirty { last }, IdleHeapEvent::Idle { now }) => {
            let quiet = now + IDLE_COLLECT_DELAY;
            let deadline = last.map_or(quiet, |prev| (prev + IDLE_COLLECT_MIN_GAP).max(quiet));
            *state = IdleHeap::Cooling { last, deadline };
            IdleHeapStep::WaitUntil(deadline)
        }
        (IdleHeap::Cooling { deadline, .. }, IdleHeapEvent::Idle { now }) if now >= deadline => {
            *state = IdleHeap::Clean { last: Some(now) };
            IdleHeapStep::Collect
        }
        (IdleHeap::Cooling { deadline, .. }, IdleHeapEvent::Idle { .. }) => IdleHeapStep::WaitUntil(deadline),
        (IdleHeap::Clean { .. }, IdleHeapEvent::Idle { .. }) => IdleHeapStep::None,
    }
}

impl Writer {
    pub(crate) fn run(mut self, rx: Receiver<Msg>, queue: SharedQueue, urgent: Arc<std::sync::atomic::AtomicU64>) {
        let (gc, effects) = draft_gc::initial(&mut self.seq, (self.clock)(), STARTUP_COLLECT_DELAY_MS);
        self.gc = gc;
        self.gc_effects(effects);
        let mut idle_heap = IdleHeap::Clean { last: None };
        loop {
            // Take what's queued, then say whether a buffer's timer will wake this thread: until
            // it does, coalesced writes are queued without a wake.
            loop {
                let armed = self.buffer_armed();
                if !self.drain_queued(&queue, Some(armed), &mut idle_heap, true) {
                    break;
                }
            }
            let admitted = urgent.load(std::sync::atomic::Ordering::Acquire);
            let msg = match rx.try_recv() {
                Ok(m) => Ok(m),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(RecvTimeoutError::Disconnected),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    let query = {
                        let mut q = lock_queue(&queue);
                        if !q.cmds.is_empty() { continue }
                        if matches!(self.search, search::State::BeforeFrame) { None } else { q.queries.pop() }
                    };
                    if let Some(query) = query {
                        let _ = step_idle_heap(&mut idle_heap, IdleHeapEvent::Work);
                        if self.search.is_cooling()
                            && self.search_backoff.is_none_or(|until| Instant::now() >= until)
                        {
                            self.search.promote();
                            self.timers.insert("search", None);
                            self.search_backoff = None;
                        }
                        let needs_conn = !matches!(self.search, search::State::Unavailable(_));
                        if needs_conn && self.ensure_connected().is_err() {
                            query.unavailable("disk I/O error".into());
                        } else {
                            let retry_tokenizer = match &self.search {
                                search::State::NeedsTokenizer(work, _) => Some(*work),
                                _ => None,
                            };
                            if let Some(work) = retry_tokenizer {
                                self.search = match search::register_tokenizer(&self.conn) {
                                    Ok(()) => {
                                        self.search_backoff = None;
                                        search::State::Ready(work)
                                    }
                                    Err(e) => search::State::NeedsTokenizer(work, e.to_string()),
                                };
                            } else if matches!(self.search, search::State::NeedsInit) {
                                self.init_search();
                            }
                            match &self.search {
                                search::State::Ready(_) => {
                                    use search::query::Completion;
                                    match query.run(&mut self.conn, &urgent, admitted, self.search.has_work()) {
                                        Completion::Done => {},
                                        Completion::Yield(q) => lock_queue(&queue).queries.replace(q),
                                        Completion::AwaitIndex(q) => lock_queue(&queue).queries.wait(q),
                                    }
                                }
                                search::State::NeedsInit => query.unavailable("disk I/O error".into()),
                                search::State::NeedsTokenizer(_, why) | search::State::Unavailable(why) => {
                                    query.unavailable(why.clone());
                                }
                                search::State::BeforeFrame => unreachable!(),
                            }
                        }
                        let _ = self.fire_due();
                        continue;
                    }
                    if matches!(self.search, search::State::Ready(search::Work::Pending)) && !self.is_detached() {
                        use search::index::Step;
                        let _ = step_idle_heap(&mut idle_heap, IdleHeapEvent::Work);
                        // Derived data: unsynced like every commit here (`commit`).
                        let stepped = with_unsynced(&mut self.conn, |c| search::index::step(c, &urgent, &mut self.search_cache));
                        match stepped {
                            Ok(Step::Done { key, work_us, commit_us }) => {
                                stats::record_search_tx();
                                self.wal_unsynced(false);
                                if work_us + commit_us >= 250_000 {
                                    writeln!(std::io::stderr(), "opencode-storage: indexing {key:?} for search took {work_us} us, its commit {commit_us} us").ok();
                                }
                                let _ = self.fire_due();
                                continue;
                            }
                            Ok(Step::Yielded) => continue,
                            Ok(Step::Empty) => {
                                self.search = search::State::Ready(search::Work::Drained);
                                self.conn.execute_batch("PRAGMA shrink_memory").ok();
                                opencode_kit::model::release_tls_zstd_contexts();
                            }
                            Err(e) if super::reopen::is_recoverable_io(&e) => {
                                if self.recover_io_error() {
                                    if matches!(self.search, search::State::Ready(_)) {
                                        continue;
                                    }
                                } else if !self.is_detached() {
                                    if self.reopen.can_recover() {
                                        let until = Instant::now() + super::reopen::COOLDOWN;
                                        self.search = search::State::Ready(search::Work::Cooling);
                                        self.timers.insert("search", Some((self.seq.next(), until)));
                                        self.search_backoff = Some(until);
                                        // Keep waiting live queries queued until cooldown retries indexing.
                                        continue;
                                    }
                                    self.search = search::State::Unavailable(e.to_string());
                                }
                            }
                            Err(e) => self.search = search::State::Unavailable(e.to_string()),
                        }
                        // A still-open query whose answer was partial gets a final answer (or
                        // unavailable) without a timer, another keystroke or one wake per row.
                        if lock_queue(&queue).queries.indexing_finished() { continue; }
                    }
                    let now = Instant::now();
                    let idle_due = match step_idle_heap(&mut idle_heap, IdleHeapEvent::Idle { now }) {
                        IdleHeapStep::Collect => {
                            self.search_cache.clear_entries();
                            let now_ms = (self.clock)();
                            self.touched.retain(|_, t| now_ms.saturating_sub(*t) < BLOB_GRACE_MS / 2);
                            self.touched.shrink_to_fit();
                            rows::shrink_memory(&self.conn, &self.sqlite_bytes);
                            opencode_kit::model::release_tls_zstd_contexts();
                            rune_core::task::idle();
                            None
                        }
                        IdleHeapStep::WaitUntil(due) => Some(due),
                        IdleHeapStep::None => None,
                    };
                    let timer_due = self.timers.values().filter_map(|t| t.map(|(_, due)| due)).min();
                    match (timer_due, idle_due) {
                        (Some(a), Some(b)) => rx.recv_timeout(a.min(b).saturating_duration_since(Instant::now())),
                        (Some(due), None) | (None, Some(due)) => rx.recv_timeout(due.saturating_duration_since(Instant::now())),
                        (None, None) => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    }
                }
            };
            // Commands made before the message (a flush, the first frame, a stop) come first.
            self.drain_queued(&queue, None, &mut idle_heap, false);
            match msg {
                Ok(Msg::Wake) => {}
                Ok(Msg::Flush { reason, started, handoff, reply }) => {
                    let _ = step_idle_heap(&mut idle_heap, IdleHeapEvent::Work);
                    rune_core::marks::mark("writer.flush");
                    let report = self.flush(reason, started);
                    if reason == FlushReason::UpdateRestart {
                        if !report.timed_out
                            && crate::write_trouble().is_none()
                            && !self.has_pending()
                            && self.wal.is_durable()
                        {
                            let already_current = handoff == HandoffWrite::DeferToClose
                                && self.pending_handoff.as_ref().is_some_and(|(db, _, db_len, wal_len)| {
                                    handoff_packet::lengths_of(db) == Some((*db_len, *wal_len))
                                });
                            if !already_current {
                                self.prepare_boot_handoff(handoff);
                            }
                        } else {
                            self.clear_boot_handoff();
                        }
                    } else if !report.clean {
                        self.pending_handoff = None;
                    }
                    reply.send(report).ok();
                    rune_core::marks::mark("writer.flushed");
                }
                Ok(Msg::FirstFrame { done }) => {
                    let _ = step_idle_heap(&mut idle_heap, IdleHeapEvent::Work);
                    let t = Instant::now();
                    self.first_frame(done);
                    slow("the work that waited for the first frame", t);
                }
                Ok(Msg::Stop { reason }) => {
                    self.finish_stop(Some(reason));
                    return;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.finish_stop(None);
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.fire_due() {
                let _ = step_idle_heap(&mut idle_heap, IdleHeapEvent::Work);
            }
        }
    }

    /// The write-behind buffers whose timer is armed (it wakes this thread, which takes the queue).
    fn buffer_armed(&self) -> u8 {
        [("state", crate::BUFFER_STATE), ("docs", crate::BUFFER_DOCS), ("windows", crate::BUFFER_WINDOWS), ("previews", crate::BUFFER_PREVIEWS), ("caches", crate::BUFFER_CACHES)]
            .iter()
            .filter(|(n, _)| self.timers.get(n).is_some_and(Option::is_some))
            .fold(0, |m, (_, b)| m | b)
    }

    fn fire_due(&mut self) -> bool {
        let now = Instant::now();
        let due: Vec<(&'static str, Attempt)> = self.timers.iter().filter_map(|(n, t)| t.filter(|(_, d)| *d <= now).map(|(a, _)| (*n, a))).collect();
        let fired = !due.is_empty();
        for (name, attempt) in due {
            let t = Instant::now();
            self.fire(name, attempt);
            slow(name, t);
        }
        fired
    }

    fn fire(&mut self, name: &'static str, attempt: Attempt) {
        self.timers.insert(name, None);
        match name {
            "state" => self.state_event(WriteBehindEvent::TimerFired { attempt }),
            "docs" => self.docs_event(WriteBehindEvent::TimerFired { attempt }),
            "windows" => self.windows_event(WriteBehindEvent::TimerFired { attempt }),
            "previews" => self.previews_event(WriteBehindEvent::TimerFired { attempt }),
            "caches" => self.caches_event(WriteBehindEvent::TimerFired { attempt }),
            "gc" => self.step_gc(DraftGcEvent::TimerFired { attempt, at_ms: (self.clock)() }),
            "reserve" => self.reserve_step(),
            "search" => {
                if let Some(until) = self.search_backoff
                    && Instant::now() < until
                    && self.search.is_cooling()
                {
                    self.timers.insert("search", Some((self.seq.next(), until)));
                } else {
                    self.search_backoff = None;
                    self.search.promote();
                }
            }
            _ => self.wal_event(WalEvent::TimerFired { attempt }),
        }
    }

    fn drain_queued(&mut self, queue: &SharedQueue, armed: Option<u8>, idle_heap: &mut IdleHeap, timed: bool) -> bool {
        let cmds = {
            let mut q = lock_queue(queue);
            if let Some(a) = armed {
                q.armed = a;
            }
            q.commit_queued = false;
            std::mem::take(&mut q.cmds)
        };
        if cmds.is_empty() {
            return false;
        }
        let _ = step_idle_heap(idle_heap, IdleHeapEvent::Work);
        let mut commit_due = false;
        for cmd in cmds {
            let mark = timed.then(|| (cmd_name(&cmd), Instant::now()));
            commit_due |= self.handle(cmd);
            if let Some((what, t)) = mark {
                slow(what, t);
            }
        }
        if commit_due {
            let t = timed.then(Instant::now);
            self.commit_buffered();
            if let Some(t) = t {
                slow("the kill-safe commit", t);
            }
        }
        true
    }

    fn finish_stop(mut self, reason: Option<FlushReason>) {
        rune_core::marks::mark("writer.stop");
        self.reserve_stopped();
        let update_restart = reason == Some(FlushReason::UpdateRestart);
        if update_restart
            && (self.pending_handoff.is_none() || self.has_pending() || !self.wal.is_durable())
        {
            let report = self.flush(FlushReason::UpdateRestart, Instant::now());
            if !report.timed_out
                && crate::write_trouble().is_none()
                && !self.has_pending()
                && self.wal.is_durable()
            {
                self.prepare_boot_handoff(HandoffWrite::DeferToClose);
            } else {
                self.clear_boot_handoff();
            }
        }
        let handoff = if (update_restart || reason.is_none())
            && self.pending_handoff.is_some()
            && !self.has_pending()
            && self.wal.is_durable()
            && crate::write_trouble().is_none()
        {
            // Skip checkpoint on close so `db_len`/`wal_len` stay stable across drop.
            drop(self.conn.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            ));
            match self.pending_handoff.take() {
                Some((db, bytes, db_len, wal_len))
                    if handoff_packet::lengths_of(&db) == Some((db_len, wal_len)) =>
                {
                    Some((db, bytes, db_len, wal_len))
                }
                Some((db, ..)) => {
                    handoff_packet::remove(&db);
                    None
                }
                None => None,
            }
        } else if update_restart && !self.has_pending() && self.wal.is_durable() {
            // In-memory DB or unavailable boot packet, but WAL is synced: still skip close checkpoint.
            drop(self.conn.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            ));
            None
        } else {
            self.clear_boot_handoff();
            self.flush(FlushReason::Quit, Instant::now());
            self.repage();
            None
        };
        self.close_machines();
        if self.tracer.is_enabled() {
            let wal_bytes = self.wal_file.len(&self.conn);
            self.tracer.report_final(wal_bytes);
        }
        // Close SQLite and `-wal` handles while still holding the profile lease, verify
        // no unexpected DB/WAL mutation occurred during close, then write the final stamp.
        drop(self);
        if let Some((db, bytes, db_len, wal_len)) = handoff {
            if handoff_packet::lengths_of(&db) == Some((db_len, wal_len)) {
                if handoff_packet::write(&db, &bytes) {
                    rune_core::marks::mark("writer.boot_handoff");
                }
            } else {
                handoff_packet::remove(&db);
            }
        }
        rune_core::marks::mark("writer.stopped");
    }

    /// Captures the current boot packet after a confirmed durable `UpdateRestart` flush,
    /// recording pre-close `(db_len, wal_len)` for close-time verification. Standalone flushes
    /// write `<db>-handoff` atomically now; closing flushes defer the disk write to `finish_stop`
    /// so it runs once after `drop(self)` closes SQLite.
    fn prepare_boot_handoff(&mut self, write: HandoffWrite) {
        let Some(db) = self.conn.path().filter(|p| !p.is_empty()).map(std::path::PathBuf::from) else {
            return;
        };
        let bytes = if self.wal.is_clean() && self.stamp == Stamp::Carried {
            boot_record::from_sqlite(&self.conn)
                .ok()
                .flatten()
                .or_else(|| boot_record::build_bytes(&self.conn, false).ok().map(|(b, _)| b))
        } else {
            boot_record::build_bytes(&self.conn, false).ok().map(|(b, _)| b)
        };
        let (Some(bytes), Some((db_len, wal_len))) = (bytes, handoff_packet::lengths_of(&db)) else {
            self.clear_boot_handoff();
            return;
        };
        match write {
            HandoffWrite::Immediate => {
                if handoff_packet::write(&db, &bytes) {
                    rune_core::marks::mark("writer.boot_handoff");
                    self.pending_handoff = Some((db, bytes, db_len, wal_len));
                } else {
                    self.clear_boot_handoff();
                }
            }
            HandoffWrite::DeferToClose => {
                self.pending_handoff = Some((db, bytes, db_len, wal_len));
            }
        }
    }

    fn clear_boot_handoff(&mut self) {
        self.pending_handoff = None;
        if let Some(db) = self.conn.path().filter(|p| !p.is_empty()) {
            handoff_packet::remove(std::path::Path::new(db));
        }
    }

    pub(super) fn arm_search_index(&mut self) {
        if self.search.changed() && self.timers.get("search").is_none_or(Option::is_none) {
            let attempt = self.seq.next();
            self.timers.insert("search", Some((attempt, Instant::now() + SEARCH_INDEX_DELAY)));
        }
    }

    pub(super) fn restore_search(&mut self) {
        let pending = match &self.search {
            search::State::Ready(work) | search::State::NeedsTokenizer(work, _) => Some(*work),
            search::State::BeforeFrame | search::State::NeedsInit | search::State::Unavailable(_) => None,
        };
        if let Some(work) = pending {
            self.search = match search::register_tokenizer(&self.conn) {
                Ok(()) => {
                    self.search_backoff = None;
                    search::State::Ready(work)
                }
                Err(e) => search::State::NeedsTokenizer(work, e.to_string()),
            };
        } else if matches!(self.search, search::State::NeedsInit) {
            let _ = self.init_search_once();
        }
    }

    fn init_search(&mut self) {
        if self.init_search_once() {
            let _ = self.recover_io_error();
        }
    }

    /// Runs `search::initialize` once without triggering recursive reopen recovery.
    /// Returns `true` when initialization hit a recoverable I/O error and deferred to `NeedsInit`.
    fn init_search_once(&mut self) -> bool {
        let now = (self.clock)();
        let before = schema::user_version(&self.conn).ok();
        let initialized = with_unsynced(&mut self.conn, |c| search::initialize(c, now, self.origin));
        // `initialize` commits a schema-2 migration transaction iff `user_version` advances.
        if matches!(initialized, Ok(true)) {
            let after = schema::user_version(&self.conn).ok();
            if let Some(version) = after {
                self.reopen.set_version(version);
            }
            if after != before {
                self.wal_unsynced(false);
            }
        }
        match initialized {
            Ok(true) => {
                self.search = search::State::Ready(search::Work::Pending);
                self.search_backoff = None;
                false
            }
            Ok(false) => {
                self.search = search::State::Unavailable("schema 2 is off for this profile (RUNE_STORAGE_V2)".into());
                self.search_backoff = None;
                false
            }
            Err(e) if super::reopen::is_recoverable_io(&e) && self.reopen.can_recover() => {
                self.search = search::State::NeedsInit;
                true
            }
            Err(e) => {
                self.search = search::State::Unavailable(e.to_string());
                self.search_backoff = None;
                false
            }
        }
    }

    fn first_frame(&mut self, done: Option<Loaded>) {
        if self.ensure_connected().is_err() {
            if matches!(self.search, search::State::BeforeFrame) {
                self.search = search::State::NeedsInit;
            }
            ran(done);
            return;
        }
        if self.reservation == Reservation::Unsynced {
            self.sync_reservation();
        }
        self.reserve_after_frame();
        if matches!(self.search, search::State::BeforeFrame | search::State::NeedsInit) {
            self.init_search();
        }
        if self.is_detached() {
            ran(done);
            return;
        }
        if !self.deferred.pending() {
            ran(done);
            self.conn.execute_batch("PRAGMA shrink_memory").ok();
            return;
        }
        let now = (self.clock)();
        let seeded = import::after_first_frame(&mut self.conn, &mut self.deferred, now);
        self.reopen.refresh_version(&self.conn);
        let boot = seeded.iter().any(|(name, key, _)| crate::in_boot_record(name, key));
        // The import commits on its own (and may rebuild the record): what the record carries
        // now is unknown, and rows it seeded that the record holds move the generation on at once.
        self.stamp = Stamp::Carried;
        if boot && with_unsynced(&mut self.conn, |c| boot_record::unstamp(c)).is_ok() {
            self.stamp = Stamp::Moved;
        }
        if !seeded.is_empty() {
            let mut cache = self.cache();
            for (name, key, value) in seeded {
                if matches!(cache.get(&name, &key), crate::Lookup::Ready(None)) {
                    cache.set(&name, key, Some(value.into()));
                }
            }
        }
        self.wal_unsynced(boot);
        ran(done);
        self.conn.execute_batch("PRAGMA shrink_memory").ok();
    }
}
