//! Single bounded off-UI worker for reading, decoding, and indexing untrusted `.runecap` v1 files.
//!
//! - Spawns zero threads at startup or while idle, and at most one `"runecap-viewer"` thread per
//!   window at any time (a burst of drops replaces the queued slot instead of running parallel
//!   16 MiB decoders).
//! - Rejects non-regular files (directories, FIFOs, devices) before reading and enforces a hard
//!   `MAX_DECODE_BYTES + 1` (`16 MiB + 1`) `Read::take` ceiling.
//! - Runs `CaptureViewer::from_bytes` (decode + checkpoint indexing + initial frame reconstruction)
//!   completely off the UI thread and discards superseded results before sending.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use rune::Waker;
use rune::rewind::capture::MAX_DECODE_BYTES;

use super::machine::{LoadError, LoadOutcome, LoadSource, decode_bytes};

struct WorkerJob {
    seq: u64,
    source: LoadSource,
    source_label: String,
    tx: Sender<LoadOutcome>,
    waker: Option<Waker>,
}

#[derive(Default)]
struct WorkerState {
    running: bool,
    pending: Option<WorkerJob>,
}

#[derive(Default)]
struct WorkerShared {
    latest_seq: AtomicU64,
    state: Mutex<WorkerState>,
}

/// Single-active-thread latest-request worker owned by a window's [`super::CaptureViewerSlot`].
#[derive(Default)]
pub(super) struct CaptureWorker {
    shared: Arc<WorkerShared>,
}

impl CaptureWorker {
    /// Fences any in-flight or queued load older than `min_seq` and drops superseded queued jobs.
    pub(super) fn cancel(&self, min_seq: u64) {
        self.shared.latest_seq.fetch_max(min_seq, Ordering::AcqRel);
        let mut guard = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.pending.as_ref().is_some_and(|job| job.seq < min_seq) {
            guard.pending = None;
        }
    }

    /// Enqueues the latest capture load request; starts at most one `"runecap-viewer"` thread.
    pub(super) fn enqueue(
        &self,
        seq: u64,
        source: LoadSource,
        source_label: String,
        waker: Option<Waker>,
    ) -> Result<Receiver<LoadOutcome>, String> {
        self.shared.latest_seq.fetch_max(seq, Ordering::AcqRel);
        let (tx, rx) = mpsc::channel();
        let need_spawn = {
            let mut guard = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.pending = Some(WorkerJob {
                seq,
                source,
                source_label,
                tx,
                waker,
            });
            if guard.running {
                false
            } else {
                guard.running = true;
                true
            }
        };
        if need_spawn {
            let shared = Arc::clone(&self.shared);
            if let Err(err) = std::thread::Builder::new()
                .name("runecap-viewer".into())
                .spawn(move || {
                    worker_loop(shared);
                })
            {
                let mut guard = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.running = false;
                guard.pending = None;
                return Err(err.to_string());
            }
        }
        Ok(rx)
    }
}

/// Invokes `waker()` on drop (including panic unwind) AFTER `tx` closes so an idle window wakes
/// promptly whether the load succeeded, failed, or unwound.
struct WakeOnDrop(Option<Waker>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        if let Some(waker) = self.0.take() {
            waker();
        }
    }
}

/// Ensures `running` resets to `false` on panic unwind and wakes any job left queued behind it.
/// Disarmed under the state mutex on normal exit so a retiring thread never clobbers a newly
/// spawned worker's `running` flag or steals its queued job.
struct WorkerGuard {
    shared: Arc<WorkerShared>,
    armed: bool,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let stranded = {
            let mut guard = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.running = false;
            guard.pending.take()
        };
        if let Some(job) = stranded {
            drop(job.tx);
            if let Some(waker) = job.waker {
                waker();
            }
        }
    }
}

fn worker_loop(shared: Arc<WorkerShared>) {
    let mut worker_guard = WorkerGuard {
        shared: Arc::clone(&shared),
        armed: true,
    };
    loop {
        let job = {
            let mut guard = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            match guard.pending.take() {
                Some(job) => job,
                None => {
                    guard.running = false;
                    worker_guard.armed = false;
                    return;
                }
            }
        };
        // Declared first so LIFO drop invokes `waker()` AFTER `job.tx` closes, including on unwind.
        let _wake = WakeOnDrop(job.waker);
        let outcome_tx = job.tx;
        if shared.latest_seq.load(Ordering::Acquire) != job.seq {
            drop(outcome_tx);
            continue;
        }
        let result = match job.source {
            LoadSource::Path(path) => {
                read_bounded_file(&path).and_then(|bytes| decode_bytes(bytes, &job.source_label))
            }
            LoadSource::Bytes(bytes) => decode_bytes(bytes, &job.source_label),
        };
        if shared.latest_seq.load(Ordering::Acquire) != job.seq {
            // Drawer was closed or superseded while decoding: drop the decoded viewer off-UI.
            drop(result);
            drop(outcome_tx);
            continue;
        }
        drop(outcome_tx.send(LoadOutcome {
            seq: job.seq,
            source_label: job.source_label,
            result,
        }));
        drop(outcome_tx);
    }
}

/// Opens a regular local file and reads at most `MAX_DECODE_BYTES + 1` bytes so oversized or
/// special files never stall the worker or exhaust memory.
fn read_bounded_file(path: &Path) -> Result<Vec<u8>, LoadError> {
    let meta = std::fs::metadata(path).map_err(|err| io_error("read", path, &err))?;
    if !meta.is_file() {
        return Err(LoadError::NotRegularFile);
    }
    if meta.len() > MAX_DECODE_BYTES as u64 {
        return Err(LoadError::TooLarge);
    }
    let file = File::open(path).map_err(|err| io_error("open", path, &err))?;
    let opened_meta = file.metadata().map_err(|err| io_error("read", path, &err))?;
    if !opened_meta.is_file() {
        return Err(LoadError::NotRegularFile);
    }
    let limit = (MAX_DECODE_BYTES as u64).saturating_add(1);
    // Pre-size from the opened handle's length (clamped to `limit`) so `read_to_end` skips its
    // doubling growth for regular captures; a file that grows past it still stops at `limit`.
    let mut buf = Vec::with_capacity(usize::try_from(opened_meta.len().min(limit)).unwrap_or(0));
    file.take(limit).read_to_end(&mut buf).map_err(|err| io_error("read", path, &err))?;
    if buf.len() > MAX_DECODE_BYTES {
        return Err(LoadError::TooLarge);
    }
    Ok(buf)
}

/// `Failed to <verb> <path>: <err>`, outlined off `read_bounded_file`'s success path.
#[cold]
#[inline(never)]
fn io_error(verb: &str, path: &Path, err: &std::io::Error) -> LoadError {
    LoadError::Io(format!("Failed to {verb} {}: {err}", path.display()).into_boxed_str())
}

/// Human-readable file label derived from a local `.runecap` path.
pub(super) fn label_for_path(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}
