//! Per-server deferred hydration, SSE event, and failure-mark buffer for the `subagents` Wasm
//! split chunk (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Entries are keyed by each server's checked-out [`ServerKey`] and validated against its
//! `ServerJobs` lifetime token (`App::server_jobs_token`) plus normalized endpoint base rather
//! than the foreground route, so temporary `with_server` checkouts for parked servers never clear
//! or overwrite another server's queued hydration or events.

#![deny(unsafe_code)]

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Weak;

use opencode_feature_subagents::marks::{messages_failed, transcript_failed};
use opencode_kit::client::is_job_endpoint_unsupported;
use opencode_kit::model::{JobKind, Message, SessionInfo, is_job_event, parse_job_updated};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_search::query::percent_encode;
use rune::{Tracked, Tx};
use serde_json::Value;

use super::SubagentsModule;
use super::lazy::{SyncOp, finish_probe};
use crate::jobs::Apply;
use crate::surfaces::split::{MAX_PENDING_ACTIONS, push_bounded};
use crate::{App, Source};

const MAX_PENDING_SERVERS: usize = 16;
const MAX_FAILED_MARKS: usize = 256;

#[derive(Default)]
pub(super) struct SyncOutcome {
    pub(super) wants_load: bool,
    pub(super) distinct_activity: bool,
    pub(super) pill_changed: bool,
    pub(super) probe: Option<ProbeRequest>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellProbe { InFlight { epoch: u64 }, Done }

/// Deferred job-list sync state while `subagents.wasm` is unloaded; `Synced` and `Unsupported`
/// mirror `JobTracker::can_list` until replay hands ownership to it.
#[derive(Default)]
enum JobSync {
    #[default] Idle,
    LoadingAll { epoch: u64 },
    LoadingTree { epoch: u64, session: String, synced: bool },
    Synced, Seeded(Box<Value>), ListAll, Unsupported,
}

enum JobSyncEvent<'a> {
    Reset, Evicted, LiveEvent,
    ListAll { defer: bool, epoch: u64 },
    ListTree { session: &'a str, defer: bool, epoch: u64 },
    AllReply { epoch: u64, reply: ProbeReply },
    TreeReply { epoch: u64, session: String, reply: ProbeReply },
}

#[derive(Default)]
struct JobSyncStep {
    clear_sessions: bool, queue_session: Option<String>, probe: Option<(u64, ProbeTarget)>,
    distinct_activity: bool, wants_load: bool,
}

impl JobSync {
    fn settled(synced: bool) -> Self { if synced { Self::Synced } else { Self::Idle } }
    fn has_replayable(&self) -> bool { matches!(self, Self::Seeded(_) | Self::ListAll) }
    fn is_probing(&self) -> bool { matches!(self, Self::LoadingAll { .. } | Self::LoadingTree { .. }) }

