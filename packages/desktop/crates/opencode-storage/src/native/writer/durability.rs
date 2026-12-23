//! WAL durability tiers, write-behind flushing, blob GC, checkpointing, and repaging on close.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use rune_core::machine::{Attempt, Effects, Seq};
use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::reserve::Reservation;
use super::rows::{note, slow};
use super::{
    Batch, CACHES_MS, DOCS_MS, DocValue, PREVIEWS_MS, STATE_MS, Stamp, WINDOWS_MS, Writer, stats,
    step_buffer,
};
use crate::machine::checkpoint::IDLE_CHECKPOINT_MS;
use crate::machine::draft_gc::{self, DraftGcEffect, DraftGcEvent};
use crate::machine::write_behind::{self as wb, WriteBehindEvent};
use crate::native::{boot_record, handoff_packet, sql};
use crate::{FlushReason, FlushReport, StorageError};

/// The page size a file is rewritten to (`Writer::repage`), and the largest file rewritten.
const REPAGE_TO: i64 = 16384;
const REPAGE_MAX: i64 = 64 * 1024 * 1024;
/// An unsynced commit (`commit_soon`, write-behind): SQLite's checkpoint off for it, as it would
/// run at OFF (`Writer::wal_unsynced`); and back.
pub(super) const UNSYNCED: &str = "PRAGMA synchronous = OFF; PRAGMA wal_autocheckpoint = 0";
pub(super) const SYNCED: &str = "PRAGMA synchronous = NORMAL; PRAGMA wal_autocheckpoint = 1000";
const DURABLE: &str = "PRAGMA synchronous = FULL; PRAGMA wal_autocheckpoint = 0";
/// The longest unsynced commits wait before `SyncWal` syncs `-wal` in place (zero `pwrite`
/// amplification), and the most WAL they fill before a `PASSIVE` checkpoint bounds `-wal` size.
const UNSYNCED_FOR: Duration = Duration::from_secs(30);
const UNSYNCED_FOR_MS: u64 = 30_000;
const SYNC_THEN_CHECKPOINT_MS: u64 = IDLE_CHECKPOINT_MS.saturating_sub(UNSYNCED_FOR_MS);
const UNSYNCED_BYTES: u64 = 16 * 1024 * 1024;
/// Total `-wal` size ceiling during sustained active runs without a 15-minute idle gap:
/// checked once `UNSYNCED_FOR` elapses or after `SyncWal` so continuous writes cannot grow
/// `-wal` unboundedly even as `SyncWal` advances `base_bytes` every 30 s.
const MAX_WAL_BYTES: u64 = 32 * 1024 * 1024;

/// Explicit `(synchronous, wal_autocheckpoint)` state of the writer's SQLite connection.
/// Updated only after SQLite confirms `execute_batch(...)` returned `Ok(())`, and reset to
/// `Unknown` on any `Err` or external helper call that may toggle connection PRAGMAs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PragmaMode {
    #[default]
    Unknown,
    Synced,
    Unsynced,
    Durable,
}

impl PragmaMode {
    const fn sql(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            Self::Synced => Some(SYNCED),
            Self::Unsynced => Some(UNSYNCED),
            Self::Durable => Some(DURABLE),
        }
    }
}

/// Lazily opened handle to `<db>-wal` plus the connection's active [`PragmaMode`] tracker, kept
/// open across `Clean` and `Dirty` because `SQLITE_FCNTL_PERSIST_WAL` retains `-wal` on disk
/// across truncating checkpoints.
#[derive(Default)]
pub(super) enum WalFile {
    #[default]
    Unopened,
    UnopenedWith(PragmaMode),
    Open(std::fs::File, PragmaMode),
}

impl WalFile {
    fn pragma(&self) -> PragmaMode {
        match self {
            Self::Unopened => PragmaMode::Unknown,
            Self::UnopenedWith(m) | Self::Open(_, m) => *m,
        }
    }

    fn set_pragma(&mut self, next: PragmaMode) {
        match self {
            Self::Unopened => *self = Self::UnopenedWith(next),
            Self::UnopenedWith(m) | Self::Open(_, m) => *m = next,
        }
    }

    fn get_or_open(&mut self, conn: &Connection) -> Option<&std::fs::File> {
        if matches!(self, Self::Unopened | Self::UnopenedWith(_))
            && let Some(file) = conn.path().map(|p| format!("{p}-wal")).and_then(|p| std::fs::OpenOptions::new().write(true).open(p).ok())
        {
            *self = Self::Open(file, self.pragma());
        }
        match self { Self::Open(file, _) => Some(file), Self::Unopened | Self::UnopenedWith(_) => None }
    }

    pub(super) fn len(&mut self, conn: &Connection) -> u64 {
        if let Some(len) = self.get_or_open(conn).and_then(|f| f.metadata().ok()).map(|m| m.len()) {
            return len;
        }
        // Fallback when `-wal` cannot be opened for write: `metadata` reads live NTFS FCB size
        // without needing write permission.
        conn.path().and_then(|p| std::fs::metadata(format!("{p}-wal")).ok()).map_or(0, |m| m.len())
    }

    fn sync_all(&mut self, conn: &Connection) -> Option<u64> {
        let file = self.get_or_open(conn)?;
        file.sync_all().ok()?;
        Some(file.metadata().ok().map_or(0, |m| m.len()))
    }

    fn close(&mut self) { *self = Self::UnopenedWith(self.pragma()); }
    pub(super) fn reset(&mut self) { *self = Self::Unopened; }

