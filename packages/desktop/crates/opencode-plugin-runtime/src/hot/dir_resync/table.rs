//! Pure watch-table data types and event classification for [`super::DirResyncWatcher`].

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::super::path_may_affect_snapshot;

pub(super) fn is_structural(kind: notify::EventKind) -> bool {
    kind.is_create()
        || kind.is_remove()
        || matches!(
            kind,
            notify::EventKind::Modify(notify::event::ModifyKind::Name(_)) | notify::EventKind::Any
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirIdentity {
    pub(super) canonical: PathBuf,
    #[cfg(unix)]
    pub(super) dev_ino: (u64, u64),
    #[cfg(not(unix))]
    pub(super) created: Option<std::time::SystemTime>,
}

/// Registration status derived strictly from settled [`super::machine::WatcherState`] values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RegistrationStatus {
    pub(super) all_registered: bool,
    pub(super) registered_dirs: BTreeSet<PathBuf>,
}

/// Result of probing one desired directory on the worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirProbe {
    pub(super) dir: PathBuf,
    pub(super) identity: Option<DirIdentity>,
    pub(super) parent: Option<PathBuf>,
    pub(super) parent_identity: Option<DirIdentity>,
}

/// Result of probing the current [`DirIdentity`] of an active watched parent directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParentProbe {
    pub(super) path: PathBuf,
    pub(super) identity: Option<DirIdentity>,
}

/// Result of one direct recursive `notify::Watcher::watch` attempt on the worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WatchResult {
    pub(super) path: PathBuf,
    pub(super) ok: bool,
}

/// Result of one non-recursive parent `notify::Watcher::watch` attempt on the worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParentWatchResult {
    pub(super) path: PathBuf,
    pub(super) ok: bool,
    pub(super) identity: Option<DirIdentity>,
}

/// Explicit per-directory watch registration state inside [`WatchTable`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DirWatchState {
    /// Direct recursive watch is live on `dir`, plus non-recursive `parent` watch when present.
    Watched { identity: DirIdentity, parent: Option<PathBuf> },
    /// `dir` does not currently exist; `fallback_parent` is watched non-recursively.
    Missing { fallback_parent: Option<PathBuf> },
    /// `dir` exists, but registering its direct recursive watch failed (e.g. OS watch limit);
    /// `fallback_parent` is watched best-effort while bounded backoff retries recover.
    DirectWatchFailed { fallback_parent: Option<PathBuf> },
}

pub(super) struct EventClassification {
    pub(super) probe_dirs: Vec<PathBuf>,
    pub(super) force_recheck: BTreeSet<PathBuf>,
    pub(super) force_parents: BTreeSet<PathBuf>,
    pub(super) content_changed: bool,
}

#[derive(Clone, Debug)]
pub(super) struct WatchTable {
    pub(super) desired: Vec<PathBuf>,
    pub(super) states: BTreeMap<PathBuf, DirWatchState>,
    pub(super) active_recursive: BTreeSet<PathBuf>,
    pub(super) active_parents: BTreeMap<PathBuf, Option<DirIdentity>>,
}

impl WatchTable {
    pub(super) fn new(desired: Vec<PathBuf>) -> Self {
        Self {
            desired,
            states: BTreeMap::new(),
            active_recursive: BTreeSet::new(),
            active_parents: BTreeMap::new(),
        }
    }

    pub(super) fn is_watched(&self, path: &Path) -> bool {
        self.active_recursive.contains(path) || self.active_parents.contains_key(path)
    }

    pub(super) fn parent_covered(&self, path: &Path) -> bool {
        self.active_recursive.contains(path)
            || self.active_parents.get(path).is_some_and(Option::is_some)
    }

    pub(super) fn state_parent(&self, dir: &Path) -> Option<&Path> {
        match self.states.get(dir)? {
            DirWatchState::Watched { parent, .. } => parent.as_deref(),
            DirWatchState::Missing { fallback_parent }
            | DirWatchState::DirectWatchFailed { fallback_parent } => fallback_parent.as_deref(),
        }
    }

    pub(super) fn has_missing_child_under(&self, parent: &Path) -> bool {
        self.states.values().any(|st| {
            matches!(st, DirWatchState::Missing { fallback_parent: Some(p) } if p == parent)
        })
    }

    pub(super) fn dir_covered(&self, dir: &Path) -> bool {
        match self.states.get(dir) {
            Some(DirWatchState::Watched { parent, .. }) => {
                self.active_recursive.contains(dir)
                    && parent.as_ref().is_none_or(|p| self.parent_covered(p))
            }
            Some(DirWatchState::Missing { fallback_parent }) => {
                fallback_parent.as_ref().is_some_and(|p| self.parent_covered(p))
            }
            Some(DirWatchState::DirectWatchFailed { .. }) | None => false,
        }
    }

