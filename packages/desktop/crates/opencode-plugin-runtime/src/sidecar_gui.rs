//! Explicit state machine for syncing local-sidecar Psychoscript `./gui-experimental` plugins.
//!
//! Pure transitions only: callers perform HTTP fetches, disk reads, plugin adoption/teardown,
//! retry timers, and logging according to the returned [`SidecarGuiEffect`] values. Every phase
//! (`Unstarted`, `Unavailable`, `Fetching`, `Synced`, `RetryWait`, `Failed`, `ResyncQueued`) lives
//! inside [`SidecarGuiState`] so callers keep zero side-channel booleans or retry timers.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::Value;

/// Maximum automatic retries after transient local-sidecar fetch failures before settling in
/// [`SidecarGuiState::Failed`] until `sidecar_gen` changes or an explicit resync arrives.
pub const MAX_RETRIES: u8 = 4;

/// Backoff delay (milliseconds) for consecutive retry `retries` (1-based: 1s, 2s, 4s, 8s).
pub fn retry_delay_ms(retries: u8) -> u64 {
    let shift = retries.saturating_sub(1).min(3);
    1_000u64 << shift
}

/// Locally read snapshot fingerprint of a `./gui-experimental` directory, included in
/// [`SidecarGuiEntry`] equality so script-only or manifest edits on disk always produce an update
/// even when the server's `revision` value stayed identical.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarGuiContent {
    /// Directory read cleanly and `plugin.toml` validated.
    Ready {
        manifest_id: String,
        content_hash: String,
    },
    /// Directory missing, unreadable, or `plugin.toml` failed validation.
    Unreadable { error: String },
}

/// Snapshot of one active local-sidecar Psychoscript GUI plugin returned by
/// `GET /api/plugin` + `GET /api/plugin/gui` combined with its off-thread local folder read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidecarGuiEntry {
    /// Server plugin identifier (`Plugin.Info.id`, e.g. `@acme/foo` or `acme.foo`).
    pub server_id: String,
    /// Human-readable provenance label shown in trust UI and Settings (e.g. `@acme/foo@1.2.3`).
    pub provenance: String,
    /// Absolute path to the Psychoscript plugin directory containing `plugin.toml`.
    pub directory: String,
    /// Absolute path to `plugin.toml`.
    pub manifest: String,
    /// Opaque server revision that changes whenever the plugin, manifest, or options change.
    pub revision: String,
    /// Plugin options from `opencode.json`.
    pub options: Value,
    /// Locally read folder hash / read status so script-only changes never get discarded.
    pub content: SidecarGuiContent,
}

/// Why local-sidecar GUI plugin discovery is currently unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    /// No local sidecar server is configured (remote-only or local server disabled).
    NoLocalSidecar,
    /// The user's absolute home directory could not be resolved; refusing unscoped discovery.
    NoHomeDir,
    /// Remote/web GUI plugin loading is disabled by the server's `remote_gui_plugins` flag.
    FlagDisabled,
}

/// Explicit manual reload request keyed to an adopted `Tier::Package` plugin's identity and
/// coordinator generation so unchanged packages still restart/recover after a fresh refresh while
/// stale requests for replaced or removed owners are discarded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageReloadRequest {
    pub plugin_id: String,
    pub directory: Option<PathBuf>,
    pub generation: u64,
}

/// Changes to apply to the host's `Tier::Package` plugins after a snapshot transition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SidecarGuiDiff {
    /// Newly discovered server GUI plugin IDs.
    pub added: Vec<SidecarGuiEntry>,
    /// Existing server GUI plugin IDs whose descriptor, options, or local content changed.
    pub updated: Vec<SidecarGuiEntry>,
    /// Server GUI plugin IDs that are no longer active and must be unloaded.
    pub removed: Vec<String>,
    /// Explicit manual reload requests satisfied by this refresh even when content is unchanged.
    pub force_reloads: Vec<PackageReloadRequest>,
}

impl SidecarGuiDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.updated.is_empty()
            && self.removed.is_empty()
            && self.force_reloads.is_empty()
    }
}