    fn step(&mut self, event: JobSyncEvent<'_>) -> JobSyncStep {
        let mut step = JobSyncStep::default();
        match event {
            JobSyncEvent::Reset => { *self = Self::Idle; step.clear_sessions = true; }
            JobSyncEvent::Evicted => { *self = Self::ListAll; step.clear_sessions = true; }
            JobSyncEvent::LiveEvent => { if matches!(self, Self::Unsupported) { *self = Self::Idle; } }
            JobSyncEvent::ListAll { defer, epoch } => {
                if matches!(self, Self::Idle | Self::LoadingTree { synced: false, .. }) {
                    if defer { *self = Self::LoadingAll { epoch }; step.probe = Some((epoch, ProbeTarget::AllJobs)); }
                    else { *self = Self::ListAll; step.clear_sessions = true; step.distinct_activity = true; }
                }
                step.wants_load = !defer;
            }
            JobSyncEvent::ListTree { session, defer, epoch } => {
                match self {
                    Self::ListAll | Self::LoadingAll { .. } | Self::Unsupported => {}
                    Self::Idle | Self::Synced | Self::LoadingTree { .. } => {
                        let synced = matches!(self, Self::Synced | Self::LoadingTree { synced: true, .. });
                        if defer {
                            if !matches!(self, Self::LoadingTree { session: cur, .. } if cur.as_str() == session) {
                                *self = Self::LoadingTree { epoch, session: session.to_owned(), synced };
                                step.probe = Some((epoch, ProbeTarget::JobTree(session.to_owned())));
                            }
                        } else { *self = Self::settled(synced); step.queue_session = Some(session.to_owned()); }
                    }
                    Self::Seeded(_) => { step.queue_session = Some(session.to_owned()); step.wants_load = true; }
                }
                step.wants_load |= !defer;
            }
            JobSyncEvent::AllReply { epoch, reply } => {
                if !matches!(self, Self::LoadingAll { epoch: cur } if *cur == epoch) { return step; }
                match reply {
                    ProbeReply::Empty => *self = Self::Synced,
                    ProbeReply::Jobs(v) => { *self = Self::Seeded(Box::new(v)); step.clear_sessions = true; step.distinct_activity = true; step.wants_load = true; }
                    ProbeReply::Unsupported => *self = Self::Unsupported,
                    ProbeReply::Failed | ProbeReply::Found => *self = Self::Idle,
                }
            }
            JobSyncEvent::TreeReply { epoch, session, reply } => {
                let (cur, synced) = match self { Self::LoadingTree { epoch: cur, synced, .. } => (*cur, *synced), _ => return step };
                if cur != epoch { return step; }
                match reply {
                    ProbeReply::Empty | ProbeReply::Failed => *self = Self::settled(synced),
                    ProbeReply::Found | ProbeReply::Jobs(_) => { *self = Self::settled(synced); step.queue_session = Some(session); step.wants_load = true; }
                    ProbeReply::Unsupported => *self = Self::Unsupported,
                }
            }
        }
        step
    }
}

enum ProbeTarget { AllJobs, JobTree(String), ShellDir(String) }

pub(super) struct ProbeRequest {
    server: ServerKey,
    token: Weak<()>,
    base: Option<String>,
    epoch: u64,
    target: ProbeTarget,
}

pub(super) enum ProbeReply { Empty, Found, Jobs(Value), Unsupported, Failed }

pub(super) struct SyncInput {
    server: ServerKey,
    token: Weak<()>,
    base: Option<String>,
    is_live: bool,
    fallback_dir: Option<String>,
}

enum MarkOp {
    Reset,
    Set(String),
    Clear(Vec<(String, bool)>),
}

pub(super) struct MarkInput {
    server: ServerKey,
    token: Weak<()>,
    base: Option<String>,
    op: MarkOp,
}

enum RawMark { Set, Clear, Delete, Ignore }
enum BufferedEvent { Shell { ty: String, data: Value, dir: Option<String> }, Job { ty: String, data: Value } }

pub(super) struct ServerSync {
    server: ServerKey,
    token: Weak<()>,
    base: Option<String>,
    jobs: JobSync,
    list_job_sessions: Vec<String>,
    list_shell_dirs: Vec<String>,
    events: VecDeque<BufferedEvent>,
    active_shells: Vec<(String, String)>,
    active_jobs: Vec<(String, String)>,
    active_subagents: Vec<(String, String, String)>,
    marks: BTreeMap<String, bool>,
    shell_probes: Vec<(String, ShellProbe)>,
}

impl ServerSync {
    fn new(server: ServerKey, token: Weak<()>, base: Option<String>) -> Self {
        Self {
            server, token, base, jobs: JobSync::Idle, list_job_sessions: Vec::new(),
            list_shell_dirs: Vec::new(), events: VecDeque::new(), active_shells: Vec::new(),
            active_jobs: Vec::new(), active_subagents: Vec::new(), marks: BTreeMap::new(),
            shell_probes: Vec::new(),
        }
    }

    fn make_probe(&self, epoch: u64, target: ProbeTarget) -> ProbeRequest {
        ProbeRequest { server: self.server.clone(), token: self.token.clone(), base: self.base.clone(), epoch, target }
    }

    fn matches_identity(&self, token: &Weak<()>, base: Option<&str>) -> bool {
        self.token.strong_count() > 0 && Weak::ptr_eq(&self.token, token) && self.base.as_deref() == base
    }

    fn has_replayable(&self) -> bool {
        self.jobs.has_replayable() || !self.list_job_sessions.is_empty()
            || !self.list_shell_dirs.is_empty() || !self.events.is_empty() || !self.marks.is_empty()
    }

    fn has_on_load_work(&self) -> bool {
        self.has_replayable() || self.jobs.is_probing()
            || self.shell_probes.iter().any(|(_, st)| matches!(*st, ShellProbe::InFlight { .. }))
    }

    fn has_active(&self) -> bool { !self.active_shells.is_empty() || !self.active_jobs.is_empty() || !self.active_subagents.is_empty() }
    fn is_empty(&self) -> bool { !self.has_replayable() && !self.has_active() && matches!(self.jobs, JobSync::Idle) && self.shell_probes.is_empty() }

    fn step_jobs(&mut self, event: JobSyncEvent<'_>, out: &mut SyncOutcome) {
        let step = self.jobs.step(event);
        if step.clear_sessions { self.list_job_sessions.clear(); }
        out.distinct_activity |= step.distinct_activity;
        out.wants_load |= step.wants_load;
        if let Some((epoch, target)) = step.probe { out.probe = Some(self.make_probe(epoch, target)); }
        if let Some(id) = step.queue_session && !self.list_job_sessions.contains(&id) {
            if self.list_job_sessions.len() >= MAX_PENDING_ACTIONS { self.list_job_sessions.clear(); self.jobs = JobSync::ListAll; }
            else { self.list_job_sessions.push(id); }
            out.distinct_activity = true;
        }
    }

