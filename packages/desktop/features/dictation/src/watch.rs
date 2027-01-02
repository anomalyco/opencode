//! Hex backend selection and lazy presence watcher thread.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use hex_client::Presence;
use rune::Waker;

use crate::DictationHost;

type WakeList = Arc<Mutex<Vec<(u64, Waker)>>>;

/// Keeps a window's waker registered until its `Dictation` state is replaced or dropped.
pub(crate) struct WatchGuard {
    registration: Option<(u64, WakeList)>,
}

impl WatchGuard {
    fn inert() -> Self {
        Self { registration: None }
    }
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        let Some((id, wakes)) = self.registration.take() else { return };
        let removed = {
            let mut list = wakes.lock().unwrap_or_else(|e| e.into_inner());
            let removed = list.iter().position(|(token, _)| *token == id).map(|pos| list.swap_remove(pos));
            if list.is_empty() {
                list.shrink_to(0);
            }
            removed
        };
        drop(removed);
    }
}

pub(crate) enum Backend {
    /// In-process: ready after `Dictation::prepare`, words `FAKE_TRANSCRIBE` after the stop.
    Fake,
    /// The real Hex: its data folder (where Windows' Hex is installed) and whether `SEER_HEX` or
    /// `HEX_APPLICATION_SUPPORT_DIR` forces eager watching. Endpoint files are resolved via
    /// `hex_client::discovery` so BloodHex's `~/.blood-hex/local-api.json` fallback is picked up.
    Hex { support: PathBuf, force_watch: bool },
}

impl Backend {
    /// Last observed Hex presence without probing the filesystem or spawning the watcher.
    pub(crate) fn presence(&self) -> Option<Presence> {
        match self {
            Backend::Fake => Some(Presence::Running),
            Backend::Hex { .. } => WATCH.with(|cell| {
                let hub = cell.borrow();
                match &hub.state {
                    WatchState::Unprobed => None,
                    WatchState::Deferred(_) => Some(Presence::Missing),
                    WatchState::Running(watch) => watch.presence(),
                }
            }),
        }
    }

    /// Registers a window's waker for presence changes, starting the watcher thread when Hex is
    /// already installed (or its data folder / an env override is present) and deferring with zero
    /// threads otherwise.
    pub(crate) fn join(&self, wake: &Waker) -> WatchGuard {
        match self {
            Backend::Fake => WatchGuard::inert(),
            Backend::Hex { support, force_watch } => {
                let (guard, replaced) = WATCH.with(|cell| {
                    let hub = &mut *cell.borrow_mut();
                    let id = hub.next_id();
                    match &hub.state {
                        WatchState::Unprobed => {
                            // Insert before spawning so the thread's first look cannot miss this window.
                            let wakes = Arc::new(Mutex::new(vec![(id, wake.clone())]));
                            hub.state = if should_watch(support, *force_watch) {
                                WatchState::Running(Watch::spawn(support.clone(), wakes.clone(), None))
                            } else {
                                WatchState::Deferred(wakes.clone())
                            };
                            (WatchGuard { registration: Some((id, wakes)) }, None)
                        }
                        WatchState::Deferred(wakes) => (
                            WatchGuard { registration: Some((id, wakes.clone())) },
                            upsert_wake(wakes, id, wake),
                        ),
                        WatchState::Running(watch) => (
                            WatchGuard { registration: Some((id, watch.wakes.clone())) },
                            upsert_wake(&watch.wakes, id, wake),
                        ),
                    }
                });
                drop(replaced);
                guard
            }
        }
    }

    /// Re-checks the install gate while deferred, transitioning into the background watcher once
    /// Hex appears and waking sibling windows if Hex is already installed/running on this platform.
    pub(crate) fn reprobe(&self) -> Option<Presence> {
        match self {
            Backend::Fake => Some(Presence::Running),
            Backend::Hex { support, force_watch } => {
                let (presence, notify) = WATCH.with(|cell| {
                    let hub = &mut *cell.borrow_mut();
                    match &hub.state {
                        WatchState::Unprobed => (None, None),
                        WatchState::Running(watch) => (watch.presence(), None),
                        WatchState::Deferred(wakes) => {
                            if !should_watch(support, *force_watch) {
                                return (Some(Presence::Missing), None);
                            }
                            let wakes = wakes.clone();
                            let initial = hex_client::presence(&hex_client::discovery(support), support);
                            hub.state = WatchState::Running(Watch::spawn(support.clone(), wakes.clone(), Some(initial)));
                            let notify = (initial != Presence::Missing).then_some(wakes);
                            (Some(initial), notify)
                        }
                    }
                });
                if let Some(wakes) = notify {
                    wake_all(&wakes);
                }
                presence
            }
        }
    }
}

fn should_watch(support: &Path, force_watch: bool) -> bool {
    force_watch
        || hex_client::discovery_candidates(support)
            .iter()
            .any(|file| file.parent().is_some_and(|dir| !dir.as_os_str().is_empty() && dir.is_dir()))
        || hex_client::installed()
}

