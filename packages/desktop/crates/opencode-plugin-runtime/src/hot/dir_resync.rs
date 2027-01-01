//! Resync-only recursive watcher over discovered package plugin directories.
//!
//! Driven by an explicit, pure state machine in [`machine`] (`step(&mut WatcherState,
//! WatcherEvent) -> Vec<WatcherEffect>`): all filesystem probing, `notify` watcher creation and
//! watch/unwatch calls, registration status publication, and bounded-backoff retry timers run on
//! the dedicated worker thread, never on the UI poll thread.

#![forbid(unsafe_code)]

use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
mod machine;
#[cfg(not(target_arch = "wasm32"))]
mod table;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use notify::{RecursiveMode, Watcher as _};
    use rune::time::Instant;

    use super::machine::{WatcherEffect, WatcherEvent, WatcherState, step};
    use super::table::{
        DirIdentity, DirProbe, ParentProbe, ParentWatchResult, RegistrationStatus, WatchResult,
    };

    const DEBOUNCE_MS: u64 = 40;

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

    fn nearest_existing_ancestor(dir: &Path) -> Option<(PathBuf, DirIdentity)> {
        let mut cur = dir.parent();
        while let Some(anc) = cur {
            if let Some(id) = dir_identity(anc) {
                return Some((anc.to_path_buf(), id));
            }
            cur = anc.parent();
        }
        None
    }

    fn probe_dir(dir: &Path) -> DirProbe {
        let (parent, parent_identity) = match nearest_existing_ancestor(dir) {
            Some((path, id)) => (Some(path), Some(id)),
            None => (None, None),
        };
        DirProbe {
            dir: dir.to_path_buf(),
            identity: dir_identity(dir),
            parent,
            parent_identity,
        }
    }

    pub(super) enum WatchMsg {
        FsEvent(notify::EventKind, Vec<PathBuf>),
        Retry,
        Stop,
    }

    struct WorkerIo {
        watcher: Option<notify::RecommendedWatcher>,
        fs_tx: Sender<WatchMsg>,
        dirty: Arc<AtomicBool>,
        all_registered: Arc<AtomicBool>,
        status: Arc<Mutex<RegistrationStatus>>,
        waker: Option<rune::Waker>,
        retry_deadline: Option<Instant>,
    }

    impl WorkerIo {
        fn new(
            fs_tx: Sender<WatchMsg>,
            dirty: Arc<AtomicBool>,
            all_registered: Arc<AtomicBool>,
            status: Arc<Mutex<RegistrationStatus>>,
            waker: Option<rune::Waker>,
        ) -> Self {
            Self {
                watcher: None,
                fs_tx,
                dirty,
                all_registered,
                status,
                waker,
                retry_deadline: None,
            }
        }

        fn ensure_watcher(&mut self) -> Option<&mut notify::RecommendedWatcher> {
            if self.watcher.is_none() {
                let fs_tx = self.fs_tx.clone();
                self.watcher =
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
                    .ok();
            }
            self.watcher.as_mut()
        }

        fn apply_direct_watches(
            &mut self,
            unwatch: Vec<PathBuf>,
            watch: Vec<PathBuf>,
        ) -> (Vec<PathBuf>, Vec<WatchResult>) {
            if let Some(w) = self.watcher.as_mut() {
                for p in &unwatch {
                    w.unwatch(p).ok();
                }
            }
            let results = if let Some(w) = self.ensure_watcher() {
                watch
                    .into_iter()
                    .map(|path| WatchResult {
                        ok: w.watch(&path, RecursiveMode::Recursive).is_ok(),
                        path,
                    })
                    .collect()
            } else {
                watch.into_iter().map(|path| WatchResult { path, ok: false }).collect()
            };
            (unwatch, results)
        }

        fn apply_parent_watches(
            &mut self,
            unwatch: Vec<PathBuf>,
            watch: Vec<PathBuf>,
        ) -> (Vec<PathBuf>, Vec<ParentWatchResult>) {
            if let Some(w) = self.watcher.as_mut() {
                for p in &unwatch {
                    w.unwatch(p).ok();
                }
            }
            let results = if let Some(w) = self.ensure_watcher() {
                watch
                    .into_iter()
                    .map(|path| {
                        let pre_id = dir_identity(&path);
                        let ok = w.watch(&path, RecursiveMode::NonRecursive).is_ok();
                        let identity = if ok {
                            let post_id = dir_identity(&path);
                            if pre_id.is_some() && pre_id == post_id { post_id } else { None }
                        } else {
                            None
                        };
                        ParentWatchResult { path, ok, identity }
                    })
                    .collect()
            } else {
                watch
                    .into_iter()
                    .map(|path| ParentWatchResult { path, ok: false, identity: None })
                    .collect()
            };
            (unwatch, results)
        }

        fn execute(&mut self, effect: WatcherEffect) -> Option<WatcherEvent> {
            match effect {
                WatcherEffect::ProbeDirs { dirs, parents } => Some(WatcherEvent::DirsProbed {
                    dirs: dirs.iter().map(|d| probe_dir(d)).collect(),
                    parents: parents
                        .into_iter()
                        .map(|path| ParentProbe { identity: dir_identity(&path), path })
                        .collect(),
                }),
                WatcherEffect::ApplyDirectWatches { unwatch, watch } => {
                    let (unwatched, results) = self.apply_direct_watches(unwatch, watch);
                    Some(WatcherEvent::DirectWatchesApplied { unwatched, results })
                }
                WatcherEffect::ApplyParentWatches { unwatch, watch } => {
                    let (unwatched, results) = self.apply_parent_watches(unwatch, watch);
                    Some(WatcherEvent::ParentWatchesApplied { unwatched, results })
                }
                WatcherEffect::PublishStatus(next) => {
                    let all_registered = next.all_registered;
                    *self.status.lock().unwrap_or_else(|e| e.into_inner()) = next;
                    self.all_registered.store(all_registered, Ordering::Release);
                    None
                }
                WatcherEffect::ScheduleRetry { delay_ms } => {
                    self.retry_deadline = Some(Instant::now() + Duration::from_millis(delay_ms));
                    None
                }
                WatcherEffect::CancelRetryTimer => {
                    self.retry_deadline = None;
                    None
                }
                WatcherEffect::NotifyDirty => {
                    self.dirty.store(true, Ordering::Release);
                    if let Some(w) = &self.waker {
                        w();
                    }
                    None
                }
            }
        }
    }

    fn drive(state: &mut WatcherState, initial: WatcherEvent, io: &mut WorkerIo) {
        let mut queue = VecDeque::new();
        queue.push_back(initial);
        while let Some(event) = queue.pop_front() {
            for effect in step(state, event) {
                if let Some(follow_up) = io.execute(effect) {
                    queue.push_back(follow_up);
                }
            }
        }
    }

    pub(super) struct WorkerHandle {
        pub(super) cmd_tx: Sender<WatchMsg>,
        pub(super) dirty: Arc<AtomicBool>,
        pub(super) all_registered: Arc<AtomicBool>,
        pub(super) status: Arc<Mutex<RegistrationStatus>>,
    }

    pub(super) fn spawn_worker(
        desired: Vec<PathBuf>,
        waker: Option<rune::Waker>,
    ) -> Option<WorkerHandle> {
        let dirty = Arc::new(AtomicBool::new(false));
        let all_registered = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(RegistrationStatus::default()));
        let (tx, rx) = channel::<WatchMsg>();
        let (fs_tx, flag, reg_thread, status_thread) =
            (tx.clone(), dirty.clone(), all_registered.clone(), status.clone());
        std::thread::Builder::new()
            .name("pkg-dir-watch".to_owned())
            .spawn(move || run_worker(desired, rx, fs_tx, flag, reg_thread, status_thread, waker))
            .ok()?;
        Some(WorkerHandle { cmd_tx: tx, dirty, all_registered, status })
    }

    fn run_worker(
        desired: Vec<PathBuf>,
        rx: Receiver<WatchMsg>,
        fs_tx: Sender<WatchMsg>,
        dirty: Arc<AtomicBool>,
        all_registered: Arc<AtomicBool>,
        status: Arc<Mutex<RegistrationStatus>>,
        waker: Option<rune::Waker>,
    ) {
        let mut state = WatcherState::Starting;
        let mut io = WorkerIo::new(fs_tx, dirty, all_registered, status, waker);
        drive(&mut state, WatcherEvent::Start { desired }, &mut io);

        while !matches!(state, WatcherState::Stopped) {
            let msg = match io.retry_deadline {
                None => match rx.recv() {
                    Ok(msg) => msg,
                    Err(_) => {
                        drive(&mut state, WatcherEvent::Stop, &mut io);
                        break;
                    }
                },
                Some(deadline) => {
                    let wait = deadline.saturating_duration_since(Instant::now());
                    if wait.is_zero() {
                        io.retry_deadline = None;
                        drive(&mut state, WatcherEvent::RetryTimerFired, &mut io);
                        continue;
                    }
                    match rx.recv_timeout(wait) {
                        Ok(msg) => msg,
                        Err(RecvTimeoutError::Timeout) => {
                            io.retry_deadline = None;
                            drive(&mut state, WatcherEvent::RetryTimerFired, &mut io);
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            drive(&mut state, WatcherEvent::Stop, &mut io);
                            break;
                        }
                    }
                }
            };
            match msg {
                WatchMsg::Stop => {
                    drive(&mut state, WatcherEvent::Stop, &mut io);
                    break;
                }
                WatchMsg::Retry => drive(&mut state, WatcherEvent::RetryRequested, &mut io),
                WatchMsg::FsEvent(kind, paths) => {
                    if !state.any_path_relevant(&paths) {
                        continue;
                    }
                    let mut batch = vec![(kind, paths)];
                    let (mut stopped, mut saw_retry) = (false, false);
                    let debounce_end = Instant::now() + Duration::from_millis(DEBOUNCE_MS);
                    loop {
                        let rem = debounce_end.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        match rx.recv_timeout(rem) {
                            Ok(WatchMsg::Stop) | Err(RecvTimeoutError::Disconnected) => {
                                stopped = true;
                                break;
                            }
                            Ok(WatchMsg::Retry) => saw_retry = true,
                            Ok(WatchMsg::FsEvent(k, ps)) if state.any_path_relevant(&ps) => {
                                batch.push((k, ps));
                            }
                            Ok(WatchMsg::FsEvent(..)) => {}
                            Err(RecvTimeoutError::Timeout) => break,
                        }
                    }
                    if stopped {
                        drive(&mut state, WatcherEvent::Stop, &mut io);
                        break;
                    }
                    drive(&mut state, WatcherEvent::FsEventBatch(batch), &mut io);
                    if saw_retry {
                        drive(&mut state, WatcherEvent::RetryRequested, &mut io);
                    }
                }
            }
        }
    }
}

