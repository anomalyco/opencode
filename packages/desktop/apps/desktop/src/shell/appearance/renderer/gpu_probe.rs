//! Crash-safe GPU startup probe guarding saved `Renderer::Auto` and `Renderer::Gpu` launches.
//!
//! Before starting GPU prewarm or opening a window on an attended, non-overridden `Auto` or `Gpu`
//! launch, a 2-byte `renderer-gpu-probe` marker is written to `dirs::data()`. It stays armed
//! through background GPU initialization and for [`GPU_STABILITY_WINDOW`] after the first GPU frame
//! presents, clearing immediately when a window settles on [`rune::RenderTier::SoftwareCpu`] or
//! quits cleanly.
//!
//! On the next launch, a leftover marker is checked against `<data>/last-exit.bin` and
//! `<logs>/last-fault.txt` (both gated on `modified >= marker.modified` so older faults never
//! cause a false fallback):
//! - A fatal exception or signal naming a GPU runtime or vendor driver module falls back directly
//!   to [`Renderer::Cpu`].
//! - An unattributed fatal OS exception (no named module, e.g. Unix signals or a missing fault
//!   log) steps `Gpu -> Auto -> Cpu`, and falls back `Auto -> Cpu` after
//!   [`UNATTRIBUTED_AUTO_LIMIT`] consecutive unsettled launches.
//! - Clean exits, external kills (`TAG_RUNNING`), OOMs (even with a GPU DLL on the stack),
//!   unwinding Rust panics, and fatal exceptions naming only non-GPU modules do not trip recovery.
//!   (On macOS/Linux, an aborting panic that raises `SIGABRT` overwrites `FLAG_PANIC` with
//!   `FLAG_OS_EXCEPTION` and counts as an unattributed OS fault.)

#![forbid(unsafe_code)]

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use opencode_feature_settings::Renderer;
use rune::time::Instant;

use super::fault::{PriorExit, classify_prior_exit};

/// Marker file in `dirs::data()` armed before opening a guarded `Auto` or `Gpu` window.
const MARKER: &str = "renderer-gpu-probe";

/// How long the probe stays armed after the first GPU frame presents, catching driver crashes
/// during swapchain commit or initial lazy shader compilation.
const GPU_STABILITY_WINDOW: Duration = Duration::from_secs(5);

/// Consecutive unattributed fatal OS exceptions before a saved `Renderer::Auto` launch falls back
/// to `Renderer::Cpu` (matching `last_exit`'s two-close restore-loop threshold).
const UNATTRIBUTED_AUTO_LIMIT: u8 = 2;

const MAX_ATTEMPT: u8 = 9;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardedRenderer {
    Auto,
    Gpu,
}

impl GuardedRenderer {
    const fn renderer(self) -> Renderer {
        match self {
            Self::Auto => Renderer::Auto,
            Self::Gpu => Renderer::Gpu,
        }
    }

