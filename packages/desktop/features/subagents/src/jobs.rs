//! The server's running background jobs (`packages/app/src/session/requests/model.ts`,
//! `packages/app/src/session/requests/background.ts`, anomalyco/opencode#64790, #64966).
//!
//! Uses `opencode_kit::model::JobTracker` per server scope so in-flight `experimental.job.updated`
//! events merge over late HTTP list responses (`merge_job_list`), older servers returning
//! 404/405/501 cache `JobLoadPhase::Unsupported` until reconnect, and multi-server switches never
//! bleed jobs or capability state across servers.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_kit::model::{
    JobInfo, JobKind, JobListScope, JobProgress, JobStatus, JobTracker, JobTrackerEffect, JobTrackerEvent, Message, Part, ToolStatus,
    is_job_event, parse_job_updated,
};
use serde_json::Value;

use crate::activity::{Event as ActivityEvent, MediaCount, ScriptEndStatus, ScriptPhase};
use crate::shells::{JobListReply, SubagentJob, SubagentRequest};
use crate::{SubagentsHost, ancestors};

/// A background Code Mode script of the open session, for the activity list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    /// Its job's id.
    pub id: String,
    /// The session that started it.
    pub session: String,
    /// The first non-blank line of its `execute` call's `code`, or its job id.
    pub label: String,
    pub started: i64,
}

/// Active server's job tracker (read-only).
pub fn tracker(host: &dyn SubagentsHost) -> Option<&JobTracker> {
    host.shells().jobs.get(host.server_scope())
}

fn step_tracker(host: &mut dyn SubagentsHost, event: JobTrackerEvent) -> Vec<JobTrackerEffect> {
    let scope = host.server_scope().to_owned();
    let tracker = host.shells_mut().jobs.entry(scope).or_default();
    let before = tracker.working_version();
    let effects = tracker.step(event);
    if tracker.working_version() != before {
        host.working_jobs_changed();
    }
    effects
}

fn run_effect(host: &mut dyn SubagentsHost, effect: JobTrackerEffect) {
    match effect {
        JobTrackerEffect::List { attempt, scope } => host.spawn_shell_request(SubagentJob::Server {
            request: SubagentRequest::ListJobs { attempt, scope },
            sync_if_headless: true,
        }),
    }
}

fn dispatch(host: &mut dyn SubagentsHost, event: JobTrackerEvent) {
    for effect in step_tracker(host, event) {
        run_effect(host, effect);
    }
}

fn open(host: &mut dyn SubagentsHost, scope: JobListScope) {
    if host.is_live() && tracker(host).is_none_or(|t| t.can_list(&scope)) {
        dispatch(host, JobTrackerEvent::Opened { scope });
    }
}

/// Hydrate the server once per connection, even when no session is open.
pub fn list_all(host: &mut dyn SubagentsHost) {
    open(host, JobListScope::All);
}

/// Seed the active server's job tracker from a server-wide snapshot captured before this feature
/// chunk loaded, keeping tracker transitions behind [`SubagentsHost`].
#[doc(hidden)]
pub fn seed_all(host: &mut dyn SubagentsHost, jobs: Vec<JobInfo>) {
    if !host.is_live() || tracker(host).is_some_and(|t| !t.can_list(&JobListScope::All)) {
        return;
    }
    let mut pending = Some(jobs);
    for effect in step_tracker(host, JobTrackerEvent::Opened { scope: JobListScope::All }) {
        match effect {
            JobTrackerEffect::List { attempt, scope: JobListScope::All } => {
                if let Some(seeded) = pending.take() {
                    listed(host, attempt, JobListReply::Supported(seeded));
                } else {
                    run_effect(host, JobTrackerEffect::List { attempt, scope: JobListScope::All });
                }
            }
            other => run_effect(host, other),
        }
    }
}

/// Refresh a session tree when it opens or a subagent stops.
pub fn list(host: &mut dyn SubagentsHost, session: &str) {
    if !session.is_empty() {
        open(host, JobListScope::Tree(session.to_owned()));
    }
}

/// Clears the active server's cached jobs and `Unsupported` state on reconnect so a restarted
/// or upgraded server is probed afresh.
pub fn reset(host: &mut dyn SubagentsHost) {
    if tracker(host).is_some() {
        dispatch(host, JobTrackerEvent::Reset);
    }
}

/// Applies one `experimental.job.updated` SSE event; returns whether tracked job state changed.
pub fn event(host: &mut dyn SubagentsHost, ty: &str, data: &Value) -> bool {
    if !is_job_event(ty) {
        return false;
    }
    let Some(info) = parse_job_updated(data) else { return false };
    // The terminal job update may be the only evidence of exit after an abort.
    let retired = !info.is_running() && matches!(&info.kind, opencode_kit::model::JobKind::Shell { shell_id, .. }
        if crate::shells::retire(host, shell_id));
    let changes = tracker(host).map_or_else(|| info.is_running(), |t| t.would_change(&info));
    if !changes {
        return retired;
    }
    let terminal = (!info.is_running() && info.is_codemode()).then(|| {
        let status = match info.status {
            JobStatus::Completed => ScriptEndStatus::Completed,
            JobStatus::Error => ScriptEndStatus::Failed,
            JobStatus::Cancelled | JobStatus::Running | JobStatus::Unknown(_) => ScriptEndStatus::Stopped,
        };
        (info.id.clone(), status, info.time.completed.unwrap_or_else(|| host.now_ms()))
    });
    dispatch(host, JobTrackerEvent::Updated(info));
    if let Some((id, status, completed)) = terminal
        && host.shells().activity.shown_script().is_some_and(|(sc, phase, ..)| sc.id == id && phase == ScriptPhase::Running)
    {
        crate::shells::dispatch(host, ActivityEvent::ScriptEnded { id, status, completed });
    }
    true
}

