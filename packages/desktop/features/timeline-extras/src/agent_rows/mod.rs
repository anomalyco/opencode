//! How a subagent call's row in the timeline is going: its latest steps, how long it has run,
//! and how it ended (`session_view::subagent_card` draws it).

pub mod calls;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use opencode_kit::model::{Assistant, Message, NoticeKind, Part, SessionInfo, ToolStatus, Transcript};
use rune::{Tx, WakeKey};
use serde_json::Value;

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

    /// Metadata for session `id`, if loaded.
    fn session_info(&self, id: &str) -> Option<&SessionInfo>;
    /// Loaded transcript for session `id`, if any.
    fn transcript(&self, id: &str) -> Option<&Transcript>;
    /// Set of currently running session IDs.
    fn running_sessions(&self) -> &HashSet<String>;
    fn child_job_running(&self, child: &str) -> bool;
    fn child_job_of(&self, parent: &str) -> Option<&str>;
    /// Whether the active session page (timeline + subagent bar) is currently visible on screen.
    fn session_view_visible(&self) -> bool {
        true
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
    ExecutionStarted { sid: String, now_ms: i64 },
    ExecutionEnded { sid: String, outcome: RunOutcome, now_ms: i64 },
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
    Armed { active_sid: String, witness: String, bar_running: bool },
    Quiet { stamp: Option<[(u64, u64); 3]>, active_sid: String, running_fp: (u64, usize) },
}

/// What the event stream says about subagents beyond running or not.
#[derive(Default)]
pub struct Live {
    /// Each session's latest steps, kept across its runs so each call's card finds its own.
    steps: HashMap<String, Log>,
    /// When each subagent's latest run started while we watched; kept after it ends for step windows.
    began: HashMap<String, i64>,
    /// Each subagent's current live execution state (running or recently ended).
    runs: HashMap<String, LiveRun>,
    /// Number of `LiveRun::Ended` entries in `runs` (0 skips expiry checks completely).
    ended_count: usize,
    /// Earliest `ended_at` (ms) among `LiveRun::Ended` entries (`None` when `ended_count == 0`).
    earliest_ended_at: Option<i64>,
    /// Cached `(armed_at, due_clock)` in `tx.clock()` domain before which no ended entry expires.
    next_prune_clock: Cell<Option<(f64, f64)>>,
    /// When each subagent's runs ended while we watched, and whether they failed, oldest first.
    pub(crate) ends: HashMap<String, VecDeque<(i64, bool)>>,
    /// When each subagent call began, by its tool part, for calls made while we watched.
    pub called: HashMap<String, i64>,
    /// The last poll's clock while a running time is shown (`None` while hidden so idle sessions
    /// incur zero 1 Hz writes and fallback reads never see a stale timestamp).
    polled: Option<i64>,
    /// Whole second last observed by a rendered [`run_clock`] reader (`Cell` keeps reads untracked
    /// and lets [`poll`] disarm 1 Hz wakes when running subagent tiles are scrolled offscreen).
    observed_sec: Cell<Option<i64>>,
    wake: Cell<ClockWake>,
    poll_cache: RefCell<Option<PollFastState>>,
}

impl Live {
    /// When subagent session `id`'s current live run started, if observed live.
    pub fn started_at(&self, id: &str) -> Option<i64> {
        match self.runs.get(id) {
            Some(LiveRun::Running { started_at }) => Some(*started_at),
            Some(LiveRun::Ended { .. }) | None => None,
        }
    }

    /// Last 1 Hz polled wall clock while any running subagent tile is visible (`None` when idle).
    #[inline]
    pub fn polled_ms(&self) -> Option<i64> { self.polled }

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

    /// True when subagent `id` currently has a `LiveRun::Running` observation.
    #[inline]
    pub fn is_child_running(&self, id: &str) -> bool { matches!(self.runs.get(id), Some(LiveRun::Running { .. })) }

