//! Local OpenCode background service discovery, ensuring, contender management, and termination
//! (`packages/client/src/promise/service.ts`, `service-contender.ts`, `service-timing.ts`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::time::Instant;

pub(super) use super::probe::{
    ERR_INCOMPATIBLE_PROTOCOL, ERR_START_FAILED, Endpoint, Info, PtyMode, auth_header, normalize_origin, read_info,
};
use super::probe::{
    Decision, ProbeAgent, ProbeOutcome, ServiceState, decide, matches_version, probe_result, same_info,
    same_registration,
};
use super::{process, pty_handoff};

/// Verified running service endpoint paired with its registered PID, `/api/info` version,
/// and whether this call adopted an already-running process it did not spawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Discovered {
    pub(super) endpoint: Endpoint,
    pub(super) pid: u32,
    pub(super) version: Option<String>,
    pub(super) adopted_existing: bool,
}

/// After SIGTERM, a service has this many milliseconds to tear down before it reports what is
/// stuck and exits (`shutdownDeadline`, `packages/client/src/service.ts:37-38`).
const SHUTDOWN_DEADLINE_MS: u32 = 10_000;
/// Milliseconds a service then takes to flush its logs before it exits
/// (`shutdownLogFlush`, `packages/client/src/service.ts:40-41`).
const SHUTDOWN_LOG_FLUSH_MS: u32 = 1_500;
const STOP_POLL_INTERVAL_MS: u32 = 50;
/// Synchronous graceful-stop cap on app quit before escalating to force terminate, keeping
/// `shutdown_on_quit` snappy instead of blocking the UI thread for the full daemon teardown budget.
const QUIT_STOP_TIMEOUT_MS: u32 = 2_000;
/// Bounded wait after `SIGKILL`/`TerminateProcess`: a force-killed process exits immediately
/// unless wedged in uninterruptible kernel state.
const FORCE_STOP_TIMEOUT_MS: u32 = 500;
const FORCE_STOP_POLL_ATTEMPTS: u32 = FORCE_STOP_TIMEOUT_MS.div_ceil(STOP_POLL_INTERVAL_MS);

/// EnsureTiming (packages/client/src/service-timing.ts:1-28).
#[derive(Clone, Copy, Debug)]
pub(super) struct EnsureTiming {
    pub(super) poll_interval: Duration,
    pub(super) request_timeout: Duration,
    pub(super) spawn_delay: Duration,
    pub(super) max_spawn_delay: Duration,
    pub(super) promise_timeout: Duration,
    pub(super) stop_poll_interval: Duration,
    pub(super) stop_poll_attempts: u32,
}

pub(super) const DEFAULT_TIMING: EnsureTiming = EnsureTiming {
    poll_interval: Duration::from_millis(25),
    request_timeout: Duration::from_secs(2),
    spawn_delay: Duration::from_secs(5),
    max_spawn_delay: Duration::from_secs(30),
    promise_timeout: Duration::from_secs(120),
    stop_poll_interval: Duration::from_millis(STOP_POLL_INTERVAL_MS as u64),
    // Give a stopping service its whole shutdown deadline before SIGKILL cuts its teardown short.
    stop_poll_attempts: (SHUTDOWN_DEADLINE_MS + SHUTDOWN_LOG_FLUSH_MS).div_ceil(STOP_POLL_INTERVAL_MS),
};

const _: () = assert!(
    DEFAULT_TIMING.stop_poll_attempts == 230
        && DEFAULT_TIMING.stop_poll_interval.as_millis() * (DEFAULT_TIMING.stop_poll_attempts as u128)
            >= (SHUTDOWN_DEADLINE_MS + SHUTDOWN_LOG_FLUSH_MS) as u128
);

/// Bounded stop timing for synchronous app quit (`shutdown_on_quit`), capping the graceful wait
/// to 2 s before escalating to [`process::terminate_force`].
pub(super) const QUIT_TIMING: EnsureTiming = EnsureTiming {
    stop_poll_attempts: QUIT_STOP_TIMEOUT_MS.div_ceil(STOP_POLL_INTERVAL_MS),
    ..DEFAULT_TIMING
};