/// Resync-only recursive watcher over discovered package plugin directories (including folders
/// whose previous read failed, were missing, or were atomically replaced). All probing, watch
/// registration, and bounded-backoff retries execute off the UI thread.
pub struct DirResyncWatcher {
    #[cfg(not(target_arch = "wasm32"))]
    cmd_tx: std::sync::mpsc::Sender<native::WatchMsg>,
    #[cfg(not(target_arch = "wasm32"))]
    dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    all_registered: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    status: std::sync::Arc<std::sync::Mutex<table::RegistrationStatus>>,
    #[cfg(target_arch = "wasm32")]
    _private: (),
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DirResyncWatcher {
    fn drop(&mut self) {
        self.cmd_tx.send(native::WatchMsg::Stop).ok();
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl DirResyncWatcher {
    /// Spawns the off-thread watcher for `dirs` without probing or registering watches on the
    /// calling thread.
    pub fn spawn(dirs: Vec<PathBuf>, waker: Option<rune::Waker>) -> Option<Self> {
        if dirs.is_empty() {
            return None;
        }
        let handle = native::spawn_worker(dirs, waker)?;
        Some(Self {
            cmd_tx: handle.cmd_tx,
            dirty: handle.dirty,
            all_registered: handle.all_registered,
            status: handle.status,
        })
    }

    /// Lock-free check for whether the watcher has settled with all required watches live (direct
    /// recursive watches for existing directories and parent/fallback non-recursive watches).
    pub fn all_registered(&self) -> bool {
        self.all_registered.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Snapshot of desired directories that currently have a live direct recursive watch.
    pub fn registered_dirs(&self) -> Vec<PathBuf> {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registered_dirs
            .iter()
            .cloned()
            .collect()
    }

    /// Requests an off-thread retry for any desired directory with incomplete watch coverage.
    pub fn retry_unwatched(&self) {
        self.cmd_tx.send(native::WatchMsg::Retry).ok();
    }

    /// Lock-free check for whether any watched package directory changed since the last `take_dirty`.
    pub fn has_dirty(&self) -> bool {
        self.dirty.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Consumes and returns the dirty flag.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, std::sync::atomic::Ordering::AcqRel)
    }
}

#[cfg(target_arch = "wasm32")]
impl DirResyncWatcher {
    pub fn spawn(_dirs: Vec<PathBuf>, _waker: Option<rune::Waker>) -> Option<Self> {
        None
    }

    pub fn all_registered(&self) -> bool {
        true
    }

    pub fn registered_dirs(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn retry_unwatched(&self) {}

    pub fn has_dirty(&self) -> bool {
        false
    }

    pub fn take_dirty(&self) -> bool {
        false
    }
}