    fn clear_replayable(&mut self) {
        self.jobs = JobSync::Idle;
        self.list_job_sessions.clear();
        self.list_shell_dirs.clear();
        self.events.clear();
        self.marks.clear();
        self.shell_probes.clear();
    }
}

#[derive(Default)]
pub(super) struct PendingSync {
    pub(super) servers: Vec<ServerSync>,
    next_probe_epoch: u64,
}

impl PendingSync {
    pub(super) fn has_replayable(&self) -> bool {
        self.servers.iter().any(|e| e.token.strong_count() > 0 && e.has_replayable())
    }

    pub(super) fn prune_dead(&mut self) -> bool {
        let mut dropped_active = false;
        self.servers.retain(|e| {
            let keep = e.token.strong_count() > 0 && !e.is_empty();
            if !keep && e.has_active() { dropped_active = true; }
            keep
        });
        dropped_active
    }

    pub(super) fn clear_replayable(&mut self) {
        for e in &mut self.servers { e.clear_replayable(); }
        let _dropped = self.prune_dead();
    }

    pub(super) fn forget_server(&mut self, key: &ServerKey) -> bool {
        let mut dropped_active = false;
        self.servers.retain(|e| {
            let drop_it = e.token.strong_count() == 0 || crate::servers::runtime::same_peer_key(&e.server, key);
            if drop_it && e.has_active() { dropped_active = true; }
            !drop_it
        });
        dropped_active
    }

    pub(super) fn counts_for_session(&self, s: &App, session_id: &str) -> (usize, usize, usize) {
        let server = s.checkout.active_untracked();
        let token = s.server_jobs_token();
        let base = current_base(s);
        let Some(entry) = self.servers.iter().find(|e| e.server == *server && e.matches_identity(&token, base)) else {
            return (0, 0, 0);
        };
        let owns = |sid: &str| sid == session_id || (!sid.is_empty() && s.descends(sid, session_id));
        let running = Tracked::untracked(&s.running);
        let mut running_ancestors: Option<HashSet<&str>> = None;
        let use_ancestors = !running.is_empty() && entry.active_subagents.len() > 1;
        let extra_subs = entry.active_subagents.iter().filter(|(_, sid, child)| {
            let belongs = owns(sid) || (!child.is_empty() && child != session_id && s.descends(child, session_id));
            if !belongs { return false; }
            if child.is_empty() || s.session_untracked(child.as_str()).is_none() || !s.descends(child.as_str(), session_id) {
                return true;
            }
            if !use_ancestors { return !running.iter().any(|r| s.descends(r, child.as_str())); }
            let set = running_ancestors.get_or_insert_with(|| {
                let mut out = HashSet::with_capacity(running.len());
                // Keep the full 32-step walk so a truncated deeper run cannot hide a shallower run's ancestor.
                for r in running {
                    out.extend(std::iter::successors(Some(r.as_str()), |cur| s.session_untracked(cur)?.parent.as_deref()).take(32));
                }
                out
            });
            !set.contains(child.as_str())
        }).count();
        (
            extra_subs,
            entry.active_jobs.iter().filter(|(_, sid)| owns(sid)).count(),
            entry.active_shells.iter().filter(|(_, sid)| owns(sid)).count(),
        )
    }

    fn find_mut(&mut self, server: &ServerKey, token: &Weak<()>, base: Option<&str>) -> Option<&mut ServerSync> {
        self.servers.iter_mut().find(|e| e.server == *server && e.matches_identity(token, base))
    }