/// Explicit state of local-sidecar GUI plugin synchronization.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SidecarGuiState {
    /// Process start before any eligible window has observed the sidecar state.
    #[default]
    Unstarted,
    /// Settled unavailable for `observed_stamp` (remote-only, local server disabled, or missing
    /// absolute home directory); zero pending work until `sidecar_stamp` changes.
    Unavailable {
        observed_stamp: u64,
        reason: UnavailableReason,
    },
    /// A background `/api/plugin` + `/api/plugin/gui` fetch is in flight for `(attempt, sidecar_gen)`.
    Fetching {
        attempt: u64,
        sidecar_gen: u64,
        retries: u8,
        entries: BTreeMap<String, SidecarGuiEntry>,
        /// A newer `sidecar_gen` or explicit resync arrived while this fetch was in flight.
        pending_resync: Option<u64>,
        /// Explicit manual reload requests being satisfied by this in-flight fetch.
        active_reloads: BTreeMap<String, PackageReloadRequest>,
        /// Explicit manual reload requests that arrived while this fetch was already in flight.
        queued_reloads: BTreeMap<String, PackageReloadRequest>,
    },
    /// Settled and synchronized with the local sidecar at `sidecar_gen`.
    Synced {
        sidecar_gen: u64,
        entries: BTreeMap<String, SidecarGuiEntry>,
    },
    /// Waiting until `retry_at_ms` (monotonic ms) after a transient failure before retrying.
    RetryWait {
        sidecar_gen: u64,
        retries: u8,
        retry_at_ms: u64,
        entries: BTreeMap<String, SidecarGuiEntry>,
        reloads: BTreeMap<String, PackageReloadRequest>,
    },
    /// Transient retries exhausted for `sidecar_gen`; settled until `sidecar_gen` moves or an
    /// explicit resync (`plugin.updated` / package file change) arrives.
    Failed {
        sidecar_gen: u64,
        entries: BTreeMap<String, SidecarGuiEntry>,
    },
    /// An explicit resync (`plugin.updated`, package file change, or manual Reload) was requested
    /// outside a poll and must start on the next eligible window poll.
    ResyncQueued {
        entries: BTreeMap<String, SidecarGuiEntry>,
        reloads: BTreeMap<String, PackageReloadRequest>,
    },
}

impl SidecarGuiState {
    /// Currently synced/retained entries indexed by `server_id`.
    pub fn entries(&self) -> Option<&BTreeMap<String, SidecarGuiEntry>> {
        match self {
            Self::Unstarted | Self::Unavailable { .. } => None,
            Self::Fetching { entries, .. }
            | Self::Synced { entries, .. }
            | Self::RetryWait { entries, .. }
            | Self::Failed { entries, .. }
            | Self::ResyncQueued { entries, .. } => Some(entries),
        }
    }

    /// True when a poll tick has immediate state-machine work to run (breaking quiescence).
    pub fn needs_poll(&self, current_stamp: u64, now_ms: u64) -> bool {
        match *self {
            Self::Unstarted | Self::ResyncQueued { .. } => true,
            Self::Unavailable { observed_stamp, .. } => observed_stamp != current_stamp,
            Self::Synced { sidecar_gen, .. } | Self::Failed { sidecar_gen, .. } => {
                sidecar_gen != current_stamp
            }
            Self::Fetching { sidecar_gen, .. } => sidecar_gen != current_stamp,
            Self::RetryWait {
                sidecar_gen,
                retry_at_ms,
                ..
            } => sidecar_gen != current_stamp || now_ms >= retry_at_ms,
        }
    }

    /// Remaining retry wait in milliseconds when waiting in [`Self::RetryWait`].
    pub fn retry_wait_remaining_ms(&self, now_ms: u64) -> Option<u64> {
        match *self {
            Self::RetryWait { retry_at_ms, .. } => Some(retry_at_ms.saturating_sub(now_ms)),
            _ => None,
        }
    }
}

