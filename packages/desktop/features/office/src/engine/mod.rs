//! Explicit state machine and process-global manager for the lazy-downloaded `opencode-office-engine`.
//!
//! Zero I/O, zero network, and zero threads run at desktop startup: nothing happens until a user
//! opens their first `.docx`, `.xlsx`, or `.pptx` file (or runs `--office-check`).

#[cfg(not(target_arch = "wasm32"))]
pub mod download;
pub mod installer;
#[cfg(not(target_arch = "wasm32"))]
mod process;
pub mod source;
#[cfg(not(target_arch = "wasm32"))]
mod trust;
#[cfg(not(target_arch = "wasm32"))]
mod unpack;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, PoisonError};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use office_protocol::{GpuLaneCapabilities, Request, Response};

pub use installer::{Distrust, Fault, Net, OFFICE_ENGINE_REVISION, Version};
#[cfg(not(target_arch = "wasm32"))]
pub use installer::{Installed, installed, set_home};

/// Availability state of the lazy-downloaded office engine.
///
/// Idle -> Downloading -> Verifying -> Starting -> Ready -> Failed(fault) -> retry()
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineStatus {
    Idle,
    Downloading { downloaded_bytes: u64, total_bytes: Option<u64> },
    Verifying,
    Starting,
    Ready,
    Failed(Fault),
}

pub(crate) enum EngineEvent {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Hello { gpu_lane: Option<GpuLaneCapabilities>, child_pid: Option<u32> },
    StatusChanged(EngineStatus),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Message(Box<Response>, Vec<u8>),
}

enum State {
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Working { status: EngineStatus, generation: u64 },
    #[cfg(not(target_arch = "wasm32"))]
    Ready { sidecar: process::Sidecar, generation: u64 },
    Failed { fault: Fault, generation: u64 },
}

struct Manager {
    state: Mutex<State>,
    generation: AtomicU64,
    events_tx: Mutex<Option<Sender<(u64, EngineEvent)>>>,
    events_rx: Mutex<Option<Receiver<(u64, EngineEvent)>>>,
}

static MANAGER: OnceLock<Manager> = OnceLock::new();

/// Wakes native callers parked in [`wait_for_activity`] when an engine event or CJK pack finishes.
#[cfg(not(target_arch = "wasm32"))]
static ACTIVITY: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn activity() -> &'static (Mutex<u64>, Condvar) {
    ACTIVITY.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

/// Advances the activity epoch under its mutex and wakes threads waiting in [`wait_for_activity`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn notify_activity() {
    let (lock, cv) = activity();
    let mut epoch = lock.lock().unwrap_or_else(PoisonError::into_inner);
    *epoch = epoch.wrapping_add(1);
    drop(epoch);
    cv.notify_all();
}

/// Returns the current activity epoch to capture before calling `registry::poll()`, ensuring an
/// event queued between polling and [`wait_for_activity`] cannot be missed.
#[cfg(not(target_arch = "wasm32"))]
pub fn activity_epoch() -> u64 {
    let (lock, _) = activity();
    *lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Blocks until [`notify_activity`] advances the epoch past `since_epoch` or `timeout` elapses,
/// returning the latest observed epoch.
#[cfg(not(target_arch = "wasm32"))]
pub fn wait_for_activity(since_epoch: u64, timeout: Duration) -> u64 {
    let (lock, cv) = activity();
    let mut epoch = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if *epoch != since_epoch || timeout.is_zero() {
        return *epoch;
    }
    let deadline = rune::time::now().checked_add(timeout);
    loop {
        let Some(limit) = deadline else {
            epoch = cv.wait(epoch).unwrap_or_else(PoisonError::into_inner);
            if *epoch != since_epoch {
                return *epoch;
            }
            continue;
        };
        let remaining = limit.saturating_duration_since(rune::time::now());
        if remaining.is_zero() {
            return *epoch;
        }
        epoch = cv.wait_timeout(epoch, remaining).unwrap_or_else(PoisonError::into_inner).0;
        if *epoch != since_epoch {
            return *epoch;
        }
    }
}

fn manager() -> &'static Manager {
    MANAGER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        Manager {
            state: Mutex::new(State::Idle),
            generation: AtomicU64::new(0),
            events_tx: Mutex::new(Some(tx)),
            events_rx: Mutex::new(Some(rx)),
        }
    })
}

fn emit(generation: u64, ev: EngineEvent) {
    let m = manager();
    if m.generation.load(Ordering::Acquire) != generation {
        return;
    }
    let tx = m.events_tx.lock().ok().and_then(|guard| guard.clone());
    if let Some(tx) = tx {
        tx.send((generation, ev)).ok();
    }
    #[cfg(not(target_arch = "wasm32"))]
    notify_activity();
    crate::registry::redraw();
}

