//! The engine's socket (Unix domain, AF_UNIX on Windows too), launch and framing threads.

mod answers;
mod cpu_slots;
#[cfg(not(target_os = "linux"))]
mod line;
#[allow(unsafe_code)]
mod os_proc;
mod paint;
mod proc;

pub(crate) use cpu_slots::SharedCpuSlots;
pub(crate) use paint::{PaintEvent, paint_event};
pub(crate) use os_proc::SidecarId;
pub(crate) use proc::{kill_sidecar, spawn_and_attach, wait_exit_or_kill};

use std::collections::HashMap;
#[cfg(not(target_os = "linux"))]
use std::io::BufReader;
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
#[cfg(not(target_os = "linux"))]
use std::time::Duration;

use rune::Waker;
#[cfg(not(target_os = "linux"))]
use rune::time::Instant;

use crate::engine_log;
use crate::frame::TabSurface;
use crate::installer::{Ended, EngineStatus, Fault};
use crate::machine::{ConnectOrigin, EarlyOpensMap, EngineEffect, EngineEvent, SharedEngine, TxState};
use crate::protocol::{EngineMsg, HostMsg};

use answers::{Answers, expects_answer};
#[cfg(not(target_os = "linux"))]
use line::{BoundedLine, read_bounded_wire_line};
use paint::{WirePaint, WirePaintBytes, parse_cpu_frame_bytes, push_shared};

#[cfg(unix)]
pub(crate) use std::os::unix::net::UnixStream;
#[cfg(windows)]
pub(crate) use uds_windows::UnixStream;

/// Each tab's surface by tab id, which frames are pushed to off the UI thread.
pub(crate) type Surfaces = Arc<Mutex<HashMap<u64, TabSurface>>>;

/// What the app shares with the threads that talk to its engine.
#[derive(Clone)]
pub(crate) struct Link {
    pub generation: u64,
    pub shared: Arc<Mutex<SharedEngine>>,
    pub inbox_tx: Sender<(u64, EngineMsg)>,
    pub surfaces: Surfaces,
    pub waker: Option<Waker>,
    /// Its socket, removed once it's gone, so the next connect starts a new engine instead of
    /// reaching the old one while Windows still ends it.
    pub sock: PathBuf,
    /// Profile directory holding `debug.log`, `engine-host.log`, and `engine-stderr.log`.
    pub profile: Option<PathBuf>,
    /// In-memory tail of this spawned engine's stderr (populated on spawn; `None` for reused sockets).
    pub stderr: Option<engine_log::StderrTail>,
    /// The tabs that waited when the connect began, by id: sent the moment the engine is
    /// connected, behind Hello, without waiting for the app's next turn.
    pub opens: Vec<(u64, HostMsg)>,
    /// Verified `<id>:<sha256>:<dir>` specs passed as `--extension` arguments when spawning.
    pub extension_args: Vec<String>,
    pub profile_permissions: Vec<crate::prompts::SiteDecision>,
    pub preview_chunk_budget: Arc<crate::preview::PreviewChunkBudget>,
    /// True when the host window settled on software presentation (`SoftwareCpu` / `SoftwareGpu`)
    /// and negotiates `--cpu-frames` at engine launch.
    pub software_frames: bool,
    /// Shared pure-CPU `Pixels` toggle inherited by surfaces recreated on `TabList` reconnect.
    pub cpu_pixels_mode: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(target_os = "linux")]
    pub dmabuf_pools: Arc<Mutex<Option<Arc<crate::dmabuf::SharedPools>>>>,
    pub cpu_slots: Arc<Mutex<Option<Arc<SharedCpuSlots>>>>,
}

