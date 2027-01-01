//! A session's background shells, as Desktop's running-work capsule lists them
//! (`activity-chips.tsx`, `requests/background.ts`): the server's running shells whose
//! `metadata.sessionID` is the session and that no running call of the session's current turn
//! holds, from `GET /api/shell` and the `shell.*` events. The list itself is the machine in
//! `activity.rs`; this runs its effects via [`SubagentJob`] requests on the host and timers on
//! the host clock.

mod bytes;
mod capsule;
pub use capsule::PollChange;
mod core_ops;
mod ownership;
pub use ownership::job_running;
pub(crate) use ownership::retire;
pub mod follow;
#[cfg(not(target_arch = "wasm32"))]
pub mod tail;
#[cfg(not(target_arch = "wasm32"))]
pub mod view;
#[cfg(target_arch = "wasm32")]
pub mod split_bridge;
#[cfg(target_arch = "wasm32")]
#[path = "tail.rs"]
mod tail_impl;
#[cfg(target_arch = "wasm32")]
pub use split_bridge::tail;
#[cfg(target_arch = "wasm32")]
#[path = "view.rs"]
mod view_impl;
#[cfg(target_arch = "wasm32")]
pub use split_bridge::{apply_reply, dispatch, list, poll, set_open, sync_capsule, view, work};
mod wake;
mod wire;
pub use wire::{JobListReply, StopTarget, SubagentJob, SubagentReply, SubagentRequest, execute_request, execute_shell_request};

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};

use opencode_kit::model::{Assistant, JobKind, JobTracker, Message, Part, ToolStatus};
use rune::Tx;
use serde_json::Value;

use crate::activity::{self, Activity, Effect, Event, Kind, Timer, Work};
use crate::jobs;
use crate::shells::follow::Followers;
use crate::shells::tail::{TailEffect, TailEvent};
use crate::shells::wake::WakeState;
use crate::{SubagentsHost, cache::running_subagents_rc};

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

/// A timer the list's machine started, due on the host clock (ms).
#[derive(Clone, Debug)]
pub(super) enum Due {
    Machine { attempt: u64, timer: Timer },
    TailWait { scope: String, panel_attempt: u64, attempt: u64 },
    FollowWait { scope: String, id: String, generation: u64, attempt: u64 },
}

#[derive(Default)]
pub struct Shells {
    running: Vec<Shell>,
    /// Server scopes aligned 1:1 with `running` (empty string for fixture shells).
    running_scopes: Vec<String>,
    listed: HashSet<(String, String)>,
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

type WorkStampVersions = ((u64, u64, u64), bool, bool, u64, u64, (u64, u64), Option<u64>);
type FollowStampVersions = ((u64, u64, u64), bool, u64, u64, (u64, u64), (u64, u64), Option<u64>);
struct CachedStamp<V> { versions: V, scope: String, session: Option<String> }
struct FollowSynced { ver: u64, scope: String, shown: Vec<(String, String, bool)> }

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
    /// Iterates over tracked running shells whose server scope matches `scope`.
    pub fn running_in<'a>(&'a self, scope: &str, same: impl Fn(&str, &str) -> bool) -> impl Iterator<Item = &'a Shell> {
        self.running_scoped().filter_map(move |(s, sh)| same(s, scope).then_some(sh))
    }
    /// Iterates over `(scope, shell)` pairs for all tracked running shells.
    pub(super) fn running_scoped(&self) -> impl Iterator<Item = (&str, &Shell)> {
        self.running_scopes.iter().map(String::as_str).zip(self.running.iter())
    }
    fn push_running_scoped(&mut self, scope: String, shell: Shell) {
        debug_assert_eq!(self.running.len(), self.running_scopes.len());
        self.running.push(shell);
        self.running_scopes.push(scope);
    }
    /// Replaces the tracked running shells (useful for fixture or story setup).
    pub fn set_running(&mut self, shells: Vec<Shell>) {
        self.running_scopes = vec![String::new(); shells.len()];
        self.running = shells;
    }
    /// Appends one running shell (useful for fixture or story setup).
    pub fn push_running(&mut self, shell: Shell) {
        retain_scoped_vecs(&mut self.running, &mut self.running_scopes, |s, r| !(s.is_empty() && r.id == shell.id));
        self.push_running_scoped(String::new(), shell);
    }
    /// Whether the capsule was already visible for `session` prior to the current commit.
    pub fn capsule_seen(&self, session: &str) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            split_bridge::capsule_seen(self, session)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.capsule_seen_impl(session)
        }
    }
    fn capsule_seen_impl(&self, session: &str) -> bool {
        self.capsule_track.borrow().seen(session)
    }
    /// Whether the activity list or a shell's panel is currently open.
    pub fn is_open(&self) -> bool { self.activity.is_open() }
    /// True when no shell, activity-clock, or capsule-hold timer is due and every wake is synced.
    pub fn timers_quiet(&self, now_ms: i64, now_clock: f64) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            split_bridge::timers_quiet(self, now_ms, now_clock)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.timers_quiet_impl(now_ms, now_clock)
        }
    }
    fn timers_quiet_impl(&self, now_ms: i64, now_clock: f64) -> bool {
        let next = self.timers.iter().map(|(at, _)| *at).min();
        self.capsule_track.borrow().is_quiet(now_clock)
            && wake::is_quiet(self.timer_wake.get(), self.clock_wake.get(), next, self.is_open() && self.has_running_work(), now_ms, now_clock)
    }
    /// True when the active session's cached `Work` lists any running subagent, script, or shell.
    pub fn has_running_work(&self) -> bool {
        !self.work.shells.is_empty() || !self.work.jobs.is_empty() || !self.work.subagents.is_empty()
    }
}