    const fn initial_marker(self) -> Marker {
        match self {
            Self::Auto => Marker::ArmedAuto { attempt: 1 },
            Self::Gpu => Marker::ArmedGpu,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryTarget {
    Auto,
    Cpu,
}

impl RecoveryTarget {
    const fn renderer(self) -> Renderer {
        match self {
            Self::Auto => Renderer::Auto,
            Self::Cpu => Renderer::Cpu,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Cpu => "CPU",
        }
    }
}

/// On-disk payload of `renderer-gpu-probe` (2 ASCII bytes; legacy 0-byte files decode as
/// [`Marker::ArmedGpu`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Marker {
    ArmedAuto { attempt: u8 },
    ArmedGpu,
    PendingAuto,
    PendingCpu,
}

impl Marker {
    fn encode(self) -> [u8; 2] {
        match self {
            Self::ArmedAuto { attempt } => [b'a', b'0' + attempt.clamp(1, MAX_ATTEMPT)],
            Self::ArmedGpu => *b"g1",
            Self::PendingAuto => *b"ra",
            Self::PendingCpu => *b"rc",
        }
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [] | b"g1" => Some(Self::ArmedGpu),
            [b'a', d @ b'1'..=b'9'] => Some(Self::ArmedAuto { attempt: d - b'0' }),
            b"ra" => Some(Self::PendingAuto),
            b"rc" => Some(Self::PendingCpu),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviousProbe {
    None,
    PendingCpu,
    ArmedAuto { attempt: u8, exit: PriorExit },
    ArmedGpu { exit: PriorExit },
    PendingAuto { exit: PriorExit },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchDecision {
    Arm(Marker),
    RecoverAuto,
    RecoverCpu { already_marked: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameObservation {
    /// Still on `CpuPainter` with `render_tier == None` while background GPU init runs.
    PendingCpu,
    /// Permanently settled on `CpuPainter` (`SoftwareDeferred`, `CpuFirst::Only`, or failure).
    SettledCpu,
    /// Presenting on a GPU surface (`HardwareGpu`, `SoftwareGpu`, or `RendererKind::Gpu`).
    Gpu,
}

impl FrameObservation {
    fn from_frame(kind: rune::RendererKind, tier: Option<rune::RenderTier>) -> Self {
        match (kind.is_cpu(), tier) {
            (true, None) => Self::PendingCpu,
            (true, Some(t)) if t.is_cpu() => Self::SettledCpu,
            _ => Self::Gpu,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveGuard {
    WaitingForGpu,
    Stabilizing { since: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardPhase {
    Active(ActiveGuard),
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlushPhase {
    Pending,
    Flushing,
    Unconfirmed,
}

/// Explicit startup-probe state machine guarding saved `Renderer::Auto` and `Renderer::Gpu`
/// launches against crashes before GPU handover stabilizes (or settles on `SoftwareCpu`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Inactive,
    /// Guarded `Auto` or `Gpu` launch with `renderer-gpu-probe` armed on disk.
    Armed { guard: ActiveGuard },
    /// Fell back `Gpu -> Auto`; persists `Auto` while still guarding this `Auto` launch.
    RecoveringAuto { flush: FlushPhase, guard: GuardPhase },
    /// Fell back to `Cpu` (`CpuFirst::Only`); keeps the marker until `Cpu` flushes durably.
    RecoveringCpu { flush: FlushPhase },
    /// Marker cleared (settled, quit cleanly, recovery flushed, or overridden in Settings).
    Cleared,
}

impl State {
    const fn pending_recovery_target(self) -> Option<Renderer> {
        match self {
            Self::RecoveringAuto { .. } => Some(Renderer::Auto),
            Self::RecoveringCpu { .. } => Some(Renderer::Cpu),
            Self::Inactive | Self::Armed { .. } | Self::Cleared => None,
        }
    }

    const fn needs_recovery_flush(self) -> bool {
        matches!(
            self,
            Self::RecoveringAuto { flush: FlushPhase::Pending, .. }
                | Self::RecoveringCpu { flush: FlushPhase::Pending }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Launch { saved: GuardedRenderer, previous: PreviousProbe },
    ArmFailed,
    Frame { obs: FrameObservation, now: Instant },
    StabilityTimer { now: Instant },
    OrderlyQuit,
    BeginRecoveryFlush,
    RecoveryFlushSucceeded,
    RecoveryFlushFailed,
    UserSelectedRenderer(Renderer),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    None,
    Launch(LaunchDecision),
    ScheduleStabilityTimer(Duration),
    ReplaceMarker(Marker),
    ClearMarker,
    FlushRecovery(RecoveryTarget),
    FinishRecovery { target: RecoveryTarget, clear_marker: bool },
    LogFlushFailed(RecoveryTarget),
}

/// One-shot lifecycle for the user-facing toast shown after falling back to `Renderer::Cpu`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeState {
    None = 0,
    PendingCpu = 1,
    Shown = 2,
}

static PROBE: Mutex<State> = Mutex::new(State::Inactive);
static NOTICE: AtomicU8 = AtomicU8::new(NoticeState::None as u8);

fn decide_launch(saved: GuardedRenderer, previous: PreviousProbe) -> LaunchDecision {
    match previous {
        PreviousProbe::None => LaunchDecision::Arm(saved.initial_marker()),
        PreviousProbe::PendingCpu => LaunchDecision::RecoverCpu { already_marked: true },
        PreviousProbe::ArmedAuto { exit: PriorExit::GpuFault, .. }
        | PreviousProbe::ArmedGpu { exit: PriorExit::GpuFault }
        | PreviousProbe::PendingAuto {
            exit: PriorExit::GpuFault | PriorExit::UnattributedOsFault,
        } => LaunchDecision::RecoverCpu { already_marked: false },
        PreviousProbe::ArmedAuto { attempt, exit: PriorExit::UnattributedOsFault }
            if attempt >= UNATTRIBUTED_AUTO_LIMIT =>
        {
            LaunchDecision::RecoverCpu { already_marked: false }
        }
        PreviousProbe::ArmedAuto { exit: PriorExit::UnattributedOsFault, .. }
        | PreviousProbe::ArmedGpu { exit: PriorExit::UnattributedOsFault }
            if saved == GuardedRenderer::Gpu =>
        {
            LaunchDecision::RecoverAuto
        }
        PreviousProbe::ArmedAuto { attempt, exit: PriorExit::UnattributedOsFault } => {
            LaunchDecision::Arm(Marker::ArmedAuto {
                attempt: attempt.saturating_add(1).min(MAX_ATTEMPT),
            })
        }
        PreviousProbe::ArmedGpu { exit: PriorExit::UnattributedOsFault } => {
            LaunchDecision::Arm(Marker::ArmedAuto { attempt: UNATTRIBUTED_AUTO_LIMIT })
        }
        PreviousProbe::PendingAuto {
            exit: PriorExit::NonGpuFault | PriorExit::Clean | PriorExit::Interrupted,
        } if saved == GuardedRenderer::Gpu => LaunchDecision::RecoverAuto,
        PreviousProbe::ArmedAuto {
            exit: PriorExit::NonGpuFault | PriorExit::Clean | PriorExit::Interrupted,
            ..
        }
        | PreviousProbe::ArmedGpu {
            exit: PriorExit::NonGpuFault | PriorExit::Clean | PriorExit::Interrupted,
        }
        | PreviousProbe::PendingAuto {
            exit: PriorExit::NonGpuFault | PriorExit::Clean | PriorExit::Interrupted,
        } => LaunchDecision::Arm(saved.initial_marker()),
    }
}

fn step_guard_frame(guard: ActiveGuard, obs: FrameObservation, now: Instant) -> (GuardPhase, Effect) {
    match (guard, obs) {
        (active, FrameObservation::PendingCpu) => (GuardPhase::Active(active), Effect::None),
        (_, FrameObservation::SettledCpu) => (GuardPhase::Settled, Effect::None),
        (ActiveGuard::WaitingForGpu, FrameObservation::Gpu) => (
            GuardPhase::Active(ActiveGuard::Stabilizing { since: now }),
            Effect::ScheduleStabilityTimer(GPU_STABILITY_WINDOW),
        ),
        (ActiveGuard::Stabilizing { since }, FrameObservation::Gpu)
            if now.saturating_duration_since(since) >= GPU_STABILITY_WINDOW =>
        {
            (GuardPhase::Settled, Effect::None)
        }
        (active @ ActiveGuard::Stabilizing { .. }, FrameObservation::Gpu) => {
            (GuardPhase::Active(active), Effect::None)
        }
    }
}

fn step_guard_timer(since: Instant, now: Instant) -> (GuardPhase, Effect) {
    let elapsed = now.saturating_duration_since(since);
    if elapsed >= GPU_STABILITY_WINDOW {
        (GuardPhase::Settled, Effect::None)
    } else {
        (
            GuardPhase::Active(ActiveGuard::Stabilizing { since }),
            Effect::ScheduleStabilityTimer(GPU_STABILITY_WINDOW - elapsed),
        )
    }
}

fn apply_armed_guard(state: &mut State, next: GuardPhase, effect: Effect) -> Effect {
    match next {
        GuardPhase::Active(guard) => {
            *state = State::Armed { guard };
            effect
        }
        GuardPhase::Settled => {
            *state = State::Cleared;
            Effect::ClearMarker
        }
    }
}

fn step(state: &mut State, event: Event) -> Effect {
    match (*state, event) {
        (State::Inactive, Event::Launch { saved, previous }) => {
            let decision = decide_launch(saved, previous);
            *state = match decision {
                LaunchDecision::Arm(_) => State::Armed { guard: ActiveGuard::WaitingForGpu },
                LaunchDecision::RecoverAuto => State::RecoveringAuto {
                    flush: FlushPhase::Pending,
                    guard: GuardPhase::Active(ActiveGuard::WaitingForGpu),
                },
                LaunchDecision::RecoverCpu { .. } => {
                    State::RecoveringCpu { flush: FlushPhase::Pending }
                }
            };
            Effect::Launch(decision)
        }
        (State::Armed { .. }, Event::ArmFailed) => {
            *state = State::Inactive;
            Effect::None
        }
        (State::Armed { guard }, Event::Frame { obs, now }) => {
            let (next, effect) = step_guard_frame(guard, obs, now);
            apply_armed_guard(state, next, effect)
        }
        (State::Armed { guard: ActiveGuard::Stabilizing { since } }, Event::StabilityTimer { now }) => {
            let (next, effect) = step_guard_timer(since, now);
            apply_armed_guard(state, next, effect)
        }
        (State::Armed { .. }, Event::OrderlyQuit) => {
            *state = State::Cleared;
            Effect::ClearMarker
        }
        (State::RecoveringAuto { flush, guard: GuardPhase::Active(active) }, Event::Frame { obs, now }) => {
            let (next, effect) = step_guard_frame(active, obs, now);
            *state = State::RecoveringAuto { flush, guard: next };
            effect
        }
        (
            State::RecoveringAuto { flush, guard: GuardPhase::Active(ActiveGuard::Stabilizing { since }) },
            Event::StabilityTimer { now },
        ) => {
            let (next, effect) = step_guard_timer(since, now);
            *state = State::RecoveringAuto { flush, guard: next };
            effect
        }
        (State::RecoveringAuto { flush, .. }, Event::OrderlyQuit) => {
            // Keep `PendingAuto` on disk until the `Auto` reset is confirmed flushed.
            *state = State::RecoveringAuto { flush, guard: GuardPhase::Settled };
            Effect::None
        }
        (State::RecoveringAuto { flush: FlushPhase::Pending, guard }, Event::BeginRecoveryFlush) => {
            *state = State::RecoveringAuto { flush: FlushPhase::Flushing, guard };
            Effect::FlushRecovery(RecoveryTarget::Auto)
        }
        (State::RecoveringAuto { flush: FlushPhase::Flushing, guard }, Event::RecoveryFlushSucceeded) => {
            // Keep `PendingAuto` on disk with its launch mtime until this `Auto` run settles; if
            // it also crashes before stabilizing, the next launch escalates straight to `Cpu`.
            let clear_marker = match guard {
                GuardPhase::Settled => {
                    *state = State::Cleared;
                    true
                }
                GuardPhase::Active(guard) => {
                    *state = State::Armed { guard };
                    false
                }
            };
            Effect::FinishRecovery { target: RecoveryTarget::Auto, clear_marker }
        }
        (State::RecoveringAuto { flush: FlushPhase::Flushing, guard }, Event::RecoveryFlushFailed) => {
            *state = State::RecoveringAuto { flush: FlushPhase::Unconfirmed, guard };
            Effect::LogFlushFailed(RecoveryTarget::Auto)
        }
        (State::RecoveringAuto { guard, .. }, Event::UserSelectedRenderer(chosen))
            if chosen != Renderer::Auto =>
        {
            match guard {
                GuardPhase::Settled => {
                    *state = State::Cleared;
                    Effect::ClearMarker
                }
                GuardPhase::Active(guard) => {
                    *state = State::Armed { guard };
                    Effect::ReplaceMarker(Marker::ArmedAuto { attempt: 1 })
                }
            }
        }
        (State::RecoveringCpu { flush: FlushPhase::Pending }, Event::BeginRecoveryFlush) => {
            *state = State::RecoveringCpu { flush: FlushPhase::Flushing };
            Effect::FlushRecovery(RecoveryTarget::Cpu)
        }
        (State::RecoveringCpu { flush: FlushPhase::Flushing }, Event::RecoveryFlushSucceeded) => {
            *state = State::Cleared;
            Effect::FinishRecovery { target: RecoveryTarget::Cpu, clear_marker: true }
        }
        (State::RecoveringCpu { flush: FlushPhase::Flushing }, Event::RecoveryFlushFailed) => {
            *state = State::RecoveringCpu { flush: FlushPhase::Unconfirmed };
            Effect::LogFlushFailed(RecoveryTarget::Cpu)
        }
        (State::RecoveringCpu { .. }, Event::UserSelectedRenderer(chosen))
            if chosen != Renderer::Cpu =>
        {
            *state = State::Cleared;
            Effect::ClearMarker
        }
        _ => Effect::None,
    }
}

fn dispatch(event: Event) -> Effect {
    let mut guard = PROBE.lock().unwrap_or_else(PoisonError::into_inner);
    step(&mut guard, event)
}

fn run_effect(effect: Effect) {
    match effect {
        Effect::None | Effect::Launch(_) | Effect::FlushRecovery(_) => {}
        Effect::ScheduleStabilityTimer(delay) => {
            rune::task::spawn_after("gpu-probe-settle", delay, on_stability_timer).ok();
        }
        Effect::ReplaceMarker(marker) => {
            if let Some(path) = marker_path() {
                let _replaced = replace_marker(&path, marker);
            }
        }
        Effect::ClearMarker => remove_marker(),
        Effect::FinishRecovery { target, clear_marker } => {
            super::boot_marker::sync(target.renderer(), true);
            if clear_marker {
                remove_marker();
            }
        }
        Effect::LogFlushFailed(target) => {
            eprintln!(
                "renderer: could not confirm {} reset on disk; keeping GPU startup guard",
                target.label()
            );
        }
    }
}

fn on_stability_timer() {
    run_effect(dispatch(Event::StabilityTimer { now: Instant::now() }));
}

fn marker_path() -> Option<PathBuf> {
    (super::super::adapter::launch_env().data_dir)().map(|d| d.join(MARKER))
}

enum InspectedMarker {
    Absent,
    Present { marker: Marker, modified: Option<SystemTime> },
    Corrupt,
    Blocked,
}

fn inspect_marker(path: &Path) -> InspectedMarker {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return InspectedMarker::Absent,
        Err(_) => return InspectedMarker::Blocked,
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return InspectedMarker::Blocked;
    }
    if meta.len() > 2 {
        return InspectedMarker::Corrupt;
    }
    let modified = meta.modified().ok();
    match std::fs::read(path).ok().and_then(|bytes| Marker::decode(&bytes)) {
        Some(marker) => InspectedMarker::Present { marker, modified },
        None => InspectedMarker::Corrupt,
    }
}

fn create_marker(path: &Path, marker: Marker) -> bool {
    let open = || std::fs::OpenOptions::new().write(true).create_new(true).open(path);
    // `create_new(true)` uses O_CREAT|O_EXCL so an existing symlink is never followed.
    let mut file = match open() {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let Some(parent) = path.parent() else { return false };
            if std::fs::create_dir_all(parent).is_err() {
                return false;
            }
            let Ok(file) = open() else { return false };
            file
        }
        Err(_) => return false,
    };
    if file.write_all(&marker.encode()).is_err() {
        drop(file);
        drop(std::fs::remove_file(path));
        return false;
    }
    true
}

fn replace_marker(path: &Path, marker: Marker) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => return false,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if let Some(parent) = path.parent()
                && std::fs::create_dir_all(parent).is_err()
            {
                return false;
            }
        }
        Err(_) => return false,
        Ok(_) => {}
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    drop(std::fs::remove_file(&tmp));
    let Ok(mut file) = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) else {
        return false;
    };
    let wrote = file.write_all(&marker.encode()).is_ok();
    // Close before renaming so Windows allows replacing the destination cleanly.
    drop(file);
    if wrote && std::fs::rename(&tmp, path).is_ok() {
        true
    } else {
        drop(std::fs::remove_file(&tmp));
        false
    }
}

fn remove_marker() {
    let Some(path) = marker_path() else { return };
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
        drop(std::fs::remove_file(&path));
    }
}

pub(super) fn on_launch(saved: Renderer) -> Renderer {
    let guarded = match saved {
        Renderer::Auto => GuardedRenderer::Auto,
        Renderer::Gpu => GuardedRenderer::Gpu,
        Renderer::Cpu => {
            remove_marker();
            return Renderer::Cpu;
        }
    };
    let Some(path) = marker_path() else { return Renderer::Auto };
    let (previous, replace) = match inspect_marker(&path) {
        InspectedMarker::Absent => (PreviousProbe::None, false),
        InspectedMarker::Corrupt => (PreviousProbe::None, true),
        InspectedMarker::Blocked => {
            eprintln!("renderer: GPU startup guard path is not a regular file; skipping guard");
            return Renderer::Auto;
        }
        InspectedMarker::Present { marker, modified } => {
            let prev = match marker {
                Marker::PendingCpu => PreviousProbe::PendingCpu,
                Marker::ArmedAuto { attempt } => {
                    PreviousProbe::ArmedAuto { attempt, exit: classify_prior_exit(modified) }
                }
                Marker::ArmedGpu => PreviousProbe::ArmedGpu { exit: classify_prior_exit(modified) },
                Marker::PendingAuto => {
                    PreviousProbe::PendingAuto { exit: classify_prior_exit(modified) }
                }
            };
            (prev, true)
        }
    };
    let Effect::Launch(decision) = dispatch(Event::Launch { saved: guarded, previous }) else {
        return guarded.renderer();
    };
    match decision {
        LaunchDecision::Arm(marker) => {
            let armed = if replace { replace_marker(&path, marker) } else { create_marker(&path, marker) };
            if armed {
                return guarded.renderer();
            }
            let arm_effect = dispatch(Event::ArmFailed);
            debug_assert_eq!(arm_effect, Effect::None);
            eprintln!("renderer: could not arm GPU startup guard; using Automatic");
            Renderer::Auto
        }
        LaunchDecision::RecoverAuto => {
            // Return immediately without calling `settings::load()` synchronously so launch never
            // blocks on `Opening::boot()`; `poll_recovered()` persists once storage joins.
            let _marked = replace_marker(&path, Marker::PendingAuto);
            eprintln!("renderer: previous GPU launch did not settle; fell back to Automatic");
            Renderer::Auto
        }
        LaunchDecision::RecoverCpu { already_marked } => {
            if !already_marked {
                let _marked = replace_marker(&path, Marker::PendingCpu);
            }
            NOTICE.store(NoticeState::PendingCpu as u8, Ordering::Release);
            eprintln!("renderer: previous launch crashed before GPU stabilized; fell back to CPU");
            Renderer::Cpu
        }
    }
}

pub(super) fn confirm_frame(kind: rune::RendererKind, tier: Option<rune::RenderTier>) {
    let (effect, should_poll) = {
        let mut guard = PROBE.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*guard, State::Inactive | State::Cleared) {
            return;
        }
        let obs = FrameObservation::from_frame(kind, tier);
        let effect = step(&mut guard, Event::Frame { obs, now: Instant::now() });
        (effect, guard.needs_recovery_flush())
    };
    run_effect(effect);
    if should_poll {
        poll_recovered();
    }
}

pub(super) fn disarm_on_quit() {
    run_effect(dispatch(Event::OrderlyQuit));
}

pub(super) fn note_user_selected_renderer(renderer: Renderer) {
    run_effect(dispatch(Event::UserSelectedRenderer(renderer)));
}

pub(super) fn pending_recovery_target() -> Option<Renderer> {
    let guard = PROBE.lock().unwrap_or_else(PoisonError::into_inner);
    guard.pending_recovery_target()
}

pub(super) fn take_cpu_recovery_notice() -> bool {
    if NOTICE.load(Ordering::Acquire) != NoticeState::PendingCpu as u8 {
        return false;
    }
    if !(super::super::adapter::launch_env().storage_boot_writes_drained)() {
        return false;
    }
    NOTICE
        .compare_exchange(
            NoticeState::PendingCpu as u8,
            NoticeState::Shown as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
}

pub(super) fn poll_recovered() {
    let needs_flush = {
        let guard = PROBE.lock().unwrap_or_else(PoisonError::into_inner);
        guard.needs_recovery_flush()
    };
    if !needs_flush {
        return;
    }
    let env = super::super::adapter::launch_env();
    if !(env.storage_on_disk)() || !(env.storage_boot_writes_drained)() {
        return;
    }
    let Effect::FlushRecovery(target) = dispatch(Event::BeginRecoveryFlush) else { return };
    let target_renderer = target.renderer();
    let mut saved = super::super::load_cached_settings();
    if saved.renderer != target_renderer {
        saved.renderer = target_renderer;
        opencode_feature_settings::save(&saved);
        super::super::invalidate_settings_cache();
    }
    let event = if (env.storage_flush_close_confirmed)() {
        Event::RecoveryFlushSucceeded
    } else {
        Event::RecoveryFlushFailed
    };
    run_effect(dispatch(event));
}
