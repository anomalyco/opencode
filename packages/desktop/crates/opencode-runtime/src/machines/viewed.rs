//! Pure session-viewed state machines: per-window routed viewing state (`session/viewed-machine.ts`),
//! per-root viewed-report retry state (`shell/notifications/machine.ts`), retry-wake deduplication,
//! and bounded `.viewed`-only version-bump tracking.

use std::collections::HashMap;

use opencode_kit::servers::ServerKey;

/// `VIEW_RETRY_DELAY`, `VIEW_RETRY_MAX_DELAY` and `VIEW_RETRY_LIMIT` (`shell/notifications/machine.ts`).
const RETRY_DELAY_MS: i64 = 250;
const RETRY_MAX_DELAY_MS: i64 = 5_000;
const RETRY_LIMIT: u32 = 6;

/// Bounded per-`Tracked::id(&sessions)` capacity for UI-thread-shared `.viewed`-only bump counts.
const MAX_VIEWED_BUMP_CELLS: usize = 128;

/// The window's routed session and whether its user has seen it (`session/viewed-machine.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Viewing {
    #[default]
    Nothing,
    /// Routed to `(server, session)`, but the window isn't focused.
    Waiting { server: ServerKey, session: String },
    /// Viewed; `pending_root` holds the root waiting for its post-open read once loads settle.
    Viewed { server: ServerKey, session: String, pending_root: Option<String> },
}