    fn entry_mut(&mut self, server: ServerKey, token: Weak<()>, base: Option<String>) -> (&mut ServerSync, bool) {
        if let Some(i) = self.servers.iter().position(|e| e.server == server) {
            let mut dropped_active = false;
            if !self.servers[i].matches_identity(&token, base.as_deref()) {
                dropped_active = self.servers[i].has_active();
                self.servers[i] = ServerSync::new(server, token, base);
            }
            return (&mut self.servers[i], dropped_active);
        }
        let mut dropped_active = self.prune_dead();
        if self.servers.len() >= MAX_PENDING_SERVERS { dropped_active |= self.servers.remove(0).has_active(); }
        let idx = self.servers.len();
        self.servers.push(ServerSync::new(server, token, base));
        (&mut self.servers[idx], dropped_active)
    }
}

fn current_base(s: &App) -> Option<&str> {
    match Tracked::untracked(&s.source) {
        Source::Live { server, .. } => Some(server.base.trim_end_matches('/')),
        Source::Fixture => None,
    }
}

fn current_conn(s: &App) -> (ServerKey, Weak<()>, Option<String>) {
    (s.checkout.active_untracked().clone(), s.server_jobs_token(), current_base(s).map(str::to_owned))
}

fn is_resident_child(s: &App, id: &str) -> bool {
    !id.is_empty()
        && Tracked::untracked(&s.transcripts).contains_key(id)
        && s.session_untracked(id).is_some_and(|i| i.parent.is_some())
}

fn session_fail_bounds<'a>(s: &'a App, id: &str) -> (Option<&'a str>, Option<i64>) {
    let info = s.session_untracked(id);
    (info.and_then(SessionInfo::revert), info.and_then(|i| i.busy.get()))
}

fn classify_mark_event(ty: &str, data: &Value) -> RawMark {
    match ty {
        "session.retry.scheduled" => RawMark::Set,
        "session.step.failed" => {
            if data["error"]["type"].as_str().is_some_and(session_view::timeline::interrupted) { RawMark::Clear } else { RawMark::Set }
        }
        "session.execution.failed" => {
            let aborted = data["error"]["type"].as_str().is_some_and(session_view::timeline::interrupted)
                || (data["error"]["type"].is_null()
                    && matches!(data["error"]["message"].as_str().or_else(|| data["error"].as_str()), Some("Aborted" | "Interrupted")));
            if aborted { RawMark::Clear } else { RawMark::Set }
        }
        "session.step.started" | "session.step.ended" | "session.execution.started"
        | "session.execution.succeeded" | "session.execution.interrupted"
        | "session.user.message" | "session.prompted" => RawMark::Clear,
        "session.deleted" => RawMark::Delete,
        _ => RawMark::Ignore,
    }
}

pub(super) fn prepare_sync(s: &App, op: &SyncOp<'_>) -> Option<SyncInput> {
    let is_live = matches!(Tracked::untracked(&s.source), Source::Live { .. });
    match op {
        SyncOp::ListAllJobs if !is_live => return None,
        SyncOp::ListJob(id) | SyncOp::ListShell(id) if id.is_empty() || !is_live => return None,
        SyncOp::ShellEvent(ty, _) if !matches!(*ty, "shell.created" | "shell.exited" | "shell.deleted") => return None,
        SyncOp::JobEvent(ty, _) if !is_job_event(ty) => return None,
        _ => {}
    }
    let (server, token, base) = current_conn(s);
    if token.strong_count() == 0 { return None; }
    let fallback_dir = match op {
        SyncOp::ShellEvent(_, data) => data["eventLocation"]["directory"].as_str().filter(|d| !d.is_empty())
            .or_else(|| data["location"]["directory"].as_str().filter(|d| !d.is_empty()))
            .or_else(|| {
                data["info"]["metadata"]["sessionID"].as_str()
                    .and_then(|sid| s.session_untracked(sid))
                    .map(|i| i.directory.as_str())
                    .filter(|d| !d.is_empty())
            })
            .map(str::to_owned),
        _ => None,
    };
    Some(SyncInput { server, token, base, is_live, fallback_dir })
}

pub(super) fn prepare_mark_event(s: &App, ty: &str, data: &Value, sid: &str, deleted: &[String]) -> Option<MarkInput> {
    let op = match classify_mark_event(ty, data) {
        RawMark::Ignore => return None,
        RawMark::Set if !sid.is_empty() => MarkOp::Set(sid.to_owned()),
        RawMark::Set => return None,
        RawMark::Clear if !sid.is_empty() => MarkOp::Clear(vec![(sid.to_owned(), is_resident_child(s, sid))]),
        RawMark::Clear => return None,
        RawMark::Delete => {
            let ids: Vec<(String, bool)> = std::iter::once(sid).chain(deleted.iter().map(String::as_str))
                .filter(|id| !id.is_empty()).map(|id| (id.to_owned(), is_resident_child(s, id))).collect();
            if ids.is_empty() { return None; }
            MarkOp::Clear(ids)
        }
    };
    let (server, token, base) = current_conn(s);
    (token.strong_count() > 0).then_some(MarkInput { server, token, base, op })
}

pub(super) fn prepare_reset_marks(s: &App) -> Option<MarkInput> {
    let (server, token, base) = current_conn(s);
    (token.strong_count() > 0).then_some(MarkInput { server, token, base, op: MarkOp::Reset })
}