    /// Switches SQLite to `target` only when the connection is not already confirmed in it.
    /// Updates cached [`PragmaMode`] strictly after `execute_batch` returns `Ok(())`, and marks
    /// `Unknown` on any `Err`.
    pub(super) fn ensure_pragma(&mut self, conn: &Connection, target: PragmaMode) -> rusqlite::Result<()> {
        let Some(sql) = target.sql() else { return Ok(()) };
        if self.pragma() == target {
            return Ok(());
        }
        match conn.execute_batch(sql) {
            Ok(()) => {
                self.set_pragma(target);
                Ok(())
            }
            Err(e) => {
                self.set_pragma(PragmaMode::Unknown);
                Err(e)
            }
        }
    }
}

/// Whether the dirty WAL holds any `synchronous = OFF` commits waiting for a sync or checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WalSync {
    /// Every committed frame in the WAL has been synced (via `sync_wal`, a completed `PASSIVE`
    /// checkpoint, or a synced commit). `base_bytes` is the live `-wal` file length when synced
    /// (including after `PASSIVE`, which resets the logical write cursor without truncating).
    Synced { base_bytes: u64 },
    /// At least one unsynced commit landed at `since` and has not been synced or checkpointed yet.
    /// `base_bytes` is the `-wal` length at the previous sync so unsynced growth is bounded past
    /// `UNSYNCED_BYTES` without syncing on every commit when the WAL stays above 16 MiB.
    Unsynced { since: Instant, base_bytes: u64 },
}

/// The writer's WAL checkpoint and sync-deadline state.
///
/// Holds the unsynced window (`WalSync`) inside `Dirty`, so a `Clean` WAL can never carry an
/// unsynced deadline (`crate::machine::checkpoint::WalState` stays unchanged for external callers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Wal {
    #[default]
    Clean,
    /// All WAL frames have been checkpointed and truncated, but the boot record on page 2 is still
    /// behind the tables (deferred to clean quit so mid-session idle checkpoints skip rebuilding it
    /// and leave zero idle timers armed).
    BootStale,
    Dirty {
        attempt: Attempt,
        /// A commit since the last checkpoint changed what the boot record holds.
        boot_stale: bool,
        sync: WalSync,
    },
}

impl Wal {
    pub(super) fn is_clean(self) -> bool {
        self == Self::Clean
    }

    /// True when every committed WAL frame is durably synced (or no frames remain).
    pub(super) fn is_durable(self) -> bool {
        matches!(self, Self::Clean | Self::BootStale | Self::Dirty { sync: WalSync::Synced { .. }, .. })
    }
}

