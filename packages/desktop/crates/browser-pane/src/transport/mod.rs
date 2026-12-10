//! The engine's socket (Unix domain, AF_UNIX on Windows too), launch and framing threads.

mod proc;

pub(crate) use proc::{kill_pid, spawn_and_attach};

use std::collections::HashMap;
#[cfg(not(target_os = "linux"))]
use std::io::{BufRead, BufReader};
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use rune::Waker;
use rune::time::Instant;

use crate::engine_log;
use crate::frame::{self, TabSurface};
use crate::installer::{Ended, EngineStatus, Fault};
use crate::machine::{ConnectOrigin, EarlyOpensMap, EngineEffect, EngineEvent, SharedEngine};
use crate::protocol::{EngineMsg, HostMsg};

#[cfg(unix)]
pub(crate) use std::os::unix::net::UnixStream;
#[cfg(windows)]
pub(crate) use uds_windows::UnixStream;

/// Each tab's surface by tab id, which frames are pushed to off the UI thread.
pub(crate) type Surfaces = Arc<Mutex<HashMap<u64, TabSurface>>>;

/// How long a freshly attached engine may take to finish `CefRuntime::initialize()` and send
/// its first `EngineMsg::Ready`.
const CONNECT_DEADLINE: Duration = Duration::from_secs(30);

/// How long an already-ready engine may take to answer a request before the pane says it isn't
/// responding. Any message at all is an answer.
const ANSWER_DEADLINE: Duration = Duration::from_secs(5);

/// What the app shares with the threads that talk to its engine.
#[derive(Clone)]
pub(crate) struct Link {
    pub generation: u64,
    pub shared: Arc<Mutex<SharedEngine>>,
    pub inbox_tx: Sender<EngineMsg>,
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
    #[cfg(target_os = "linux")]
    pub dmabuf_pools: Arc<Mutex<Option<Arc<Mutex<crate::dmabuf::Pools>>>>>,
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
/// first): the pane says so, and Retry starts it again. Returns whether the transition applied for
/// `link`'s generation.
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

/// Whether the engine answers `msg` with a message of its own soon.
fn expects_answer(msg: &HostMsg) -> bool {
    matches!(
        msg,
        HostMsg::Hello { .. }
            | HostMsg::OpenTab { .. }
            | HostMsg::Navigate { .. }
            | HostMsg::Reload { .. }
            | HostMsg::CdpCall { .. }
            | HostMsg::SiteCookies { .. }
            | HostMsg::ClearSite { .. }
            | HostMsg::ListExtensions { .. }
            | HostMsg::UninstallExtension { .. }
            | HostMsg::ReloadExtension { .. }
            | HostMsg::ClickExtension { .. }
    )
}

/// Pending-answer deadline state for one sidecar socket connection.
#[derive(Clone, Copy, Default)]
enum AskState {
    #[default]
    BeforeHello,
    Connecting { since: Instant },
    Idle,
    Waiting { since: Instant },
    Hung,
    Over,
}

enum AskEvent {
    Asked(Instant),
    Heard,
    DeadlinePassed,
    Ended,
}

enum AskEffect {
    None,
    Notify,
    RecoverAndNotify,
    MarkHung { startup: bool },
}

impl AskState {
    fn step(&mut self, event: AskEvent) -> AskEffect {
        match (*self, event) {
            (Self::BeforeHello, AskEvent::Asked(since)) => {
                *self = Self::Connecting { since };
                AskEffect::Notify
            }
            (Self::Connecting { .. } | Self::BeforeHello | Self::Waiting { .. }, AskEvent::Heard) => {
                *self = Self::Idle;
                AskEffect::Notify
            }
            (Self::Connecting { .. }, AskEvent::DeadlinePassed) => {
                *self = Self::Hung;
                AskEffect::MarkHung { startup: true }
            }
            (Self::Idle, AskEvent::Asked(since)) => {
                *self = Self::Waiting { since };
                AskEffect::Notify
            }
            (Self::Hung, AskEvent::Heard) => {
                *self = Self::Idle;
                AskEffect::RecoverAndNotify
            }
            (Self::Waiting { .. }, AskEvent::DeadlinePassed) => {
                *self = Self::Hung;
                AskEffect::MarkHung { startup: false }
            }
            (_, AskEvent::Ended) => {
                *self = Self::Over;
                AskEffect::Notify
            }
            _ => AskEffect::None,
        }
    }
}

#[derive(Default)]
struct Answers {
    state: Mutex<AskState>,
    changed: Condvar,
}

impl Answers {
    fn ask(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let eff = state.step(AskEvent::Asked(Instant::now()));
        if matches!(eff, AskEffect::Notify) {
            self.changed.notify_all();
        }
    }

