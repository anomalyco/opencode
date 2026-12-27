//! Pure boot-time storage notice hand-over and ongoing write-status state machines.

use std::path::PathBuf;

/// How the database opened, for what the windows are told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opened {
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
    Fresh(PathBuf),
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BootNotice {
    /// Before stage B adopts, and the boot packet was not held.
    #[default]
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootNoticeEvent {
    Held(Notice),
    Adopted { opened: Opened, held_by_another_copy: bool },
    Take,
}

impl BootNotice {
    /// True when an existing draft journal from the previous run attached and replayed cleanly.
    pub fn drafts_replayed(&self) -> bool {
        matches!(self, Self::DraftsReplayed)
    }

    /// True while a one-time boot notice is waiting to be taken by a window.
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::HeldOwed(_) | Self::Owed(_))
    }

    pub fn step(&mut self, event: BootNoticeEvent) -> Option<Notice> {
        match (std::mem::replace(self, Self::Settled), event) {
            (Self::Booting, BootNoticeEvent::Held(notice)) => {
                *self = Self::HeldOwed(notice);
                None
            }
            (Self::Booting, BootNoticeEvent::Adopted { opened, .. }) => {
                *self = match opened {
                    Opened::Memory(why) => Self::Owed(Notice::Memory(why)),
                    Opened::InUse => Self::Owed(Notice::InUse),
                    Opened::Fresh(kept) => Self::Owed(Notice::Damaged(kept.display().to_string())),
                    Opened::Saving { seed_failed: Some((why, settled)), .. } => {
                        Self::Owed(Notice::SeedFailed { why, settled })
                    }
                    Opened::Saving { dropped_drafts: Some((count, official_dir)), .. } => {
                        Self::Owed(Notice::SeedDroppedDrafts { count, official_dir })
                    }
                    Opened::Saving {
                        drafts_replayed: true,
                        dropped_drafts: None,
                        seed_failed: None,
                    } => Self::DraftsReplayed,
                    Opened::Saving {
                        drafts_replayed: false,
                        dropped_drafts: None,
                        seed_failed: None,
                    } => Self::Settled,
                };
                None
            }
            (
                held @ (Self::HeldOwed(_) | Self::HeldTold),
                BootNoticeEvent::Adopted { opened, held_by_another_copy },
            ) => {
                let kept_notice = match held {
                    Self::HeldOwed(n) => Some(n),
                    _ => None,
                };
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
                    Opened::Saving { seed_failed: Some((why, settled)), .. } => {
                        Self::Owed(Notice::SeedFailed { why, settled })
                    }
                    Opened::Saving { dropped_drafts: Some((count, official_dir)), .. } => {
                        Self::Owed(Notice::SeedDroppedDrafts { count, official_dir })
                    }
                    Opened::Saving { .. } => Self::Owed(Notice::Saving),
                };
                None
            }
            (Self::HeldOwed(n), BootNoticeEvent::Take) => {
                *self = Self::HeldTold;
                Some(n)
            }
            (Self::Owed(n), BootNoticeEvent::Take) => {
                *self = Self::Settled;
                Some(n)
            }
            (state, _) => {
                *self = state;
                None
            }
        }
    }
}

/// Host-independent ongoing database write failure reported into [`WriteStatus::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteTrouble {
    DiskFull,
    Failed(String),
}

/// What the windows were last told about ongoing database writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WriteStatus {
    #[default]
    Saving,
    Failed,
    DiskFull,
}

impl WriteStatus {
    pub fn step(&mut self, trouble: Option<WriteTrouble>) -> Option<Notice> {
        let next = match &trouble {
            None => Self::Saving,
            Some(WriteTrouble::Failed(_)) => Self::Failed,
            Some(WriteTrouble::DiskFull) => Self::DiskFull,
        };
        if next == *self {
            return None;
        }
        let was = std::mem::replace(self, next);
        match trouble {
            Some(WriteTrouble::DiskFull) => {
                Some(Notice::NotSaving { full: true, why: String::new() })
            }
            Some(WriteTrouble::Failed(why)) => Some(Notice::NotSaving { full: false, why }),
            None if was != Self::Saving => Some(Notice::Saving),
            None => None,
        }
    }
}
