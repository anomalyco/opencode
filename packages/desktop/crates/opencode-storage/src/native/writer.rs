//! The `opencode-storage` thread: the only owner of the read-write connection once the first
//! write starts it. It drives the write-behind buffers (state and window frames at 2 s,
//! documents, session previews and caches at 5 s), commits Tier 0 rows at once with
//! `synchronous = FULL`, rebuilds the boot record on clean quit, sweeps blobs, checkpoints the
//! WAL when writes go quiet, and loads lazy rows.
//!
//! Every flush lands all buffers in one `BEGIN IMMEDIATE … COMMIT`.

use std::collections::HashMap;
use std::hash::Hash;
use std::io::Write as _;
use std::sync::mpsc::SyncSender;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use rune_core::machine::{Attempt, Seq};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

use super::import::Deferred;
use super::sql;
use crate::cache::{Cache, OutboxCache};
use crate::machine::draft_gc::{self, DraftGcEvent, DraftGcState};
use crate::machine::write_behind::{self as wb, WriteBehindEffect, WriteBehindEvent, WriteBehindState};
use crate::outbox;
use crate::{Cmd, FlushReason, FlushReport, Loaded, StorageError, WindowFrame};

mod durability;
mod reopen;
mod reserve;
mod rows;
mod run_loop;
pub(in crate::native) mod stats;
use durability::{PragmaMode, SYNCED, UNSYNCED, Wal, WalEvent, WalFile};
use reopen::Reopen;
pub(crate) use reserve::OpenJournal;
use reserve::{Reservation, ReserveStep};
use rows::{apply, note, settled};

/// Whether an `UpdateRestart` flush writes `<db>-handoff` immediately or defers the atomic disk
/// write until `finish_stop` has closed SQLite and verified final `(db_len, wal_len)`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandoffWrite {
    Immediate,
    DeferToClose,
}

pub(crate) enum Msg {
    /// Commands are in the queue (`super::Queue`).
    Wake,
    Flush { reason: FlushReason, started: Instant, handoff: HandoffWrite, reply: SyncSender<FlushReport> },
    FirstFrame { done: Option<Loaded> },
    Stop { reason: FlushReason },
}

type StateKey = (String, String);
type Value = Option<Arc<str>>;
/// A state row's value and dirty write generation (0 unless tracked for lazy plugin eviction).
type StateValue = (Value, u64);
/// A document's text, draft journal revision (0: none), and dirty write generation.
type DocValue = (Value, u64, u64);
type PreviewKey = (String, String);
/// A preview's `updated_at` and bytes.
pub(crate) type Preview = (i64, Arc<[u8]>);
/// A cache entry's version and bytes.
pub(crate) type CacheEntry = (i64, Arc<[u8]>);

/// A write batch a buffer's machine asked for, tagged with the buffer.
enum Batch {
    State(Attempt, IndexMap<StateKey, StateValue>),
    Docs(Attempt, IndexMap<String, DocValue>),
    Windows(Attempt, IndexMap<String, Option<WindowFrame>>),
    Previews(Attempt, IndexMap<PreviewKey, Option<Preview>>),
    Caches(Attempt, IndexMap<String, Option<CacheEntry>>),
}

impl Batch {
    fn len(&self) -> usize {
        match self {
            Batch::State(_, m) => m.len(), Batch::Docs(_, m) => m.len(),
            Batch::Windows(_, m) => m.len(), Batch::Previews(_, m) => m.len(), Batch::Caches(_, m) => m.len(),
        }
    }

    /// Whether it changes what the boot record holds.
    fn touches_boot(&self) -> bool {
        match self {
            Batch::State(_, m) => m.keys().any(|(name, key)| crate::in_boot_record(name, key)),
            Batch::Docs(_, m) => m.keys().any(|k| k.contains(":draft:")),
            Batch::Windows(..) | Batch::Previews(..) => true,
            Batch::Caches(..) => false,
        }
    }
}

const STATE_MS: u64 = 2_000;
/// Drafts already land in the memory-mapped draft journal on each keystroke (and non-journaled
/// docs still call `commit_soon`, while hide/close/quit flush immediately), so coalescing SQLite
/// document writes for 5 s avoids rewriting whole B-tree pages during continuous typing.
const DOCS_MS: u64 = 5_000;
const WINDOWS_MS: u64 = 2_000;
const PREVIEWS_MS: u64 = 5_000;
const CACHES_MS: u64 = 5_000;

