//! A session's background shells, as Desktop's running-work capsule lists them
//! (`activity-chips.tsx`, `requests/background.ts`): the server's running shells whose
//! `metadata.sessionID` is the session and that no running call of the session's current turn
//! holds, from `GET /api/shell` and the `shell.*` events. The list itself is the machine in
//! `activity.rs`; this runs its effects via [`SubagentJob`] requests on the host and timers on
//! the host clock.

mod bytes;
mod capsule;
mod ownership;
pub use ownership::job_running;
pub(crate) use ownership::retire;
pub mod follow;
pub mod tail;
pub mod view;
mod wake;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};

use opencode_kit::client::{JobEndpoint, Server};
use opencode_kit::model::{Assistant, JobInfo, JobKind, JobListScope, JobTracker, Message, Part, ToolStatus};
use rune::Tx;
use serde_json::Value;

use crate::activity::{self, Activity, Effect, EndInfo, EndStatus, Event, Kind, Timer, Work};
use crate::jobs;
use crate::shells::follow::Followers;
use crate::shells::tail::{Page, TailEffect, TailEvent};
use crate::shells::wake::WakeState;
use crate::{SubagentsHost, running_subagents};

/// A running shell the server lists (`ShellInfo`).
#[derive(Clone, Debug, PartialEq)]
pub struct Shell {
    pub id: String,
    pub session: String,
    /// The call in the transcript that started it (`metadata.callID`): for a script's shell, the
    /// script's `execute` call. Empty from a server that names none.
    pub call: String,
    pub command: String,
    /// When it started, epoch ms.
    pub started: i64,
    /// The location it runs in, which its reads name.
    pub directory: String,
}

/// A background server request scheduled by the host.
#[derive(Clone, Debug)]
pub enum SubagentJob {
    /// Run `request` against the live [`Server`] via [`execute_request`], then deliver the
    /// resulting [`SubagentReply`] via [`apply_reply`].
    ///
    /// When `sync_if_headless` is `true` and the host is headless (startup snapshot in [`list`]),
    /// the host executes `request` inline and applies the reply immediately so frame 1 already
    /// sees the listed shells.
    Server { request: SubagentRequest, sync_if_headless: bool },
}

/// Off-thread server work executed by [`execute_request`].
#[derive(Clone, Debug)]
pub enum SubagentRequest {
    ListShells { directory: String },
    ReadPanelOutput { id: String, directory: String, attempt: u64, cursor: u64 },
    ReadFollowOutput { id: String, directory: String, generation: u64, attempt: u64, cursor: u64 },
    LoadEnded { id: String, directory: String, attempt: u64 },
    Stop { attempt: u64, target: StopTarget },
    /// Running jobs on the server or in one session tree.
    ListJobs { attempt: u64, scope: JobListScope },
}

/// What a Stop ends.
#[derive(Clone, Debug)]
pub enum StopTarget {
    Shell { id: String, directory: String },
    /// A subagent stops with everything its tree still runs: tracked background jobs and
    /// best-effort subagent job IDs cancelled first, background shells in its subtree removed,
    /// then running sessions in its subtree interrupted deepest-first (`stop-tree.ts`,
    /// `packages/app/src/session/composer/region.tsx`'s `stop`).
    Subagent {
        /// Running sessions in the subagent's subtree to interrupt, deepest descendants first.
        sessions: Vec<String>,
        /// Tracked running jobs in the subagent's tree (`GET /api/experimental/job`).
        jobs: Vec<String>,
        /// Subagent session IDs not present in `jobs`, cancelled best-effort (older servers
        /// without `/api/experimental/job` return `Unsupported`, which is non-fatal).
        fallback_jobs: Vec<String>,
        /// Running background shells `(id, directory)` owned by sessions in the subtree.
        shells: Vec<(String, String)>,
    },
    /// A background job cancelled by its id: a Code Mode script, or an image or video generation.
    Job { job: String },
}

/// Outcome of `GET /api/experimental/job` for [`SubagentReply::Jobs`].
#[derive(Clone, Debug)]
pub enum JobListReply {
    Supported(Vec<JobInfo>),
    /// Server answered 404/405/501 (not `SessionNotFoundError`): older server without jobs.
    Unsupported,
    /// Transient transport error or missing session; does not mark the server unsupported.
    Failed,
}

/// Result of a [`SubagentRequest`], applied on the UI thread by [`apply_reply`].
#[derive(Clone, Debug)]
pub enum SubagentReply {
    Listed { directory: String, shells: Vec<Shell> },
    PanelOutput { id: String, attempt: u64, page: Result<Page, bool> },
    FollowOutput { id: String, generation: u64, attempt: u64, page: Result<Page, bool> },
    Ended { attempt: u64, info: Option<EndInfo> },
    Stopped { attempt: u64, ok: bool, reconcile: bool },
    Jobs { attempt: u64, result: JobListReply },
    None,
}

