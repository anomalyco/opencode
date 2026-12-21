//! How a subagent call's row in the timeline is going: its latest steps, how long it has run,
//! and how it ended (`session_view::subagent_card` draws it).

pub mod calls;
use calls::{get_scoped, has_scoped, remove_scoped};
pub use calls::{has_drawn_running_subagent_row, has_shown_running_subagent_row, wake_for_reentered_row};

mod bytes;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use opencode_kit::model::{SessionInfo, ToolStatus, Transcript};
use rune::{Tx, WakeKey};
use serde_json::Value;
use session_view::activity::tiles::SubagentTimer;

const AGENT_ROWS_WAKE_KEY: WakeKey = WakeKey::new(0x6167_656e_7472_6f77);

pub use session_view::subagent_card::{Run, State};

/// Steps a row shows, newest last.
const KEEP: usize = 3;
/// Steps a session's log keeps, so a steered call's newest card still finds its own.
const LOG: usize = 64;
/// Ends a subagent's log keeps.
const ENDS: usize = 16;
/// Expiry window for ended subagent records and tracked tool-call timestamps (1 hour).
const EXPIRY_MS: i64 = 3_600_000;
/// Max tracked `called` entries retained across long soaks.
const CALLED_CAP: usize = 2_048;
/// Max per-session entries retained across `runs`/`steps`/`began`/`ends`.
const SESSIONS_CAP: usize = 512;

/// Object-safe host boundary for live subagent row tracking, steered-call windowing, and
/// shared whole-second run-clock ticking.
pub trait AgentRowsHost: opencode_kernel::AppEnv {
    fn agent_rows(&self) -> &Live;
    fn agent_rows_mut(&mut self) -> &mut Live;
    /// Server scope key isolating live subagent tracking across servers.
    fn server_scope(&self) -> &str { "" }
    /// Whether the active session route belongs to the currently checked-out server.
    fn active_route_matches_server(&self) -> bool { true }

    /// Metadata for session `id`, if loaded.
    fn session_info(&self, id: &str) -> Option<&SessionInfo>;
    /// Loaded transcript for session `id`, if any.
    fn transcript(&self, id: &str) -> Option<&Transcript>;
    /// Optional monotonic version advancing on any tool, step, message, cold-chunk, or unaccounted
    /// transcript edit (invariant across pure streaming text/reasoning deltas).
    fn transcript_summary_version(&self, _id: &str) -> Option<u64> { None }
    /// Set of currently running session IDs.
    fn running_sessions(&self) -> &HashSet<String>;
    fn child_job_running(&self, child: &str) -> bool;
    fn child_job_of(&self, parent: &str) -> Option<&str>;
    /// Whether the active session page (timeline + subagent bar) is currently visible on screen.
    fn session_view_visible(&self) -> bool { true }
    /// Whether rendered timeline subagent rows show a live elapsed duration (default `true`).
    fn shows_run_clock(&self) -> bool { true }
    /// Non-rolling timer mode driven via `LiveText` without 1 Hz `Rebuild`s (`None` for
    /// `Rolling`, untiled rows, or assistive mode).
    fn live_timer_mode(&self) -> Option<SubagentTimer> { None }
    /// Whether `session`'s last drawn row window holds a subagent row matching `is_running`
    /// (`(call_id, child_session_id, tool_status)`), or `None` when no live `Projection` is held.
    fn drawn_subagent_row_matching(
        &self,
        _session: &str,
        _is_running: &mut dyn FnMut(&str, Option<&str>, Option<&ToolStatus>) -> bool,
    ) -> Option<bool> {
        None
    }
    /// Optional O(1) structural stamp `[(id, ver); 3]` for `(running, route, sessions_structural)`
    /// enabling zero-allocation negative caching when no running subagent tile is visible.
    fn poll_stamp(&self) -> Option<[(u64, u64); 3]> {
        None
    }
}

/// How a live-observed subagent execution ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RunOutcome {
    Succeeded,
    Interrupted,
    Failed { error: Option<String> },
}

impl RunOutcome {
    fn is_failed(&self) -> bool { matches!(self, Self::Failed { .. }) }
    fn error(&self) -> Option<&str> { match self { Self::Failed { error } => error.as_deref(), _ => None } }
}

/// Live-observed execution state of a subagent session (absence means no live run observed or
/// its end record expired). Running and ended are mutually exclusive in one map.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LiveRun {
    Running { started_at: i64 },
    Ended { ended_at: i64, outcome: RunOutcome },
}

enum LiveEvent {
    ExecutionStarted { key: (String, String), now_ms: i64 },
    ExecutionEnded { key: (String, String), outcome: RunOutcome, now_ms: i64 },
    PruneExpired { now_ms: i64 },
}

/// Explicit timer-arming state for the shared 1 Hz run-clock wake so repeated polls within the
/// same second do not push duplicate deadlines into `wake_deadlines`.
#[derive(Clone, Copy, Default)]
enum ClockWake {
    #[default]
    Idle,
    /// A rendered view read [`run_clock`] while idle and woke the host once so [`poll`] can arm
    /// the next whole-second deadline.
    Requested,
    Armed { armed_at: f64, armed_sec: i64, due_ms: i64, due_clock: f64 },
}

