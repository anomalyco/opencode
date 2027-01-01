//! The engine's socket (Unix domain, AF_UNIX on Windows too), launch, framing, and in-process
//! sidecar multiplexing across sibling `BrowserHost` instances.

mod answers;
mod cpu_slots;
mod line;
mod mux;
#[allow(unsafe_code)]
mod os_proc;
mod paint;
mod proc;

pub(crate) use cpu_slots::SharedCpuSlots;
#[cfg(target_os = "linux")]
pub(crate) use line::{FALLBACK_SHRINK_CAP, LARGE_LINE_BYTES, RX_READ_BUF_BYTES, RxBufGauge, RxBufShrink};
pub(crate) use line::rx_buf_bytes;
pub(crate) use mux::{AttachExisting, MuxBinding, MuxBindingSlot, try_attach_existing};
pub(crate) use os_proc::SidecarId;
pub(crate) use paint::{PaintEvent, paint_event};
pub(crate) use proc::{kill_sidecar, spawn_and_attach, wait_exit_or_kill};

use std::collections::HashMap;
#[cfg(not(target_os = "linux"))]
use std::io::BufReader;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;

use crate::engine_log;
use crate::frame::TabSurface;
use crate::installer::{Ended, EngineStatus, Fault};
use crate::machine::{ConnectOrigin, EngineEffect, EngineEvent, SharedEngine, TxDone, TxState};
use crate::protocol::{EngineMsg, HostMsg, PointerBtn};

use answers::{Answers, expects_answer};
#[cfg(not(target_os = "linux"))]
use line::{BoundedLine, RX_READ_BUF_BYTES, RxBufGauge, RxBufShrink, read_bounded_wire_line};
use paint::{WirePaint, WirePaintBytes, parse_cpu_frame_bytes, push_shared};

#[cfg(unix)]
pub(crate) use std::os::unix::net::UnixStream;
#[cfg(windows)]
pub(crate) use uds_windows::UnixStream;

/// Each tab's surface by tab id, which frames are pushed to off the UI thread.
pub(crate) type Surfaces = Arc<Mutex<HashMap<u64, TabSurface>>>;

static CONNECT_GATES: OnceLock<Mutex<HashMap<MuxKey, Weak<Mutex<()>>>>> = OnceLock::new();

/// Normalized identity of one shared CEF sidecar process within this host process.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MuxKey {
    sock: PathBuf,
    profile: Option<PathBuf>,
}

impl MuxKey {
    pub(crate) fn new(sock: &Path, profile: Option<&Path>) -> Self {
        Self { sock: normalize_path(sock), profile: profile.map(normalize_path) }
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            std::fs::canonicalize(parent).map(|p| p.join(name)).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    });
    #[cfg(windows)]
    {
        let text = resolved.to_string_lossy();
        let stripped = text.strip_prefix(r"\\?\").unwrap_or(&text);
        PathBuf::from(stripped.replace('/', "\\").to_lowercase())
    }
    #[cfg(not(windows))]
    {
        resolved
    }
}

/// Per-`(socket_path, profile_dir)` mutex serializing connect/spawn attempts across windows.
pub(crate) fn connect_gate(key: &MuxKey) -> Arc<Mutex<()>> {
    let map = CONNECT_GATES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut gates = map.lock().unwrap_or_else(PoisonError::into_inner);
    gates.retain(|_, w| w.strong_count() > 0);
    if let Some(existing) = gates.get(key).and_then(Weak::upgrade) {
        return existing;
    }
    let fresh = Arc::new(Mutex::new(()));
    gates.insert(key.clone(), Arc::downgrade(&fresh));
    fresh
}

/// Completes `BrowserHost::shutdown_sidecar`, detaching when bound to a shared session or tearing
/// down an unbound connection without disturbing any sibling window's live sidecar socket.
pub(crate) fn shutdown_host(
    binding: Option<MuxBinding>,
    effect: EngineEffect,
    fallback_sock: Option<PathBuf>,
    profile: Option<&Path>,
) {
    if let Some(binding) = binding {
        binding.detach_shutdown();
        if let EngineEffect::Shutdown { outbox: Some(tx), .. } = effect {
            drop(tx);
        }
        return;
    }
    let EngineEffect::Shutdown { outbox, sock, unlink_default, tx_done, sidecar } = effect else { return };
    let target = sock.or_else(|| unlink_default.then_some(fallback_sock).flatten());
    if let Some(sock) = target
        && !has_live_session_for_sock(&sock, profile)
        && !is_sock_preserved(&sock, profile)
    {
        std::fs::remove_file(sock).ok();
    }
    shutdown_raw_tx(outbox, tx_done, sidecar);
}