fn retain_scoped_vecs(running: &mut Vec<Shell>, scopes: &mut Vec<String>, mut keep: impl FnMut(&str, &Shell) -> bool) -> bool {
    debug_assert_eq!(running.len(), scopes.len());
    let before = running.len();
    let mut write = 0;
    for read in 0..before {
        if keep(&scopes[read], &running[read]) {
            if write != read {
                running.swap(write, read);
                scopes.swap(write, read);
            }
            write += 1;
        }
    }
    running.truncate(write);
    scopes.truncate(write);
    write != before
}

fn replace_scoped_vecs(
    running: &mut Vec<Shell>,
    scopes: &mut Vec<String>,
    scope: &str,
    directory: &str,
    list: Vec<Shell>,
    same_scope: impl Fn(&str, &str) -> bool,
) {
    retain_scoped_vecs(running, scopes, |s, r| !(same_scope(s, scope) && r.directory == directory));
    for sh in list {
        running.push(sh);
        scopes.push(scope.to_owned());
    }
}

fn with_running_vecs<R>(
    host: &mut dyn SubagentsHost,
    f: impl FnOnce(&dyn SubagentsHost, &mut Vec<Shell>, &mut Vec<String>) -> R,
) -> R {
    let (mut running, mut scopes) = {
        let shells = host.shells_mut();
        (std::mem::take(&mut shells.running), std::mem::take(&mut shells.running_scopes))
    };
    let out = f(host, &mut running, &mut scopes);
    let shells = host.shells_mut();
    shells.running = running;
    shells.running_scopes = scopes;
    out
}

pub(super) fn retain_running_with(
    host: &mut dyn SubagentsHost,
    mut keep: impl FnMut(&dyn SubagentsHost, &str, &Shell) -> bool,
) -> bool {
    with_running_vecs(host, |h, running, scopes| {
        retain_scoped_vecs(running, scopes, |s, sh| keep(h, s, sh))
    })
}

/// The running shells of session `id` in the capsule, oldest first: those no running call of its
/// current turn holds (by shell id, or by command before the call names one). A foreground
/// running `execute` script also covers the running shells it started (`requests/background.ts`).
pub fn running_for<'a>(host: &'a dyn SubagentsHost, id: &str) -> Vec<&'a Shell> {
    let scope = host.server_scope();
    if !host.shells().running_scoped().any(|(s, sh)| sh.session == id && host.same_server_scope(s, scope)) { return Vec::new(); }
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
    let moved: HashSet<&str> = jobs::running(host).filter(|j| j.session_id == id).filter_map(|j| match &j.kind { JobKind::Shell { shell_id, .. } => Some(shell_id.as_str()), _ => None }).collect();
    // A script's shell names its `execute` call. A server that names none is matched by the
    // calls the script lists (`background.ts:208-210`).
    let by_script = |sh: &Shell| {
        scripts.iter().any(|(call, started, commands)| {
            (!sh.call.is_empty() && sh.call == *call && !moved.contains(sh.id.as_str())) || (sh.started >= *started && commands.contains(&sh.command.as_str()))
        })
    };
    let mut out: Vec<&Shell> = host.shells().running_scoped().filter(|&(s, sh)| sh.session == id && host.same_server_scope(s, scope) && !held.iter().any(|(sid, cmd)| *sid == Some(sh.id.as_str()) || (!cmd.is_empty() && *cmd == sh.command)) && !by_script(sh) && (moved.contains(sh.id.as_str()) || !ownership::orphan(host, sh))).map(|(_, sh)| sh).collect();
    out.sort_by(|a, b| (a.started, &a.id).cmp(&(b.started, &b.id)));
    out
}