pub(super) fn prepare_note_messages(s: &App, id: &str, messages: &[Message]) -> Option<MarkInput> {
    if id.is_empty() { return None; }
    let (revert, busy) = session_fail_bounds(s, id);
    if !messages_failed(messages, revert, busy) { return None; }
    let (server, token, base) = current_conn(s);
    (token.strong_count() > 0).then_some(MarkInput { server, token, base, op: MarkOp::Set(id.to_owned()) })
}

pub(super) fn prepare_note_transcript(s: &App, id: &str) -> Option<MarkInput> {
    if id.is_empty() { return None; }
    let (revert, busy) = session_fail_bounds(s, id);
    if !Tracked::untracked(&s.transcripts).get(id).is_some_and(|t| transcript_failed(t, revert, busy)) { return None; }
    let (server, token, base) = current_conn(s);
    (token.strong_count() > 0).then_some(MarkInput { server, token, base, op: MarkOp::Set(id.to_owned()) })
}

fn push_unique_capped(list: &mut Vec<String>, item: &str) -> bool {
    if list.iter().any(|x| x == item) { return false; }
    if list.len() >= MAX_PENDING_ACTIONS { list.remove(0); }
    list.push(item.to_owned());
    true
}

fn upsert_capped(list: &mut Vec<(String, String)>, id: &str, session: &str) -> bool {
    if let Some((_, existing)) = list.iter_mut().find(|(k, _)| k == id) {
        if existing == session { return false; }
        existing.clear();
        existing.push_str(session);
        return true;
    }
    if list.len() >= MAX_PENDING_ACTIONS { list.remove(0); }
    list.push((id.to_owned(), session.to_owned()));
    true
}

fn remove_key(list: &mut Vec<(String, String)>, id: &str) -> bool {
    let Some(pos) = list.iter().position(|(k, _)| k == id) else { return false };
    list.swap_remove(pos);
    true
}

fn upsert_subagent_capped(list: &mut Vec<(String, String, String)>, id: &str, session: &str, child: &str) -> (bool, bool) {
    if let Some((_, cur_sid, cur_child)) = list.iter_mut().find(|(k, ..)| k == id) {
        if cur_sid == session && cur_child == child { return (false, false); }
        cur_sid.clear(); cur_sid.push_str(session);
        cur_child.clear(); cur_child.push_str(child);
        return (false, true);
    }
    if list.len() >= MAX_PENDING_ACTIONS { list.remove(0); }
    list.push((id.to_owned(), session.to_owned(), child.to_owned()));
    (true, true)
}

fn remove_subagent_key(list: &mut Vec<(String, String, String)>, id: &str) -> bool {
    let Some(pos) = list.iter().position(|(k, ..)| k == id) else { return false };
    list.swap_remove(pos);
    true
}

fn insert_mark(marks: &mut BTreeMap<String, bool>, id: String, failed: bool) {
    if marks.contains_key(&id) { marks.insert(id, failed); return; }
    if marks.len() >= MAX_FAILED_MARKS {
        let evict = marks.iter().find(|(_, v)| !**v).or_else(|| marks.iter().next()).map(|(k, _)| k.clone());
        if let Some(k) = evict { marks.remove(&k); }
    }
    marks.insert(id, failed);
}

fn note_shell_active(e: &mut ServerSync, ty: &str, data: &Value, out: &mut SyncOutcome) {
    match ty {
        "shell.created" if data["info"]["status"] == "running" => {
            if let Some(id) = data["info"]["id"].as_str().filter(|id| !id.is_empty()) {
                let sid = data["info"]["metadata"]["sessionID"].as_str().unwrap_or("");
                let ins = upsert_capped(&mut e.active_shells, id, sid);
                out.pill_changed |= ins;
                out.distinct_activity |= ins;
            }
        }
        "shell.exited" | "shell.deleted" => {
            if let Some(id) = data["id"].as_str() { out.pill_changed |= remove_key(&mut e.active_shells, id); }
        }
        _ => {}
    }
}

fn note_job_active(e: &mut ServerSync, data: &Value, out: &mut SyncOutcome) {
    let Some(info) = parse_job_updated(data) else { return };
    if info.is_running() {
        match &info.kind {
            JobKind::CodeMode | JobKind::Image { .. } | JobKind::Video { .. } => {
                let ins = upsert_capped(&mut e.active_jobs, &info.id, &info.session_id);
                out.pill_changed |= ins;
                out.distinct_activity |= ins;
            }
            JobKind::Shell { shell_id, .. } if !shell_id.is_empty() => {
                let ins = upsert_capped(&mut e.active_shells, shell_id, &info.session_id);
                out.pill_changed |= ins;
                out.distinct_activity |= ins;
            }
            JobKind::Subagent { child_session_id, .. } => {
                let (is_new, changed) = upsert_subagent_capped(&mut e.active_subagents, &info.id, &info.session_id, child_session_id);
                out.distinct_activity |= is_new;
                out.pill_changed |= changed;
            }
            _ => {}
        }
    } else {
        out.pill_changed |= remove_key(&mut e.active_jobs, &info.id);
        out.pill_changed |= remove_subagent_key(&mut e.active_subagents, &info.id);
        if let JobKind::Shell { shell_id, .. } = &info.kind {
            out.pill_changed |= remove_key(&mut e.active_shells, shell_id);
        }
    }
}

