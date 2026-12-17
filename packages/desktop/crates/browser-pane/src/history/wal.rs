//! Off-UI WAL checkpointing for `history.sqlite` (`PRAGMA wal_checkpoint(PASSIVE|TRUNCATE)`).
//!
//! Keeps `history.sqlite-wal` bounded during active browsing (`PASSIVE` every
//! [`CHECKPOINT_WRITE_INTERVAL`] writes) and truncates it back to 0 bytes on idle (`App::on_rest`,
//! quiet maintenance) or clean store drop without blocking the UI thread.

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
}

enum WalEvent {
    Write { count: usize },
    Idle { worker_retry: bool },
    Cleared,
}

fn step_wal(state: &mut WalState, event: WalEvent) -> Option<CheckpointMode> {
    match (*state, event) {
        (WalState::InMemory, _) => None,
        (_, WalEvent::Cleared) => {
            *state = WalState::Clean;
            None
        }
        (WalState::Clean, WalEvent::Write { count }) if count > 0 => {
            if count >= CHECKPOINT_WRITE_INTERVAL {
                *state = WalState::Dirty { since_passive: 0 };
                Some(CheckpointMode::Passive)
            } else {
                *state = WalState::Dirty { since_passive: count };
                None
            }
        }
        (WalState::Dirty { since_passive }, WalEvent::Write { count }) if count > 0 => {
            let next = since_passive.saturating_add(count);
            if next >= CHECKPOINT_WRITE_INTERVAL {
                *state = WalState::Dirty { since_passive: 0 };
                Some(CheckpointMode::Passive)
            } else {
                *state = WalState::Dirty { since_passive: next };
                None
            }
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
    .is_ok_and(|(busy, log, ckpt)| busy == 0 && (mode == CheckpointMode::Passive || log == ckpt))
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

    pub(super) fn note_write(&mut self, path: &Path, count: usize) {
        if let Some(mode) = step_wal(&mut self.state, WalEvent::Write { count }) {
            self.dispatch(path, mode);
        }
    }

    pub(super) fn note_cleared(&mut self) {
        let _ = step_wal(&mut self.state, WalEvent::Cleared);
        self.job
            .compare_exchange(JOB_RETRY_TRUNCATE, JOB_IDLE, Ordering::AcqRel, Ordering::Acquire)
            .ok();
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
        let needs_truncate = matches!(self.state, WalState::Dirty { .. })
            || self.job.load(Ordering::Acquire) == JOB_RETRY_TRUNCATE;
        self.state = WalState::Clean;
        let job = Arc::clone(&self.job);
        rune::task::spawn("history-wal-close", move || {
            if needs_truncate {
                conn.busy_timeout(Duration::from_millis(250)).ok();
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).ok();
            }
            drop(conn);
            job.compare_exchange(JOB_RETRY_TRUNCATE, JOB_IDLE, Ordering::AcqRel, Ordering::Acquire)
                .ok();
        })
        .ok();
    }

    fn dispatch(&mut self, path: &Path, mode: CheckpointMode) {
        if path.as_os_str().is_empty() {
            return;
        }
        let prev = self.job.load(Ordering::Acquire);
        if prev == JOB_RUNNING
            || self
                .job
                .compare_exchange(prev, JOB_RUNNING, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            if mode == CheckpointMode::Truncate {
                self.state = WalState::Dirty { since_passive: 0 };
            }
            return;
        }
        let db_path = path.to_path_buf();
        let job = Arc::clone(&self.job);
        let spawned = rune::task::spawn("history-wal-checkpoint", move || {
            let ok = run_checkpoint(&db_path, mode);
            let next = if mode == CheckpointMode::Truncate && !ok {
                JOB_RETRY_TRUNCATE
            } else {
                JOB_IDLE
            };
            job.store(next, Ordering::Release);
        });
        if spawned.is_err() {
            self.job.store(
                if mode == CheckpointMode::Truncate { JOB_RETRY_TRUNCATE } else { JOB_IDLE },
                Ordering::Release,
            );
            if mode == CheckpointMode::Truncate {
                self.state = WalState::Dirty { since_passive: 0 };
            }
        }
    }
}