/// Current engine status for UI rendering.
pub fn status() -> EngineStatus {
    let guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
    match &*guard {
        State::Idle => EngineStatus::Idle,
        #[cfg(not(target_arch = "wasm32"))]
        State::Working { status, .. } => status.clone(),
        #[cfg(not(target_arch = "wasm32"))]
        State::Ready { .. } => EngineStatus::Ready,
        State::Failed { fault, .. } => EngineStatus::Failed(fault.clone()),
    }
}

/// Whether the engine is already installed on disk (or configured via dev override) without
/// starting any download.
pub fn is_installed() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        installer::installed().is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// Ensures the office engine is downloaded (if needed) and running. Safe to call repeatedly.
pub fn ensure_started() {
    let mut guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(&*guard, State::Idle) {
        return;
    }
    start_transition(&mut guard);
}

/// Retries downloading or starting the engine after a failure.
pub fn retry() {
    let mut guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(&*guard, State::Idle | State::Failed { .. }) {
        return;
    }
    start_transition(&mut guard);
}

/// Recycles a running sidecar process (for example, once the optional CJK font pack finishes
/// downloading) so subsequent opens run in a fresh engine process with clean font state.
/// Returns `true` when a restart was initiated.
pub(crate) fn restart() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(&*guard, State::Ready { .. }) {
            return false;
        }
        let next_gen = next_generation(&guard);
        let previous = std::mem::replace(
            &mut *guard,
            State::Working { status: EngineStatus::Starting, generation: next_gen },
        );
        let old_sidecar = match previous {
            State::Ready { sidecar, .. } => Some(sidecar),
            _ => None,
        };
        manager().generation.store(next_gen, Ordering::Release);
        drop(guard);
        let _ = crate::gpu_lane::on_engine_stopped();
        match std::thread::Builder::new()
            .name("office-engine-boot".into())
            .spawn(move || boot_worker(next_gen, old_sidecar))
        {
            Ok(_) => {
                emit(next_gen, EngineEvent::StatusChanged(EngineStatus::Starting));
                true
            }
            Err(e) => {
                let fault = Fault::Launch(format!("could not spawn boot thread: {e}"));
                fail_boot(next_gen, fault);
                false
            }
        }
    }
}

fn next_generation(state: &State) -> u64 {
    let base = match state {
        State::Idle => 0,
        #[cfg(not(target_arch = "wasm32"))]
        State::Working { generation, .. } | State::Ready { generation, .. } => *generation,
        State::Failed { generation, .. } => *generation,
    };
    let prev = manager().generation.load(Ordering::Acquire);
    base.max(prev).saturating_add(1)
}