/// Applies the reply to `SubagentRequest::ListJobs`.
pub(crate) fn listed(host: &mut dyn SubagentsHost, attempt: u64, reply: JobListReply) {
    let event = match reply {
        JobListReply::Supported(jobs) => {
            let in_tree_ids = tracker(host).map_or_else(Vec::new, |t| {
                t.loading_tree_job_ids(attempt, |id| {
                    host.session_info(id).and_then(|info| info.parent.as_deref())
                })
            });
            JobTrackerEvent::Listed { attempt, jobs, in_tree_ids }
        }
        JobListReply::Unsupported => JobTrackerEvent::Unsupported { attempt },
        JobListReply::Failed => JobTrackerEvent::ListFailed { attempt },
    };
    dispatch(host, event);
}

/// Running jobs on the active server.
pub fn running(host: &dyn SubagentsHost) -> impl Iterator<Item = &JobInfo> {
    tracker(host).into_iter().flat_map(JobTracker::running)
}

/// Running jobs in `session`'s tree: its own and those of every descendant session.
pub fn owned_by<'a>(host: &'a dyn SubagentsHost, session: &'a str) -> impl Iterator<Item = &'a JobInfo> + 'a {
    running(host).filter(move |j| ancestors(host, j.owner()).take(32).any(|a| a == session))
}

#[derive(Clone)]
struct CachedScriptCall {
    mi: usize,
    pi: usize,
    job_id: String,
    label: Option<String>,
}

rune::tls::thread_local! {
    static SCRIPT_CALLS: RefCell<Option<crate::cache::TranscriptScanCache<CachedScriptCall>>> =
        const { RefCell::new(None) };
    static SCRIPT_CALLS_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_script_calls_on_rest() {
    let dropped = SCRIPT_CALLS
        .try_with(|c| c.try_borrow_mut().ok().and_then(|mut cache| cache.take()))
        .ok()
        .flatten();
    drop(dropped);
}

#[inline]
fn ensure_script_calls_rest_hook() {
    SCRIPT_CALLS_REST_REGISTERED
        .try_with(|registered| {
            if !registered.replace(true) {
                rune::register_thread_rest_hook(clear_script_calls_on_rest);
            }
        })
        .ok();
}

fn scan_script_calls(messages: &[Message], from: usize, out: &mut Vec<CachedScriptCall>) {
    for (offset, m) in messages[from..].iter().enumerate() {
        let Message::Assistant(a) = m else { continue };
        let mi = from + offset;
        for (pi, p) in a.parts.iter().enumerate() {
            if let Part::Tool(t) = p
                && t.status == ToolStatus::Completed
                && t.name == "execute"
                && let Some(job) = t.payload.summary().job_id_str()
            {
                out.push(CachedScriptCall {
                    mi,
                    pi,
                    job_id: job.to_owned(),
                    label: t.payload.summary().input.code_first_line().map(str::to_owned),
                });
            }
        }
    }
}

fn script_calls_for(host: &dyn SubagentsHost, id: &str) -> Rc<[CachedScriptCall]> {
    ensure_script_calls_rest_hook();
    SCRIPT_CALLS.with_borrow_mut(|c| {
        c.get_or_insert_with(crate::cache::TranscriptScanCache::new)
            .scan(host, id, |c| c.mi, scan_script_calls)
    })
}

/// The open session's own Code Mode scripts running in the background, oldest first
/// (`requests/background.ts`'s `scripts`). Each completed `execute` call carrying `metadata.jobID`
/// names the job by the first non-blank line of `input.code`.
pub fn scripts(host: &dyn SubagentsHost, id: &str) -> Vec<Script> {
    let running: Vec<&JobInfo> = running(host).filter(|j| j.is_codemode() && j.session_id == id).collect();
    if running.is_empty() {
        return Vec::new();
    }
    let calls = script_calls_for(host, id);
    // Every script runs as a job, so one still in the foreground only counts once its `execute`
    // call has ended with the job's id (opencode#65303).
    let mut out: Vec<Script> = running
        .into_iter()
        .filter_map(|j| {
            let call = calls.iter().rfind(|c| c.job_id == j.id)?;
            Some(Script {
                id: j.id.clone(),
                session: id.to_owned(),
                label: call.label.as_deref().map_or_else(|| j.id.clone(), str::to_owned),
                started: j.time.started,
            })
        })
        .collect();
    out.sort_unstable_by(|a, b| (a.started, &a.id).cmp(&(b.started, &b.id)));
    out
}

/// What a running media job makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

/// A running image or video generation of the open session, for the activity list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Media {
    /// Its job's id.
    pub id: String,
    pub kind: MediaKind,
    /// The output file's name.
    pub file: String,
    /// The model, when the job names one (image jobs do).
    pub model: Option<String>,
    /// The share done ("42%") when the job reports one, else the step it names.
    pub progress: Option<String>,
    pub started: i64,
}