/// Interior-mutable steady-state poll cache avoiding `SystemTime::now()`, string allocations,
/// and 32-deep ancestor walks when a subagent clock is armed within the same second OR when
/// no running subagent clock is currently visible (including scrolled-offscreen subagent tiles).
enum PollFastState {
    Armed { scope: String, active_sid: String, witness: String, bar_running: bool, live_mode: Option<SubagentTimer> },
    Quiet { scope: String, stamp: Option<[(u64, u64); 3]>, active_sid: String, running_fp: (u64, usize), live_mode: Option<SubagentTimer> },
}

/// What the event stream says about subagents beyond running or not.
#[derive(Default)]
pub struct Live {
    /// Each `(scope, session)`'s latest steps, kept across its runs so each call's card finds its own.
    steps: HashMap<(String, String), Log>,
    /// When each `(scope, subagent)`'s latest run started while we watched; kept after it ends for step windows.
    began: HashMap<(String, String), i64>,
    /// Each `(scope, subagent)`'s current live execution state (running or recently ended).
    runs: HashMap<(String, String), LiveRun>,
    /// Number of `LiveRun::Ended` entries in `runs` (0 skips expiry checks completely).
    ended_count: usize,
    /// Earliest `ended_at` (ms) among `LiveRun::Ended` entries (`None` when `ended_count == 0`).
    earliest_ended_at: Option<i64>,
    /// Cached `(armed_at, due_clock)` in `tx.clock()` domain before which no ended entry expires.
    next_prune_clock: Cell<Option<(f64, f64)>>,
    /// When each `(scope, subagent)`'s runs ended while we watched, and whether they failed, oldest first.
    pub(crate) ends: HashMap<(String, String), VecDeque<(i64, bool)>>,
    /// When each `(scope, subagent call)` began, by its tool part, for calls made while we watched.
    pub called: HashMap<(String, String), i64>,
    /// The last poll's clock while a running time is shown (`None` while hidden so idle sessions
    /// incur zero 1 Hz writes and fallback reads never see a stale timestamp).
    polled: Option<i64>,
    /// Whole second last observed by a rendered [`run_clock`] reader (`Cell` keeps reads untracked
    /// and lets [`poll`] disarm 1 Hz wakes when running subagent tiles are scrolled offscreen).
    observed_sec: Cell<Option<i64>>,
    wake: Cell<ClockWake>,
    poll_cache: RefCell<Option<PollFastState>>,
    /// Per-running-tile `LiveText` handles keyed by `(scope, call_id)` (never bumps `AGENT_ROWS`).
    live_times: RefCell<HashMap<(String, String), calls::LiveTimerEntry>>,
    tier_gen: Cell<u64>,
    /// Whole second last pushed into `live_times` (`None` while disarmed).
    live_sec: Cell<Option<i64>>,
    /// Last `Some(..)` drawn-running result per `(scope, session)` retained across projection swaps.
    last_drawn_running: RefCell<HashMap<(String, String), bool>>,
}

impl Live {
    /// When subagent session `id`'s current live run in `scope` started, if observed live.
    pub fn started_at_in(&self, scope: &str, id: &str) -> Option<i64> {
        match get_scoped(&self.runs, scope, id) {
            Some(LiveRun::Running { started_at }) => Some(*started_at),
            Some(LiveRun::Ended { .. }) | None => None,
        }
    }

    /// Last 1 Hz polled wall clock while any running subagent tile is visible (`None` when idle).
    #[inline]
    pub fn polled_ms(&self) -> Option<i64> { self.polled }

    /// Monotonic `live_times` membership/tier generation (unchanged on 1 Hz text-only ticks).
    #[inline] pub fn live_timer_tier_gen(&self) -> u64 { self.tier_gen.get() }
    #[inline] pub(super) fn bump_tier_gen(&self) { self.tier_gen.set(self.tier_gen.get().wrapping_add(1)); }
    /// Monotonic handle ID and width tier of the active `LiveText` timer for `(scope, child)`.
    pub fn child_timer_tier_in(&self, scope: &str, child: &str) -> Option<(u64, Option<u8>)> {
        self.live_times.borrow().iter().find(|((s, _), e)| s == scope && e.child == child).map(|(_, e)| (e.id, e.tier))
    }

    /// Order-independent stamp of active `LiveText` handle IDs and width tiers for `(scope, parent)`.
    pub fn parent_timer_tier_stamp_in(&self, scope: &str, parent: &str) -> u64 {
        let (mut xor, mut count) = (0u64, 0u64);
        for ((s, call), e) in self.live_times.borrow().iter() {
            if s == scope && e.parent == parent {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (call.as_str(), e.id, e.tier).hash(&mut h);
                xor ^= h.finish().max(1);
                count += 1;
            }
        }
        xor ^ count.rotate_left(17)
    }

    #[inline]
    pub(super) fn has_live_timers(&self) -> bool { !self.live_times.borrow().is_empty() }

