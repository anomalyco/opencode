//! Background jobs (`packages/schema/src/job.ts`, `packages/protocol/src/groups/job.ts`,
//! `packages/app/src/session/requests/{background.ts,model.ts}`): tolerant parsing for every job
//! kind (`shell`, `subagent`, `image`, `video`, `codemode`, and future unknown kinds), the
//! `merge_job_list` race merge (anomalyco/opencode#64966), and the explicit [`JobTracker`] state
//! machine that tracks live jobs across `/api/experimental/job` loads, `experimental.job.updated`
//! events, and older servers that do not expose the endpoint.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{i, s};

/// Lifecycle state of a background job (`Job.Status` in `packages/schema/src/job.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Completed,
    Error,
    Cancelled,
    /// Future status from a newer server; treated as non-running.
    Unknown(String),
}

impl JobStatus {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "error" => Self::Error,
            "cancelled" => Self::Cancelled,
            other => Self::Unknown(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
            Self::Unknown(raw) => raw.as_str(),
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }
}

/// Start and optional completion timestamps in Unix epoch milliseconds (`Job.Time`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobTime {
    pub started: i64,
    pub completed: Option<i64>,
}

/// Generic live progress reported on any running background job (`Job.Progress` in
/// `packages/schema/src/job.ts`). Compares float fields by bit pattern so [`JobInfo`] retains
/// [`Eq`] and [`JobTracker::would_change`] detects every live update.
#[derive(Clone, Debug, Default)]
pub struct JobProgress {
    pub progress: Option<f64>,
    pub total: Option<f64>,
    pub message: Option<String>,
    pub phase: Option<String>,
    pub eta_seconds: Option<f64>,
    pub previews: Vec<String>,
}

impl PartialEq for JobProgress {
    fn eq(&self, other: &Self) -> bool {
        self.progress.map(f64::to_bits) == other.progress.map(f64::to_bits)
            && self.total.map(f64::to_bits) == other.total.map(f64::to_bits)
            && self.message == other.message
            && self.phase == other.phase
            && self.eta_seconds.map(f64::to_bits) == other.eta_seconds.map(f64::to_bits)
            && self.previews == other.previews
    }
}

impl Eq for JobProgress {}

impl JobProgress {
    pub fn heap_bytes(&self) -> usize {
        self.message
            .as_ref()
            .map_or(0, String::capacity)
            .saturating_add(self.phase.as_ref().map_or(0, String::capacity))
            .saturating_add(self.previews.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(self.previews.iter().map(String::capacity).sum::<usize>())
    }
}

/// Kind-specific fields of a background job (`Job.Info` tagged union in
/// `packages/schema/src/job.ts`, including `codemode` from #64343 and `video` from #63666).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobKind {
    Shell { shell_id: String, command: String },
    Subagent { child_session_id: String, agent: String, description: String },
    Image { path: String, model: String },
    Video { path: String },
    CodeMode,
    /// Future job kind from a newer server; tolerated without dropping the job record.
    Unknown { kind: String },
}

impl JobKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Shell { .. } => "shell",
            Self::Subagent { .. } => "subagent",
            Self::Image { .. } => "image",
            Self::Video { .. } => "video",
            Self::CodeMode => "codemode",
            Self::Unknown { kind } => kind.as_str(),
        }
    }
}

/// Filter value for the `kind` query parameter on `GET /api/experimental/job`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKindFilter {
    Shell,
    Subagent,
    Image,
    Video,
    CodeMode,
}

impl JobKindFilter {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Subagent => "subagent",
            Self::Image => "image",
            Self::Video => "video",
            Self::CodeMode => "codemode",
        }
    }
}

/// Query parameters for `GET /api/experimental/job` (`Job.ListQuery`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobListQuery {
    pub session_id: Option<String>,
    pub kind: Option<JobKindFilter>,
    pub status: Option<JobStatus>,
    pub descendants: Option<bool>,
}

impl JobListQuery {
    /// Running jobs owned by `session_id` or any descendant subagent session.
    pub fn running_tree(session_id: impl Into<String>) -> Self {
        Self {
            session_id: Some(session_id.into()),
            kind: None,
            status: Some(JobStatus::Running),
            descendants: Some(true),
        }
    }
}

/// One background job reported by `GET /api/experimental/job` or `experimental.job.updated`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobInfo {
    pub id: String,
    pub session_id: String,
    pub status: JobStatus,
    pub title: Option<String>,
    pub time: JobTime,
    pub progress: Option<JobProgress>,
    pub kind: JobKind,
}

