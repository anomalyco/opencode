//! What the windows are told about where their state is: how the database opened, the
//! boot-time notice owed to the first window, and whether ongoing writes land.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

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
}

/// What the windows are told about where their state is, once, by the first window to take it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The database couldn't open (why): this run keeps its changes in memory.
    Memory(String),
    /// Another copy of OpenCode has this profile open: this run keeps its changes in memory.
    InUse,
    /// Another copy of OpenCode is finishing a save: the windows show the last save until it has.
    Waiting,
    /// The saved state was damaged: it's kept at this path, and the app started a new one.
    Damaged(String),
    /// Another process holds the file: the windows show its last checkpoint, and nothing is saved.
    Checkpoint,
    /// Another process holds the file and won't let it be read: a first-run screen; the saved
    /// state is untouched, and nothing is saved.
    FirstRun,
    /// The file came free and still holds what the windows show, or writes that failed succeed
    /// again: changes are saved again.
    Saving,
    /// Writes to the database fail (`opencode_storage::write_trouble`): what changes stays in memory
    /// and is written once a write succeeds. `full` when the disk is full, else the failure's words.
    NotSaving { full: bool, why: String },
    /// Some Official Desktop drafts could not be migrated (missing chunk/attachment blob).
    SeedDroppedDrafts { count: usize, official_dir: String },
    /// Official Desktop migration failed (either deferred for retry or settled after exhausting retries).
    SeedFailed { why: String, settled: bool },
}

/// Hand-over of a boot-time storage notice (and whether drafts replayed) to the first window.
pub(super) enum BootNotice {
    /// Before stage B adopts, and the boot packet was not held.
    Booting,
    /// The first frame showed a held file's stand-in; its notice has not been taken yet.
    HeldOwed(Notice),
    /// The first frame showed a held file's stand-in; its notice was already taken.
    HeldTold,
    /// Stage B adopted and owes the first window one notice (never coincides with replayed drafts).
    Owed(Notice),
    /// Stage B adopted with no boot notice left; no existing draft journal replayed.
    Settled,
    /// Stage B adopted cleanly after replaying an existing draft journal; no boot notice owed.
    DraftsReplayed,
}

pub(super) enum BootNoticeEvent {
    Held(Notice),
    Adopted { opened: Opened, held_by_another_copy: bool },
    Take,
}

impl BootNotice {
    fn drafts_replayed(&self) -> bool { matches!(self, Self::DraftsReplayed) }

    pub(super) fn step(&mut self, event: BootNoticeEvent) -> Option<Notice> {
        let taken = match (std::mem::replace(self, Self::Settled), event) {
            (Self::Booting, BootNoticeEvent::Held(notice)) => { *self = Self::HeldOwed(notice); None }
            (Self::Booting, BootNoticeEvent::Adopted { opened, .. }) => {
                *self = match opened {
                    Opened::Memory(why) => Self::Owed(Notice::Memory(why)),
                    Opened::InUse => Self::Owed(Notice::InUse),
                    Opened::Fresh(kept) => Self::Owed(Notice::Damaged(kept.display().to_string())),
                    Opened::Saving { seed_failed: Some((why, settled)), .. } => Self::Owed(Notice::SeedFailed { why, settled }),
                    Opened::Saving { dropped_drafts: Some((count, official_dir)), .. } => Self::Owed(Notice::SeedDroppedDrafts { count, official_dir }),
                    Opened::Saving { drafts_replayed: true, dropped_drafts: None, seed_failed: None } => Self::DraftsReplayed,
                    Opened::Saving { drafts_replayed: false, dropped_drafts: None, seed_failed: None } => Self::Settled,
                };
                None
            }
            (held @ (Self::HeldOwed(_) | Self::HeldTold), BootNoticeEvent::Adopted { opened, held_by_another_copy }) => {
                let kept_notice = match held { Self::HeldOwed(n) => Some(n), _ => None };
                *self = match opened {
                    // Held for another copy finishing a save ("OpenCode is finishing a save"), and the file
                    // changed under it: now it says this window won't save.
                    Opened::Memory(_) if held_by_another_copy => Self::Owed(Notice::InUse),
                    // The first frame's notice already says nothing is saved.
                    Opened::Memory(_) => kept_notice.map_or(Self::Settled, Self::Owed),
                    // In its own words, over a held frame's notice that blames another program.
                    Opened::InUse => Self::Owed(Notice::InUse),
                    Opened::Fresh(kept) => Self::Owed(Notice::Damaged(kept.display().to_string())),
                    // Preserve migration notices ahead of `Saving` so held boot never hides them.
                    Opened::Saving { seed_failed: Some((why, settled)), .. } => Self::Owed(Notice::SeedFailed { why, settled }),
                    Opened::Saving { dropped_drafts: Some((count, official_dir)), .. } => Self::Owed(Notice::SeedDroppedDrafts { count, official_dir }),
                    Opened::Saving { .. } => Self::Owed(Notice::Saving),
                };
                None
            }
            (Self::HeldOwed(n), BootNoticeEvent::Take) => { *self = Self::HeldTold; Some(n) }
            (Self::Owed(n), BootNoticeEvent::Take) => { *self = Self::Settled; Some(n) }
            (state, _) => { *self = state; None }
        };
        BOOT_NOTICE_PENDING.store(matches!(self, Self::HeldOwed(_) | Self::Owed(_)), Ordering::Release);
        taken
    }
}

/// What the windows were last told about ongoing database writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteStatus { Saving, Failed, DiskFull }

impl WriteStatus {
    fn step(&mut self, trouble: Option<opencode_storage::WriteTrouble>) -> Option<Notice> {
        let next = match &trouble {
            None => Self::Saving,
            Some(opencode_storage::WriteTrouble::Failed(_)) => Self::Failed,
            Some(opencode_storage::WriteTrouble::DiskFull) => Self::DiskFull,
        };
        if next == *self { return None; }
        let was = std::mem::replace(self, next);
        match trouble {
            Some(opencode_storage::WriteTrouble::DiskFull) => Some(Notice::NotSaving { full: true, why: String::new() }),
            Some(opencode_storage::WriteTrouble::Failed(why)) => Some(Notice::NotSaving { full: false, why }),
            None if was != Self::Saving => Some(Notice::Saving),
            None => None,
        }
    }
}

/// The boot-time notice hand-over and ongoing write status owed to the windows.
pub(super) struct Told { pub(super) boot: BootNotice, writes: WriteStatus }

static TOLD: Mutex<Told> = Mutex::new(Told { boot: BootNotice::Booting, writes: WriteStatus::Saving });
static BOOT_NOTICE_PENDING: AtomicBool = AtomicBool::new(false);
static SEEN_TROUBLE_GEN: AtomicU64 = AtomicU64::new(0);

pub(super) fn told() -> MutexGuard<'static, Told> { TOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }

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
    let notice = t.writes.step(opencode_storage::write_trouble());
    SEEN_TROUBLE_GEN.store(observed_gen, Ordering::Release);
    notice
}

/// True when an existing draft journal from the previous run attached and replayed cleanly.
pub fn drafts_replayed() -> bool { told().boot.drafts_replayed() }

// Keep the report's disposition independent of which one-time notice a window consumes.
#[cfg(not(target_arch = "wasm32"))]
static SEED_DEFERRED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub fn seed_deferred() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { SEED_DEFERRED.get() == Some(&true) }
    #[cfg(target_arch = "wasm32")]
    { false }
}