/// A timer a machine armed: its attempt and when it's due.
type Armed = Option<(Attempt, Instant)>;

pub(crate) struct Writer {
    conn: Connection,
    /// The WAL, opened once for `sync_wal` and `wal_unsynced` (`SQLITE_FCNTL_PERSIST_WAL` keeps
    /// `-wal` on disk across checkpoints, so the handle outlives `Wal::Dirty`).
    wal_file: WalFile,
    cache: Arc<Mutex<Cache>>,
    search: super::search::State,
    search_backoff: Option<Instant>,
    search_cache: super::search::index::IndexCache,
    clock: fn() -> i64,
    seq: Seq,
    state: WriteBehindState<StateKey, StateValue>,
    docs: WriteBehindState<String, DocValue>,
    windows: WriteBehindState<String, Option<WindowFrame>>,
    previews: WriteBehindState<PreviewKey, Option<Preview>>,
    caches: WriteBehindState<String, Option<CacheEntry>>,
    gc: DraftGcState,
    wal: Wal,
    timers: HashMap<&'static str, Armed>,
    deferred: Deferred,
    /// When this run last touched each chunk, so an unchanged chunk of a long draft isn't
    /// rewritten on every save (a blob's touch rewrites its whole record).
    touched: HashMap<String, i64>,
    /// Rows written since the last flush, for its report.
    written: usize,
    reservation: Reservation,
    origin: super::search::Origin,
    stamp: Stamp,
    tracer: stats::Tracer,
    sqlite_bytes: Arc<AtomicUsize>,
    pending_handoff: Option<(std::path::PathBuf, Vec<u8>, u64, u64)>,
    reopen: Reopen,
}

/// Whether the stored boot record may still carry the header's generation, which is what a raw
/// read trusts it by (`boot_record::unstamp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stamp {
    /// It may (a rebuild since, or this run hasn't looked): the next commit that changes what
    /// the record holds moves the generation on in its own transaction.
    Carried,
    /// The generation moved on since the last rebuild: no raw read trusts the record until the
    /// next one, and later commits leave the header alone.
    Moved,
}

#[inline(never)]
fn set_timer(timers: &mut HashMap<&'static str, Armed>, timer: &'static str, arm: Option<(Attempt, u64)>) {
    timers.insert(timer, arm.map(|(attempt, delay_ms)| (attempt, Instant::now() + Duration::from_millis(delay_ms))));
}

#[inline(never)]
fn report_write_error(timer: &'static str, error: String) {
    writeln!(std::io::stderr(), "opencode-storage: {timer} write failed, retrying: {error}").ok();
}

/// Steps one buffer's machine: timers and reports are carried out here, write batches returned.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn step_buffer<K: Hash + Eq + Clone, V: Clone>(seq: &mut Seq, machine: &mut WriteBehindState<K, V>, event: WriteBehindEvent<K, V>, delay: u64, timer: &'static str, timers: &mut HashMap<&'static str, Armed>) -> Vec<(Attempt, IndexMap<K, V>)> {
    let mut out = Vec::new();
    for effect in wb::step(seq, machine, event, delay) {
        match effect {
            WriteBehindEffect::ArmTimer { attempt, delay_ms } => set_timer(timers, timer, Some((attempt, delay_ms))),
            WriteBehindEffect::CancelTimer => set_timer(timers, timer, None),
            WriteBehindEffect::WriteBatch { attempt, batch } => out.push((attempt, batch)),
            WriteBehindEffect::ReportError(e) => report_write_error(timer, e),
            WriteBehindEffect::RejectClosed => {}
        }
    }
    out
}