/// A timer the list's machine started, due on the host clock (ms).
#[derive(Clone, Debug)]
enum Due {
    Machine { attempt: u64, timer: Timer },
    TailWait { attempt: u64 },
    FollowWait { id: String, generation: u64, attempt: u64 },
}

#[derive(Default)]
pub struct Shells {
    running: Vec<Shell>,
    listed: HashSet<String>,
    pub activity: Activity,
    /// The timeline consoles' followers.
    pub follow: Followers,
    /// Per-server running background job trackers (keyed by [`SubagentsHost::server_scope`]).
    pub jobs: BTreeMap<String, JobTracker>,
    /// The work the machine last heard of, so a change is told to it once.
    work: Work,
    timers: Vec<(i64, Due)>,
    capsule_track: RefCell<capsule::CapsuleTrack>,
    followable: RefCell<FollowableCache>,
    work_stamp: RefCell<Option<CachedStamp<WorkStampVersions>>>,
    follow_stamp: RefCell<Option<CachedStamp<FollowStampVersions>>>,
    follow_synced: RefCell<Option<FollowSynced>>,
    timer_wake: Cell<WakeState>,
    clock_wake: Cell<WakeState>,
}

type WorkStampVersions = ((u64, u64, u64), bool, u64, u64, (u64, u64), Option<u64>);
type FollowStampVersions = ((u64, u64, u64), u64, u64, (u64, u64), (u64, u64), Option<u64>);
struct CachedStamp<V> { versions: V, scope: String, session: Option<String> }
struct FollowSynced { ver: u64, shown: Vec<(String, String, bool)> }

const FOLLOWABLE_KEPT: usize = 8;

struct FollowableEntry {
    host_id: (u64, u64, u64), scope: String, session: String, version: u64,
    first_id: Option<String>, len: usize, calls: Vec<(usize, usize)>, last_used: u64,
}

#[derive(Default)]
struct FollowableCache { tick: u64, entries: Vec<FollowableEntry> }

impl Shells {
    /// Currently tracked running shells across all locations.
    pub fn running(&self) -> &[Shell] { &self.running }
    /// Replaces the tracked running shells (useful for fixture or story setup).
    pub fn set_running(&mut self, shells: Vec<Shell>) { self.running = shells; }
    /// Appends one running shell (useful for fixture or story setup).
    pub fn push_running(&mut self, shell: Shell) {
        self.running.retain(|r| r.id != shell.id);
        self.running.push(shell);
    }
    /// Whether the capsule was already visible for `session` prior to the current commit.
    pub fn capsule_seen(&self, session: &str) -> bool { self.capsule_track.borrow().seen(session) }

    /// Whether the activity list or a shell's panel is currently open.
    pub fn is_open(&self) -> bool { self.activity.is_open() }
    /// True when no shell, activity-clock, or capsule-hold timer is due and every wake is synced.
    pub fn timers_quiet(&self, now_ms: i64, now_clock: f64) -> bool {
        let next_timer = self.timers.iter().map(|(at, _)| *at).min();
        self.capsule_track.borrow().is_quiet(now_clock)
            && wake::is_quiet(self.timer_wake.get(), self.clock_wake.get(), next_timer, self.is_open() && self.has_running_work(), now_ms, now_clock)
    }
    /// True when the active session's cached `Work` lists any running subagent, script, or shell.
    pub fn has_running_work(&self) -> bool {
        !self.work.shells.is_empty() || !self.work.jobs.is_empty() || !self.work.subagents.is_empty()
    }
}