/// The open session's running image and video generations, oldest first. These jobs can
/// outlive the Code Mode script that started them.
pub fn media(host: &dyn SubagentsHost, id: &str) -> Vec<Media> {
    let mut out: Vec<Media> = running(host)
        .filter(|j| j.session_id == id)
        .filter_map(|j| {
            let (kind, path, model) = match &j.kind {
                JobKind::Image { path, model } => (MediaKind::Image, path, (!model.is_empty()).then(|| model.clone())),
                JobKind::Video { path } => (MediaKind::Video, path, None),
                _ => return None,
            };
            // The path may come from another machine, so either separator ends the directory.
            let file = path.rsplit(['/', '\\']).next().filter(|name| !name.is_empty()).unwrap_or(path).to_owned();
            Some(Media { id: j.id.clone(), kind, file, model, progress: j.progress.as_ref().and_then(progress_label), started: j.time.started })
        })
        .collect();
    out.sort_by(|a, b| (a.started, &a.id).cmp(&(b.started, &b.id)));
    out
}

/// How many of `media` are images and how many videos, for the capsule's count.
pub fn media_count(media: &[Media]) -> MediaCount {
    let images = media.iter().filter(|m| m.kind == MediaKind::Image).count();
    MediaCount { images, videos: media.len() - images }
}

fn progress_label(progress: &JobProgress) -> Option<String> {
    let Some(done) = progress.progress else { return progress.message.clone().or_else(|| progress.phase.clone()) };
    let share = match progress.total {
        Some(total) if total > 0.0 => done / total,
        _ => done,
    };
    Some(format!("{}%", (share.clamp(0.0, 1.0) * 100.0).round() as i64))
}
const MAX_SCRIPT_PREVIEW_BYTES: usize = 8192;

/// Materializes the initiating `execute` call's `code` for background script `job_id` on demand
/// (only when its activity row is opened), normalized and bounded for the detail popover.
pub fn script_code(host: &dyn SubagentsHost, session: &str, job_id: &str) -> Option<String> {
    let calls = script_calls_for(host, session);
    let call = calls.iter().rev().find(|c| c.job_id == job_id)?;
    let t = host.transcript(session)?;
    let Message::Assistant(a) = t.messages.get(call.mi)? else { return None };
    let Part::Tool(tool) = a.parts.get(call.pi)? else { return None };
    let input = tool.payload.input();
    let raw = input["code"].as_str()?;
    Some(format_script_preview(raw))
}

fn format_script_preview(raw: &str) -> String {
    let trimmed = raw.trim_end();
    let prefix = &trimmed[..trimmed.floor_char_boundary(MAX_SCRIPT_PREVIEW_BYTES.saturating_mul(2))];
    let mut was_truncated = trimmed.len() > prefix.len();
    let normalized = normalize_script_prefix(prefix);
    let lines: Vec<&str> = normalized.trim_end().lines().skip_while(|l| l.trim().is_empty()).collect();
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|b| *b == b' ').count())
        .min()
        .unwrap_or(0);
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let stripped = if line.trim().is_empty() {
            ""
        } else {
            line.get(indent..).unwrap_or(line).trim_end()
        };
        out.push_str(stripped);
        if out.len() > MAX_SCRIPT_PREVIEW_BYTES {
            out.truncate(out.floor_char_boundary(MAX_SCRIPT_PREVIEW_BYTES));
            was_truncated = true;
            break;
        }
    }
    if was_truncated {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('…');
    }
    out
}

fn normalize_script_prefix(prefix: &str) -> String {
    let bytes = prefix.as_bytes();
    let mut out = String::with_capacity(prefix.len());
    let (mut run, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                if run < i {
                    out.push_str(&prefix[run..i]);
                }
                out.push('\n');
                i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
                run = i;
            }
            b'\t' => {
                if run < i {
                    out.push_str(&prefix[run..i]);
                }
                out.push_str("  ");
                i += 1;
                run = i;
            }
            _ => i += 1,
        }
    }
    if run < bytes.len() {
        out.push_str(&prefix[run..]);
    }
    out
}

/// First non-blank line of a script, trimmed.
pub fn first_line(code: Option<&str>) -> Option<String> {
    code?.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned)
}

/// Commands of running shells inside a foreground `execute` call's `metadata.toolCalls`
/// (`executeShellCommands` in `requests/background.ts`).
pub fn script_shell_commands(payload: &opencode_kit::model::ToolPayload) -> Vec<&str> {
    payload
        .summary()
        .execute()
        .map(|e| e.running_shell_commands.iter().map(AsRef::as_ref).collect())
        .unwrap_or_default()
}