/// User-facing retry notice emitted when `ensure` loops on a competing or restarting service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetryNotice {
    Competing,
    Startup { attempt: u32 },
}

pub(super) const ERR_TIMED_OUT: &str = "Timed out waiting for the background service to start";

pub(super) fn is_timed_out_error(message: &str) -> bool {
    message == ERR_TIMED_OUT || message == opencode_i18n::t!("rune.sidecar.startTimedOut")
}

pub(super) struct EnsureOptions<'a> {
    pub(super) file: &'a Path,
    pub(super) version: Option<&'a str>,
    pub(super) command: &'a [String],
    pub(super) env: &'a BTreeMap<String, String>,
    pub(super) timing: EnsureTiming,
    pub(super) on_retry: &'a dyn Fn(RetryNotice),
}

/// Resolves `<XDG_STATE_HOME || <home>/.local/state>` from `var`
/// (`packages/client/src/service-probe.ts:39-41`).
pub(super) fn state_dir_with(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(xdg) = var("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg));
    }
    let home = rune::dirs::home_from(var)?;
    Some(home.join(".local").join("state"))
}

/// Cap on poll sleep while waiting in `SpawnClock::Cooldown` (`25ms -> 50ms -> 100ms -> 200ms -> 250ms`).
const MAX_COOLDOWN_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Consecutive non-OpenCode HTTP `500` / unauthenticated `401` responses before treating a live
/// registration as dangling and recruiting a fresh service without waiting out the cooldown.
const NON_OPENCODE_REJECT_ATTEMPTS: u32 = 3;
/// Minimum interval between re-probes of a rejected `service.json` registration so a transiently
/// failing incumbent that recovers without rewriting `service.json` is still adopted without
/// hammering loopback while a contender boots.
const REJECTED_REPROBE_INTERVAL: Duration = Duration::from_secs(1);
/// How long a registered service may keep timing out `/api/info` probes while its process is
/// still alive before `ensure` replaces it. A blocked JS main thread leaves the process healthy
/// but unresponsive for a minute or more (40-85 s stalls observed in #76138); replacing it
/// discards PTY handoff and cancels in-flight tool calls, and under many sessions the restart
/// stampede pushes the replacement into the same stall. Kept below `DEFAULT_TIMING.promise_timeout`
/// (120 s) so a ride-out still completes inside one `ensure` call. A dead process is replaced at once.
const UNRESPONSIVE_REPLACE_AFTER: Duration = Duration::from_secs(90);
/// Minimum spacing between `/api/info` probes while riding out an alive-but-unresponsive
/// service, so the stall is not probed every loop tick.
const UNRESPONSIVE_PROBE_SPACING: Duration = Duration::from_secs(5);

/// `eprintln!` is invisible in packaged GUI builds (post-boot stderr reaches no file), so every
/// sidecar lifecycle decision is also appended to `sidecar.log` next to `service.json` (#76138).
fn sidecar_log(file: &Path, message: &str) {
    eprintln!("opencode-rune: {message}");
    let log = file.with_file_name("sidecar.log");
    let Ok(mut out) = std::fs::OpenOptions::new().create(true).append(true).open(log) else {
        return;
    };
    use std::io::Write as _;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let _ = writeln!(out, "[{secs}] {message}");
}

/// Service.discover() (packages/client/src/promise/service.ts:16-22).
pub(super) fn discover(file: &Path, required_version: Option<&str>) -> Option<Discovered> {
    let info = read_info(file)?;
    let mut agent = ProbeAgent::new(DEFAULT_TIMING.request_timeout);
    let ProbeOutcome::Service(found) = probe_result(&info, &mut agent) else {
        return None;
    };
    if found.state != ServiceState::Ready || !found.compatible {
        return None;
    }
    if !matches_version(found.version.as_deref(), required_version) {
        return None;
    }
    Some(Discovered { endpoint: found.endpoint, pid: found.info.pid, version: found.version, adopted_existing: true })
}