    /// Narrow stamp of live subagent step logs, start/end records, and run state for `id`.
    pub fn child_stamp(&self, id: &str) -> u64 {
        let steps = self.steps.get(id);
        let began = self.began.get(id);
        let run = self.runs.get(id);
        let ends = self.ends.get(id);
        if steps.is_none() && began.is_none() && run.is_none() && ends.is_none() {
            return 0;
        }
        let mut h = std::hash::DefaultHasher::new();
        (
            steps.map(|l| (l.list.len(), l.dropped, l.dropped_at, l.list.back().map(|(at, s)| (*at, s.as_str())))),
            began.copied(),
            run.map(|r| match r {
                LiveRun::Running { started_at } => (*started_at, None, None),
                LiveRun::Ended { ended_at, outcome } => (*ended_at, Some(std::mem::discriminant(outcome)), outcome.error()),
            }),
            ends.map(|e| (e.len(), e.back().copied())),
        )
            .hash(&mut h);
        h.finish().max(1)
    }

    fn ended_run(&self, id: &str) -> Option<(i64, &RunOutcome)> {
        match self.runs.get(id) {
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
            LiveEvent::ExecutionStarted { sid, now_ms } => {
                self.began.insert(sid.clone(), now_ms);
                let prev = self.runs.insert(sid.clone(), LiveRun::Running { started_at: now_ms });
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
                self.steps.contains_key(&sid) || had_ended
            }
            LiveEvent::ExecutionEnded { sid, outcome, now_ms } => {
                let failed = outcome.is_failed();
                let prev = self.runs.insert(sid.clone(), LiveRun::Ended { ended_at: now_ms, outcome });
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
                let ends = self.ends.entry(sid).or_default();
                ends.push_back((now_ms, failed));
                if ends.len() > ENDS {
                    ends.pop_front();
                }
                true
            }
            LiveEvent::PruneExpired { now_ms } => self.prune_expired(now_ms),
        }
    }

    fn session_last_at(&self, sid: &str) -> Option<i64> {
        let ended = match self.runs.get(sid) { Some(LiveRun::Ended { ended_at, .. }) => Some(*ended_at), _ => None };
        let step_at = self.steps.get(sid).and_then(|l| l.list.back().map(|(at, _)| *at).or((l.dropped > 0).then_some(l.dropped_at)));
        [self.began.get(sid).copied(), ended, self.ends.get(sid).and_then(VecDeque::back).map(|(at, _)| *at), step_at].into_iter().flatten().max()
    }

    fn is_orphan_expired(&self, sid: &str, now_ms: i64) -> bool {
        !self.runs.contains_key(sid) && self.session_last_at(sid).is_none_or(|at| now_ms.saturating_sub(at) >= EXPIRY_MS)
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
            let keys: Vec<String> = self.called.iter().filter(|&(_, &t)| t == threshold).take(drop_n).map(|(k, _)| k.clone()).collect();
            for k in keys { self.called.remove(&k); }
        }
    }

    fn cap_sessions(&mut self) -> bool {
        if self.steps.len().max(self.began.len()).max(self.ends.len()).max(self.runs.len()) <= SESSIONS_CAP { return false; }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut candidates: Vec<(i64, String)> = self.runs.keys().chain(self.steps.keys()).chain(self.began.keys()).chain(self.ends.keys())
            .filter(|sid| seen.insert(sid.as_str()) && !self.is_child_running(sid.as_str()))
            .map(|sid| (self.session_last_at(sid).unwrap_or(i64::MIN), sid.clone())).collect();
        let keep = SESSIONS_CAP - 64;
        if candidates.len() <= keep { return false; }
        let drop_n = candidates.len() - keep;
        candidates.select_nth_unstable_by_key(drop_n, |c| c.0);
        for (_, sid) in candidates.into_iter().take(drop_n) {
            self.runs.remove(&sid); self.steps.remove(&sid); self.began.remove(&sid); self.ends.remove(&sid);
        }
        true
    }

    fn shrink_tables(&mut self) {
        shrink_map(&mut self.steps); shrink_map(&mut self.began); shrink_map(&mut self.runs);
        shrink_map(&mut self.ends); shrink_map(&mut self.called);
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
        for sid in &expired { self.steps.remove(sid); self.began.remove(sid); self.ends.remove(sid); }
        let orphans: Vec<String> = self.steps.keys().chain(self.began.keys()).chain(self.ends.keys())
            .filter(|sid| self.is_orphan_expired(sid.as_str(), now_ms)).cloned().collect();
        let had_orphans = !orphans.is_empty();
        for sid in &orphans { self.steps.remove(sid); self.began.remove(sid); self.ends.remove(sid); }
        self.called.retain(|_, at| now_ms.saturating_sub(*at) < EXPIRY_MS);
        self.cap_called();
        let capped = self.cap_sessions();
        let changed = !expired.is_empty() || had_orphans || capped || self.called.len() != called_before;
        if self.runs.len() != runs_before { self.recompute_earliest_ended(); }
        if changed { self.shrink_tables(); }
        changed
    }

    /// True when any per-session live subagent table holds state for `sid`.
    pub fn has_session_data(&self, sid: &str) -> bool {
        self.steps.contains_key(sid) || self.began.contains_key(sid) || self.runs.contains_key(sid) || self.ends.contains_key(sid)
    }

    /// Immediately drops live subagent records belonging to closed session `sid`.
    pub fn forget_session(&mut self, sid: &str) {
        self.steps.remove(sid); self.began.remove(sid); self.ends.remove(sid);
        let removed_ended = matches!(self.runs.remove(sid), Some(LiveRun::Ended { .. }));
        if removed_ended { self.recompute_earliest_ended(); }
        self.shrink_tables();
    }
}