impl JobInfo {
    /// The session whose tree owns this job: for a subagent job its child session, otherwise the
    /// session that started it (`requests/background.ts` #64790).
    pub fn owner(&self) -> &str {
        match &self.kind {
            JobKind::Subagent { child_session_id, .. } if !child_session_id.is_empty() => child_session_id,
            _ => &self.session_id,
        }
    }

    pub fn is_running(&self) -> bool {
        self.status.is_running()
    }

    pub fn is_codemode(&self) -> bool {
        matches!(self.kind, JobKind::CodeMode)
    }

    /// Approximate Rust-heap bytes owned by this job's string buffers.
    pub fn heap_bytes(&self) -> usize {
        let status = match &self.status {
            JobStatus::Unknown(s) => s.capacity(),
            _ => 0,
        };
        let kind = match &self.kind {
            JobKind::Shell { shell_id, command } => shell_id.capacity().saturating_add(command.capacity()),
            JobKind::Subagent { child_session_id, agent, description } => {
                child_session_id.capacity().saturating_add(agent.capacity()).saturating_add(description.capacity())
            }
            JobKind::Image { path, model } => path.capacity().saturating_add(model.capacity()),
            JobKind::Video { path } => path.capacity(),
            JobKind::CodeMode => 0,
            JobKind::Unknown { kind } => kind.capacity(),
        };
        self.id
            .capacity()
            .saturating_add(self.session_id.capacity())
            .saturating_add(self.title.as_ref().map_or(0, String::capacity))
            .saturating_add(self.progress.as_ref().map_or(0, JobProgress::heap_bytes))
            .saturating_add(status)
            .saturating_add(kind)
    }
}

fn opt_f(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

fn opt_str(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn parse_progress(v: &Value) -> Option<JobProgress> {
    let obj = v.as_object()?;
    let progress = obj.get("progress").and_then(opt_f);
    let total = obj.get("total").and_then(opt_f);
    let message = obj.get("message").and_then(opt_str);
    let phase = obj.get("phase").and_then(opt_str);
    let eta_seconds = obj.get("etaSeconds").or_else(|| obj.get("eta_seconds")).and_then(opt_f);
    let previews = obj
        .get("previews")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if progress.is_none()
        && total.is_none()
        && message.is_none()
        && phase.is_none()
        && eta_seconds.is_none()
        && previews.is_empty()
    {
        return None;
    }
    Some(JobProgress { progress, total, message, phase, eta_seconds, previews })
}

/// Whether SSE event type `ty` is a background job update.
pub fn is_job_event(ty: &str) -> bool {
    ty == "experimental.job.updated"
}

/// Leniently parses one `Job.Info` JSON object; returns `None` only when `id` is missing or empty.
pub fn parse_job(v: &Value) -> Option<JobInfo> {
    let id = v["id"].as_str().filter(|id| !id.is_empty())?.to_owned();
    let session_id = s(&v["sessionID"]);
    let status = v["status"].as_str().map(JobStatus::parse).unwrap_or_else(|| JobStatus::Unknown(String::new()));
    let title = v["title"].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    let time = JobTime {
        started: i(&v["time"]["started"]),
        completed: opt_i(&v["time"]["completed"]),
    };
    let progress = v.get("progress").and_then(parse_progress);
    let kind = match v["kind"].as_str().unwrap_or("") {
        "shell" => JobKind::Shell { shell_id: s(&v["shellID"]), command: s(&v["command"]) },
        "subagent" => JobKind::Subagent {
            child_session_id: s(&v["childSessionID"]),
            agent: s(&v["agent"]),
            description: s(&v["description"]),
        },
        "image" => JobKind::Image { path: s(&v["path"]), model: s(&v["model"]) },
        "video" => JobKind::Video { path: s(&v["path"]) },
        "codemode" => JobKind::CodeMode,
        other => JobKind::Unknown { kind: other.to_owned() },
    };
    Some(JobInfo { id, session_id, status, title, time, progress, kind })
}

/// Parses the array returned by `GET /api/experimental/job` (`{ data: [...] }` or `[...]`).
pub fn parse_jobs(v: &Value) -> Vec<JobInfo> {
    v["data"]
        .as_array()
        .or_else(|| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(parse_job)
        .collect()
}

/// Parses an `experimental.job.updated` event's `data` payload (`{ info: Job.Info }`).
pub fn parse_job_updated(data: &Value) -> Option<JobInfo> {
    let info = data.get("info").filter(|v| v.is_object()).unwrap_or(data);
    parse_job(info)
}

fn opt_i(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))
}

/// Returns `true` when `session` equals `ancestor` or descends from `ancestor` via `parent_of`,
/// terminating safely on any parent-link cycle with no depth cap
/// (`packages/core/src/session/background.ts:101`).
pub fn in_session_tree<'a>(
    session: &str,
    ancestor: &str,
    mut parent_of: impl FnMut(&str) -> Option<&'a str>,
) -> bool {
    if session == ancestor {
        return true;
    }
    let Some(mut fast) = parent_of(session) else {
        return false;
    };
    let mut slow = fast;
    let mut advance_slow = false;
    loop {
        if fast == ancestor {
            return true;
        }
        let Some(next) = parent_of(fast) else {
            return false;
        };
        fast = next;
        if advance_slow && let Some(next_slow) = parent_of(slow) {
            slow = next_slow;
        }
        advance_slow = !advance_slow;
        if fast == slow {
            return fast == ancestor;
        }
    }
}

