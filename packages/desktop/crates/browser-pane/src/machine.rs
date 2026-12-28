//! Explicit sidecar connection lifecycle state machine for [`crate::client::BrowserHost`].

use std::collections::HashMap;
#[cfg(feature = "engine")]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use crate::installer::EngineStatus;
#[cfg(feature = "engine")]
use crate::transport::SidecarId;
use crate::protocol::HostMsg;

/// Bit flags stored in the low 3 bits of [`EngineProbe`]'s packed `AtomicU64`.
const PROBE_CONNECTED: u64 = 1 << 0;
const PROBE_READY: u64 = 1 << 1;
const PROBE_NEEDS_FRESH: u64 = 1 << 2;
const PROBE_SEQ_SHIFT: u32 = 3;
/// 61-bit monotonic `status_seq` mask so `SharedEngine::status_seq()` and `EngineProbe` stay exact.
const STATUS_SEQ_MASK: u64 = (1u64 << (64 - PROBE_SEQ_SHIFT)) - 1;

/// Lock-free snapshot of [`SharedEngine`]'s hot poll status flags and monotonic transition sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EngineProbeSnapshot {
    pub(crate) status_seq: u64,
    pub(crate) connected: bool,
    pub(crate) ready: bool,
    pub(crate) needs_fresh: bool,
}

/// Packed `AtomicU64` mirror of [`SharedEngine`] plus monotonic renderer-disconnect epoch, updated
/// with `Ordering::Release` under its mutex and read with `Ordering::Acquire` on lock-free polls.
#[derive(Clone)]
pub(crate) struct EngineProbe(Arc<(AtomicU64, AtomicU64)>);

impl EngineProbe {
    fn new(packed: u64) -> Self { Self(Arc::new((AtomicU64::new(packed), AtomicU64::new(0)))) }
    #[inline] fn store(&self, packed: u64) { self.0.0.store(packed, Ordering::Release); }
    #[inline] fn bump_renderer_epoch(&self) { self.0.1.fetch_add(1, Ordering::Release); }
    #[inline] pub(crate) fn renderer_epoch(&self) -> u64 { self.0.1.load(Ordering::Acquire) }
    #[inline] pub(crate) fn status_seq(&self) -> u64 { self.0.0.load(Ordering::Acquire) >> PROBE_SEQ_SHIFT }

    #[inline]
    pub(crate) fn load(&self) -> EngineProbeSnapshot {
        let raw = self.0.0.load(Ordering::Acquire);
        EngineProbeSnapshot {
            status_seq: raw >> PROBE_SEQ_SHIFT,
            connected: (raw & PROBE_CONNECTED) != 0,
            ready: (raw & PROBE_READY) != 0,
            needs_fresh: (raw & PROBE_NEEDS_FRESH) != 0,
        }
    }
}

/// Tabs a connect sent itself, by id: the address and size (width, height in points, scale)
/// each opened at.
#[cfg(feature = "engine")]
pub(crate) type EarlyOpensMap = HashMap<u64, (String, (f32, f32, f32))>;

/// Final write outcome of `rune-browser-tx` so `shutdown_sidecar` knows whether `Shutdown`
/// reached the socket or failed/stalled.
#[cfg(feature = "engine")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TxState { #[default] Running, ShutdownSent, Ended }

/// Signaled by `rune-browser-tx` once the writer thread finishes flushing or exits.
#[cfg(feature = "engine")]
pub(crate) type TxDone = Arc<(std::sync::Mutex<TxState>, std::sync::Condvar)>;

/// Stage a connected engine was in before it stopped answering (`LiveStage::Hung`).
#[cfg(feature = "engine")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HungBefore {
    Connecting,
    Ready,
}

/// Whether a live socket connection reused a pre-existing socket or spawned a fresh engine.
#[cfg(feature = "engine")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectOrigin {
    Reused,
    Spawned,
}

/// Lifecycle of a live socket connection to the sidecar engine.
#[cfg(feature = "engine")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveStage {
    /// Socket attached (`Hello` queued), waiting for `EngineMsg::Ready`.
    Connecting,
    /// `EngineMsg::Ready` received.
    Ready,
    /// No answer within `CONNECT_DEADLINE` / `ANSWER_DEADLINE`; a late message restores `before`.
    Hung { before: HungBefore },
}