/// The running shells of session `id` in the capsule, oldest first: those no running call of its
/// current turn holds (by shell id, or by command before the call names one). A foreground
/// running `execute` script also covers the running shells it started (`requests/background.ts`).
pub fn running_for<'a>(host: &'a dyn SubagentsHost, id: &str) -> Vec<&'a Shell> {
    if !host.shells().running.iter().any(|sh| sh.session == id) {
        return Vec::new();
    }
    let reply = host.transcript(id).and_then(|t| t.open_reply());
    let running = || {
        reply.into_iter().flat_map(|a| a.parts.iter()).filter_map(|p| match p {
            Part::Tool(t) if t.status == ToolStatus::Running => Some((&*t.id, t.name.as_str(), &t.payload)),
            _ => None,
        })
    };
    let held: Vec<(Option<&str>, &str)> = running()
        .filter(|(_, name, _)| *name == "shell")
        .map(|(_, _, pl)| (pl.summary().shell_id(), pl.summary().input.command().unwrap_or("")))
        .collect();
    let scripts: Vec<(&str, i64, Vec<&str>)> = running()
        .filter(|(_, name, _)| *name == "execute")
        .map(|(call, _, pl)| (call, pl.summary().ran().unwrap_or(0), jobs::script_shell_commands(pl)))
        .collect();
    // A shell whose call ended while it runs has a running job (`background.ts:196-199`,
    // anomalyco/opencode#66402): the script no longer holds it.
    let moved: HashSet<&str> = jobs::running(host)
        .filter(|j| j.session_id == id)
        .filter_map(|j| match &j.kind {
            JobKind::Shell { shell_id, .. } => Some(shell_id.as_str()),
            _ => None,
        })
        .collect();
    // A script's shell names its `execute` call. A server that names none is matched by the
    // calls the script lists (`background.ts:208-210`).
    let by_script = |sh: &Shell| {
        scripts.iter().any(|(call, started, commands)| {
            (!sh.call.is_empty() && sh.call == *call && !moved.contains(sh.id.as_str())) || (sh.started >= *started && commands.contains(&sh.command.as_str()))
        })
    };
    let mut out: Vec<&Shell> = host
        .shells()
        .running
        .iter()
        .filter(|sh| {
            sh.session == id
                && !held.iter().any(|(sid, cmd)| *sid == Some(sh.id.as_str()) || (!cmd.is_empty() && *cmd == sh.command))
                && !by_script(sh)
                && (moved.contains(sh.id.as_str()) || !ownership::orphan(host, sh))
        })
        .collect();
    out.sort_by(|a, b| (a.started, &a.id).cmp(&(b.started, &b.id)));
    out
}

/// What runs in the open session's background now, as the machine sees it.
pub fn work(host: &dyn SubagentsHost) -> Work {
    let Some(id) = host.active_session_id() else { return Work::default() };
    Work {
        enabled: host.background_activity_enabled(),
        subagents: running_subagents(host, id).into_iter().map(|r| r.session).collect(),
        jobs: jobs::scripts(host, id).into_iter().map(|s| s.id).chain(jobs::media(host, id).into_iter().map(|m| m.id)).collect(),
        shells: running_for(host, id).into_iter().map(|sh| sh.id.clone()).collect(),
    }
}

/// Tells the list's machine `event` and runs what it asks for.
pub fn dispatch(host: &mut dyn SubagentsHost, event: Event) {
    let work = work(host);
    dispatch_with_work(host, event, work);
}

fn dispatch_with_work(host: &mut dyn SubagentsHost, event: Event, work: Work) {
    let was_open = host.shells().activity.is_open();
    let effects = {
        let shells = host.shells_mut();
        shells.work = work.clone();
        let state = std::mem::take(&mut shells.activity);
        let (next, effects) = activity::step(state, event, &work);
        shells.activity = next;
        effects
    };
    for e in effects {
        run(host, e);
    }
    let open = host.shells().activity.is_open();
    // Closing the list from a detail panel (Panel::Shell/Panel::Script -> Panel::Closed)
    // drops any held count now, instead of leaving the next poll to start a fresh ghost hold.
    if was_open && !open {
        capsule::release(host);
    }
    if was_open != open {
        host.on_activity_open_changed(open);
    }
}

/// Opens or shuts the list. When the list ends closed (whether explicitly shut or refused because
/// live work already finished), drops any held count at once so no dead ghost capsule remains.
pub fn set_open(host: &mut dyn SubagentsHost, open: bool) {
    dispatch(host, Event::Toggled(open));
    if !host.shells().activity.is_open() {
        capsule::release(host);
    }
}

/// Reads the running shells of `directory`, once per location until the stream reconnects.
pub fn list(host: &mut dyn SubagentsHost, directory: &str) {
    if directory.is_empty() || !host.is_live() || host.shells().listed.contains(directory) {
        return;
    }
    host.shells_mut().listed.insert(directory.to_owned());
    host.spawn_shell_request(SubagentJob::Server {
        request: SubagentRequest::ListShells { directory: directory.to_owned() },
        sync_if_headless: true,
    });
}

/// After a reconnect every location is read again.
pub fn forget_lists(host: &mut dyn SubagentsHost) {
    if !host.shells().listed.is_empty() {
        host.shells_mut().listed.clear();
    }
}