const STDERR_LIMIT: usize = 8 * 1024;
/// A process the server started can inherit its stderr and keep the pipe open after the server
/// exits, so EOF may never arrive. Wait up to this long after a failed exit for the reader thread
/// to drain already-buffered output, then stop waiting (`stderrDrain`, `opencode#68281`).
const STDERR_DRAIN: Duration = Duration::from_millis(100);

/// Explicit lifecycle state of a spawned background service contender.
enum ContenderState {
    Running { child: process::DetachedChild },
    Draining { status: ExitStatus, exited_at: Instant },
    Released,
}

enum ContenderEvent {
    Exited { status: ExitStatus, now: Instant, stderr_eof: bool },
    DrainCheck { now: Instant, stderr_eof: bool },
    Release,
}

enum ContenderEffect {
    None,
    ReportExit(ExitStatus),
    Reap(process::DetachedChild),
}

fn step_contender(state: &mut ContenderState, event: ContenderEvent) -> ContenderEffect {
    match (std::mem::replace(state, ContenderState::Released), event) {
        (ContenderState::Running { .. }, ContenderEvent::Exited { status, now, stderr_eof }) => {
            if status.success() || stderr_eof {
                ContenderEffect::ReportExit(status)
            } else {
                // Wait up to STDERR_DRAIN on a failed exit so buffered stderr lands even if a
                // descendant keeps the pipe open (`service-contender.ts:45-52`, `opencode#68281`).
                *state = ContenderState::Draining { status, exited_at: now };
                ContenderEffect::None
            }
        }
        (ContenderState::Running { child }, ContenderEvent::Release) => ContenderEffect::Reap(child),
        (ContenderState::Running { child }, ContenderEvent::DrainCheck { .. }) => {
            *state = ContenderState::Running { child };
            ContenderEffect::None
        }
        (ContenderState::Draining { status, exited_at }, ContenderEvent::DrainCheck { now, stderr_eof }) => {
            if stderr_eof || now.saturating_duration_since(exited_at) >= STDERR_DRAIN {
                ContenderEffect::ReportExit(status)
            } else {
                *state = ContenderState::Draining { status, exited_at };
                ContenderEffect::None
            }
        }
        (ContenderState::Draining { .. }, ContenderEvent::Release) => ContenderEffect::None,
        (ContenderState::Draining { status, exited_at }, ContenderEvent::Exited { .. }) => {
            *state = ContenderState::Draining { status, exited_at };
            ContenderEffect::None
        }
        (ContenderState::Released, _) => ContenderEffect::None,
    }
}

/// A spawned opencode serve --service contender (packages/client/src/service-contender.ts:4-55).
struct Contender {
    state: ContenderState,
    pid: u32,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_eof: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
}

/// The error shown when the service command can't even start, kept off the spawn path.
#[cold]
#[inline(never)]
fn start_failed(e: std::io::Error) -> String {
    opencode_i18n::t!("rune.sidecar.startFailed", error = e)
}