/// Phase of the engine sidecar connection protected by [`crate::client::BrowserHost::shared`].
///
/// Replaces separate `status`, `outbox`, `engine` (PID), `early`, and `conn_gen` primitives so
/// a disconnected host cannot carry a live outbox or unconsumed early opens, can retain a child
/// PID only in `HungDetached` (until the process exits or Retry kills it), and a stale connection
/// generation cannot overwrite a newer one.
pub(crate) enum EnginePhase {
    /// No live outbox: absent, downloading, spawning before attach, lost/failed, shut down, or a
    /// mock preview tab (`EngineStatus::Ready` without a sidecar).
    Disconnected(EngineStatus),
    /// A pre-existing socket closed before answering `Ready` (the old engine was shutting down).
    /// Reports `EngineStatus::Connecting` so the UI never flickers to `Failed`; the next `poll()`
    /// spawns one fresh engine without reusing that socket.
    #[cfg(feature = "engine")]
    RetryFresh,
    /// Disconnected via `Shutdown` or `Unprepare` while hung, with our spawned child process still
    /// potentially alive until its watcher reports exit (`ProcessExited`) or Retry kills it (`EndHung`).
    #[cfg(feature = "engine")]
    HungDetached {
        /// Connection generation that spawned `sidecar`, so a stale watcher from an earlier engine
        /// cannot clear a newer engine's handle.
        spawn_gen: u64,
        sidecar: SidecarId,
        /// The socket path this detached engine was listening on (may be a Windows fallback path).
        sock: PathBuf,
    },
    /// Connected to a sidecar over its Unix socket.
    #[cfg(feature = "engine")]
    Connected {
        stage: LiveStage,
        origin: ConnectOrigin,
        /// The socket path this engine is listening on (may be a Windows fallback path).
        sock: PathBuf,
        outbox: Sender<HostMsg>,
        tx_done: TxDone,
        /// Instance handle of the child this app spawned (`None` for a pre-existing socket).
        sidecar: Option<SidecarId>,
        /// Tabs `wire_stream` sent behind `Hello`, drained once by `flush_pending_opens`.
        early: EarlyOpensMap,
    },
    /// Synthetic outbox keeping arbitrary status.
    #[allow(dead_code)]
    Captured {
        status: EngineStatus,
        outbox: Sender<HostMsg>,
    },
}