/// `shell.created`, `shell.exited` and `shell.deleted`.
pub fn event(host: &mut dyn SubagentsHost, ty: &str, data: &Value) -> bool {
    match ty {
        "shell.created" => {
            let info = &data["info"];
            let session = info["metadata"]["sessionID"].as_str().unwrap_or("");
            // `event_line()` copies top-level `location` into `data["eventLocation"]`
            // (`crates/opencode-kit/src/client.rs`); fixtures may provide `data["location"]`.
            let directory = data["eventLocation"]["directory"]
                .as_str()
                .filter(|d| !d.is_empty())
                .or_else(|| data["location"]["directory"].as_str().filter(|d| !d.is_empty()))
                .map(str::to_owned)
                .or_else(|| host.session_info(session).map(|i| i.directory.clone()))
                .unwrap_or_default();
            let Some(sh) = parse(info, &directory).filter(|_| info["status"] == "running") else { return false };
            let running = &mut host.shells_mut().running;
            running.retain(|r| r.id != sh.id);
            running.push(sh);
            true
        }
        "shell.exited" | "shell.deleted" => {
            let Some(id) = data["id"].as_str() else { return false };
            retire(host, id)
        }
        _ => false,
    }
}

/// Whether `err` means the shell itself is gone (`ShellNotFoundError` on `GET /api/shell/:id/output`,
/// `packages/server/src/handlers/shell.ts`) rather than a retryable `LocationNotFoundError` or transport error.
fn is_shell_missing(err: &opencode_kit::wire_error::WireError) -> bool {
    matches!(
        &err.kind,
        opencode_kit::wire_error::WireKind::Status { status: 404, tag: Some(tag), .. }
            if tag == "ShellNotFoundError"
    )
}

/// Whether `err` means the session itself is already gone (`SessionNotFoundError`).
fn is_session_missing(err: &opencode_kit::wire_error::WireError) -> bool {
    matches!(
        &err.kind,
        opencode_kit::wire_error::WireKind::Status { status: 404, tag: Some(tag), .. }
            if tag == "SessionNotFoundError"
    )
}

/// Executes a [`SubagentRequest`] off the UI thread against the live [`Server`].
pub fn execute_request(srv: &Server, request: SubagentRequest) -> SubagentReply {
    match request {
        SubagentRequest::ListShells { directory } => {
            let path = format!("/api/shell?{}", location(&directory));
            match srv.get(&path) {
                Ok(v) => SubagentReply::Listed { shells: parse_list(&v, &directory), directory },
                Err(_) => SubagentReply::None,
            }
        }
        SubagentRequest::ReadPanelOutput { id, directory, attempt, cursor } => {
            let path = format!("/api/shell/{}/output?{}&cursor={cursor}", encode_component(&id), location(&directory));
            let page = srv.get(&path).map(|v| page_of(&v)).map_err(|e| is_shell_missing(&e));
            SubagentReply::PanelOutput { id, attempt, page }
        }
        SubagentRequest::ReadFollowOutput { id, directory, generation, attempt, cursor } => {
            let path = format!("/api/shell/{}/output?{}&cursor={cursor}", encode_component(&id), location(&directory));
            let page = srv.get(&path).map(|v| page_of(&v)).map_err(|e| is_shell_missing(&e));
            SubagentReply::FollowOutput { id, generation, attempt, page }
        }
        SubagentRequest::LoadEnded { id, directory, attempt } => {
            let path = format!("/api/shell/{}?{}", encode_component(&id), location(&directory));
            let info = srv.get(&path).ok().map(|v| {
                let d = v.get("data").unwrap_or(&v);
                // A shell still running when asked was removed by a Stop.
                let status = match d["status"].as_str() {
                    Some("exited") => EndStatus::Exited,
                    Some("timeout") => EndStatus::Timeout,
                    _ => EndStatus::Killed,
                };
                EndInfo { status, exit: d["exit"].as_i64(), completed: d["time"]["completed"].as_i64() }
            });
            SubagentReply::Ended { attempt, info }
        }
        SubagentRequest::Stop { attempt, target } => {
            let cancel = |job: &str| matches!(srv.cancel_job(job), Ok(JobEndpoint::Supported(())));
            let reconcile = matches!(target, StopTarget::Subagent { .. });
            let ok = match target {
                StopTarget::Shell { id, directory } => srv.write("DELETE", &format!("/api/shell/{}?{}", encode_component(&id), location(&directory)), None).is_ok(),
                StopTarget::Subagent { sessions, jobs, fallback_jobs, shells } => {
                    // Cancel background jobs before interrupting sessions so a finishing job
                    // cannot wake the subagent back up mid-stop (`session/stop-tree.ts`).
                    let mut ok = true;
                    for job in &jobs {
                        ok &= cancel(job);
                    }
                    for job in &fallback_jobs {
                        // A subagent's durable job ID is its child session ID (`subagent-job.ts`);
                        // older servers without `/api/experimental/job` return `Unsupported`.
                        ok &= srv.cancel_job(job).is_ok();
                    }
                    for (id, directory) in &shells {
                        let path = format!("/api/shell/{}?{}", encode_component(id), location(directory));
                        ok &= match srv.write("DELETE", &path, None) {
                            Ok(_) => true,
                            Err(e) if is_shell_missing(&e) => true,
                            Err(_) => false,
                        };
                    }
                    for session in &sessions {
                        ok &= match srv.interrupt(session) {
                            Ok(_) => true,
                            Err(e) if is_session_missing(&e) => true,
                            Err(_) => false,
                        };
                    }
                    ok
                }
                StopTarget::Job { job } => cancel(&job),
            };
            SubagentReply::Stopped { attempt, ok, reconcile }
        }
        SubagentRequest::ListJobs { attempt, scope } => {
            let result = match srv.list_jobs(&scope.query()) {
                Ok(JobEndpoint::Supported(jobs)) => JobListReply::Supported(jobs),
                Ok(JobEndpoint::Unsupported) => JobListReply::Unsupported,
                Err(_) => JobListReply::Failed,
            };
            SubagentReply::Jobs { attempt, result }
        }
    }
}