    #[inline]
    fn prune_due(&self, now_clock: f64) -> bool {
        self.ended_count > 0
            && !matches!(self.next_prune_clock.get(), Some((a, d)) if now_clock.is_finite() && now_clock >= a && now_clock + 1e-6 < d)
    }

    /// True when the 1 Hz subagent clock is requested/due or an ended-entry prune is due at `now_clock`.
    pub fn has_due_timer(&self, now_clock: f64) -> bool {
        let clock_due = match self.wake.get() {
            ClockWake::Idle => false,
            ClockWake::Requested => true,
            ClockWake::Armed { armed_at, due_clock, .. } => !now_clock.is_finite() || now_clock < armed_at || now_clock + 1e-6 >= due_clock,
        };
        clock_due || self.prune_due(now_clock)
    }

    /// True when subagent `id` currently has a `LiveRun::Running` observation in `scope`.
    #[inline]
    pub fn is_child_running_in(&self, scope: &str, id: &str) -> bool {
        matches!(get_scoped(&self.runs, scope, id), Some(LiveRun::Running { .. }))
    }

    /// Narrow stamp of live subagent step logs, start/end records, and run state for `(scope, id)`.
    pub fn child_stamp_in(&self, scope: &str, id: &str) -> u64 {
        let (steps, began, run, ends) = (
            get_scoped(&self.steps, scope, id), get_scoped(&self.began, scope, id),
            get_scoped(&self.runs, scope, id), get_scoped(&self.ends, scope, id),
        );
        if steps.is_none() && began.is_none() && run.is_none() && ends.is_none() { return 0; }
        let mut h = std::hash::DefaultHasher::new();
        (
            steps.map(|l| (l.list.len(), l.dropped, l.dropped_at, l.list.back().map(|(at, s)| (*at, s.as_str())))),
            began.copied(),
            run.map(|r| match r {
                LiveRun::Running { started_at } => (*started_at, None, None),
                LiveRun::Ended { ended_at, outcome } => (*ended_at, Some(std::mem::discriminant(outcome)), outcome.error()),
            }),
            ends.map(|e| (e.len(), e.back().copied())),
        ).hash(&mut h);
        h.finish().max(1)
    }

    pub(super) fn ended_run(&self, scope: &str, id: &str) -> Option<(i64, &RunOutcome)> {
        match get_scoped(&self.runs, scope, id) {
            Some(LiveRun::Ended { ended_at, outcome }) => Some((*ended_at, outcome)),
            Some(LiveRun::Running { .. }) | None => None,
        }
    }

    #[inline]
    fn has_expired_ended(&self, now_ms: i64) -> bool { self.earliest_ended_at.is_some_and(|at| now_ms.saturating_sub(at) >= EXPIRY_MS) }

    fn recompute_earliest_ended(&mut self) {
        let mut count = 0usize;
        let mut min_at: Option<i64> = None;
        for r in self.runs.values() {
            if let LiveRun::Ended { ended_at, .. } = r {
                count += 1;
                min_at = Some(min_at.map_or(*ended_at, |cur| cur.min(*ended_at)));
            }
        }
        self.ended_count = count;
        self.earliest_ended_at = min_at;
        self.next_prune_clock.set(None);
    }

    fn step(&mut self, event: LiveEvent) -> bool {
        match event {
            LiveEvent::ExecutionStarted { key, now_ms } => {
                self.began.insert(key.clone(), now_ms);
                let prev = self.runs.insert(key.clone(), LiveRun::Running { started_at: now_ms });
                let had_ended = matches!(prev, Some(LiveRun::Ended { .. }));
                if let Some(LiveRun::Ended { ended_at, .. }) = prev {
                    self.ended_count = self.ended_count.saturating_sub(1);
                    if self.ended_count == 0 {
                        self.earliest_ended_at = None;
                        self.next_prune_clock.set(None);
                    } else if self.earliest_ended_at == Some(ended_at) {
                        self.recompute_earliest_ended();
                    }
                }
                self.steps.contains_key(&key) || had_ended
            }
            LiveEvent::ExecutionEnded { key, outcome, now_ms } => {
                let failed = outcome.is_failed();
                let prev = self.runs.insert(key.clone(), LiveRun::Ended { ended_at: now_ms, outcome });
                if let Some(LiveRun::Ended { ended_at: prev_at, .. }) = prev {
                    if self.earliest_ended_at == Some(prev_at) {
                        self.recompute_earliest_ended();
                    } else if self.earliest_ended_at.is_none_or(|cur| now_ms < cur) {
                        self.earliest_ended_at = Some(now_ms);
                        self.next_prune_clock.set(None);
                    }
                } else {
                    self.ended_count += 1;
                    if self.earliest_ended_at.is_none_or(|cur| now_ms < cur) {
                        self.earliest_ended_at = Some(now_ms);
                        self.next_prune_clock.set(None);
                    }
                }
                let ends = self.ends.entry(key).or_default();
                ends.push_back((now_ms, failed));
                if ends.len() > ENDS {
                    ends.pop_front();
                }
                true
            }
            LiveEvent::PruneExpired { now_ms } => self.prune_expired(now_ms),
        }
    }