/// Shared connection generation and phase guarded by one mutex across UI and sidecar threads.
pub(crate) struct SharedEngine {
    pub(crate) generation: u64,
    status_seq: u64,
    phase: EnginePhase,
    probe: EngineProbe,
    /// Whether the host currently holds at least one backing engine tab.
    #[cfg(feature = "engine")]
    pub(crate) has_tabs: bool,
    /// True while a ready engine has sat idle with zero tabs and has not yet confirmed a newly
    /// opened tab. A clean `EMPTY_GRACE` exit while idle — even racing with a brand-new `OpenTab`
    /// — returns to `Installed` instead of `Fault::Stopped`.
    #[cfg(feature = "engine")]
    pub(crate) idle_ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseMode { Shutdown, Preserve }

pub(crate) enum EngineEvent {
    MockStatus(EngineStatus),
    Ready,
    Shutdown,
    PreserveForRelaunch,
    #[cfg(feature = "engine")]
    BeginConnect,
    #[cfg(feature = "engine")]
    EndHung,
    #[cfg(feature = "engine")]
    Unprepare,
    #[cfg(feature = "engine")]
    Attach { generation: u64, origin: ConnectOrigin, sock: PathBuf, outbox: Sender<HostMsg>, tx_done: TxDone, sidecar: Option<SidecarId>, early: EarlyOpensMap },
    #[cfg(feature = "engine")]
    ProcessExited { generation: u64, sidecar: SidecarId },
    #[cfg(feature = "engine")]
    LinkStatus { generation: u64, status: EngineStatus },
    #[cfg(feature = "engine")]
    InstallStatus(EngineStatus),
    /// The start-up index read found no compatible engine published for this build.
    #[cfg(feature = "engine")]
    ProbeUnavailable(crate::installer::Fault),
    /// A later index read found an engine for this platform.
    #[cfg(feature = "engine")]
    ProbePublished,
    /// A quiet download installed the engine.
    #[cfg(feature = "engine")]
    Fetched,
    #[cfg(feature = "engine")]
    Hung { generation: u64 },
    #[cfg(feature = "engine")]
    Recovered { generation: u64 },
    #[cfg(feature = "engine")]
    Lost { generation: u64, fault: crate::installer::Fault },
    #[cfg(feature = "engine")]
    SetHasTabs(bool),
    #[cfg(feature = "engine")]
    TabConfirmed,
    #[cfg(feature = "engine")]
    ClearStaleFault,
}

pub(crate) enum EngineEffect {
    None,
    ReadyApplied,
    Shutdown {
        outbox: Option<Sender<HostMsg>>,
        #[cfg(feature = "engine")] sock: Option<PathBuf>,
        #[cfg(feature = "engine")] unlink_default: bool,
        #[cfg(feature = "engine")] tx_done: Option<TxDone>,
        #[cfg(feature = "engine")] sidecar: Option<SidecarId>,
    },
    PreserveForRelaunch { outbox: Option<Sender<HostMsg>> },
    #[cfg(feature = "engine")]
    Generation(u64),
    #[cfg(feature = "engine")]
    EndHung { kill_sidecar: Option<SidecarId>, sock: Option<PathBuf>, outbox: Option<Sender<HostMsg>> },
    #[cfg(feature = "engine")]
    Rejected,
    #[cfg(feature = "engine")]
    Wake,
    #[cfg(feature = "engine")]
    LostFirst,
    /// Ready engine exited while idle (zero tabs, or unconfirmed race right at `EMPTY_GRACE`).
    #[cfg(feature = "engine")]
    IdleLost,
    /// A pre-existing socket closed before `Ready`; the host should spawn a fresh engine once.
    #[cfg(feature = "engine")]
    RetryFresh,
}

fn phase_is_connected(phase: &EnginePhase) -> bool {
    match phase {
        EnginePhase::Disconnected(_) => false,
        #[cfg(feature = "engine")]
        EnginePhase::RetryFresh | EnginePhase::HungDetached { .. } => false,
        #[cfg(feature = "engine")]
        EnginePhase::Connected { .. } => true,
        EnginePhase::Captured { .. } => true,
    }
}

fn phase_is_ready(phase: &EnginePhase) -> bool {
    #[cfg(feature = "engine")]
    if matches!(phase, EnginePhase::Connected { stage: LiveStage::Ready, .. }) {
        return true;
    }
    matches!(
        phase,
        EnginePhase::Disconnected(EngineStatus::Ready)
            | EnginePhase::Captured { status: EngineStatus::Ready, .. }
    )
}

fn phase_needs_fresh(phase: &EnginePhase) -> bool {
    #[cfg(feature = "engine")]
    {
        matches!(phase, EnginePhase::RetryFresh)
    }
    #[cfg(not(feature = "engine"))]
    {
        let _ = phase;
        false
    }
}

#[inline]
fn pack_probe(status_seq: u64, phase: &EnginePhase) -> u64 {
    let mut bits = (status_seq & STATUS_SEQ_MASK) << PROBE_SEQ_SHIFT;
    if phase_is_connected(phase) {
        bits |= PROBE_CONNECTED;
    }
    if phase_is_ready(phase) {
        bits |= PROBE_READY;
    }
    if phase_needs_fresh(phase) {
        bits |= PROBE_NEEDS_FRESH;
    }
    bits
}

impl SharedEngine {
    pub(crate) fn new(initial: EngineStatus) -> Self {
        let phase = EnginePhase::Disconnected(initial);
        let packed = pack_probe(0, &phase);
        Self {
            generation: 0,
            status_seq: 0,
            phase,
            probe: EngineProbe::new(packed),
            #[cfg(feature = "engine")]
            has_tabs: false,
            #[cfg(feature = "engine")]
            idle_ready: false,
        }
    }

    pub(crate) fn probe(&self) -> EngineProbe {
        self.probe.clone()
    }