fn has_running_jobs(v: &Value) -> bool {
    v["data"].as_array().or_else(|| v.as_array()).is_some_and(|arr| {
        arr.iter().any(|item| item["id"].as_str().is_some_and(|id| !id.is_empty()) && item["status"].as_str() == Some("running"))
    })
}

fn has_running_shells(v: &Value) -> bool {
    v["data"].as_array().is_some_and(|arr| arr.iter().any(|item| item["status"] == "running" && item["id"].is_string()))
}

fn probe_path(target: &ProbeTarget) -> String {
    match target {
        ProbeTarget::AllJobs => "/api/experimental/job?status=running".to_owned(),
        ProbeTarget::JobTree(id) => format!("/api/experimental/job?sessionID={}&status=running&descendants=true", percent_encode(id)),
        ProbeTarget::ShellDir(dir) => format!("/api/shell?location%5Bdirectory%5D={}", percent_encode(dir)),
    }
}

fn classify_probe(target: &ProbeTarget, res: Result<Value, WireError>) -> ProbeReply {
    match (target, res) {
        (ProbeTarget::AllJobs, Ok(v)) => if has_running_jobs(&v) { ProbeReply::Jobs(v) } else { ProbeReply::Empty },
        (ProbeTarget::JobTree(_), Ok(v)) => if has_running_jobs(&v) { ProbeReply::Found } else { ProbeReply::Empty },
        (ProbeTarget::ShellDir(_), Ok(v)) => if has_running_shells(&v) { ProbeReply::Found } else { ProbeReply::Empty },
        (ProbeTarget::AllJobs | ProbeTarget::JobTree(_), Err(e)) if is_job_endpoint_unsupported(&e) => ProbeReply::Unsupported,
        (_, Err(_)) => ProbeReply::Failed,
    }
}

#[inline(never)]
pub(super) fn spawn_probe(s: &App, req: ProbeRequest) {
    let path = probe_path(&req.target);
    s.job_async(move |srv| async move {
        let reply = classify_probe(&req.target, srv.get(&path).await);
        Box::new(move |app: &mut App, _tx: &mut Tx| finish_probe(app, req, reply)) as Apply
    });
}

pub(super) fn matches_probe(s: &App, req: &ProbeRequest) -> bool {
    *s.checkout.active_untracked() == req.server
        && req.token.strong_count() > 0
        && Weak::ptr_eq(&s.server_jobs_token(), &req.token)
        && current_base(s) == req.base.as_deref()
}

fn start_shell_probe(e: &mut ServerSync, dir: &str, epoch: u64) -> Option<ProbeRequest> {
    if e.list_shell_dirs.iter().any(|d| d == dir) || e.shell_probes.iter().any(|(d, _)| d == dir) { return None; }
    if e.shell_probes.len() >= MAX_PENDING_ACTIONS {
        let victim = e.shell_probes.iter().position(|(_, st)| *st == ShellProbe::Done).unwrap_or(0);
        e.shell_probes.remove(victim);
    }
    e.shell_probes.push((dir.to_owned(), ShellProbe::InFlight { epoch }));
    Some(e.make_probe(epoch, ProbeTarget::ShellDir(dir.to_owned())))
}

fn note_evicted(e: &mut ServerSync, evicted: Option<BufferedEvent>, out: &mut SyncOutcome) {
    match evicted {
        Some(BufferedEvent::Job { .. }) => e.step_jobs(JobSyncEvent::Evicted, out),
        Some(BufferedEvent::Shell { dir: Some(dir), .. }) => { let _added = push_unique_capped(&mut e.list_shell_dirs, &dir); }
        Some(BufferedEvent::Shell { dir: None, .. }) | None => {}
    }
}

