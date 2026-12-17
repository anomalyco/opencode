//! One-shot, lazy, silent Electron -> Rune in-app browser cookie migration.
//!
//! Lifecycle invariants:
//! - Never runs on app launch and never spawns the CEF browser engine.
//! - Claims migration atomically in `opencode.sqlite` (`plugin.browser/rune.electronCookiesMigrated`)
//!   with stale-crash recovery so sibling windows opening simultaneously can never race.
//! - Runs lazily once the CEF browser engine first reaches `Ready` with cookie support AND Rune's
//!   live CEF profile confirms `0` non-probe cookies (engine errors defer cleanly without assuming
//!   an empty profile).
//! - Reads, silently decrypts, sanitizes (`prepare_for_import`), and chunks into exact serialized
//!   JSON batches (`<= 1,000` cookies / `<= 2 MiB`) completely off the UI thread.
//! - Streams batches sequentially (1 in flight) with engine-side write-time guards: batch 0 sets
//!   `only_if_empty = true` and every batch sets `preserve_existing = true` so a mid-migration
//!   sign-in can never be overwritten.
//! - Never displays an error toast or dialog; settles cleanly on completion, absence of an Electron
//!   cookie DB, non-empty Rune profile, denied/unavailable silent key, read failure, or manual
//!   cookie import / clear.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use browser_pane::cookies::ProfileEvent;
use browser_pane::cookies::database::SnapshotScratch;
use browser_pane::cookies::electron::{SilentElectronRead, read_electron_cookies_silent};
use browser_pane::cookies::format::prepare_for_import;
use browser_pane::protocol::WireCookie;
use rune::time::Instant;

use super::cookie_import::{ANSWER_TIMEOUT, batches, engine_up};
use crate::App;

const MARKER_NAMESPACE: &str = "plugin.browser";
const MARKER_KEY: &str = "rune.electronCookiesMigrated";
const CLAIM_STALE_MS: i64 = 5 * 60 * 1000;

static CLAIM_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkerStatus {
    Claimable,
    InProgressOther,
    Settled,
}

fn build_claim_payload(now_ms: i64) -> String {
    let seq = CLAIM_SEQ.fetch_add(1, Ordering::Relaxed);
    serde_json::json!({
        "status": "in_progress",
        "pid": std::process::id(),
        "seq": seq,
        "at": now_ms,
    })
    .to_string()
}

fn is_recoverable_key_unavailable(val: &serde_json::Value) -> bool {
    if val.get("status").and_then(|s| s.as_str()) != Some("key_unavailable") { return false; }
    if matches!(val.get("stage").and_then(|s| s.as_str()), Some("keychain_locked" | "suppress_failed")) { return true; }
    val.get("app_version").and_then(|s| s.as_str()) != Some(crate::updater::build_version())
}

fn classify_marker(raw: Option<&str>, now_ms: i64, current_pid: u32) -> MarkerStatus {
    let Some(raw) = raw else { return MarkerStatus::Claimable };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else { return MarkerStatus::Settled };
    if val.get("status").and_then(|s| s.as_str()) != Some("in_progress") {
        return if is_recoverable_key_unavailable(&val) { MarkerStatus::Claimable } else { MarkerStatus::Settled };
    }
    let pid = val.get("pid").and_then(|v| v.as_u64()).and_then(|v| u32::try_from(v).ok());
    let at = val.get("at").and_then(|v| v.as_i64()).unwrap_or(0);
    if pid == Some(current_pid) { return MarkerStatus::InProgressOther; }
    if opencode_storage::holds_profile() == Some(true) || now_ms.saturating_sub(at) >= CLAIM_STALE_MS {
        MarkerStatus::Claimable
    } else {
        MarkerStatus::InProgressOther
    }
}

fn is_marker_settled(raw: Option<&str>) -> bool {
    let Some(raw) = raw else { return false };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else { return true };
    val.get("status").and_then(|s| s.as_str()) != Some("in_progress") && !is_recoverable_key_unavailable(&val)
}

