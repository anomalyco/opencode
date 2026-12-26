//! The family tree of subagent and Code Mode sessions, shared by the child
//! view's chrome, the session popup (`Subagents · Shell · Scripts/Jobs · Terminals`), and the permission and form docks.
//!
//! Everything here reads metadata only: session infos, statuses, jobs and the per-location asks. Nothing reads a
//! transcript of a session the user did not open.

pub mod chrome;
pub mod popup;
mod title;
mod tree;

use std::collections::HashSet;

use opencode_api::generated::{
    JobCodeMode, JobInfo, JobStatus, ModelRef, SessionInfo, SessionInfoOutcome, SessionInterruptInput,
    SessionMessageShellStatus,
};
use opencode_store::{SessionStatus, State};
use regex::Regex;
use std::sync::LazyLock;

use crate::prelude::*;

static AGENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@([A-Za-z0-9_]+) subagent").expect("valid regex"));

/// A session's state, as every surface draws it. Only `!`, `?` and `✕` propagate to ancestors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Permission,
    Question,
    Failed,
    Working,
    Idle,
    Interrupted,
    Done,
}

impl Glyph {
    pub fn symbol(self) -> &'static str {
        match self {
            Glyph::Permission => "!",
            Glyph::Question => "?",
            Glyph::Failed => "✕",
            Glyph::Working => "⠖",
            Glyph::Idle => "◌",
            Glyph::Interrupted => "■",
            Glyph::Done => "✓",
        }
    }

    pub fn attention(self) -> bool {
        matches!(self, Glyph::Permission | Glyph::Question)
    }

    pub fn color(self, theme: &Theme) -> Color {
        match self {
            Glyph::Permission | Glyph::Question => theme.text.feedback.warning.base,
            Glyph::Failed => theme.text.feedback.error.base,
            Glyph::Working => theme.text.base,
            Glyph::Done => theme.text.feedback.success.base,
            Glyph::Idle | Glyph::Interrupted => theme.text.muted,
        }
    }
}

/// The marker Code Mode's `agent()` and `agent.start()` write on the child they start.
pub struct Marker {
    pub run: Option<String>,
    pub worker: bool,
    pub closed: bool,
}