/// Applies a completed [`SubagentReply`] back onto `host` on the UI thread.
pub fn apply_reply(host: &mut dyn SubagentsHost, reply: SubagentReply) {
    let now = host.now_ms();
    match reply {
        SubagentReply::Listed { directory, shells } => replace(host.shells_mut(), &directory, shells),
        SubagentReply::PanelOutput { id, attempt, page } => {
            if host.shells().activity.shown().is_some_and(|(sh, ..)| sh.id == id) {
                let e = match page {
                    Ok(page) => TailEvent::Read { attempt, page },
                    Err(true) => TailEvent::ReadMissing { attempt },
                    Err(false) => TailEvent::ReadFailed { attempt },
                };
                dispatch(host, Event::Tail(e));
            }
        }
        SubagentReply::Ended { attempt, info } => dispatch(host, Event::EndedSettled { attempt, info, now }),
        SubagentReply::FollowOutput { id, generation, attempt, page } => {
            let effects = host.shells_mut().follow.landed(&id, generation, attempt, page);
            run_follow(host, effects);
        }
        SubagentReply::Stopped { attempt, ok, reconcile } => {
            if ok {
                capsule::stop_settled(host);
            }
            if !ok {
                host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), String::new());
            }
            dispatch(host, Event::StopSettled { attempt, stopped: ok, now });
            if reconcile {
                host.reconcile_subagent_stop();
            }
        }
        SubagentReply::Jobs { attempt, result } => jobs::listed(host, attempt, result),
        SubagentReply::None => {}
    }
}

/// Returns `true` iff the displayed capsule counts changed on the **same** active session since
/// the last report, letting the host opt live count changes into `tx.animated()` without ever
/// overriding `Commit::Settle` on session switches.
pub fn sync_capsule(host: &dyn SubagentsHost, active_session: Option<&str>) -> bool {
    let active = active_session.map(|id| (id, crate::counts(host, id)));
    host.shells().capsule_track.borrow_mut().sync(host.server_scope(), active)
}

fn work_stamp_parts(host: &dyn SubagentsHost) -> Option<WorkStampVersions> {
    let (sv, rv, iv) = (host.shells_version()?, host.running_sessions_version()?, host.session_infos_version()?);
    let (active, sh) = (host.active_session_id(), host.shells());
    let has_bg = sh.has_running_work() || active.is_some_and(|s| {
        sh.running.iter().any(|r| r.session == s) || jobs::owned_by(host, s).next().is_some()
    });
    let tv = match (has_bg, active) { (true, Some(s)) => Some(host.transcript_tools_version(s)?), _ => None };
    Some((host.host_cache_id(), host.background_activity_enabled(), sv, rv, iv, tv))
}

fn follow_stamp_parts(host: &dyn SubagentsHost) -> Option<FollowStampVersions> {
    let (sv, iv, ov) = (host.shells_version()?, host.session_infos_version()?, host.shell_console_open_version()?);
    let tv = match host.active_session_id() { Some(s) => Some(host.transcript_tools_version(s)?), None => None };
    Some((host.host_cache_id(), sv, host.running_sessions_version()?, iv, ov, tv))
}

fn stamp_matches<V: PartialEq>(host: &dyn SubagentsHost, slot: fn(&Shells) -> &RefCell<Option<CachedStamp<V>>>, versions: Option<V>) -> bool {
    let Some(versions) = versions else { return false };
    slot(host.shells()).borrow().as_ref().is_some_and(|s| {
        s.versions == versions && s.scope == host.server_scope() && s.session.as_deref() == host.active_session_id()
    })
}

fn store_stamp<V>(host: &dyn SubagentsHost, slot: fn(&Shells) -> &RefCell<Option<CachedStamp<V>>>, versions: Option<V>) {
    let Some(versions) = versions else { return };
    let (scope, active) = (host.server_scope(), host.active_session_id());
    let mut guard = slot(host.shells()).borrow_mut();
    if let Some(s) = guard.as_mut() {
        s.versions = versions;
        if s.scope != scope { s.scope.clear(); s.scope.push_str(scope); }
        if s.session.as_deref() != active { s.session = active.map(str::to_owned); }
    } else {
        *guard = Some(CachedStamp { versions, scope: scope.to_owned(), session: active.map(str::to_owned) });
    }
}

