//! Explicit state machine for syncing local-sidecar Psychoscript `./gui-experimental` plugins.
//!
//! Pure transitions only: callers perform HTTP fetches, disk reads, plugin adoption/teardown,
//! retry timers, and logging according to the returned [`SidecarGuiEffect`] values.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use serde_json::Value;

/// Maximum automatic retries after transient local-sidecar fetch failures before waiting for
/// the next sidecar generation change or `plugin.updated` event.
pub const MAX_RETRIES: u8 = 4;

/// Backoff delay (milliseconds) for consecutive retry `retries` (1-based: 1s, 2s, 4s, 8s).
pub fn retry_delay_ms(retries: u8) -> u64 {
    let shift = retries.saturating_sub(1).min(3);
    1_000u64 << shift
}

/// Snapshot of one active local-sidecar Psychoscript GUI plugin returned by
/// `GET /api/plugin` + `GET /api/plugin/gui`.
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
}

/// Changes to apply to the host's `Tier::Package` plugins after a snapshot transition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SidecarGuiDiff {
    /// Newly discovered server GUI plugin IDs.
    pub added: Vec<SidecarGuiEntry>,
    /// Existing server GUI plugin IDs whose directory, manifest, revision, options, or provenance changed.
    pub updated: Vec<SidecarGuiEntry>,
    /// Server GUI plugin IDs that are no longer active and must be unloaded.
    pub removed: Vec<String>,
}

impl SidecarGuiDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.updated.is_empty() && self.removed.is_empty()
    }
}

/// Explicit state of local-sidecar GUI plugin synchronization.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SidecarGuiState {
    /// No local-sidecar GUI snapshot has been synced yet (or the local sidecar disconnected).
    #[default]
    Idle,
    /// A background `/api/plugin` + `/api/plugin/gui` fetch is in flight for `(attempt, sidecar_gen)`.
    Fetching {
        attempt: u64,
        sidecar_gen: u64,
        retries: u8,
        entries: BTreeMap<String, SidecarGuiEntry>,
        /// A newer `sidecar_gen` or `plugin.updated` arrived while this fetch was in flight.
        pending_resync: Option<u64>,
    },
    /// Synchronized with the local sidecar at `sidecar_gen`.
    Synced {
        sidecar_gen: u64,
        entries: BTreeMap<String, SidecarGuiEntry>,
    },
    /// Waiting after a transient fetch failure before retrying or accepting a fresh trigger.
    Backoff {
        sidecar_gen: u64,
        retries: u8,
        entries: BTreeMap<String, SidecarGuiEntry>,
    },
}

/// Input events driving [`SidecarGuiState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarGuiEvent {
    /// Local sidecar became available, changed generation, or emitted `plugin.updated`.
    SyncRequested { sidecar_gen: u64 },
    /// Scheduled retry timer expired after a transient failure.
    RetryDue { sidecar_gen: u64 },
    /// Background fetch succeeded with the complete set of active Psychoscript GUI plugins.
    Fetched {
        attempt: u64,
        sidecar_gen: u64,
        entries: Vec<SidecarGuiEntry>,
    },
    /// Server does not implement `/api/plugin` or `/api/plugin/gui` (`404`/`405`/`501`).
    Unsupported { attempt: u64, sidecar_gen: u64 },
    /// Background fetch failed transiently (e.g. sidecar starting up or restarting).
    FetchFailed {
        attempt: u64,
        sidecar_gen: u64,
        error: String,
    },
    /// Local sidecar is unavailable, disabled, or replaced by a non-local server.
    Disconnected,
}

/// Host effects returned by [`step`] / [`SidecarGuiMachine::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarGuiEffect {
    /// Spawn a background fetch of `/api/plugin` and `/api/plugin/gui` for `(attempt, sidecar_gen)`.
    StartFetch { attempt: u64, sidecar_gen: u64 },
    /// Apply the added/updated/removed package plugin diff to all live windows.
    ApplyDiff(SidecarGuiDiff),
    /// Schedule a `RetryDue { sidecar_gen }` event after `delay_ms` milliseconds.
    ScheduleRetry { sidecar_gen: u64, delay_ms: u64 },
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

