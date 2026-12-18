//! Strict `.runecap` v1 UI-thread preparation, bounded single-worker off-UI encoding, unwind-safe
//! atomic file writing, and toast/source-label formatting helpers for `shell::diag::capture`.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use opencode_i18n::{plural, t};
use rune::rewind::capture::{
    CaptureOptions, DEFAULT_CAPTURE_MAX_BYTES, PrivacyPolicy, Runecap, encode_runecap,
    prepare_from_runtime,
};
use rune::{Runtime, Waker};

use super::super::host::BuildIdentity;
use super::machine::{CaptureFence, EncodeOutcome};

/// Process-wide monotonic suffix preventing `.part` collisions across concurrent windows.
static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct FrozenMeta {
    pub(super) retained_frames: u32,
    pub(super) observed_frames: u64,
    pub(super) dropped_frames: u64,
    pub(super) semantic_nodes: u32,
    pub(super) encoded_bytes: usize,
    pub(super) truncated: bool,
    pub(super) truncation_reasons: Vec<&'static str>,
}

pub(super) struct FrozenCapture {
    pub(super) bytes: Vec<u8>,
    pub(super) meta: FrozenMeta,
}

pub(super) type PreparedResult = Result<Box<Runecap>, String>;
pub(super) type FrozenResult = Result<Box<FrozenCapture>, String>;

pub(super) enum DestinationPath {
    /// User chose a path already ending in `.runecap`; OS Save dialog handled overwrite prompt.
    Exact(PathBuf),
    /// `.runecap` was appended automatically; refuse to overwrite an unconfirmed existing entry.
    AppendedExtension(PathBuf),
}

impl DestinationPath {
    pub(super) fn as_path(&self) -> &Path {
        match self {
            Self::Exact(path) | Self::AppendedExtension(path) => path,
        }
    }

    pub(super) fn into_path(self) -> PathBuf {
        match self {
            Self::Exact(path) | Self::AppendedExtension(path) => path,
        }
    }
}

pub(super) enum WriteError {
    ExistsAfterExtension,
    Io(std::io::Error),
}

pub(super) struct WriteFailure(Box<WriteFailureKind>);

pub(super) enum WriteFailureKind {
    ExistsAfterExtension(PathBuf),
    Io(Box<str>),
    WorkerStopped,
}