    /// Any message answers; one after the pane said the engine isn't responding takes that back.
    fn heard(&self, link: &Link) {
        let effect = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let effect = state.step(AskEvent::Heard);
            if matches!(effect, AskEffect::Notify | AskEffect::RecoverAndNotify) {
                self.changed.notify_all();
            }
            effect
        };
        if matches!(effect, AskEffect::RecoverAndNotify) {
            engine_log::log(link.profile.as_deref(), &format!("gen={} recovered-from-hung", link.generation));
            link.recover_hung();
        }
    }

    fn end(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.step(AskEvent::Ended);
        self.changed.notify_all();
    }

    /// Sleeps until a request is asked, then until it's answered or its deadline passes.
    fn watch(&self, link: &Link) {
        loop {
            let (startup, deadline) = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    let (since, deadline) = match *state {
                        AskState::Over => return,
                        AskState::BeforeHello | AskState::Idle | AskState::Hung => {
                            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
                            continue;
                        }
                        AskState::Connecting { since } => (since, CONNECT_DEADLINE),
                        AskState::Waiting { since } => (since, ANSWER_DEADLINE),
                    };
                    let left = deadline.saturating_sub(since.elapsed());
                    if !left.is_zero() {
                        state = self.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
                        continue;
                    }
                    if let AskEffect::MarkHung { startup } = state.step(AskEvent::DeadlinePassed) {
                        break (startup, deadline);
                    }
                }
            };
            engine_log::log(
                link.profile.as_deref(),
                &format!(
                    "gen={} hung stage={} deadline={}s{}",
                    link.generation,
                    if startup { "connecting" } else { "ready" },
                    deadline.as_secs(),
                    link.stderr_suffix(),
                ),
            );
            rune::marks::mark("browser.engine.hung");
            link.mark_hung();
        }
    }
}

/// Outcome of attaching a connected `UnixStream` to [`SharedEngine`] (`Attached`, `Stale` when
/// `link.generation` was superseded, or `Failed` when `try_clone` failed and reported via `lost`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireResult { Attached, Stale, Failed }