fn shrink_map<K: Eq + Hash, V>(m: &mut HashMap<K, V>) {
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
        && !host.agent_rows().called.contains_key(id)
    {
        let rows = host.agent_rows_mut();
        rows.called.insert(id.to_owned(), now_ms);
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
            return host.agent_rows_mut().step(LiveEvent::ExecutionStarted { sid: sid.to_owned(), now_ms });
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
            return host.agent_rows_mut().step(LiveEvent::ExecutionEnded { sid: sid.to_owned(), outcome, now_ms });
        }
        _ => return false,
    };
    let began = host.agent_rows().began.get(sid).copied().unwrap_or(i64::MIN);
    // The same step again, in the same run.
    if host.agent_rows().steps.get(sid).and_then(|log| log.list.back()).is_some_and(|l| l.1 == step && l.0 >= began) {
        return false;
    }
    let log = host.agent_rows_mut().steps.entry(sid.to_owned()).or_default();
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
    if host.agent_rows().steps.contains_key(child) {
        host.agent_rows_mut().steps.remove(child);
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
    let seen = host.agent_rows().started_at(child).unwrap_or(0);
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

fn running_fingerprint(running: &HashSet<String>) -> (u64, usize) {
    let mut xor = 0u64;
    for id in running {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut h);
        xor ^= h.finish();
    }
    (xor, running.len())
}

fn quiet_cache(poll_stamp: Option<[(u64, u64); 3]>, fallback: Option<(String, (u64, usize))>) -> Option<PollFastState> {
    match (poll_stamp, fallback) {
        (Some(s), _) => Some(PollFastState::Quiet { stamp: Some(s), active_sid: String::new(), running_fp: (0, 0) }),
        (None, Some((active_sid, running_fp))) => Some(PollFastState::Quiet { stamp: None, active_sid, running_fp }),
        (None, None) => None,
    }
}

fn disarm_clock(host: &mut dyn AgentRowsHost, tx: &mut Tx) {
    let rows = host.agent_rows();
    let was_armed = matches!(rows.wake.get(), ClockWake::Armed { .. });
    rows.wake.set(ClockWake::Idle);
    rows.observed_sec.set(None);
    if was_armed {
        tx.cancel_wake(AGENT_ROWS_WAKE_KEY);
    }
    if rows.polled.is_some() {
        host.agent_rows_mut().polled = None;
    }
}

