//! The pending-request read machine: which sessions' permissions and forms
//! this connection has read, the response-gated background pacer, and retry backoff.

use std::borrow::Borrow;
use std::collections::{HashMap, hash_map::Entry};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Tx, WakeKey};

/// Response-gated spacing between background pending reads (`25 ms` after an answer, `500 ms`
/// drain backoff after a transient failure).
const BG_STEP: f64 = 0.025;
const BG_DRAIN_BACKOFF: f64 = 0.5;

/// Retry backoff for a failed `/permission` or `/form` GET: 1 s doubling up to 30 s.
const RETRY_BASE: f64 = 1.0;
const RETRY_MAX: f64 = 30.0;

/// Per-session pending-request fetch state on the current connection (absence means unread).
#[derive(Clone, Copy, Debug, PartialEq)]
enum SessionRead {
    /// Inactive candidate queued by reconnect priority `rank` (lower = higher priority).
    Queued { rank: usize },
    /// A `Request::Pending` fetch stamped with `epoch` is currently in flight.
    InFlight { epoch: u64, attempts: u32 },
    /// A prior fetch failed transiently; retry at `at` (the host clock).
    Retry { at: f64, attempts: u32 },
    /// Both permission and form reads succeeded on this connection.
    Read,
}

/// Explicit pacer gating background `Request::Pending` reads one at a time on response.
#[derive(Clone, Debug, Default, PartialEq)]
enum BgPacer {
    #[default]
    Idle,
    InFlight(ReadKey),
    Pause { until: f64 },
}

/// Owned composite key for [`RequestReads`]'s session map (`(session, directory)`), enabling
/// zero-allocation borrowed lookup via `(&str, Option<&str>)`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReadKey(pub String, pub Option<String>);

trait ReadKeyRef {
    fn parts(&self) -> (&str, Option<&str>);
}

impl ReadKeyRef for ReadKey {
    #[inline]
    fn parts(&self) -> (&str, Option<&str>) {
        (self.0.as_str(), self.1.as_deref())
    }
}

impl ReadKeyRef for (&str, Option<&str>) {
    #[inline]
    fn parts(&self) -> (&str, Option<&str>) {
        (self.0, self.1)
    }
}

impl Hash for ReadKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl PartialEq for dyn ReadKeyRef + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn ReadKeyRef + '_ {}

impl Hash for dyn ReadKeyRef + '_ {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl<'a> Borrow<dyn ReadKeyRef + 'a> for ReadKey {
    #[inline]
    fn borrow(&self) -> &(dyn ReadKeyRef + 'a) {
        self
    }
}

#[inline]
fn normalize_dir<'a>(session: &str, directory: Option<&'a str>) -> Option<&'a str> {
    directory.filter(|d| session == "global" && !d.is_empty())
}

#[inline]
fn normalize_dir_owned(session: &str, directory: Option<String>) -> Option<String> {
    directory.filter(|d| normalize_dir(session, Some(d.as_str())).is_some())
}

pub fn read_key(session: &str, directory: Option<&str>) -> ReadKey {
    ReadKey(session.to_owned(), normalize_dir(session, directory).map(str::to_owned))
}

pub enum ReadEvent {
    /// Request a session's pending permissions and forms (or global forms for `directory`) immediately.
    ReadNow { session: String, directory: Option<String> },
    /// Re-fetch a session's pending permissions and forms even when already read on this
    /// connection (e.g. after execution ends, since server interrupt drops pending permissions
    /// without emitting `permission.replied`).
    Reread { session: String, directory: Option<String> },
    /// Reconcile prioritized background keys and advance the response-gated pacer / retry timers.
    SyncTabs { keys: Vec<ReadKey>, now: f64 },
    /// A `Request::Pending` reply arrived for `session` at `epoch`.
    Settled { session: String, directory: Option<String>, epoch: u64, failed: bool, now: f64 },
    /// Connection dropped: forget all read marks and pending schedules.
    Reset,
}

/// Allocates unique even [`WakeKey`]s in the `0x0200_...` range (disjoint from static ASCII
/// `WakeKey` literals in `0x42..=0x74`, with LSB `0` disjoint from `cold_pack`'s odd `| 1` keys)
/// so per-server `Half`s and Storybook instances never collide.
static NEXT_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0200_5354_4154_0000);

