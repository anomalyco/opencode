//! Pure explicit state machine for sleep, lock, wall-clock freeze, and obstruction stream catch-up.
//!
//! Holds zero `&mut App` / `&mut Tx` dependencies and zero state-encoding booleans: every lifecycle
//! invariant lives in typed enums (`Mode`, `ResyncStage`, `ServerSync`, `PendingSound`, `TimeoutWake`)
//! stepped via [`step`] into explicit [`Effect`] values executed by [`super`].

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use opencode_kit::servers::ServerKey;

const WALL_JUMP_MS: i64 = 5_000;
const RESYNC_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
const UNPOLLED_GAP_THRESHOLD: u64 = 2;

/// Window obstruction bitflags (`OCCLUDED`, `HIDDEN`, `MINIMIZED`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Obstruction(u8);

impl Obstruction {
    pub(super) const NONE: Self = Self(0);
    pub(super) const OCCLUDED: u8 = 1;
    pub(super) const HIDDEN: u8 = 2;
    pub(super) const MINIMIZED: u8 = 4;

    #[inline]
    pub(super) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub(super) const fn with(self, flag: u8, active: bool) -> Self {
        Self(if active { self.0 | flag } else { self.0 & !flag })
    }
}

/// Monotonic vs wall-clock anchor for detecting sleep/VM freezes when the OS emits no `PowerEvent`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ClockAnchor {
    #[default]
    Unseeded,
    Seeded {
        mono_secs: f64,
        wall_ms: i64,
    },
}

impl ClockAnchor {
    fn jumped(self, mono_secs: f64, wall_ms: i64) -> bool {
        match self {
            Self::Unseeded => false,
            Self::Seeded { mono_secs: prev_mono, wall_ms: prev_wall } => {
                let mono_ms = ((mono_secs - prev_mono).max(0.0) * 1000.0) as i64;
                wall_ms.saturating_sub(prev_wall).max(0).saturating_sub(mono_ms) >= WALL_JUMP_MS
            }
        }
    }
}

/// Whether the screen/session was locked when entering sleep so `DidWake` preserves the lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LockState {
    Unlocked,
    Locked,
}

/// Top-level window/system catch-up mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Mode {
    Live { clock: ClockAnchor },
    Obstructed { obstruction: Obstruction, clock: ClockAnchor },
    Locked { obstruction: Obstruction },
    Sleeping { obstruction: Obstruction, locked: LockState },
}

impl Default for Mode {
    fn default() -> Self {
        Self::Live { clock: ClockAnchor::Unseeded }
    }
}

impl Mode {
    #[inline]
    const fn obstruction(self) -> Obstruction {
        match self {
            Self::Live { .. } => Obstruction::NONE,
            Self::Obstructed { obstruction, .. }
            | Self::Locked { obstruction }
            | Self::Sleeping { obstruction, .. } => obstruction,
        }
    }

    #[inline]
    const fn from_obstruction(obstruction: Obstruction, clock: ClockAnchor) -> Self {
        if obstruction.is_empty() {
            Self::Live { clock }
        } else {
            Self::Obstructed { obstruction, clock }
        }
    }
}

/// Which shared-index replies a resyncing server is still waiting for (`epoch > min_sync_epoch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IndexWait {
    Both,
    NeedActive,
    NeedSessions,
}

/// Per-server resync progression: shared index first, then candidate `Request::Pending` reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResyncStage {
    Index { min_sync_epoch: u64, wait: IndexWait },
    PendingReads,
}

/// Per-server baseline and resync lifecycle.
pub(super) enum ServerSync<B> {
    Armed {
        baseline: B,
    },
    Resyncing {
        baseline: B,
        stage: ResyncStage,
        pending_min_epoch: u64,
        started_at: rune::time::Instant,
    },
    SettledWhileLocked {
        baseline: B,
        pending_min_epoch: u64,
    },
}

/// Highest-priority reconciled sound clip queued for end-of-tick flush.
#[derive(Default)]
pub(super) enum PendingSound {
    #[default]
    Quiet,
    Queued {
        prio: crate::sounds::ResyncSoundPriority,
        clip: String,
    },
}