/// Worker-thread output after read, silent decryption, `prepare_for_import`, and exact JSON batching.
pub(super) enum PreparedElectronRead {
    Ready {
        source_dir: PathBuf,
        batches: Vec<Vec<WireCookie>>,
        failed: u32,
        protected: u32,
        skipped: u32,
    },
    NoSource,
    KeyUnavailable { source_dir: PathBuf, os_status: Option<i32>, stage: &'static str },
    Failed,
}

type ReadSlot = Arc<Mutex<Option<PreparedElectronRead>>>;

pub(super) struct SendingState {
    claim: String,
    source_dir: PathBuf,
    batches: Vec<Vec<WireCookie>>,
    in_flight: Option<u64>,
    sent_batches: u32,
    imported: u32,
    failed: u32,
    protected: u32,
    skipped: u32,
    deadline: Instant,
}

/// Explicit state machine for lazy one-shot Electron -> Rune browser cookie migration.
#[derive(Default)]
pub(super) enum State {
    /// Waiting for storage readiness and first live CEF engine ready (never spawns the engine).
    #[default]
    Idle,
    /// Won the atomic storage claim; about to request Rune's live CEF profile cookie listing.
    AwaitingProfileCheck {
        claim: String,
    },
    /// Asked the live CEF engine to list Rune's existing profile cookies (`request_id`).
    CheckingProfile {
        claim: String,
        request_id: u64,
        deadline: Instant,
    },
    /// Profile confirmed empty; about to spawn the off-UI-thread Electron reader/sanitizer worker.
    SpawningWorker {
        claim: String,
    },
    /// Background worker is reading, decrypting, sanitizing, and chunking Electron's cookie DB.
    Reading {
        claim: String,
        slot: ReadSlot,
        deadline: Instant,
    },
    /// Streaming sanitized cookie batches sequentially (1 in flight) into Rune's CEF profile.
    Sending(Box<SendingState>),
    /// Transiently deferred for this run (e.g. another window holds claim, engine error/lost).
    Deferred,
    /// Permanently settled (terminal marker already existed or was persisted to `opencode.sqlite`).
    Settled,
}

impl State {
    #[inline]
    pub(super) fn is_idle(&self) -> bool {
        matches!(self, Self::Idle | Self::Deferred | Self::Settled)
    }

    #[inline]
    pub(super) fn is_unstarted(&self) -> bool {
        matches!(self, Self::Idle)
    }