impl WriteFailure {
    #[cold]
    #[inline(never)]
    pub(super) fn exists_after_extension(path: PathBuf) -> Self {
        Self(Box::new(WriteFailureKind::ExistsAfterExtension(path)))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn io(why: impl Into<Box<str>>) -> Self {
        Self(Box::new(WriteFailureKind::Io(why.into())))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn worker_stopped() -> Self {
        Self(Box::new(WriteFailureKind::WorkerStopped))
    }

    #[inline]
    pub(super) fn kind(&self) -> &WriteFailureKind {
        &self.0
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<WriteFailure>() == 8);

/// Invokes `waker()` on drop (including panic unwind) so an idle window never hangs after a
/// `"runecap-encode"` or `"runecap-save"` worker exits or unwinds.
pub(super) struct WakeOnDrop(pub(super) Option<Waker>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        if let Some(waker) = self.0.take() {
            waker();
        }
    }
}

struct EncodeJob {
    fence: CaptureFence,
    prepared: Box<Runecap>,
    tx: Sender<EncodeOutcome>,
    waker: Option<Waker>,
}

#[derive(Default)]
struct EncodeWorkerState {
    active_fence: Option<CaptureFence>,
    running: bool,
    pending: Option<EncodeJob>,
}

/// Lazy single-active-thread latest-request encoder (`"runecap-encode"`).
///
/// Allocates zero heap bytes and spawns zero threads at startup or while idle. At most one
/// `"runecap-encode"` thread runs per window at a time; cancelling or closing clears
/// `active_fence` and drops any queued `Runecap` immediately, and in-flight jobs check
/// `active_fence` both before and after `encode_strict` so superseded captures drop off-UI.
#[derive(Default)]
pub(super) struct EncodeWorker {
    shared: Option<Arc<Mutex<EncodeWorkerState>>>,
}

impl EncodeWorker {
    /// Fences any in-flight encode and drops any queued job immediately.
    pub(super) fn cancel(&self) {
        let Some(shared) = &self.shared else {
            return;
        };
        let stranded = {
            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_fence = None;
            guard.pending.take()
        };
        drop(stranded);
    }

    /// Enqueues `prepared` as the latest request for `fence`, starting `"runecap-encode"` if idle.
    pub(super) fn enqueue(
        &mut self,
        fence: CaptureFence,
        prepared: Box<Runecap>,
        waker: Option<Waker>,
    ) -> Result<Receiver<EncodeOutcome>, String> {
        let shared = Arc::clone(
            self.shared
                .get_or_insert_with(|| Arc::new(Mutex::new(EncodeWorkerState::default()))),
        );
        let (tx, rx) = mpsc::channel();
        let need_spawn = {
            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_fence = Some(fence);
            guard.pending = Some(EncodeJob {
                fence,
                prepared,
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
            let worker_shared = Arc::clone(&shared);
            if let Err(err) = std::thread::Builder::new()
                .name("runecap-encode".into())
                .spawn(move || {
                    encode_worker_loop(worker_shared);
                })
            {
                let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                guard.running = false;
                guard.active_fence = None;
                guard.pending = None;
                return Err(err.to_string());
            }
        }
        Ok(rx)
    }
}

/// Resets `running` on panic unwind and wakes any stranded job; disarmed under the state mutex on
/// normal exit so a retiring thread never clobbers a newly spawned worker.
struct EncodeWorkerGuard {
    shared: Arc<Mutex<EncodeWorkerState>>,
    armed: bool,
}

impl Drop for EncodeWorkerGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let stranded = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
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

fn encode_worker_loop(shared: Arc<Mutex<EncodeWorkerState>>) {
    let mut worker_guard = EncodeWorkerGuard {
        shared: Arc::clone(&shared),
        armed: true,
    };
    loop {
        let (job, still_active) = {
            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            match guard.pending.take() {
                Some(job) => {
                    let active = guard.active_fence == Some(job.fence);
                    (job, active)
                }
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
        if !still_active {
            drop(job.prepared);
            drop(outcome_tx);
            continue;
        }
        let result = encode_strict(job.prepared);
        let deliver = {
            let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_fence == Some(job.fence)
        };
        if !deliver {
            drop(result);
            drop(outcome_tx);
            continue;
        }
        drop(outcome_tx.send(EncodeOutcome {
            fence: job.fence,
            result,
        }));
        drop(outcome_tx);
    }
}

/// Removes the temporary sibling `.part` file on error or unwind unless disarmed after rename.
struct TempPartGuard(Option<PathBuf>);

impl TempPartGuard {
    fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempPartGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            drop(std::fs::remove_file(path));
        }
    }
}

/// The shared privacy-gate failure message, outlined off the strict prepare/encode hot paths.
#[cold]
#[inline(never)]
fn non_strict_report() -> String {
    "capture privacy check rejected non-strict report".to_owned()
}

/// Snapshots an in-memory, privacy-filtered `Runecap` on the UI thread without running JSON
/// serialization, byte-budget trimming, or BLAKE3 hashing.
pub(super) fn prepare_strict<H: 'static>(
    rt: &Runtime<H>,
    presented_frame: u64,
    identity: BuildIdentity,
) -> PreparedResult {
    let opts = CaptureOptions {
        max_bytes: DEFAULT_CAPTURE_MAX_BYTES,
        privacy: PrivacyPolicy::Strict,
        build_id: Some(build_id(identity)),
        window_label: None,
        extra_unsupported: Vec::new(),
    };
    let cap = prepare_from_runtime(rt, None, presented_frame, &opts);
    if !cap.privacy.is_strict() {
        return Err(non_strict_report());
    }
    Ok(Box::new(cap))
}

/// Encodes and trims a prepared `Runecap` off the UI thread via fast streaming JSON + proportional
/// interval-preserving trimming + BLAKE3 hashing, dropping the unencoded `Runecap` before return so
/// only a bounded `<= 512 KiB` buffer is held while the OS Save dialog or viewer handoff runs.
pub(super) fn encode_strict(mut cap: Box<Runecap>) -> FrozenResult {
    if !cap.privacy.is_strict() {
        return Err(non_strict_report());
    }
    let bytes =
        encode_runecap(&mut cap, DEFAULT_CAPTURE_MAX_BYTES).map_err(|err| err.to_string())?;
    if !cap.privacy.is_strict() {
        return Err(non_strict_report());
    }
    let meta = FrozenMeta {
        retained_frames: cap.coverage.retained_frames,
        observed_frames: cap.coverage.observed_frames,
        dropped_frames: cap.coverage.dropped_oldest_frames,
        semantic_nodes: cap.coverage.retained_semantic_nodes,
        encoded_bytes: bytes.len(),
        truncated: cap.truncation.truncated,
        truncation_reasons: cap.truncation.reasons.iter().map(|r| r.as_str()).collect(),
    };
    Ok(Box::new(FrozenCapture { bytes, meta }))
}

fn build_id(identity: BuildIdentity) -> String {
    let ver = identity.version;
    let ch = identity.channel;
    match identity.commit {
        Some(sha) => {
            let short = sha.get(..sha.len().min(9)).unwrap_or(sha);
            format!("opencode-rune/{ver} ({ch}+{short})")
        }
        None => format!("opencode-rune/{ver} ({ch})"),
    }
}

pub(super) fn default_file_name(now_ms: i64) -> String {
    let iso = super::super::motion_log::iso(now_ms as f64);
    let stamp = iso.get(..19).unwrap_or(&iso).replace(['-', ':'], "");
    format!("opencode-capture-{stamp}.runecap")
}

pub(super) fn live_source_label(now_ms: i64) -> String {
    t!(
        "rune.diagCapture.liveSourceLabel",
        file = default_file_name(now_ms)
    )
}

pub(super) fn ensure_runecap_extension(path: PathBuf) -> DestinationPath {
    if path.file_name().is_none()
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("runecap"))
    {
        return DestinationPath::Exact(path);
    }
    let mut os = path.into_os_string();
    os.push(".runecap");
    DestinationPath::AppendedExtension(PathBuf::from(os))
}

pub(super) fn write_capture_file(
    dest: &DestinationPath,
    now_ms: i64,
    attempt: u64,
    bytes: &[u8],
) -> Result<(), WriteError> {
    let path = dest.as_path();
    if matches!(dest, DestinationPath::AppendedExtension(_)) {
        // Do not silently overwrite a `.runecap` entry the OS Save dialog never confirmed.
        match std::fs::symlink_metadata(path) {
            Ok(_) => return Err(WriteError::ExistsAfterExtension),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(WriteError::Io(err)),
        }
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(WriteError::Io)?;
    }
    let created = create_temp_file(path, now_ms, attempt).map_err(WriteError::Io)?;
    // Declared before `file` so LIFO drop closes the handle before unlinking `.part` on Windows.
    let mut temp_guard = created.0;
    let mut file = created.1;
    file.write_all(bytes).map_err(WriteError::Io)?;
    drop(file);
    if let Some(temp) = temp_guard.path() {
        rename_with_retry(temp, path).map_err(WriteError::Io)?;
    }
    temp_guard.disarm();
    Ok(())
}

fn create_temp_file(
    path: &Path,
    now_ms: i64,
    attempt: u64,
) -> std::io::Result<(TempPartGuard, File)> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let pid = std::process::id();
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut last_err = None;
    for nonce in 0..8u32 {
        let name = if nonce == 0 {
            format!(".runecap-save-{pid}-{now_ms}-{attempt}-{seq}.part")
        } else {
            format!(".runecap-save-{pid}-{now_ms}-{attempt}-{seq}-{nonce}.part")
        };
        let candidate = match parent {
            Some(dir) => dir.join(name),
            None => PathBuf::from(name),
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((TempPartGuard(Some(candidate)), file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => last_err = Some(err),
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            ErrorKind::AlreadyExists,
            "could not create temporary capture file",
        )
    }))
}

/// Brief retry around `std::fs::rename` on Windows for transient Defender / indexer locks
/// (`ERROR_ACCESS_DENIED` = 5, `ERROR_SHARING_VIOLATION` = 32), matching
/// `plugin_host/services/workspace.rs::rename_with_retry`.
fn rename_with_retry(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        const DELAYS_MS: [u64; 2] = [15, 40];
        for delay in DELAYS_MS {
            match std::fs::rename(src, dst) {
                Ok(()) => return Ok(()),
                Err(err)
                    if matches!(err.kind(), ErrorKind::PermissionDenied)
                        || matches!(err.raw_os_error(), Some(5 | 32)) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                }
                Err(err) => return Err(err),
            }
        }
    }
    std::fs::rename(src, dst)
}

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| path.display().to_string(), str::to_owned)
}

