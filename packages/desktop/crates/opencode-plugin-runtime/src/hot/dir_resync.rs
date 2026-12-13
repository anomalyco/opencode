//! Resync-only recursive watcher over discovered package plugin directories.
//!
//! Tracks successfully registered watches separately from desired directories, watches an existing
//! parent for missing or replaced directories, and re-registers recursive watches when a directory
//! reappears or changes identity.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{Sender, channel};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use notify::{RecursiveMode, Watcher as _};

#[cfg(not(target_arch = "wasm32"))]
use super::path_may_affect_snapshot;
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct DirIdentity {
    canonical: PathBuf,
    #[cfg(unix)]
    dev_ino: (u64, u64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

#[cfg(not(target_arch = "wasm32"))]
fn dir_identity(dir: &Path) -> Option<DirIdentity> {
    let meta = std::fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    #[cfg(unix)]
    let dev_ino = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    Some(DirIdentity {
        canonical,
        #[cfg(unix)]
        dev_ino,
        #[cfg(not(unix))]
        created: meta.created().ok(),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn nearest_existing_ancestor(dir: &Path) -> Option<PathBuf> {
    let mut cur = dir.parent();
    while let Some(anc) = cur {
        if anc.is_dir() {
            return Some(anc.to_path_buf());
        }
        cur = anc.parent();
    }
    None
}

/// Explicit per-directory watch registration state inside [`DirResyncWatcher`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum DirWatchState {
    /// Direct recursive watch is registered on `dir` with observed `identity`, plus a non-recursive
    /// watch on `parent` (when present) to detect replacement or removal of `dir`.
    Watched {
        identity: DirIdentity,
        parent: Option<PathBuf>,
    },
    /// Direct recursive watch is not registered (directory missing or watch registration failed);
    /// `fallback_parent` is the nearest existing ancestor watched non-recursively.
    AwaitingDir { fallback_parent: Option<PathBuf> },
}

#[cfg(not(target_arch = "wasm32"))]
enum WatchMsg {
    FsEvent(notify::EventKind, Vec<PathBuf>),
    Retry,
    Stop,
}

#[cfg(not(target_arch = "wasm32"))]
struct WatchRegistry {
    desired: Vec<PathBuf>,
    states: BTreeMap<PathBuf, DirWatchState>,
    active_recursive: BTreeSet<PathBuf>,
    active_parents: BTreeSet<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WatchRegistry {
    fn new(mut desired: Vec<PathBuf>) -> Self {
        desired.sort();
        desired.dedup();
        Self {
            desired,
            states: BTreeMap::new(),
            active_recursive: BTreeSet::new(),
            active_parents: BTreeSet::new(),
        }
    }

    fn sync_dir(
        &mut self,
        dir: &Path,
        watcher: &mut notify::RecommendedWatcher,
        force_recheck: bool,
        notify_dirty: bool,
    ) -> bool {
        let prev = self.states.get(dir).cloned();
        match (prev, dir_identity(dir)) {
            (Some(DirWatchState::Watched { identity, .. }), Some(next_id))
                if identity == next_id && !force_recheck =>
            {
                let parent = dir.parent().filter(|p| p.is_dir()).map(Path::to_path_buf);
                self.states.insert(
                    dir.to_path_buf(),
                    DirWatchState::Watched { identity, parent },
                );
                false
            }
            (prev, Some(next_id)) => {
                if self.active_recursive.remove(dir) {
                    watcher.unwatch(dir).ok();
                }
                if self.active_parents.remove(dir) {
                    watcher.unwatch(dir).ok();
                }
                if watcher.watch(dir, RecursiveMode::Recursive).is_ok() {
                    self.active_recursive.insert(dir.to_path_buf());
                    let parent = dir.parent().filter(|p| p.is_dir()).map(Path::to_path_buf);
                    self.states.insert(
                        dir.to_path_buf(),
                        DirWatchState::Watched {
                            identity: next_id,
                            parent,
                        },
                    );
                    notify_dirty
                } else {
                    let fallback_parent = nearest_existing_ancestor(dir);
                    let was_watched = matches!(prev, Some(DirWatchState::Watched { .. }));
                    self.states.insert(
                        dir.to_path_buf(),
                        DirWatchState::AwaitingDir { fallback_parent },
                    );
                    notify_dirty && was_watched
                }
            }
            (prev, None) => {
                if self.active_recursive.remove(dir) {
                    watcher.unwatch(dir).ok();
                }
                let fallback_parent = nearest_existing_ancestor(dir);
                let was_watched = matches!(prev, Some(DirWatchState::Watched { .. }));
                self.states.insert(
                    dir.to_path_buf(),
                    DirWatchState::AwaitingDir { fallback_parent },
                );
                notify_dirty && was_watched
            }
        }
    }

    fn sync_parents(&mut self, watcher: &mut notify::RecommendedWatcher) {
        let mut want: BTreeSet<PathBuf> = BTreeSet::new();
        for st in self.states.values() {
            let p = match st {
                DirWatchState::Watched { parent, .. } => parent.as_ref(),
                DirWatchState::AwaitingDir { fallback_parent } => fallback_parent.as_ref(),
            };
            if let Some(p) = p
                && !self.active_recursive.contains(p)
            {
                want.insert(p.clone());
            }
        }
        let stale: Vec<PathBuf> = self
            .active_parents
            .iter()
            .filter(|p| !want.contains(*p))
            .cloned()
            .collect();
        for p in stale {
            self.active_parents.remove(&p);
            watcher.unwatch(&p).ok();
        }
        for p in want {
            if !self.active_parents.contains(&p)
                && watcher.watch(&p, RecursiveMode::NonRecursive).is_ok()
            {
                self.active_parents.insert(p);
            }
        }
    }

    fn publish(
        &self,
        registered: &Arc<Mutex<BTreeSet<PathBuf>>>,
        all_registered: &Arc<AtomicBool>,
    ) {
        *registered.lock().unwrap_or_else(|e| e.into_inner()) = self.active_recursive.clone();
        all_registered.store(
            self.active_recursive.len() == self.desired.len(),
            Ordering::Release,
        );
    }

    fn sync_all(
        &mut self,
        watcher: &mut notify::RecommendedWatcher,
        registered: &Arc<Mutex<BTreeSet<PathBuf>>>,
        all_registered: &Arc<AtomicBool>,
        notify_dirty: bool,
    ) -> bool {
        let mut dirty = false;
        let dirs = self.desired.clone();
        for dir in dirs {
            dirty |= self.sync_dir(&dir, watcher, false, notify_dirty);
        }
        self.sync_parents(watcher);
        self.publish(registered, all_registered);
        dirty
    }

    fn retry_unwatched(
        &mut self,
        watcher: &mut notify::RecommendedWatcher,
        registered: &Arc<Mutex<BTreeSet<PathBuf>>>,
        all_registered: &Arc<AtomicBool>,
    ) -> bool {
        let mut dirty = false;
        let dirs = self.desired.clone();
        for dir in dirs {
            if !self.active_recursive.contains(&dir) {
                dirty |= self.sync_dir(&dir, watcher, false, true);
            }
        }
        self.sync_parents(watcher);
        self.publish(registered, all_registered);
        dirty
    }

    fn any_path_relevant(&self, paths: &[PathBuf]) -> bool {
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
            })
        })
    }

    fn handle_events(
        &mut self,
        batch: &[(notify::EventKind, Vec<PathBuf>)],
        watcher: &mut notify::RecommendedWatcher,
        registered: &Arc<Mutex<BTreeSet<PathBuf>>>,
        all_registered: &Arc<AtomicBool>,
    ) -> bool {
        let mut dirty = false;
        let mut structural_any = false;
        let dirs = self.desired.clone();
        for dir in dirs {
            let canonical = match self.states.get(&dir) {
                Some(DirWatchState::Watched { identity, .. }) if identity.canonical != dir => {
                    Some(identity.canonical.clone())
                }
                _ => None,
            };
            let mut ancestor_or_self = false;
            let mut force_recheck = false;
            let mut content_changed = false;
            for (kind, paths) in batch {
                let structural = kind.is_create()
                    || kind.is_remove()
                    || matches!(
                        kind,
                        notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                            | notify::EventKind::Any
                    );
                for p in paths {
                    if dir.starts_with(p)
                        || canonical.as_ref().is_some_and(|c| c.starts_with(p))
                    {
                        ancestor_or_self = true;
                        if structural
                            && (*p == dir || canonical.as_deref() == Some(p.as_path()))
                        {
                            force_recheck = true;
                        }
                    }
                    let inside_logical =
                        *p != dir && p.starts_with(&dir) && path_may_affect_snapshot(&dir, p);
                    let inside_canonical = canonical.as_ref().is_some_and(|c| {
                        p != c && p.starts_with(c) && path_may_affect_snapshot(c, p)
                    });
                    if inside_logical || inside_canonical {
                        content_changed = true;
                    }
                }
            }
            if ancestor_or_self {
                structural_any = true;
                dirty |= self.sync_dir(&dir, watcher, force_recheck, true);
            }
            if content_changed {
                dirty = true;
            }
        }
        if structural_any {
            self.sync_parents(watcher);
            self.publish(registered, all_registered);
        }
        dirty
    }
}

/// Resync-only recursive watcher over discovered package plugin directories (including folders
/// whose previous read failed, were missing, or were atomically replaced). Tracks successfully
/// registered watches separately from desired directories, watches existing parents for missing or
/// replaced directories, and re-registers recursive watches when directories reappear or change
/// identity.
pub struct DirResyncWatcher {
    #[cfg(not(target_arch = "wasm32"))]
    cmd_tx: Sender<WatchMsg>,
    #[cfg(not(target_arch = "wasm32"))]
    dirty: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    all_registered: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    registered_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    #[cfg(target_arch = "wasm32")]
    _private: (),
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DirResyncWatcher {
    fn drop(&mut self) {
        self.cmd_tx.send(WatchMsg::Stop).ok();
    }
}

impl DirResyncWatcher {
    /// Watches `dirs` for filesystem changes affecting snapshots, invoking `waker` after a brief
    /// debounce whenever any relevant path changes or a missing/replaced directory is reconciled.
    pub fn spawn(dirs: Vec<PathBuf>, waker: Option<rune::Waker>) -> Option<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (dirs, waker);
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if dirs.is_empty() {
                return None;
            }
            let dirty = Arc::new(AtomicBool::new(false));
            let all_registered = Arc::new(AtomicBool::new(false));
            let registered_dirs = Arc::new(Mutex::new(BTreeSet::new()));
            let (tx, rx) = channel::<WatchMsg>();
            let fs_tx = tx.clone();
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    let Ok(event) = event else { return };
                    if !(event.kind.is_modify()
                        || event.kind.is_create()
                        || event.kind.is_remove()
                        || matches!(event.kind, notify::EventKind::Any))
                        || event.paths.is_empty()
                    {
                        return;
                    }
                    fs_tx.send(WatchMsg::FsEvent(event.kind, event.paths)).ok();
                })
                .ok()?;
            let mut registry = WatchRegistry::new(dirs);
            registry.sync_all(&mut watcher, &registered_dirs, &all_registered, false);
            let flag = dirty.clone();
            let reg_thread = registered_dirs.clone();
            let all_thread = all_registered.clone();
            std::thread::Builder::new()
                .name("pkg-dir-watch".to_owned())
                .spawn(move || {
                    while let Ok(msg) = rx.recv() {
                        match msg {
                            WatchMsg::Stop => break,
                            WatchMsg::Retry => {
                                if registry.retry_unwatched(&mut watcher, &reg_thread, &all_thread) {
                                    flag.store(true, Ordering::Release);
                                    if let Some(w) = &waker {
                                        w();
                                    }
                                }
                            }
                            WatchMsg::FsEvent(kind, paths) => {
                                if !registry.any_path_relevant(&paths) {
                                    continue;
                                }
                                let mut batch = vec![(kind, paths)];
                                let mut stopped = false;
                                let mut retry = false;
                                while let Ok(more) = rx.recv_timeout(Duration::from_millis(40)) {
                                    match more {
                                        WatchMsg::Stop => {
                                            stopped = true;
                                            break;
                                        }
                                        WatchMsg::Retry => retry = true,
                                        WatchMsg::FsEvent(k, ps) => {
                                            if registry.any_path_relevant(&ps) {
                                                batch.push((k, ps));
                                            }
                                        }
                                    }
                                }
                                if stopped {
                                    break;
                                }
                                let mut changed = registry.handle_events(
                                    &batch,
                                    &mut watcher,
                                    &reg_thread,
                                    &all_thread,
                                );
                                if retry {
                                    changed |= registry.retry_unwatched(
                                        &mut watcher,
                                        &reg_thread,
                                        &all_thread,
                                    );
                                }
                                if changed {
                                    flag.store(true, Ordering::Release);
                                    if let Some(w) = &waker {
                                        w();
                                    }
                                }
                            }
                        }
                    }
                })
                .ok()?;
            Some(Self {
                cmd_tx: tx,
                dirty,
                all_registered,
                registered_dirs,
            })
        }
    }

    /// True when every desired directory currently has a live recursive watch registered.
    pub fn all_registered(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            true
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.all_registered.load(Ordering::Acquire)
        }
    }

    /// Snapshot of desired directories that currently have a live recursive watch registered.
    pub fn registered_dirs(&self) -> Vec<PathBuf> {
        #[cfg(target_arch = "wasm32")]
        {
            Vec::new()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.registered_dirs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect()
        }
    }

    /// Requests an off-thread retry for any desired directory that does not yet have a live
    /// recursive watch registered.
    pub fn retry_unwatched(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.cmd_tx.send(WatchMsg::Retry).ok();
        }
    }

    /// Lock-free check for whether any watched package directory changed since the last `take_dirty`.
    pub fn has_dirty(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.dirty.load(Ordering::Acquire)
        }
    }

    /// Consumes and returns the dirty flag.
    pub fn take_dirty(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.dirty.swap(false, Ordering::AcqRel)
        }
    }
}