impl Link {
    pub(crate) fn current(&self) -> bool {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner).is_current(self.generation)
    }

    fn step_wake(&self, event: EngineEvent) {
        let effect = self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(event);
        if matches!(effect, EngineEffect::Wake) {
            self.wake();
        }
    }

    pub(crate) fn set(&self, status: EngineStatus) {
        self.step_wake(EngineEvent::LinkStatus { generation: self.generation, status });
    }

    fn mark_hung(&self) {
        self.step_wake(EngineEvent::Hung { generation: self.generation });
    }

    fn recover_hung(&self) {
        self.step_wake(EngineEvent::Recovered { generation: self.generation });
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

/// The engine went away on its own (the app's `shutdown_sidecar` transitions out of `Connected`
/// first): the pane says so, and the next page command starts one fresh engine (Retry does too).
/// Returns whether the transition applied for `link`'s generation.
pub(super) fn lost(link: &Link, ended: Option<Ended>) -> bool {
    if !link.current() {
        return false;
    }
    let fault = if matches!(ended, Some(Ended::Code(code)) if proc::out_of_memory(code)) {
        Fault::OutOfMemory
    } else {
        Fault::Stopped { ended, stderr: link.stderr.as_ref().and_then(engine_log::StderrTail::brief) }
    };
    let effect = link.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::Lost {
        generation: link.generation,
        fault: fault.clone(),
    });
    if !matches!(effect, EngineEffect::IdleLost | EngineEffect::RetryFresh)
        && let Some(ended) = ended
    {
        eprintln!("browser engine: ended with {ended}");
    }
    let ended_label = || ended.map_or_else(|| "none".to_owned(), |e| e.to_string());
    let remove_sock = match effect {
        EngineEffect::RetryFresh => {
            engine_log::log(
                link.profile.as_deref(),
                &format!("gen={} retry-fresh (reused socket closed before ready)", link.generation),
            );
            true
        }
        EngineEffect::IdleLost => {
            engine_log::log(link.profile.as_deref(), &format!("gen={} idle-exit", link.generation));
            true
        }
        EngineEffect::LostFirst => {
            engine_log::log(
                link.profile.as_deref(),
                &format!("gen={} lost fault={fault} ended={}{}", link.generation, ended_label(), link.stderr_suffix()),
            );
            rune::marks::mark("browser.engine.lost");
            true
        }
        EngineEffect::Wake => {
            engine_log::log(
                link.profile.as_deref(),
                &format!("gen={} lost-update fault={fault} ended={}", link.generation, ended_label()),
            );
            false
        }
        _ => return false,
    };
    if remove_sock {
        std::fs::remove_file(&link.sock).ok();
    }
    link.wake();
    true
}

/// Outcome of attaching a connected `UnixStream` to [`SharedEngine`] (`Attached`, `Stale` when
/// `link.generation` was superseded, or `Failed` when `try_clone` failed and reported via `lost`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireResult { Attached, Stale, Failed }