pub(super) fn format_write_failure(failure: &WriteFailure) -> String {
    match failure.kind() {
        WriteFailureKind::ExistsAfterExtension(path) => {
            t!(
                "rune.diagCapture.existsAfterExtension",
                file = display_file_name(path)
            )
        }
        WriteFailureKind::Io(why) => opencode_ui::toast::plain(why),
        WriteFailureKind::WorkerStopped => t!("rune.diagCapture.workerStopped").to_owned(),
    }
}

pub(super) fn format_saved_description(path: &Path, meta: &FrozenMeta) -> String {
    let file = display_file_name(path);
    let size = format_bytes(meta.encoded_bytes);
    let frames = format_frames(meta);
    if meta.truncated {
        let reasons = if meta.truncation_reasons.is_empty() {
            "byte_budget".to_owned()
        } else {
            meta.truncation_reasons.join(", ")
        };
        t!(
            "rune.diagCapture.doneTruncated",
            file = file,
            size = size,
            frames = frames,
            nodes = meta.semantic_nodes,
            reasons = reasons,
        )
    } else {
        t!(
            "rune.diagCapture.doneDescription",
            file = file,
            size = size,
            frames = frames,
            nodes = meta.semantic_nodes,
        )
    }
}

fn format_frames(meta: &FrozenMeta) -> String {
    if meta.dropped_frames > 0 && meta.observed_frames > u64::from(meta.retained_frames) {
        plural!(
            "rune.diagCapture.framesObserved",
            meta.observed_frames,
            retained = meta.retained_frames
        )
    } else {
        plural!("rune.diagCapture.frames", meta.retained_frames)
    }
}

fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub(super) fn reveal_label() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        t!("rune.image.revealExplorer")
    }
    #[cfg(target_os = "macos")]
    {
        t!("rune.image.revealFinder")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        t!("rune.image.revealFolder")
    }
}