/// Fires due timers, tells the machine when the work changed, syncs timeline console followers,
/// and ticks the run times each second while the list shows them.
pub fn poll(host: &mut dyn SubagentsHost, tx: &mut Tx) -> bool {
    let was_open = host.shells().activity.is_open();
    let (mut changed, mut activity_changed) = (false, false);
    let now = host.now_ms();
    // Every poll comes here: the shells are written only when a timer is due, the work changed,
    // a followed shell shows or one stops showing, or the clock passes a second.
    if host.shells().timers.iter().any(|(at, _)| *at <= now) {
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut host.shells_mut().timers).into_iter().partition(|(at, _)| *at <= now);
        host.shells_mut().timers = later;
        for (_, d) in due {
            let ev = match d {
                Due::Machine { attempt, timer: Timer::Stopping } => Some(Event::StopTimedOut { attempt }),
                Due::Machine { attempt, timer: Timer::Ending } => Some(Event::EndedTimedOut { attempt, now }),
                Due::TailWait { attempt } => Some(Event::Tail(TailEvent::WaitElapsed { attempt })),
                Due::FollowWait { id, generation, attempt } => {
                    let effects = host.shells_mut().follow.elapsed(&id, generation, attempt);
                    run_follow(host, effects);
                    None
                }
            };
            if let Some(ev) = ev {
                let prev = host.shells().activity.clone();
                dispatch(host, ev);
                activity_changed |= host.shells().activity != prev;
            }
        }
    }
    let work_v = work_stamp_parts(host);
    if !stamp_matches(host, |s| &s.work_stamp, work_v) {
        let current_work = work(host);
        if current_work != host.shells().work {
            let prev = host.shells().activity.clone();
            dispatch_with_work(host, Event::WorkSynced { now }, current_work);
            activity_changed |= host.shells().activity != prev;
        }
        let work_v = work_stamp_parts(host);
        store_stamp(host, |s| &s.work_stamp, work_v);
    }
    let follow_v = follow_stamp_parts(host);
    if !stamp_matches(host, |s| &s.follow_stamp, follow_v) {
        let shown = followed(host);
        if !shown.is_empty() || host.shells().follow.shows_any() {
            let same_follow = host.shells_version().is_some_and(|sv| {
                host.shells().follow_synced.borrow().as_ref().is_some_and(|f| f.ver == sv && f.shown == shown)
            });
            if !same_follow {
                let effects = host.shells_mut().follow.sync(&shown);
                run_follow(host, effects);
                let next = if shown.is_empty() { None } else { host.shells_version().map(|ver| FollowSynced { ver, shown }) };
                *host.shells().follow_synced.borrow_mut() = next;
            }
        } else {
            let mut synced = host.shells().follow_synced.borrow_mut();
            if synced.is_some() { *synced = None; }
        }
        let follow_v = follow_stamp_parts(host);
        store_stamp(host, |s| &s.follow_stamp, follow_v);
    }
    // Settle the capsule's counts after the work and the panel moved: treat a list that
    // `WorkSynced` just auto-closed on the final item finishing as open for this poll so no ghost
    // hold lingers under it, and schedule any hold wake directly on `host.clock()`.
    let (live, panel_open) = {
        let sh = host.shells();
        let w = &sh.work;
        let live = if w.enabled {
            (w.subagents.len(), w.jobs.len() + usize::from(activity::held_script(&sh.activity, w)), w.shells.len() + usize::from(activity::held(&sh.activity, w)))
        } else {
            (0, 0, 0)
        };
        (live, was_open || sh.activity.is_open())
    };
    changed |= capsule::steady(host, live, panel_open, tx);
    changed |= wake::sync_poll_wakes(host, now, tx);
    changed || activity_changed
}

fn assistant_step(m: &Message) -> Option<&Assistant> {
    match m { Message::Assistant(a) => Some(a), Message::Note { step, .. } => Some(step), _ => None }
}