impl Contender {
    fn spawn(command: &[String], env: &BTreeMap<String, String>) -> Result<Self, String> {
        let Some((program, args)) = command.split_first() else {
            return Err(opencode_i18n::t!("rune.sidecar.missingCommand").into());
        };
        let mut child = process::spawn_detached(program, args, env).map_err(start_failed)?;
        let pid = child.id();
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let stderr_eof = Arc::new(AtomicBool::new(child.stderr.is_none()));
        let released = Arc::new(AtomicBool::new(false));
        if let Some(mut pipe) = child.stderr.take() {
            let buf = stderr.clone();
            let eof = stderr_eof.clone();
            let flag = released.clone();
            // Drain stderr until EOF even after release so the detached server never hits SIGPIPE.
            let spawned = std::thread::Builder::new()
                .name("opencode-svc-stderr".into())
                .spawn(move || {
                    let mut chunk = [0u8; 2048];
                    loop {
                        match pipe.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if flag.load(Ordering::Relaxed) {
                                    continue;
                                }
                                let mut dst = buf.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                                let slice = &chunk[..n];
                                if slice.len() >= STDERR_LIMIT {
                                    dst.clear();
                                    dst.extend_from_slice(&slice[slice.len() - STDERR_LIMIT..]);
                                } else {
                                    let overflow = (dst.len() + slice.len()).saturating_sub(STDERR_LIMIT);
                                    if overflow > 0 {
                                        dst.drain(..overflow);
                                    }
                                    dst.extend_from_slice(slice);
                                }
                            }
                        }
                    }
                    eof.store(true, Ordering::Release);
                });
            if spawned.is_err() {
                stderr_eof.store(true, Ordering::Release);
            }
        }
        Ok(Self { state: ContenderState::Running { child }, pid, stderr, stderr_eof, released })
    }

    fn poll_exited(&mut self) -> Option<ExitStatus> {
        let event = match &mut self.state {
            ContenderState::Running { child } => match child.try_wait() {
                Ok(Some(status)) => ContenderEvent::Exited {
                    status,
                    now: Instant::now(),
                    stderr_eof: self.stderr_eof.load(Ordering::Acquire),
                },
                Ok(None) => return None,
                Err(err) => {
                    eprintln!("opencode-rune: failed to poll background service contender (pid {}): {err}", self.pid);
                    return None;
                }
            },
            ContenderState::Draining { .. } => ContenderEvent::DrainCheck {
                now: Instant::now(),
                stderr_eof: self.stderr_eof.load(Ordering::Acquire),
            },
            ContenderState::Released => return None,
        };
        match step_contender(&mut self.state, event) {
            ContenderEffect::ReportExit(status) => Some(status),
            ContenderEffect::Reap(child) => {
                child.reap();
                None
            }
            ContenderEffect::None => None,
        }
    }

    fn stderr_text(&self) -> String {
        let bytes = self.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).trim().to_owned()
    }

    fn release(&mut self) {
        self.released.store(true, Ordering::Relaxed);
        self.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        if let ContenderEffect::Reap(child) = step_contender(&mut self.state, ContenderEvent::Release) {
            child.reap();
        }
    }
}

impl Drop for Contender {
    fn drop(&mut self) {
        self.release();
    }
}

/// Explicit spawn pacing clock for ContenderPool (packages/client/src/service-contender.ts:62-117).
enum SpawnClock {
    /// No contender spawned yet: a live existing registration gets one spawn_delay grace first;
    /// otherwise spawn immediately.
    Initial,
    /// Waiting until since + spawn_delay before recruiting another contender.
    Cooldown(Instant),
    /// Next recruit runs immediately (after evicting an unresponsive owner).
    ReadyNow,
}

/// contenderPool() (packages/client/src/service-contender.ts:61-118).
struct ContenderPool {
    contenders: Vec<Contender>,
    spawned_pids: Vec<u32>,
    failure: Option<String>,
    timing: EnsureTiming,
    spawn_delay: Duration,
    clock: SpawnClock,
}

impl ContenderPool {
    fn new(timing: EnsureTiming) -> Self {
        Self {
            contenders: Vec::new(),
            spawned_pids: Vec::new(),
            failure: None,
            timing,
            spawn_delay: timing.spawn_delay,
            clock: SpawnClock::Initial,
        }
    }

    fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    fn service_answered(&mut self) {
        self.spawn_delay = self.timing.spawn_delay;
    }

    fn evict(&mut self, pid: u32) {
        let mut kept = Vec::with_capacity(self.contenders.len());
        for mut item in self.contenders.drain(..) {
            if item.pid == pid || item.poll_exited().is_some() {
                item.release();
            } else {
                kept.push(item);
            }
        }
        self.contenders = kept;
        self.failure = None;
        self.clock = SpawnClock::Initial;
    }

    fn recruit_now(&mut self) {
        self.clock = SpawnClock::ReadyNow;
    }