impl Writer {
    /// `wal_dirty`: the WAL holds frames to checkpoint; `boot_stale`: the boot record is behind
    /// the tables (the open reserved the draft journal, whose place the record names); `created`:
    /// this open made the file, so schema 2 is its own (`search::Origin`).
    pub(crate) fn new(conn: Connection, cache: Arc<Mutex<Cache>>, clock: fn() -> i64, deferred: Deferred, wal_dirty: bool, journal: OpenJournal, created: bool) -> Writer {
        let boot_stale = journal == OpenJournal::Reserved;
        let sqlite_bytes = Arc::new(AtomicUsize::new(rows::query_sqlite_memory_estimate(&conn)));
        let reopen = Reopen::of(&conn);
        let mut writer = Writer {
            conn, cache, clock, deferred, sqlite_bytes,
            reservation: match journal {
                OpenJournal::Settled => Reservation::Durable,
                OpenJournal::Reserved => Reservation::Unsynced,
                OpenJournal::Owed => Reservation::Owed(ReserveStep::AfterFrame),
            },
            origin: if created { super::search::Origin::Made } else { super::search::Origin::Found },
            search: super::search::State::BeforeFrame,
            search_backoff: None,
            search_cache: Default::default(),
            seq: Seq::default(),
            state: WriteBehindState::Idle, docs: WriteBehindState::Idle, windows: WriteBehindState::Idle,
            previews: WriteBehindState::Idle, caches: WriteBehindState::Idle,
            gc: DraftGcState::Closed, wal: Wal::Clean,
            timers: HashMap::new(), touched: HashMap::new(), written: 0,
            wal_file: WalFile::Unopened, stamp: Stamp::Carried, tracer: stats::Tracer::new(),
            pending_handoff: None,
            reopen,
        };
        if wal_dirty || boot_stale {
            writer.wal_event(WalEvent::OpenedDirty { boot_stale, now: Instant::now() });
        }
        writer
    }

    /// The WAL holds frames to checkpoint (quit has work even with nothing queued).
    pub(crate) fn wal_dirty(&self) -> bool { !self.wal.is_clean() }
    /// Marks the on-disk boot record behind the WAL so the next clean quit rebuilds it.
    pub(crate) fn mark_boot_stale(&mut self) { self.wal_event(WalEvent::BootStale); }
    pub(super) fn sqlite_bytes_handle(&self) -> Arc<AtomicUsize> { self.sqlite_bytes.clone() }

    fn note_boot_write(&mut self, unstamp: bool, boot: bool) {
        if unstamp {
            self.stamp = Stamp::Moved;
        }
        self.wal_unsynced(boot);
    }

    fn state_event(&mut self, event: WriteBehindEvent<StateKey, StateValue>) { let out = step_buffer(&mut self.seq, &mut self.state, event, STATE_MS, "state", &mut self.timers); self.dispatch_buffer(out, Batch::State); }
    fn docs_event(&mut self, event: WriteBehindEvent<String, DocValue>) { let out = step_buffer(&mut self.seq, &mut self.docs, event, DOCS_MS, "docs", &mut self.timers); self.dispatch_buffer(out, Batch::Docs); }
    fn windows_event(&mut self, event: WriteBehindEvent<String, Option<WindowFrame>>) { let out = step_buffer(&mut self.seq, &mut self.windows, event, WINDOWS_MS, "windows", &mut self.timers); self.dispatch_buffer(out, Batch::Windows); }
    fn previews_event(&mut self, event: WriteBehindEvent<PreviewKey, Option<Preview>>) { let out = step_buffer(&mut self.seq, &mut self.previews, event, PREVIEWS_MS, "previews", &mut self.timers); self.dispatch_buffer(out, Batch::Previews); }
    fn caches_event(&mut self, event: WriteBehindEvent<String, Option<CacheEntry>>) { let out = step_buffer(&mut self.seq, &mut self.caches, event, CACHES_MS, "caches", &mut self.timers); self.dispatch_buffer(out, Batch::Caches); }

    fn prune_touched(&mut self, now_ms: i64) {
        self.touched.retain(|_, t| now_ms.saturating_sub(*t) < draft_gc::BLOB_GRACE_MS / 2);
        if self.touched.is_empty() && self.touched.capacity() > 0 {
            self.touched = HashMap::new();
        } else if self.touched.capacity() > self.touched.len().saturating_mul(2).saturating_add(16) {
            self.touched.shrink_to(self.touched.len());
        }
    }

    fn step_gc(&mut self, event: DraftGcEvent) {
        let timer_fired = matches!(event, DraftGcEvent::TimerFired { .. });
        let effects = draft_gc::step(&mut self.seq, &mut self.gc, event);
        self.gc_effects(effects);
        if timer_fired {
            self.prune_touched((self.clock)());
        }
    }

    fn dispatch_buffer<K, V>(&mut self, out: Vec<(Attempt, IndexMap<K, V>)>, wrap: fn(Attempt, IndexMap<K, V>) -> Batch) {
        self.commit(out.into_iter().map(|(a, m)| wrap(a, m)).collect());
    }

