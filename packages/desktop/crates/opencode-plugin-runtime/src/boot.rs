//! Explicit state machine for staged plugin host startup (`Boot`, `Folders`, `Doze`) and
//! manifest platform/channel filtering.

use std::collections::VecDeque;

use opencode_plugin_spec::{Channel, Manifest, Platform};

use crate::sources::Found;

/// The plugin folders (`--plugin-dir`, overrides, installed plugins) of a window: not read yet,
/// being read on a worker, or in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Folders {
    #[default]
    Unread,
    Reading,
    Read,
}

/// Whether the built-ins queued in `later` that have a record of this build still owe their
/// after-frame doze (`doze_owed`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Doze {
    #[default]
    Done,
    Owed,
}

/// Where a window's plugin host boot stands: unstarted, or started with its folder scan, deferred
/// built-ins, and one-shot after-frame doze latch.
#[derive(Default)]
pub enum Boot {
    #[default]
    Unstarted,
    Started {
        /// Where reading the plugin folders stands.
        folders: Folders,
        /// Built-ins this launch's first screen doesn't show, started after its first frame.
        later: VecDeque<Found>,
        /// The boot record knows the built-ins' records, and those of `later` that have one
        /// haven't gone to sleep yet (`doze_owed`).
        doze: Doze,
    },
}

pub enum BootEvent {
    Start { later: Vec<Found>, doze: Doze },
    Doze,
    FirstFrame,
    FoldersLoaded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootEffect {
    Doze,
    StartLater,
    ReadFolders,
}

/// Borrowed read-only view over the deferred boot queue ([`Boot::later`]).
#[derive(Clone, Copy)]
pub struct LaterRef<'a>(Option<&'a VecDeque<Found>>);

impl<'a> LaterRef<'a> {
    #[inline]
    pub fn iter(self) -> std::collections::vec_deque::Iter<'a, Found> {
        self.0.map_or_else(std::collections::vec_deque::Iter::default, VecDeque::iter)
    }

    #[inline]
    pub fn first(self) -> Option<&'a Found> {
        self.0.and_then(VecDeque::front)
    }

    #[inline]
    pub fn len(self) -> usize {
        self.0.map_or(0, VecDeque::len)
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.0.is_none_or(VecDeque::is_empty)
    }
}

impl<'a> IntoIterator for LaterRef<'a> {
    type Item = &'a Found;
    type IntoIter = std::collections::vec_deque::Iter<'a, Found>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl Boot {
    pub fn is_started(&self) -> bool {
        matches!(self, Self::Started { .. })
    }

    /// True once higher-priority plugin folders (`--plugin-dir`, overrides, installed) finished scanning.
    pub fn folders_read(&self) -> bool {
        matches!(self, Self::Started { folders: Folders::Read, .. })
    }

    /// True while any higher-priority (non-`Tier::Package`) plugin still awaits deferred adoption.
    pub fn has_higher_priority_later(&self) -> bool {
        self.later().iter().any(|f| f.tier != crate::sources::Tier::Package)
    }

    pub fn later(&self) -> LaterRef<'_> {
        match self {
            Self::Unstarted => LaterRef(None),
            Self::Started { later, .. } => LaterRef(Some(later)),
        }
    }

    pub fn take_later(&mut self) -> Vec<Found> {
        match self {
            Self::Unstarted => Vec::new(),
            Self::Started { later, .. } => std::mem::take(later).into(),
        }
    }

    pub fn push_later(&mut self, found: Found) {
        if let Self::Started { later, .. } = self {
            later.push_back(found);
        }
    }

    pub fn extend_later(&mut self, found: Vec<Found>) {
        if let Self::Started { later, .. } = self {
            later.extend(found);
        }
    }

    pub fn set_later(&mut self, keep: Vec<Found>) {
        if let Self::Started { later, .. } = self {
            *later = keep.into();
        }
    }

    pub fn pop_front_later(&mut self) -> Option<Found> {
        match self {
            Self::Started { later, .. } => later.pop_front(),
            Self::Unstarted => None,
        }
    }

    pub fn step(&mut self, event: BootEvent) -> Vec<BootEffect> {
        match (self, event) {
            (boot @ Self::Unstarted, BootEvent::Start { later, doze }) => {
                *boot = Self::Started { folders: Folders::Unread, later: later.into(), doze };
                Vec::new()
            }
            (Self::Started { doze: doze @ Doze::Owed, .. }, BootEvent::Doze) => {
                *doze = Doze::Done;
                vec![BootEffect::Doze]
            }
            (Self::Started { folders, .. }, BootEvent::FirstFrame) => {
                let mut effects = vec![BootEffect::StartLater];
                if *folders == Folders::Unread {
                    *folders = Folders::Reading;
                    effects.push(BootEffect::ReadFolders);
                }
                effects
            }
            (Self::Started { folders, .. }, BootEvent::FoldersLoaded) => {
                *folders = Folders::Read;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

/// Whether `m` targets this platform (`windows`, `macos`, `linux`, or `web`) and release `channel`.
pub fn runs_here(m: &Manifest, channel: Channel) -> bool {
    let here = if cfg!(target_arch = "wasm32") {
        Platform::Web
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::Macos
    } else {
        Platform::Linux
    };
    (m.os.is_empty() || m.os.contains(&here))
        && (m.channels.is_empty() || m.channels.contains(&channel))
}