pub(super) enum WalEvent {
    /// Database opened with pre-existing WAL frames or a stale boot record (unsynced until
    /// checkpointed or synced).
    OpenedDirty { boot_stale: bool, now: Instant },
    /// The boot record must be rebuilt at the next checkpoint (no new SQLite commit of its own,
    /// e.g. after attaching the draft journal).
    BootStale,
    /// A Tier 0 commit landed with `synchronous = FULL`, syncing the entire WAL up to `wal_bytes`.
    DurableCommitted { boot: bool, wal_bytes: u64 },
    /// An unsynced (`synchronous = OFF` or `NORMAL`) commit landed; `wal_bytes` is the `-wal` file length.
    UnsyncedCommitted { boot: bool, now: Instant, wal_bytes: u64 },
    /// `PRAGMA wal_checkpoint(PASSIVE)` checkpointed every frame in the WAL (`busy == 0`,
    /// `log >= 0`, `checkpointed >= log`); `wal_bytes` is the actual `-wal` length afterward.
    PassiveCheckpointed { wal_bytes: u64 },
    /// `PRAGMA wal_checkpoint(PASSIVE)` errored, was busy, or left frames uncheckpointed.
    PassiveCheckpointIncomplete { now: Instant },
    /// `sync_wal` successfully synced `-wal` to disk (`File::sync_all`) at `wal_bytes`.
    /// `allow_truncate` is `false` for fallback syncs after a failed/incomplete checkpoint so
    /// `WalSynced` does not trigger a back-to-back `TRUNCATE` stall.
    WalSynced { wal_bytes: u64, allow_truncate: bool },
    /// `sync_wal` could not open or sync `-wal`; data stays unsynced until a later sync succeeds.
    WalSyncFailed { now: Instant },
    TimerFired { attempt: Attempt },
    QuitRequested,
    /// Update handoff exit: flush pending writes to WAL and sync `-wal` durably without a
    /// synchronous full `TRUNCATE` checkpoint or boot-record rebuild.
    UpdateRestartRequested,
    Checkpointed { boot_rebuilt: bool },
    /// `boot_rebuilt`: `boot_record::rebuild` succeeded (so `boot_stale` is now cleared).
    /// `wrote_wal`: new frames (`rebuild` or `unstamp`) landed in `-wal` before `TRUNCATE` failed.
    CheckpointFailed { boot_rebuilt: bool, wrote_wal: bool, now: Instant },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum WalEffect {
    ArmTimer { attempt: Attempt, delay_ms: u64 },
    CancelTimer,
    /// Run `PRAGMA wal_checkpoint(PASSIVE)` to bound unsynced frames while writes keep coming.
    PassiveCheckpoint,
    /// Sync `<db>-wal` directly (`File::sync_all`); when `allow_truncate` is `true`, a completed
    /// sync with `wal_bytes >= MAX_WAL_BYTES` triggers an idle `TRUNCATE` without boot rebuild.
    SyncWal { allow_truncate: bool },
    /// Rebuild the boot record first when `rebuild_boot`, then `PRAGMA wal_checkpoint(TRUNCATE)`.
    Checkpoint { rebuild_boot: bool },
}

fn wal_step(seq: &mut Seq, state: &mut Wal, event: WalEvent) -> Effects<WalEffect> {
    match (*state, event) {
        (Wal::Clean, WalEvent::OpenedDirty { boot_stale, now }) => {
            let attempt = seq.next();
            *state = Wal::Dirty { attempt, boot_stale, sync: WalSync::Unsynced { since: now, base_bytes: 0 } };
            Effects::one(WalEffect::ArmTimer { attempt, delay_ms: UNSYNCED_FOR_MS.min(IDLE_CHECKPOINT_MS) })
        }
        // Marks the boot record stale without recording a new commit or arming an idle timer
        // (boot record rebuilds are deferred to clean quit).
        (Wal::Clean | Wal::BootStale, WalEvent::BootStale) => {
            *state = Wal::BootStale;
            Effects::none()
        }
        (Wal::Dirty { attempt, sync, .. }, WalEvent::BootStale) => {
            *state = Wal::Dirty { attempt, boot_stale: true, sync };
            Effects::none()
        }
        (s, WalEvent::DurableCommitted { boot, wal_bytes }) => {
            let prev_boot = matches!(s, Wal::BootStale | Wal::Dirty { boot_stale: true, .. });
            let attempt = seq.next();
            *state = Wal::Dirty { attempt, boot_stale: prev_boot || boot, sync: WalSync::Synced { base_bytes: wal_bytes } };
            if wal_bytes >= MAX_WAL_BYTES {
                // Frequent Tier-0 commits (< 30 s apart) keep resetting `Synced { base_bytes }`
                // before `SyncWal` fires; truncate once `-wal` reaches MAX_WAL_BYTES.
                Effects::one(WalEffect::Checkpoint { rebuild_boot: false })
            } else {
                Effects::one(WalEffect::ArmTimer { attempt, delay_ms: IDLE_CHECKPOINT_MS })
            }
        }
        (s, WalEvent::UnsyncedCommitted { boot, now, wal_bytes }) => {
            let (prev_boot, since, base_bytes) = match s {
                Wal::Dirty { boot_stale, sync: WalSync::Unsynced { since, base_bytes }, .. } => (boot_stale, since, base_bytes),
                Wal::Dirty { boot_stale, sync: WalSync::Synced { base_bytes }, .. } => (boot_stale, now, base_bytes),
                Wal::BootStale => (true, now, 0),
                Wal::Clean => (false, now, 0),
            };
            // If `-wal` wrapped or truncated below the previous sync baseline, every byte now in
            // `-wal` belongs to the new cycle; reset `base_bytes` so growth past the old baseline
            // does not drop the unsynced byte count back to zero.
            let base_bytes = if wal_bytes < base_bytes { 0 } else { base_bytes };
            let attempt = seq.next();
            let boot_stale = prev_boot || boot;
            // Stay Unsynced until PassiveCheckpointed, WalSynced, or Checkpointed confirms durability.
            *state = Wal::Dirty { attempt, boot_stale, sync: WalSync::Unsynced { since, base_bytes } };
            let elapsed = now.saturating_duration_since(since);
            if wal_bytes - base_bytes >= UNSYNCED_BYTES {
                if wal_bytes >= MAX_WAL_BYTES {
                    // Already at ceiling: truncate directly instead of running PASSIVE + TRUNCATE.
                    Effects::one(WalEffect::Checkpoint { rebuild_boot: false })
                } else {
                    // Bound unsynced `-wal` growth once it exceeds UNSYNCED_BYTES.
                    Effects::two(WalEffect::PassiveCheckpoint, WalEffect::ArmTimer { attempt, delay_ms: IDLE_CHECKPOINT_MS })
                }
            } else if elapsed >= UNSYNCED_FOR && wal_bytes >= MAX_WAL_BYTES {
                // Bound total `-wal` size during sustained active runs without rebuilding `boot`.
                Effects::one(WalEffect::Checkpoint { rebuild_boot: false })
            } else if elapsed >= UNSYNCED_FOR {
                // Sync `-wal` directly at the 30 s power-cut bound without rewriting main DB pages.
                Effects::one(WalEffect::SyncWal { allow_truncate: true })
            } else {
                let rem = UNSYNCED_FOR.saturating_sub(elapsed).as_millis() as u64;
                Effects::one(WalEffect::ArmTimer { attempt, delay_ms: rem.clamp(1, IDLE_CHECKPOINT_MS) })
            }
        }
        (Wal::Dirty { boot_stale, .. }, WalEvent::PassiveCheckpointed { wal_bytes }) => {
            let attempt = seq.next();
            // Keep `base_bytes = wal_bytes` because PASSIVE does not shrink `-wal` on disk;
            // resetting to 0 would fire PASSIVE on every subsequent commit.
            *state = Wal::Dirty { attempt, boot_stale, sync: WalSync::Synced { base_bytes: wal_bytes } };
            if wal_bytes >= MAX_WAL_BYTES {
                Effects::one(WalEffect::Checkpoint { rebuild_boot: false })
            } else {
                Effects::one(WalEffect::ArmTimer { attempt, delay_ms: IDLE_CHECKPOINT_MS })
            }
        }
        (Wal::Dirty { attempt, boot_stale, sync }, WalEvent::PassiveCheckpointIncomplete { now }) => {
            let sync = match sync {
                WalSync::Unsynced { since, base_bytes } => WalSync::Unsynced { since, base_bytes },
                WalSync::Synced { base_bytes } => WalSync::Unsynced { since: now, base_bytes },
            };
            *state = Wal::Dirty { attempt, boot_stale, sync };
            Effects::one(WalEffect::SyncWal { allow_truncate: false })
        }
        (Wal::Dirty { boot_stale, .. }, WalEvent::WalSynced { wal_bytes, allow_truncate }) => {
            let attempt = seq.next();
            *state = Wal::Dirty { attempt, boot_stale, sync: WalSync::Synced { base_bytes: wal_bytes } };
            if allow_truncate && wal_bytes >= MAX_WAL_BYTES {
                // Steady low-rate writes can grow `-wal` across many 30 s syncs without a 15-min
                // pause; truncate it once it hits MAX_WAL_BYTES without rebuilding `boot`.
                Effects::one(WalEffect::Checkpoint { rebuild_boot: false })
            } else {
                Effects::one(WalEffect::ArmTimer { attempt, delay_ms: SYNC_THEN_CHECKPOINT_MS.max(1) })
            }
        }
        (Wal::Dirty { boot_stale, sync, .. }, WalEvent::WalSyncFailed { now }) => {
            let base_bytes = match sync {
                WalSync::Unsynced { base_bytes, .. } | WalSync::Synced { base_bytes } => base_bytes,
            };
            let attempt = seq.next();
            *state = Wal::Dirty { attempt, boot_stale, sync: WalSync::Unsynced { since: now, base_bytes } };
            Effects::one(WalEffect::ArmTimer { attempt, delay_ms: IDLE_CHECKPOINT_MS })
        }
        (Wal::Dirty { attempt, sync, .. }, WalEvent::TimerFired { attempt: fired }) if attempt == fired => {
            match sync {
                WalSync::Unsynced { .. } => Effects::one(WalEffect::SyncWal { allow_truncate: true }),
                // Boot record is only read at launch: skip rebuilding it mid-session so idle
                // checkpoints don't rewrite 64-512 KiB of uncompressed boot packet bytes.
                WalSync::Synced { .. } => Effects::one(WalEffect::Checkpoint { rebuild_boot: false }),
            }
        }
        (Wal::Dirty { boot_stale, .. }, WalEvent::QuitRequested) => {
            Effects::two(WalEffect::CancelTimer, WalEffect::Checkpoint { rebuild_boot: boot_stale })
        }
        (Wal::BootStale, WalEvent::QuitRequested) => {
            Effects::two(WalEffect::CancelTimer, WalEffect::Checkpoint { rebuild_boot: true })
        }
        (Wal::Dirty { sync: WalSync::Unsynced { .. }, .. }, WalEvent::UpdateRestartRequested) => {
            Effects::two(WalEffect::CancelTimer, WalEffect::SyncWal { allow_truncate: false })
        }
        (Wal::Dirty { sync: WalSync::Synced { .. }, .. }, WalEvent::UpdateRestartRequested) => {
            Effects::one(WalEffect::CancelTimer)
        }
        (Wal::Dirty { boot_stale, .. }, WalEvent::Checkpointed { boot_rebuilt }) => {
            *state = if boot_stale && !boot_rebuilt { Wal::BootStale } else { Wal::Clean };
            Effects::one(WalEffect::CancelTimer)
        }
        (Wal::BootStale, WalEvent::Checkpointed { boot_rebuilt }) => {
            *state = if boot_rebuilt { Wal::Clean } else { Wal::BootStale };
            Effects::one(WalEffect::CancelTimer)
        }
        // The file was busy or failed: sync `-wal` directly if unsynced frames remain (including
        // a `boot_record::rebuild` or `unstamp` committed at NORMAL just before TRUNCATE failed)
        // so idle or quit never leaves data unsynced on disk, then back off without immediately
        // re-triggering TRUNCATE.
        (Wal::BootStale, WalEvent::CheckpointFailed { boot_rebuilt, wrote_wal, now }) => {
            if wrote_wal {
                let attempt = seq.next();
                *state = Wal::Dirty {
                    attempt,
                    boot_stale: !boot_rebuilt,
                    sync: WalSync::Unsynced { since: now, base_bytes: 0 },
                };
                Effects::one(WalEffect::SyncWal { allow_truncate: false })
            } else {
                Effects::none()
            }
        }
        (Wal::Dirty { boot_stale, sync, .. }, WalEvent::CheckpointFailed { boot_rebuilt, wrote_wal, now }) => {
            let attempt = seq.next();
            let boot_stale = boot_stale && !boot_rebuilt;
            let sync = match sync {
                WalSync::Unsynced { since, base_bytes } => WalSync::Unsynced { since, base_bytes },
                WalSync::Synced { base_bytes } if wrote_wal => WalSync::Unsynced { since: now, base_bytes },
                WalSync::Synced { base_bytes } => WalSync::Synced { base_bytes },
            };
            *state = Wal::Dirty { attempt, boot_stale, sync };
            if matches!(sync, WalSync::Unsynced { .. }) {
                Effects::one(WalEffect::SyncWal { allow_truncate: false })
            } else {
                Effects::one(WalEffect::ArmTimer { attempt, delay_ms: IDLE_CHECKPOINT_MS })
            }
        }
        _ => Effects::none(),
    }
}

impl Writer {
    /// Unsynced commits leave SQLite's own checkpoint off (`UNSYNCED`): one run at
    /// `synchronous = OFF` copies unsynced frames into the database file without a sync first,
    /// which a power cut could leave half-written. This runs it at NORMAL instead (the WAL synced,
    /// then copied, then the file synced) once unsynced commits have piled up for
    /// `UNSYNCED_FOR` or the WAL has passed `UNSYNCED_BYTES`, which bounds what a power cut can
    /// lose while changes keep coming; a quiet spell's checkpoint (`IDLE_CHECKPOINT_MS`) and the
    /// quit's come sooner.
    pub(super) fn wal_unsynced(&mut self, boot: bool) {
        // Callers outside `durability.rs` (`with_unsynced`, `with_unsynced_pragmas`) toggle
        // `synchronous` / `wal_autocheckpoint` directly on `self.conn`: invalidate cached mode.
        self.wal_file.set_pragma(PragmaMode::Unknown);
        self.wal_unsynced_inner(boot);
    }