/// The open shell consoles of the open session that read their shell, each
/// `(shell, directory, running)` (`tools::shell_follow`).
fn followed(host: &dyn SubagentsHost) -> Vec<(String, String, bool)> {
    let Some(id) = host.active_session_id() else { return Vec::new() };
    let Some(t) = host.transcript(id) else { return Vec::new() };
    let directory = host.session_info(id).map_or("", |i| i.directory.as_str());
    let scan_into = |from: usize, out: &mut Vec<(usize, usize)>| {
        for (mi, m) in t.messages.iter().enumerate().skip(from) {
            let Some(a) = assistant_step(m) else { continue };
            for (pi, p) in a.parts.iter().enumerate() {
                if let Part::Tool(t) = p && t.name == "shell" {
                    let call = session_view::tools::Call::from_payload(&t.id, &t.name, &t.status, &t.payload);
                    if session_view::tools::shell_follow(&call, |_| false).is_some() { out.push((mi, pi)); }
                }
            }
        }
    };
    let resolve = |calls: &[(usize, usize)]| -> Vec<(String, String, bool)> {
        if calls.is_empty() { return Vec::new(); }
        calls.iter().filter_map(|&(mi, pi)| match assistant_step(t.messages.get(mi)?)?.parts.get(pi)? {
            Part::Tool(tool) => {
                let call = session_view::tools::Call::from_payload(&tool.id, &tool.name, &tool.status, &tool.payload);
                let note = matches!(t.messages[mi], Message::Note { .. });
                let (shell, live) = session_view::tools::shell_follow(&call, |sh| ownership::activity(host, id, &call, sh, note).live())?;
                host.is_shell_console_open(&call).then(|| (shell.to_owned(), directory.to_owned(), live))
            }
            _ => None,
        }).collect()
    };
    let Some(version) = host.transcript_version(id) else {
        let mut calls = Vec::new();
        scan_into(0, &mut calls);
        return resolve(&calls);
    };
    let (host_id, scope, first_id) = (host.host_cache_id(), host.server_scope(), t.messages.first().map(Message::id));
    let mut cache = host.shells().followable.borrow_mut();
    cache.tick = cache.tick.wrapping_add(1);
    let tick = cache.tick;
    if let Some(entry) = cache.entries.iter_mut().find(|e| e.host_id == host_id && e.scope == scope && e.session == id) {
        entry.last_used = tick;
        if !(entry.version == version && entry.len == t.messages.len() && entry.first_id.as_deref() == first_id) {
            match host.transcript_changed_from(id, entry.version) {
                Some(usize::MAX) if entry.len == t.messages.len() && entry.first_id.as_deref() == first_id => entry.version = version,
                Some(from) if from <= t.messages.len() && (from == 0 || entry.first_id.as_deref() == first_id) => {
                    entry.calls.retain(|(mi, _)| *mi < from);
                    scan_into(from, &mut entry.calls);
                    (entry.version, entry.len) = (version, t.messages.len());
                    if entry.first_id.as_deref() != first_id { entry.first_id = first_id.map(str::to_owned); }
                }
                _ => {
                    entry.calls.clear();
                    scan_into(0, &mut entry.calls);
                    (entry.version, entry.len) = (version, t.messages.len());
                    if entry.first_id.as_deref() != first_id { entry.first_id = first_id.map(str::to_owned); }
                }
            }
        }
        return resolve(&entry.calls);
    }
    if cache.entries.len() >= FOLLOWABLE_KEPT
        && let Some(idx) = cache.entries.iter().enumerate().min_by_key(|(_, v)| v.last_used).map(|(i, _)| i)
    {
        cache.entries.swap_remove(idx);
    }
    let mut calls = Vec::new();
    scan_into(0, &mut calls);
    cache.entries.push(FollowableEntry {
        host_id, scope: scope.to_owned(), session: id.to_owned(), version,
        first_id: first_id.map(str::to_owned), len: t.messages.len(), calls, last_used: tick,
    });
    resolve(cache.entries.last().map_or(&[][..], |e| e.calls.as_slice()))
}

/// Runs the reads and waits of the timeline consoles' followers.
fn run_follow(host: &mut dyn SubagentsHost, effects: Vec<follow::Effect>) {
    let now = host.now_ms();
    for e in effects {
        match e.effect {
            TailEffect::Wait { attempt, ms } => host.shells_mut().timers.push((now + ms, Due::FollowWait { id: e.id, generation: e.generation, attempt })),
            TailEffect::Read { attempt, cursor } => {
                host.shells_mut().timers.retain(|(_, d)| !matches!(d, Due::FollowWait { id, .. } if *id == e.id));
                send_request(
                    host,
                    SubagentRequest::ReadFollowOutput { id: e.id, directory: e.directory, generation: e.generation, attempt, cursor },
                );
            }
        }
    }
}

