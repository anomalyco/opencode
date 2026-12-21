//! Per-server deferred hydration, SSE event, and failure-mark buffer for the `subagents` Wasm
//! split chunk (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Entries are keyed by each server's checked-out [`ServerKey`] and validated against its
//! `ServerJobs` lifetime token (`App::server_jobs_token`) plus normalized endpoint base rather
//! than the foreground route, so temporary `with_server` checkouts for parked servers never clear
//! or overwrite another server's queued hydration or events.

#![deny(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::Weak;

use opencode_feature_subagents::marks::{messages_failed, transcript_failed};
use opencode_kit::model::{JobKind, Message, SessionInfo, is_job_event, parse_job_updated};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use serde_json::Value;

use super::SubagentsModule;
use super::lazy::SyncOp;
use crate::surfaces::split::{MAX_PENDING_ACTIONS, push_bounded};
use crate::{App, Source};

const MAX_PENDING_SERVERS: usize = 16;
const MAX_FAILED_MARKS: usize = 256;

#[derive(Clone, Copy, Default)]
pub(super) struct SyncOutcome {
    pub(super) wants_load: bool,
    pub(super) distinct_activity: bool,
    pub(super) pill_changed: bool,
}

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
    list_all_jobs: bool,
    list_job_sessions: Vec<String>,
    list_shell_dirs: Vec<String>,
    events: VecDeque<BufferedEvent>,
    active_shells: Vec<(String, String)>,
    active_jobs: Vec<(String, String)>,
    active_subagents: Vec<(String, String, String)>,
    marks: BTreeMap<String, bool>,
}

impl ServerSync {
    fn new(server: ServerKey, token: Weak<()>, base: Option<String>) -> Self {
        Self {
            server, token, base, list_all_jobs: false, list_job_sessions: Vec::new(),
            list_shell_dirs: Vec::new(), events: VecDeque::new(), active_shells: Vec::new(),
            active_jobs: Vec::new(), active_subagents: Vec::new(), marks: BTreeMap::new(),
        }
    }

    fn matches_identity(&self, token: &Weak<()>, base: Option<&str>) -> bool {
        self.token.strong_count() > 0 && Weak::ptr_eq(&self.token, token) && self.base.as_deref() == base
    }

    fn has_replayable(&self) -> bool {
        self.list_all_jobs || !self.list_job_sessions.is_empty() || !self.list_shell_dirs.is_empty()
            || !self.events.is_empty() || !self.marks.is_empty()
    }

    fn has_active(&self) -> bool { !self.active_shells.is_empty() || !self.active_jobs.is_empty() || !self.active_subagents.is_empty() }
    fn is_empty(&self) -> bool { !self.has_replayable() && !self.has_active() }

    fn clear_replayable(&mut self) {
        self.list_all_jobs = false;
        self.list_job_sessions.clear();
        self.list_shell_dirs.clear();
        self.events.clear();
        self.marks.clear();
    }
}

#[derive(Default)]
pub(super) struct PendingSync {
    pub(super) servers: Vec<ServerSync>,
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
        let extra_subs = entry.active_subagents.iter().filter(|(_, sid, child)| {
            let belongs = owns(sid) || (!child.is_empty() && child != session_id && s.descends(child, session_id));
            if !belongs { return false; }
            let already_counted = !child.is_empty()
                && s.session_untracked(child.as_str()).is_some()
                && s.descends(child.as_str(), session_id)
                && running.iter().any(|r| s.descends(r, child.as_str()));
            !already_counted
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

fn note_evicted(e: &mut ServerSync, evicted: Option<BufferedEvent>) {
    match evicted {
        Some(BufferedEvent::Job { .. }) => { e.list_all_jobs = true; e.list_job_sessions.clear(); }
        Some(BufferedEvent::Shell { dir: Some(dir), .. }) => { let _added = push_unique_capped(&mut e.list_shell_dirs, &dir); }
        Some(BufferedEvent::Shell { dir: None, .. }) | None => {}
    }
}

pub(super) fn apply_sync(pending: &mut PendingSync, stale: bool, input: SyncInput, op: SyncOp<'_>) -> SyncOutcome {
    let mut out = SyncOutcome::default();
    match op {
        SyncOp::ForgetShells => {
            if let Some(e) = pending.find_mut(&input.server, &input.token, input.base.as_deref()) {
                out.pill_changed = !e.active_shells.is_empty();
                e.active_shells.clear();
                e.list_shell_dirs.clear();
                e.events.retain(|ev| !matches!(ev, BufferedEvent::Shell { .. }));
            }
            let _dropped = pending.prune_dead();
            return out;
        }
        SyncOp::ResetJobs => {
            if let Some(e) = pending.find_mut(&input.server, &input.token, input.base.as_deref()) {
                out.pill_changed = !e.active_jobs.is_empty() || !e.active_subagents.is_empty();
                e.active_jobs.clear();
                e.active_subagents.clear();
                e.list_all_jobs = false;
                e.list_job_sessions.clear();
                e.events.retain(|ev| !matches!(ev, BufferedEvent::Job { .. }));
            }
            let _dropped = pending.prune_dead();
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
    let (e, dropped) = pending.entry_mut(input.server, input.token, input.base);
    out.pill_changed |= dropped;
    match op {
        SyncOp::ListAllJobs if input.is_live => {
            if !e.list_all_jobs { e.list_all_jobs = true; e.list_job_sessions.clear(); out.distinct_activity = true; }
            out.wants_load = true;
        }
        SyncOp::ListJob(id) if input.is_live && !e.list_all_jobs && !e.list_job_sessions.iter().any(|x| x == id) => {
            if e.list_job_sessions.len() >= MAX_PENDING_ACTIONS { e.list_job_sessions.clear(); e.list_all_jobs = true; }
            else { e.list_job_sessions.push(id.to_owned()); }
            out.distinct_activity = true;
            out.wants_load = true;
        }
        SyncOp::ListJob(_) => { out.wants_load = input.is_live; }
        SyncOp::ListShell(dir) if input.is_live => {
            out.distinct_activity = push_unique_capped(&mut e.list_shell_dirs, dir);
            out.wants_load = true;
        }
        SyncOp::ShellEvent(ty, data) => {
            note_shell_active(e, ty, data, &mut out);
            let evicted = push_bounded(&mut e.events, BufferedEvent::Shell { ty: ty.to_owned(), data: data.clone(), dir: input.fallback_dir });
            note_evicted(e, evicted);
            out.wants_load = true;
        }
        SyncOp::JobEvent(ty, data) => {
            note_job_active(e, data, &mut out);
            let evicted = push_bounded(&mut e.events, BufferedEvent::Job { ty: ty.to_owned(), data: data.clone() });
            note_evicted(e, evicted);
            out.wants_load = true;
        }
        SyncOp::ListAllJobs | SyncOp::ListShell(_) | SyncOp::ForgetShells | SyncOp::ResetJobs => {}
    }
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
    if entry.list_all_jobs { (m.jobs_list_all)(s); replayed = true; }
    for sid in &entry.list_job_sessions { (m.jobs_list)(s, sid); replayed = true; }
    for dir in &entry.list_shell_dirs { (m.shells_list)(s, dir); replayed = true; }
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
        let has_live = entry.as_ref().is_some_and(|e| e.token.strong_count() > 0 && e.has_replayable());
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
