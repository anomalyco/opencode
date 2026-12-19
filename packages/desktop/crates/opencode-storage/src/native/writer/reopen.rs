//! Bounded connection-reopen recovery when SQLite fails with `SQLITE_IOERR`.
//!
//! `opencode.sqlite` runs in WAL mode with `PRAGMA locking_mode = EXCLUSIVE`, keeping the WAL
//! index in process-private heap memory. If the OS advisory lock is lost (for instance on POSIX
//! when another descriptor on the database inode closes) and an external `sqlite3` process
//! checkpoints or truncates `-wal`, the live connection keeps stale WAL-index offsets and fails
//! every later read or write with `SQLITE_IOERR` (such as `SQLITE_IOERR_SHORT_READ`) until closed
//! and reopened.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use rusqlite::Connection;

use super::durability::WalEvent;
use super::rows::{self, is_disk_full};
use super::{Stamp, Writer};
use crate::native::{boot, boot_record, search};

/// Minimum interval between consecutive reopen attempts so a genuinely failing disk or a
/// long-lived external reader never causes a tight close/reopen loop.
const COOLDOWN: Duration = Duration::from_secs(5);

/// Explicit state machine governing connection-reopen recovery on `SQLITE_IOERR`.
#[derive(Debug, Default)]
pub(super) enum Reopen {
    /// In-memory database (no path on disk): nothing to reopen.
    #[default]
    Memory,
    /// Live connection to `path`; eligible to reopen immediately on the next `SQLITE_IOERR`.
    Open { path: PathBuf },
    /// Live connection to `path` after a recent reopen at `at`; waits until `COOLDOWN` elapses.
    Cooling { path: PathBuf, at: Instant },
    /// Previous broken connection was closed and reopening `path` failed at `at`; `Writer::conn`
    /// holds an empty in-memory placeholder and must be reopened once `COOLDOWN` elapses.
    Detached { path: PathBuf, at: Instant },
}

impl Reopen {
    pub(super) fn of(conn: &Connection) -> Self {
        match conn.path().filter(|p| !p.is_empty()) {
            Some(path) => Self::Open { path: PathBuf::from(path) },
            None => Self::Memory,
        }
    }
}

#[derive(Clone, Copy)]
enum Event {
    Ensure { now: Instant },
    IoError { now: Instant },
    Reopened { now: Instant },
    Failed { now: Instant },
}

enum Effect {
    None,
    Reopen(PathBuf),
}

fn step(state: &mut Reopen, event: Event) -> Effect {
    match (&*state, event) {
        (Reopen::Open { path }, Event::IoError { .. }) => Effect::Reopen(path.clone()),
        (Reopen::Cooling { path, at }, Event::IoError { now })
            if now.saturating_duration_since(*at) >= COOLDOWN =>
        {
            Effect::Reopen(path.clone())
        }
        (Reopen::Detached { path, at }, Event::Ensure { now })
            if now.saturating_duration_since(*at) >= COOLDOWN =>
        {
            Effect::Reopen(path.clone())
        }
        (
            Reopen::Open { path } | Reopen::Cooling { path, .. } | Reopen::Detached { path, .. },
            Event::Reopened { now },
        ) => {
            let path = path.clone();
            *state = Reopen::Cooling { path, at: now };
            Effect::None
        }
        (
            Reopen::Open { path } | Reopen::Cooling { path, .. } | Reopen::Detached { path, .. },
            Event::Failed { now },
        ) => {
            let path = path.clone();
            *state = Reopen::Detached { path, at: now };
            Effect::None
        }
        _ => Effect::None,
    }
}

/// Whether `e` is a SQLite I/O error (`SQLITE_IOERR` and its extended codes such as
/// `SQLITE_IOERR_SHORT_READ`) that is not an out-of-space failure.
pub(super) fn is_recoverable_io(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::SystemIoFailure)
        && !is_disk_full(e)
}

fn detached_error() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
        Some("disk I/O error".into()),
    )
}

impl Writer {
    pub(super) fn is_detached(&self) -> bool {
        matches!(self.reopen, Reopen::Detached { .. })
    }

    /// Reopens a detached connection once `COOLDOWN` has elapsed; returns `Err` if still detached.
    pub(super) fn ensure_connected(&mut self) -> rusqlite::Result<()> {
        if !self.is_detached() {
            return Ok(());
        }
        if self.try_reopen(Event::Ensure { now: Instant::now() }) {
            return Ok(());
        }
        Err(detached_error())
    }

    /// Attempts a single bounded close-and-reopen after a recoverable `SQLITE_IOERR`.
    pub(super) fn recover_io_error(&mut self) -> bool {
        self.try_reopen(Event::IoError { now: Instant::now() })
    }

    /// Runs `op`, reopening a detached connection once `COOLDOWN` has elapsed, and on a
    /// recoverable `SQLITE_IOERR` reopens once (respecting `COOLDOWN`) and retries `op`.
    pub(super) fn with_io_recovery<T>(
        &mut self,
        mut op: impl FnMut(&mut Self) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.ensure_connected()?;
        match op(self) {
            Err(ref e) if is_recoverable_io(e) && self.recover_io_error() => op(self),
            other => other,
        }
    }

    fn try_reopen(&mut self, event: Event) -> bool {
        let Effect::Reopen(path) = step(&mut self.reopen, event) else {
            return false;
        };
        if !self.is_detached() {
            let Ok(placeholder) = Connection::open_in_memory() else {
                return false;
            };
            // Skip checkpointing on close so a stale WAL index (for example after an external
            // reader truncated `-wal`) is never copied back into the main database file.
            drop(self.conn.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            ));
            drop(std::mem::replace(&mut self.conn, placeholder));
        }
        self.wal_file.reset();
        self.pending_handoff = None;
        self.search_cache.clear_entries();
        match boot::reopen_existing(&path) {
            Ok(conn) => {
                let now = Instant::now();
                self.conn = conn;
                self.stamp = Stamp::Carried;
                if matches!(self.search, search::State::Ready(_))
                    && let Err(e) = search::register_tokenizer(&self.conn)
                {
                    self.search = search::State::Unavailable(e.to_string());
                }
                self.sqlite_bytes.store(rows::query_sqlite_memory_estimate(&self.conn), Ordering::Relaxed);
                drop(step(&mut self.reopen, Event::Reopened { now }));
                if self.wal.is_clean() {
                    let mut wal_path = path.as_os_str().to_os_string();
                    wal_path.push("-wal");
                    if boot_record::wal_len(Path::new(&wal_path)) > 0 {
                        self.wal_event(WalEvent::OpenedDirty { boot_stale: true, now });
                    }
                }
                writeln!(std::io::stderr(), "opencode-storage: reopened database after disk I/O error").ok();
                true
            }
            Err(e) => {
                drop(step(&mut self.reopen, Event::Failed { now: Instant::now() }));
                self.sqlite_bytes.store(0, Ordering::Relaxed);
                writeln!(std::io::stderr(), "opencode-storage: failed to reopen database after disk I/O error: {e}").ok();
                false
            }
        }
    }
}