/// What runs in the open session's background now, as the machine sees it.
#[cfg(not(target_arch = "wasm32"))]
pub fn work(host: &dyn SubagentsHost) -> Work {
    work_core(host)
}
fn work_core(host: &dyn SubagentsHost) -> Work {
    if !host.active_route_matches_server() { return Work::default(); }
    let Some(id) = host.active_session_id() else { return Work::default() };
    Work {
        enabled: host.background_activity_enabled(),
        subagents: running_subagents_rc(host, id).iter().map(|r| r.session.clone()).collect(),
        jobs: jobs::scripts(host, id).into_iter().map(|s| s.id).chain(jobs::media(host, id).into_iter().map(|m| m.id)).collect(),
        shells: running_for(host, id).into_iter().map(|sh| sh.id.clone()).collect(),
    }
}

/// Tells the list's machine `event` and runs what it asks for.
#[cfg(not(target_arch = "wasm32"))]
pub fn dispatch(host: &mut dyn SubagentsHost, event: Event) {
    dispatch_impl(host, event);
}
fn dispatch_impl(host: &mut dyn SubagentsHost, event: Event) {
    let work = core_ops::work(host);
    dispatch_with_work(host, event, work);
}

fn dispatch_with_work(host: &mut dyn SubagentsHost, event: Event, work: Work) {
    let was_open = host.shells().activity.is_open();
    let scope = host.server_scope().to_owned();
    let state = std::mem::take(&mut host.shells_mut().activity);
    let (next, effects) = activity::step(state, event, &work, &scope, |a, b| host.same_server_scope(a, b));
    { let shells = host.shells_mut(); shells.work = work; shells.activity = next; }
    for e in effects { run(host, e); }
    let open = host.shells().activity.is_open();
    // Closing from a detail panel drops any held count now instead of starting a fresh ghost hold.
    if was_open && !open { capsule::release(host); }
    if was_open != open { host.on_activity_open_changed(open); }
}

/// Opens or shuts the list. When the list ends closed (whether explicitly shut or refused because
/// live work already finished), drops any held count at once so no dead ghost capsule remains.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_open(host: &mut dyn SubagentsHost, open: bool) {
    set_open_impl(host, open);
}
fn set_open_impl(host: &mut dyn SubagentsHost, open: bool) {
    dispatch_impl(host, Event::Toggled(open));
    if !host.shells().activity.is_open() {
        capsule::release(host);
    }
}

/// Reads the running shells of `directory`, once per location until the stream reconnects.
#[cfg(not(target_arch = "wasm32"))]
pub fn list(host: &mut dyn SubagentsHost, directory: &str) {
    list_impl(host, directory);
}
fn list_impl(host: &mut dyn SubagentsHost, directory: &str) {
    if directory.is_empty() || !host.is_live() { return; }
    let scope = host.server_scope().to_owned();
    if host.shells().listed.iter().any(|(s, d)| d == directory && host.same_server_scope(s, &scope)) { return; }
    host.shells_mut().listed.insert((scope.clone(), directory.to_owned()));
    host.spawn_shell_request(SubagentJob::Server {
        request: SubagentRequest::ListShells { scope, directory: directory.to_owned() },
        sync_if_headless: true,
    });
}

/// After a reconnect every location on the active server is read again.
pub fn forget_lists(host: &mut dyn SubagentsHost) {
    let scope = host.server_scope().to_owned();
    if host.shells().listed.iter().any(|(s, _)| host.same_server_scope(s, &scope)) {
        let mut listed = std::mem::take(&mut host.shells_mut().listed);
        listed.retain(|(s, _)| !host.same_server_scope(s, &scope));
        host.shells_mut().listed = listed;
    }
    #[cfg(target_arch = "wasm32")]
    split_bridge::on_forget_lists(host, &scope);
}