    fn session_last_at(&self, key: &(String, String)) -> Option<i64> {
        let ended = match self.runs.get(key) { Some(LiveRun::Ended { ended_at, .. }) => Some(*ended_at), _ => None };
        let step_at = self.steps.get(key).and_then(|l| l.list.back().map(|(at, _)| *at).or((l.dropped > 0).then_some(l.dropped_at)));
        [self.began.get(key).copied(), ended, self.ends.get(key).and_then(VecDeque::back).map(|(at, _)| *at), step_at].into_iter().flatten().max()
    }

    fn is_orphan_expired(&self, key: &(String, String), now_ms: i64) -> bool {
        !self.runs.contains_key(key) && self.session_last_at(key).is_none_or(|at| now_ms.saturating_sub(at) >= EXPIRY_MS)
    }

    fn cap_called(&mut self) {
        if self.called.len() <= CALLED_CAP { return; }
        let keep = CALLED_CAP - 256;
        let mut times: Vec<i64> = self.called.values().copied().collect();
        let cut = self.called.len() - keep;
        let (_, &mut threshold, _) = times.select_nth_unstable(cut);
        self.called.retain(|_, at| *at >= threshold);
        if self.called.len() > keep {
            let drop_n = self.called.len() - keep;
            let keys: Vec<(String, String)> = self.called.iter().filter(|&(_, &t)| t == threshold).take(drop_n).map(|(k, _)| k.clone()).collect();
            for k in keys { self.called.remove(&k); }
        }
    }

    fn cap_sessions(&mut self) -> bool {
        if self.steps.len().max(self.began.len()).max(self.ends.len()).max(self.runs.len()) <= SESSIONS_CAP { return false; }
        let mut seen: HashSet<&(String, String)> = HashSet::new();
        let mut candidates: Vec<(i64, (String, String))> = self.runs.keys().chain(self.steps.keys()).chain(self.began.keys()).chain(self.ends.keys())
            .filter(|k| seen.insert(*k) && !matches!(self.runs.get(*k), Some(LiveRun::Running { .. })))
            .map(|k| (self.session_last_at(k).unwrap_or(i64::MIN), k.clone())).collect();
        let keep = SESSIONS_CAP - 64;
        if candidates.len() <= keep { return false; }
        let drop_n = candidates.len() - keep;
        candidates.select_nth_unstable_by_key(drop_n, |c| c.0);
        for (_, key) in candidates.into_iter().take(drop_n) {
            self.runs.remove(&key); self.steps.remove(&key); self.began.remove(&key); self.ends.remove(&key);
            self.drop_live_for_key(&key);
        }
        true
    }

    fn drop_live_for_key(&self, key: &(String, String)) {
        calls::retain_live_times(self, |(s, _), e| !(s == &key.0 && (e.child == key.1 || e.parent == key.1)));
        self.last_drawn_running.borrow_mut().remove(key);
    }

    fn shrink_tables(&mut self) {
        shrink_map(&mut self.steps); shrink_map(&mut self.began); shrink_map(&mut self.runs);
        shrink_map(&mut self.ends); shrink_map(&mut self.called);
        shrink_map(&mut self.live_times.borrow_mut());
        shrink_map(&mut self.last_drawn_running.borrow_mut());
    }

    /// True when any expired record exists or a table exceeds its hard cap.
    pub fn has_prunable(&self, now_ms: i64) -> bool {
        self.has_expired_ended(now_ms)
            || self.called.len() > CALLED_CAP
            || self.steps.len() > SESSIONS_CAP || self.began.len() > SESSIONS_CAP
            || self.ends.len() > SESSIONS_CAP || self.runs.len() > SESSIONS_CAP
            || self.called.values().any(|&at| now_ms.saturating_sub(at) >= EXPIRY_MS)
            || self.steps.keys().chain(self.began.keys()).chain(self.ends.keys()).any(|s| self.is_orphan_expired(s, now_ms))
    }

    /// Ages out expired runs, steps, starts, ends, and call timestamps, enforces table caps, and
    /// shrinks excess map capacity without dropping recent finished subagents on open parent tabs.
    pub fn prune_expired(&mut self, now_ms: i64) -> bool {
        let (runs_before, called_before) = (self.runs.len(), self.called.len());
        let mut expired = Vec::new();
        self.runs.retain(|sid, r| {
            let drop_it = matches!(r, LiveRun::Ended { ended_at, .. } if now_ms.saturating_sub(*ended_at) >= EXPIRY_MS);
            if drop_it { expired.push(sid.clone()); }
            !drop_it
        });
        for sid in &expired { self.steps.remove(sid); self.began.remove(sid); self.ends.remove(sid); self.drop_live_for_key(sid); }
        let orphans: Vec<(String, String)> = self.steps.keys().chain(self.began.keys()).chain(self.ends.keys())
            .filter(|k| self.is_orphan_expired(k, now_ms)).cloned().collect();
        let had_orphans = !orphans.is_empty();
        for sid in &orphans { self.steps.remove(sid); self.began.remove(sid); self.ends.remove(sid); self.drop_live_for_key(sid); }
        if self.last_drawn_running.borrow().len() > 64 { self.last_drawn_running.borrow_mut().clear(); }
        self.called.retain(|_, at| now_ms.saturating_sub(*at) < EXPIRY_MS);
        self.cap_called();
        let capped = self.cap_sessions();
        let changed = !expired.is_empty() || had_orphans || capped || self.called.len() != called_before;
        if self.runs.len() != runs_before { self.recompute_earliest_ended(); }
        if changed { self.shrink_tables(); }
        changed
    }