/// Marks the socket/session key as preserved for an update relaunch before advancing generation
/// so concurrent hold timers or sibling detaches cannot shut down or unlink it.
pub(crate) fn mark_sock_preserved(sock: &Path, profile: Option<&Path>) {
    mux::mark_session_preserved(&MuxKey::new(sock, profile));
}

pub(crate) fn is_sock_preserved(sock: &Path, profile: Option<&Path>) -> bool {
    mux::is_key_preserved(&MuxKey::new(sock, profile))
}

/// Completes `BrowserHost::preserve_sidecar_for_relaunch`, closing this host's tabs and detaching
/// without sending `HostMsg::Shutdown`, unlinking the socket, or signaling the sidecar so the warm
/// process enters `RECONNECT_GRACE` for the replacement app.
pub(crate) fn preserve_host_for_relaunch(binding: Option<MuxBinding>, effect: EngineEffect) {
    if let Some(binding) = binding {
        binding.detach_preserve();
    }
    if let EngineEffect::PreserveForRelaunch { outbox: Some(tx) } = effect {
        drop(tx);
    }
}

pub(crate) fn has_live_session_for_sock(sock: &Path, profile: Option<&Path>) -> bool {
    mux::has_live_session(&MuxKey::new(sock, profile))
}

pub(super) fn signal_tx_done(done: &TxDone, state: TxState) {
    let (lock, cvar) = &**done;
    *lock.lock().unwrap_or_else(PoisonError::into_inner) = state;
    cvar.notify_all();
}

pub(super) fn shutdown_raw_tx(outbox: Option<Sender<HostMsg>>, tx_done: Option<TxDone>, sidecar: Option<SidecarId>) {
    const SHUTDOWN_WAIT: Duration = Duration::from_millis(200);
    let deadline = Instant::now() + SHUTDOWN_WAIT;
    let mut shutdown_sent = false;
    if let Some(tx) = outbox {
        let queued = tx.send(HostMsg::Shutdown).is_ok();
        drop(tx);
        if queued && let Some(done) = tx_done {
            let (lock, cvar) = &*done;
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let remaining = deadline.saturating_duration_since(Instant::now());
            let (state, _) = cvar
                .wait_timeout_while(guard, remaining, |s| *s == TxState::Running)
                .unwrap_or_else(PoisonError::into_inner);
            shutdown_sent = *state == TxState::ShutdownSent;
        }
    }
    if let Some(sidecar) = sidecar {
        let wait = if shutdown_sent { deadline.saturating_duration_since(Instant::now()) } else { Duration::ZERO };
        wait_exit_or_kill(sidecar, wait);
    }
}

/// What the app shares with the threads that talk to its engine.
#[derive(Clone)]
pub(crate) struct Link {
    pub generation: u64,
    pub shared: Arc<Mutex<SharedEngine>>,
    pub inbox_tx: Sender<(u64, EngineMsg)>,
    pub surfaces: Surfaces,
    pub waker: Option<Waker>,
    /// Logical `(socket_path, profile_dir)` key for in-process sidecar multiplexing.
    pub mux_key: MuxKey,
    /// Host's live mux binding slot, populated on attach so `shutdown_sidecar` / `Drop` detach cleanly.
    pub mux_binding: Arc<Mutex<MuxBindingSlot>>,
    /// Session created by `wire_stream` for this connect attempt (read by `answers` and `proc` watcher).
    pub mux_slot: Arc<Mutex<Option<Arc<mux::MuxSession>>>>,
    /// Its socket, removed once it's gone, so the next connect starts a new engine instead of
    /// reaching the old one while Windows still ends it.
    pub sock: PathBuf,
    /// Profile directory holding `debug.log`, `engine-host.log`, and `engine-stderr.log`.
    pub profile: Option<PathBuf>,
    /// In-memory tail of this spawned engine's stderr (populated on spawn; `None` for reused sockets).
    pub stderr: Option<engine_log::StderrTail>,
    /// Tabs that waited when the connect began, sent immediately behind `Hello`.
    pub opens: Vec<(u64, HostMsg)>,
    /// Verified `<id>:<sha256>:<dir>` specs passed as `--extension` arguments when spawning.
    pub extension_args: Vec<String>,
    pub profile_permissions: Vec<crate::prompts::SiteDecision>,
    pub preview_chunk_budget: Arc<crate::preview::PreviewChunkBudget>,
    /// True when the host window settled on software presentation (`SoftwareCpu` / `SoftwareGpu`).
    pub software_frames: bool,
    /// Shared presentation mode (`frame::MODE_*`) inherited by surfaces recreated on `TabList` reconnect.
    pub cpu_pixels_mode: Arc<std::sync::atomic::AtomicU8>,
    #[cfg(target_os = "linux")]
    pub dmabuf_pools: Arc<Mutex<Option<Arc<crate::dmabuf::SharedPools>>>>,
    pub cpu_slots: Arc<Mutex<Option<Arc<SharedCpuSlots>>>>,
}