impl Viewing {
    fn same(
        srv: &ServerKey,
        id: &str,
        target: (&ServerKey, &str),
        same_peer: &impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> bool {
        id == target.1 && same_peer(srv, target.0)
    }

    pub fn has_pending(&self) -> bool {
        matches!(self, Viewing::Viewed { pending_root: Some(_), .. })
    }

    /// `Some(needs_rekey)` when a pending post-open read matches `(server, id)` or `root`.
    pub fn pending_match(
        &self,
        server: &ServerKey,
        id: &str,
        root: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> Option<bool> {
        match self {
            Viewing::Viewed { server: sv, session: sid, pending_root: Some(r) }
                if same_peer(sv, server) && (r == root || r == id || sid.as_str() == id) =>
            {
                Some(r != root)
            }
            _ => None,
        }
    }

    pub fn set_pending(&mut self, root: String) {
        if let Viewing::Viewed { pending_root, .. } = self {
            *pending_root = Some(root);
        }
    }

    pub fn take_pending(
        &mut self,
        server: &ServerKey,
        id: &str,
        root: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> bool {
        if let Viewing::Viewed { server: sv, session: sid, pending_root } = self {
            return pending_root
                .take()
                .is_some_and(|r| same_peer(sv, server) && (r == root || r == id || sid.as_str() == id));
        }
        false
    }

    /// Read-only check matching [`Self::step`]: `true` when `step` would leave `self` unchanged.
    pub fn matches(
        &self,
        target: Option<(&ServerKey, &str)>,
        focused: bool,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> bool {
        match (self, target) {
            (Viewing::Nothing, None) => true,
            (Viewing::Viewed { server, session, .. }, Some(t)) => Self::same(server, session, t, &same_peer),
            (Viewing::Waiting { server, session }, Some(t)) => Self::same(server, session, t, &same_peer) && !focused,
            _ => false,
        }
    }

    /// `transitionSessionViewed`: `true` when the session has just been viewed.
    pub fn step(
        &mut self,
        target: Option<(&ServerKey, &str)>,
        focused: bool,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> bool {
        let Some((server, session)) = target else {
            *self = Viewing::Nothing;
            return false;
        };
        match self {
            Viewing::Viewed { server: sv, session: s, .. } if Self::same(sv, s, (server, session), &same_peer) => false,
            _ if focused => {
                *self = Viewing::Viewed { server: server.clone(), session: session.to_owned(), pending_root: None };
                true
            }
            Viewing::Waiting { server: sv, session: s } if Self::same(sv, s, (server, session), &same_peer) => false,
            _ => {
                *self = Viewing::Waiting { server: server.clone(), session: session.to_owned() };
                false
            }
        }
    }
}

/// One root session's report (`ViewReportState`). `attempt` names one request, so a result for
/// a watermark a newer one replaced never settles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    Unreported { attempt: u32 },
    /// The request in flight, or the wait before a retry.
    Reporting { idle: i64, attempt: u32, failures: u32, leg: Leg },
    Reported { idle: i64, attempt: u32 },
    /// Gave up; a later view or the connection coming back starts it again.
    Failed { idle: i64, attempt: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leg {
    Sending,
    Backoff { due: i64 },
}

#[derive(Clone, Copy, Debug)]
pub enum Event {
    View { idle: i64 },
    Succeeded { attempt: u32 },
    Failed { attempt: u32, not_found: bool, now: i64 },
    Due { now: i64 },
    Connected,
    /// Marked unread: the same watermark can be viewed again.
    Unviewed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Send { idle: i64, attempt: u32 },
    /// The session is gone from the server.
    Forget,
}

impl Report {
    /// `transitionViewReport`.
    fn step(&mut self, event: Event) -> Option<Effect> {
        match (*self, event) {
            // Only a newer watermark starts a new report; one that gave up starts over on any view.
            (Report::Reporting { idle, .. } | Report::Reported { idle, .. }, Event::View { idle: next }) if next <= idle => None,
            (Report::Failed { idle, .. }, Event::View { idle: next }) => self.report(idle.max(next)),
            (_, Event::View { idle }) => self.report(idle),
            (Report::Failed { idle, .. }, Event::Connected) => self.report(idle),
            (_, Event::Unviewed) => {
                *self = Report::Unreported { attempt: self.attempt() };
                None
            }
            (Report::Reporting { idle, attempt, .. }, Event::Succeeded { attempt: a }) if a == attempt => {
                *self = Report::Reported { idle, attempt };
                None
            }
            (Report::Reporting { attempt, .. }, Event::Failed { attempt: a, not_found: true, .. }) if a == attempt => {
                *self = Report::Unreported { attempt };
                Some(Effect::Forget)
            }
            (Report::Reporting { idle, attempt, failures, .. }, Event::Failed { attempt: a, now, .. }) if a == attempt => {
                if failures >= RETRY_LIMIT {
                    *self = Report::Failed { idle, attempt };
                    return None;
                }
                let failures = failures + 1;
                let delay = (RETRY_DELAY_MS << (failures - 1)).min(RETRY_MAX_DELAY_MS);
                *self = Report::Reporting { idle, attempt, failures, leg: Leg::Backoff { due: now + delay } };
                None
            }
            (Report::Reporting { idle, attempt, failures, leg: Leg::Backoff { due } }, Event::Due { now }) if due <= now => {
                *self = Report::Reporting { idle, attempt, failures, leg: Leg::Sending };
                Some(Effect::Send { idle, attempt })
            }
            _ => None,
        }
    }

    fn report(&mut self, idle: i64) -> Option<Effect> {
        let attempt = self.attempt() + 1;
        *self = Report::Reporting { idle, attempt, failures: 0, leg: Leg::Sending };
        Some(Effect::Send { idle, attempt })
    }

    fn attempt(self) -> u32 {
        match self {
            Report::Unreported { attempt } | Report::Reporting { attempt, .. } | Report::Reported { attempt, .. } | Report::Failed { attempt, .. } => attempt,
        }
    }

    fn due(self) -> Option<i64> {
        match self {
            Report::Reporting { leg: Leg::Backoff { due }, .. } => Some(due),
            _ => None,
        }
    }
}

/// Readiness summary for a server's pending viewed-report retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryReadiness {
    Idle,
    ReadyNow,
    DueAt(i64),
}

/// Per-`(server, root)` viewed-report table paired with its exact count of entries currently in
/// backoff (`due().is_some()`).
#[derive(Default)]
pub struct ReportStore {
    entries: HashMap<(ServerKey, String), Report>,
    pending_retries: usize,
}

impl ReportStore {
    pub fn pending_retries(&self) -> usize {
        self.pending_retries
    }

    fn dec_pending_retry(&mut self) {
        debug_assert!(self.pending_retries > 0);
        self.pending_retries = self.pending_retries.saturating_sub(1);
    }

    fn adjust_pending_retry(&mut self, was_due: bool, is_due: bool) {
        match (was_due, is_due) {
            (false, true) => self.pending_retries += 1,
            (true, false) => self.dec_pending_retry(),
            _ => {}
        }
    }

    fn shrink(&mut self) {
        if self.entries.is_empty() && self.entries.capacity() > 0 {
            self.entries.shrink_to_fit();
        } else if self.entries.capacity() > self.entries.len().max(16).saturating_mul(2) {
            let len = self.entries.len();
            self.entries.shrink_to(len);
        }
    }

    pub fn step(
        &mut self,
        server: ServerKey,
        root: &str,
        event: Event,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> ((ServerKey, String), Option<Effect>) {
        let mut key = (server, root.to_owned());
        if cfg!(target_arch = "wasm32")
            && !self.entries.contains_key(&key)
            && let Some(found) = self.entries.keys().filter_map(|(srv, r)| (r == root && same_peer(srv, &key.0)).then_some(srv)).min()
        {
            key.0 = found.clone();
        }
        let entry = self.entries.entry(key.clone()).or_insert(Report::Unreported { attempt: 0 });
        let was_due = entry.due().is_some();
        let effect = entry.step(event);
        let is_due = entry.due().is_some();
        self.adjust_pending_retry(was_due, is_due);
        (key, effect)
    }

    /// Whether `root`'s view is on its way to the server.
    pub fn reporting(&self, server: &ServerKey, root: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        self.entries.iter().any(|((srv, r), report)| r == root && same_peer(srv, server) && matches!(report, Report::Reporting { .. }))
    }

    pub fn remove(&mut self, key: &(ServerKey, String)) {
        if self.entries.remove(key).is_some_and(|r| r.due().is_some()) {
            self.dec_pending_retry();
        }
    }

    pub fn prune_settled(&mut self, keep_server: &dyn Fn(&ServerKey) -> bool, keep_session: &dyn Fn(&str) -> bool) {
        let mut pending = self.pending_retries;
        self.entries.retain(|(srv, sid), report| {
            let keep = matches!(report, Report::Reporting { .. })
                || (keep_server(srv) && (matches!(report, Report::Failed { .. }) || keep_session(sid)));
            if !keep && report.due().is_some() {
                debug_assert!(pending > 0);
                pending = pending.saturating_sub(1);
            }
            keep
        });
        self.pending_retries = pending;
        self.shrink();
    }

    pub fn forget_server(&mut self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) {
        let before = self.entries.len();
        let mut pending = self.pending_retries;
        self.entries.retain(|(k, _), report| {
            let keep = !same_peer(k, server);
            if !keep && report.due().is_some() {
                debug_assert!(pending > 0);
                pending = pending.saturating_sub(1);
            }
            keep
        });
        self.pending_retries = pending;
        if self.entries.len() != before {
            self.shrink();
        }
    }

    pub fn roots_for(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> Vec<String> {
        let mut roots: Vec<String> = self.entries.keys().filter(|(k, _)| same_peer(k, server)).map(|(_, r)| r.clone()).collect();
        roots.sort_unstable();
        roots
    }

    pub fn readiness(
        &self,
        server: &ServerKey,
        now_ms: i64,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> RetryReadiness {
        let mut earliest: Option<i64> = None;
        for ((k, _), r) in &self.entries {
            if same_peer(k, server) && let Some(due) = r.due() {
                if due <= now_ms {
                    return RetryReadiness::ReadyNow;
                }
                earliest = Some(earliest.map_or(due, |e| e.min(due)));
            }
        }
        earliest.map_or(RetryReadiness::Idle, RetryReadiness::DueAt)
    }

    pub fn collect_due(
        &self,
        server: &ServerKey,
        now_ms: i64,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> (Vec<String>, Option<i64>) {
        let mut due_now = Vec::new();
        let mut earliest: Option<i64> = None;
        for ((k, root), r) in &self.entries {
            if same_peer(k, server) && let Some(due) = r.due() {
                if due <= now_ms {
                    due_now.push(root.clone());
                } else {
                    earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
                }
            }
        }
        due_now.sort_unstable();
        (due_now, earliest)
    }

    /// Approximate heap bytes retained by the viewed-report table.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .entries
            .capacity()
            .saturating_mul(size_of::<(ServerKey, String)>() + size_of::<Report>() + 1);
        for (_, sid) in self.entries.keys() {
            total = total.saturating_add(sid.capacity());
        }
        total
    }
}

/// Per-`Tracked::id(&sessions)` counter of pure `SessionInfo.viewed`-only version bumps so
/// plugin `Sessions.Changed` / `Dep::Sessions` sweeps (which never read `.viewed`) stay warm
/// across `session_viewed::mark` and `"session.viewed"` SSE echoes while still advancing on
/// every other `sessions` mutation or server checkout swap.
#[derive(Default)]
pub struct ViewedBumps {
    entries: Vec<(u64, u64, u64)>,
}

pub enum ViewedVersionLookup {
    Hit(u64),
    Stale(usize),
    Miss,
}

impl ViewedBumps {
    pub const fn new() -> Self {
        Self { entries: Vec::new() }
    }

    pub fn record(&mut self, id: u64, before: u64, after: u64) {
        let delta = after.wrapping_sub(before);
        if delta == 0 {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(cid, _, _)| *cid == id) {
            let (_, last_ver, bumps) = &mut self.entries[pos];
            if before < *last_ver {
                self.entries.swap_remove(pos);
            } else {
                *last_ver = after;
                *bumps = bumps.wrapping_add(delta);
            }
        } else {
            if self.entries.len() >= MAX_VIEWED_BUMP_CELLS {
                self.entries.remove(0);
            }
            self.entries.push((id, after, delta));
        }
    }

    pub fn lookup(&self, id: u64, ver: u64) -> ViewedVersionLookup {
        let Some(pos) = self.entries.iter().position(|(cid, _, _)| *cid == id) else {
            return ViewedVersionLookup::Miss;
        };
        let (_, last_ver, bumps) = self.entries[pos];
        if ver >= last_ver {
            ViewedVersionLookup::Hit(ver.wrapping_sub(bumps))
        } else {
            ViewedVersionLookup::Stale(pos)
        }
    }

    pub fn drop_stale(&mut self, pos: usize) {
        if pos < self.entries.len() {
            self.entries.swap_remove(pos);
        }
    }

    /// Approximate heap bytes retained by the bump ring.
    pub fn estimated_bytes(&self) -> usize {
        self.entries.capacity().saturating_mul(size_of::<(u64, u64, u64)>())
    }
}

/// Explicit timer-arming state for viewed-report retries so each deadline is scheduled once.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum RetryWake {
    #[default]
    Idle,
    Armed(i64),
}

impl RetryWake {
    /// Updates wake state for `earliest` pending retry deadline at `now` (ms), returning the
    /// delay in milliseconds when the host should arm a wake timer.
    pub fn sync(&mut self, now: i64, earliest: Option<i64>) -> Option<u64> {
        match (*self, earliest) {
            (_, None) => {
                *self = RetryWake::Idle;
                None
            }
            (RetryWake::Armed(prev), Some(due)) if prev > now && prev <= due => None,
            (_, Some(due)) => {
                *self = RetryWake::Armed(due);
                Some(u64::try_from(due - now).unwrap_or(0))
            }
        }
    }
}
