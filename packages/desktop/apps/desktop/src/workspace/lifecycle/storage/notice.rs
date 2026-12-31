//! What the windows are told about where their state is: process-static adapter over
//! [`opencode_runtime::machines::boot_notice`].

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

pub use opencode_runtime::machines::boot_notice::Notice;
use opencode_runtime::machines::boot_notice as machine;

/// How the database opened, for what the windows are told.
pub(super) enum Opened {
    Saving {
        drafts_replayed: bool,
        dropped_drafts: Option<(usize, String)>,
        seed_failed: Option<(String, bool)>,
    },
    /// It couldn't (why): this run keeps its changes in memory.
    Memory(String),
    /// Another copy of the app has the profile: this run keeps its changes in memory.
    InUse,
    /// It was damaged: moved aside (here) and a new one made.
    Fresh(std::path::PathBuf),
}

impl Opened {
    pub(super) fn of(report: opencode_storage::BootReport) -> Opened {
        #[cfg(not(target_arch = "wasm32"))]
        SEED_DEFERRED.get_or_init(|| report.import.seeded_error.is_some() && !report.import.seeded_failed_final);
        match (report.error, report.damaged) {
            (Some(why), _) if why == opencode_storage::IN_USE => Opened::InUse,
            (Some(why), _) => Opened::Memory(why),
            (None, Some(kept)) => Opened::Fresh(kept),
            (None, None) => {
                #[cfg(not(target_arch = "wasm32"))]
                let dropped_drafts = (report.import.seeded_dropped_drafts > 0).then(|| {
                    (
                        report.import.seeded_dropped_drafts,
                        report.import.seeded_source_dir.as_ref().map_or_else(String::new, |p| p.display().to_string()),
                    )
                });
                #[cfg(target_arch = "wasm32")]
                let dropped_drafts = None;
                #[cfg(not(target_arch = "wasm32"))]
                let seed_failed = report.import.seeded_error.map(|why| (why, report.import.seeded_failed_final));
                #[cfg(target_arch = "wasm32")]
                let seed_failed = None;
                Opened::Saving { drafts_replayed: !report.created && report.journal_replayed, dropped_drafts, seed_failed }
            }
        }
    }

    fn into_runtime(self) -> machine::Opened {
        match self {
            Self::Saving { drafts_replayed, dropped_drafts, seed_failed } => {
                machine::Opened::Saving { drafts_replayed, dropped_drafts, seed_failed }
            }
            Self::Memory(why) => machine::Opened::Memory(why),
            Self::InUse => machine::Opened::InUse,
            Self::Fresh(kept) => machine::Opened::Fresh(kept),
        }
    }
}

pub(super) enum BootNoticeEvent {
    #[cfg(not(target_arch = "wasm32"))]
    Held(Notice),
    Adopted { opened: Opened, held_by_another_copy: bool },
    Take,
}

impl BootNoticeEvent {
    fn into_runtime(self) -> machine::BootNoticeEvent {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Held(notice) => machine::BootNoticeEvent::Held(notice),
            Self::Adopted { opened, held_by_another_copy } => {
                machine::BootNoticeEvent::Adopted { opened: opened.into_runtime(), held_by_another_copy }
            }
            Self::Take => machine::BootNoticeEvent::Take,
        }
    }
}

/// Process-static-synchronized wrapper around [`opencode_runtime::machines::boot_notice::BootNotice`] keeping `BOOT_NOTICE_PENDING`
/// updated on every transition under the `TOLD` mutex.
pub(super) struct BootNotice(machine::BootNotice);

impl BootNotice {
    pub(super) fn step(&mut self, event: BootNoticeEvent) -> Option<Notice> {
        let taken = self.0.step(event.into_runtime());
        BOOT_NOTICE_PENDING.store(self.0.is_pending(), Ordering::Release);
        taken
    }
}

/// The boot-time notice hand-over and ongoing write status owed to the windows.
pub(super) struct Told {
    pub(super) boot: BootNotice,
    writes: machine::WriteStatus,
}

static TOLD: Mutex<Told> =
    Mutex::new(Told { boot: BootNotice(machine::BootNotice::Booting), writes: machine::WriteStatus::Saving });
static BOOT_NOTICE_PENDING: AtomicBool = AtomicBool::new(false);
static SEEN_TROUBLE_GEN: AtomicU64 = AtomicU64::new(0);

pub(super) fn told() -> MutexGuard<'static, Told> {
    TOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the windows must be told about their state, once: the first window to take it says so.
/// A run in memory by design (headless, fixtures) has nothing to tell.
pub fn take_notice() -> Option<Notice> {
    let trouble_gen = opencode_storage::write_trouble_generation();
    if !BOOT_NOTICE_PENDING.load(Ordering::Acquire)
        && SEEN_TROUBLE_GEN.load(Ordering::Acquire) == trouble_gen
    {
        return None;
    }
    let mut t = told();
    if let Some(notice) = t.boot.step(BootNoticeEvent::Take) {
        return Some(notice);
    }
    // Writes that start or stop failing, told once each way (by the first window to poll).
    // Sample generation before `write_trouble()` so any concurrent transition is seen next poll.
    let observed_gen = opencode_storage::write_trouble_generation();
    let trouble = opencode_storage::write_trouble().map(|t| match t {
        opencode_storage::WriteTrouble::DiskFull => machine::WriteTrouble::DiskFull,
        opencode_storage::WriteTrouble::Failed(why) => machine::WriteTrouble::Failed(why),
    });
    let notice = t.writes.step(trouble);
    SEEN_TROUBLE_GEN.store(observed_gen, Ordering::Release);
    notice
}

/// True when an existing draft journal from the previous run attached and replayed cleanly.
#[cfg(not(target_arch = "wasm32"))]
pub fn drafts_replayed() -> bool {
    told().boot.0.drafts_replayed()
}

// Keep the report's disposition independent of which one-time notice a window consumes.
#[cfg(not(target_arch = "wasm32"))]
static SEED_DEFERRED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub fn seed_deferred() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        SEED_DEFERRED.get() == Some(&true)
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}