    fn reap(&mut self) -> Option<String> {
        let mut kept = Vec::with_capacity(self.contenders.len());
        let mut any_clean_exit = false;
        let mut exited_pids = Vec::new();
        for mut item in self.contenders.drain(..) {
            if let Some(status) = item.poll_exited() {
                if status.success() {
                    any_clean_exit = true;
                    exited_pids.push(item.pid);
                } else {
                    let msg = contender_failure(status, &item.stderr_text());
                    eprintln!("opencode-rune: background service contender (pid {}) failed: {msg}", item.pid);
                    if self.failure.is_none() {
                        self.failure = Some(msg);
                    }
                }
                item.release();
            } else {
                kept.push(item);
            }
        }
        if any_clean_exit {
            self.spawn_delay = (self.spawn_delay * 2).min(self.timing.max_spawn_delay);
            for pid in exited_pids {
                eprintln!(
                    "opencode-rune: background service contender (pid {pid}) exited before registering; next spawn delay {}s",
                    self.spawn_delay.as_secs()
                );
            }
        }
        self.contenders = kept;
        if self.contenders.is_empty() { self.failure.clone() } else { None }
    }

    fn should_recruit(&mut self, live_registration: bool) -> bool {
        if self.failure.is_some() || self.contenders.len() >= 2 {
            return false;
        }
        match self.clock {
            SpawnClock::Initial => {
                if live_registration {
                    self.clock = SpawnClock::Cooldown(Instant::now());
                    false
                } else {
                    true
                }
            }
            SpawnClock::ReadyNow => true,
            SpawnClock::Cooldown(since) => since.elapsed() >= self.spawn_delay,
        }
    }

    fn add(&mut self, contender: Contender) {
        self.spawned_pids.push(contender.pid);
        self.contenders.push(contender);
        self.clock = SpawnClock::Cooldown(Instant::now());
    }

    fn owns_pid(&self, pid: u32) -> bool {
        self.spawned_pids.contains(&pid)
    }

    fn in_cooldown(&self) -> bool {
        matches!(self.clock, SpawnClock::Cooldown(_))
    }

    fn has_contenders(&self) -> bool {
        !self.contenders.is_empty()
    }
}

impl Drop for ContenderPool {
    fn drop(&mut self) {
        for item in &mut self.contenders {
            item.release();
        }
    }
}

/// `STATUS_ILLEGAL_INSTRUCTION`: how Windows reports what Unix reports as `SIGILL`
/// (`packages/client/src/service-contender.ts:18-19`, `opencode#70027`).
const WINDOWS_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;

fn contender_failure(status: ExitStatus, stderr: &str) -> String {
    let (base, unsupported_cpu) = match status.code() {
        Some(code) if code as u32 == WINDOWS_ILLEGAL_INSTRUCTION => {
            let code = code as u32;
            (opencode_i18n::t!("rune.sidecar.exitedWithCode", code = code), true)
        }
        Some(code) => (opencode_i18n::t!("rune.sidecar.exitedWithCode", code = code), false),
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                match status.signal() {
                    Some(sig) if sig == libc::SIGILL => (
                        opencode_i18n::t!("rune.sidecar.terminatedBySignal", signal = "SIGILL"),
                        true,
                    ),
                    Some(sig) => (
                        opencode_i18n::t!("rune.sidecar.terminatedBySignal", signal = sig),
                        false,
                    ),
                    None => (opencode_i18n::t!("rune.sidecar.terminatedUnexpectedly").to_owned(), false),
                }
            }
            #[cfg(not(unix))]
            {
                (opencode_i18n::t!("rune.sidecar.terminatedUnexpectedly").to_owned(), false)
            }
        }
    };
    let message = if unsupported_cpu {
        format!("{base}{}", opencode_i18n::t!("rune.sidecar.unsupportedCpuHint"))
    } else {
        base
    };
    if stderr.is_empty() { message } else { format!("{message}\n{stderr}") }
}

/// Whether a repeated spawn/replace loop inside one `ensure` call has already been surfaced to the UI.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RetryReport {
    Quiet,
    Reported,
}