/// Wakes the host once on each whole second of [`run_clock`] while a running duration badge is
/// actually rendered on screen (visible timeline subagent row or active running subagent bar);
/// true when [`run_clock`] advanced to a new whole second.
pub fn poll(host: &mut dyn AgentRowsHost, tx: &mut Tx) -> bool {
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
    let visible = host.session_view_visible();
    let active_sid = visible.then(|| host.active_session_id()).flatten();
    let Some(active_sid) = active_sid.filter(|id| {
        !host.running_sessions().is_empty()
            || ((host.agent_rows().observed_sec.get().is_some() || host.agent_rows().polled.is_some())
                && host.child_job_of(id).is_some())
    }) else {
        let rows = host.agent_rows();
        if rows.poll_cache.borrow().is_some() {
            *rows.poll_cache.borrow_mut() = None;
        }
        if matches!(rows.wake.get(), ClockWake::Idle)
            && rows.polled.is_none()
            && rows.observed_sec.get().is_none()
        {
            return false;
        }
        disarm_clock(host, tx);
        return false;
    };
    let poll_stamp = host.poll_stamp();
    // O(1) steady-state fast exits before calling `host.now_ms()` (`SystemTime::now()`),
    // allocating strings, or walking 32-deep session ancestor chains:
    // 1. `PollFastState::Armed`: `ClockWake::Armed` is strictly in the future and our witness
    //    subagent is still running.
    // 2. `PollFastState::Quiet`: `ClockWake::Idle` with no `polled`/`observed_sec` (either no
    //    running subagent under `active_sid`, or running subagent tiles are scrolled offscreen);
    //    any rendered `run_clock` read transitions `wake` to `ClockWake::Requested` and breaks out.
    {
        let rows = host.agent_rows();
        let wake = rows.wake.get();
        let running = host.running_sessions();
        if let Some(cache) = rows.poll_cache.borrow().as_ref() {
            match (cache, wake) {
                (
                    PollFastState::Armed { active_sid: cached_sid, witness, bar_running },
                    ClockWake::Armed { armed_at, armed_sec, due_clock, .. },
                ) if cached_sid == active_sid
                    && now_clock.is_finite()
                    && now_clock >= armed_at
                    && now_clock + 1e-6 < due_clock
                    && (running.contains(witness.as_str()) || host.child_job_running(witness)) =>
                {
                    let prev_sec = rows.polled.map(|ms| ms.div_euclid(1000));
                    let obs = rows.observed_sec.get();
                    let settled = prev_sec == Some(armed_sec)
                        || (prev_sec.is_none()
                            && (obs == Some(armed_sec)
                                || (obs.is_none()
                                    && *bar_running
                                    && running.contains(active_sid))));
                    if settled {
                        return false;
                    }
                }
                (
                    PollFastState::Quiet { stamp, active_sid: cached_sid, running_fp },
                    ClockWake::Idle,
                ) if rows.polled.is_none() && rows.observed_sec.get().is_none() => {
                    let matched = match (poll_stamp, *stamp) {
                        (Some(cur), Some(prev)) => cur == prev,
                        _ => cached_sid == active_sid && *running_fp == running_fingerprint(running),
                    };
                    if matched {
                        return false;
                    }
                }
                _ => {}
            }
        }
    }
    let bar_running = active_is_running_subagent(host);
    // If no tile read `run_clock`, `polled` is `None`, and the open page is not itself a running
    // subagent, we can cache the quiet state without calling `host.now_ms()` or walking ancestors.
    let (prev_polled, observed_sec) = {
        let rows = host.agent_rows();
        (rows.polled, rows.observed_sec.get())
    };
    if prev_polled.is_none() && observed_sec.is_none() && !bar_running {
        let fallback = (poll_stamp.is_none() && host.session_info(active_sid).is_some())
            .then(|| (active_sid.to_owned(), running_fingerprint(host.running_sessions())));
        disarm_clock(host, tx);
        *host.agent_rows().poll_cache.borrow_mut() = quiet_cache(poll_stamp, fallback);
        return false;
    }
    let (witness, all_loaded) = find_shown_running_subagent(host, active_sid, true);
    let Some(witness) = witness else {
        let fallback = (poll_stamp.is_none() && all_loaded)
            .then(|| (active_sid.to_owned(), running_fingerprint(host.running_sessions())));
        disarm_clock(host, tx);
        *host.agent_rows().poll_cache.borrow_mut() = all_loaded.then(|| quiet_cache(poll_stamp, fallback)).flatten();
        return false;
    };
    let witness_owned = witness.to_owned();
    let active_owned = active_sid.to_owned();
    let now = cached_now_ms.unwrap_or_else(|| host.now_ms());
    let second = now.div_euclid(1000);
    let prev_second = prev_polled.map(|ms| ms.div_euclid(1000));
    let (ticked, keep_awake) = match (prev_second, observed_sec) {
        // No rendered subagent tile read `run_clock`: only keep a 1 Hz wake when the open page
        // itself is a running subagent showing the composer status bar (which reads `NOW_SECOND`).
        (None, None) => (false, bar_running),
        // Rendered tile read this whole second while idle: arm the next second boundary without
        // forcing a redundant commit within the same second.
        (None, Some(read_sec)) if read_sec == second => (false, true),
        // Same whole second as the last publish: preserve `observed_sec` and keep the wake armed.
        (Some(prev), _) if prev == second => (false, true),
        // New whole second and a rendered tile read `run_clock`: publish the new whole second and
        // wait to see whether a rendered tile reads it again during this second.
        (_, Some(_)) => {
            let rows = host.agent_rows_mut();
            rows.polled = Some(now);
            rows.observed_sec.set(None);
            (true, true)
        }
        // Whole second passed with zero rendered `run_clock` reads (tile scrolled offscreen or
        // hidden): clear `polled` and disarm wakes unless the active subagent bar still runs.
        (Some(_), None) => {
            host.agent_rows_mut().polled = None;
            (false, bar_running)
        }
    };
    if !keep_awake {
        let fallback = poll_stamp
            .is_none()
            .then(|| (active_owned, running_fingerprint(host.running_sessions())));
        disarm_clock(host, tx);
        *host.agent_rows().poll_cache.borrow_mut() = quiet_cache(poll_stamp, fallback);
        return false;
    }
    let next_due_ms = (second + 1) * 1000;
    let wake_cell = &host.agent_rows().wake;
    if !matches!(wake_cell.get(), ClockWake::Armed { armed_sec, due_ms, due_clock, .. }
        if armed_sec == second && due_clock > now_clock + 1e-6 && due_clock - now_clock <= 1.5 && due_ms <= next_due_ms)
    {
        let due_clock = now_clock + (next_due_ms - now).max(1) as f64 / 1000.0;
        wake_cell.set(ClockWake::Armed { armed_at: now_clock, armed_sec: second, due_ms: next_due_ms, due_clock });
        tx.wake_at_key(AGENT_ROWS_WAKE_KEY, due_clock);
    }
    *host.agent_rows().poll_cache.borrow_mut() = Some(PollFastState::Armed { active_sid: active_owned, witness: witness_owned, bar_running });
    ticked
}