pub fn marker(info: &SessionInfo) -> Option<Marker> {
    let entry = info.metadata.as_ref()?.get("codemodeAgent")?.as_object()?;
    if entry.get("childID")?.as_str()? != info.id.as_str() {
        return None;
    }
    Some(Marker {
        run: entry.get("runID").and_then(Value::as_str).filter(|run| !run.is_empty()).map(str::to_owned),
        worker: entry.get("kind").and_then(Value::as_str) != Some("agent"),
        closed: entry.get("closed").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// One read of a family: each loaded session's children, oldest first, and the sessions running a job of their own.
pub struct Family<'a> {
    pub root: &'a str,
    pub children: HashMap<&'a str, Vec<&'a SessionInfo>>,
    scripts: HashMap<&'a str, Vec<&'a JobCodeMode>>,
    owners: HashSet<&'a str>,
    /// The subagents running whose sessions no loaded info places yet, each with the session that started it.
    unplaced: Vec<(&'a str, &'a str)>,
}

impl<'a> Family<'a> {
    pub fn read(state: &'a State, id: &'a SessionID) -> Self {
        let root = state.root(id);
        let mut children: HashMap<&str, Vec<&SessionInfo>> = HashMap::new();
        for info in state.family(id).iter().filter_map(|member| state.session(member)) {
            if let Some(parent) = &info.parent_id {
                children.entry(parent.as_str()).or_default().push(info);
            }
        }
        for list in children.values_mut() {
            list.sort_by(|a, b| a.time.created.total_cmp(&b.time.created).then_with(|| a.id.0.cmp(&b.id.0)));
            list.dedup_by(|a, b| a.id == b.id);
        }
        // The root's job tree, once: a subagent job is its child's work, any other job its owner's. A background shell
        // is nobody's: a finished subagent that leaves one running is done, not working forever.
        let jobs = state.jobs(&SessionID(root.to_owned()));
        let owners = jobs
            .iter()
            .copied()
            .filter_map(|job| match job {
                JobInfo::Subagent(job) => Some(job.child_session_id.as_str()),
                JobInfo::Shell(_) => None,
                _ => Some(job.session_id()),
            })
            .collect();
        let mut scripts: HashMap<&'a str, Vec<&'a JobCodeMode>> = HashMap::new();
        for job in jobs.iter().copied() {
            if let JobInfo::Codemode(job) = job
                && job.status == JobStatus::Running
            {
                scripts.entry(job.session_id.as_str()).or_default().push(job);
            }
        }
        for list in scripts.values_mut() {
            list.sort_by(|a, b| a.time.started.total_cmp(&b.time.started).then_with(|| a.id.cmp(&b.id)));
            list.dedup_by(|a, b| a.id == b.id);
        }
        let unplaced = jobs
            .iter()
            .copied()
            .filter_map(|job| match job {
                JobInfo::Subagent(job) => Some((job.child_session_id.as_str(), job.session_id.as_str())),
                _ => None,
            })
            .collect();
        Self { root, children, scripts, owners, unplaced }
    }

    pub fn children(&self, id: &str) -> &[&'a SessionInfo] {
        self.children.get(id).map_or(&[], Vec::as_slice)
    }

    pub fn scripts(&self, id: &str) -> &[&'a JobCodeMode] {
        self.scripts.get(id).map_or(&[], Vec::as_slice)
    }

    /// Every known session below `id`, breadth first; a `parentID` cycle ends the walk.
    pub fn subtree(&self, id: &str) -> Vec<&'a str> {
        let mut out: Vec<&'a str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::from([id]);
        let mut queue: std::collections::VecDeque<&'a str> =
            self.children(id).iter().map(|child| child.id.as_str()).collect();
        while let Some(current) = queue.pop_front() {
            if seen.insert(current) {
                out.push(current);
                queue.extend(self.children(current).iter().map(|child| child.id.as_str()));
            }
        }
        out
    }

    /// Running itself, or running a job of its own (a script, the subagent it is), though not a background shell.
    pub fn working(&self, state: &State, id: &str) -> bool {
        state.status(id) == SessionStatus::Running || self.owners.contains(id)
    }

    /// The session's own state, without its descendants.
    pub fn glyph(&self, state: &State, info: &SessionInfo) -> Glyph {
        let id = info.id.as_str();
        if !state.permissions(id).is_empty() {
            return Glyph::Permission;
        }
        if !state.forms(id, None).is_empty() {
            return Glyph::Question;
        }
        if self.working(state, id) {
            return Glyph::Working;
        }
        let idle_worker = marker(info).is_some_and(|marker| marker.worker && !marker.closed)
            && info.parent_id.as_ref().is_some_and(|parent| self.working(state, parent.as_str()));
        match info.outcome {
            Some(SessionInfoOutcome::Failed) => Glyph::Failed,
            Some(SessionInfoOutcome::Interrupted) => Glyph::Interrupted,
            _ if idle_worker => Glyph::Idle,
            _ => Glyph::Done,
        }
    }

    /// The sessions working below `id`, which a stop of `id` stops too.
    pub fn working_below(&self, state: &State, id: &str) -> usize {
        self.subtree(id).into_iter().filter(|member| self.working(state, member)).count()
    }

    /// Every agent working below `id`, at any depth (`N agents`): [`Self::working_below`], and once each the subagents
    /// started there whose sessions are not loaded yet, which no loaded session counts.
    pub fn agents_below(&self, state: &State, id: &str) -> usize {
        let subtree = self.subtree(id);
        let working = subtree.iter().filter(|member| self.working(state, member)).count();
        let mut inside: HashSet<&str> = subtree.into_iter().chain([id]).collect();
        let known = inside.len();
        // A subagent an unloaded one started is inside too, so each one placed may place another.
        let mut unplaced = self.unplaced.clone();
        while let Some(at) = unplaced.iter().position(|(_, starter)| inside.contains(starter)) {
            inside.insert(unplaced.swap_remove(at).0);
        }
        working + inside.len() - known
    }

    /// The siblings of a child, oldest first, and its position among them.
    pub fn siblings(&self, state: &State, id: &SessionID) -> (Vec<SessionID>, usize) {
        let Some(parent) = state.session(id).and_then(|info| info.parent_id.as_ref()) else { return (Vec::new(), 0) };
        let list: Vec<SessionID> = self.children(parent.as_str()).iter().map(|info| info.id.clone()).collect();
        let index = list.iter().position(|sibling| sibling == id).unwrap_or(0);
        (list, index)
    }
}

/// The work running in the background of a session, as its prompt footer and Quiet's live line count it: every agent
/// working below it (`N agents`), its running shells, and the scripts and image/video jobs it runs itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Busy {
    pub agents: usize,
    pub scripts: usize,
    pub shells: usize,
    pub images: usize,
    pub videos: usize,
}