    /// Records an unsynced commit without invalidating cached [`PragmaMode`] (caller tracked it via [`WalFile::ensure_pragma`]).
    pub(super) fn wal_unsynced_inner(&mut self, boot: bool) {
        self.pending_handoff = None;
        let wal_bytes = self.wal_file.len(&self.conn);
        self.tracer.note_wal(wal_bytes);
        self.wal_event(WalEvent::UnsyncedCommitted { boot, now: Instant::now(), wal_bytes });
    }

    fn ensure_pragma(&mut self, target: PragmaMode) -> rusqlite::Result<()> {
        self.wal_file.ensure_pragma(&self.conn, target)
    }

    /// A Tier 0 write: committed and synced (`synchronous = FULL`) before it returns.
    pub(super) fn durable<T>(&mut self, boot: bool, mut f: impl FnMut(&Connection, i64) -> rusqlite::Result<T>) -> Result<T, StorageError> {
        let now = (self.clock)();
        let result = self.with_io_recovery(|w| {
            let changes_before = w.conn.total_changes();
            let unstamp = boot && w.stamp == Stamp::Carried;
            w.ensure_pragma(PragmaMode::Durable)?;
            let tx = Transaction::new_unchecked(&w.conn, TransactionBehavior::Immediate)?;
            if unstamp { boot_record::unstamp(&tx)?; }
            let out = f(&tx, now)?;
            tx.commit()?;
            Ok((out, w.conn.total_changes() != changes_before, unstamp))
        });
        note(&result);
        match result {
            Ok((out, wrote, unstamp)) => {
                if unstamp {
                    self.stamp = Stamp::Moved;
                }
                // SQLite's `sqlite3PagerCommitPhaseOne` returns early without writing WAL frames
                // or calling `xSync` when a transaction modifies zero rows; do not clear
                // `WalSync::Unsynced` for a no-op commit that never synced `-wal`.
                stats::record_durable_tx(wrote);
                if wrote {
                    self.pending_handoff = None;
                    let wal_bytes = self.wal_file.len(&self.conn);
                    self.tracer.note_wal(wal_bytes);
                    self.wal_event(WalEvent::DurableCommitted { boot, wal_bytes });
                }
                Ok(out)
            }
            Err(e) => {
                let _ = self.ensure_pragma(PragmaMode::Synced);
                Err(StorageError(e.to_string()))
            }
        }
    }

