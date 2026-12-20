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
use crate::native::{boot, boot_record, dbfile, schema};

/// Minimum interval between consecutive reopen attempts so a genuinely failing disk or a
/// long-lived external reader never causes a tight close/reopen loop.
pub(super) const COOLDOWN: Duration = Duration::from_secs(5);

/// On-disk target recorded at boot (and kept in sync when the writer legitimately updates
/// `PRAGMA user_version`, such as the schema-2 search migration or deferred import flags).
#[derive(Clone, Debug)]
pub(super) struct Target {
    path: PathBuf,
    version: u32,
    file: dbfile::FileId,
}

/// Explicit state machine governing connection-reopen recovery on recoverable `SQLITE_IOERR_*`.
#[derive(Debug, Default)]
pub(super) enum Reopen {
    /// In-memory database (or one whose boot identity could not be read): nothing to reopen.
    #[default]
    Memory,
    /// Live connection to `Target`; eligible to reopen immediately on the next recoverable error.
    Open(Target),
    /// Live connection to `target` after a recent reopen at `at`; waits until `COOLDOWN` elapses.
    Cooling { target: Target, at: Instant },
    /// Previous broken connection was closed and reopening `target` failed at `at`; `Writer::conn`
    /// holds an empty in-memory placeholder and must be reopened once `COOLDOWN` elapses.
    Detached { target: Target, at: Instant },
}

impl Reopen {
    pub(super) fn of(conn: &Connection) -> Self {
        let Some(path) = conn.path().filter(|p| !p.is_empty()) else {
            return Self::Memory;
        };
        let Ok(version) = schema::user_version(conn) else {
            return Self::Memory;
        };
        if version >> schema::FLAG_BITS < schema::BASE_SCHEMA {
            return Self::Memory;
        }
        let path = PathBuf::from(path);
        let Some(file) = dbfile::file_id(&path) else {
            return Self::Memory;
        };
        Self::Open(Target { path, version, file })
    }

    pub(super) fn can_recover(&self) -> bool {
        !matches!(self, Self::Memory)
    }

    pub(super) fn set_version(&mut self, version: u32) {
        if version >> schema::FLAG_BITS < schema::BASE_SCHEMA {
            return;
        }
        match self {
            Self::Memory => {}
            Self::Open(target) | Self::Cooling { target, .. } | Self::Detached { target, .. } => {
                target.version = version;
            }
        }
    }

    pub(super) fn refresh_version(&mut self, conn: &Connection) {
        if let Ok(version) = schema::user_version(conn) {
            self.set_version(version);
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
    Reopen(Target),
}

fn step(state: &mut Reopen, event: Event) -> Effect {
    match (&*state, event) {
        (Reopen::Open(target), Event::IoError { .. }) => Effect::Reopen(target.clone()),
        (Reopen::Cooling { target, at }, Event::IoError { now })
            if now.saturating_duration_since(*at) >= COOLDOWN =>
        {
            Effect::Reopen(target.clone())
        }
        (Reopen::Detached { target, at }, Event::Ensure { now })
            if now.saturating_duration_since(*at) >= COOLDOWN =>
        {
            Effect::Reopen(target.clone())
        }
        (
            Reopen::Open(target) | Reopen::Cooling { target, .. } | Reopen::Detached { target, .. },
            Event::Reopened { now },
        ) => {
            let target = target.clone();
            *state = Reopen::Cooling { target, at: now };
            Effect::None
        }
        (
            Reopen::Open(target) | Reopen::Cooling { target, .. } | Reopen::Detached { target, .. },
            Event::Failed { now },
        ) => {
            let target = target.clone();
            *state = Reopen::Detached { target, at: now };
            Effect::None
        }
        _ => Effect::None,
    }
}

/// Whether `e` is a known-safe stale-WAL, read, SHM, or lock `SQLITE_IOERR_*` extended error
/// code (and not an out-of-space failure).
///
/// Both `connect` and `reopen_existing` set `SQLITE_OPEN_EXRESCODE`, so plain `SQLITE_IOERR`
/// and write/sync/commit codes (`SQLITE_IOERR_WRITE`, `SQLITE_IOERR_FSYNC`,
/// `SQLITE_IOERR_DIR_FSYNC`, `SQLITE_IOERR_TRUNCATE`, `SQLITE_IOERR_COMMIT_ATOMIC`,
/// `SQLITE_IOERR_ROLLBACK_ATOMIC`, etc.) are excluded: a WAL commit frame can survive a failed
/// `fsync`, so blindly reopening and replaying could become a no-op and falsely report durable
/// success.
pub(super) fn is_recoverable_io(e: &rusqlite::Error) -> bool {
    use rusqlite::ffi;
    let rusqlite::Error::SqliteFailure(f, _) = e else {
        return false;
    };
    matches!(
        f.extended_code,
        ffi::SQLITE_IOERR_READ
            | ffi::SQLITE_IOERR_SHORT_READ
            | ffi::SQLITE_IOERR_SHMOPEN
            | ffi::SQLITE_IOERR_SHMSIZE
            | ffi::SQLITE_IOERR_SHMLOCK
            | ffi::SQLITE_IOERR_SHMMAP
            | ffi::SQLITE_IOERR_RDLOCK
            | ffi::SQLITE_IOERR_UNLOCK
            | ffi::SQLITE_IOERR_LOCK
            | ffi::SQLITE_IOERR_CHECKRESERVEDLOCK
            | ffi::SQLITE_IOERR_FSTAT
            | ffi::SQLITE_IOERR_SEEK
    ) && !is_disk_full(e)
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
        let Effect::Reopen(target) = step(&mut self.reopen, event) else {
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
        match boot::reopen_existing(&target.path, target.version, target.file) {
            Ok(conn) => {
                let now = Instant::now();
                self.conn = conn;
                self.stamp = Stamp::Carried;
                self.sqlite_bytes.store(rows::query_sqlite_memory_estimate(&self.conn), Ordering::Relaxed);
                let _ = step(&mut self.reopen, Event::Reopened { now });
                if self.wal.is_clean() {
                    let mut wal_path = target.path.as_os_str().to_os_string();
                    wal_path.push("-wal");
                    if boot_record::wal_len(Path::new(&wal_path)) > 0 {
                        self.wal_event(WalEvent::OpenedDirty { boot_stale: true, now });
                    }
                }
                self.restore_search();
                writeln!(std::io::stderr(), "opencode-storage: reopened database after disk I/O error").ok();
                true
            }
            Err(e) => {
                let _ = step(&mut self.reopen, Event::Failed { now: Instant::now() });
                self.sqlite_bytes.store(0, Ordering::Relaxed);
                writeln!(std::io::stderr(), "opencode-storage: failed to reopen database after disk I/O error: {e}").ok();
                false
            }
        }
    }
}