pub(crate) fn wire_stream(stream: UnixStream, mach_service: Option<String>, link: &Link, origin: ConnectOrigin) -> WireResult {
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
    #[cfg(target_os = "linux")]
    let frames_tx = tx.clone();
    let attached = link.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::Attach {
        generation: link.generation,
        origin,
        sock: link.sock.clone(),
        outbox: tx,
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
    std::thread::Builder::new()
        .name("rune-browser-tx".into())
        .spawn(move || {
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
                for msg in batch.drain(..) {
                    let mark = raw_buf.len();
                    if serde_json::to_writer(&mut raw_buf, &msg).is_ok() {
                        raw_buf.push(b'\n');
                        needs_answer |= expects_answer(&msg);
                    } else {
                        raw_buf.truncate(mark);
                    }
                }
                if batch.capacity() > MAX_TX_BATCH {
                    batch.shrink_to(TX_BATCH_INIT_CAP);
                }
                if !raw_buf.is_empty() {
                    if writer.write_all(&raw_buf).is_err() {
                        break;
                    }
                    writer.flush().ok();
                    if needs_answer {
                        asked.ask();
                    }
                }
                raw_buf.clear();
                if raw_buf.capacity() > TX_SHRINK_ABOVE {
                    raw_buf.shrink_to(TX_BUF_CAP);
                }
                if is_shutdown {
                    break;
                }
            }
            chunk_budget.reset();
            asked.end();
        })
        .ok();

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
                Arc::new(Mutex::new(crate::dmabuf::Pools::new(frames_tx))),
                crate::dmabuf::Frames::None,
            );
            #[cfg(target_os = "linux")]
            {
                *link.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner) = Some(pools.clone());
            }
            #[cfg(not(target_os = "linux"))]
            let (mut line, mut raw_buf, mut last_large_at) =
                (String::new(), Vec::<u8>::new(), Option::<Instant>::None);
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
                    if line.len() > 64 * 1024 || raw_buf.len() > 64 * 1024 {
                        last_large_at = Some(Instant::now());
                    }
                    let idle = last_large_at.is_none_or(|t| t.elapsed() >= SHRINK_IDLE);
                    line.clear();
                    raw_buf.clear();
                    if idle {
                        if line.capacity() > 256 * 1024 { line.shrink_to(64 * 1024); }
                        if raw_buf.capacity() > 256 * 1024 { raw_buf.shrink_to(64 * 1024); }
                        last_large_at = None;
                    }
                    match read_bounded_wire_line(&mut reader, &mut raw_buf, &mut line) {
                        BoundedLine::Line => {
                            if !link.current() { break; }
                        }
                        BoundedLine::Oversized => {
                            if !link.current() { break; }
                            continue;
                        }
                        BoundedLine::Eof => break,
                    }
                    line.as_bytes()
                };
                if line_bytes.starts_with(b"{\"type\":\"cpu_frame\",")
                    && let Some(paint) = parse_cpu_frame_bytes(line_bytes).or_else(|| {
                        serde_json::from_slice::<WirePaint>(line_bytes).ok().map(WirePaint::into_bytes)
                    })
                {
                    answers.heard(&link);
                    #[cfg(target_os = "linux")]
                    {
                        frames.step(crate::dmabuf::Frames::Bgra);
                        pools.lock().unwrap_or_else(PoisonError::into_inner).forget(paint.tab_id);
                    }
                    paint.push(&link.surfaces);
                    continue;
                }
                let Ok(msg) = serde_json::from_slice::<EngineMsg>(line_bytes) else { continue };
                answers.heard(&link);
                #[cfg(target_os = "linux")]
                match msg {
                    EngineMsg::DmabufPool { tab_id, pool, buffers, width, height, stride, offset, modifier } => {
                        let info = crate::dmabuf::PoolInfo { tab_id, pool, buffers, size: [width, height], stride, offset, modifier };
                        pools.lock().unwrap_or_else(PoisonError::into_inner).add(info, reader.take_fds(line_at));
                        continue;
                    }
                    EngineMsg::DmabufFrame { tab_id, frame_id, pool, slot } => {
                        frames.step(crate::dmabuf::Frames::Dmabuf);
                        paint_event(PaintEvent::Frame);
                        let surface = link.surfaces.lock().unwrap_or_else(PoisonError::into_inner).get(&tab_id).cloned();
                        pools.lock().unwrap_or_else(PoisonError::into_inner).show(surface.as_ref(), tab_id, frame_id, pool, slot);
                        continue;
                    }
                    EngineMsg::TabClosed { tab_id } => pools.lock().unwrap_or_else(PoisonError::into_inner).close(tab_id),
                    _ => {}
                }
                match msg {
                    EngineMsg::SharedFrame { tab_id, frame_id, width, height, texture, release_fence } => {
                        paint_event(PaintEvent::Frame);
                        push_shared(&link.surfaces, tab_id, frame_id, width, height, texture, release_fence);
                        continue;
                    }
                    EngineMsg::CpuFrame { tab_id, frame_id, width, height, bgra_b64 } => {
                        #[cfg(target_os = "linux")]
                        {
                            frames.step(crate::dmabuf::Frames::Bgra);
                            pools.lock().unwrap_or_else(PoisonError::into_inner).forget(tab_id);
                        }
                        WirePaintBytes { tab_id, frame_id, width, height, bgra_b64: bgra_b64.as_bytes() }.push(&link.surfaces);
                        continue;
                    }
                    EngineMsg::PreviewCredit { req_id, bytes, cancel } => {
                        link.preview_chunk_budget.on_credit(req_id, bytes as usize, cancel);
                        continue;
                    }
                    ref other => match other {
                        EngineMsg::Ready { preview_credit, os_sandbox, .. } => {
                            engine_log::log(link.profile.as_deref(), &format!("gen={} ready os_sandbox={os_sandbox}", link.generation));
                            link.preview_chunk_budget.set_credit_enabled(*preview_credit);
                        }
                        EngineMsg::PreviewFetch { req_id, tab_id, .. } => link.preview_chunk_budget.on_fetch(*req_id, *tab_id),
                        EngineMsg::TabClosed { tab_id } => link.preview_chunk_budget.cancel_tab(*tab_id),
                        EngineMsg::TabList { tabs } => {
                            let mut surfaces = link.surfaces.lock().unwrap_or_else(PoisonError::into_inner);
                            for tab in tabs {
                                surfaces.entry(tab.tab_id).or_default();
                            }
                        }
                        _ => {}
                    },
                }
                link.inbox_tx.send(msg).ok();
                link.wake();
            }
            #[cfg(target_os = "linux")]
            {
                let mut slot = link.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner);
                if slot.as_ref().is_some_and(|p| Arc::ptr_eq(p, &pools)) {
                    *slot = None;
                }
            }
            link.preview_chunk_budget.reset();
            answers.end();
            lost(&link, None);
        })
        .ok();
    WireResult::Attached
}