    #[inline]
    fn publish_probe(&self) {
        self.probe.store(pack_probe(self.status_seq, &self.phase));
    }

    pub(crate) fn status(&self) -> EngineStatus {
        match &self.phase {
            EnginePhase::Disconnected(s) => s.clone(),
            #[cfg(feature = "engine")]
            EnginePhase::RetryFresh => EngineStatus::Connecting,
            #[cfg(feature = "engine")]
            EnginePhase::HungDetached { .. } => EngineStatus::Failed(crate::installer::Fault::Hung.into()),
            #[cfg(feature = "engine")]
            EnginePhase::Connected { stage, .. } => match stage {
                LiveStage::Connecting => EngineStatus::Connecting,
                LiveStage::Ready => EngineStatus::Ready,
                LiveStage::Hung { .. } => EngineStatus::Failed(crate::installer::Fault::Hung.into()),
            },
            EnginePhase::Captured { status, .. } => status.clone(),
        }
    }

    pub(crate) fn phase(&self) -> &EnginePhase { &self.phase }

    pub(crate) fn status_seq(&self) -> u64 { self.status_seq }

    pub(crate) fn is_connected(&self) -> bool {
        phase_is_connected(&self.phase)
    }

    pub(crate) fn is_ready(&self) -> bool {
        phase_is_ready(&self.phase)
    }

    #[cfg(feature = "engine")]
    pub(crate) fn needs_fresh_spawn(&self) -> bool {
        matches!(self.phase, EnginePhase::RetryFresh)
    }

    pub(crate) fn outbox(&self) -> Option<&Sender<HostMsg>> {
        match &self.phase {
            EnginePhase::Disconnected(_) => None,
            #[cfg(feature = "engine")]
            EnginePhase::RetryFresh | EnginePhase::HungDetached { .. } => None,
            #[cfg(feature = "engine")]
            EnginePhase::Connected { outbox, .. } => Some(outbox),
            EnginePhase::Captured { outbox, .. } => Some(outbox),
        }
    }

    pub(crate) fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub(crate) fn take_early(&mut self) -> HashMap<u64, (String, (f32, f32, f32))> {
        match &mut self.phase {
            #[cfg(feature = "engine")]
            EnginePhase::Connected { early, .. } => std::mem::take(early),
            #[cfg(feature = "engine")]
            EnginePhase::RetryFresh | EnginePhase::HungDetached { .. } => HashMap::new(),
            EnginePhase::Disconnected(_) | EnginePhase::Captured { .. } => HashMap::new(),
        }
    }