    /// An immediate unsynced transaction (survives process kill in OS WAL page cache; synced by
    /// the periodic `SyncWal` or quit checkpoint). Used for idempotent post-ACK `outbox.delete`.
    pub(super) fn unsynced_write<T>(&mut self, mut f: impl FnMut(&Connection, i64) -> rusqlite::Result<T>) -> Result<T, StorageError> {
        let now = (self.clock)();
        let result = self.with_io_recovery(|w| {
            let changes_before = w.conn.total_changes();
            w.ensure_pragma(PragmaMode::Unsynced)?;
            let tx = Transaction::new_unchecked(&w.conn, TransactionBehavior::Immediate)?;
            let out = f(&tx, now)?;
            tx.commit()?;
            Ok((out, w.conn.total_changes() != changes_before))
        });
        note(&result);
        match result {
            Ok((out, wrote)) => {
                stats::record_tx(wrote);
                if wrote {
                    self.wal_unsynced_inner(false);
                }
                Ok(out)
            }
            Err(e) => {
                let _ = self.ensure_pragma(PragmaMode::Synced);
                Err(StorageError(e.to_string()))
            }
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        wb::has_pending(&self.state) || wb::has_pending(&self.docs) || wb::has_pending(&self.windows) || wb::has_pending(&self.previews) || wb::has_pending(&self.caches)
    }

    pub(super) fn flush(&mut self, reason: FlushReason, started: Instant) -> FlushReport {
        let full_quit = matches!(reason, FlushReason::Quit | FlushReason::SessionEnd);
        let update_restart = reason == FlushReason::UpdateRestart;
        let wal_needs_work = if full_quit {
            !self.wal.is_clean()
        } else if update_restart {
            matches!(self.wal, Wal::Dirty { sync: WalSync::Unsynced { .. }, .. })
        } else {
            false
        };
        if !self.has_pending() && !wal_needs_work {
            let _ = self.ensure_pragma(PragmaMode::Synced);
            if reason == FlushReason::Hide {
                self.conn.execute_batch("PRAGMA shrink_memory").ok();
            }
            let clean = !update_restart || self.wal.is_clean();
            return FlushReport { clean, micros: super::super::micros(started), ..FlushReport::default() };
        }
        self.written = 0;
        let mut batches: Vec<Batch> = Vec::new();
        batches.extend(step_buffer(&mut self.seq, &mut self.state, WriteBehindEvent::FlushRequested, STATE_MS, "state", &mut self.timers).into_iter().map(|(a, m)| Batch::State(a, m)));
        batches.extend(step_buffer(&mut self.seq, &mut self.docs, WriteBehindEvent::FlushRequested, DOCS_MS, "docs", &mut self.timers).into_iter().map(|(a, m)| Batch::Docs(a, m)));
        batches.extend(step_buffer(&mut self.seq, &mut self.windows, WriteBehindEvent::FlushRequested, WINDOWS_MS, "windows", &mut self.timers).into_iter().map(|(a, m)| Batch::Windows(a, m)));
        batches.extend(step_buffer(&mut self.seq, &mut self.previews, WriteBehindEvent::FlushRequested, PREVIEWS_MS, "previews", &mut self.timers).into_iter().map(|(a, m)| Batch::Previews(a, m)));
        batches.extend(step_buffer(&mut self.seq, &mut self.caches, WriteBehindEvent::FlushRequested, CACHES_MS, "caches", &mut self.timers).into_iter().map(|(a, m)| Batch::Caches(a, m)));
        self.commit(batches);
        // At quit / session-end / update-restart, complete the checkpoint (or fallback WAL sync)
        // before returning FlushReport so callers and `close()`'s `journal::finish` never observe
        // a clean/checkpointed answer while frames are still unsynced in the WAL.
        let had_wal = !self.wal.is_clean();
        self.quit_checkpoint(reason);
        let _ = self.ensure_pragma(PragmaMode::Synced);
        if full_quit {
            rune_core::marks::mark("writer.checkpointed");
        } else if update_restart && self.wal.is_durable() {
            rune_core::marks::mark("writer.wal_synced");
        } else if reason == FlushReason::Hide {
            self.conn.execute_batch("PRAGMA shrink_memory").ok();
        }
        let checkpointed = full_quit && had_wal && self.wal.is_clean();
        FlushReport { clean: false, rows: self.written, micros: super::super::micros(started), checkpointed, timed_out: false }
    }

    /// A file made before 16 KiB pages is rewritten with them as the storage closes, once, while
    /// it's small enough to take a few ms (`REPAGE_MAX`): a commit writes whole pages to the WAL,
    /// and the kill-safe tier commits a keystroke's draft at a time. A bigger file keeps its 64 KiB
    /// pages. Rewritten with `VACUUM` under the rollback journal, so a kill midway leaves the old
    /// file; the boot record's raw read is kept only if its table's root is still page 2.
    pub(super) fn repage(&mut self) {
        // Never drop `journal_meta` / `journal` or rewrite the file while unsaved rows, a dirty
        // WAL, write trouble, or unsettled draft-journal entries remain.
        if !self.wal.is_clean() || self.has_pending() || crate::write_trouble().is_some() || !super::super::journal::is_clean() {
            return;
        }
        let get = |pragma: &str| self.conn.query_row(&format!("PRAGMA {pragma}"), [], |r| r.get::<_, i64>(0)).unwrap_or(0);
        let (page, pages) = (get("page_size"), get("page_count"));
        if page <= REPAGE_TO || page * pages > REPAGE_MAX {
            return;
        }
        // Restore `synchronous = NORMAL` before any mutation (`handoff_packet::remove`,
        // `DELETE FROM journal*`, `VACUUM`), aborting `repage` cleanly if SQLite refuses.
        if self.ensure_pragma(PragmaMode::Synced).is_err() {
            return;
        }
        self.pending_handoff = None;
        if let Some(db) = self.conn.path().filter(|p| !p.is_empty()) {
            handoff_packet::remove(std::path::Path::new(db));
        }
        let t = Instant::now();
        // VACUUM moves every page: the draft journal's place goes with it, so it's reserved
        // again at the next launch (closed and clean by now: `journal::finish`).
        self.conn.execute_batch("DELETE FROM journal_meta; DELETE FROM journal;").ok();
        // Drop the extra handle to `<db>-wal` before switching journal modes so `-wal` cannot be
        // left delete-pending on Windows or bound to an unlinked inode if SQLite deletes it.
        self.wal_file.close();
        let done = self.conn.execute_batch(&format!("PRAGMA journal_mode = DELETE; PRAGMA page_size = {REPAGE_TO}; VACUUM; PRAGMA journal_mode = WAL;"));
        if done.is_err() {
            self.conn.execute_batch("PRAGMA journal_mode = WAL;").ok();
        }
        let root: i64 = self.conn.query_row("SELECT rootpage FROM sqlite_schema WHERE name = 'boot'", [], |r| r.get(0)).unwrap_or(0);
        if root != 2
            && let Ok(version) = super::super::schema::user_version(&self.conn)
        {
            super::super::schema::set_flags(&self.conn, version & super::super::schema::FLAG_MASK & !super::super::schema::FLAG_BOOT_PAGE2).ok();
        }
        // The WAL back to empty after any `user_version` update: the next launch reads the record raw.
        self.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).ok();
        { use std::io::Write as _; writeln!(std::io::stderr(), "opencode-storage: {} {} pages of {page} B into {REPAGE_TO} B pages in {} us", if done.is_ok() { "rewrote" } else { "couldn't rewrite" }, pages, t.elapsed().as_micros()).ok(); }
    }