    /// Writes `batches` in one transaction, the boot record rebuilt in it when they touch it,
    /// then tells each buffer's machine how its batch went.
    fn commit(&mut self, batches: Vec<Batch>) -> bool {
        if batches.is_empty() {
            return true;
        }
        let now = (self.clock)();
        let boot = batches.iter().any(Batch::touches_boot);
        let docs = batches.iter().any(|b| matches!(b, Batch::Docs(..)));
        let mut fresh: Vec<String> = Vec::new();
        let revs: Vec<(String, u64)> = batches.iter().filter_map(|b| match b { Batch::Docs(_, rows) => Some(rows), _ => None })
            .flatten().filter(|(_, (_, rev, _))| *rev > 0).map(|(k, (_, rev, _))| (k.clone(), *rev)).collect();
        // Every write-behind commit is unsynced, as the kill-safe tier's: at NORMAL the first
        // commit after a checkpoint syncs the WAL's new header, and on a busy disk that one sync
        // held the writer (and every commit behind it) for seconds. Syncing `-wal` every 30 s,
        // checkpointing past 16 MB or after quiet, and checkpointing at quit bounds power-cut loss.
        let mut search_dirty = false;
        // Route through `WalFile::ensure_pragma` while keeping `Synced` as the resting mode: skips
        // a redundant `UNSYNCED` after `unsynced_write`, avoids invalidating `PragmaMode` to
        // `Unknown` (saving a follow-up `SYNCED` in `flush`/`commit_buffered`/GC/checkpoint), and
        // updates cached `PragmaMode` even when a batch writes zero rows or fails.
        let result = self.with_io_recovery(|w| {
            fresh.clear();
            search_dirty = false;
            let changes_before = w.conn.total_changes();
            let unstamp = boot && w.stamp == Stamp::Carried;
            w.wal_file.ensure_pragma(&w.conn, PragmaMode::Unsynced)?;
            let tx = Transaction::new_unchecked(&w.conn, TransactionBehavior::Immediate)?;
            for b in &batches {
                search_dirty |= apply(&tx, b, now, &w.touched, &mut fresh)?;
            }
            if unstamp && w.conn.total_changes() != changes_before {
                super::boot_record::unstamp(&tx)?;
            }
            tx.commit()?;
            Ok((w.conn.total_changes() != changes_before, unstamp))
        });
        // Like `with_unsynced`, always attempt to restore `Synced` without converting an
        // already-committed transaction into `WriteFailed`; unlike `.ok()`, log any restore failure
        // and surface it via `note` when the commit itself succeeded (`ensure_pragma` resets cached
        // `PragmaMode` to `Unknown` so later durable, flush, `repage`, and checkpoint calls retry it).
        let restore = self.wal_file.ensure_pragma(&self.conn, PragmaMode::Synced);
        if let Err(e) = &restore {
            writeln!(std::io::stderr(), "opencode-storage: failed to restore synced pragmas after commit: {e}").ok();
        }
        if let Ok(&(wrote, unstamp)) = result.as_ref() {
            stats::record_tx(wrote);
            if wrote {
                if unstamp {
                    self.stamp = Stamp::Moved;
                }
                self.wal_unsynced_inner(boot);
            }
        }
        if result.is_err() { note(&result); } else { note(&restore); }
        let ok = result.is_ok();
        if ok { rows::clear_committed_dirty(&self.cache, &batches); self.sqlite_bytes.store(rows::query_sqlite_memory_estimate(&self.conn), Ordering::Relaxed); }
        let error = result.err().map(|e| e.to_string());
        for b in batches {
            let rows = b.len();
            match b {
                Batch::State(a, _) => self.state_event(settled(a, &error)),
                Batch::Docs(a, _) => self.docs_event(settled(a, &error)),
                Batch::Windows(a, _) => self.windows_event(settled(a, &error)),
                Batch::Previews(a, _) => self.previews_event(settled(a, &error)),
                Batch::Caches(a, _) => self.caches_event(settled(a, &error)),
            }
            if ok {
                self.written += rows;
            }
        }
        if !ok {
            return false;
        }
        if search_dirty { self.arm_search_index(); }
        super::journal::settle(revs.iter().map(|(k, rev)| (k.as_str(), *rev)));
        for id in fresh {
            self.touched.insert(id, now);
        }
        if docs { self.step_gc(DraftGcEvent::DocumentsWritten { at_ms: now }); }
        true
    }