/// `child`'s latest steps between `from` and `to` (either open), newest last, and how many
/// came before them; None when we saw none.
pub(crate) fn steps_in(host: &dyn AgentRowsHost, child: &str, from: Option<i64>, to: Option<i64>) -> Option<(Vec<String>, usize)> {
    let log = host.agent_rows().steps.get(child)?;
    let mut ring: [&str; KEEP] = [""; KEEP];
    let mut matched = 0usize;
    for (at, step) in &log.list {
        if from.is_none_or(|f| *at >= f) && to.is_none_or(|t| *at < t) {
            ring[matched % KEEP] = step.as_str();
            matched += 1;
        }
    }
    // Steps the log let go of came before every step it kept: count them when the window
    // reaches back past the newest of them.
    let dropped = if log.dropped > 0 && from.is_none_or(|f| f <= log.dropped_at) { log.dropped } else { 0 };
    let count = matched + if matched == 0 { 0 } else { dropped };
    let n = matched.min(KEEP);
    let start = matched - n;
    let mut shown = Vec::with_capacity(n);
    for i in start..matched {
        shown.push(ring[i % KEEP].to_owned());
    }
    Some((shown, count - n))
}

/// The child's last tool call since `from`.
fn last_tool(host: &dyn AgentRowsHost, child: &str, from: Option<i64>) -> Option<String> {
    steps_of(host, child, from, None).find_map(|a| {
        a.parts.iter().rev().find_map(|p| match p {
            Part::Tool(t) => Some(step_of_summary(&t.name, t.payload.summary())),
            _ => None,
        })
    })
}