/// `shell.created`, `shell.exited` and `shell.deleted`.
pub fn event(host: &mut dyn SubagentsHost, ty: &str, data: &Value) -> bool {
    match ty {
        "shell.created" => {
            let info = &data["info"];
            if info["status"] != "running" {
                return false;
            }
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
            let Some(sh) = wire::parse(info, &directory) else { return false };
            let scope = host.server_scope().to_owned();
            retain_running_with(host, |h, s, r| !(r.id == sh.id && h.same_server_scope(s, &scope)));
            host.shells_mut().push_running_scoped(scope, sh);
            true
        }
        "shell.exited" | "shell.deleted" => {
            let Some(id) = data["id"].as_str() else { return false };
            retire(host, id)
        }
        _ => false,
    }
}

/// Applies a completed [`SubagentReply`] back onto `host` on the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_reply(host: &mut dyn SubagentsHost, reply: SubagentReply) {
    match reply {
        SubagentReply::Jobs { attempt, result } => jobs::listed(host, attempt, result),
        SubagentReply::None => {}
        other => apply_reply_non_jobs(host, other),
    }
}
fn apply_reply_non_jobs(host: &mut dyn SubagentsHost, reply: SubagentReply) {
    let now = host.now_ms();
    match reply {
        SubagentReply::Listed { scope, directory, shells } => core_ops::replace(host, &scope, &directory, shells),
        SubagentReply::PanelOutput { scope, panel_attempt, id, attempt, page } => {
            let matches = host.same_server_scope(&scope, host.server_scope())
                && host.shells().activity.panel_attempt == panel_attempt
                && host.same_server_scope(&host.shells().activity.panel_scope, &scope)
                && host.shells().activity.shown().is_some_and(|(sh, ..)| sh.id == id);
            if matches {
                let event = match page {
                    Ok(page) => TailEvent::Read { attempt, page },
                    Err(true) => TailEvent::ReadMissing { attempt },
                    Err(false) => TailEvent::ReadFailed { attempt },
                };
                dispatch_impl(host, Event::Tail { scope, panel_attempt, event });
            }
        }
        SubagentReply::Ended { scope, attempt, info } => {
            if host.shells().activity.shown().is_some() && host.same_server_scope(&host.shells().activity.panel_scope, &scope) {
                dispatch_impl(host, Event::EndedSettled { scope, attempt, info, now });
            }
        }
        SubagentReply::FollowOutput { scope, id, generation, attempt, page } => {
            if !host.shells().follow.shows_any() || !host.same_server_scope(&scope, host.server_scope()) { return; }
            let effects = host.shells_mut().follow.landed(&scope, &id, generation, attempt, page);
            run_follow(host, effects);
        }
        SubagentReply::Stopped { scope, attempt, ok, reconcile } => {
            let same_server = host.same_server_scope(&scope, host.server_scope());
            let matches_stop = match host.shells().activity.stopping_entries.get(&attempt) {
                Some((s, _)) => if !host.same_server_scope(s, &scope) { return; } else { true },
                None => false,
            };
            // After `StopTimedOut` evicts an attempt, allow a late reply on the active server to
            // toast failures and reconcile subagents while dropping cross-server replies.
            if !matches_stop && !same_server { return; }
            if same_server && host.active_route_matches_server() && ok { capsule::stop_settled(host); }
            if same_server && !ok { host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), String::new()); }
            if matches_stop { dispatch_impl(host, Event::StopSettled { scope, attempt, stopped: ok, now }); }
            if same_server && reconcile { host.reconcile_subagent_stop(); }
        }
        SubagentReply::Jobs { .. } | SubagentReply::None => {}
    }
}

/// Returns `true` iff the displayed capsule counts changed on the **same** active session since
/// the last report, letting the host opt live count changes into `tx.animated()` without ever
/// overriding `Commit::Settle` on session switches.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_capsule(host: &dyn SubagentsHost, active_session: Option<&str>) -> bool {
    sync_capsule_impl(host, active_session)
}
fn sync_capsule_impl(host: &dyn SubagentsHost, active_session: Option<&str>) -> bool {
    let active = active_session.map(|id| (id, core_ops::counts(host, id)));
    host.shells().capsule_track.borrow_mut().sync(host.server_scope(), active)
}