/// Consecutive abnormal probe responses observed for the same `service.json` registration.
enum ProbeStreak {
    None,
    TimedOut { info: Box<Info>, count: u32, since: Instant },
    NonOpenCode { info: Box<Info>, count: u32 },
    Rejected { info: Box<Info>, last_probe: Instant },
}

/// Exponential poll sleep backoff while waiting on `SpawnClock::Cooldown` (`25ms -> 250ms`),
/// resetting to `base` when leaving cooldown, spawning/replacing/terminating a service, or
/// leaving `ProbeStreak::Rejected`.
struct PollBackoff {
    base: Duration,
    max: Duration,
    current: Duration,
}

impl PollBackoff {
    fn new(base: Duration) -> Self {
        Self { base, max: base.max(MAX_COOLDOWN_POLL_INTERVAL), current: base }
    }

    fn reset(&mut self) {
        self.current = self.base;
    }

    fn next_sleep(&mut self, in_cooldown: bool, remaining: Duration) -> Duration {
        let wait = self.current;
        self.current = if in_cooldown { self.current.saturating_mul(2).min(self.max) } else { self.base };
        wait.min(remaining)
    }
}

/// Service.ensure() (packages/client/src/promise/service.ts:24-95).
pub(super) fn ensure(opts: &EnsureOptions<'_>, disposed: &AtomicBool) -> Result<Discovered, String> {
    let deadline = Instant::now() + opts.timing.promise_timeout;
    let mut pool = ContenderPool::new(opts.timing);
    let mut agent = ProbeAgent::new(opts.timing.request_timeout);
    let mut backoff = PollBackoff::new(opts.timing.poll_interval);
    let mut streak = ProbeStreak::None;
    let mut immediate_recruit_for: Option<Box<Info>> = None;
    let mut spawns: u32 = 0;
    let mut replaces: u32 = 0;
    let mut reported = RetryReport::Quiet;

    loop {
        if disposed.load(Ordering::Relaxed) {
            return Err(opencode_servers::sidecar::DISPOSED_ERROR.into());
        }
        if Instant::now() >= deadline {
            return Err(pool
                .failure()
                .map(str::to_owned)
                .unwrap_or_else(|| opencode_i18n::t!("rune.sidecar.startTimedOut").into()));
        }

        let info = read_info(opts.file);
        if immediate_recruit_for
            .as_deref()
            .is_some_and(|prev| info.as_ref().is_none_or(|current| !same_registration(prev, current)))
        {
            immediate_recruit_for = None;
        }
        let (outcome, probed_now) = match (&streak, &info) {
            (ProbeStreak::Rejected { info: rejected, last_probe }, Some(current))
                if same_registration(rejected, current) && last_probe.elapsed() < REJECTED_REPROBE_INTERVAL =>
            {
                (ProbeOutcome::AuthRejected, false)
            }
            (_, Some(current)) => (probe_result(current, &mut agent), true),
            (_, None) => (ProbeOutcome::Unavailable, false),
        };

        let mut dangling = false;
        let mut stalled_live = false;
        match (&outcome, &info) {
            (ProbeOutcome::TimedOut, Some(current)) => {
                let (count, since) = match &streak {
                    ProbeStreak::TimedOut { info: prev, count, since } if same_info(prev, current) => (count + 1, *since),
                    _ => (1, Instant::now()),
                };
                // A probe timeout means the endpoint stopped answering inside the request
                // budget, not that the process died: a dead one refuses connections and lands
                // in `ProbeOutcome::Unavailable`. Replacing a live service discards PTY
                // handoff and cancels in-flight tool calls, so a blocked JS main thread gets a
                // grace window before replacement; only a gone process or a stall that outlasts
                // the window is replaced (#76138).
                let alive = process::is_alive(current.pid);
                if count >= 3 && (!alive || since.elapsed() >= UNRESPONSIVE_REPLACE_AFTER) {
                    sidecar_log(
                        opts.file,
                        &format!(
                            "background service (pid {}) is {}; replacing it",
                            current.pid,
                            if alive {
                                format!("unresponsive for {}s", since.elapsed().as_secs())
                            } else {
                                "not running anymore".to_owned()
                            }
                        ),
                    );
                    pty_handoff::clear(opts.file);
                    // Evict first so if `current.pid` is a contender of ours, its reaper reaps it immediately
                    // on exit instead of `wait_until_stopped` stalling on a Unix zombie.
                    pool.evict(current.pid);
                    terminate(opts.file, current, opts.timing)?;
                    pool.recruit_now();
                    backoff.reset();
                    streak = ProbeStreak::None;
                } else {
                    streak = ProbeStreak::TimedOut { info: Box::new(current.clone()), count, since };
                    if count >= 3 && alive {
                        stalled_live = true;
                    }
                }
            }
            (ProbeOutcome::AuthRejected, Some(current)) => {
                dangling = true;
                if let ProbeStreak::Rejected { info: prev, last_probe } = &mut streak
                    && same_registration(prev, current)
                {
                    if probed_now {
                        *last_probe = Instant::now();
                    }
                } else {
                    sidecar_log(
                        opts.file,
                        &format!("registered background service (pid {current_pid}) rejected credentials; starting a fresh service", current_pid = current.pid),
                    );
                    streak = ProbeStreak::Rejected { info: Box::new(current.clone()), last_probe: Instant::now() };
                    if !pool.has_contenders()
                        && immediate_recruit_for.as_deref().is_none_or(|prev| !same_registration(prev, current))
                    {
                        immediate_recruit_for = Some(Box::new(current.clone()));
                        pool.recruit_now();
                    }
                }
            }
            (ProbeOutcome::NonOpenCodeError, Some(current)) => {
                if let ProbeStreak::Rejected { info: prev, last_probe } = &mut streak
                    && same_registration(prev, current)
                {
                    dangling = true;
                    *last_probe = Instant::now();
                } else {
                    let count = match &streak {
                        ProbeStreak::NonOpenCode { info: prev, count } if same_registration(prev, current) => count + 1,
                        _ => 1,
                    };
                    if count >= NON_OPENCODE_REJECT_ATTEMPTS {
                        dangling = true;
                        sidecar_log(
                            opts.file,
                            &format!(
                                "registered background service (pid {}) returned non-OpenCode errors; starting a fresh service",
                                current.pid
                            ),
                        );
                        streak = ProbeStreak::Rejected { info: Box::new(current.clone()), last_probe: Instant::now() };
                        if !pool.has_contenders()
                            && immediate_recruit_for.as_deref().is_none_or(|prev| !same_registration(prev, current))
                        {
                            immediate_recruit_for = Some(Box::new(current.clone()));
                            pool.recruit_now();
                        }
                    } else {
                        streak = ProbeStreak::NonOpenCode { info: Box::new(current.clone()), count };
                    }
                }
            }
            _ => {
                if matches!(streak, ProbeStreak::Rejected { .. }) {
                    backoff.reset();
                }
                streak = ProbeStreak::None;
            }
        }

        let reaped_error = pool.reap();

        if let ProbeOutcome::Service(svc) = outcome {
            pool.service_answered();
            match decide(&svc, opts.version) {
                Decision::Fail(err) => return Err(err),
                Decision::Reuse => {
                    pty_handoff::complete(opts.file, &svc.info);
                    let adopted_existing = !pool.owns_pid(svc.info.pid);
                    return Ok(Discovered { endpoint: svc.endpoint, pid: svc.info.pid, version: svc.version, adopted_existing });
                }
                Decision::Replace { pty } => {
                    replaces = replaces.saturating_add(1);
                    sidecar_log(
                        opts.file,
                        &format!(
                            "replacing background service (pid {}, version {:?} -> {:?}, attempt #{replaces})",
                            svc.info.pid, svc.version, opts.version
                        ),
                    );
                    if replaces >= 2 && reported == RetryReport::Quiet {
                        reported = RetryReport::Reported;
                        (opts.on_retry)(RetryNotice::Competing);
                    }
                    pool.evict(svc.info.pid);
                    let _ = stop(opts.file, pty, opts.timing);
                    backoff.reset();
                }
                Decision::Wait => {}
            }
        } else {
            if let Some(failed) = reaped_error {
                if !probed_now
                    && let Some(current) = &info
                    && let ProbeOutcome::Service(svc) = probe_result(current, &mut agent)
                    && decide(&svc, opts.version) == Decision::Reuse
                {
                    pty_handoff::complete(opts.file, &svc.info);
                    let adopted_existing = !pool.owns_pid(svc.info.pid);
                    return Ok(Discovered { endpoint: svc.endpoint, pid: svc.info.pid, version: svc.version, adopted_existing });
                }
                return Err(failed);
            }
            // Match service-contender.ts:100-108: give a live booting registration one spawn
            // delay before competing, while a stale or rejected registration recruits at once.
            let live_reg = !dangling && info.as_ref().is_some_and(|i| process::is_alive(i.pid));
            if pool.should_recruit(live_reg) {
                spawns = spawns.saturating_add(1);
                let child_env = pty_handoff::environment(opts.file, opts.env);
                let contender = Contender::spawn(opts.command, &child_env)?;
                if spawns == 1 {
                    sidecar_log(opts.file, &format!("starting local OpenCode background service (pid {})", contender.pid));
                } else {
                    sidecar_log(
                        opts.file,
                        &format!("retrying local OpenCode background service start (attempt #{spawns}, pid {})", contender.pid),
                    );
                    if reported == RetryReport::Quiet {
                        reported = RetryReport::Reported;
                        (opts.on_retry)(RetryNotice::Startup { attempt: spawns });
                    }
                }
                pool.add(contender);
                backoff.reset();
            }
        }

        // While riding out an alive-but-unresponsive service, space the probes out instead of
        // hammering a blocked main thread every poll tick.
        let wait = backoff.next_sleep(pool.in_cooldown(), deadline.saturating_duration_since(Instant::now()));
        let wait = if stalled_live { wait.max(UNRESPONSIVE_PROBE_SPACING) } else { wait };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
    }
}