/// The first line of the child's last answer between `from` and `to`.
pub(crate) fn answer(host: &dyn AgentRowsHost, child: &str, from: Option<i64>, to: Option<i64>) -> Option<String> {
    steps_of(host, child, from, to).find_map(|a| {
        a.parts.iter().rev().find_map(|p| match p {
            Part::Text { text } => text.with_str(first_line),
            _ => None,
        })
    })
}

/// The child's steps that began between `from` and `to`, newest first: all of them when
/// both are open.
pub(crate) fn steps_of<'a>(host: &'a dyn AgentRowsHost, child: &str, from: Option<i64>, to: Option<i64>) -> impl Iterator<Item = &'a Assistant> {
    let open = from.is_none() && to.is_none();
    let messages = host.transcript(child).map_or(&[][..], |t| &t.messages[..]);
    messages.iter().rev().filter_map(move |m| match m {
        Message::Assistant(a) if open || (a.created > 0 && from.is_none_or(|f| a.created >= f) && to.is_none_or(|t| a.created < t)) => Some(a),
        _ => None,
    })
}

/// `id` and its loaded parents, up to 32 steps.
fn ancestors<'a>(host: &'a dyn AgentRowsHost, id: &'a str) -> impl Iterator<Item = &'a str> {
    std::iter::successors(Some(id), move |cur| host.session_info(cur)?.parent.as_deref()).take(33)
}

/// Whether `id` is `ancestor` or a session below it (up to 32 steps).
fn descends(host: &dyn AgentRowsHost, id: &str, ancestor: &str) -> bool {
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

/// Trailing live foreground `task`/`subagent` call whose child ID landed before `execution.started`.
fn active_foreground_subagent<'a>(host: &'a dyn AgentRowsHost, active_id: &str) -> Option<&'a str> {
    if !host.running_sessions().contains(active_id) { return None; }
    let last = host.transcript(active_id)?.messages.iter().rev().find(|m| !matches!(m, Message::Notice(n) if !matches!(n.kind, NoticeKind::Idle)));
    let Some(Message::Assistant(step)) = last else { return None };
    if step.completed.is_some() || step.has_error() { return None; }
    step.parts.iter().rev().find_map(|p| match p {
        Part::Tool(t) if t.status == ToolStatus::Running && matches!(t.name.as_str(), "task" | "subagent") => t.payload.summary().subagent_session(),
        _ => None,
    })
}

/// Returns `(witness_subagent_id, all_running_loaded)` for `active_id` (`include_self` includes a
/// running subagent page's own `subagent-bar`, never a root parent session).
fn find_shown_running_subagent<'a>(host: &'a dyn AgentRowsHost, active_id: &str, include_self: bool) -> (Option<&'a str>, bool) {
    let mut all_loaded = true;
    for r in host.running_sessions() {
        if !include_self && r == active_id { continue; }
        let Some(info) = host.session_info(r) else { all_loaded = false; continue; };
        if info.parent.is_some() && descends(host, r, active_id) { return (Some(r.as_str()), all_loaded); }
    }
    (host.child_job_of(active_id).or_else(|| active_foreground_subagent(host, active_id)), all_loaded)
}

/// Whether `active_id` displays a running subagent row needing 1 Hz elapsed refreshes.
pub fn has_shown_running_subagent_row(host: &dyn AgentRowsHost, active_id: &str) -> bool { find_shown_running_subagent(host, active_id, false).0.is_some() }