    fn close_phase(&mut self, mode: CloseMode) -> EngineEffect {
        #[cfg(feature = "engine")]
        let prev_gen = self.generation;
        #[cfg(feature = "engine")]
        {
            self.idle_ready = false;
        }
        self.generation = self.generation.wrapping_add(1);
        let prev = std::mem::replace(&mut self.phase, EnginePhase::Disconnected(EngineStatus::Unsupported));
        #[cfg(feature = "engine")]
        let (mut active_sock, mut unlink_default, mut active_done, mut active_sidecar) =
            (None::<PathBuf>, false, None::<TxDone>, None::<SidecarId>);
        let (next_phase, outbox) = match prev {
            #[cfg(feature = "engine")]
            EnginePhase::Connected { stage: LiveStage::Hung { .. }, sock, outbox, tx_done, sidecar: Some(sidecar), .. }
                if mode == CloseMode::Shutdown =>
            {
                (active_sock, active_done, active_sidecar) = (Some(sock.clone()), Some(tx_done), Some(sidecar));
                (EnginePhase::HungDetached { spawn_gen: prev_gen, sidecar, sock }, Some(outbox))
            }
            #[cfg(feature = "engine")]
            EnginePhase::Connected { stage: LiveStage::Hung { .. }, sock, outbox, tx_done, .. } => {
                (active_sock, active_done) = (Some(sock), Some(tx_done));
                (EnginePhase::Disconnected(EngineStatus::Failed(crate::installer::Fault::Hung.into())), Some(outbox))
            }
            #[cfg(feature = "engine")]
            EnginePhase::Connected { sock, outbox, tx_done, sidecar, .. } => {
                (active_sock, active_done, active_sidecar) = (Some(sock), Some(tx_done), sidecar);
                (EnginePhase::Disconnected(EngineStatus::Installed), Some(outbox))
            }
            #[cfg(feature = "engine")]
            EnginePhase::RetryFresh => {
                unlink_default = true;
                (EnginePhase::Disconnected(EngineStatus::Installed), None)
            }
            #[cfg(feature = "engine")]
            EnginePhase::HungDetached { spawn_gen, sidecar, sock } => {
                (active_sock, active_sidecar) = (Some(sock.clone()), Some(sidecar));
                (EnginePhase::HungDetached { spawn_gen, sidecar, sock }, None)
            }
            EnginePhase::Captured { status, outbox } => {
                (EnginePhase::Disconnected(normalize_shutdown_status(status)), Some(outbox))
            }
            EnginePhase::Disconnected(status) => {
                #[cfg(feature = "engine")]
                if matches!(status, EngineStatus::Connecting) { unlink_default = true; }
                (EnginePhase::Disconnected(normalize_shutdown_status(status)), None)
            }
        };
        self.phase = next_phase;
        if mode == CloseMode::Preserve {
            return EngineEffect::PreserveForRelaunch { outbox };
        }
        EngineEffect::Shutdown {
            outbox,
            #[cfg(feature = "engine")] sock: active_sock,
            #[cfg(feature = "engine")] unlink_default,
            #[cfg(feature = "engine")] tx_done: active_done,
            #[cfg(feature = "engine")] sidecar: active_sidecar,
        }
    }

    #[cfg(feature = "engine")]
    fn end_live_hung(&mut self, replacement: EngineStatus) -> Option<EngineEffect> {
        if !matches!(
            &self.phase,
            EnginePhase::Connected { stage: LiveStage::Hung { .. }, .. } | EnginePhase::HungDetached { .. }
        ) {
            return None;
        }
        self.idle_ready = false;
        match std::mem::replace(&mut self.phase, EnginePhase::Disconnected(replacement)) {
            EnginePhase::Connected { sock, outbox, sidecar, .. } => {
                self.generation = self.generation.wrapping_add(1);
                Some(EngineEffect::EndHung { kill_sidecar: sidecar, sock: Some(sock), outbox: sidecar.is_none().then_some(outbox) })
            }
            EnginePhase::HungDetached { sidecar, sock, .. } => {
                Some(EngineEffect::EndHung { kill_sidecar: Some(sidecar), sock: Some(sock), outbox: None })
            }
            _ => None,
        }
    }

    fn is_live_hung(&self) -> bool {
        #[cfg(feature = "engine")]
        { matches!(self.phase, EnginePhase::Connected { stage: LiveStage::Hung { .. }, .. }) }
        #[cfg(not(feature = "engine"))]
        { false }
    }

    pub(crate) fn step(&mut self, event: EngineEvent) -> EngineEffect {
        let (was_connected, was_ready) = (self.is_connected(), self.is_ready());
        self.status_seq = self.status_seq.wrapping_add(1) & STATUS_SEQ_MASK;
        let effect = self.step_inner(event);
        if (was_connected && !self.is_connected()) || (was_ready && !self.is_ready() && !self.is_live_hung()) {
            self.probe.bump_renderer_epoch();
        }
        self.publish_probe();
        effect
    }