fn start_transition(guard: &mut State) {
    let next_gen = next_generation(guard);
    manager().generation.store(next_gen, Ordering::Release);

    #[cfg(target_arch = "wasm32")]
    {
        *guard = State::Failed { fault: Fault::NotPublished, generation: next_gen };
        emit(next_gen, EngineEvent::StatusChanged(EngineStatus::Failed(Fault::NotPublished)));
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let initial = if installer::installed().is_some() {
            EngineStatus::Starting
        } else {
            EngineStatus::Downloading { downloaded_bytes: 0, total_bytes: None }
        };
        match std::thread::Builder::new()
            .name("office-engine-boot".into())
            .spawn(move || boot_worker(next_gen, None))
        {
            Ok(_) => {
                *guard = State::Working { status: initial.clone(), generation: next_gen };
                emit(next_gen, EngineEvent::StatusChanged(initial));
            }
            Err(e) => {
                let fault = Fault::Launch(format!("could not spawn boot thread: {e}"));
                *guard = State::Failed { fault: fault.clone(), generation: next_gen };
                emit(next_gen, EngineEvent::StatusChanged(EngineStatus::Failed(fault)));
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn boot_worker(generation: u64, previous: Option<process::Sidecar>) {
    if let Some(old) = previous {
        old.shutdown();
    }
    if manager().generation.load(Ordering::Acquire) != generation {
        return;
    }

    let installed = match installer::installed() {
        Some(found) => found,
        None => {
            let release = match source::latest() {
                Ok(rel) => rel,
                Err(fault) => return fail_boot(generation, fault),
            };
            let result = unpack::install(
                &release,
                |downloaded_bytes, total_bytes| {
                    set_working(generation, EngineStatus::Downloading { downloaded_bytes, total_bytes });
                },
                || set_working(generation, EngineStatus::Verifying),
            );
            match result {
                Ok(found) => found,
                Err(fault) => return fail_boot(generation, fault),
            }
        }
    };

    set_working(generation, EngineStatus::Starting);
    let (sidecar_tx, sidecar_rx) = mpsc::channel();
    let sidecar = match process::Sidecar::spawn(&installed.bin, sidecar_tx) {
        Ok(s) => s,
        Err(fault) => return fail_boot(generation, fault),
    };

    let gpu_lane = sidecar.gpu_lane_caps().cloned();
    let child_pid = Some(sidecar.pid());
    let still_current = {
        let mut guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
        let ok = matches!(&*guard, State::Working { generation: cur, .. } if *cur == generation);
        if ok {
            *guard = State::Ready { sidecar, generation };
            true
        } else {
            drop(guard);
            sidecar.shutdown();
            false
        }
    };
    if !still_current {
        return;
    }
    // Emit Hello BEFORE Ready so opt-in ConfigureGpuLane goes out ahead of queued Request::Open.
    emit(generation, EngineEvent::Hello { gpu_lane, child_pid });
    emit(generation, EngineEvent::StatusChanged(EngineStatus::Ready));

    for ev in sidecar_rx {
        match ev {
            process::SidecarEvent::Message(resp, payload) => {
                if manager().generation.load(Ordering::Acquire) != generation {
                    break;
                }
                emit(generation, EngineEvent::Message(resp, payload));
            }
            process::SidecarEvent::Exited { stderr } => {
                let fault = Fault::Stopped { stderr };
                let mut guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(&*guard, State::Ready { generation: cur, .. } if *cur == generation) {
                    *guard = State::Failed { fault: fault.clone(), generation };
                    drop(guard);
                    emit(generation, EngineEvent::StatusChanged(EngineStatus::Failed(fault)));
                }
                break;
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn set_working(generation: u64, status: EngineStatus) {
    let mut guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
    if let State::Working { status: cur, generation: g } = &mut *guard
        && *g == generation
    {
        *cur = status.clone();
        drop(guard);
        emit(generation, EngineEvent::StatusChanged(status));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn fail_boot(generation: u64, fault: Fault) {
    let mut guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(&*guard, State::Working { generation: cur, .. } if *cur == generation) {
        *guard = State::Failed { fault: fault.clone(), generation };
        drop(guard);
        emit(generation, EngineEvent::StatusChanged(EngineStatus::Failed(fault)));
    }
}

/// Sends a request to the running sidecar. Returns false when the engine is not Ready.
pub(crate) fn send(req: Request, payload: Option<Arc<[u8]>>) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (req, payload);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            State::Ready { sidecar, .. } => sidecar.send(req, payload),
            _ => false,
        }
    }
}

/// Drains all pending engine events for the active generation (called from registry::poll).
pub(crate) fn drain_events() -> Vec<EngineEvent> {
    let mut out = Vec::new();
    let mut discarded = Vec::new();
    let m = manager();
    let cur = m.generation.load(Ordering::Acquire);
    {
        let lock = m.events_rx.lock();
        if let Ok(guard) = lock
            && let Some(rx) = guard.as_ref()
        {
            while let Ok((ev_gen, ev)) = rx.try_recv() {
                if ev_gen == cur {
                    out.push(ev);
                } else {
                    discarded.push(ev);
                }
            }
        }
    }
    drop(discarded);
    out
}

/// Stops the running sidecar cleanly when the desktop app quits. Releases the manager lock
/// before shutting down the child process so reader threads can never deadlock.
pub fn quit() {
    let _ = crate::gpu_lane::on_engine_stopped();
    let previous = {
        let mut guard = manager().state.lock().unwrap_or_else(|e| e.into_inner());
        let next_gen = next_generation(&guard);
        manager().generation.store(next_gen, Ordering::Release);
        std::mem::replace(&mut *guard, State::Idle)
    };
    #[cfg(not(target_arch = "wasm32"))]
    if let State::Ready { sidecar, .. } = previous {
        sidecar.shutdown();
    }
    #[cfg(target_arch = "wasm32")]
    let _ = previous;
}

/// Blocking check for opencode-desktop --office-check: if an engine is already installed, spawns
/// it and verifies the protocol handshake; otherwise reports whether lazy download is configured.
pub fn check_ready() -> Result<String, String> {
    #[cfg(target_arch = "wasm32")]
    {
        Err("Office engine is not supported on wasm32".to_owned())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(found) = installer::installed() {
            let (tx, _rx) = mpsc::channel();
            let sidecar = process::Sidecar::spawn(&found.bin, tx).map_err(|f| f.to_string())?;
            sidecar.shutdown();
            Ok(format!("installed sidecar verified ({})", found.bin.display()))
        } else if source::configured() {
            Ok(format!("lazy engine configured ({})", source::source_url()))
        } else {
            Ok("lazy engine not installed (no published source pinned in this build)".to_owned())
        }
    }
}