#[derive(serde::Deserialize)]
struct WirePaint<'a> {
    tab_id: u64,
    frame_id: u64,
    width: u32,
    height: u32,
    bgra_b64: &'a str,
}

struct WirePaintBytes<'a> {
    tab_id: u64,
    frame_id: u64,
    width: u32,
    height: u32,
    bgra_b64: &'a [u8],
}

impl<'a> WirePaint<'a> {
    fn into_bytes(self) -> WirePaintBytes<'a> {
        WirePaintBytes {
            tab_id: self.tab_id,
            frame_id: self.frame_id,
            width: self.width,
            height: self.height,
            bgra_b64: self.bgra_b64.as_bytes(),
        }
    }
}

impl WirePaintBytes<'_> {
    fn push(self, surfaces: &Surfaces) {
        let surface = surfaces.lock().unwrap_or_else(PoisonError::into_inner).get(&self.tab_id).cloned();
        if let Some(surface) = surface && let Some(bytes) = decode_frame(self.width, self.height, self.bgra_b64) {
            frame::push_bgra(&surface, self.width, self.height, bytes, self.frame_id);
            paint_event(PaintEvent::Frame);
        }
    }
}

fn take_ascii_u64(input: &[u8]) -> Option<(u64, &[u8])> {
    let digits = input.iter().take_while(|b| b.is_ascii_digit()).count();
    (digits > 0).then_some(())?;
    Some((std::str::from_utf8(&input[..digits]).ok()?.parse::<u64>().ok()?, &input[digits..]))
}

fn take_field<'a>(s: &'a [u8], key: &[u8]) -> Option<(u64, &'a [u8])> {
    take_ascii_u64(s.strip_prefix(key)?)
}

/// Parses the canonical `serde_json` layout emitted by `opencode-browser-engine` for `CpuFrame`
/// without scanning the multi-megabyte base64 payload for escapes (`base64::decode` validates it).
fn parse_cpu_frame_bytes(line: &[u8]) -> Option<WirePaintBytes<'_>> {
    let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    let (tab_id, rest) = take_field(trimmed, b"{\"type\":\"cpu_frame\",\"tab_id\":")?;
    let (frame_id, rest) = take_field(rest, b",\"frame_id\":")?;
    let (width, rest) = take_field(rest, b",\"width\":")?;
    let (height, rest) = take_field(rest, b",\"height\":")?;
    let bgra_b64 = rest.strip_prefix(b",\"bgra_b64\":\"")?.strip_suffix(b"\"}")?;
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let raw_len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    (raw_len > 0 && base64::encoded_len(raw_len, true)? == bgra_b64.len())
        .then_some(WirePaintBytes { tab_id, frame_id, width, height, bgra_b64 })
}