pub(super) fn apply_sync(pending: &mut PendingSync, stale: bool, defer_lists: bool, input: SyncInput, op: SyncOp<'_>) -> SyncOutcome {
    let mut out = SyncOutcome::default();
    match op {
        SyncOp::ForgetShells => {
            if let Some(e) = pending.find_mut(&input.server, &input.token, input.base.as_deref()) {
                out.pill_changed = !e.active_shells.is_empty();
                e.active_shells.clear();
                e.list_shell_dirs.clear();
                e.shell_probes.clear();
                e.events.retain(|ev| !matches!(ev, BufferedEvent::Shell { .. }));
            }
            out.pill_changed |= pending.prune_dead();
            return out;
        }
        SyncOp::ResetJobs => {
            if let Some(e) = pending.find_mut(&input.server, &input.token, input.base.as_deref()) {
                out.pill_changed = !e.active_jobs.is_empty() || !e.active_subagents.is_empty();
                e.active_jobs.clear();
                e.active_subagents.clear();
                e.step_jobs(JobSyncEvent::Reset, &mut out);
                e.events.retain(|ev| !matches!(ev, BufferedEvent::Job { .. }));
            }
            out.pill_changed |= pending.prune_dead();
            return out;
        }
        _ => {}
    }
    if stale {
        // Keep active shell/job counters updated so the fallback capsule remains clickable for
        // Reload guidance, without retaining replayable hydration or events for a stale build.
        match op {
            SyncOp::ShellEvent(ty, data) => {
                let (e, dropped) = pending.entry_mut(input.server, input.token, input.base);
                out.pill_changed |= dropped;
                note_shell_active(e, ty, data, &mut out);
                let _dropped = pending.prune_dead();
            }
            SyncOp::JobEvent(_, data) => {
                let (e, dropped) = pending.entry_mut(input.server, input.token, input.base);
                out.pill_changed |= dropped;
                note_job_active(e, data, &mut out);
                let _dropped = pending.prune_dead();
            }
            _ => {}
        }
        out.distinct_activity = false;
        return out;
    }
    let probe_epoch = pending.next_probe_epoch.wrapping_add(1);
    let (e, dropped) = pending.entry_mut(input.server, input.token, input.base);
    out.pill_changed |= dropped;
    match op {
        SyncOp::ListAllJobs if input.is_live => e.step_jobs(JobSyncEvent::ListAll { defer: defer_lists, epoch: probe_epoch }, &mut out),
        SyncOp::ListJob(session) if input.is_live => e.step_jobs(JobSyncEvent::ListTree { session, defer: defer_lists, epoch: probe_epoch }, &mut out),
        SyncOp::ListShell(dir) if input.is_live => {
            if defer_lists { out.probe = start_shell_probe(e, dir, probe_epoch); }
            else if !e.shell_probes.iter().any(|(d, _)| d == dir) { out.distinct_activity = push_unique_capped(&mut e.list_shell_dirs, dir); }
            out.wants_load = !defer_lists;
        }
        SyncOp::ShellEvent(ty, data) => {
            note_shell_active(e, ty, data, &mut out);
            let evicted = push_bounded(&mut e.events, BufferedEvent::Shell { ty: ty.to_owned(), data: data.clone(), dir: input.fallback_dir });
            note_evicted(e, evicted, &mut out);
            out.wants_load = true;
        }
        SyncOp::JobEvent(ty, data) => {
            e.step_jobs(JobSyncEvent::LiveEvent, &mut out);
            note_job_active(e, data, &mut out);
            let evicted = push_bounded(&mut e.events, BufferedEvent::Job { ty: ty.to_owned(), data: data.clone() });
            note_evicted(e, evicted, &mut out);
            out.wants_load = true;
        }
        SyncOp::ListAllJobs | SyncOp::ListJob(_) | SyncOp::ListShell(_) | SyncOp::ForgetShells | SyncOp::ResetJobs => {}
    }
    if out.probe.is_some() { pending.next_probe_epoch = probe_epoch; }
    out.pill_changed |= pending.prune_dead();
    out
}

pub(super) fn apply_probe(pending: &mut PendingSync, stale: bool, req: ProbeRequest, reply: ProbeReply) -> SyncOutcome {
    let mut out = SyncOutcome::default();
    if stale || req.token.strong_count() == 0 { out.pill_changed = pending.prune_dead(); return out; }
    let Some(e) = pending.find_mut(&req.server, &req.token, req.base.as_deref()) else { return out };
    match req.target {
        ProbeTarget::AllJobs => e.step_jobs(JobSyncEvent::AllReply { epoch: req.epoch, reply }, &mut out),
        ProbeTarget::JobTree(session) => e.step_jobs(JobSyncEvent::TreeReply { epoch: req.epoch, session, reply }, &mut out),
        ProbeTarget::ShellDir(dir) => {
            let Some(pos) = e.shell_probes.iter().position(|(d, st)| d == &dir && *st == ShellProbe::InFlight { epoch: req.epoch }) else {
                return out;
            };
            match reply {
                ProbeReply::Empty | ProbeReply::Failed | ProbeReply::Unsupported => { e.shell_probes[pos].1 = ShellProbe::Done; }
                ProbeReply::Found | ProbeReply::Jobs(_) => {
                    e.shell_probes.swap_remove(pos);
                    out.distinct_activity = push_unique_capped(&mut e.list_shell_dirs, &dir);
                    out.wants_load = true;
                }
            }
        }
    }
    out.pill_changed |= pending.prune_dead();
    out
}