/// Input events driving [`SidecarGuiState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarGuiEvent {
    /// A ready window polled while local sidecar + absolute home dir are eligible at `stamp`.
    ObservedEligible { stamp: u64, now_ms: u64 },
    /// A ready window polled while local sidecar or absolute home dir is unavailable at `stamp`.
    ObservedUnavailable {
        stamp: u64,
        reason: UnavailableReason,
    },
    /// Local sidecar emitted `plugin.updated` or a watched package folder changed on disk.
    ResyncRequested,
    /// User clicked Reload on an adopted `Tier::Package` plugin; refresh and force replacement of
    /// that owner + generation even when files/options are unchanged.
    ReloadRequested(PackageReloadRequest),
    /// Background fetch completed for `(attempt, sidecar_gen)`.
    ///
    /// When `partial_error` is `Some`, at least one project directory failed transiently: the
    /// caller already preserved prior entries belonging to those failed directories, so the
    /// machine applies any diff (dropping removed/out-of-scope entries and firing forced reloads
    /// for every owner not listed in `deferred_reloads`), keeps only `deferred_reloads` for retry,
    /// and schedules a bounded retry instead of transitioning to [`SidecarGuiState::Synced`].
    Fetched {
        attempt: u64,
        sidecar_gen: u64,
        entries: Vec<SidecarGuiEntry>,
        partial_error: Option<String>,
        deferred_reloads: BTreeSet<String>,
        now_ms: u64,
    },
    /// An in-flight fetch finished after the coordinator moved to a newer scope generation
    /// `stamp`; discard its snapshot without applying removals and immediately fetch `stamp`.
    FetchSuperseded { attempt: u64, stamp: u64 },
    /// Server does not implement `/api/plugin` or `/api/plugin/gui` (`404`/`405`/`501`).
    Unsupported { attempt: u64, sidecar_gen: u64 },
    /// Background fetch failed transiently (e.g. sidecar starting up or restarting).
    FetchFailed {
        attempt: u64,
        sidecar_gen: u64,
        error: String,
        now_ms: u64,
    },
}

/// Host effects returned by [`step`] / [`SidecarGuiMachine::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarGuiEffect {
    /// Spawn a background fetch of `/api/plugin` and `/api/plugin/gui` for `(attempt, sidecar_gen)`.
    StartFetch { attempt: u64, sidecar_gen: u64 },
    /// Reconcile the host's `Tier::Package` plugins against the new complete snapshot.
    ApplyDiff(SidecarGuiDiff),
    /// Schedule a window wake after `delay_ms` milliseconds for the active retry deadline.
    ScheduleRetry { delay_ms: u64 },
    /// Emit a diagnostic log line.
    Log(String),
}

/// Machine wrapper holding [`SidecarGuiState`] alongside a monotonic fetch attempt allocator.
#[derive(Clone, Debug, Default)]
pub struct SidecarGuiMachine {
    state: SidecarGuiState,
    next_attempt: u64,
}

impl SidecarGuiMachine {
    pub fn state(&self) -> &SidecarGuiState {
        &self.state
    }

    pub fn needs_poll(&self, current_stamp: u64, now_ms: u64) -> bool {
        self.state.needs_poll(current_stamp, now_ms)
    }

    pub fn step(&mut self, event: SidecarGuiEvent) -> Vec<SidecarGuiEffect> {
        step(&mut self.state, &mut self.next_attempt, event)
    }
}

fn alloc_attempt(next_attempt: &mut u64) -> u64 {
    *next_attempt = next_attempt.wrapping_add(1).max(1);
    *next_attempt
}

fn diff_entries(
    prev: &BTreeMap<String, SidecarGuiEntry>,
    next: &BTreeMap<String, SidecarGuiEntry>,
) -> SidecarGuiDiff {
    let mut diff = SidecarGuiDiff::default();
    for (id, entry) in next {
        match prev.get(id) {
            None => diff.added.push(entry.clone()),
            Some(old) if old != entry => diff.updated.push(entry.clone()),
            Some(_) => {}
        }
    }
    for id in prev.keys() {
        if !next.contains_key(id) {
            diff.removed.push(id.clone());
        }
    }
    diff
}

fn take_entries_and_reloads(
    state: SidecarGuiState,
) -> (BTreeMap<String, SidecarGuiEntry>, BTreeMap<String, PackageReloadRequest>) {
    match state {
        SidecarGuiState::Unstarted | SidecarGuiState::Unavailable { .. } => {
            (BTreeMap::new(), BTreeMap::new())
        }
        SidecarGuiState::Fetching { entries, mut active_reloads, queued_reloads, .. } => {
            active_reloads.extend(queued_reloads);
            (entries, active_reloads)
        }
        SidecarGuiState::Synced { entries, .. } | SidecarGuiState::Failed { entries, .. } => {
            (entries, BTreeMap::new())
        }
        SidecarGuiState::RetryWait { entries, reloads, .. }
        | SidecarGuiState::ResyncQueued { entries, reloads } => (entries, reloads),
    }
}

