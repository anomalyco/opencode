//! Off-UI WAL checkpointing for `history.sqlite` (`PRAGMA wal_checkpoint(PASSIVE|TRUNCATE)`).
//!
//! [`super::HistoryStore`] opens `history.sqlite` with `PRAGMA wal_autocheckpoint = 0` so SQLite
//! never runs a synchronous checkpoint and `fsync` on a UI-thread write; this module is the sole
//! owner of WAL checkpointing. It keeps `history.sqlite-wal` bounded during active browsing
//! (`PASSIVE` every [`CHECKPOINT_WRITE_INTERVAL`] committed writes, retrying on the next write
//! whenever a prior worker was busy, failed to spawn, or left frames uncheckpointed) and truncates
//! it back to 0 bytes on idle (`App::on_rest`, quiet maintenance) or clean store drop without
//! blocking the UI thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// Number of write mutations before scheduling a non-blocking background `PASSIVE` checkpoint.
const CHECKPOINT_WRITE_INTERVAL: usize = 64;

const JOB_IDLE: u8 = 0;
const JOB_RUNNING: u8 = 1;
const JOB_RETRY_TRUNCATE: u8 = 2;
const JOB_RETRY_PASSIVE: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckpointMode {
    Passive,
    Truncate,
}

/// Explicit WAL dirty state for an opened [`super::HistoryStore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalState {
    /// In-memory database (`path` is empty): no WAL file on disk.
    InMemory,
    /// On-disk WAL has no uncheckpointed writes since the last completed `TRUNCATE`.
    Clean,
    /// On-disk WAL has uncheckpointed writes (`since_passive` since the last `PASSIVE` trigger).
    Dirty { since_passive: usize },
    /// Inside an uncommitted [`super::HistoryStore::write_batch`] savepoint; accumulates write
    /// counts until commit so a background `PASSIVE` checkpoint never races uncommitted frames.
    Batching { was_dirty: bool, since_passive: usize, pending: usize },
}

enum WalEvent {
    Write { count: usize, worker_retry: bool },
    BeginBatch,
    CommitBatch { worker_retry: bool },
    RollbackBatch,
    Idle { worker_retry: bool },
    Cleared,
}

fn record_dirty(
    state: &mut WalState,
    since_passive: usize,
    count: usize,
    worker_retry: bool,
) -> Option<CheckpointMode> {
    let next = since_passive.saturating_add(count);
    if worker_retry || next >= CHECKPOINT_WRITE_INTERVAL {
        *state = WalState::Dirty { since_passive: 0 };
        Some(CheckpointMode::Passive)
    } else {
        *state = WalState::Dirty { since_passive: next };
        None
    }
}

fn step_wal(state: &mut WalState, event: WalEvent) -> Option<CheckpointMode> {
    match (*state, event) {
        (WalState::InMemory, _) => None,
        (_, WalEvent::Cleared) => {
            *state = WalState::Clean;
            None
        }
        (WalState::Clean, WalEvent::BeginBatch) => {
            *state = WalState::Batching { was_dirty: false, since_passive: 0, pending: 0 };
            None
        }
        (WalState::Dirty { since_passive }, WalEvent::BeginBatch) => {
            *state = WalState::Batching { was_dirty: true, since_passive, pending: 0 };
            None
        }
        (WalState::Batching { was_dirty, since_passive, pending }, WalEvent::Write { count, .. })
            if count > 0 =>
        {
            *state = WalState::Batching {
                was_dirty,
                since_passive,
                pending: pending.saturating_add(count),
            };
            None
        }
        (
            WalState::Batching { was_dirty, since_passive, pending },
            WalEvent::CommitBatch { worker_retry },
        ) => {
            if pending > 0 {
                record_dirty(state, since_passive, pending, worker_retry)
            } else {
                *state = if was_dirty { WalState::Dirty { since_passive } } else { WalState::Clean };
                None
            }
        }
        (WalState::Batching { was_dirty, since_passive, .. }, WalEvent::RollbackBatch) => {
            *state = if was_dirty { WalState::Dirty { since_passive } } else { WalState::Clean };
            None
        }
        (WalState::Clean, WalEvent::Write { count, worker_retry }) if count > 0 => {
            record_dirty(state, 0, count, worker_retry)
        }
        (WalState::Dirty { since_passive }, WalEvent::Write { count, worker_retry })
            if count > 0 =>
        {
            record_dirty(state, since_passive, count, worker_retry)
        }
        (WalState::Dirty { .. }, WalEvent::Idle { .. }) => {
            *state = WalState::Clean;
            Some(CheckpointMode::Truncate)
        }
        (WalState::Clean, WalEvent::Idle { worker_retry: true }) => {
            Some(CheckpointMode::Truncate)
        }
        _ => None,
    }
}

fn wal_file_nonempty(path: &Path) -> bool {
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    std::fs::metadata(PathBuf::from(wal)).is_ok_and(|m| m.len() > 0)
}

fn run_checkpoint(path: &Path, mode: CheckpointMode) -> bool {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(path, flags) else {
        return false;
    };
    conn.busy_timeout(Duration::from_millis(250)).ok();
    let sql = match mode {
        CheckpointMode::Passive => "PRAGMA wal_checkpoint(PASSIVE)",
        CheckpointMode::Truncate => "PRAGMA wal_checkpoint(TRUNCATE)",
    };
    conn.query_row(sql, [], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
    })
    .is_ok_and(|(busy, log, ckpt)| busy == 0 && log >= 0 && ckpt >= log)
}