pub(super) fn apply_mark(pending: &mut PendingSync, stale: bool, input: MarkInput) {
    if stale { return; }
    match input.op {
        MarkOp::Reset => {
            if let Some(e) = pending.find_mut(&input.server, &input.token, input.base.as_deref()) { e.marks.clear(); }
            let _dropped = pending.prune_dead();
        }
        MarkOp::Set(id) => {
            let (e, _dropped) = pending.entry_mut(input.server, input.token, input.base);
            insert_mark(&mut e.marks, id, true);
        }
        MarkOp::Clear(ids) => {
            let need_entry = ids.iter().any(|(_, rc)| *rc);
            if !need_entry && pending.find_mut(&input.server, &input.token, input.base.as_deref()).is_none() { return; }
            let (e, _dropped) = pending.entry_mut(input.server, input.token, input.base);
            for (id, resident_child) in ids {
                if resident_child { insert_mark(&mut e.marks, id, false); }
                else { e.marks.remove(&id); }
            }
            let _dropped = pending.prune_dead();
        }
    }
}

fn scan_resident_child_marks(s: &mut App, m: SubagentsModule) -> bool {
    let child_ids: Vec<String> = Tracked::untracked(&s.transcripts).keys()
        .filter(|id| s.session_untracked(id.as_str()).is_some_and(|i| i.parent.is_some())).cloned().collect();
    let mut changed = false;
    for sid in &child_ids { changed |= (m.marks_note_transcript)(s, sid); }
    changed
}

fn replay_entry(s: &mut App, m: SubagentsModule, entry: ServerSync) -> bool {
    let mut replayed = false;
    match &entry.jobs {
        JobSync::ListAll | JobSync::LoadingAll { .. } => { (m.jobs_list_all)(s); replayed = true; }
        JobSync::Seeded(jobs) => { (m.jobs_seed_all)(s, jobs); replayed = true; }
        JobSync::Idle | JobSync::LoadingTree { .. } | JobSync::Synced | JobSync::Unsupported => {}
    }
    for sid in &entry.list_job_sessions { (m.jobs_list)(s, sid); replayed = true; }
    if let JobSync::LoadingTree { session, .. } = &entry.jobs && !entry.list_job_sessions.contains(session) {
        (m.jobs_list)(s, session);
        replayed = true;
    }
    for dir in &entry.list_shell_dirs { (m.shells_list)(s, dir); replayed = true; }
    for (dir, st) in &entry.shell_probes {
        if matches!(*st, ShellProbe::InFlight { .. }) && !entry.list_shell_dirs.contains(dir) {
            (m.shells_list)(s, dir);
            replayed = true;
        }
    }
    for ev in entry.events {
        match ev {
            BufferedEvent::Shell { ty, data, .. } => replayed |= (m.shells_event)(s, &ty, &data),
            BufferedEvent::Job { ty, data } => replayed |= (m.jobs_event)(s, &ty, &data),
        }
    }
    for (sid, failed) in &entry.marks {
        let ty = if *failed { "session.retry.scheduled" } else { "session.step.started" };
        replayed |= (m.marks_event)(s, ty, &Value::Null, sid, &[]);
    }
    replayed
}

pub(super) fn replay_all(s: &mut App, m: SubagentsModule, became_ready: bool, mut entries: Vec<ServerSync>) -> bool {
    let keys: Vec<ServerKey> = if became_ready {
        s.checkout.keys_untracked_ref().cloned().collect()
    } else {
        entries.iter().map(|e| e.server.clone()).collect()
    };
    let mut replayed = false;
    for key in keys {
        let entry = entries.iter().position(|e| e.server == key).map(|i| entries.swap_remove(i));
        let has_live = entry.as_ref().is_some_and(|e| e.token.strong_count() > 0 && e.has_on_load_work());
        if has_live {
            let Some(entry) = entry else { continue };
            let did = crate::servers::runtime::with_server(s, &key, |s| {
                let scanned = if became_ready { scan_resident_child_marks(s, m) } else { false };
                let token = s.server_jobs_token();
                let applied = if entry.matches_identity(&token, current_base(s)) { replay_entry(s, m, entry) } else { false };
                scanned || applied
            }).unwrap_or(false);
            replayed |= did;
        } else if became_ready {
            let did = crate::servers::runtime::with_server_no_snap(s, &key, |s| scan_resident_child_marks(s, m)).unwrap_or(false);
            replayed |= did;
        }
    }
    replayed
}