impl Busy {
    pub fn read(state: &State, id: &SessionID) -> Self {
        let jobs = state.jobs(id);
        let (scripts, images, videos) = crate::plugins::host::listed_job_counts(&jobs, id);
        Self {
            agents: Family::read(state, id).agents_below(state, id.as_str()),
            scripts,
            shells: state
                .session_shells(id)
                .into_iter()
                .filter(|shell| shell.info.status == SessionMessageShellStatus::Running)
                .count(),
            images,
            videos,
        }
    }

    pub fn any(self) -> bool {
        self.agents + self.scripts + self.shells + self.images + self.videos > 0
    }

    /// One pill for the most pressing live work, and the popup tab it opens: subagents (`3 agents`), else background
    /// jobs (scripts, images, videos, or `jobs` when mixed), else shells.
    pub fn pill(self) -> Option<(String, &'static str)> {
        let plural = |count: usize, what: &str| format!("{count} {what}{}", if count == 1 { "" } else { "s" });
        match (self.agents, self.scripts, self.images, self.videos, self.shells) {
            (1.., _, _, _, _) => Some((agents(self.agents), "subagents")),
            (0, 1.., 0, 0, _) => Some((plural(self.scripts, "script"), "jobs")),
            (0, 0, 1.., 0, _) => Some((plural(self.images, "image"), "jobs")),
            (0, 0, 0, 1.., _) => Some((plural(self.videos, "video"), "jobs")),
            (0, s, i, v, _) if s > 0 || i > 0 || v > 0 => {
                Some((plural(s.saturating_add(i).saturating_add(v), "job"), "jobs"))
            }
            (0, 0, 0, 0, 1..) => Some((plural(self.shells, "shell"), "shell")),
            _ => None,
        }
    }
}

/// `id` and every known session below it (the viewed session first).
pub fn subtree(state: &State, id: &SessionID) -> Vec<SessionID> {
    let family = Family::read(state, id);
    std::iter::once(id.clone())
        .chain(family.subtree(id.as_str()).into_iter().map(|id| SessionID(id.to_owned())))
        .collect()
}

/// Whether `id` is `root` or a known session below it. No chain below `root` is longer than its family, so a
/// `parentID` cycle ends the walk there.
pub fn within(state: &State, root: &SessionID, id: &str) -> bool {
    let parent = |id: &str| state.session(id)?.parent_id.as_ref().map(SessionID::as_str);
    let steps = state.family(root).len().max(1);
    std::iter::successors(Some(id), |id| parent(id)).take(steps).any(|id| id == root.as_str())
}