pub(crate) fn wire_stream(
    stream: UnixStream,
    mach_service: Option<String>,
    link: &Link,
    origin: ConnectOrigin,
    sidecar: Option<SidecarId>,
    spawned_pid: Option<u32>,
) -> WireResult {
    #[cfg(windows)]
    let peer_process = cpu_slots::resolve_verified_peer_process(&stream, spawned_pid);
    #[cfg(not(windows))]
    let _ = spawned_pid;
    let Ok(reader_stream) = stream.try_clone() else {
        drop(stream);
        return if lost(link, None) { WireResult::Failed } else { WireResult::Stale };
    };
    let (tx, rx) = mpsc::channel::<HostMsg>();
    tx.send(HostMsg::Hello {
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
    let mut early = EarlyOpensMap::new();
    for (id, open) in &link.opens {
        let is_agent = matches!(open, HostMsg::OpenTab { agent_driven: true, .. });
        if let HostMsg::OpenTab { url, width_pt, height_pt, scale, .. } = open {
            early.insert(*id, (url.clone(), (*width_pt, *height_pt, *scale)));
        }
        tx.send(open.clone()).ok();
        if is_agent {
            tx.send(HostMsg::SetAgentDriven { tab_id: *id, agent_driven: true }).ok();
        }
    }
    let rx_tx = tx.clone();
    #[cfg(target_os = "linux")]
    let frames_tx = rx_tx.clone();
    #[cfg(unix)]
    let pending_grant_fds: cpu_slots::PendingGrantFds = Arc::default();
    #[cfg(unix)]
    let tx_grant_fds = pending_grant_fds.clone();
    let tx_done = Arc::new((Mutex::new(TxState::Running), Condvar::new()));
    let attached = link.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::Attach {
        generation: link.generation,
        origin,
        sock: link.sock.clone(),
        outbox: tx,
        tx_done: tx_done.clone(),
        sidecar,
        early,
    });
    if matches!(attached, EngineEffect::Rejected) {
        return WireResult::Stale;
    }
    link.wake();

    let answers = Arc::new(Answers::default());
    let (watched, watcher) = (answers.clone(), link.clone());
    std::thread::Builder::new().name("rune-browser-answers".into()).spawn(move || watched.watch(&watcher)).ok();

    let asked = answers.clone();
    let chunk_budget = link.preview_chunk_budget.clone();
    let tx_gen = link.generation;
    struct TxDoneGuard {
        done: crate::machine::TxDone,
        shutdown_sent: bool,
    }
    impl Drop for TxDoneGuard {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.done;
            *lock.lock().unwrap_or_else(PoisonError::into_inner) =
                if self.shutdown_sent { TxState::ShutdownSent } else { TxState::Ended };
            cvar.notify_all();
        }
    }
    let tx_done_err = tx_done.clone();
    let tx_spawn = std::thread::Builder::new()
        .name("rune-browser-tx".into())
        .spawn(move || {
            let mut tx_guard = TxDoneGuard { done: tx_done, shutdown_sent: false };
            const MAX_TX_BATCH: usize = 64;
            const TX_BATCH_INIT_CAP: usize = 16;
            const TX_BUF_CAP: usize = 8 * 1024;
            const TX_SHRINK_ABOVE: usize = 64 * 1024;
            let mut writer = stream;
            let mut batch: Vec<HostMsg> = Vec::with_capacity(TX_BATCH_INIT_CAP);
            let mut raw_buf: Vec<u8> = Vec::with_capacity(TX_BUF_CAP);
            while let Ok(first) = rx.recv() {
                let mut is_shutdown = matches!(first, HostMsg::Shutdown);
                batch.push(first);
                while !is_shutdown && batch.len() < MAX_TX_BATCH {
                    let Ok(next) = rx.try_recv() else { break };
                    if let (
                        Some(HostMsg::Resize { tab_id: prev_id, .. }),
                        HostMsg::Resize { tab_id: next_id, .. },
                    ) = (batch.last(), &next)
                        && *prev_id == *next_id
                    {
                        if let Some(slot) = batch.last_mut() {
                            *slot = next;
                        }
                        continue;
                    }
                    is_shutdown = matches!(next, HostMsg::Shutdown);
                    batch.push(next);
                }
                raw_buf.clear();
                let mut needs_answer = false;
                #[cfg(unix)]
                let mut write_failed = false;
                for msg in batch.drain(..) {
                    #[cfg(unix)]
                    if let HostMsg::CpuShmGrant { tab_id, generation, slots, .. } = &msg {
                        if !raw_buf.is_empty() {
                            if writer.write_all(&raw_buf).is_err() || writer.flush().is_err() {
                                write_failed = true;
                                break;
                            }
                            if needs_answer {
                                asked.ask();
                                needs_answer = false;
                            }
                            raw_buf.clear();
                        }
                        let fds = tx_grant_fds
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&(*tab_id, *generation))
                            .unwrap_or_default();
                        if fds.len() == *slots as usize
                            && let Ok(mut grant_line) = serde_json::to_vec(&msg)
                        {
                            grant_line.push(b'\n');
                            if cpu_slots::write_with_fds(&writer, &grant_line, &fds).is_err()
                                || writer.flush().is_err()
                            {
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
                if write_failed {
                    break;
                }
                if batch.capacity() > MAX_TX_BATCH {
                    batch.shrink_to(TX_BATCH_INIT_CAP);
                }
                if !raw_buf.is_empty() {
                    if writer.write_all(&raw_buf).is_err() || writer.flush().is_err() {
                        break;
                    }
                    if needs_answer {
                        asked.ask();
                    }
                }
                raw_buf.clear();
                if raw_buf.capacity() > TX_SHRINK_ABOVE {
                    raw_buf.shrink_to(TX_BUF_CAP);
                }
                if is_shutdown {
                    tx_guard.shutdown_sent = true;
                    break;
                }
            }
            #[cfg(unix)]
            tx_grant_fds.lock().unwrap_or_else(PoisonError::into_inner).clear();
            chunk_budget.reset_generation(tx_gen);
            asked.end();
        });
    if tx_spawn.is_err() {
        let (lock, cvar) = &*tx_done_err;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = TxState::Ended;
        cvar.notify_all();
    }

    let link = link.clone();
    std::thread::Builder::new()
        .name("rune-browser-rx".into())
        .spawn(move || {
            #[cfg(target_os = "linux")]
            let mut reader = crate::fd_lines::FdLines::new(reader_stream);
            #[cfg(not(target_os = "linux"))]
            let mut reader = BufReader::new(reader_stream);
            #[cfg(target_os = "linux")]
            let (pools, mut frames) = (
                Arc::new(crate::dmabuf::SharedPools::new(crate::dmabuf::Pools::new(frames_tx))),
                crate::dmabuf::Frames::None,
            );
            #[cfg(target_os = "linux")]
            {
                let mut slot = link.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner);
                let prev = slot.replace(pools.clone());
                drop(slot);
                drop(prev);
            }
            let cpu_slots = Arc::new(SharedCpuSlots::new(
                rx_tx,
                #[cfg(unix)]
                pending_grant_fds,
                #[cfg(windows)]
                peer_process,
            ));
            {
                let mut slot = link.cpu_slots.lock().unwrap_or_else(PoisonError::into_inner);
                let prev = slot.replace(cpu_slots.clone());
                drop(slot);
                drop(prev);
            }
            #[cfg(not(target_os = "linux"))]
            let (mut raw_buf, mut last_large_at) = (Vec::<u8>::new(), Option::<Instant>::None);
            loop {
                #[cfg(target_os = "linux")]
                let (line_bytes, line_at) = {
                    let Ok((bytes, at)) = reader.read_line_bytes() else { break };
                    if bytes.is_empty() || !link.current() { break; }
                    (bytes, at)
                };
                #[cfg(not(target_os = "linux"))]
                let line_bytes: &[u8] = {
                    const SHRINK_IDLE: Duration = Duration::from_secs(5);
                    if raw_buf.len() > 64 * 1024 {
                        last_large_at = Some(Instant::now());
                    }
                    let idle = last_large_at.is_none_or(|t| t.elapsed() >= SHRINK_IDLE);
                    raw_buf.clear();
                    if idle {
                        if raw_buf.capacity() > 256 * 1024 { raw_buf.shrink_to(64 * 1024); }
                        last_large_at = None;
                    }
                    match read_bounded_wire_line(&mut reader, &mut raw_buf) {
                        BoundedLine::Line => {
                            if !link.current() { break; }
                        }
                        BoundedLine::Oversized => {
                            if !link.current() { break; }
                            continue;
                        }
                        BoundedLine::Eof => break,
                    }
                    raw_buf.as_slice()
                };
                if line_bytes.starts_with(b"{\"type\":\"cpu_frame\",")
                    && let Some(paint) = parse_cpu_frame_bytes(line_bytes).or_else(|| {
                        serde_json::from_slice::<WirePaint>(line_bytes).ok().map(WirePaint::into_bytes)
                    })
                {
                    answers.heard(&link);
                    #[cfg(target_os = "linux")]
                    {
                        let (tab_id, frame_id) = (paint.tab_id, paint.frame_id);
                        frames.step(crate::dmabuf::Frames::Bgra);
                        pools.settle(|p| p.forget(tab_id));
                        if paint.push(&link.surfaces) {
                            pools.settle(|p| {
                                p.ack_bgra(tab_id, frame_id);
                                None
                            });
                        }
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        let _ = paint.push(&link.surfaces);
                    }
                    continue;
                }
                let Ok(msg) = serde_json::from_slice::<EngineMsg>(line_bytes) else { continue };
                answers.heard(&link);
                #[cfg(target_os = "linux")]
                match msg {
                    EngineMsg::DmabufPool { tab_id, pool, buffers, width, height, stride, offset, modifier } => {
                        let info = crate::dmabuf::PoolInfo { tab_id, pool, buffers, size: [width, height], stride, offset, modifier };
                        let fds = reader.take_fds(line_at);
                        pools.settle(|p| p.add(info, fds));
                        continue;
                    }
                    EngineMsg::DmabufFrame { tab_id, frame_id, pool, slot } => {
                        frames.step(crate::dmabuf::Frames::Dmabuf);
                        let surface = link.surfaces.lock().unwrap_or_else(PoisonError::into_inner).get(&tab_id).cloned();
                        let target = surface.as_ref().filter(|s| s.allows_gpu_frame());
                        let mut accepted = false;
                        pools.settle(|p| {
                            accepted = p.show(target, tab_id, frame_id, pool, slot);
                            None
                        });
                        if accepted {
                            paint_event(PaintEvent::Frame);
                        }
                        continue;
                    }
                    EngineMsg::TabClosed { tab_id } => pools.settle(|p| p.close(tab_id)),
                    _ => {}
                }
                match msg {
                    EngineMsg::SharedFrame { tab_id, frame_id, width, height, texture, release_fence } => {
                        paint_event(PaintEvent::Frame);
                        push_shared(&link.surfaces, tab_id, frame_id, width, height, texture, release_fence);
                        continue;
                    }
                    EngineMsg::CpuFrame { tab_id, frame_id, width, height, bgra_b64, downscaled } => {
                        let paint = WirePaintBytes {
                            tab_id,
                            frame_id,
                            width,
                            height,
                            bgra_b64: bgra_b64.as_bytes(),
                            downscaled,
                        };
                        #[cfg(target_os = "linux")]
                        {
                            frames.step(crate::dmabuf::Frames::Bgra);
                            pools.settle(|p| p.forget(tab_id));
                            if paint.push(&link.surfaces) {
                                pools.settle(|p| {
                                    p.ack_bgra(tab_id, frame_id);
                                    None
                                });
                            }
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            let _ = paint.push(&link.surfaces);
                        }
                        continue;
                    }
                    EngineMsg::CpuShmRequest { tab_id, request_id, width, height, format } => {
                        cpu_slots.on_request(&link.surfaces, tab_id, request_id, width, height, format);
                        continue;
                    }
                    EngineMsg::CpuShmFrame {
                        tab_id,
                        generation,
                        slot,
                        seq,
                        predecessor,
                        width,
                        height,
                        stride,
                        format,
                        full,
                        dirty_rects,
                    } => {
                        if cpu_slots.on_frame(
                            &link.surfaces,
                            tab_id,
                            generation,
                            slot,
                            seq,
                            predecessor,
                            width,
                            height,
                            stride,
                            format,
                            full,
                            &dirty_rects,
                        ) {
                            paint_event(PaintEvent::Frame);
                            #[cfg(target_os = "linux")]
                            {
                                frames.step(crate::dmabuf::Frames::Bgra);
                                pools.settle(|p| p.forget(tab_id));
                                pools.settle(|p| {
                                    p.ack_bgra(tab_id, seq);
                                    None
                                });
                            }
                        }
                        continue;
                    }
                    EngineMsg::CpuShmRelease { tab_id, generation } => {
                        cpu_slots.on_release(tab_id, generation);
                        continue;
                    }
                    EngineMsg::PreviewCredit { req_id, bytes, cancel } => {
                        link.preview_chunk_budget.on_credit(link.generation, req_id, bytes as usize, cancel);
                        continue;
                    }
                    ref other => match other {
                        EngineMsg::Ready { preview_credit, os_sandbox, cpu_shm_version, .. } => {
                            cpu_slots.on_ready(*cpu_shm_version);
                            engine_log::log(
                                link.profile.as_deref(),
                                &format!(
                                    "gen={} ready os_sandbox={os_sandbox} cpu_shm_v={cpu_shm_version}",
                                    link.generation,
                                ),
                            );
                            link.preview_chunk_budget.set_credit_enabled(link.generation, *preview_credit);
                        }
                        EngineMsg::PreviewFetch { req_id, tab_id, .. } => {
                            link.preview_chunk_budget.on_fetch(link.generation, *req_id, *tab_id);
                        }
                        EngineMsg::TabClosed { tab_id } => {
                            cpu_slots.on_tab_closed(*tab_id);
                            link.preview_chunk_budget.cancel_tab(*tab_id);
                        }
                        EngineMsg::TabList { tabs } => {
                            let mut surfaces = link.surfaces.lock().unwrap_or_else(PoisonError::into_inner);
                            for tab in tabs {
                                surfaces
                                    .entry(tab.tab_id)
                                    .or_insert_with(|| TabSurface::with_cpu_pixels_mode(link.cpu_pixels_mode.clone()));
                            }
                        }
                        _ => {}
                    },
                }
                link.inbox_tx.send((link.generation, msg)).ok();
                link.wake();
            }
            #[cfg(target_os = "linux")]
            {
                let mut slot = link.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner);
                let retired = if slot.as_ref().is_some_and(|p| Arc::ptr_eq(p, &pools)) {
                    slot.take()
                } else {
                    None
                };
                drop(slot);
                drop(retired);
            }
            {
                let mut slot = link.cpu_slots.lock().unwrap_or_else(PoisonError::into_inner);
                let retired = if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cpu_slots)) {
                    slot.take()
                } else {
                    None
                };
                drop(slot);
                drop(retired);
            }
            cpu_slots.clear_all();
            link.preview_chunk_budget.reset_generation(link.generation);
            answers.end();
            lost(&link, None);
        })
        .ok();
    WireResult::Attached
}