    /// True when any per-session live subagent table holds state for `sid` in any scope.
    pub fn has_session_data(&self, sid: &str) -> bool {
        self.steps.keys().chain(self.began.keys()).chain(self.runs.keys()).chain(self.ends.keys()).any(|(_, id)| id == sid)
            || self.live_times.borrow().values().any(|e| e.child == sid || e.parent == sid)
            || self.last_drawn_running.borrow().keys().any(|(_, id)| id == sid)
    }

    /// Immediately drops live subagent records belonging to closed session `sid` across all scopes.
    pub fn forget_session(&mut self, sid: &str) {
        self.steps.retain(|(_, id), _| id != sid);
        self.began.retain(|(_, id), _| id != sid);
        self.ends.retain(|(_, id), _| id != sid);
        calls::retain_live_times(self, |(_, call), e| call != sid && e.child != sid && e.parent != sid);
        self.last_drawn_running.borrow_mut().retain(|(_, id), _| id != sid);
        let mut removed_ended = false;
        self.runs.retain(|(_, id), r| {
            if id != sid { return true; }
            if matches!(r, LiveRun::Ended { .. }) { removed_ended = true; }
            false
        });
        if removed_ended { self.recompute_earliest_ended(); }
        self.shrink_tables();
    }
}

pub(super) fn shrink_map<K: Eq + Hash, V>(m: &mut HashMap<K, V>) {
    if m.is_empty() && m.capacity() > 0 { *m = HashMap::new(); }
    else if m.capacity() > m.len().saturating_mul(2).saturating_add(16) { m.shrink_to(m.len()); }
}

/// One session's latest steps and when each came, newest last, and the steps it let go of.
#[derive(Default)]
struct Log {
    list: VecDeque<(i64, String)>,
    dropped: usize,
    /// When the newest step it let go of came.
    dropped_at: i64,
}

/// "Read backoff.ts", "Grep reconnect", "Shell bun test": a tool call as a one-line step.
pub fn step_of(name: &str, input: &Value) -> String {
    let get = |k: &str| input[k].as_str().map(str::to_owned);
    let target = match name {
        "shell" | "bash" => get("description").or_else(|| get("command")),
        "read" | "write" | "edit" => get("filePath").or_else(|| get("path")).map(|p| opencode_kit::path::basename(&p).to_owned()),
        "grep" | "glob" => get("pattern"),
        "task" | "subagent" => get("description"),
        "webfetch" => get("url"),
        "skill" => get("name"),
        _ => None,
    };
    format_step_target(name, target.as_deref())
}

pub fn step_of_summary(name: &str, sum: &opencode_kit::model::ToolSummary) -> String {
    let base;
    let target = match name {
        "shell" | "bash" => sum.input.description().or_else(|| sum.input.command()),
        "read" | "write" | "edit" => match sum.input.raw_file_or_path() {
            Some(p) => {
                base = opencode_kit::path::basename(p).to_owned();
                Some(base.as_str())
            }
            None => None,
        },
        "grep" | "glob" => sum.input.pattern(),
        "task" | "subagent" => sum.input.description(),
        "webfetch" => sum.input.url(),
        "skill" => sum.input.input_name(),
        _ => None,
    };
    format_step_target(name, target)
}

fn format_step_target(name: &str, target: Option<&str>) -> String {
    let verb = session_view::turns::tool_title(name);
    match target.map(|t| t.lines().next().unwrap_or("").trim()).filter(|t| !t.is_empty()) {
        Some(t) => format!("{verb} {t}"),
        None => verb.to_owned(),
    }
}

fn first_line(text: &str) -> Option<String> {
    text.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| l.trim_start_matches(['#', '*', '-', ' ']).to_owned())
}