    #[inline]
    pub(super) fn deadline(&self) -> Option<Instant> {
        match self {
            Self::CheckingProfile { deadline, .. } | Self::Reading { deadline, .. } => Some(*deadline),
            Self::Sending(s) => Some(s.deadline),
            Self::Idle
            | Self::AwaitingProfileCheck { .. }
            | Self::SpawningWorker { .. }
            | Self::Deferred
            | Self::Settled => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettleReason {
    Imported,
    NoSource,
    EmptySource,
    ProfileNonEmpty,
    KeyUnavailable,
    ReadFailed,
    Preempted,
}

impl SettleReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Imported => "imported",
            Self::NoSource => "no_source",
            Self::EmptySource => "empty_source",
            Self::ProfileNonEmpty => "profile_non_empty",
            Self::KeyUnavailable => "key_unavailable",
            Self::ReadFailed => "read_failed",
            Self::Preempted => "preempted",
        }
    }
}

pub(super) enum Event {
    MarkerPresent,
    ClaimBusy,
    ClaimWon {
        claim: String,
    },
    ProfileCheckSent {
        request_id: Option<u64>,
        now: Instant,
    },
    ProfileCounted {
        count: usize,
    },
    ProfileCheckFailed,
    WorkerStarted {
        slot: Option<ReadSlot>,
        now: Instant,
    },
    ReadFinished {
        result: PreparedElectronRead,
        now: Instant,
    },
    SendNextBatch,
    BatchSent {
        request_id: Option<u64>,
        now: Instant,
    },
    BatchAcked {
        request_id: u64,
        imported: u32,
        failed: u32,
        skipped_existing: u32,
        aborted_nonempty: bool,
        error: bool,
        now: Instant,
    },
    PreemptedByUser {
        persist_marker: bool,
    },
    EngineLost,
    TimedOut,
}

pub(super) enum Effect {
    RequestProfileCookies,
    SpawnReadWorker,
    SendBatch {
        cookies: Vec<WireCookie>,
        only_if_empty: bool,
        preserve_existing: bool,
    },
    PersistSettled {
        reason: SettleReason,
        source_dir: Option<PathBuf>,
        imported: u32,
        failed: u32,
        protected: u32,
        skipped: u32,
        os_status: Option<i32>,
        stage: Option<&'static str>,
    },
    ReleaseClaim(String),
    InvalidateCookieCount,
    LogDeferred(&'static str),
}

fn settle_empty(reason: SettleReason) -> Effect {
    Effect::PersistSettled { reason, source_dir: None, imported: 0, failed: 0, protected: 0, skipped: 0, os_status: None, stage: None }
}

fn defer_with_release(claim: String, tag: &'static str) -> (State, Vec<Effect>) {
    (State::Deferred, vec![Effect::ReleaseClaim(claim), Effect::LogDeferred(tag)])
}

fn settle_sending(s: SendingState, reason: SettleReason) -> (State, Vec<Effect>) {
    let mut effects = Vec::new();
    if s.imported > 0 {
        effects.push(Effect::InvalidateCookieCount);
    }
    effects.push(Effect::PersistSettled {
        reason,
        source_dir: Some(s.source_dir),
        imported: s.imported,
        failed: s.failed,
        protected: s.protected,
        skipped: s.skipped,
        os_status: None,
        stage: None,
    });
    (State::Settled, effects)
}

fn finish_interrupted(s: SendingState, deferred_tag: &'static str) -> (State, Vec<Effect>) {
    if s.imported > 0 {
        settle_sending(s, SettleReason::Imported)
    } else {
        defer_with_release(s.claim, deferred_tag)
    }
}

/// Pure transition function for the Electron -> Rune browser cookie migration state machine.
/// Performs zero I/O; returns effects for the caller to execute.
pub(super) fn step(state: &mut State, event: Event) -> Vec<Effect> {
    let current = std::mem::take(state);
    let (next, effects) = match (current, event) {
        (State::Settled, _) => (State::Settled, Vec::new()),
        (_, Event::MarkerPresent) => (State::Settled, Vec::new()),

        (prev, Event::PreemptedByUser { persist_marker }) => {
            let mut effects = Vec::new();
            let (source_dir, imported, failed, protected, skipped) = match prev {
                State::Sending(s) => (Some(s.source_dir), s.imported, s.failed, s.protected, s.skipped),
                _ => (None, 0, 0, 0, 0),
            };
            if imported > 0 {
                effects.push(Effect::InvalidateCookieCount);
            }
            if persist_marker {
                effects.push(Effect::PersistSettled {
                    reason: if imported > 0 { SettleReason::Imported } else { SettleReason::Preempted },
                    source_dir, imported, failed, protected, skipped, os_status: None, stage: None,
                });
            }
            (State::Settled, effects)
        }

        (State::Idle, Event::ClaimBusy) => {
            (State::Deferred, vec![Effect::LogDeferred("claimed_by_other_window")])
        }
        (State::Idle, Event::ClaimWon { claim }) => {
            (State::AwaitingProfileCheck { claim }, vec![Effect::RequestProfileCookies])
        }

        (State::AwaitingProfileCheck { claim }, Event::ProfileCheckSent { request_id: Some(request_id), now }) => (
            State::CheckingProfile { claim, request_id, deadline: now + ANSWER_TIMEOUT },
            Vec::new(),
        ),
        (State::AwaitingProfileCheck { claim }, Event::ProfileCheckSent { request_id: None, .. }) => {
            defer_with_release(claim, "request_profile_cookies_failed")
        }

        (State::CheckingProfile { .. }, Event::ProfileCounted { count }) if count > 0 => (
            State::Settled,
            vec![settle_empty(SettleReason::ProfileNonEmpty)],
        ),
        (State::CheckingProfile { claim, .. }, Event::ProfileCounted { count: 0 }) => (
            State::SpawningWorker { claim },
            vec![Effect::SpawnReadWorker],
        ),
        (State::CheckingProfile { claim, .. }, Event::ProfileCheckFailed) => {
            defer_with_release(claim, "profile_check_error")
        }
        (State::CheckingProfile { claim, .. }, Event::EngineLost) => {
            defer_with_release(claim, "engine_lost_during_profile_check")
        }
        (State::CheckingProfile { claim, .. }, Event::TimedOut) => {
            defer_with_release(claim, "timeout_during_profile_check")
        }

        (State::SpawningWorker { claim }, Event::WorkerStarted { slot: Some(slot), now }) => (
            State::Reading { claim, slot, deadline: now + ANSWER_TIMEOUT },
            Vec::new(),
        ),
        (State::SpawningWorker { claim }, Event::WorkerStarted { slot: None, .. }) => {
            defer_with_release(claim, "worker_spawn_failed")
        }

        (State::Reading { claim, .. }, Event::ReadFinished { result, now }) => match result {
            PreparedElectronRead::NoSource => (State::Settled, vec![settle_empty(SettleReason::NoSource)]),
            PreparedElectronRead::KeyUnavailable { source_dir, os_status, stage } => (
                State::Settled,
                vec![Effect::PersistSettled {
                    reason: SettleReason::KeyUnavailable,
                    source_dir: Some(source_dir), imported: 0, failed: 0, protected: 0, skipped: 0,
                    os_status, stage: Some(stage),
                }],
            ),
            PreparedElectronRead::Failed => (State::Settled, vec![settle_empty(SettleReason::ReadFailed)]),
            PreparedElectronRead::Ready { source_dir, batches, failed, protected, skipped } => {
                if batches.is_empty() {
                    (
                        State::Settled,
                        vec![Effect::PersistSettled {
                            reason: SettleReason::EmptySource,
                            source_dir: Some(source_dir), imported: 0, failed, protected, skipped,
                            os_status: None, stage: None,
                        }],
                    )
                } else {
                    (
                        State::Sending(Box::new(SendingState {
                            claim,
                            source_dir,
                            batches,
                            in_flight: None,
                            sent_batches: 0,
                            imported: 0,
                            failed,
                            protected,
                            skipped,
                            deadline: now + ANSWER_TIMEOUT,
                        })),
                        Vec::new(),
                    )
                }
            }
        },
        (State::Reading { claim, .. }, Event::TimedOut) => {
            defer_with_release(claim, "timeout_during_electron_read")
        }

        (State::Sending(mut s), Event::SendNextBatch) => {
            if s.in_flight.is_some() {
                (State::Sending(s), Vec::new())
            } else if let Some(cookies) = s.batches.pop() {
                let only_if_empty = s.sent_batches == 0;
                (
                    State::Sending(s),
                    vec![Effect::SendBatch { cookies, only_if_empty, preserve_existing: true }],
                )
            } else {
                let reason = if s.imported > 0 { SettleReason::Imported } else { SettleReason::EmptySource };
                settle_sending(*s, reason)
            }
        }

        (State::Sending(mut s), Event::BatchSent { request_id: Some(id), now }) => {
            s.in_flight = Some(id);
            s.sent_batches = s.sent_batches.saturating_add(1);
            s.deadline = now + ANSWER_TIMEOUT;
            (State::Sending(s), Vec::new())
        }
        (State::Sending(s), Event::BatchSent { request_id: None, .. } | Event::EngineLost | Event::TimedOut) => {
            finish_interrupted(*s, "interrupted_during_send")
        }

        (
            State::Sending(mut s),
            Event::BatchAcked {
                request_id,
                imported,
                failed,
                skipped_existing,
                aborted_nonempty,
                error,
                now,
            },
        ) => {
            if s.in_flight != Some(request_id) {
                (State::Sending(s), Vec::new())
            } else {
                s.in_flight = None;
                if aborted_nonempty {
                    if s.imported > 0 {
                        settle_sending(*s, SettleReason::Imported)
                    } else {
                        (State::Settled, vec![settle_empty(SettleReason::ProfileNonEmpty)])
                    }
                } else if error && s.imported == 0 {
                    defer_with_release(s.claim, "import_batch_error")
                } else {
                    s.imported = s.imported.saturating_add(imported);
                    s.failed = s.failed.saturating_add(failed);
                    s.skipped = s.skipped.saturating_add(skipped_existing);
                    s.deadline = now + ANSWER_TIMEOUT;
                    if s.batches.is_empty() {
                        let reason = if s.imported > 0 {
                            SettleReason::Imported
                        } else {
                            SettleReason::EmptySource
                        };
                        settle_sending(*s, reason)
                    } else {
                        (State::Sending(s), Vec::new())
                    }
                }
            }
        }

        (other, _) => (other, Vec::new()),
    };
    *state = next;
    effects
}

impl App {
    /// Preempts silent Electron cookie migration when the user starts a manual import or clear.
    pub(super) fn preempt_electron_cookie_migration(&mut self) {
        if matches!(rune::Tracked::untracked(&self.workspace_panes.browser).cookies.migration, State::Settled) {
            return;
        }
        let persist_marker = self.persists()
            && crate::storage::on_disk()
            && crate::storage::is_ready()
            && !is_marker_settled(crate::storage::text(MARKER_NAMESPACE, MARKER_KEY).as_deref());
        let effects = step(
            &mut self.workspace_panes.browser.cookies.migration,
            Event::PreemptedByUser { persist_marker },
        );
        self.apply_migration_effects(effects, Instant::now());
    }