    /// The kill-safe tier (`Storage::commit_soon`): once the queue is drained, the state,
    /// document and window rows waiting in their buffers go to the WAL in one commit (no sync).
    pub(super) fn commit_buffered(&mut self) {
        stats::record_commit_soon();
        let mut batches: Vec<Batch> = Vec::new();
        batches.extend(step_buffer(&mut self.seq, &mut self.state, WriteBehindEvent::FlushRequested, STATE_MS, "state", &mut self.timers).into_iter().map(|(a, m)| Batch::State(a, m)));
        // Keep drafts already held in the live mmap journal inside `self.docs` until `DOCS_MS`
        // expires (or an explicit `flush()`) so unrelated `commit_soon()` calls do not defeat
        // draft write coalescing.
        let (deferred_docs, prev_docs_due) = self.take_journaled_docs_for_commit_soon(&mut batches);
        batches.extend(step_buffer(&mut self.seq, &mut self.windows, WriteBehindEvent::FlushRequested, WINDOWS_MS, "windows", &mut self.timers).into_iter().map(|(a, m)| Batch::Windows(a, m)));
        // No sync at all, not even the WAL header's after a checkpoint (1,400 µs at NORMAL
        // against 145-165 µs, `proof\storage-2\first-commit.txt`): the frames are the operating
        // system's once written; the next checkpoint (at NORMAL) syncs them (`commit`).
        let committed = self.commit(batches);
        let _ = self.ensure_pragma(PragmaMode::Synced);
        if !deferred_docs.is_empty() && !wb::is_closed(&self.docs) {
            for (key, value) in deferred_docs {
                self.docs_event(WriteBehindEvent::Set { key, value });
            }
            // Clamp the re-armed `docs` timer to the prior deadline only on commit success so
            // write failures preserve their exponential retry backoff.
            if committed
                && let Some(old_due) = prev_docs_due
                && let Some(Some((_, due))) = self.timers.get_mut("docs")
                && *due > old_due
            {
                *due = old_due;
            }
        }
    }