/// Keeps [`Live`] up to date from one event; true when what it shows changed.
pub fn note_agent(host: &mut dyn AgentRowsHost, ty: &str, data: &Value, sid: &str) -> bool {
    let now_ms = host.now_ms();
    if ty == "session.tool.called"
        && matches!(data["name"].as_str(), Some("subagent" | "task"))
        && let Some(id) = data["id"].as_str()
        && !has_scoped(&host.agent_rows().called, host.server_scope(), id)
    {
        let scope = host.server_scope().to_owned();
        let rows = host.agent_rows_mut();
        rows.called.insert((scope, id.to_owned()), now_ms);
        if rows.called.len() > CALLED_CAP { rows.cap_called(); }
    }
    // A session we don't know yet may be a subagent that started while the link was down.
    if sid.is_empty() || host.session_info(sid).is_some_and(|i| i.parent.is_none()) {
        return false;
    }
    let step = match ty {
        "session.tool.called" => step_of(data["name"].as_str().unwrap_or(""), &data["input"]),
        "session.reasoning.started" => opencode_i18n::t!("ui.sessionTurn.status.thinking").to_owned(),
        "session.execution.started" => {
            let key = (host.server_scope().to_owned(), sid.to_owned());
            return host.agent_rows_mut().step(LiveEvent::ExecutionStarted { key, now_ms });
        }
        "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
            let outcome = if ty == "session.execution.succeeded" {
                RunOutcome::Succeeded
            } else if ty == "session.execution.interrupted" {
                RunOutcome::Interrupted
            } else {
                let error = data["error"]["message"].as_str().or(data["error"].as_str()).map(str::to_owned);
                RunOutcome::Failed { error }
            };
            let key = (host.server_scope().to_owned(), sid.to_owned());
            return host.agent_rows_mut().step(LiveEvent::ExecutionEnded { key, outcome, now_ms });
        }
        _ => return false,
    };
    let scope = host.server_scope();
    let began = get_scoped(&host.agent_rows().began, scope, sid).copied().unwrap_or(i64::MIN);
    // The same step again, in the same run.
    if get_scoped(&host.agent_rows().steps, scope, sid).and_then(|log| log.list.back()).is_some_and(|l| l.1 == step && l.0 >= began) {
        return false;
    }
    let key = (scope.to_owned(), sid.to_owned());
    let log = host.agent_rows_mut().steps.entry(key).or_default();
    log.list.push_back((now_ms, step));
    if log.list.len() > LOG
        && let Some((at, _)) = log.list.pop_front()
    {
        log.dropped += 1;
        log.dropped_at = at;
    }
    true
}

/// Drops `child`'s step log, so its row reads its steps from a freshly loaded page.
pub fn forget_agent_steps(host: &mut dyn AgentRowsHost, child: &str) {
    if has_scoped(&host.agent_rows().steps, host.server_scope(), child) {
        let scope = host.server_scope().to_owned();
        let _ = remove_scoped(&mut host.agent_rows_mut().steps, &scope, child);
    }
}

pub use calls::agent_run;

/// When `child`'s current run started, as Desktop dates it (`session/requests/background.ts`):
/// the latest call to it (`call`, when it began running), else the child's creation. A long
/// lived child that a newer call or message woke again started no earlier than it last went
/// idle, and a start we saw live is exact.
pub fn run_started(host: &dyn AgentRowsHost, child: &str, call: Option<i64>) -> i64 {
    let info = host.session_info(child);
    let created = info.map_or(0, |i| i.created);
    let idle = info.and_then(|i| i.idle.get()).unwrap_or(0);
    let seen = host.agent_rows().started_at_in(host.server_scope(), child).unwrap_or(0);
    created.max(idle).max(call.unwrap_or(0)).max(seen)
}

/// The clock running times count to: the host clock's last whole second. Every row, the
/// subagent bar and the capsule's list tick together, exactly a second apart, whenever
/// each run started. Reading arms 1 Hz updates while a rendered subagent badge stays visible.
pub fn run_clock(host: &dyn AgentRowsHost) -> i64 {
    let rows = host.agent_rows();
    let sec = rows.polled.unwrap_or_else(|| host.now_ms()).div_euclid(1000);
    rows.observed_sec.set(Some(sec));
    if matches!(rows.wake.get(), ClockWake::Idle)
        && let Some(waker) = host.waker()
    {
        rows.wake.set(ClockWake::Requested);
        waker();
    }
    sec * 1000
}

pub(super) fn running_fingerprint(running: &HashSet<String>) -> (u64, usize) {
    let mut xor = 0u64;
    for id in running {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut h);
        xor ^= h.finish();
    }
    (xor, running.len())
}

pub(super) fn quiet_cache(scope: String, poll_stamp: Option<[(u64, u64); 3]>, fallback: Option<(String, (u64, usize))>, live_mode: Option<SubagentTimer>) -> Option<PollFastState> {
    match (poll_stamp, fallback) {
        (Some(s), _) => Some(PollFastState::Quiet { scope, stamp: Some(s), active_sid: String::new(), running_fp: (0, 0), live_mode }),
        (None, Some((active_sid, running_fp))) => Some(PollFastState::Quiet { scope, stamp: None, active_sid, running_fp, live_mode }),
        (None, None) => None,
    }
}

pub(super) fn disarm_clock(host: &mut dyn AgentRowsHost, tx: &mut Tx) {
    let rows = host.agent_rows();
    if matches!(rows.wake.replace(ClockWake::Idle), ClockWake::Armed { .. }) { tx.cancel_wake(AGENT_ROWS_WAKE_KEY); }
    rows.observed_sec.set(None);
    rows.live_sec.set(None);
    if rows.polled.is_some() { host.agent_rows_mut().polled = None; }
}