/// The loaded ancestors of `id`, its parent first.
pub fn ancestors<'a>(state: &'a State, id: &SessionID) -> Vec<&'a SessionInfo> {
    let mut out: Vec<&SessionInfo> = Vec::new();
    let mut current = state.session(id).and_then(|info| info.parent_id.as_ref());
    while let Some(info) = current.and_then(|parent| state.session(parent)) {
        if info.id == *id || out.iter().any(|seen| seen.id == info.id) {
            break;
        }
        out.push(info);
        current = info.parent_id.as_ref();
    }
    out
}

/// Where an ask from below the viewed session came from: `Explore · Parent… › Title`.
pub fn origin(state: &State, viewed: &SessionID, asker: &SessionID) -> Option<String> {
    if asker == viewed {
        return None;
    }
    let info = state.session(asker)?;
    let mut crumbs = vec![title(info)];
    if let Some(parent) = ancestors(state, asker).into_iter().next().filter(|parent| parent.id != *viewed) {
        crumbs.insert(0, cut(&title(parent), 20));
    }
    Some(format!("{} · {}", agent(info), crumbs.join(" › ")))
}

/// The agent's display name: the session's agent, else the legacy `@agent subagent` title marker.
pub fn agent(info: &SessionInfo) -> String {
    let title = crate::dialogs::session_list::title(info);
    match (&info.agent, AGENT.captures(&title)) {
        (Some(agent), _) => opencode_tui_ui::tool_info::titlecase(&agent.0),
        (None, Some(found)) => opencode_tui_ui::tool_info::titlecase(&found[1]),
        (None, None) => "Subagent".to_owned(),
    }
}

/// The session's title without the legacy `(@agent subagent)` marker.
pub fn title(info: &SessionInfo) -> String {
    let title = crate::dialogs::session_list::title(info);
    let Some(found) = AGENT.captures(&title) else { return title };
    let stripped = title.replacen(&found[0], "", 1).replace("()", "").trim().to_owned();
    if stripped.is_empty() { title } else { stripped }
}

/// The catalog's model names by provider and model, read once per rebuild instead of a scan per row.
pub type Names = HashMap<(String, String), String>;

pub fn names(tui: &Tui) -> Names {
    tui.local.models(|models| {
        models.iter().map(|model| ((model.provider_id.to_string(), model.id.clone()), model.name.clone())).collect()
    })
}

/// How the prompt names a model (`prompt/metadata.rs`): the model's display name, its provider's, and the variant as
/// stored (`xhigh`), each shown apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub model: String,
    pub provider: String,
    pub variant: Option<String>,
}

/// The catalog's names for `model`, else its IDs. Each lookup is a read of its own, so not inside another.
pub fn identity(tui: &Tui, model: &ModelRef) -> Identity {
    let name = tui.local.models(|models| {
        let found = models.iter().find(|info| info.provider_id == model.provider_id && info.id == model.id);
        found.map(|info| info.name.clone())
    });
    let provider = tui.local.providers(|providers| {
        providers.iter().find(|info| info.id == model.provider_id).map(|info| info.name.clone())
    });
    Identity {
        model: name.unwrap_or_else(|| model.id.clone()),
        provider: provider.unwrap_or_else(|| model.provider_id.to_string()),
        variant: variant(model),
    }
}

/// The variant as stored, unless it is the default.
pub fn variant(model: &ModelRef) -> Option<String> {
    model.variant.clone().filter(|variant| !variant.is_empty() && variant != "default")
}

/// Seconds as `0:33`, `12:04` or `1:02:03`.
pub fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (hours, minutes, seconds) = (total / 3600, (total / 60) % 60, total % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

pub fn now() -> f64 {
    crate::dialogs::session_list::now_ms()
}

/// How long a settled session worked, in whole seconds: from creation to its last idle.
pub fn worked(info: &SessionInfo) -> u64 {
    ((info.time.idle.unwrap_or(info.time.updated) - info.time.created) / 1000.0).max(0.0) as u64
}

/// When a working session's clock starts, in milliseconds.
pub fn started(info: &SessionInfo) -> f64 {
    info.time.busy.unwrap_or(info.time.created)
}

/// Cuts `text` to `width` cells at its end, with an ellipsis.
pub fn cut(text: &str, width: usize) -> String {
    if self::width(text) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let next = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        if used + next + 1 > width {
            break;
        }
        used += next;
        out.push(character);
    }
    if width > 0 {
        out.push('…');
    }
    out
}