/// Keyed timer wake guarding [`RESYNC_SETTLE_TIMEOUT`] across active and parked resyncing servers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum TimeoutWake {
    #[default]
    Idle,
    Armed { due: rune::time::Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PollAction {
    Normal,
    SkipHeard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PowerKind {
    WillSleep,
    DidWake,
    ScreenLocked,
    ScreenUnlocked,
}

/// Clock-free backlog probe for one server on obstruction/lock resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResumeProbe {
    pub(super) server: ServerKey,
    pub(super) shared_unpolled: u64,
    pub(super) member_unpolled: u64,
    pub(super) phase_busy: bool,
}

pub(super) enum Event<B> {
    Power {
        kind: PowerKind,
        mono_secs: f64,
        wall_ms: i64,
        probes: Vec<ResumeProbe>,
        now: rune::time::Instant,
    },
    Obstruction {
        flag: u8,
        active: bool,
        probes: Vec<ResumeProbe>,
    },
    BeforePoll {
        server: ServerKey,
        peer_resync_owed: bool,
        clock_sample: Option<(f64, i64)>,
        now: rune::time::Instant,
    },
    ResyncStarted {
        server: ServerKey,
        fallback_baseline: Option<B>,
        min_sync_epoch: u64,
        pending_min_epoch: u64,
        now: rune::time::Instant,
    },
    SessionsLanded {
        server: ServerKey,
        epoch: u64,
    },
    ActiveLanded {
        server: ServerKey,
        epoch: u64,
        synced_now: bool,
    },
    PendingReadsChecked {
        server: ServerKey,
        has_active: bool,
        now: rune::time::Instant,
    },
    PendingLanded {
        server: ServerKey,
        epoch: u64,
        has_active: bool,
        now: rune::time::Instant,
    },
}

pub(super) enum Effect<B> {
    ArmAllBaselines,
    SuspendAllForSleep,
    WakeNativeStreams,
    DiscardAndResyncAllServers,
    DiscardAndResyncServer(ServerKey),
    DiscardAndResyncMember(ServerKey),
    ResyncOwedView(ServerKey),
    DropArmedBaseline(B),
    SettleView(ServerKey),
    KickCandidatePendingReads(ServerKey),
    ReconcileAlerts {
        server: ServerKey,
        baseline: B,
        pending_min_epoch: Option<u64>,
    },
    ArmTimeoutWake {
        delay: Duration,
    },
    CancelTimeoutWake,
    SkipHeard,
}

pub(super) struct State<B> {
    pub(super) mode: Mode,
    pub(super) ever_synced: HashSet<ServerKey>,
    pub(super) servers: HashMap<ServerKey, ServerSync<B>>,
    pub(super) pending_sound: PendingSound,
    pub(super) timeout_wake: TimeoutWake,
}

impl<B> Default for State<B> {
    fn default() -> Self {
        Self {
            mode: Mode::default(),
            ever_synced: HashSet::new(),
            servers: HashMap::new(),
            pending_sound: PendingSound::Quiet,
            timeout_wake: TimeoutWake::Idle,
        }
    }
}

impl<B> State<B> {
    #[inline]
    pub(super) fn is_sleeping(&self) -> bool {
        matches!(self.mode, Mode::Sleeping { .. })
    }

    #[inline]
    pub(super) fn alerts_held(&self, server: &ServerKey) -> bool {
        matches!(self.mode, Mode::Locked { .. } | Mode::Sleeping { .. })
            || matches!(
                self.servers.get(server),
                Some(ServerSync::Resyncing { .. } | ServerSync::SettledWhileLocked { .. })
            )
    }

    #[inline]
    pub(super) fn needs_poll(&self) -> bool {
        matches!(self.mode, Mode::Sleeping { .. })
            || !matches!(self.pending_sound, PendingSound::Quiet)
            || !matches!(self.timeout_wake, TimeoutWake::Idle)
            || self.servers.values().any(|st| matches!(st, ServerSync::Resyncing { .. }))
    }

    #[inline]
    pub(super) fn would_resume_from_obstruction(&self, flag: u8, active: bool) -> bool {
        matches!(self.mode, Mode::Obstructed { obstruction, .. } if obstruction.with(flag, active).is_empty())
    }

    #[inline]
    pub(super) fn would_unlock(&self, kind: PowerKind) -> bool {
        kind == PowerKind::ScreenUnlocked && matches!(self.mode, Mode::Locked { .. })
    }

    /// Checks whether `mono_secs` needs a fresh wall-clock sample on an idle active-server poll.
    #[inline]
    pub(super) fn needs_clock_sample(&self, mono_secs: f64) -> bool {
        match self.mode {
            Mode::Live { clock } | Mode::Obstructed { clock, .. } => match clock {
                ClockAnchor::Unseeded => true,
                ClockAnchor::Seeded { mono_secs: prev, .. } => prev.to_bits() != mono_secs.to_bits(),
            },
            Mode::Locked { .. } | Mode::Sleeping { .. } => false,
        }
    }

    /// Updates `ClockAnchor` in place when no wall-clock jump occurred; returns `true` (leaving
    /// `ClockAnchor` untouched) when a `>= 5 s` jump requires full `BeforePoll` handling.
    pub(super) fn advance_clock_if_no_jump(&mut self, mono_secs: f64, wall_ms: i64) -> bool {
        let clock = match &mut self.mode {
            Mode::Live { clock } | Mode::Obstructed { clock, .. } => clock,
            Mode::Locked { .. } | Mode::Sleeping { .. } => return false,
        };
        if clock.jumped(mono_secs, wall_ms) {
            return true;
        }
        *clock = ClockAnchor::Seeded { mono_secs, wall_ms };
        false
    }

    pub(super) fn queue_sound(&mut self, prio: crate::sounds::ResyncSoundPriority, clip: String) {
        match &self.pending_sound {
            PendingSound::Queued { prio: cur, .. } if prio <= *cur => {}
            _ => self.pending_sound = PendingSound::Queued { prio, clip },
        }
    }

    pub(super) fn take_sound(&mut self) -> Option<String> {
        match std::mem::take(&mut self.pending_sound) {
            PendingSound::Quiet => None,
            PendingSound::Queued { clip, .. } => Some(clip),
        }
    }
}

fn sync_timeout_wake<B>(state: &mut State<B>, effects: &mut Vec<Effect<B>>, now: rune::time::Instant) {
    let want_due = if matches!(state.mode, Mode::Sleeping { .. }) {
        None
    } else {
        state
            .servers
            .values()
            .filter_map(|st| match st {
                ServerSync::Resyncing { started_at, .. } => Some(*started_at + RESYNC_SETTLE_TIMEOUT),
                ServerSync::Armed { .. } | ServerSync::SettledWhileLocked { .. } => None,
            })
            .min()
    };
    match (state.timeout_wake, want_due) {
        (TimeoutWake::Idle, None) => {}
        (TimeoutWake::Armed { .. }, None) => {
            state.timeout_wake = TimeoutWake::Idle;
            effects.push(Effect::CancelTimeoutWake);
        }
        (TimeoutWake::Armed { due }, Some(want)) if due == want => {}
        (_, Some(want)) => {
            state.timeout_wake = TimeoutWake::Armed { due: want };
            effects.push(Effect::ArmTimeoutWake { delay: want.saturating_duration_since(now) });
        }
    }
}

fn settle_server<B>(state: &mut State<B>, server: &ServerKey, effects: &mut Vec<Effect<B>>, now: rune::time::Instant) {
    let Some(entry) = state.servers.remove(server) else { return };
    match entry {
        ServerSync::Resyncing { baseline, pending_min_epoch, .. } => {
            if matches!(state.mode, Mode::Locked { .. }) {
                state.servers.insert(
                    server.clone(),
                    ServerSync::SettledWhileLocked { baseline, pending_min_epoch },
                );
            } else {
                effects.push(Effect::ReconcileAlerts {
                    server: server.clone(),
                    baseline,
                    pending_min_epoch: Some(pending_min_epoch),
                });
            }
            sync_timeout_wake(state, effects, now);
        }
        other => {
            state.servers.insert(server.clone(), other);
        }
    }
}

fn convert_all_to_armed<B>(state: &mut State<B>) {
    let entries = std::mem::take(&mut state.servers);
    for (key, sync) in entries {
        let baseline = match sync {
            ServerSync::Armed { baseline }
            | ServerSync::Resyncing { baseline, .. }
            | ServerSync::SettledWhileLocked { baseline, .. } => baseline,
        };
        state.servers.insert(key, ServerSync::Armed { baseline });
    }
}

/// Pure transition function advancing [`State`] on one [`Event`] and returning all [`Effect`]s.
pub(super) fn step<B>(state: &mut State<B>, event: Event<B>) -> Vec<Effect<B>> {
    let mut effects = Vec::new();
    match event {
        Event::Power { kind, mono_secs, wall_ms, probes, now } => match kind {
            PowerKind::ScreenLocked => match state.mode {
                Mode::Live { .. } => {
                    state.mode = Mode::Locked { obstruction: Obstruction::NONE };
                    effects.push(Effect::ArmAllBaselines);
                }
                Mode::Obstructed { obstruction, .. } => {
                    state.mode = Mode::Locked { obstruction };
                    effects.push(Effect::ArmAllBaselines);
                }
                Mode::Locked { .. } => {}
                Mode::Sleeping { obstruction, .. } => {
                    state.mode = Mode::Sleeping { obstruction, locked: LockState::Locked };
                }
            },
            PowerKind::WillSleep => match state.mode {
                Mode::Sleeping { .. } => {}
                Mode::Live { .. } | Mode::Obstructed { .. } => {
                    state.mode = Mode::Sleeping { obstruction: state.mode.obstruction(), locked: LockState::Unlocked };
                    convert_all_to_armed(state);
                    sync_timeout_wake(state, &mut effects, now);
                    effects.push(Effect::SuspendAllForSleep);
                }
                Mode::Locked { obstruction } => {
                    state.mode = Mode::Sleeping { obstruction, locked: LockState::Locked };
                    convert_all_to_armed(state);
                    sync_timeout_wake(state, &mut effects, now);
                    effects.push(Effect::SuspendAllForSleep);
                }
            },
            PowerKind::DidWake => {
                let clock = ClockAnchor::Seeded { mono_secs, wall_ms };
                state.mode = match state.mode {
                    Mode::Sleeping { obstruction, locked: LockState::Locked } | Mode::Locked { obstruction } => {
                        Mode::Locked { obstruction }
                    }
                    Mode::Sleeping { obstruction, locked: LockState::Unlocked }
                    | Mode::Obstructed { obstruction, .. } => Mode::from_obstruction(obstruction, clock),
                    Mode::Live { .. } => Mode::Live { clock },
                };
                effects.push(Effect::WakeNativeStreams);
                effects.push(Effect::DiscardAndResyncAllServers);
            }
            PowerKind::ScreenUnlocked => match state.mode {
                Mode::Locked { obstruction } => {
                    state.mode = Mode::from_obstruction(obstruction, ClockAnchor::Seeded { mono_secs, wall_ms });
                    let settled_keys: Vec<ServerKey> = state
                        .servers
                        .iter()
                        .filter_map(|(k, v)| matches!(v, ServerSync::SettledWhileLocked { .. }).then(|| k.clone()))
                        .collect();
                    for key in settled_keys {
                        if let Some(ServerSync::SettledWhileLocked { baseline, pending_min_epoch }) =
                            state.servers.remove(&key)
                        {
                            effects.push(Effect::ReconcileAlerts {
                                server: key.clone(),
                                baseline,
                                pending_min_epoch: Some(pending_min_epoch),
                            });
                            effects.push(Effect::SettleView(key));
                        }
                    }
                    for probe in probes {
                        let is_armed = matches!(state.servers.get(&probe.server), Some(ServerSync::Armed { .. }));
                        let is_resyncing =
                            matches!(state.servers.get(&probe.server), Some(ServerSync::Resyncing { .. }));
                        if is_resyncing {
                            continue;
                        }
                        if probe.shared_unpolled >= UNPOLLED_GAP_THRESHOLD {
                            effects.push(Effect::DiscardAndResyncServer(probe.server));
                        } else if probe.member_unpolled >= UNPOLLED_GAP_THRESHOLD || probe.phase_busy {
                            effects.push(Effect::DiscardAndResyncMember(probe.server.clone()));
                            if is_armed
                                && let Some(ServerSync::Armed { baseline }) = state.servers.remove(&probe.server)
                            {
                                effects.push(Effect::ReconcileAlerts {
                                    server: probe.server,
                                    baseline,
                                    pending_min_epoch: None,
                                });
                            }
                        } else if is_armed
                            && let Some(ServerSync::Armed { baseline }) = state.servers.remove(&probe.server)
                        {
                            effects.push(Effect::ReconcileAlerts {
                                server: probe.server.clone(),
                                baseline,
                                pending_min_epoch: None,
                            });
                            effects.push(Effect::SettleView(probe.server));
                        }
                    }
                    if !obstruction.is_empty() {
                        effects.push(Effect::ArmAllBaselines);
                    }
                    sync_timeout_wake(state, &mut effects, now);
                }
                Mode::Sleeping { obstruction, locked: LockState::Locked } => {
                    state.mode = Mode::Sleeping { obstruction, locked: LockState::Unlocked };
                }
                Mode::Sleeping { .. } | Mode::Live { .. } | Mode::Obstructed { .. } => {}
            },
        },
        Event::Obstruction { flag, active, probes } => {
            let next = state.mode.obstruction().with(flag, active);
            match state.mode {
                Mode::Live { clock } => {
                    if !next.is_empty() {
                        state.mode = Mode::Obstructed { obstruction: next, clock };
                        effects.push(Effect::ArmAllBaselines);
                    }
                }
                Mode::Obstructed { clock, .. } => {
                    if !next.is_empty() {
                        state.mode = Mode::Obstructed { obstruction: next, clock };
                    } else {
                        state.mode = Mode::Live { clock };
                        for probe in probes {
                            if probe.shared_unpolled >= UNPOLLED_GAP_THRESHOLD {
                                effects.push(Effect::DiscardAndResyncServer(probe.server));
                            } else if probe.member_unpolled >= UNPOLLED_GAP_THRESHOLD || probe.phase_busy {
                                if matches!(state.servers.get(&probe.server), Some(ServerSync::Armed { .. }))
                                    && let Some(ServerSync::Armed { baseline }) = state.servers.remove(&probe.server)
                                {
                                    effects.push(Effect::DropArmedBaseline(baseline));
                                }
                                effects.push(Effect::DiscardAndResyncMember(probe.server));
                            } else {
                                if matches!(state.servers.get(&probe.server), Some(ServerSync::Armed { .. }))
                                    && let Some(ServerSync::Armed { baseline }) = state.servers.remove(&probe.server)
                                {
                                    effects.push(Effect::DropArmedBaseline(baseline));
                                }
                                effects.push(Effect::SettleView(probe.server));
                            }
                        }
                    }
                }
                Mode::Locked { .. } => {
                    state.mode = Mode::Locked { obstruction: next };
                }
                Mode::Sleeping { locked, .. } => {
                    state.mode = Mode::Sleeping { obstruction: next, locked };
                }
            }
        }
        Event::BeforePoll { server, peer_resync_owed, clock_sample, now } => {
            if matches!(state.mode, Mode::Sleeping { .. }) {
                effects.push(Effect::SkipHeard);
                return effects;
            }
            if peer_resync_owed {
                effects.push(Effect::ResyncOwedView(server));
                effects.push(Effect::SkipHeard);
                return effects;
            }
            if let Some((mono_secs, wall_ms)) = clock_sample
                && let Mode::Live { clock } | Mode::Obstructed { clock, .. } = &mut state.mode
            {
                let jumped = clock.jumped(mono_secs, wall_ms);
                *clock = ClockAnchor::Seeded { mono_secs, wall_ms };
                if jumped {
                    effects.push(Effect::WakeNativeStreams);
                    effects.push(Effect::DiscardAndResyncAllServers);
                    effects.push(Effect::SkipHeard);
                    return effects;
                }
            }
            let expired: Vec<ServerKey> = state
                .servers
                .iter()
                .filter_map(|(k, st)| match st {
                    ServerSync::Resyncing { started_at, .. }
                        if now.saturating_duration_since(*started_at) >= RESYNC_SETTLE_TIMEOUT =>
                    {
                        Some(k.clone())
                    }
                    _ => None,
                })
                .collect();
            for key in expired {
                settle_server(state, &key, &mut effects, now);
            }
            sync_timeout_wake(state, &mut effects, now);
        }
        Event::ResyncStarted { server, fallback_baseline, min_sync_epoch, pending_min_epoch, now } => {
            let baseline = match state.servers.remove(&server) {
                Some(
                    ServerSync::Armed { baseline }
                    | ServerSync::Resyncing { baseline, .. }
                    | ServerSync::SettledWhileLocked { baseline, .. },
                ) => baseline,
                None => match fallback_baseline {
                    Some(b) => b,
                    None => return effects,
                },
            };
            state.servers.insert(
                server,
                ServerSync::Resyncing {
                    baseline,
                    stage: ResyncStage::Index { min_sync_epoch, wait: IndexWait::Both },
                    pending_min_epoch,
                    started_at: now,
                },
            );
            sync_timeout_wake(state, &mut effects, now);
        }
        Event::SessionsLanded { server, epoch } => {
            if let Some(ServerSync::Resyncing { stage, .. }) = state.servers.get_mut(&server)
                && let ResyncStage::Index { min_sync_epoch, wait } = *stage
                && epoch > min_sync_epoch
            {
                match wait {
                    IndexWait::Both => {
                        *stage = ResyncStage::Index { min_sync_epoch, wait: IndexWait::NeedActive };
                    }
                    IndexWait::NeedSessions => {
                        *stage = ResyncStage::PendingReads;
                        effects.push(Effect::KickCandidatePendingReads(server));
                    }
                    IndexWait::NeedActive => {}
                }
            }
        }
        Event::ActiveLanded { server, epoch, synced_now } => {
            if synced_now {
                state.ever_synced.insert(server.clone());
            }
            if let Some(ServerSync::Resyncing { stage, .. }) = state.servers.get_mut(&server)
                && let ResyncStage::Index { min_sync_epoch, wait } = *stage
                && epoch > min_sync_epoch
            {
                match wait {
                    IndexWait::Both => {
                        *stage = ResyncStage::Index { min_sync_epoch, wait: IndexWait::NeedSessions };
                    }
                    IndexWait::NeedActive => {
                        *stage = ResyncStage::PendingReads;
                        effects.push(Effect::KickCandidatePendingReads(server));
                    }
                    IndexWait::NeedSessions => {}
                }
            }
        }
        Event::PendingReadsChecked { server, has_active, now } => {
            if !has_active
                && matches!(
                    state.servers.get(&server),
                    Some(ServerSync::Resyncing { stage: ResyncStage::PendingReads, .. })
                )
            {
                settle_server(state, &server, &mut effects, now);
            }
        }
        Event::PendingLanded { server, epoch, has_active, now } => {
            if !has_active
                && matches!(
                    state.servers.get(&server),
                    Some(ServerSync::Resyncing {
                        stage: ResyncStage::PendingReads,
                        pending_min_epoch,
                        ..
                    }) if epoch > *pending_min_epoch
                )
            {
                settle_server(state, &server, &mut effects, now);
            }
        }
    }
    effects
}