/// Explicit keyed wake state machine for pending-request retry backoff and pacer timers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum ReadWakeState {
    #[default]
    Idle,
    Armed {
        key: WakeKey,
        due_clock: f64,
    },
}

#[derive(Clone, Copy, Debug)]
enum ReadWakeEvent {
    Sync { now_clock: f64, want_due: Option<f64> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ReadWakeEffect {
    None,
    Arm { key: WakeKey, due_clock: f64 },
    Cancel(WakeKey),
}

impl ReadWakeState {
    fn step(&mut self, ReadWakeEvent::Sync { now_clock, want_due }: ReadWakeEvent) -> ReadWakeEffect {
        match (*self, want_due) {
            (Self::Idle, None) => ReadWakeEffect::None,
            (Self::Armed { key, .. }, None) => {
                *self = Self::Idle;
                ReadWakeEffect::Cancel(key)
            }
            // Strictly one-sided hysteresis: keep an existing wake only if it fires at or up to
            // 1 ms after `due_clock`, never an earlier wake that could fire before `has_due_timer`.
            (Self::Armed { due_clock: armed, .. }, Some(due_clock))
                if now_clock < armed && armed >= due_clock - 1e-9 && armed - due_clock <= 1e-3 =>
            {
                ReadWakeEffect::None
            }
            (Self::Armed { key, .. }, Some(due_clock)) => {
                *self = Self::Armed { key, due_clock };
                ReadWakeEffect::Arm { key, due_clock }
            }
            (Self::Idle, Some(due_clock)) => {
                let key = WakeKey::new(NEXT_WAKE_KEY.fetch_add(2, Ordering::Relaxed));
                *self = Self::Armed { key, due_clock };
                ReadWakeEffect::Arm { key, due_clock }
            }
        }
    }
}

pub enum ReadEffect {
    Fetch { session: String, directory: Option<String>, epoch: u64 },
    SyncWake { now: f64, at: Option<f64> },
}

/// Which sessions' pending requests this connection has read ([`RequestReads`]'s completed session keys), the
/// tabs waiting out their response-gated stagger or retry backoff, and SSE arrival epochs.
pub type StatusPollStamp = ([u64; 11], [u64; 9], u8, bool);

/// Cached poll stamp paired with the earliest future timer deadline (`None` when quiet or
/// waiting on an in-flight background read) so settled idle ticks skip scanning `sessions`.
#[derive(Clone, Copy)]
pub struct StatusPollCache {
    pub stamp: StatusPollStamp,
    pub next_due: Option<f64>,
}

#[derive(Default)]
pub struct RequestReads {
    sessions: HashMap<ReadKey, SessionRead>,
    pacer: BgPacer,
    /// Strictly monotonic across reconnects: bumped on every fetch dispatch, SSE request arrival,
    /// and connection reset.
    epoch: u64,
    /// `epoch` at the most recent `Reset`; any `Incoming::Pending` with `epoch <= reset_epoch`
    /// predates the reconnect and is ignored.
    reset_epoch: u64,
    /// `request_id -> epoch` when `permission.asked` / `form.created` arrived over SSE.
    sse_seen: HashMap<String, u64>,
    /// `request_id -> epoch` when `permission.replied` / `form.replied` / `form.cancelled` arrived
    /// over SSE while a `Request::Pending` fetch was in flight; pruned as in-flight reads settle.
    sse_replied: HashMap<String, u64>,
    /// Per-window short-circuit stamp for the host's status poll so multi-window instances never alias.
    pub poll_stamp: std::cell::Cell<Option<StatusPollCache>>,
    /// Per-instance keyed wake state so server `Half`s and Storybook instances never collide.
    wake: std::cell::Cell<ReadWakeState>,
}

impl RequestReads {
    fn next_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    #[inline]
    fn get_ref(&self, session: &str, directory: Option<&str>) -> Option<SessionRead> {
        if self.sessions.is_empty() {
            return None;
        }
        let key = (session, directory);
        let lookup: &dyn ReadKeyRef = &key;
        self.sessions.get(lookup).copied()
    }

    pub fn is_key_read_or_active(&self, session: &str, directory: Option<&str>) -> bool {
        matches!(
            self.get_ref(session, normalize_dir(session, directory)),
            Some(SessionRead::Read | SessionRead::InFlight { .. } | SessionRead::Retry { .. })
        )
    }

    pub fn is_read_or_active(&self, id: &str) -> bool {
        self.is_key_read_or_active(id, None)
    }

    /// True while any permission/form read is actively in flight, queued behind the pacer, or
    /// awaiting retry backoff (bounded by `RESYNC_SETTLE_TIMEOUT` so transient failures do not
    /// settle reconciliation before a retry can restore a pending request).
    pub fn has_active_reads(&self) -> bool {
        matches!(self.pacer, BgPacer::InFlight(_))
            || self.sessions.values().any(|s| {
                matches!(
                    s,
                    SessionRead::InFlight { .. }
                        | SessionRead::Queued { .. }
                        | SessionRead::Retry { .. }
                )
            })
    }

    pub fn current_epoch(&self) -> u64 {
        self.epoch
    }

    pub fn reset_epoch(&self) -> u64 {
        self.reset_epoch
    }

    pub fn is_settled(&self, id: &str) -> bool {
        matches!(self.get_ref(id, None), Some(SessionRead::Read | SessionRead::Retry { .. }))
    }

    pub fn is_global_read_or_active(&self, directory: Option<&str>) -> bool {
        self.is_key_read_or_active("global", directory)
    }

    fn pacer_open(&self, now: f64) -> bool {
        match &self.pacer {
            BgPacer::Idle => true,
            BgPacer::InFlight(key) => !matches!(self.sessions.get(key), Some(SessionRead::InFlight { .. })),
            BgPacer::Pause { until } => *until <= now + 1e-9,
        }
    }

    /// True iff the background pacer can dispatch now AND either a retry backoff deadline is due
    /// or a queued background read was waiting out a pacer pause.
    pub fn has_due_timer(&self, now: f64) -> bool {
        if !self.pacer_open(now) {
            return false;
        }
        let pause_due = matches!(self.pacer, BgPacer::Pause { .. });
        self.sessions.values().any(|s| match *s {
            SessionRead::Retry { at, .. } => at <= now + 1e-9,
            SessionRead::Queued { .. } => pause_due,
            SessionRead::InFlight { .. } | SessionRead::Read => false,
        })
    }

    /// Earliest future retry backoff or pacer pause deadline (`None` when no future timer can
    /// dispatch yet, e.g. while the pacer is waiting on an active `InFlight` read).
    pub fn next_wake_due(&self, now: f64) -> Option<f64> {
        if let BgPacer::InFlight(key) = &self.pacer
            && matches!(self.sessions.get(key), Some(SessionRead::InFlight { .. }))
        {
            return None;
        }
        let pause_until = match self.pacer {
            BgPacer::Pause { until } => Some(until),
            BgPacer::Idle | BgPacer::InFlight(_) => None,
        };
        let mut earliest: Option<f64> = None;
        let mut has_queued = false;
        for s in self.sessions.values() {
            match *s {
                SessionRead::Queued { .. } => has_queued = true,
                SessionRead::Retry { at, .. } if at <= now + 1e-9 => has_queued = true,
                SessionRead::Retry { at, .. } => {
                    let due = pause_until.map_or(at, |until| at.max(until));
                    earliest = Some(earliest.map_or(due, |e| e.min(due)));
                }
                SessionRead::InFlight { .. } | SessionRead::Read => {}
            }
        }
        if has_queued && let Some(until) = pause_until {
            earliest = Some(earliest.map_or(until, |e| e.min(until)));
        }
        earliest
    }

    pub fn sync_wake(&self, app_now: f64, want_at: Option<f64>, tx: &mut Tx) {
        let now_clock = tx.clock();
        let want_due = want_at.filter(|d| d.is_finite()).map(|at| {
            let clock_at = if app_now.to_bits() == now_clock.to_bits() {
                at
            } else {
                now_clock + (at - app_now)
            };
            if clock_at > now_clock { clock_at } else { now_clock + 0.01 }
        });
        let mut state = self.wake.get();
        let effect = state.step(ReadWakeEvent::Sync { now_clock, want_due });
        self.wake.set(state);
        match effect {
            ReadWakeEffect::None => {}
            ReadWakeEffect::Arm { key, due_clock } => tx.wake_at_key(key, due_clock),
            ReadWakeEffect::Cancel(key) => tx.cancel_wake(key),
        }
    }

    fn min_in_flight_epoch(&self) -> Option<u64> {
        self.sessions
            .values()
            .filter_map(|s| match *s {
                SessionRead::InFlight { epoch, .. } => Some(epoch),
                _ => None,
            })
            .min()
    }

    fn prune_replied(&mut self) {
        if self.sse_replied.is_empty() {
            return;
        }
        match self.min_in_flight_epoch() {
            Some(min_ep) => self.sse_replied.retain(|_, &mut ep| ep > min_ep),
            None => self.sse_replied.clear(),
        }
        shrink_map(&mut self.sse_replied);
    }

    /// Stamps an SSE `permission.asked` / `form.created` arrival after every already-dispatched
    /// fetch epoch so an in-flight GET cannot prune the live request.
    pub fn note_sse(&mut self, request_id: &str) {
        self.sse_replied.remove(request_id);
        let ep = self.next_epoch();
        self.sse_seen.insert(request_id.to_owned(), ep);
    }

    /// Stamps an SSE `permission.replied` / `form.replied` / `form.cancelled` arrival while a
    /// pending-request fetch is in flight so a stale GET cannot resurrect the answered request.
    pub fn note_sse_replied(&mut self, request_id: &str) {
        self.sse_seen.remove(request_id);
        if request_id.is_empty() || self.min_in_flight_epoch().is_none() {
            return;
        }
        let ep = self.next_epoch();
        self.sse_replied.insert(request_id.to_owned(), ep);
    }

    pub fn forget_sse(&mut self, request_id: &str) {
        self.sse_seen.remove(request_id);
    }

    /// Untracked pre-check whether `sse_seen` / `sse_replied` holds stale entries, `sessions`
    /// holds closed `Read` entries, or any map retains oversized bucket slack.
    pub fn has_prunable(
        &self,
        keep_session: &dyn Fn(&str) -> bool,
        is_live_request: &dyn Fn(&str) -> bool,
    ) -> bool {
        let slack = |len: usize, cap: usize| (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2);
        let stale_replied = !self.sse_replied.is_empty() && match self.min_in_flight_epoch() {
            Some(min_ep) => self.sse_replied.values().any(|&ep| ep <= min_ep),
            None => true,
        };
        stale_replied
            || self.sse_seen.iter().any(|(rid, &ep)| ep <= self.reset_epoch || !is_live_request(rid))
            || self.sessions.iter().any(|(ReadKey(sid, _), st)| {
                sid != "global" && matches!(st, SessionRead::Read) && !keep_session(sid)
            })
            || slack(self.sse_seen.len(), self.sse_seen.capacity())
            || slack(self.sse_replied.len(), self.sse_replied.capacity())
            || slack(self.sessions.len(), self.sessions.capacity())
    }

    /// Prunes stale `sse_seen` / `sse_replied` stamps and closed `SessionRead::Read` entries,
    /// shrinking oversized map capacity.
    pub fn prune_maintenance(
        &mut self,
        keep_session: &dyn Fn(&str) -> bool,
        is_live_request: &dyn Fn(&str) -> bool,
    ) -> bool {
        let reset = self.reset_epoch;
        let sse_before = self.sse_seen.len();
        self.sse_seen.retain(|rid, &mut ep| ep > reset && is_live_request(rid));
        let replied_before = self.sse_replied.len();
        self.prune_replied();
        let sess_before = self.sessions.len();
        self.sessions.retain(|ReadKey(sid, _), st| {
            sid == "global" || !matches!(st, SessionRead::Read) || keep_session(sid)
        });
        if self.sessions.len() != sess_before {
            self.poll_stamp.set(None);
        }
        shrink_map(&mut self.sse_seen);
        shrink_map(&mut self.sse_replied);
        shrink_map(&mut self.sessions);
        self.sse_seen.len() != sse_before
            || self.sse_replied.len() != replied_before
            || self.sessions.len() != sess_before
    }

    /// Approximate heap bytes retained by `RequestReads` tables and keys.
    pub fn estimated_bytes(&self) -> usize {
        let stamp_bucket = size_of::<String>() + size_of::<u64>() + 1;
        let mut total = self
            .sessions
            .capacity()
            .saturating_mul(size_of::<ReadKey>() + size_of::<SessionRead>() + 1)
            .saturating_add(self.sse_seen.capacity().saturating_mul(stamp_bucket))
            .saturating_add(self.sse_replied.capacity().saturating_mul(stamp_bucket));
        for ReadKey(sid, dir) in self.sessions.keys() {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(dir.as_ref().map_or(0, String::capacity));
        }
        for rid in self.sse_seen.keys().chain(self.sse_replied.keys()) {
            total = total.saturating_add(rid.capacity());
        }
        total
    }

    /// True if `request_id` arrived via SSE strictly after `fetch_epoch` was dispatched.
    pub fn arrived_after(&self, request_id: &str, fetch_epoch: u64) -> bool {
        self.sse_seen.get(request_id).is_some_and(|&ep| ep > fetch_epoch)
    }

    /// True if `request_id` was replied or cancelled via SSE strictly after `fetch_epoch` was dispatched.
    pub fn replied_after(&self, request_id: &str, fetch_epoch: u64) -> bool {
        self.sse_replied.get(request_id).is_some_and(|&ep| ep > fetch_epoch)
    }

    /// True if `Incoming::Pending { session, directory, epoch, .. }` predates a reconnect or a newer fetch.
    pub fn is_stale(&self, session: &str, directory: Option<&str>, epoch: u64) -> bool {
        if epoch <= self.reset_epoch {
            return true;
        }
        matches!(
            self.get_ref(session, normalize_dir(session, directory)),
            Some(SessionRead::InFlight { epoch: cur, .. }) if cur > epoch
        )
    }

    pub fn step(&mut self, event: ReadEvent) -> Vec<ReadEffect> {
        match event {
            ReadEvent::ReadNow { session, directory } => {
                let directory = normalize_dir_owned(&session, directory);
                if let Some(slot) = get_mut_ref(&mut self.sessions, &session, directory.as_deref()) {
                    let attempts = match *slot {
                        SessionRead::Read | SessionRead::InFlight { .. } => return Vec::new(),
                        SessionRead::Retry { attempts, .. } => attempts,
                        SessionRead::Queued { .. } => 0,
                    };
                    self.epoch += 1;
                    let epoch = self.epoch;
                    *slot = SessionRead::InFlight { epoch, attempts };
                    return vec![ReadEffect::Fetch { session, directory, epoch }];
                }
                let epoch = self.next_epoch();
                let key = ReadKey(session, directory);
                let ReadKey(session, directory) = key.clone();
                self.sessions.insert(key, SessionRead::InFlight { epoch, attempts: 0 });
                vec![ReadEffect::Fetch { session, directory, epoch }]
            }
            ReadEvent::Reread { session, directory } => {
                let directory = normalize_dir_owned(&session, directory);
                if let Some(slot) = get_mut_ref(&mut self.sessions, &session, directory.as_deref()) {
                    let attempts = match *slot {
                        SessionRead::Retry { attempts, .. } => attempts,
                        _ => 0,
                    };
                    self.epoch += 1;
                    let epoch = self.epoch;
                    *slot = SessionRead::InFlight { epoch, attempts };
                    return vec![ReadEffect::Fetch { session, directory, epoch }];
                }
                let epoch = self.next_epoch();
                let key = ReadKey(session, directory);
                let ReadKey(session, directory) = key.clone();
                self.sessions.insert(key, SessionRead::InFlight { epoch, attempts: 0 });
                vec![ReadEffect::Fetch { session, directory, epoch }]
            }
            ReadEvent::SyncTabs { keys, now } => {
                // `usize::MAX` cannot be a `Vec<ReadKey>` index (and is clamped below), so marking
                // prior `Queued` entries in place avoids `O(|sessions| * |keys|)` scans.
                const STALE_RANK: usize = usize::MAX;
                let mut had_queued = false;
                for state in self.sessions.values_mut() {
                    if let SessionRead::Queued { rank } = state {
                        *rank = STALE_RANK;
                        had_queued = true;
                    }
                }
                for (rank, key) in keys.into_iter().enumerate() {
                    let rank = rank.min(STALE_RANK - 1);
                    match self.sessions.entry(key) {
                        Entry::Occupied(mut e) => {
                            if let SessionRead::Queued { rank: cur } = e.get_mut() {
                                *cur = rank;
                            }
                        }
                        Entry::Vacant(v) => {
                            v.insert(SessionRead::Queued { rank });
                        }
                    }
                }
                if had_queued {
                    let before = self.sessions.len();
                    self.sessions.retain(|_, state| !matches!(state, SessionRead::Queued { rank: STALE_RANK }));
                    if self.sessions.len() < before {
                        shrink_map(&mut self.sessions);
                    }
                }
                let pacer_open = self.pacer_open(now);
                let mut effects = Vec::new();
                if pacer_open {
                    let due_retry = self
                        .sessions
                        .iter()
                        .filter_map(|(k, s)| match *s {
                            SessionRead::Retry { at, attempts } if at <= now + 1e-9 => Some((at, k, attempts)),
                            _ => None,
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)))
                        .map(|(_, k, a)| (k, a));
                    let next_pick = due_retry
                        .or_else(|| {
                            self.sessions
                                .iter()
                                .filter_map(|(k, s)| match *s {
                                    SessionRead::Queued { rank } => Some((rank, k)),
                                    _ => None,
                                })
                                .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)))
                                .map(|(_, k)| (k, 0))
                        })
                        .map(|(k, attempts)| (k.clone(), attempts));
                    if let Some((key, attempts)) = next_pick {
                        let epoch = self.next_epoch();
                        if let Some(slot) = self.sessions.get_mut(&key) {
                            *slot = SessionRead::InFlight { epoch, attempts };
                        }
                        let ReadKey(session, directory) = key.clone();
                        self.pacer = BgPacer::InFlight(key);
                        effects.push(ReadEffect::Fetch { session, directory, epoch });
                    } else {
                        self.pacer = BgPacer::Idle;
                    }
                }
                effects.push(ReadEffect::SyncWake { now, at: self.next_wake_due(now) });
                effects
            }
            ReadEvent::Settled { session, directory, epoch, failed, now } => {
                if epoch <= self.reset_epoch {
                    return Vec::new();
                }
                let directory = normalize_dir_owned(&session, directory);
                let pacer_matches = matches!(
                    &self.pacer,
                    BgPacer::InFlight(k) if k.parts() == (session.as_str(), directory.as_deref())
                );
                if let Some(slot) = get_mut_ref(&mut self.sessions, &session, directory.as_deref()) {
                    let attempts = match *slot {
                        SessionRead::InFlight { epoch: cur, attempts } if cur == epoch => attempts,
                        SessionRead::InFlight { .. } => return Vec::new(),
                        _ => 0,
                    };
                    *slot = settled_state(failed, attempts, now);
                } else {
                    self.sessions.insert(ReadKey(session, directory), settled_state(failed, 0, now));
                }
                self.prune_replied();
                if pacer_matches {
                    let step_delay = if failed { BG_DRAIN_BACKOFF } else { BG_STEP };
                    self.pacer = BgPacer::Pause { until: now + step_delay };
                }
                vec![ReadEffect::SyncWake { now, at: self.next_wake_due(now) }]
            }
            ReadEvent::Reset => {
                self.sessions.clear();
                shrink_map(&mut self.sessions);
                self.sse_seen.clear();
                shrink_map(&mut self.sse_seen);
                self.sse_replied.clear();
                shrink_map(&mut self.sse_replied);
                self.pacer = BgPacer::Idle;
                self.poll_stamp.set(None);
                self.reset_epoch = self.next_epoch();
                Vec::new()
            }
        }
    }
}

#[inline]
fn get_mut_ref<'a>(
    sessions: &'a mut HashMap<ReadKey, SessionRead>,
    session: &str,
    directory: Option<&str>,
) -> Option<&'a mut SessionRead> {
    if sessions.is_empty() {
        return None;
    }
    let key = (session, directory);
    let lookup: &dyn ReadKeyRef = &key;
    sessions.get_mut(lookup)
}

fn settled_state(failed: bool, attempts: u32, now: f64) -> SessionRead {
    if !failed {
        return SessionRead::Read;
    }
    let next_attempts = attempts.saturating_add(1);
    let delay = (RETRY_BASE * f64::from(1u32 << next_attempts.saturating_sub(1).min(5))).min(RETRY_MAX);
    SessionRead::Retry { at: now + delay, attempts: next_attempts }
}

fn shrink_map<K: Eq + Hash, V, S: BuildHasher>(map: &mut HashMap<K, V, S>) {
    if map.is_empty() {
        if map.capacity() > 0 {
            map.shrink_to_fit();
        }
    } else if map.capacity() > map.len().max(16).saturating_mul(2) {
        let len = map.len();
        map.shrink_to(len);
    }
}