    fn take_journaled_docs_for_commit_soon(&mut self, batches: &mut Vec<Batch>) -> (Vec<(String, DocValue)>, Option<Instant>) {
        let mut deferred = Vec::new();
        let prev_due = self.timers.get("docs").and_then(|t| t.map(|(_, d)| d));
        if let wb::WriteBehindState::Scheduled(s) = &mut self.docs {
            let pending = &mut s.pending;
            let mut flush_now = IndexMap::new();
            let mut defer = Vec::new();
            for (k, v) in std::mem::take(pending) {
                if v.0.is_some() && crate::native::journal::holds(&k, v.1) {
                    defer.push((k, v));
                } else {
                    flush_now.insert(k, v);
                }
            }
            if flush_now.is_empty() {
                pending.extend(defer);
                return (deferred, None);
            }
            *pending = flush_now;
            deferred = defer;
        }
        batches.extend(step_buffer(&mut self.seq, &mut self.docs, WriteBehindEvent::FlushRequested, DOCS_MS, "docs", &mut self.timers).into_iter().map(|(a, m)| Batch::Docs(a, m)));
        (deferred, prev_due)
    }

    /// The quit's checkpoint, after its flush answered: normal quit empties the WAL so the next
    /// open reads the boot record raw; an update handoff syncs `-wal` durably without a full
    /// `TRUNCATE` checkpoint so the replacement process opens as quickly as possible.
    pub(super) fn quit_checkpoint(&mut self, reason: FlushReason) {
        match reason {
            FlushReason::Quit | FlushReason::SessionEnd => self.wal_event(WalEvent::QuitRequested),
            FlushReason::UpdateRestart => self.wal_event(WalEvent::UpdateRestartRequested),
            FlushReason::Hide | FlushReason::Close => {}
        }
    }

    pub(super) fn close_machines(&mut self) {
        let effects = draft_gc::step(&mut self.seq, &mut self.gc, DraftGcEvent::CloseRequested);
        self.gc_effects(effects);
        self.state_event(WriteBehindEvent::CloseRequested);
        self.docs_event(WriteBehindEvent::CloseRequested);
        self.windows_event(WriteBehindEvent::CloseRequested);
        self.previews_event(WriteBehindEvent::CloseRequested);
        self.caches_event(WriteBehindEvent::CloseRequested);
        // Restore `Synced` explicitly before connection close (`CloseRequested` may have run
        // `with_unsynced`, so invalidate cached mode first).
        self.wal_file.set_pragma(PragmaMode::Unknown);
        let _ = self.ensure_pragma(PragmaMode::Synced);
    }