/// Applies `experimental.job.updated` events that arrived while `GET /api/experimental/job` was
/// in flight on top of its response, which may predate them (`mergeJobList` in
/// `packages/app/src/session/requests/background.ts`, anomalyco/opencode#64966).
pub fn merge_job_list(
    listed: impl IntoIterator<Item = JobInfo>,
    updates: &BTreeMap<String, JobInfo>,
) -> BTreeMap<String, JobInfo> {
    let mut jobs: BTreeMap<String, JobInfo> = listed
        .into_iter()
        .filter(JobInfo::is_running)
        .map(|job| (job.id.clone(), job))
        .collect();
    for (id, info) in updates {
        if info.is_running() {
            jobs.insert(id.clone(), info.clone());
        } else {
            jobs.remove(id);
        }
    }
    jobs
}

/// Request phase for [`JobTracker`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum JobLoadPhase {
    #[default]
    Idle,
    /// A `GET /api/experimental/job` call is in flight; `updates` buffers every
    /// `experimental.job.updated` event seen since it started so a stale HTTP snapshot cannot
    /// resurrect a job that already settled (`anomalyco/opencode#64966`).
    Loading {
        attempt: u64,
        session: String,
        updates: BTreeMap<String, JobInfo>,
    },
    /// This server answered 404/405/501 to `/api/experimental/job` on this connection; skip
    /// further list requests until [`JobTrackerEvent::Reset`] (reconnect or server switch).
    Unsupported,
}