pub fn width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

/// Stops `id` and everything running below it, deepest first (HTTP interrupt does not cascade), and cancels their
/// jobs. Returns how many sessions below it were working, the `+ N below` the arming said.
pub fn stop_tree(tui: &Tui, id: &SessionID) -> usize {
    let (running, below, cancels) = tui.data.read(|state| {
        let family = Family::read(state, id);
        let scope: Vec<&str> = std::iter::once(id.as_str()).chain(family.subtree(id.as_str())).collect();
        let mut running: Vec<(usize, SessionID)> = scope
            .iter()
            .filter(|member| state.status(*member) == SessionStatus::Running)
            .map(|member| (ancestors(state, &SessionID((*member).to_owned())).len(), SessionID((*member).to_owned())))
            .collect();
        running.sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
        let jobs = state.jobs(&SessionID(family.root.to_owned()));
        let cancels: Vec<String> = jobs
            .iter()
            .filter(|job| {
                let owner = match job {
                    JobInfo::Subagent(job) => job.child_session_id.as_str(),
                    _ => job.session_id(),
                };
                scope.contains(&owner)
            })
            .map(|job| job.id().to_owned())
            .collect();
        (running.into_iter().map(|(_, id)| id).collect::<Vec<_>>(), family.working_below(state, id.as_str()), cancels)
    });
    let client = tui.data.client().clone();
    let cancels: Vec<_> = cancels.iter().map(|job| tui.data.job_cancel(job)).collect();
    tui.app.runtime().spawn(async move {
        for session in running {
            let input = SessionInterruptInput { session_id: session, resume: None };
            if let Err(error) = client.session_interrupt(&input).await {
                log::warn!("failed to interrupt a subagent: {error}");
            }
        }
        for cancel in cancels {
            if let Err(error) = cancel.await {
                log::warn!("failed to cancel a subagent's job: {error}");
            }
        }
    });
    below
}

/// `1 agent`, `21 agents`, as the prompt footer and Quiet's line word them too.
pub fn agents(count: usize) -> String {
    format!("{count} agent{}", if count == 1 { "" } else { "s" })
}

/// Lists once the children of each working session below `id` (bounded per call), as the session opens and as each
/// starts, so the agents a coordinator or a deeper session's script starts count in the footer and Quiet's line before
/// the popup opens. Metadata only, as [`discover`]; the children's own new children arrive as they are created.
pub fn discover_working(tui: &Tui, id: &SessionID, done: &RefCell<HashSet<SessionID>>) {
    let working: Vec<SessionID> = tui.data.read(|state| {
        let family = Family::read(state, id);
        let done = done.borrow();
        family
            .subtree(id.as_str())
            .into_iter()
            .filter_map(|member| state.session(member))
            .filter(|info| !done.contains(&info.id) && family.working(state, info.id.as_str()))
            .take(16)
            .map(|info| info.id.clone())
            .collect()
    });
    discover(tui, working, done);
}

/// Lists the children of each session in `ids` once per popup, so a grandchild shows before its parent was opened.
/// Metadata only: `session_sync(id, true)` reads the info and the direct children, never messages.
pub fn discover(tui: &Tui, ids: impl IntoIterator<Item = SessionID>, done: &RefCell<HashSet<SessionID>>) {
    for id in ids {
        if done.borrow_mut().insert(id.clone()) {
            crate::routes::session::form::quiet(tui, tui.data.session_sync(&id, true));
        }
    }
}