fn start_fetch(
    state: &mut SidecarGuiState,
    next_attempt: &mut u64,
    sidecar_gen: u64,
    retries: u8,
    entries: BTreeMap<String, SidecarGuiEntry>,
    active_reloads: BTreeMap<String, PackageReloadRequest>,
) -> SidecarGuiEffect {
    let attempt = alloc_attempt(next_attempt);
    *state = SidecarGuiState::Fetching {
        attempt,
        sidecar_gen,
        retries,
        entries,
        pending_resync: None,
        active_reloads,
        queued_reloads: BTreeMap::new(),
    };
    SidecarGuiEffect::StartFetch { attempt, sidecar_gen }
}

fn restart_superseded(
    state: &mut SidecarGuiState,
    next_attempt: &mut u64,
    resync_gen: u64,
    entries: BTreeMap<String, SidecarGuiEntry>,
    mut active_reloads: BTreeMap<String, PackageReloadRequest>,
    queued_reloads: BTreeMap<String, PackageReloadRequest>,
) -> Vec<SidecarGuiEffect> {
    active_reloads.extend(queued_reloads);
    vec![start_fetch(
        state,
        next_attempt,
        resync_gen,
        0,
        entries,
        active_reloads,
    )]
}

fn retry_or_fail(
    state: &mut SidecarGuiState,
    sidecar_gen: u64,
    retries: u8,
    now_ms: u64,
    entries: BTreeMap<String, SidecarGuiEntry>,
    reloads: BTreeMap<String, PackageReloadRequest>,
) -> Option<SidecarGuiEffect> {
    let next_retries = retries.saturating_add(1);
    if next_retries <= MAX_RETRIES {
        let delay_ms = retry_delay_ms(next_retries);
        *state = SidecarGuiState::RetryWait {
            sidecar_gen,
            retries: next_retries,
            retry_at_ms: now_ms.saturating_add(delay_ms),
            entries,
            reloads,
        };
        Some(SidecarGuiEffect::ScheduleRetry { delay_ms })
    } else {
        *state = SidecarGuiState::Failed {
            sidecar_gen,
            entries,
        };
        None
    }
}