/// Service.stop() (packages/client/src/promise/service.ts:98-107).
pub(super) fn stop(file: &Path, pty: PtyMode, timing: EnsureTiming) -> Result<(), String> {
    let info = read_info(file);
    match (pty, &info) {
        (PtyMode::Handoff, Some(info)) => pty_handoff::prepare(file, info, DEFAULT_TIMING.request_timeout),
        _ => pty_handoff::clear(file),
    }
    if let Some(info) = info {
        terminate(file, &info, timing)?;
    }
    Ok(())
}

/// 50ms cadence bounded by `attempts`, for stop escalation
/// (`packages/client/src/effect/service.ts:166-168`).
fn wait_until_stopped(pid: u32, interval: Duration, attempts: u32) -> bool {
    for attempt in 0..=attempts {
        if !process::is_alive(pid) {
            return true;
        }
        if attempt < attempts {
            std::thread::sleep(interval);
        }
    }
    false
}

/// terminate() (packages/client/src/promise/service.ts:145-158).
fn terminate(file: &Path, info: &Info, timing: EnsureTiming) -> Result<(), String> {
    let Some(current) = read_info(file) else { return Ok(()) };
    if !same_info(&current, info) {
        return Ok(());
    }
    let signaled = process::terminate_graceful(info.pid);
    if !(signaled && wait_until_stopped(info.pid, timing.stop_poll_interval, timing.stop_poll_attempts))
        && process::is_alive(info.pid)
    {
        process::terminate_force(info.pid);
        let force_attempts = timing.stop_poll_attempts.min(FORCE_STOP_POLL_ATTEMPTS);
        if !wait_until_stopped(info.pid, timing.stop_poll_interval, force_attempts) {
            return Err(format!("Server process {} is still running", info.pid));
        }
    }
    if let Some(latest) = read_info(file)
        && same_info(&latest, info)
    {
        let _ = std::fs::remove_file(file);
    }
    Ok(())
}