fn upsert_wake(wakes: &WakeList, id: u64, wake: &Waker) -> Option<Waker> {
    let mut list = wakes.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, slot)) = list.iter_mut().find(|(token, _)| *token == id) {
        return Some(std::mem::replace(slot, wake.clone()));
    }
    list.push((id, wake.clone()));
    None
}

fn wake_all(wakes: &WakeList) {
    let snapshot: Vec<Waker> = {
        let list = wakes.lock().unwrap_or_else(|e| e.into_inner());
        list.iter().map(|(_, wake)| wake.clone()).collect()
    };
    for wake in snapshot {
        wake();
    }
}

fn encode_presence(presence: Presence) -> u8 {
    match presence {
        Presence::Missing => 1,
        Presence::Stopped => 2,
        Presence::Running => 3,
    }
}

fn arg(name: &str) -> Option<String> {
    let a = rune::extra_args();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1).cloned())
}

pub(crate) fn detect(host: &dyn DictationHost) -> Backend {
    let headless = host.is_headless() || arg("--scene").is_some() || arg("--fixture").is_some();
    let seer_hex = std::env::var_os("SEER_HEX").is_some();
    if !seer_hex && headless {
        return Backend::Fake;
    }
    let support = host.hex_support_dir().unwrap_or_default();
    let force_watch = seer_hex || std::env::var_os("HEX_APPLICATION_SUPPORT_DIR").is_some();
    Backend::Hex { support, force_watch }
}

struct WatchHub {
    next: u64,
    state: WatchState,
}

impl WatchHub {
    const fn new() -> Self {
        Self { next: 1, state: WatchState::Unprobed }
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        id
    }
}

enum WatchState {
    /// No window toolbar has joined yet.
    Unprobed,
    /// Hex was absent when checked; wakers remain registered with zero watcher threads.
    Deferred(WakeList),
    /// The background presence watcher thread is running.
    Running(Watch),
}

thread_local! {
    /// One watcher state per UI thread, shared by its windows.
    static WATCH: RefCell<WatchHub> = const { RefCell::new(WatchHub::new()) };
}

/// Where Hex is, kept by a thread that looks once and then again only when Hex's
/// folder (or, until Hex makes it, the folder above it) changes. Once started, the thread keeps the
/// watcher, and both last as long as the process.
struct Watch {
    /// `Presence` as 1 + its index; 0 until the thread's first look.
    seen: Arc<AtomicU8>,
    /// The windows to wake when it changes, keyed by `WatchGuard` token.
    wakes: WakeList,
}

impl Watch {
    fn spawn(support: PathBuf, wakes: WakeList, initial: Option<Presence>) -> Watch {
        use notify::Watcher as _;
        let seen = Arc::new(AtomicU8::new(initial.map_or(0, encode_presence)));
        let woken = wakes.clone();
        let (changed, changes) = mpsc::channel::<()>();
        let slot = seen.clone();
        drop(std::thread::Builder::new().name("hex-presence".to_owned()).spawn(move || {
            let mut watcher = notify::recommended_watcher(move |_: notify::Result<notify::Event>| {
                changed.send(()).ok();
            })
            .ok();
            let dirs: Vec<PathBuf> = hex_client::discovery_candidates(&support)
                .into_iter()
                .filter_map(|f| f.parent().map(PathBuf::from))
                .collect();
            let mut watching: Vec<PathBuf> = Vec::new();
            loop {
                // Each candidate folder once it exists, else its nearest existing ancestor.
                let mut targets: Vec<PathBuf> = Vec::with_capacity(dirs.len());
                for dir in &dirs {
                    if let Some(found) = dir.ancestors().find(|d| !d.as_os_str().is_empty() && d.is_dir()) {
                        let owned = found.to_owned();
                        if !targets.contains(&owned) {
                            targets.push(owned);
                        }
                    }
                }
                if targets != watching
                    && let Some(w) = watcher.as_mut()
                {
                    for old in watching.iter().filter(|old| !targets.contains(old)) {
                        drop(w.unwatch(old));
                    }
                    for to in targets.iter().filter(|to| !watching.contains(to)) {
                        drop(w.watch(to, notify::RecursiveMode::NonRecursive));
                    }
                    watching = targets;
                }
                let now = encode_presence(hex_client::presence(&hex_client::discovery(&support), &support));
                if slot.swap(now, Ordering::AcqRel) != now {
                    wake_all(&woken);
                }
                if changes.recv().is_err() {
                    return;
                }
                // One save is several events: look once the folder is quiet.
                while changes.recv_timeout(std::time::Duration::from_millis(50)).is_ok() {}
            }
        }));
        Watch { seen, wakes }
    }

    fn presence(&self) -> Option<Presence> {
        match self.seen.load(Ordering::Acquire) {
            1 => Some(Presence::Missing),
            2 => Some(Presence::Stopped),
            3 => Some(Presence::Running),
            _ => None,
        }
    }
}