/// Explicit state machine tracking running background jobs across HTTP list loads and live SSE
/// `experimental.job.updated` events (`packages/app/src/session/requests/model.ts`, #64966).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobTracker {
    running: BTreeMap<String, JobInfo>,
    phase: JobLoadPhase,
    issued: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobTrackerEvent {
    /// A session opened, or the stream reconnected while it was open.
    Opened { session: String },
    /// Live `experimental.job.updated` event.
    Updated(JobInfo),
    /// `GET /api/experimental/job` answered with jobs for `attempt`; `in_tree_ids` names existing
    /// tracked jobs whose `session_id` descends from the queried session (via [`in_session_tree`])
    /// so omitted finished jobs in that tree are removed while out-of-tree running jobs stay live.
    Listed { attempt: u64, jobs: Vec<JobInfo>, in_tree_ids: Vec<String> },
    /// `GET /api/experimental/job` answered 404/405/501 (older server without job endpoints).
    Unsupported { attempt: u64 },
    /// `GET /api/experimental/job` failed transiently (network error, timeout, missing session).
    ListFailed { attempt: u64 },
    /// Connection reconnected or active server changed: clear cached jobs and probe again.
    Reset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobTrackerEffect {
    List { attempt: u64, session: String },
}

impl JobTracker {
    pub fn running(&self) -> impl Iterator<Item = &JobInfo> {
        self.running.values()
    }

    pub fn get(&self, id: &str) -> Option<&JobInfo> {
        self.running.get(id)
    }

    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    pub fn phase(&self) -> &JobLoadPhase {
        &self.phase
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.phase, JobLoadPhase::Loading { .. })
    }

    pub fn is_unsupported(&self) -> bool {
        matches!(self.phase, JobLoadPhase::Unsupported)
    }

    /// Approximate Rust-heap bytes owned by tracked jobs and any in-flight list buffer.
    pub fn heap_bytes(&self) -> usize {
        let mut total = self.running.iter().fold(0usize, |acc, (k, j)| {
            acc.saturating_add(size_of::<(String, JobInfo)>())
                .saturating_add(k.capacity())
                .saturating_add(j.heap_bytes())
        });
        if let JobLoadPhase::Loading { session, updates, .. } = &self.phase {
            total = total.saturating_add(session.capacity());
            for (k, j) in updates {
                total = total
                    .saturating_add(size_of::<(String, JobInfo)>())
                    .saturating_add(k.capacity())
                    .saturating_add(j.heap_bytes());
            }
        }
        total
    }

    /// Returns the tracked job IDs whose `session_id` belongs to the currently loading
    /// `attempt`'s queried session tree via [`in_session_tree`].
    pub fn loading_tree_job_ids<'a>(
        &self,
        attempt: u64,
        mut parent_of: impl FnMut(&str) -> Option<&'a str>,
    ) -> Vec<String> {
        let JobLoadPhase::Loading { attempt: active, session, .. } = &self.phase else {
            return Vec::new();
        };
        if *active != attempt {
            return Vec::new();
        }
        self.running
            .values()
            .filter(|job| in_session_tree(&job.session_id, session, &mut parent_of))
            .map(|job| job.id.clone())
            .collect()
    }

    /// Whether applying `info` would mutate running state, buffer an in-flight update, or exit
    /// `Unsupported`. Lets callers avoid dirtying tracked slots on duplicate no-op events.
    pub fn would_change(&self, info: &JobInfo) -> bool {
        if !matches!(self.phase, JobLoadPhase::Idle) {
            return true;
        }
        match self.running.get(&info.id) {
            Some(prev) if info.is_running() => prev != info,
            Some(_) => true,
            None => info.is_running(),
        }
    }

    pub fn step(&mut self, event: JobTrackerEvent) -> Vec<JobTrackerEffect> {
        match event {
            JobTrackerEvent::Opened { session } => {
                if matches!(self.phase, JobLoadPhase::Unsupported) {
                    return Vec::new();
                }
                self.issued += 1;
                let attempt = self.issued;
                self.phase = JobLoadPhase::Loading { attempt, session: session.clone(), updates: BTreeMap::new() };
                vec![JobTrackerEffect::List { attempt, session }]
            }
            JobTrackerEvent::Updated(info) => {
                if matches!(self.phase, JobLoadPhase::Unsupported) {
                    self.phase = JobLoadPhase::Idle;
                }
                if let JobLoadPhase::Loading { updates, .. } = &mut self.phase {
                    updates.insert(info.id.clone(), info.clone());
                }
                if info.is_running() {
                    self.running.insert(info.id.clone(), info);
                } else {
                    self.running.remove(&info.id);
                }
                Vec::new()
            }
            JobTrackerEvent::Listed { attempt, jobs, in_tree_ids } => {
                let JobLoadPhase::Loading { attempt: active, session, updates } = &mut self.phase else {
                    return Vec::new();
                };
                if *active != attempt {
                    return Vec::new();
                }
                let queried = std::mem::take(session);
                let buffered = std::mem::take(updates);
                self.running.retain(|_, job| {
                    job.session_id != queried && !in_tree_ids.iter().any(|id| id == &job.id)
                });
                for (id, job) in merge_job_list(jobs, &buffered) {
                    self.running.insert(id, job);
                }
                for (id, info) in &buffered {
                    if !info.is_running() {
                        self.running.remove(id);
                    }
                }
                self.phase = JobLoadPhase::Idle;
                Vec::new()
            }
            JobTrackerEvent::Unsupported { attempt } => {
                if matches!(self.phase, JobLoadPhase::Loading { attempt: active, .. } if active == attempt) {
                    self.running.clear();
                    self.phase = JobLoadPhase::Unsupported;
                }
                Vec::new()
            }
            JobTrackerEvent::ListFailed { attempt } => {
                if matches!(self.phase, JobLoadPhase::Loading { attempt: active, .. } if active == attempt) {
                    self.phase = JobLoadPhase::Idle;
                }
                Vec::new()
            }
            JobTrackerEvent::Reset => {
                self.running.clear();
                self.phase = JobLoadPhase::Idle;
                Vec::new()
            }
        }
    }
}