pub(super) fn arm_next_second(rows: &Live, tx: &mut Tx, now: i64, second: i64, now_clock: f64) {
    let next_due_ms = (second + 1) * 1000;
    let wake_cell = &rows.wake;
    if !matches!(wake_cell.get(), ClockWake::Armed { armed_sec, due_ms, due_clock, .. }
        if armed_sec == second && due_clock > now_clock + 1e-6 && due_clock - now_clock <= 1.5 && due_ms <= next_due_ms)
    {
        let due_clock = now_clock + (next_due_ms - now).max(1) as f64 / 1000.0;
        wake_cell.set(ClockWake::Armed { armed_at: now_clock, armed_sec: second, due_ms: next_due_ms, due_clock });
        tx.wake_at_key(AGENT_ROWS_WAKE_KEY, due_clock);
    }
}

fn clear_and_disarm(host: &mut dyn AgentRowsHost, tx: &mut Tx, keep_observed: bool) {
    let rows = host.agent_rows();
    if rows.poll_cache.borrow().is_some() { *rows.poll_cache.borrow_mut() = None; }
    let keep = keep_observed.then(|| rows.observed_sec.get().or_else(|| rows.polled.map(|ms| ms.div_euclid(1000).saturating_sub(1)))).flatten();
    if !matches!(rows.wake.get(), ClockWake::Idle) || rows.polled.is_some() || rows.observed_sec.get() != keep || rows.live_sec.get().is_some() {
        disarm_clock(host, tx);
        if keep.is_some() { host.agent_rows().observed_sec.set(keep); }
    }
}