    fn step_inner(&mut self, event: EngineEvent) -> EngineEffect {
        match event {
            EngineEvent::MockStatus(next) => {
                // Turning `Connected` into `Disconnected` is safe because `MockStatus` is only
                // called by `set_mock_status` and `insert_mock_tab` (stories and fixtures), never
                // on a live sidecar connection.
                self.phase = match std::mem::replace(&mut self.phase, EnginePhase::Disconnected(EngineStatus::Unsupported)) {
                    EnginePhase::Captured { outbox, .. } => EnginePhase::Captured { status: next, outbox },
                    _ => EnginePhase::Disconnected(next),
                };
                EngineEffect::None
            }
            EngineEvent::Ready => match &mut self.phase {
                #[cfg(feature = "engine")]
                EnginePhase::Connected { stage, .. } => {
                    *stage = LiveStage::Ready;
                    self.idle_ready = !self.has_tabs;
                    EngineEffect::ReadyApplied
                }
                EnginePhase::Captured { status, .. } => {
                    *status = EngineStatus::Ready;
                    EngineEffect::ReadyApplied
                }
                #[cfg(feature = "engine")]
                EnginePhase::RetryFresh | EnginePhase::HungDetached { .. } => EngineEffect::None,
                EnginePhase::Disconnected(_) => EngineEffect::None,
            },
            EngineEvent::Shutdown => self.close_phase(CloseMode::Shutdown),
            EngineEvent::PreserveForRelaunch => self.close_phase(CloseMode::Preserve),
            #[cfg(feature = "engine")]
            EngineEvent::BeginConnect => {
                self.idle_ready = false;
                self.generation = self.generation.wrapping_add(1);
                self.phase = EnginePhase::Disconnected(EngineStatus::Connecting);
                EngineEffect::Generation(self.generation)
            }
            #[cfg(feature = "engine")]
            EngineEvent::EndHung => {
                self.idle_ready = false;
                let hung_status = || EngineStatus::Failed(crate::installer::Fault::Hung.into());
                if let Some(eff) = self.end_live_hung(hung_status()) {
                    eff
                } else if matches!(
                    &self.phase,
                    EnginePhase::Disconnected(s) | EnginePhase::Captured { status: s, .. } if s.is_hung()
                ) {
                    self.phase = EnginePhase::Disconnected(hung_status());
                    EngineEffect::EndHung { kill_sidecar: None, sock: None, outbox: None }
                } else {
                    EngineEffect::None
                }
            }
            #[cfg(feature = "engine")]
            EngineEvent::Unprepare => {
                if self.is_connected() {
                    self.close_phase(CloseMode::Shutdown)
                } else {
                    EngineEffect::None
                }
            }
            #[cfg(feature = "engine")]
            EngineEvent::Attach { generation, origin, sock, outbox, tx_done, sidecar, early } => {
                if self.generation != generation {
                    return EngineEffect::Rejected;
                }
                self.idle_ready = false;
                self.phase = EnginePhase::Connected { stage: LiveStage::Connecting, origin, sock, outbox, tx_done, sidecar, early };
                EngineEffect::Wake
            }
            #[cfg(feature = "engine")]
            EngineEvent::ProcessExited { generation, sidecar } => {
                match &mut self.phase {
                    EnginePhase::Connected { sidecar: slot, .. } if self.generation == generation && *slot == Some(sidecar) => {
                        *slot = None;
                    }
                    EnginePhase::HungDetached { spawn_gen, sidecar: hung, .. } if *spawn_gen == generation && *hung == sidecar => {
                        self.phase = EnginePhase::Disconnected(EngineStatus::Failed(crate::installer::Fault::Hung.into()));
                    }
                    _ => {}
                }
                EngineEffect::None
            }
            #[cfg(feature = "engine")]
            EngineEvent::LinkStatus { generation, status } => {
                if self.generation != generation || !matches!(self.phase, EnginePhase::Disconnected(_)) {
                    return EngineEffect::None;
                }
                self.phase = EnginePhase::Disconnected(status);
                EngineEffect::Wake
            }
            #[cfg(feature = "engine")]
            EngineEvent::InstallStatus(status) => {
                if !matches!(self.phase, EnginePhase::Disconnected(_)) {
                    return EngineEffect::None;
                }
                self.phase = EnginePhase::Disconnected(status);
                EngineEffect::Wake
            }
            // Only before anything else started connecting or downloading: an idle host (including
            // one that `prepare()` left at `NotInstalled`) learns that the index has no compatible
            // engine, while a page that started a connect or download keeps its own outcome.
            #[cfg(feature = "engine")]
            EngineEvent::ProbeUnavailable(fault) => {
                if !matches!(self.phase, EnginePhase::Disconnected(EngineStatus::Unchecked | EngineStatus::NotInstalled)) {
                    return EngineEffect::None;
                }
                self.phase = EnginePhase::Disconnected(EngineStatus::Failed(fault.into()));
                EngineEffect::Wake
            }
            // Back to unknown, so the next page downloads the engine the index now lists.
            #[cfg(feature = "engine")]
            EngineEvent::ProbePublished => {
                if !matches!(&self.phase, EnginePhase::Disconnected(s) if s.is_source_unavailable()) {
                    return EngineEffect::None;
                }
                self.phase = EnginePhase::Disconnected(EngineStatus::Unchecked);
                EngineEffect::Wake
            }
            // Only a host that looked before and found none (`prepare`) changes: it starts the
            // engine ahead of a page again. One that never looked finds it when a page opens.
            #[cfg(feature = "engine")]
            EngineEvent::Fetched => {
                if !matches!(self.phase, EnginePhase::Disconnected(EngineStatus::NotInstalled)) {
                    return EngineEffect::None;
                }
                self.phase = EnginePhase::Disconnected(EngineStatus::Installed);
                EngineEffect::Wake
            }
            #[cfg(feature = "engine")]
            EngineEvent::Hung { generation } => {
                if self.generation != generation {
                    return EngineEffect::None;
                }
                if let EnginePhase::Connected { stage, .. } = &mut self.phase {
                    let before = match *stage {
                        LiveStage::Connecting => HungBefore::Connecting,
                        LiveStage::Ready => HungBefore::Ready,
                        LiveStage::Hung { .. } => return EngineEffect::None,
                    };
                    *stage = LiveStage::Hung { before };
                    return EngineEffect::Wake;
                }
                EngineEffect::None
            }
            #[cfg(feature = "engine")]
            EngineEvent::Recovered { generation } => {
                if self.generation != generation {
                    return EngineEffect::None;
                }
                if let EnginePhase::Connected { stage, .. } = &mut self.phase
                    && let LiveStage::Hung { before } = *stage
                {
                    *stage = match before {
                        HungBefore::Connecting => LiveStage::Connecting,
                        HungBefore::Ready => LiveStage::Ready,
                    };
                    return EngineEffect::Wake;
                }
                EngineEffect::None
            }
            #[cfg(feature = "engine")]
            EngineEvent::Lost { generation, fault } => {
                if self.generation != generation {
                    return EngineEffect::None;
                }
                match &self.phase {
                    // Attached to a pre-existing socket whose engine was already shutting down
                    // (`EMPTY_GRACE`, `Unprepare`, or `shutdown_sidecar`) and closed before
                    // sending `Ready`. Spawn one fresh engine instead of flashing `Fault::Stopped`.
                    EnginePhase::Connected { stage: LiveStage::Connecting, origin: ConnectOrigin::Reused, .. }
                        if matches!(fault, crate::installer::Fault::Stopped { .. }) =>
                    {
                        self.generation = self.generation.wrapping_add(1);
                        self.idle_ready = false;
                        self.phase = EnginePhase::RetryFresh;
                        EngineEffect::RetryFresh
                    }
                    // The engine exited after its idle minute (`EMPTY_GRACE`) with no tabs open,
                    // or right as a brand-new tab was sent before it could confirm it. Return to
                    // `Installed` so the next tab starts a fresh engine instead of showing a
                    // stale crash banner.
                    EnginePhase::Connected { stage: LiveStage::Ready, .. }
                        if !self.has_tabs
                            || (self.idle_ready && matches!(fault, crate::installer::Fault::Stopped { .. })) =>
                    {
                        self.generation = self.generation.wrapping_add(1);
                        self.idle_ready = false;
                        self.phase = EnginePhase::Disconnected(EngineStatus::Installed);
                        EngineEffect::IdleLost
                    }
                    EnginePhase::Connected { .. } | EnginePhase::Disconnected(EngineStatus::Connecting) => {
                        self.idle_ready = false;
                        self.phase = EnginePhase::Disconnected(EngineStatus::Failed(fault.into()));
                        EngineEffect::LostFirst
                    }
                    // The process's end arrives after the socket's: it names the cause (a lack of
                    // memory) or how the engine ended.
                    EnginePhase::Disconnected(EngineStatus::Failed(f))
                        if matches!(f.fault, crate::installer::Fault::Stopped { ended: None, .. })
                            && matches!(
                                fault,
                                crate::installer::Fault::OutOfMemory | crate::installer::Fault::Stopped { ended: Some(_), .. }
                            ) =>
                    {
                        self.phase = EnginePhase::Disconnected(EngineStatus::Failed(fault.into()));
                        EngineEffect::Wake
                    }
                    _ => EngineEffect::None,
                }
            }
            #[cfg(feature = "engine")]
            EngineEvent::SetHasTabs(has_tabs) => {
                self.has_tabs = has_tabs;
                if !has_tabs {
                    if matches!(self.phase, EnginePhase::Connected { stage: LiveStage::Ready, .. }) {
                        self.idle_ready = true;
                    } else if matches!(&self.phase, EnginePhase::Disconnected(EngineStatus::Failed(f)) if f.fault.is_transient()) {
                        self.phase = EnginePhase::Disconnected(EngineStatus::Installed);
                    }
                }
                EngineEffect::None
            }
            #[cfg(feature = "engine")]
            EngineEvent::TabConfirmed => {
                if self.has_tabs {
                    self.idle_ready = false;
                }
                EngineEffect::None
            }
            #[cfg(feature = "engine")]
            EngineEvent::ClearStaleFault => {
                if self.has_tabs {
                    return EngineEffect::None;
                }
                if let Some(eff) = self.end_live_hung(EngineStatus::Installed) {
                    return eff;
                }
                if matches!(&self.phase, EnginePhase::Disconnected(EngineStatus::Failed(f)) if f.fault.is_transient()) {
                    self.phase = EnginePhase::Disconnected(EngineStatus::Installed);
                }
                EngineEffect::None
            }
        }
    }
}

fn normalize_shutdown_status(status: EngineStatus) -> EngineStatus {
    match status { EngineStatus::Ready | EngineStatus::Connecting => EngineStatus::Installed, other => other }
}

/// Capabilities advertised by the running (or most recently run) engine's `Ready` message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EngineCaps {
    #[default]
    Unknown,
    Known {
        downloads: bool,
        policy: bool,
        prompts: bool,
        popups: bool,
        find: bool,
        context_menu: bool,
        partitions: bool,
        remote_proxy: bool,
        agent_tools: bool,
        preview: bool,
        extensions: bool,
        permission_sync: bool,
        frame_authority: bool,
        cookies: bool,
        agent_files: bool,
        passkeys: bool,
        trace_isolation: bool,
        menu_extras: bool,
        tab_lifecycle: bool,
        tab_hibernation: bool,
        host_clipboard: bool,
        x11_clipboard: bool,
        retain_hidden_frame: bool,
        os_sandbox: bool,
        software_frames: bool,
    },
}