/// Pure transition function for [`SidecarGuiState`].
pub fn step(
    state: &mut SidecarGuiState,
    next_attempt: &mut u64,
    event: SidecarGuiEvent,
) -> Vec<SidecarGuiEffect> {
    let prev = std::mem::take(state);
    match (prev, event) {
        (
            SidecarGuiState::Unstarted | SidecarGuiState::Unavailable { .. },
            SidecarGuiEvent::ObservedEligible { stamp, .. },
        ) => vec![start_fetch(state, next_attempt, stamp, 0, BTreeMap::new(), BTreeMap::new())],
        (
            SidecarGuiState::ResyncQueued { entries, reloads },
            SidecarGuiEvent::ObservedEligible { stamp, .. },
        ) => vec![start_fetch(state, next_attempt, stamp, 0, entries, reloads)],
        (
            SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries,
                entries,
                pending_resync,
                active_reloads,
                queued_reloads,
            },
            SidecarGuiEvent::ObservedEligible { stamp, .. },
        ) => {
            let next_pending = if stamp != sidecar_gen {
                Some(pending_resync.map_or(stamp, |p| p.max(stamp)))
            } else {
                pending_resync
            };
            *state = SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries,
                entries,
                pending_resync: next_pending,
                active_reloads,
                queued_reloads,
            };
            Vec::new()
        }
        (
            SidecarGuiState::Synced { sidecar_gen, entries },
            SidecarGuiEvent::ObservedEligible { stamp, .. },
        ) => {
            if stamp == sidecar_gen {
                *state = SidecarGuiState::Synced { sidecar_gen, entries };
                Vec::new()
            } else {
                vec![start_fetch(state, next_attempt, stamp, 0, entries, BTreeMap::new())]
            }
        }
        (
            SidecarGuiState::Failed { sidecar_gen, entries },
            SidecarGuiEvent::ObservedEligible { stamp, .. },
        ) => {
            if stamp == sidecar_gen {
                *state = SidecarGuiState::Failed { sidecar_gen, entries };
                Vec::new()
            } else {
                vec![start_fetch(state, next_attempt, stamp, 0, entries, BTreeMap::new())]
            }
        }
        (
            SidecarGuiState::RetryWait {
                sidecar_gen,
                retries,
                retry_at_ms,
                entries,
                reloads,
            },
            SidecarGuiEvent::ObservedEligible { stamp, now_ms },
        ) => {
            if stamp != sidecar_gen {
                vec![start_fetch(state, next_attempt, stamp, 0, entries, reloads)]
            } else if now_ms >= retry_at_ms {
                vec![start_fetch(state, next_attempt, sidecar_gen, retries, entries, reloads)]
            } else {
                let delay_ms = retry_at_ms.saturating_sub(now_ms);
                *state = SidecarGuiState::RetryWait {
                    sidecar_gen,
                    retries,
                    retry_at_ms,
                    entries,
                    reloads,
                };
                vec![SidecarGuiEffect::ScheduleRetry { delay_ms }]
            }
        }
        (prev, SidecarGuiEvent::ObservedUnavailable { stamp, reason }) => {
            let already_same = matches!(
                prev,
                SidecarGuiState::Unavailable {
                    observed_stamp,
                    reason: prev_reason,
                } if observed_stamp == stamp && prev_reason == reason
            );
            if already_same {
                *state = prev;
                return Vec::new();
            }
            let (prev_entries, _) = take_entries_and_reloads(prev);
            let mut effects = Vec::new();
            if reason == UnavailableReason::NoHomeDir {
                effects.push(SidecarGuiEffect::Log(
                    "sidecar GUI plugin discovery skipped: user home directory is unavailable"
                        .to_owned(),
                ));
            }
            if !prev_entries.is_empty() {
                effects.push(SidecarGuiEffect::ApplyDiff(SidecarGuiDiff {
                    removed: prev_entries.into_keys().collect(),
                    ..Default::default()
                }));
            }
            *state = SidecarGuiState::Unavailable {
                observed_stamp: stamp,
                reason,
            };
            effects
        }
        (
            SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries,
                entries,
                pending_resync,
                active_reloads,
                queued_reloads,
            },
            SidecarGuiEvent::ResyncRequested,
        ) => {
            *state = SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries,
                entries,
                pending_resync: Some(pending_resync.map_or(sidecar_gen, |p| p.max(sidecar_gen))),
                active_reloads,
                queued_reloads,
            };
            Vec::new()
        }
        (prev, SidecarGuiEvent::ResyncRequested) => {
            let (entries, reloads) = take_entries_and_reloads(prev);
            *state = SidecarGuiState::ResyncQueued { entries, reloads };
            Vec::new()
        }
        (
            SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries,
                entries,
                pending_resync,
                active_reloads,
                mut queued_reloads,
            },
            SidecarGuiEvent::ReloadRequested(req),
        ) => {
            queued_reloads.insert(req.plugin_id.clone(), req);
            *state = SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries,
                entries,
                pending_resync: Some(pending_resync.map_or(sidecar_gen, |p| p.max(sidecar_gen))),
                active_reloads,
                queued_reloads,
            };
            Vec::new()
        }
        (
            prev @ (SidecarGuiState::Unstarted | SidecarGuiState::Unavailable { .. }),
            SidecarGuiEvent::ReloadRequested(_),
        ) => {
            *state = prev;
            Vec::new()
        }
        (prev, SidecarGuiEvent::ReloadRequested(req)) => {
            let (entries, mut reloads) = take_entries_and_reloads(prev);
            reloads.insert(req.plugin_id.clone(), req);
            *state = SidecarGuiState::ResyncQueued { entries, reloads };
            Vec::new()
        }
        (
            SidecarGuiState::Fetching {
                attempt: cur,
                entries: prev_entries,
                pending_resync,
                active_reloads,
                queued_reloads,
                ..
            },
            SidecarGuiEvent::FetchSuperseded { attempt, stamp },
        ) if cur == attempt => {
            let resync_gen = pending_resync.map_or(stamp, |p| p.max(stamp));
            restart_superseded(
                state,
                next_attempt,
                resync_gen,
                prev_entries,
                active_reloads,
                queued_reloads,
            )
        }
        (
            SidecarGuiState::Fetching {
                attempt: cur,
                sidecar_gen: cur_gen,
                retries,
                entries: prev_entries,
                pending_resync,
                mut active_reloads,
                queued_reloads,
            },
            SidecarGuiEvent::Fetched {
                attempt,
                sidecar_gen,
                entries,
                partial_error,
                deferred_reloads,
                now_ms,
            },
        ) if cur == attempt && cur_gen == sidecar_gen => {
            // A newer scope generation superseded this fetch (e.g. switching A -> B -> A while B
            // was in flight): preserve the current inventory and immediately start the latest
            // fetch instead of applying an obsolete snapshot and tearing down active plugins.
            if let Some(resync_gen) = pending_resync.filter(|&g| g != cur_gen) {
                return restart_superseded(
                    state,
                    next_attempt,
                    resync_gen,
                    prev_entries,
                    active_reloads,
                    queued_reloads,
                );
            }
            let next_map: BTreeMap<String, SidecarGuiEntry> =
                entries.into_iter().map(|e| (e.server_id.clone(), e)).collect();
            let mut diff = diff_entries(&prev_entries, &next_map);
            if partial_error.is_none() || deferred_reloads.is_empty() {
                diff.force_reloads = std::mem::take(&mut active_reloads).into_values().collect();
            } else {
                let mut kept = BTreeMap::new();
                for (id, req) in std::mem::take(&mut active_reloads) {
                    if deferred_reloads.contains(&id) {
                        kept.insert(id, req);
                    } else {
                        diff.force_reloads.push(req);
                    }
                }
                active_reloads = kept;
            }
            let mut effects = Vec::new();
            if !diff.is_empty() {
                effects.push(SidecarGuiEffect::ApplyDiff(diff));
            }
            if let Some(err) = partial_error {
                effects.push(SidecarGuiEffect::Log(format!(
                    "sidecar GUI plugin project discovery incomplete: {err}"
                )));
                if let Some(resync_gen) = pending_resync {
                    active_reloads.extend(queued_reloads);
                    effects.push(start_fetch(
                        state,
                        next_attempt,
                        resync_gen,
                        0,
                        next_map,
                        active_reloads,
                    ));
                } else {
                    effects.extend(retry_or_fail(
                        state,
                        sidecar_gen,
                        retries,
                        now_ms,
                        next_map,
                        active_reloads,
                    ));
                }
            } else if let Some(resync_gen) = pending_resync {
                effects.push(start_fetch(
                    state,
                    next_attempt,
                    resync_gen,
                    0,
                    next_map,
                    queued_reloads,
                ));
            } else {
                *state = SidecarGuiState::Synced {
                    sidecar_gen,
                    entries: next_map,
                };
            }
            effects
        }
        (
            SidecarGuiState::Fetching {
                attempt: cur,
                sidecar_gen: cur_gen,
                entries: prev_entries,
                pending_resync,
                active_reloads,
                queued_reloads,
                ..
            },
            SidecarGuiEvent::Unsupported {
                attempt,
                sidecar_gen,
            },
        ) if cur == attempt && cur_gen == sidecar_gen => {
            if let Some(resync_gen) = pending_resync.filter(|&g| g != cur_gen) {
                return restart_superseded(
                    state,
                    next_attempt,
                    resync_gen,
                    prev_entries,
                    active_reloads,
                    queued_reloads,
                );
            }
            let empty = BTreeMap::new();
            let diff = diff_entries(&prev_entries, &empty);
            let mut effects = Vec::new();
            if !diff.is_empty() {
                effects.push(SidecarGuiEffect::ApplyDiff(diff));
            }
            *state = SidecarGuiState::Synced {
                sidecar_gen: cur_gen,
                entries: empty,
            };
            effects
        }
        (
            SidecarGuiState::Fetching {
                attempt: cur,
                sidecar_gen: cur_gen,
                retries,
                entries,
                pending_resync,
                mut active_reloads,
                queued_reloads,
            },
            SidecarGuiEvent::FetchFailed {
                attempt,
                sidecar_gen,
                error,
                now_ms,
            },
        ) if cur == attempt && cur_gen == sidecar_gen => {
            if let Some(resync_gen) = pending_resync.filter(|&g| g != cur_gen) {
                return restart_superseded(
                    state,
                    next_attempt,
                    resync_gen,
                    entries,
                    active_reloads,
                    queued_reloads,
                );
            }
            let mut effects = vec![SidecarGuiEffect::Log(format!(
                "sidecar GUI plugin sync failed: {error}"
            ))];
            if let Some(resync_gen) = pending_resync {
                active_reloads.extend(queued_reloads);
                effects.push(start_fetch(state, next_attempt, resync_gen, 0, entries, active_reloads));
            } else {
                effects.extend(retry_or_fail(
                    state,
                    sidecar_gen,
                    retries,
                    now_ms,
                    entries,
                    active_reloads,
                ));
            }
            effects
        }
        (other, _) => {
            *state = other;
            Vec::new()
        }
    }
}