fn work_stamp_parts(host: &dyn SubagentsHost) -> Option<WorkStampVersions> {
    let (sv, rv, iv) = (host.shells_version()?, host.running_sessions_version()?, host.session_infos_version()?);
    let host_id = host.host_cache_id();
    let matches_route = host.active_route_matches_server();
    let active = if matches_route { host.active_session_id() } else { None };
    let scope = host.server_scope();
    let sh = host.shells();
    let tv = match active {
        Some(id) => {
            // `has_bg` depends on `sh.{work,running,jobs}` (`sv`), session lineage (`iv`),
            // `scope`, and `id`; `same_server_scope` is pure equality on native, while on
            // `wasm32` it reads mutable peer mappings/listings, so skip caching there.
            let cached = cfg!(not(target_arch = "wasm32")).then(|| sh.work_stamp.borrow().as_ref().and_then(|s| (s.versions.0 == host_id && s.versions.2 && s.versions.3 == sv && s.versions.5 == iv && s.scope == scope && s.session.as_deref() == Some(id)).then_some(s.versions.6.is_some()))).flatten();
            let has_bg = cached.unwrap_or_else(|| {
                sh.has_running_work()
                    || sh.running_scoped().any(|(s, r)| r.session == id && host.same_server_scope(s, scope))
                    || core_ops::has_owned_job(host, id)
            });
            if has_bg { Some(host.transcript_tools_version(id)?) } else { None }
        }
        None => None,
    };
    Some((host_id, host.background_activity_enabled(), matches_route, sv, rv, iv, tv))
}