    pub(super) fn coverage_complete(&self) -> bool {
        self.desired.iter().all(|dir| self.dir_covered(dir))
    }

    pub(super) fn incomplete_dirs(&self) -> Vec<PathBuf> {
        self.desired.iter().filter(|d| !self.dir_covered(d)).cloned().collect()
    }

    pub(super) fn missing_dirs(&self) -> Vec<PathBuf> {
        self.desired
            .iter()
            .filter(|d| matches!(self.states.get(*d), Some(DirWatchState::Missing { .. })))
            .cloned()
            .collect()
    }

    pub(super) fn registered_dirs(&self) -> BTreeSet<PathBuf> {
        self.desired
            .iter()
            .filter(|d| {
                self.active_recursive.contains(*d)
                    && matches!(self.states.get(*d), Some(DirWatchState::Watched { .. }))
            })
            .cloned()
            .collect()
    }

    pub(super) fn want_parents(&self) -> BTreeSet<PathBuf> {
        let mut want = BTreeSet::new();
        for st in self.states.values() {
            let parent = match st {
                DirWatchState::Watched { parent, .. } => parent.as_ref(),
                DirWatchState::Missing { fallback_parent }
                | DirWatchState::DirectWatchFailed { fallback_parent } => fallback_parent.as_ref(),
            };
            if let Some(p) = parent
                && !self.active_recursive.contains(p)
            {
                want.insert(p.clone());
            }
        }
        want
    }

    pub(super) fn any_path_relevant(&self, paths: &[PathBuf]) -> bool {
        paths.iter().any(|p| {
            self.desired.iter().any(|dir| {
                if p.starts_with(dir) || dir.starts_with(p) {
                    return true;
                }
                matches!(
                    self.states.get(dir),
                    Some(DirWatchState::Watched { identity, .. })
                        if identity.canonical != *dir
                            && (p.starts_with(&identity.canonical)
                                || identity.canonical.starts_with(p))
                )
            }) || self.active_parents.iter().any(|(parent, id)| {
                parent.starts_with(p)
                    || id.as_ref().is_some_and(|id| {
                        id.canonical != *parent && id.canonical.starts_with(p)
                    })
            })
        })
    }

    pub(super) fn classify_events(
        &self,
        batch: &[(notify::EventKind, Vec<PathBuf>)],
    ) -> EventClassification {
        let mut touched_parents = BTreeSet::new();
        let mut force_parents = BTreeSet::new();
        for (parent, id) in &self.active_parents {
            let parent_canonical =
                id.as_ref().filter(|id| id.canonical != *parent).map(|id| id.canonical.as_path());
            for (kind, paths) in batch {
                let structural = is_structural(*kind);
                for p in paths {
                    if parent.starts_with(p)
                        || parent_canonical.is_some_and(|pc| pc.starts_with(p))
                    {
                        touched_parents.insert(parent.as_path());
                        if structural {
                            force_parents.insert(parent.clone());
                        }
                    }
                }
            }
        }
        let mut probe_dirs = Vec::new();
        let mut force_recheck = BTreeSet::new();
        let mut content_changed = false;
        for dir in &self.desired {
            let canonical = match self.states.get(dir) {
                Some(DirWatchState::Watched { identity, .. }) if identity.canonical != *dir => {
                    Some(identity.canonical.as_path())
                }
                _ => None,
            };
            let state_parent = self.state_parent(dir);
            let mut ancestor_or_self =
                state_parent.is_some_and(|par| touched_parents.contains(par));
            let mut force = state_parent.is_some_and(|par| force_parents.contains(par));
            for (kind, paths) in batch {
                let structural = is_structural(*kind);
                for p in paths {
                    if dir.starts_with(p) || canonical.is_some_and(|c| c.starts_with(p)) {
                        ancestor_or_self = true;
                        if structural {
                            force = true;
                        }
                    }
                    let in_logical =
                        p != dir && p.starts_with(dir) && path_may_affect_snapshot(dir, p);
                    let in_canonical = canonical.is_some_and(|c| {
                        p.as_path() != c && p.starts_with(c) && path_may_affect_snapshot(c, p)
                    });
                    if in_logical || in_canonical {
                        content_changed = true;
                    }
                }
            }
            if ancestor_or_self {
                probe_dirs.push(dir.clone());
                if force {
                    force_recheck.insert(dir.clone());
                }
            }
        }
        EventClassification { probe_dirs, force_recheck, force_parents, content_changed }
    }
}