impl Link {
    pub(crate) fn current(&self) -> bool {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner).is_current(self.generation)
    }

    fn step_wake(&self, event: EngineEvent) {
        if matches!(self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(event), EngineEffect::Wake) {
            self.wake();
        }
    }

    pub(crate) fn set(&self, status: EngineStatus) {
        self.step_wake(EngineEvent::LinkStatus { generation: self.generation, status });
    }

    fn mark_hung(&self) {
        if let Some(session) = self.mux_slot.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            session.mark_hung();
        } else {
            self.step_wake(EngineEvent::Hung { generation: self.generation });
        }
    }

    fn recover_hung(&self) {
        if let Some(session) = self.mux_slot.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            session.recover_hung();
        } else {
            self.step_wake(EngineEvent::Recovered { generation: self.generation });
        }
    }

    pub(super) fn wake(&self) {
        if let Some(w) = &self.waker {
            w();
        }
    }

    pub(super) fn stderr_suffix(&self) -> String {
        let tail = self.stderr.as_ref().and_then(engine_log::StderrTail::snapshot).unwrap_or_default();
        if tail.is_empty() { String::new() } else { format!(" stderr={tail}") }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_lost_effect(
    shared: &Mutex<SharedEngine>,
    preview_chunk_budget: &crate::preview::PreviewChunkBudget,
    generation: u64,
    profile: Option<&Path>,
    waker: Option<&Waker>,
    fault: &Fault,
    ended: Option<Ended>,
    ended_label: &str,
    stderr_suffix: &str,
    logged_ended: &mut bool,
) -> (bool, bool) {
    let effect = shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .step(EngineEvent::Lost { generation, fault: fault.clone() });
    if !*logged_ended
        && !matches!(effect, EngineEffect::IdleLost | EngineEffect::RetryFresh | EngineEffect::None)
        && let Some(ended) = ended
    {
        std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("browser engine: ended with {ended}\n")).ok();
        *logged_ended = true;
    }
    let remove_sock = match effect {
        EngineEffect::RetryFresh => {
            engine_log::log(profile, &format!("gen={generation} retry-fresh (reused socket closed before ready)"));
            true
        }
        EngineEffect::IdleLost => {
            engine_log::log(profile, &format!("gen={generation} idle-exit"));
            true
        }
        EngineEffect::LostFirst => {
            engine_log::log(profile, &format!("gen={generation} lost fault={fault} ended={ended_label}{stderr_suffix}"));
            rune::marks::mark("browser.engine.lost");
            true
        }
        EngineEffect::Wake => {
            engine_log::log(profile, &format!("gen={generation} lost-update fault={fault} ended={ended_label}"));
            false
        }
        _ => return (false, false),
    };
    preview_chunk_budget.reset_generation(generation);
    if let Some(w) = waker {
        w();
    }
    (true, remove_sock)
}

/// The engine went away on its own: notifies the shared [`mux::MuxSession`] (if attached) or the
/// single `link` when setup failed before a session existed.
pub(super) fn lost(link: &Link, ended: Option<Ended>) -> bool {
    if let Some(session) = link.mux_slot.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        return session.on_process_exited(ended);
    }
    if !link.current() {
        return false;
    }
    let fault = if matches!(ended, Some(Ended::Code(code)) if proc::out_of_memory(code)) {
        Fault::OutOfMemory
    } else {
        Fault::Stopped { ended, stderr: link.stderr.as_ref().and_then(engine_log::StderrTail::brief) }
    };
    let ended_label = ended.map_or_else(|| "none".to_owned(), |e| e.to_string());
    let mut logged = false;
    let (applied, remove_sock) = apply_lost_effect(
        &link.shared, &link.preview_chunk_budget, link.generation, link.profile.as_deref(), link.waker.as_ref(),
        &fault, ended, &ended_label, &link.stderr_suffix(), &mut logged,
    );
    if remove_sock && !mux::has_live_session(&link.mux_key) {
        std::fs::remove_file(&link.sock).ok();
    }
    applied
}

pub(super) enum Route { Tab(u64), Request(u64, Option<u64>), SingleActive, Broadcast, Ignore }