fn follow_stamp_parts(host: &dyn SubagentsHost) -> Option<FollowStampVersions> {
    let (sv, iv, ov) = (host.shells_version()?, host.session_infos_version()?, host.shell_console_open_version()?);
    let matches_route = host.active_route_matches_server();
    let active = if matches_route { host.active_session_id() } else { None };
    let tv = match active { Some(s) => Some(host.transcript_tools_version(s)?), None => None };
    Some((host.host_cache_id(), matches_route, sv, host.running_sessions_version()?, iv, ov, tv))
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
#[cfg(not(target_arch = "wasm32"))]
pub fn poll(host: &mut dyn SubagentsHost, tx: &mut Tx) -> PollChange {
    poll_impl(host, tx)
}
fn poll_impl(host: &mut dyn SubagentsHost, tx: &mut Tx) -> PollChange {
    let (shells_ver_before, was_open, mut activity_changed) = (host.shells_version(), host.shells().activity.is_open(), false);
    let mut now = None;
    let visible = tx.window_visible();
    // Every poll comes here: the shells are written only when a timer is due, the work changed,
    // a followed shell shows or one stops showing, or the clock passes a second.
    if wake::has_active_timer(&host.shells().timers, visible) {
        let t = host.now_ms();
        now = Some(t);
        if wake::has_due_timer(&host.shells().timers, t, visible) {
            let due = wake::take_due_timers(&mut host.shells_mut().timers, t, visible);
            for (_, d) in due {
                let ev = match d {
                    Due::Machine { attempt, timer: Timer::Stopping } => Some(Event::StopTimedOut { attempt }),
                    Due::Machine { attempt, timer: Timer::Ending } => Some(Event::EndedTimedOut { attempt, now: t }),
                    Due::TailWait { scope, panel_attempt, attempt } => {
                        (host.same_server_scope(&scope, host.server_scope()) && host.shells().activity.panel_attempt == panel_attempt && host.same_server_scope(&host.shells().activity.panel_scope, &scope))
                            .then(|| Event::Tail { scope, panel_attempt, event: TailEvent::WaitElapsed { attempt } })
                    }
                    Due::FollowWait { scope, id, generation, attempt } => {
                        if host.same_server_scope(&scope, host.server_scope()) {
                            let effects = host.shells_mut().follow.elapsed(&scope, &id, generation, attempt);
                            run_follow(host, effects);
                        }
                        None
                    }
                };
                if let Some(ev) = ev { let prev = host.shells().activity.clone(); dispatch_impl(host, ev); activity_changed |= host.shells().activity != prev; }
            }
        }
    }
    let active = if host.active_route_matches_server() { host.active_session_id().map(str::to_owned) } else { None };
    let prefetching = active.as_deref().is_some_and(|id| jobs::prefetch_script_owners(host, id));
    if prefetching {
        host.shells_mut().work_stamp.borrow_mut().take();
    }
    let mut work_v = work_stamp_parts(host);
    if !stamp_matches(host, |s| &s.work_stamp, work_v) {
        let current_work = core_ops::work(host);
        let scope = host.server_scope().to_owned();
        let scope_changed = host.shells().activity.is_open()
            && !host.same_server_scope(&host.shells().activity.panel_scope, &scope);
        if current_work != host.shells().work || scope_changed {
            let prev = host.shells().activity.clone();
            let t = *now.get_or_insert_with(|| host.now_ms());
            dispatch_with_work(host, Event::WorkSynced { scope, now: t }, current_work);
            activity_changed |= host.shells().activity != prev;
            work_v = work_stamp_parts(host);
        }
        if !prefetching {
            store_stamp(host, |s| &s.work_stamp, work_v);
        }
    }
    let follow_v = core_ops::follow_stamp_parts(host);
    if !stamp_matches(host, |s| &s.follow_stamp, follow_v) {
        let shown = followed(host);
        let scope = host.server_scope().to_owned();
        let scope_differs = host.shells().follow.has_entries() && host.shells().follow.active_scope() != scope.as_str();
        if !shown.is_empty() || host.shells().follow.shows_any() || scope_differs {
            let same_follow = !scope_differs
                && host.shells_version().is_some_and(|sv| {
                    host.shells().follow_synced.borrow().as_ref().is_some_and(|f| f.ver == sv && f.scope == scope && f.shown == shown)
                });
            if !same_follow {
                let effects = host.shells_mut().follow.sync(&scope, &shown);
                run_follow(host, effects);
                let next = (!shown.is_empty()).then(|| host.shells_version().map(|ver| FollowSynced { ver, scope, shown })).flatten();
                *host.shells().follow_synced.borrow_mut() = next;
            }
        } else {
            let mut synced = host.shells().follow_synced.borrow_mut();
            if synced.is_some() { *synced = None; }
        }
        let follow_v = core_ops::follow_stamp_parts(host);
        store_stamp(host, |s| &s.follow_stamp, follow_v);
    }
    // Settle the capsule's counts after the work and the panel moved: treat a list that
    // `WorkSynced` just auto-closed on the final item finishing as open for this poll so no ghost
    // hold lingers under it, and schedule any hold wake directly on `host.clock()`.
    let (live, panel_open) = {
        let sh = host.shells();
        let w = &sh.work;
        let same_panel = host.same_server_scope(&sh.activity.panel_scope, host.server_scope());
        let live = if w.enabled { (w.subagents.len(), w.jobs.len() + usize::from(same_panel && activity::held_script(&sh.activity, w)), w.shells.len() + usize::from(same_panel && activity::held(&sh.activity, w))) } else { (0, 0, 0) };
        (live, was_open || sh.activity.is_open())
    };
    let other_shells_mut = shells_ver_before.is_none() || host.shells_version() != shells_ver_before;
    let capsule_changed = capsule::steady(host, live, panel_open, tx);
    let clock_changed = wake::sync_poll_wakes(host, now, tx);
    if activity_changed || clock_changed || (capsule_changed && other_shells_mut) { PollChange::Full } else if capsule_changed { PollChange::CapsuleOnly } else { PollChange::None }
}

fn assistant_step(m: &Message) -> Option<&Assistant> {
    match m { Message::Assistant(a) => Some(a), Message::Note { step, .. } => Some(step), _ => None }
}

/// The open shell consoles of the open session that read their shell, each
/// `(shell, directory, running)` (`tools::shell_follow`).
fn followed(host: &dyn SubagentsHost) -> Vec<(String, String, bool)> {
    if !host.active_route_matches_server() { return Vec::new(); }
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
                let (shell, live) = session_view::tools::shell_follow(&call, |sh| core_ops::shell_activity_live(host, id, &call, sh, note))?;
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
            TailEffect::Wait { attempt, ms } => {
                host.shells_mut().timers.push((now + ms, Due::FollowWait { scope: e.scope, id: e.id, generation: e.generation, attempt }));
            }
            TailEffect::Read { attempt, cursor } => {
                let (scope, id) = (e.scope, e.id);
                let cur_matches = host.same_server_scope(&scope, host.server_scope());
                host.shells_mut().timers.retain(|(_, d)| {
                    !matches!(d, Due::FollowWait { scope: ds, id: di, .. } if *di == id && *ds == scope)
                });
                if cur_matches { send_request(host, SubagentRequest::ReadFollowOutput { scope, id, directory: e.directory, generation: e.generation, attempt, cursor }); }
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
        Effect::TimerCancel(None) => {
            host.shells_mut().timers.retain(|(_, d)| !matches!(d, Due::Machine { .. } | Due::TailWait { .. }));
        }
        Effect::TimerCancel(Some(a)) => {
            host.shells_mut().timers.retain(|(_, d)| match d {
                Due::Machine { attempt, .. } => *attempt != a,
                Due::TailWait { panel_attempt, .. } => *panel_attempt != a,
                Due::FollowWait { .. } => true,
            });
        }
        Effect::Tail(TailEffect::Wait { attempt, ms }) => {
            let (scope, panel_attempt) = { let a = &host.shells().activity; (a.panel_scope.clone(), a.panel_attempt) };
            host.shells_mut().timers.push((now + ms, Due::TailWait { scope, panel_attempt, attempt }));
        }
        Effect::Tail(TailEffect::Read { attempt, cursor }) => {
            let shown = { let a = &host.shells().activity; a.shown().map(|(sh, ..)| (a.panel_scope.clone(), a.panel_attempt, sh.id.clone(), sh.directory.clone())) };
            let Some((scope, panel_attempt, id, directory)) = shown else { return };
            if host.same_server_scope(&scope, host.server_scope()) { send_request(host, SubagentRequest::ReadPanelOutput { scope, panel_attempt, id, directory, attempt, cursor }); }
        }
        Effect::LoadEnded { attempt, id } => {
            let (scope, directory) = { let a = &host.shells().activity; (a.panel_scope.clone(), a.shown().map(|(sh, ..)| sh.directory.clone()).unwrap_or_default()) };
            if host.same_server_scope(&scope, host.server_scope()) { send_request(host, SubagentRequest::LoadEnded { scope, id, directory, attempt }); }
        }
        Effect::RunStop { attempt, key, kind } => {
            let scope = host.server_scope().to_owned();
            let target = match kind {
                Kind::Shell => StopTarget::Shell {
                    directory: host.shells().running_scoped().find(|&(s, r)| r.id == key && host.same_server_scope(s, &scope)).map(|(_, r)| r.directory.clone()).unwrap_or_default(),
                    id: key,
                },
                Kind::Subagent => {
                    let Some(target) = core_ops::subagent_stop_target(host, key) else { return };
                    target
                }
                Kind::Script | Kind::Image | Kind::Video => StopTarget::Job { job: key },
            };
            send_request(host, SubagentRequest::Stop { scope, attempt, target });
        }
    }
}

/// Builds the full subtree stop target for subagent `key`: every tracked background job in
/// its tree, best-effort subagent job IDs not yet in `JobTracker`, background shells owned by
/// sessions in its subtree, and running sessions in its subtree ordered deepest-first so
/// children stop before their parent.
fn subagent_stop_target(host: &dyn SubagentsHost, key: String) -> StopTarget {
    let jobs: Vec<String> = jobs::owned_by(host, &key).map(|j| j.id.clone()).collect();
    let mut descendants: Vec<(usize, String)> = host.running_sessions().iter().filter_map(|sid| Some((crate::ancestors(host, sid).take(32).position(|a| a == key)?, sid.clone()))).collect();
    descendants.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut sessions: Vec<String> = descendants.into_iter().map(|(_, sid)| sid).collect();
    if sessions.is_empty() && jobs.is_empty() { sessions.push(key.clone()); }
    let mut fallback_jobs: Vec<String> = Vec::new();
    for sid in sessions.iter().chain(std::iter::once(&key)) {
        if !jobs.iter().any(|j| j == sid) && !fallback_jobs.iter().any(|j| j == sid) { fallback_jobs.push(sid.clone()); }
    }
    let scope = host.server_scope();
    let shells = host.shells().running_scoped().filter(|&(s, sh)| host.same_server_scope(s, scope) && crate::descends(host, &sh.session, &key)).map(|(_, sh)| (sh.id.clone(), sh.directory.clone())).collect();
    StopTarget::Subagent { sessions, jobs, fallback_jobs, shells }
}

fn send_request(host: &mut dyn SubagentsHost, request: SubagentRequest) {
    if host.is_live() {
        host.spawn_shell_request(SubagentJob::Server { request, sync_if_headless: false });
    }
}

fn replace(host: &mut dyn SubagentsHost, scope: &str, directory: &str, list: Vec<Shell>) {
    with_running_vecs(host, |h, running, scopes| {
        replace_scoped_vecs(running, scopes, scope, directory, list, |s, sc| h.same_server_scope(s, sc));
    });
}