fn run(host: &mut dyn SubagentsHost, effect: Effect) {
    let now = host.now_ms();
    match effect {
        Effect::TimerStart { attempt, timer } => {
            let ms = if timer == Timer::Stopping { activity::STOP_TIMEOUT_MS } else { activity::END_TIMEOUT_MS };
            host.shells_mut().timers.push((now + ms, Due::Machine { attempt, timer }));
        }
        Effect::TimerCancel(None) => host.shells_mut().timers.retain(|(_, d)| !matches!(d, Due::Machine { .. })),
        Effect::TimerCancel(Some(a)) => host.shells_mut().timers.retain(|(_, d)| !matches!(d, Due::Machine { attempt, .. } if *attempt == a)),
        Effect::Tail(TailEffect::Wait { attempt, ms }) => host.shells_mut().timers.push((now + ms, Due::TailWait { attempt })),
        Effect::Tail(TailEffect::Read { attempt, cursor }) => {
            let Some((id, directory)) = host.shells().activity.shown().map(|(sh, ..)| (sh.id.clone(), sh.directory.clone())) else { return };
            send_request(host, SubagentRequest::ReadPanelOutput { id, directory, attempt, cursor });
        }
        Effect::LoadEnded { attempt, id } => {
            let directory = host.shells().activity.shown().map(|(sh, ..)| sh.directory.clone()).unwrap_or_default();
            send_request(host, SubagentRequest::LoadEnded { id, directory, attempt });
        }
        Effect::RunStop { attempt, key, kind } => {
            let target = match kind {
                Kind::Shell => {
                    let directory = host.shells().running.iter().find(|r| r.id == key).map(|r| r.directory.clone()).unwrap_or_default();
                    StopTarget::Shell { id: key, directory }
                }
                Kind::Subagent => subagent_stop_target(host, key),
                Kind::Script | Kind::Image | Kind::Video => StopTarget::Job { job: key },
            };
            send_request(host, SubagentRequest::Stop { attempt, target });
        }
    }
}

/// Builds the full subtree stop target for subagent `key`: every tracked background job in
/// its tree, best-effort subagent job IDs not yet in `JobTracker`, background shells owned by
/// sessions in its subtree, and running sessions in its subtree ordered deepest-first so
/// children stop before their parent.
fn subagent_stop_target(host: &dyn SubagentsHost, key: String) -> StopTarget {
    let jobs: Vec<String> = jobs::owned_by(host, &key).map(|j| j.id.clone()).collect();
    let mut descendants: Vec<(usize, String)> = host
        .running_sessions()
        .iter()
        .filter_map(|sid| {
            let depth = crate::ancestors(host, sid).take(32).position(|a| a == key)?;
            Some((depth, sid.clone()))
        })
        .collect();
    descendants.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut sessions: Vec<String> = descendants.into_iter().map(|(_, sid)| sid).collect();
    if sessions.is_empty() && jobs.is_empty() {
        sessions.push(key.clone());
    }
    let mut fallback_jobs: Vec<String> = Vec::new();
    for sid in sessions.iter().chain(std::iter::once(&key)) {
        if !jobs.iter().any(|j| j == sid) && !fallback_jobs.iter().any(|j| j == sid) {
            fallback_jobs.push(sid.clone());
        }
    }
    let shells: Vec<(String, String)> = host
        .shells()
        .running
        .iter()
        .filter(|sh| crate::descends(host, &sh.session, &key))
        .map(|sh| (sh.id.clone(), sh.directory.clone()))
        .collect();
    StopTarget::Subagent { sessions, jobs, fallback_jobs, shells }
}

fn send_request(host: &mut dyn SubagentsHost, request: SubagentRequest) {
    if !host.is_live() {
        return;
    }
    host.spawn_shell_request(SubagentJob::Server { request, sync_if_headless: false });
}

fn location(directory: &str) -> String { format!("location%5Bdirectory%5D={}", encode_component(directory)) }

/// Percent-encodes a URL path segment or query parameter value.
fn encode_component(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn page_of(v: &Value) -> Page {
    let d = v.get("data").unwrap_or(v);
    Page { output: d["output"].as_str().unwrap_or("").to_owned(), cursor: d["cursor"].as_u64().unwrap_or(0), size: d["size"].as_u64().unwrap_or(0) }
}

fn replace(shells: &mut Shells, directory: &str, list: Vec<Shell>) {
    shells.running.retain(|r| r.directory != directory);
    shells.running.extend(list);
}

fn parse_list(v: &Value, directory: &str) -> Vec<Shell> {
    let dir = v["location"]["directory"].as_str().unwrap_or(directory);
    v["data"].as_array().into_iter().flatten().filter(|i| i["status"] == "running").filter_map(|i| parse(i, dir)).collect()
}

fn parse(info: &Value, directory: &str) -> Option<Shell> {
    Some(Shell {
        id: info["id"].as_str()?.to_owned(),
        session: info["metadata"]["sessionID"].as_str().unwrap_or("").to_owned(),
        call: info["metadata"]["callID"].as_str().unwrap_or("").to_owned(),
        command: info["command"].as_str().unwrap_or("").to_owned(),
        started: info["time"]["started"].as_i64().unwrap_or(0),
        directory: directory.to_owned(),
    })
}