/// Wakes the host once on each whole second of [`run_clock`] while a running duration badge is
/// actually rendered on screen (visible timeline subagent row or active running subagent bar);
/// true when [`run_clock`] advanced to a new whole second.
pub fn poll(host: &mut dyn AgentRowsHost, tx: &mut Tx) -> bool {
    if !host.active_route_matches_server() {
        clear_and_disarm(host, tx, false);
        return false;
    }
    let now_clock = tx.clock();
    let mut cached_now_ms: Option<i64> = None;
    // Skip `SystemTime::now()` for 1-hour expiry unless at least one ended entry exists and its
    // monotonic `tx.clock()` deadline has elapsed (or has not been anchored yet).
    let needs_prune_check = host.agent_rows().prune_due(now_clock);
    if needs_prune_check {
        let now = host.now_ms();
        cached_now_ms = Some(now);
        if host.agent_rows().has_expired_ended(now) {
            host.agent_rows_mut().step(LiveEvent::PruneExpired { now_ms: now });
        }
        let rows = host.agent_rows();
        if let Some(earliest) = rows.earliest_ended_at
            && now_clock.is_finite()
        {
            let rem_ms = (earliest.saturating_add(3_600_000) - now).max(1) as f64;
            rows.next_prune_clock.set(Some((now_clock, now_clock + rem_ms / 1000.0)));
        }
    }
    let Some(active_sid) = host.session_view_visible().then(|| host.active_session_id()).flatten() else {
        clear_and_disarm(host, tx, false);
        return false;
    };
    if !tx.window_visible() { clear_and_disarm(host, tx, true); return false; }
    let rows_ref = host.agent_rows();
    if host.running_sessions().is_empty()
        && !((rows_ref.observed_sec.get().is_some() || rows_ref.polled.is_some() || rows_ref.has_live_timers())
            && host.child_job_of(active_sid).is_some())
    {
        calls::prune_live_timers(host);
        calls::clear_drawn_scope(host.agent_rows(), host.server_scope());
        clear_and_disarm(host, tx, false);
        return false;
    }
    let live_mode = host.live_timer_mode();
    let poll_stamp = host.poll_stamp();
    {
        let rows = host.agent_rows();
        let scope = host.server_scope();
        let running = host.running_sessions();
        if let Some(cache) = rows.poll_cache.borrow().as_ref() {
            match (cache, rows.wake.get()) {
                (
                    PollFastState::Armed { scope: cs, active_sid: ca, witness, bar_running, live_mode: cm },
                    ClockWake::Armed { armed_at, armed_sec, due_clock, .. },
                ) if cs == scope && ca == active_sid && *cm == live_mode
                    && now_clock.is_finite() && now_clock >= armed_at && now_clock + 1e-6 < due_clock
                    && (running.contains(witness.as_str()) || host.child_job_running(witness)) =>
                {
                    let settled = if live_mode.is_some() {
                        rows.polled.is_none()
                            && (rows.live_sec.get() == Some(armed_sec) || (*bar_running && running.contains(active_sid)))
                    } else {
                        let prev_sec = rows.polled.map(|ms| ms.div_euclid(1000));
                        let obs = rows.observed_sec.get();
                        prev_sec == Some(armed_sec)
                            || (prev_sec.is_none() && (obs == Some(armed_sec) || (obs.is_none() && *bar_running && running.contains(active_sid))))
                    };
                    if settled { return false; }
                }
                (
                    PollFastState::Quiet { scope: cs, stamp, active_sid: ca, running_fp, live_mode: cm },
                    ClockWake::Idle,
                ) if cs == scope && *cm == live_mode && rows.polled.is_none() && rows.observed_sec.get().is_none()
                    && !calls::has_live_timers_for(rows, scope, active_sid) =>
                {
                    let matched = match (poll_stamp, *stamp) {
                        (Some(cur), Some(prev)) => cur == prev,
                        _ => ca == active_sid && *running_fp == running_fingerprint(running),
                    };
                    if matched { return false; }
                }
                _ => {}
            }
        }
    }
    let bar_running = active_is_running_subagent(host);
    if let Some(mode) = live_mode {
        return calls::poll_live_mode(host, tx, mode, calls::LivePollCtx { bar_running, poll_stamp, cached_now_ms, now_clock });
    }
    if host.agent_rows().has_live_timers() {
        calls::clear_live_timers_scope(host.agent_rows(), host.server_scope());
    }
    let (prev_polled, observed_sec) = {
        let rows = host.agent_rows();
        (rows.polled, rows.observed_sec.get())
    };
    if prev_polled.is_none() && observed_sec.is_none() && !bar_running {
        let scope = host.server_scope().to_owned();
        let fallback = (poll_stamp.is_none() && host.session_info(active_sid).is_some())
            .then(|| (active_sid.to_owned(), running_fingerprint(host.running_sessions())));
        disarm_clock(host, tx);
        *host.agent_rows().poll_cache.borrow_mut() = quiet_cache(scope, poll_stamp, fallback, None);
        return false;
    }
    let (witness, all_loaded) = calls::find_shown_running_subagent(host, active_sid, true);
    let Some(witness) = witness else {
        let scope = host.server_scope().to_owned();
        let fallback = (poll_stamp.is_none() && all_loaded)
            .then(|| (active_sid.to_owned(), running_fingerprint(host.running_sessions())));
        disarm_clock(host, tx);
        *host.agent_rows().poll_cache.borrow_mut() = all_loaded.then(|| quiet_cache(scope, poll_stamp, fallback, None)).flatten();
        return false;
    };
    let (witness_owned, active_owned, scope_owned) = (witness.to_owned(), active_sid.to_owned(), host.server_scope().to_owned());
    let drawn_running = (prev_polled.is_some() || observed_sec.is_some()) && calls::has_drawn_running_subagent_row(host, &active_owned);
    let now = cached_now_ms.unwrap_or_else(|| host.now_ms());
    let second = now.div_euclid(1000);
    let prev_second = prev_polled.map(|ms| ms.div_euclid(1000));
    let (ticked, keep_awake) = match (prev_second, observed_sec.filter(|_| drawn_running)) {
        (None, None) => {
            if observed_sec.is_some() { host.agent_rows().observed_sec.set(None); }
            (false, bar_running)
        }
        (None, Some(read_sec)) if read_sec == second => (false, true),
        (Some(prev), _) if prev == second => (false, true),
        (_, Some(_)) => {
            let rows = host.agent_rows_mut();
            rows.polled = Some(now);
            rows.observed_sec.set(None);
            (true, true)
        }
        (Some(_), None) => {
            let rows = host.agent_rows_mut();
            rows.polled = None;
            rows.observed_sec.set(None);
            (false, bar_running)
        }
    };
    if !keep_awake {
        let fallback = poll_stamp.is_none().then(|| (active_owned, running_fingerprint(host.running_sessions())));
        disarm_clock(host, tx);
        *host.agent_rows().poll_cache.borrow_mut() = quiet_cache(scope_owned, poll_stamp, fallback, None);
        return false;
    }
    let rows = host.agent_rows();
    arm_next_second(rows, tx, now, second, now_clock);
    *rows.poll_cache.borrow_mut() = Some(PollFastState::Armed { scope: scope_owned, active_sid: active_owned, witness: witness_owned, bar_running, live_mode: None });
    ticked
}

/// `id` and its loaded parents, up to 32 steps.
fn ancestors<'a>(host: &'a dyn AgentRowsHost, id: &'a str) -> impl Iterator<Item = &'a str> {
    std::iter::successors(Some(id), move |cur| host.session_info(cur)?.parent.as_deref()).take(33)
}

/// Whether `id` is `ancestor` or a session below it (up to 32 steps).
pub(super) fn descends(host: &dyn AgentRowsHost, id: &str, ancestor: &str) -> bool {
    ancestors(host, id).take(32).any(|cur| cur == ancestor)
}

/// Whether `id` or anything below it is running.
fn subtree_running(host: &dyn AgentRowsHost, id: &str) -> bool {
    host.running_sessions().iter().any(|r| descends(host, r, id))
}

/// Whether the open page itself is a running subagent session (showing `subagent-bar`).
fn active_is_running_subagent(host: &dyn AgentRowsHost) -> bool {
    let Some(id) = host.active_session_id() else { return false };
    host.running_sessions().contains(id)
        && host.session_info(id).is_some_and(|i| i.parent.is_some())
}