/// Pure transition function for [`SidecarGuiState`].
pub fn step(
    state: &mut SidecarGuiState,
    next_attempt: &mut u64,
    event: SidecarGuiEvent,
) -> Vec<SidecarGuiEffect> {
    let prev = std::mem::take(state);
    match (prev, event) {
        (SidecarGuiState::Idle, SidecarGuiEvent::SyncRequested { sidecar_gen }) => {
            let attempt = alloc_attempt(next_attempt);
            *state = SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries: 0,
                entries: BTreeMap::new(),
                pending_resync: None,
            };
            vec![SidecarGuiEffect::StartFetch { attempt, sidecar_gen }]
        }
        (
            SidecarGuiState::Fetching {
                attempt,
                sidecar_gen: cur_gen,
                retries,
                entries,
                pending_resync,
            },
            SidecarGuiEvent::SyncRequested { sidecar_gen },
        ) => {
            let queued = Some(pending_resync.map_or(sidecar_gen, |p| p.max(sidecar_gen)).max(cur_gen));
            *state = SidecarGuiState::Fetching {
                attempt,
                sidecar_gen: cur_gen,
                retries,
                entries,
                pending_resync: queued,
            };
            Vec::new()
        }
        (
            SidecarGuiState::Synced { entries, .. } | SidecarGuiState::Backoff { entries, .. },
            SidecarGuiEvent::SyncRequested { sidecar_gen },
        ) => {
            let attempt = alloc_attempt(next_attempt);
            *state = SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries: 0,
                entries,
                pending_resync: None,
            };
            vec![SidecarGuiEffect::StartFetch { attempt, sidecar_gen }]
        }
        (
            SidecarGuiState::Backoff {
                sidecar_gen: cur_gen,
                retries,
                entries,
            },
            SidecarGuiEvent::RetryDue { sidecar_gen },
        ) if cur_gen == sidecar_gen => {
            let attempt = alloc_attempt(next_attempt);
            *state = SidecarGuiState::Fetching {
                attempt,
                sidecar_gen,
                retries,
                entries,
                pending_resync: None,
            };
            vec![SidecarGuiEffect::StartFetch { attempt, sidecar_gen }]
        }
        (
            SidecarGuiState::Fetching {
                attempt: cur,
                entries: prev_entries,
                pending_resync,
                ..
            },
            SidecarGuiEvent::Fetched {
                attempt,
                sidecar_gen,
                entries,
            },
        ) if cur == attempt => {
            let next_map: BTreeMap<String, SidecarGuiEntry> =
                entries.into_iter().map(|e| (e.server_id.clone(), e)).collect();
            let diff = diff_entries(&prev_entries, &next_map);
            let mut effects = Vec::new();
            if !diff.is_empty() {
                effects.push(SidecarGuiEffect::ApplyDiff(diff));
            }
            if let Some(resync_gen) = pending_resync {
                let next_att = alloc_attempt(next_attempt);
                *state = SidecarGuiState::Fetching {
                    attempt: next_att,
                    sidecar_gen: resync_gen,
                    retries: 0,
                    entries: next_map,
                    pending_resync: None,
                };
                effects.push(SidecarGuiEffect::StartFetch {
                    attempt: next_att,
                    sidecar_gen: resync_gen,
                });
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
                entries: prev_entries,
                pending_resync,
                ..
            },
            SidecarGuiEvent::Unsupported {
                attempt,
                sidecar_gen,
            },
        ) if cur == attempt => {
            let empty = BTreeMap::new();
            let diff = diff_entries(&prev_entries, &empty);
            let mut effects = Vec::new();
            if !diff.is_empty() {
                effects.push(SidecarGuiEffect::ApplyDiff(diff));
            }
            if let Some(resync_gen) = pending_resync.filter(|&g| g != sidecar_gen) {
                let next_att = alloc_attempt(next_attempt);
                *state = SidecarGuiState::Fetching {
                    attempt: next_att,
                    sidecar_gen: resync_gen,
                    retries: 0,
                    entries: empty,
                    pending_resync: None,
                };
                effects.push(SidecarGuiEffect::StartFetch {
                    attempt: next_att,
                    sidecar_gen: resync_gen,
                });
            } else {
                *state = SidecarGuiState::Synced {
                    sidecar_gen,
                    entries: empty,
                };
            }
            effects
        }
        (
            SidecarGuiState::Fetching {
                attempt: cur,
                retries,
                entries,
                pending_resync,
                ..
            },
            SidecarGuiEvent::FetchFailed {
                attempt,
                sidecar_gen,
                error,
            },
        ) if cur == attempt => {
            let mut effects = vec![SidecarGuiEffect::Log(format!(
                "sidecar GUI plugin sync failed: {error}"
            ))];
            if let Some(resync_gen) = pending_resync {
                let next_att = alloc_attempt(next_attempt);
                *state = SidecarGuiState::Fetching {
                    attempt: next_att,
                    sidecar_gen: resync_gen,
                    retries: 0,
                    entries,
                    pending_resync: None,
                };
                effects.push(SidecarGuiEffect::StartFetch {
                    attempt: next_att,
                    sidecar_gen: resync_gen,
                });
            } else {
                let next_retries = retries.saturating_add(1);
                if next_retries <= MAX_RETRIES {
                    effects.push(SidecarGuiEffect::ScheduleRetry {
                        sidecar_gen,
                        delay_ms: retry_delay_ms(next_retries),
                    });
                }
                *state = SidecarGuiState::Backoff {
                    sidecar_gen,
                    retries: next_retries.min(MAX_RETRIES),
                    entries,
                };
            }
            effects
        }
        (prev, SidecarGuiEvent::Disconnected) => {
            let removed: Vec<String> = match prev {
                SidecarGuiState::Idle => Vec::new(),
                SidecarGuiState::Fetching { entries, .. }
                | SidecarGuiState::Synced { entries, .. }
                | SidecarGuiState::Backoff { entries, .. } => entries.into_keys().collect(),
            };
            *state = SidecarGuiState::Idle;
            if removed.is_empty() {
                Vec::new()
            } else {
                vec![SidecarGuiEffect::ApplyDiff(SidecarGuiDiff {
                    removed,
                    ..Default::default()
                })]
            }
        }
        (other, _) => {
            *state = other;
            Vec::new()
        }
    }
}