pub(crate) enum PaintEvent { Navigate, Frame }

#[derive(Clone, Copy)]
enum PaintTrace { Start, NavigatedBeforeFirst, AwaitNavigation, AwaitPaint, Complete }

impl PaintTrace {
    fn step(&mut self, event: PaintEvent) -> &'static [&'static str] {
        use PaintTrace::*;
        let (next, marks): (_, &[_]) = match (*self, event) {
            (Start, PaintEvent::Navigate) => (NavigatedBeforeFirst, &[]),
            (Start, PaintEvent::Frame) => (AwaitNavigation, &["browser.page.first_frame"]),
            (NavigatedBeforeFirst, PaintEvent::Frame) => {
                (Complete, &["browser.page.first_frame", "browser.page.painted"])
            }
            (AwaitNavigation, PaintEvent::Navigate) => (AwaitPaint, &[]),
            (AwaitPaint, PaintEvent::Frame) => (Complete, &["browser.page.painted"]),
            _ => return &[],
        };
        *self = next;
        marks
    }
}

pub(crate) fn paint_event(event: PaintEvent) {
    static TRACE: Mutex<PaintTrace> = Mutex::new(PaintTrace::Start);
    let mut trace = TRACE.lock().unwrap_or_else(PoisonError::into_inner);
    for mark in trace.step(event) {
        rune::marks::mark(mark);
    }
}

/// `on_paint` sends one tightly packed, top-down BGRA plane with standard padded base64.
fn decode_frame(width: u32, height: u32, encoded: &[u8]) -> Option<Vec<u8>> {
    let len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if len == 0 || base64::encoded_len(len, true)? != encoded.len() {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(encoded).ok().filter(|b| b.len() == len)
}

#[cfg(windows)]
fn push_shared(surfaces: &Surfaces, tab_id: u64, frame_id: u64, width: u32, height: u32, texture: String, release_fence: String) {
    let surface = surfaces.lock().unwrap_or_else(PoisonError::into_inner).get(&tab_id).cloned();
    if let Some(surface) = surface {
        let frame = rune::native_surface::windows::SharedTexture::named(texture, width, height)
            .release_fence(release_fence, frame_id);
        surface.push_shared(frame, frame_id).ok();
    }
}

#[cfg(not(windows))]
fn push_shared(_: &Surfaces, _: u64, _: u64, _: u32, _: u32, _: String, _: String) {}

#[cfg(not(target_os = "linux"))]
enum BoundedLine {
    Line,
    Oversized,
    Eof,
}

#[cfg(not(target_os = "linux"))]
fn read_bounded_wire_line<R: BufRead>(reader: &mut R, raw: &mut Vec<u8>, out: &mut String) -> BoundedLine {
    const MAX_WIRE_LINE_BYTES: usize = 32 * 1024 * 1024;
    raw.clear();
    let mut oversized = false;
    loop {
        let Ok(avail) = reader.fill_buf() else { return BoundedLine::Eof };
        if avail.is_empty() {
            if raw.is_empty() && !oversized {
                return BoundedLine::Eof;
            }
            break;
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            if !oversized && raw.len() + pos <= MAX_WIRE_LINE_BYTES {
                raw.extend_from_slice(&avail[..pos]);
            } else {
                oversized = true;
            }
            reader.consume(pos + 1);
            break;
        }
        let n = avail.len();
        if !oversized && raw.len() + n <= MAX_WIRE_LINE_BYTES {
            raw.extend_from_slice(avail);
        } else {
            oversized = true;
            raw.clear();
        }
        reader.consume(n);
    }
    if oversized {
        return BoundedLine::Oversized;
    }
    match std::str::from_utf8(raw) {
        Ok(s) => {
            out.push_str(s);
            BoundedLine::Line
        }
        Err(_) => BoundedLine::Oversized,
    }
}