    /// Runs `cmd`; returns `true` when it asks for a kill-safe commit (`Cmd::CommitSoon`) after
    /// the current batch drains.
    fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::CommitSoon => return true,
            Cmd::ShrinkMemory => {
                self.search_cache.clear_entries();
                self.prune_touched((self.clock)());
                rows::shrink_memory(&self.conn, &self.sqlite_bytes);
                opencode_kit::model::release_tls_zstd_contexts();
            }
            Cmd::State { name, key, value, seq } => self.state_event(WriteBehindEvent::Set { key: (name, key), value: (value, seq) }),
            Cmd::ClearState { name } => {
                let n = name.clone();
                self.state_event(WriteBehindEvent::Drop(Box::new(move |k: &StateKey, _: &StateValue| k.0 == n)));
                let boot = crate::in_boot_record(&name, "");
                let done = self.with_io_recovery(|w| {
                    let unstamp = boot && w.stamp == Stamp::Carried;
                    let tx = Transaction::new_unchecked(&w.conn, TransactionBehavior::Immediate)?;
                    let deleted = tx.execute("DELETE FROM state WHERE name = ?1", [&name])?;
                    if unstamp && deleted > 0 {
                        super::boot_record::unstamp(&tx)?;
                    }
                    tx.commit()?;
                    Ok((deleted, unstamp))
                });
                note(&done);
                if let Ok((n, unstamp)) = done {
                    stats::record_tx(n > 0);
                    if n > 0 {
                        stats::record_state(name.len());
                        self.note_boot_write(unstamp, boot);
                    }
                }
            }
            Cmd::Doc { key, value, rev, seq } => self.docs_event(WriteBehindEvent::Set { key, value: (value, rev, seq) }),
            Cmd::Window { id, frame } => self.windows_event(WriteBehindEvent::Set { key: id, value: frame }),
            Cmd::Preview { server, session, value } => self.previews_event(WriteBehindEvent::Set { key: (server, session), value }),
            Cmd::Cache { key, value } => self.caches_event(WriteBehindEvent::Set { key, value }),
            Cmd::Blob { id, data } => {
                let now = (self.clock)();
                let inserted = self.with_io_recovery(|w| sql::insert_blob(&w.conn, &id, &data, now));
                note(&inserted);
                if let Ok(added) = inserted {
                    self.touched.insert(id, now);
                    stats::record_tx(added);
                    if added {
                        stats::record_blob(data.len());
                        self.wal_unsynced(false);
                    }
                    self.step_gc(DraftGcEvent::BlobUploaded { at_ms: now });
                }
            }
            Cmd::PluginRecord { id, record, done } => {
                let r = self.durable(true, |c, now| crate::plugins::native::write(c, &id, &record, now));
                answer(done, r);
            }
            Cmd::Outbox { op, done } => match outbox::native::prepare(op) {
                outbox::native::Prepared::Write(w, blobs, clear) => {
                    // Post-ACK / `Sending` / `Unconfirmed` / `Failed` deletes cannot cause a blind
                    // auto-resend after a power cut (`Event::Reopened` verifies `Sending` receipts
                    // against the server transcript), so skip `synchronous = FULL` for them.
                    // `Waiting` deletes (cancelled/edited before dispatch), missing/unknown rows,
                    // `Put`, and `Update` stay Tier 0 `FULL`.
                    let unsynced_delete = matches!(
                        &*w,
                        outbox::Written::Delete { server, id }
                            if outbox::native::delete_can_be_unsynced(&self.conn, server, id)
                    );
                    let r = if unsynced_delete {
                        self.unsynced_write(|c, now| outbox::native::write(c, &w, &blobs, &clear, now))
                    } else {
                        self.durable(false, |c, now| outbox::native::write(c, &w, &blobs, &clear, now))
                    };
                    if let Ok(counts) = &r {
                        if let Some(bytes) = counts.outbox_bytes {
                            stats::record_outbox(bytes);
                        }
                        stats::record_blobs(counts.blobs, counts.blob_bytes);
                        stats::record_draft_revs(counts.revs);
                        outbox::cached(&mut self.cache().outbox, &w);
                        super::journal::settle(clear.iter().filter(|(_, rev)| *rev > 0).map(|(k, rev)| (k.as_str(), *rev)));
                        self.arm_search_index();
                        if !unsynced_delete {
                            rune_core::marks::mark("outbox.synced");
                        }
                    }
                    answer(done, r.map(drop));
                }
                outbox::native::Prepared::Read { server, adopt, done } => {
                    let adopted = match self.with_io_recovery(|w| outbox::native::has_adoptees(&w.conn, &adopt)) {
                        Ok(true) => self.durable(false, |c, now| outbox::native::adopt(c, &server, &adopt, now)).map(|()| true),
                        Ok(false) => Ok(false),
                        Err(e) => Err(StorageError(e.to_string())),
                    };
                    if adopted == Ok(true) {
                        // Re-read when next asked: the adopted rows moved.
                        self.cache().outbox = OutboxCache::Unloaded;
                    }
                    done(adopted.and_then(|_| {
                        self.with_io_recovery(|w| outbox::native::read(&w.conn, &server))
                            .map_err(|e| StorageError(e.to_string()))
                    }));
                }
            },
            Cmd::LoadState { names, done } => {
                let cache = Arc::clone(&self.cache);
                rows::load_state(&cache, names, done, |name| {
                    self.with_io_recovery(|w| sql::read_namespace(&w.conn, name))
                });
            }
            Cmd::GetState { name, key, done } => {
                let res = match self.with_io_recovery(|w| sql::read_state_row(&w.conn, &name, &key)) {
                    Ok(Some(v)) => crate::ColdRead::Present(v),
                    Ok(None) => crate::ColdRead::Absent,
                    Err(_) => crate::ColdRead::Unavailable,
                };
                done(res);
            }
            Cmd::ClaimState { name, key, value, can_claim, gate, done } => {
                done(self.claim_state(name, key, value, can_claim, &gate));
            }
            Cmd::ReleaseStateClaim { name, key, expected, done } => {
                done(self.release_state_claim(name, key, expected));
            }
            Cmd::LoadDocs { keys, done } => {
                let cache = Arc::clone(&self.cache);
                rows::load_docs(&cache, keys, done, |key| {
                    self.with_io_recovery(|w| sql::read_document(&w.conn, key))
                });
            }
            Cmd::LoadOutbox { done } => {
                if let Ok(all) = self.with_io_recovery(|w| sql::read_outbox(&w.conn)) {
                    let mut cache = self.cache();
                    if matches!(cache.outbox, OutboxCache::Unloaded) {
                        cache.outbox = OutboxCache::Loaded(all);
                    }
                }
                ran(done);
            }
            Cmd::GetBlob { id, done } => done(self.with_io_recovery(|w| sql::read_blob(&w.conn, &id)).ok().flatten()),
            Cmd::GetPreview { server, session, done } => {
                let row = self.with_io_recovery(|w| {
                    query_i64_blob(&w.conn, "SELECT updated_at, data FROM session_preview WHERE server = ?1 AND session = ?2", rusqlite::params![&server, &session])
                }).ok().flatten();
                if let Some((at, ref bytes)) = row {
                    self.cache().preview_sums.insert((server, session), (at, twox_hash::XxHash3_64::oneshot(bytes)));
                }
                done(row);
            }
            Cmd::GetCache { key, min_version, max_version, done } => {
                let row = self.with_io_recovery(|w| {
                    query_i64_blob(&w.conn, "SELECT version, data FROM cache WHERE key = ?1 AND version BETWEEN ?2 AND ?3", rusqlite::params![&key, min_version, max_version])
                }).ok().flatten();
                if let Some((stored_version, ref bytes)) = row {
                    self.cache().cache_sums.insert(key, (stored_version, twox_hash::XxHash3_64::oneshot(bytes)));
                }
                done(row.map(|(_, bytes)| bytes));
            }
        }
        false
    }


    fn claim_state(
        &mut self,
        name: String,
        key: String,
        value: Arc<str>,
        can_claim: Box<dyn FnOnce(Option<&str>) -> bool + Send>,
        gate: &AtomicU8,
    ) -> crate::StateClaim {
        if gate.load(Ordering::Acquire) == super::CLAIM_CANCELLED {
            return crate::StateClaim::Unavailable;
        }
        if wb::has_pending(&self.state) {
            self.commit_buffered();
            if wb::has_pending(&self.state) {
                return crate::StateClaim::Unavailable;
            }
        }
        if let Err(e) = self.ensure_connected() {
            let err: rusqlite::Result<()> = Err(e);
            note(&err);
            return crate::StateClaim::Unavailable;
        }
        if gate
            .compare_exchange(
                super::CLAIM_PENDING,
                super::CLAIM_RUNNING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return crate::StateClaim::Unavailable;
        }
        let now = (self.clock)();
        let boot = crate::in_boot_record(&name, &key);
        let unstamp = boot && self.stamp == Stamp::Carried;
        let result = (|| -> rusqlite::Result<crate::StateClaim> {
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            let outcome = sql::claim_state_cas(&tx, &name, &key, value.as_ref(), now, can_claim)?;
            if matches!(outcome, crate::StateClaim::Claimed) {
                if unstamp {
                    super::boot_record::unstamp(&tx)?;
                }
                tx.commit()?;
            }
            Ok(outcome)
        })();
        note(&result);
        match result {
            Ok(crate::StateClaim::Claimed) => {
                stats::record_tx(true);
                stats::record_state(name.len() + key.len() + value.len());
                self.written += 1;
                self.note_boot_write(unstamp, boot);
                self.sqlite_bytes.store(rows::query_sqlite_memory_estimate(&self.conn), Ordering::Relaxed);
                self.cache().set(&name, key, Some(value));
                crate::StateClaim::Claimed
            }
            Ok(crate::StateClaim::Rejected(existing)) => {
                let mut cache = self.cache();
                if matches!(cache.get(&name, &key), crate::Lookup::Ready(ref cur) if *cur != existing) {
                    cache.set(&name, key, existing.clone());
                }
                crate::StateClaim::Rejected(existing)
            }
            Ok(crate::StateClaim::Unavailable) => crate::StateClaim::Unavailable,
            Err(e) => {
                if reopen::is_recoverable_io(&e) {
                    let _ = self.recover_io_error();
                }
                crate::StateClaim::Unavailable
            }
        }
    }

    fn release_state_claim(&mut self, name: String, key: String, expected: String) -> bool {
        if wb::has_pending(&self.state) {
            self.commit_buffered();
            if wb::has_pending(&self.state) {
                return false;
            }
        }
        let boot = crate::in_boot_record(&name, &key);
        let result = self.with_io_recovery(|w| {
            let unstamp = boot && w.stamp == Stamp::Carried;
            let tx = Transaction::new_unchecked(&w.conn, TransactionBehavior::Immediate)?;
            let released = sql::release_state_claim_cas(&tx, &name, &key, &expected)?;
            if released {
                if unstamp {
                    super::boot_record::unstamp(&tx)?;
                }
                tx.commit()?;
            }
            Ok((released, unstamp))
        });
        note(&result);
        match result {
            Ok((true, unstamp)) => {
                stats::record_tx(true);
                stats::record_state(name.len() + key.len());
                self.written += 1;
                self.note_boot_write(unstamp, boot);
                self.sqlite_bytes.store(rows::query_sqlite_memory_estimate(&self.conn), Ordering::Relaxed);
                self.cache().set(&name, key, None);
                true
            }
            Ok((false, _)) => {
                if let Ok(live) = sql::read_state_row(&self.conn, &name, &key) {
                    let mut cache = self.cache();
                    if matches!(cache.get(&name, &key), crate::Lookup::Ready(ref cur) if *cur != live) {
                        cache.set(&name, key, live);
                    }
                }
                false
            }
            Err(_) => false,
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn with_unsynced<R>(conn: &mut Connection, f: impl FnOnce(&mut Connection) -> R) -> R {
    conn.execute_batch(UNSYNCED).ok();
    let res = f(conn);
    conn.execute_batch(SYNCED).ok();
    res
}

fn query_i64_blob(conn: &Connection, sql: &str, params: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<Option<(i64, Vec<u8>)>> {
    conn.prepare_cached(sql).and_then(|mut s| s.query_row(params, |r| Ok((r.get(0)?, r.get(1)?))).optional())
}

fn ran(done: Option<Loaded>) { if let Some(done) = done { done(); } }
fn answer(done: Option<crate::Done>, result: Result<(), StorageError>) { if let Some(done) = done { done(result); } }