pub(super) fn classify_engine_msg(msg: &EngineMsg) -> Route {
    match msg {
        EngineMsg::ProfileCookies { request_id, .. }
        | EngineMsg::ProfileCookiesImported { request_id, .. }
        | EngineMsg::ProfileProbeReady { request_id, .. }
        | EngineMsg::ProfileActionDone { request_id, .. } => Route::Request(*request_id, None),
        EngineMsg::CdpResponse { tab_id, request_id, .. } => Route::Request(*request_id, Some(*tab_id)),
        EngineMsg::PreviewDenied { tab_id } | EngineMsg::Refused { tab_id, .. }
        | EngineMsg::ControlledPermissionRefused { tab_id, .. } | EngineMsg::Dialog { tab_id, .. }
        | EngineMsg::DialogsReset { tab_id } | EngineMsg::PermissionRequest { tab_id, .. }
        | EngineMsg::PermissionDismissed { tab_id, .. } | EngineMsg::AuthRequest { tab_id, .. }
        | EngineMsg::AuthReset { tab_id } | EngineMsg::AuthAgentRequired { tab_id, .. }
        | EngineMsg::PopupOpen { tab_id, .. } | EngineMsg::PopupBlocked { tab_id, .. }
        | EngineMsg::AppLinkBlocked { tab_id, .. } | EngineMsg::PasskeyRefused { tab_id, .. }
        | EngineMsg::FileChooserBlocked { tab_id } | EngineMsg::CopiedImage { tab_id, .. }
        | EngineMsg::CopyImageFailed { tab_id, .. } | EngineMsg::CopiedText { tab_id, .. }
        | EngineMsg::DownloadOnlyTab { tab_id } | EngineMsg::FindResult { tab_id, .. }
        | EngineMsg::ContextMenu { tab_id, .. } | EngineMsg::PageDiagnostic { tab_id, .. }
        | EngineMsg::InspectState { tab_id, .. } | EngineMsg::CdpEvent { tab_id, .. }
        | EngineMsg::Download { tab_id, .. } | EngineMsg::DownloadSaveRequest { tab_id, .. }
        | EngineMsg::ExtensionFocusTab { tab_id } | EngineMsg::ExtensionWakeTab { tab_id, .. }
        | EngineMsg::ImeCursor { tab_id, .. } => Route::Tab(*tab_id),
        EngineMsg::ExtensionOpenTab { .. } | EngineMsg::ExtensionNotificationShow { .. } => Route::SingleActive,
        EngineMsg::ExtensionReloaded { .. } | EngineMsg::ExtensionIntegrityFailed { .. }
        | EngineMsg::ExtensionNotificationClear { .. } => Route::Broadcast,
        _ => Route::Ignore,
    }
}

pub(super) fn host_request_id(msg: &HostMsg) -> Option<u64> {
    match msg {
        HostMsg::ListExtensions { request_id } | HostMsg::CdpCall { request_id, .. }
        | HostMsg::TypedCdpCall { request_id, .. } | HostMsg::NavigatePreview { request_id, .. } | HostMsg::SiteCookies { request_id, .. }
        | HostMsg::ClearSite { request_id, .. } | HostMsg::ClearSiteCache { request_id, .. }
        | HostMsg::UploadFiles { request_id, .. } | HostMsg::DropFiles { request_id, .. }
        | HostMsg::ProfileCookiesList { request_id, .. } | HostMsg::ProfileCookiesSet { request_id, .. }
        | HostMsg::ProfileCookieDelete { request_id, .. } | HostMsg::ProfileProbeCookies { request_id }
        | HostMsg::ClearProfileData { request_id, .. } | HostMsg::SyncRemoteCookies { request_id, .. } => Some(*request_id),
        _ => None,
    }
}