    /// The reservation's pages reached the file through an unsynced checkpoint that also emptied
    /// the WAL: until the file is synced, a power cut could keep the WAL's truncation and lose the
    /// pages. One sync of the file closes that (a kill never could: the OS has the writes).
    pub(super) fn sync_reservation(&mut self) {
        let t = Instant::now();
        // Through the storage's kept descriptor (`dbfile`): one opened and closed here would drop the
        // connection's locks on POSIX.
        let synced = self.conn.path().map(std::path::PathBuf::from).ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound)).and_then(|p| super::super::dbfile::get(&p)).and_then(|f| f.sync_all());
        rune_core::marks::mark("storage.reservation.synced");
        match synced {
            Ok(()) => self.reservation = Reservation::Durable,
            Err(e) => { use std::io::Write as _; writeln!(std::io::stderr(), "opencode-storage: couldn't sync the draft journal's reservation ({e}); the next synced checkpoint does").ok(); }
        }
        slow("syncing the draft journal's reservation", t);
    }

    pub(super) fn gc_effects(&mut self, effects: Effects<DraftGcEffect>) {
        for effect in effects {
            match effect {
                DraftGcEffect::ArmTimer { attempt, delay_ms } => {
                    self.timers.insert("gc", Some((attempt, Instant::now() + Duration::from_millis(u64::try_from(delay_ms).unwrap_or(0)))));
                }
                DraftGcEffect::CancelTimer => {
                    self.timers.insert("gc", None);
                }
                DraftGcEffect::Collect { attempt, at_ms, before_ms } => {
                    let event = match self.ensure_pragma(PragmaMode::Synced).and_then(|()| sql::collect_blobs(&self.conn, before_ms)) {
                        Ok((oldest, deleted)) => {
                            self.touched.retain(|_, t| *t >= before_ms);
                            if deleted > 0 {
                                self.wal_unsynced_inner(false);
                            }
                            DraftGcEvent::CollectSucceeded { attempt, at_ms, oldest_orphan_ms: oldest }
                        }
                        Err(e) => DraftGcEvent::CollectFailed { attempt, at_ms, error: e.to_string() },
                    };
                    let next = draft_gc::step(&mut self.seq, &mut self.gc, event);
                    self.gc_effects(next);
                }
                DraftGcEffect::ReportError(e) => { use std::io::Write as _; writeln!(std::io::stderr(), "opencode-storage: blob sweep failed: {e}").ok(); }
            }
        }
    }

    pub(super) fn wal_event(&mut self, event: WalEvent) {
        let mut queue: VecDeque<WalEffect> = wal_step(&mut self.seq, &mut self.wal, event).into_iter().collect();
        while let Some(effect) = queue.pop_front() {
            match effect {
                WalEffect::ArmTimer { attempt, delay_ms } => {
                    self.timers.insert("wal", Some((attempt, Instant::now() + Duration::from_millis(delay_ms))));
                }
                WalEffect::CancelTimer => {
                    self.timers.insert("wal", None);
                }
                WalEffect::PassiveCheckpoint => {
                    // Never checkpoint at `synchronous = OFF` (power cut could leave half-written
                    // main DB pages); restoring `Synced` is a zero-pragma no-op when already there.
                    let synced = self.ensure_pragma(PragmaMode::Synced).is_ok();
                    // SQLite's PASSIVE checkpoint can return busy == 0 even when a reader blocked
                    // progress (checkpointed < log), so require all logged frames to be checkpointed.
                    let complete = synced
                        && matches!(
                            self.conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))),
                            Ok((0, log, ckpt)) if log >= 0 && ckpt >= log
                        );
                    let event = if complete {
                        let wal_bytes = self.wal_file.len(&self.conn);
                        stats::record_passive_ckpt();
                        self.tracer.reset_wal(wal_bytes);
                        WalEvent::PassiveCheckpointed { wal_bytes }
                    } else {
                        WalEvent::PassiveCheckpointIncomplete { now: Instant::now() }
                    };
                    queue.extend(wal_step(&mut self.seq, &mut self.wal, event));
                }
                WalEffect::SyncWal { allow_truncate } => {
                    let event = match self.wal_file.sync_all(&self.conn) {
                        Some(wal_bytes) => {
                            rune_core::marks::mark("wal.synced");
                            stats::record_wal_sync();
                            self.tracer.note_wal(wal_bytes);
                            WalEvent::WalSynced { wal_bytes, allow_truncate }
                        }
                        None => WalEvent::WalSyncFailed { now: Instant::now() },
                    };
                    queue.extend(wal_step(&mut self.seq, &mut self.wal, event));
                }
                WalEffect::Checkpoint { rebuild_boot } => {
                    let synced = self.ensure_pragma(PragmaMode::Synced).is_ok();
                    let boot_dirty = matches!(self.wal, Wal::BootStale | Wal::Dirty { boot_stale: true, .. });
                    // When truncating mid-session without rebuilding `boot`, ensure `application_id`
                    // no longer matches the stored record's generation so a crash before clean quit
                    // always falls back to Stage B SQLite read (`FastBoot::UseSqlite("stale record")`).
                    let mut unstamped = false;
                    let prepared = synced
                        && if rebuild_boot {
                            let ok = self.rebuild_record().is_ok();
                            rune_core::marks::mark("writer.rebuilt");
                            ok
                        } else if boot_dirty && self.stamp == Stamp::Carried {
                            let ok = boot_record::unstamp(&self.conn).is_ok();
                            if ok {
                                self.stamp = Stamp::Moved;
                                unstamped = true;
                            }
                            ok
                        } else {
                            true
                        };
                    let complete = prepared
                        && matches!(
                            self.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))),
                            Ok((0, log, ckpt)) if log >= 0 && ckpt >= log
                        );
                    let event = if complete {
                        stats::record_truncate_ckpt();
                        self.tracer.reset_wal(0);
                        self.conn.execute_batch("PRAGMA shrink_memory").ok();
                        WalEvent::Checkpointed { boot_rebuilt: rebuild_boot }
                    } else {
                        let boot_rebuilt = rebuild_boot && prepared;
                        WalEvent::CheckpointFailed {
                            boot_rebuilt,
                            wrote_wal: boot_rebuilt || unstamped,
                            now: Instant::now(),
                        }
                    };
                    queue.extend(wal_step(&mut self.seq, &mut self.wal, event));
                }
            }
        }
    }
}