    /// Drives the one-shot lazy Electron cookie migration state machine. Returns true when state
    /// changed in a way that updates cookie count or browser UI.
    pub(super) fn pump_electron_cookie_migration(&mut self, connected: bool, ready: bool) -> bool {
        let now = Instant::now();
        let is_done = matches!(
            rune::Tracked::untracked(&self.workspace_panes.browser).cookies.migration,
            State::Settled | State::Deferred
        );
        if is_done {
            return false;
        }
        if !self.persists() || !crate::storage::on_disk() || self.use_mock_browser() || self.browser_unsupported() {
            return false;
        }

        let mut changed = false;

        // 1. Trigger once lazily when the engine is already live & ready and storage is hydrated.
        if matches!(rune::Tracked::untracked(&self.workspace_panes.browser).cookies.migration, State::Idle) {
            if !connected || !ready || !crate::storage::is_ready() {
                return false;
            }
            let pane = rune::Tracked::untracked(&self.workspace_panes.browser);
            if !engine_up(&pane.host) || pane.cookies.import.is_some() || pane.cookies.clear.is_some() {
                return false;
            }
            let now_ms = crate::wall_ms();
            let current_pid = std::process::id();
            let claim = build_claim_payload(now_ms);
            let event = match crate::storage::try_claim(MARKER_NAMESPACE, MARKER_KEY, claim.clone(), move |existing| {
                classify_marker(existing, now_ms, current_pid) == MarkerStatus::Claimable
            }) {
                opencode_storage::StateClaim::Claimed => Event::ClaimWon { claim },
                opencode_storage::StateClaim::Rejected(existing) => {
                    match classify_marker(existing.as_deref(), now_ms, current_pid) {
                        MarkerStatus::Settled => Event::MarkerPresent,
                        MarkerStatus::InProgressOther | MarkerStatus::Claimable => Event::ClaimBusy,
                    }
                }
                opencode_storage::StateClaim::Unavailable => return false,
            };
            let effects = step(&mut self.workspace_panes.browser.cookies.migration, event);
            changed |= self.apply_migration_effects(effects, now);
            return changed;
        }

        // Stop immediately if a sibling window settled or preempted the marker while we ran.
        if is_marker_settled(crate::storage::text(MARKER_NAMESPACE, MARKER_KEY).as_deref()) {
            let effects = step(&mut self.workspace_panes.browser.cookies.migration, Event::MarkerPresent);
            changed |= self.apply_migration_effects(effects, now);
            return changed;
        }

        // 2. Advance active phases (`CheckingProfile`, `Reading`, `Sending`).
        let checking_req = match &rune::Tracked::untracked(&self.workspace_panes.browser).cookies.migration {
            State::CheckingProfile { request_id, deadline, .. } => Some((*request_id, *deadline)),
            _ => None,
        };
        if let Some((req_id, deadline)) = checking_req {
            let pane = &mut self.workspace_panes.browser;
            let listed = pane.host.take_profile_events_matching(|ev| {
                matches!(ev, ProfileEvent::CookiesListed { request_id, .. } if *request_id == req_id)
            });
            let event = if let Some(ProfileEvent::CookiesListed { cookies, error, .. }) = listed.into_iter().next() {
                if error.is_some() {
                    Some(Event::ProfileCheckFailed)
                } else {
                    Some(Event::ProfileCounted { count: cookies.len() })
                }
            } else if !pane.host.has_live_sidecar() {
                Some(Event::EngineLost)
            } else if now >= deadline {
                Some(Event::TimedOut)
            } else {
                None
            };
            if let Some(ev) = event {
                let effects = step(&mut self.workspace_panes.browser.cookies.migration, ev);
                changed |= self.apply_migration_effects(effects, now);
            }
            return changed;
        }

        let reading_state = match &rune::Tracked::untracked(&self.workspace_panes.browser).cookies.migration {
            State::Reading { slot, deadline, .. } => Some((slot.clone(), *deadline)),
            _ => None,
        };
        if let Some((slot, deadline)) = reading_state {
            let taken = slot.lock().ok().and_then(|mut s| s.take());
            let event = match taken {
                Some(result) => Some(Event::ReadFinished { result, now }),
                None if now >= deadline => Some(Event::TimedOut),
                None => None,
            };
            if let Some(ev) = event {
                let effects = step(&mut self.workspace_panes.browser.cookies.migration, ev);
                changed |= self.apply_migration_effects(effects, now);
            }
        }

        // Drain the single in-flight batch acknowledgement first.
        let in_flight_info = match &rune::Tracked::untracked(&self.workspace_panes.browser).cookies.migration {
            State::Sending(s) => s.in_flight.map(|id| (id, s.deadline)),
            _ => None,
        };
        if let Some((req_id, deadline)) = in_flight_info {
            let acked = self.workspace_panes.browser.host.take_profile_events_matching(|ev| {
                matches!(ev, ProfileEvent::CookiesImported { request_id, .. } if *request_id == req_id)
            });
            let event = if let Some(ProfileEvent::CookiesImported {
                request_id,
                imported,
                failed,
                skipped_existing,
                aborted_nonempty,
                error,
            }) = acked.into_iter().next()
            {
                Some(Event::BatchAcked {
                    request_id,
                    imported,
                    failed,
                    skipped_existing,
                    aborted_nonempty,
                    error: error.is_some(),
                    now,
                })
            } else if !rune::Tracked::untracked(&self.workspace_panes.browser).host.has_live_sidecar() {
                Some(Event::EngineLost)
            } else if now >= deadline {
                Some(Event::TimedOut)
            } else {
                None
            };
            if let Some(ev) = event {
                let effects = step(&mut self.workspace_panes.browser.cookies.migration, ev);
                changed |= self.apply_migration_effects(effects, now);
            }
        }

        // Dispatch at most one next batch per poll tick once no batch is in flight.
        let ready_to_send = match &rune::Tracked::untracked(&self.workspace_panes.browser).cookies.migration {
            State::Sending(s) if s.in_flight.is_none() => Some(s.deadline),
            _ => None,
        };
        if let Some(deadline) = ready_to_send {
            let host = &rune::Tracked::untracked(&self.workspace_panes.browser).host;
            let event = if engine_up(host) {
                Some(Event::SendNextBatch)
            } else if !host.has_live_sidecar() {
                Some(Event::EngineLost)
            } else if now >= deadline {
                Some(Event::TimedOut)
            } else {
                None
            };
            if let Some(ev) = event {
                let effects = step(&mut self.workspace_panes.browser.cookies.migration, ev);
                changed |= self.apply_migration_effects(effects, now);
            }
        }

        changed
    }