macro_rules! engine_cap_getters {
    ($($(#[$meta:meta])* $field:ident),* $(,)?) => {
        impl EngineCaps {
            $($(#[$meta])* pub(crate) fn $field(self) -> bool {
                matches!(self, Self::Known { $field: true, .. })
            })*
        }
    };
}

engine_cap_getters!(
    downloads, policy, prompts,
    #[allow(dead_code)] popups,
    find,
    #[allow(dead_code)] context_menu,
    partitions, remote_proxy,
    agent_tools, preview, extensions, permission_sync, frame_authority, agent_files,
    #[allow(dead_code)] passkeys,
    trace_isolation, menu_extras, tab_lifecycle, tab_hibernation, host_clipboard,
    #[cfg(target_os = "linux")] x11_clipboard,
    retain_hidden_frame,
    #[allow(dead_code)] os_sandbox,
    #[allow(dead_code)] software_frames,
);

/// One-shot background update check per `BrowserHost`, started once the first page reaches `Ready`.
#[cfg(feature = "engine")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UpdateCheck {
    #[default]
    Pending,
    Started,
}

#[cfg(feature = "engine")]
impl UpdateCheck {
    pub(crate) fn is_pending(self) -> bool { self == Self::Pending }
    pub(crate) fn step(&mut self, has_tabs: bool, ready: bool) -> bool {
        if *self == Self::Pending && has_tabs && ready { *self = Self::Started; true } else { false }
    }
}