fn push_cpu_paint(
    paint: WirePaintBytes<'_>,
    surfaces: &Surfaces,
    cpu_slots: &SharedCpuSlots,
    #[cfg(target_os = "linux")] frames: &mut crate::dmabuf::Frames,
    #[cfg(target_os = "linux")] pools: &crate::dmabuf::SharedPools,
) {
    #[cfg(target_os = "linux")]
    {
        let (tab_id, frame_id) = (paint.tab_id, paint.frame_id);
        frames.step(crate::dmabuf::Frames::Bgra);
        pools.settle(|p| p.forget(tab_id));
        if paint.push(surfaces, cpu_slots) {
            pools.settle(|p| {
                p.ack_bgra(tab_id, frame_id);
                None
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = paint.push(surfaces, cpu_slots);
    }
}

pub(super) const MAX_TX_BATCH: usize = 64;

/// Coalesces consecutive same-tab `Resize`, non-dragging/non-leave `MouseMove` (matching `mods`),
/// and integer-delta same-point/same-sign `Wheel` (matching `mods`, finite sum) onto
/// `batch.last_mut()`, preserving strict order across all other messages.
#[derive(Default)]
pub(super) struct InputCoalescer {
    held: Vec<(u64, u8)>,
}

impl InputCoalescer {
    fn observe(&mut self, msg: &HostMsg) {
        match msg {
            HostMsg::MouseButton { tab_id, button, up, .. } => {
                let bit = match button { PointerBtn::Primary => 1u8, PointerBtn::Secondary => 2, PointerBtn::Middle => 4 };
                match (self.held.iter().position(|&(id, _)| id == *tab_id), *up) {
                    (Some(i), true) => { self.held[i].1 &= !bit; if self.held[i].1 == 0 { self.held.swap_remove(i); } }
                    (Some(i), false) => self.held[i].1 |= bit,
                    (None, false) => self.held.push((*tab_id, bit)),
                    (None, true) => {}
                }
            }
            HostMsg::CloseTab { tab_id } | HostMsg::HibernateTab { tab_id } => self.held.retain(|&(id, _)| id != *tab_id),
            _ => {}
        }
    }

    fn is_dragging(&self, tab_id: u64) -> bool { self.held.iter().any(|&(id, _)| id == tab_id) }

    pub(super) fn push(&mut self, batch: &mut Vec<HostMsg>, msg: HostMsg) {
        self.observe(&msg);
        let merged = batch.last_mut().is_some_and(|prev| match (prev, &msg) {
            (
                HostMsg::Resize { tab_id: a, width_pt, height_pt, scale },
                HostMsg::Resize { tab_id: b, width_pt: nw, height_pt: nh, scale: ns },
            ) if *a == *b => { (*width_pt, *height_pt, *scale) = (*nw, *nh, *ns); true }
            (
                HostMsg::MouseMove { tab_id: a, x, y, mods: am, leave: false },
                HostMsg::MouseMove { tab_id: b, x: nx, y: ny, mods: bm, leave: false },
            ) if *a == *b && *am == *bm && !self.is_dragging(*a) => { (*x, *y) = (*nx, *ny); true }
            (
                HostMsg::Wheel { tab_id: a, x, y, dx, dy, mods: am },
                HostMsg::Wheel { tab_id: b, x: nx, y: ny, dx: ndx, dy: ndy, mods: bm },
            ) if *a == *b
                && *am == *bm
                && x.to_bits() == nx.to_bits()
                && y.to_bits() == ny.to_bits()
                && dx.fract() == 0.0 && dy.fract() == 0.0 && ndx.fract() == 0.0 && ndy.fract() == 0.0
                && (*dx == 0.0 || *ndx == 0.0 || dx.is_sign_positive() == ndx.is_sign_positive())
                && (*dy == 0.0 || *ndy == 0.0 || dy.is_sign_positive() == ndy.is_sign_positive()) =>
            {
                let (sx, sy) = (*dx + *ndx, *dy + *ndy);
                if sx.is_finite() && sy.is_finite() { (*dx, *dy) = (sx, sy); true } else { false }
            }
            _ => false,
        });
        if !merged { batch.push(msg); }
    }
}

/// Outcome of attaching a connected `UnixStream` to [`SharedEngine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireResult { Attached, Stale, Failed }

pub(crate) fn wire_stream(
    stream: UnixStream,
    mach_service: Option<String>,
    link: &Link,
    origin: ConnectOrigin,
    sidecar: Option<SidecarId>,
    spawned_pid: Option<u32>,
    gate: &MutexGuard<'_, ()>,
) -> WireResult {
    #[cfg(windows)]
    let peer_process = cpu_slots::resolve_verified_peer_process(&stream, spawned_pid);
    #[cfg(not(windows))]
    let _ = spawned_pid;
    let Ok(reader_stream) = stream.try_clone() else {
        drop(stream);
        return if lost(link, None) { WireResult::Failed } else { WireResult::Stale };
    };
    if !link.current() {
        drop(reader_stream);
        drop(stream);
        return WireResult::Stale;
    }
    let shutdown_stream = stream.try_clone().ok();

    let (raw_tx, raw_rx) = mpsc::channel::<HostMsg>();
    let tx_done: TxDone = Arc::new((Mutex::new(TxState::Running), Condvar::new()));
    let shared_surfaces: Surfaces = Arc::new(Mutex::new(HashMap::new()));

    #[cfg(target_os = "macos")]
    let (mach_receiver, mach_service) = if mach_service.is_some() {
        (None, mach_service)
    } else {
        let ack_shared = Arc::new(Mutex::new(SharedEngine::new(EngineStatus::Connecting)));
        let ack_probe = ack_shared.lock().unwrap_or_else(PoisonError::into_inner).probe();
        {
            let mut s = ack_shared.lock().unwrap_or_else(PoisonError::into_inner);
            if let EngineEffect::Generation(gen_id) = s.step(EngineEvent::BeginConnect) {
                s.step(EngineEvent::Attach {
                    generation: gen_id,
                    origin,
                    sock: link.sock.clone(),
                    outbox: raw_tx.clone(),
                    tx_done: tx_done.clone(),
                    sidecar: None,
                    early: crate::machine::EarlyOpensMap::new(),
                });
                s.step(EngineEvent::Ready);
            }
        }
        match crate::mach_pipe::MachReceiver::start_with_ack(
            shared_surfaces.clone(),
            Some((ack_shared, ack_probe)),
            mux::next_receiver_tag(),
        ) {
            Ok(receiver) => {
                let name = receiver.service_name.clone();
                (Some(receiver), Some(name))
            }
            Err(_) => (None, None),
        }
    };

    raw_tx
        .send(HostMsg::Hello {
            mach_service,
            pid: std::process::id(),
            prompts: true,
            extensions: true,
            download_save: true,
            tab_lifecycle: true,
            software_frames: link.software_frames,
            cpu_shm_version: crate::protocol::CPU_SHM_PROTOCOL_VERSION,
        })
        .ok();

    #[cfg(unix)]
    let pending_grant_fds: cpu_slots::PendingGrantFds = Arc::default();
    #[cfg(unix)]
    let tx_grant_fds = pending_grant_fds.clone();
    #[cfg(target_os = "linux")]
    let pools = Arc::new(crate::dmabuf::SharedPools::new(crate::dmabuf::Pools::new(raw_tx.clone())));
    let cpu_slots = Arc::new(SharedCpuSlots::new(
        raw_tx.clone(),
        #[cfg(unix)]
        pending_grant_fds,
        #[cfg(windows)]
        peer_process,
    ));

    let preserve_disconnect = Arc::new(AtomicBool::new(false));
    let session = mux::MuxSession::new(
        link, origin, raw_tx, tx_done.clone(), sidecar, shared_surfaces, cpu_slots.clone(),
        #[cfg(target_os = "linux")]
        pools.clone(),
        shutdown_stream,
        preserve_disconnect.clone(),
    );
    if !matches!(session.attach_client(link, origin, gate), mux::AttachOutcome::Attached) {
        #[cfg(target_os = "macos")]
        drop(mach_receiver);
        return WireResult::Stale;
    }
    *link.mux_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(session.clone());
    mux::register_session(&session);

    let answers = Arc::new(Answers::default());
    let (watched, watcher) = (answers.clone(), link.clone());
    std::thread::Builder::new()
        .name("rune-browser-answers".into())
        .spawn(move || {
            crate::tag_thread("desktop.browser");
            watched.watch(&watcher);
        })
        .ok();

    let asked = answers.clone();
    let tx_session = session.clone();
    struct TxDoneGuard { done: TxDone, shutdown_sent: bool }
    impl Drop for TxDoneGuard {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.done;
            *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                if self.shutdown_sent { TxState::ShutdownSent } else { TxState::Ended };
            cvar.notify_all();
        }
    }
    let tx_done_err = tx_done.clone();
    let tx_spawn = std::thread::Builder::new().name("rune-browser-tx".into()).spawn(move || {
        crate::tag_thread("desktop.browser");
        let mut tx_guard = TxDoneGuard { done: tx_done, shutdown_sent: false };
        const TX_BATCH_INIT_CAP: usize = 16;
        const TX_BUF_CAP: usize = 8 * 1024;
        const TX_SHRINK_ABOVE: usize = 64 * 1024;
        let mut writer = stream;
        let mut batch: Vec<HostMsg> = Vec::with_capacity(TX_BATCH_INIT_CAP);
        let mut coalescer = InputCoalescer::default();
        let mut raw_buf: Vec<u8> = Vec::with_capacity(TX_BUF_CAP);
        let mut pending_first: Option<HostMsg> = None;
        while let Some(first) = pending_first.take().or_else(|| raw_rx.recv().ok()) {
            let mut is_shutdown = matches!(first, HostMsg::Shutdown);
            coalescer.push(&mut batch, first);
            let mut drained = 1usize;
            while !is_shutdown && drained < MAX_TX_BATCH {
                let Ok(next) = raw_rx.try_recv() else { break };
                drained += 1;
                is_shutdown = matches!(next, HostMsg::Shutdown);
                coalescer.push(&mut batch, next);
            }
            raw_buf.clear();
            let mut needs_answer = false;
            #[cfg(unix)]
            let mut write_failed = false;
            for msg in batch.drain(..) {
                #[cfg(unix)]
                if let HostMsg::CpuShmGrant { tab_id, generation, slots, .. } = &msg {
                    if !raw_buf.is_empty() {
                        if needs_answer { asked.ask(); needs_answer = false; }
                        if writer.write_all(&raw_buf).is_err() || writer.flush().is_err() {
                            write_failed = true;
                            break;
                        }
                        raw_buf.clear();
                    }
                    let fds = tx_grant_fds.lock().unwrap_or_else(PoisonError::into_inner)
                        .remove(&(*tab_id, *generation)).unwrap_or_default();
                    if fds.len() == *slots as usize && let Ok(mut line) = serde_json::to_vec(&msg) {
                        line.push(b'\n');
                        if cpu_slots::write_with_fds(&writer, &line, &fds).is_err() || writer.flush().is_err() {
                            write_failed = true;
                            break;
                        }
                    }
                    continue;
                }
                let mark = raw_buf.len();
                if serde_json::to_writer(&mut raw_buf, &msg).is_ok() {
                    raw_buf.push(b'\n');
                    needs_answer |= expects_answer(&msg);
                } else {
                    raw_buf.truncate(mark);
                }
            }
            #[cfg(unix)]
            if write_failed { break; }
            if batch.capacity() > MAX_TX_BATCH { batch.shrink_to(TX_BATCH_INIT_CAP); }
            if !raw_buf.is_empty() {
                if needs_answer { asked.ask(); }
                if writer.write_all(&raw_buf).is_err() || writer.flush().is_err() { break; }
            }
            raw_buf.clear();
            if raw_buf.capacity() > TX_SHRINK_ABOVE { raw_buf.shrink_to(TX_BUF_CAP); }
            if is_shutdown { tx_guard.shutdown_sent = true; break; }
            if preserve_disconnect.load(Ordering::Acquire) {
                match raw_rx.try_recv() {
                    Ok(next) => pending_first = Some(next),
                    Err(_) => {
                        let _ = writer.shutdown(std::net::Shutdown::Both);
                        break;
                    }
                }
            }
        }
        #[cfg(unix)]
        tx_grant_fds.lock().unwrap_or_else(PoisonError::into_inner).clear();
        tx_session.reset_all_preview_budgets();
        asked.end();
    });
    if tx_spawn.is_ok() {
        session.mark_tx_started();
    } else {
        signal_tx_done(&tx_done_err, TxState::Ended);
    }

    let rx_link = link.clone();
    std::thread::Builder::new().name("rune-browser-rx".into()).spawn(move || {
        crate::tag_thread("desktop.browser");
        #[cfg(target_os = "linux")]
        let mut reader = crate::fd_lines::FdLines::new(reader_stream);
        #[cfg(not(target_os = "linux"))]
        let mut reader = BufReader::with_capacity(RX_READ_BUF_BYTES, reader_stream);
        #[cfg(target_os = "linux")]
        let mut frames = crate::dmabuf::Frames::None;
        #[cfg(not(target_os = "linux"))]
        let (mut raw_buf, mut rx_shrink, mut rx_gauge) = (Vec::<u8>::new(), RxBufShrink::default(), RxBufGauge::default());
        loop {
            #[cfg(target_os = "linux")]
            let (line_bytes, line_at) = match reader.read_line_bytes() {
                Ok((bytes, _)) if bytes.is_empty() || !session.is_live() => break,
                Ok(pair) => pair,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) && session.is_live() => continue,
                Err(_) => break,
            };
            #[cfg(not(target_os = "linux"))]
            let line_bytes: &[u8] = {
                rx_shrink.prepare(&mut raw_buf, reader.get_ref());
                rx_gauge.record(raw_buf.capacity());
                match read_bounded_wire_line(&mut reader, &mut raw_buf) {
                    BoundedLine::Line if !session.is_live() => break,
                    BoundedLine::Line => rx_gauge.record(raw_buf.capacity()),
                    BoundedLine::Oversized | BoundedLine::Timeout if !session.is_live() => break,
                    BoundedLine::Oversized | BoundedLine::Timeout => continue,
                    BoundedLine::Eof => break,
                }
                raw_buf.as_slice()
            };
            if line_bytes.starts_with(b"{\"type\":\"cpu_frame\",")
                && let Some(paint) = parse_cpu_frame_bytes(line_bytes).or_else(|| {
                    let text = std::str::from_utf8(line_bytes).ok()?;
                    serde_json::from_str::<WirePaint>(text).ok().map(WirePaint::into_bytes)
                })
            {
                answers.heard(&rx_link);
                let surfaces = session.surfaces_for_tab(paint.tab_id);
                push_cpu_paint(paint, &surfaces, &cpu_slots, #[cfg(target_os = "linux")] &mut frames, #[cfg(target_os = "linux")] &pools);
                continue;
            }
            let Ok(msg) = EngineMsg::from_json_slice(line_bytes) else { continue };
            answers.heard(&rx_link);
            #[cfg(target_os = "linux")]
            match msg {
                EngineMsg::DmabufPool { tab_id, pool, buffers, width, height, stride, offset, modifier } => {
                    let info = crate::dmabuf::PoolInfo { tab_id, pool, buffers, size: [width, height], stride, offset, modifier };
                    let fds = reader.take_fds(line_at);
                    pools.settle(|p| p.add(info, fds));
                    continue;
                }
                EngineMsg::DmabufFrame { tab_id, frame_id, pool, slot } => {
                    cpu_slots.clear_fallback_pool();
                    frames.step(crate::dmabuf::Frames::Dmabuf);
                    let surface = session.surface_for_tab(tab_id);
                    let target = surface.as_ref().filter(|s| s.allows_gpu_frame());
                    let mut accepted = false;
                    pools.settle(|p| { accepted = p.show(target, tab_id, frame_id, pool, slot); None });
                    if accepted { paint_event(PaintEvent::Frame); }
                    continue;
                }
                EngineMsg::TabClosed { tab_id } => pools.settle(|p| p.close(tab_id)),
                _ => {}
            }
            match msg {
                EngineMsg::SharedFrame { tab_id, frame_id, width, height, texture, release_fence } => {
                    cpu_slots.clear_fallback_pool();
                    paint_event(PaintEvent::Frame);
                    let surfaces = session.surfaces_for_tab(tab_id);
                    push_shared(&surfaces, tab_id, frame_id, width, height, texture, release_fence);
                }
                EngineMsg::CpuFrame { tab_id, frame_id, width, height, bgra_b64, downscaled } => {
                    let paint = WirePaintBytes { tab_id, frame_id, width, height, bgra_b64: bgra_b64.as_bytes(), downscaled };
                    let surfaces = session.surfaces_for_tab(tab_id);
                    push_cpu_paint(paint, &surfaces, &cpu_slots, #[cfg(target_os = "linux")] &mut frames, #[cfg(target_os = "linux")] &pools);
                }
                EngineMsg::CpuShmRequest { tab_id, request_id, width, height, format } => {
                    let surfaces = session.surfaces_for_tab(tab_id);
                    cpu_slots.on_request(&surfaces, tab_id, request_id, width, height, format);
                }
                EngineMsg::CpuShmFrame { tab_id, generation, slot, seq, predecessor, width, height, stride, format, full, dirty_rects } => {
                    let surfaces = session.surfaces_for_tab(tab_id);
                    if cpu_slots.on_frame(&surfaces, tab_id, generation, slot, seq, predecessor, width, height, stride, format, full, &dirty_rects) {
                        paint_event(PaintEvent::Frame);
                        #[cfg(target_os = "linux")]
                        {
                            frames.step(crate::dmabuf::Frames::Bgra);
                            pools.settle(|p| p.forget(tab_id));
                            pools.settle(|p| { p.ack_bgra(tab_id, seq); None });
                        }
                    }
                }
                EngineMsg::CpuShmRelease { tab_id, generation } => cpu_slots.on_release(tab_id, generation),
                EngineMsg::PreviewCredit { req_id, bytes, cancel } => session.on_preview_credit(req_id, bytes as usize, cancel),
                other => {
                    match &other {
                        EngineMsg::Ready { cpu_shm_version, .. } => cpu_slots.on_ready(*cpu_shm_version),
                        EngineMsg::TabClosed { tab_id } => cpu_slots.on_tab_closed(*tab_id),
                        _ => {}
                    }
                    session.dispatch_engine_msg(other);
                }
            }
        }
        session.on_rx_exit();
        cpu_slots.clear_all();
        answers.end();
        #[cfg(target_os = "macos")]
        drop(mach_receiver);
    }).ok();
    WireResult::Attached
}