pub(super) struct WalCheckpointer {
    state: WalState,
    job: Arc<AtomicU8>,
}

impl WalCheckpointer {
    pub(super) fn new(path: &Path) -> Self {
        let state = if path.as_os_str().is_empty() {
            WalState::InMemory
        } else if wal_file_nonempty(path) {
            WalState::Dirty { since_passive: 0 }
        } else {
            WalState::Clean
        };
        Self { state, job: Arc::new(AtomicU8::new(JOB_IDLE)) }
    }

    fn passive_retry_pending(&self) -> bool {
        self.job.load(Ordering::Acquire) == JOB_RETRY_PASSIVE
    }

    pub(super) fn note_write(&mut self, path: &Path, count: usize) {
        let worker_retry = count > 0
            && !matches!(self.state, WalState::Batching { .. })
            && self.passive_retry_pending();
        if let Some(mode) = step_wal(&mut self.state, WalEvent::Write { count, worker_retry }) {
            self.dispatch(path, mode);
        }
    }

    pub(super) fn begin_batch(&mut self) {
        step_wal(&mut self.state, WalEvent::BeginBatch);
    }

    pub(super) fn commit_batch(&mut self, path: &Path) {
        let worker_retry = self.passive_retry_pending();
        if let Some(mode) = step_wal(&mut self.state, WalEvent::CommitBatch { worker_retry }) {
            self.dispatch(path, mode);
        }
    }

    pub(super) fn rollback_batch(&mut self) {
        step_wal(&mut self.state, WalEvent::RollbackBatch);
    }

    pub(super) fn note_cleared(&mut self) {
        step_wal(&mut self.state, WalEvent::Cleared);
        let prev = self.job.load(Ordering::Acquire);
        if matches!(prev, JOB_RETRY_TRUNCATE | JOB_RETRY_PASSIVE) {
            self.job
                .compare_exchange(prev, JOB_IDLE, Ordering::AcqRel, Ordering::Acquire)
                .ok();
        }
    }

    pub(super) fn checkpoint_idle(&mut self, path: &Path) {
        let worker_retry = self.job.load(Ordering::Acquire) == JOB_RETRY_TRUNCATE;
        if let Some(mode) = step_wal(&mut self.state, WalEvent::Idle { worker_retry }) {
            self.dispatch(path, mode);
        }
    }

    /// Moves the owned SQLite `Connection` off the UI thread so both the final
    /// `PRAGMA wal_checkpoint(TRUNCATE)` (when dirty) and `sqlite3_close()` (which triggers
    /// SQLite's automatic WAL close checkpoint on the last connection) execute strictly off the
    /// UI thread with zero UI-thread disk I/O.
    pub(super) fn close_off_ui(&mut self, conn: Connection) {
        if matches!(self.state, WalState::InMemory) {
            drop(conn);
            return;
        }
        let needs_truncate = matches!(
            self.state,
            WalState::Dirty { .. }
                | WalState::Batching { was_dirty: true, .. }
                | WalState::Batching { pending: 1.., .. }
        ) || matches!(self.job.load(Ordering::Acquire), JOB_RETRY_TRUNCATE | JOB_RETRY_PASSIVE);
        self.state = WalState::Clean;
        let job = Arc::clone(&self.job);
        rune::task::spawn("history-wal-close", move || {
            if needs_truncate {
                conn.busy_timeout(Duration::from_millis(250)).ok();
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).ok();
            }
            drop(conn);
            let prev = job.load(Ordering::Acquire);
            if matches!(prev, JOB_RETRY_TRUNCATE | JOB_RETRY_PASSIVE) {
                job.compare_exchange(prev, JOB_IDLE, Ordering::AcqRel, Ordering::Acquire).ok();
            }
        })
        .ok();
    }

    fn dispatch(&mut self, path: &Path, mode: CheckpointMode) {
        if path.as_os_str().is_empty() {
            return;
        }
        let retry_since_passive = match mode {
            CheckpointMode::Truncate => 0,
            CheckpointMode::Passive => CHECKPOINT_WRITE_INTERVAL,
        };
        let prev = self.job.load(Ordering::Acquire);
        if prev == JOB_RUNNING
            || self
                .job
                .compare_exchange(prev, JOB_RUNNING, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            self.state = WalState::Dirty { since_passive: retry_since_passive };
            return;
        }
        let db_path = path.to_path_buf();
        let job = Arc::clone(&self.job);
        let spawned = rune::task::spawn("history-wal-checkpoint", move || {
            let ok = run_checkpoint(&db_path, mode);
            let next = match (mode, ok) {
                (_, true) => JOB_IDLE,
                (CheckpointMode::Truncate, false) => JOB_RETRY_TRUNCATE,
                (CheckpointMode::Passive, false) => JOB_RETRY_PASSIVE,
            };
            job.store(next, Ordering::Release);
        });
        if spawned.is_err() {
            let next = if mode == CheckpointMode::Truncate || prev == JOB_RETRY_TRUNCATE {
                JOB_RETRY_TRUNCATE
            } else {
                JOB_IDLE
            };
            self.job.store(next, Ordering::Release);
            self.state = WalState::Dirty { since_passive: retry_since_passive };
        }
    }
}