    fn apply_migration_effects(&mut self, effects: Vec<Effect>, now: Instant) -> bool {
        let mut changed = false;
        let mut queue = VecDeque::from(effects);
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::RequestProfileCookies => {
                    let request_id = self.workspace_panes.browser.host.request_profile_cookies(None);
                    let next = step(
                        &mut self.workspace_panes.browser.cookies.migration,
                        Event::ProfileCheckSent { request_id, now },
                    );
                    queue.extend(next);
                }
                Effect::SpawnReadWorker => {
                    let slot: ReadSlot = Arc::new(Mutex::new(None));
                    let filled = slot.clone();
                    let waker = (*self.waker).clone();
                    let official_dirs = crate::dirs::official();
                    let now_secs = (crate::wall_ms() as f64) / 1000.0;
                    let spawned = std::thread::Builder::new()
                        .name("browser-electron-cookie-migrate".into())
                        .spawn(move || {
                            let scratch = SnapshotScratch::new(SnapshotScratch::default_dir());
                            let prepared = match read_electron_cookies_silent(&official_dirs, &scratch) {
                                SilentElectronRead::NoSource => PreparedElectronRead::NoSource,
                                SilentElectronRead::KeyUnavailable { source_dir, os_status, stage } => {
                                    PreparedElectronRead::KeyUnavailable { source_dir, os_status, stage }
                                }
                                SilentElectronRead::Failed(_) => PreparedElectronRead::Failed,
                                SilentElectronRead::Read { source_dir, read } => {
                                    let (valid, dropped) = prepare_for_import(&read.cookies, now_secs);
                                    let skipped = read.skipped.saturating_add(dropped);
                                    let mut pending = batches(valid);
                                    pending.reverse();
                                    PreparedElectronRead::Ready {
                                        source_dir,
                                        batches: pending,
                                        failed: read.failed,
                                        protected: read.protected,
                                        skipped,
                                    }
                                }
                            };
                            if let Ok(mut s) = filled.lock() {
                                *s = Some(prepared);
                            }
                            if let Some(w) = &waker {
                                w();
                            }
                        });
                    let next = step(
                        &mut self.workspace_panes.browser.cookies.migration,
                        Event::WorkerStarted { slot: spawned.ok().map(|_| slot), now },
                    );
                    queue.extend(next);
                }
                Effect::SendBatch { cookies, only_if_empty, preserve_existing } => {
                    let request_id = self.workspace_panes.browser.host.import_profile_cookies_guarded(
                        None,
                        cookies,
                        only_if_empty,
                        preserve_existing,
                    );
                    let next = step(
                        &mut self.workspace_panes.browser.cookies.migration,
                        Event::BatchSent { request_id, now },
                    );
                    queue.extend(next);
                }
                Effect::InvalidateCookieCount => {
                    self.workspace_panes.browser.cookies.mark_count_stale();
                    changed = true;
                }
                Effect::PersistSettled { reason, source_dir, imported, failed, protected, skipped, os_status, stage } => {
                    let source = source_dir.as_deref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("");
                    let mut payload = serde_json::json!({
                        "status": reason.as_str(),
                        "source": source,
                        "imported": imported,
                        "failed": failed,
                        "protected": protected,
                        "skipped": skipped,
                        "app_version": crate::updater::build_version(),
                        "at": crate::wall_ms(),
                    });
                    if let Some(code) = os_status { payload["os_status"] = serde_json::json!(code); }
                    if let Some(stage) = stage { payload["stage"] = serde_json::json!(stage); }
                    crate::storage::set_and_commit(MARKER_NAMESPACE, MARKER_KEY, payload.to_string());
                    super::rpc::diag_log::log_page_event(
                        self.persists(),
                        "info",
                        "electron browser cookie migration settled",
                        None,
                        payload,
                    );
                }
                Effect::ReleaseClaim(claim) => {
                    crate::storage::release_claim(MARKER_NAMESPACE, MARKER_KEY, &claim);
                }
                Effect::LogDeferred(reason) => {
                    super::rpc::diag_log::log_page_event(
                        self.persists(),
                        "info",
                        "electron browser cookie migration deferred",
                        None,
                        serde_json::json!({ "reason": reason }),
                    );
                }
            }
        }
        changed
    }
}