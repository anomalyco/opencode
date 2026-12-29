//! A step's failure and retry, and the session's notices (agent, model or variant switched,
//! moved, instructions updated, continuing after a restart), as OpenCode's message updater
//! records them: parsed from messages and kept current by their `session.*` events.

use std::sync::Arc;

use serde_json::Value;

use super::{Message, ModelRef, Transcript, intern_model, s};

/// A step's structured error (`Session.StructuredError`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepError {
    /// Its `type`, such as `provider.free-limit`.
    pub kind: String,
    pub message: String,
    /// The HTTP status the provider answered with (100–599), as `status` carries it: Console's
    /// 402 means the workspace is out of credits.
    pub status: Option<u16>,
    /// How long the provider asked to wait, from when the failure was recorded.
    pub retry_after_ms: Option<i64>,
    /// The provider's response body.
    pub body: Option<String>,
}

impl StepError {
    pub fn parse(v: &Value) -> Option<StepError> {
        let message = v["message"].as_str()?;
        Some(StepError {
            kind: s(&v["type"]),
            message: message.to_owned(),
            status: v["status"].as_u64().filter(|n| (100..=599).contains(n)).map(|n| n as u16),
            retry_after_ms: v["retryAfterMs"].as_i64().or_else(|| {
                v["retryAfterMs"].as_f64().filter(|x| x.is_finite() && *x >= 0.0).map(|x| x as i64)
            }),
            body: v["response"]["body"].as_str().map(str::to_owned),
        })
    }
}

/// The server is about to try a failed step again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Retry {
    pub attempt: u32,
    /// When, in epoch milliseconds.
    pub at: i64,
    /// What failed.
    pub message: String,
}

impl Retry {
    pub fn parse(v: &Value) -> Option<Retry> {
        let attempt = v["attempt"].as_u64()? as u32;
        // JSON numbers from a JavaScript clock can carry a fraction (`Date.now() + delay` in
        // floating point): read either, or the countdown never ticks.
        let at = v["at"].as_i64().or_else(|| v["at"].as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64)).unwrap_or(0);
        Some(Retry { attempt, at, message: s(&v["error"]["message"]) })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub id: String,
    pub kind: NoticeKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NoticeKind {
    Agent { agent: String, previous: Option<String> },
    Model { model: Arc<ModelRef>, previous: Option<Arc<ModelRef>> },
    /// The session's working directory changed.
    Moved { directory: String, previous: Option<String> },
    /// Instruction files changed, by their sources.
    Instructions { sources: Vec<String> },
    Restart,
    /// A background shell or subagent came back (`Shell finished`, `Explore failed`).
    Finished(Finished),
    /// A background tool report, linked to the initiating call by its job ID. `script`: a
    /// finished background Code Mode script's outcome (`source == "codemode"`,
    /// anomalyco/opencode#64741). `required`: true when the job errored (`timelineNoticeRequired`).
    /// `body`: trimmed report output/error for a finished Code Mode script (bounded at
    /// `MAX_JOB_BODY_BYTES`; stays smaller than `Finished` so `size_of::<NoticeKind>()` is unchanged).
    Job { id: String, description: String, script: Option<Outcome>, required: bool, body: Option<Box<str>> },
    Text(String),
    External(Arc<super::ExternalInput>),
    /// The run ended (an `idle` message): never shown as a notice, it closes the turn whose changed
    /// files Changed files lists, and carries the structured error on `outcome: "failed"` when the
    /// turn failed (boxed so `size_of::<NoticeKind>()` and non-failed idles stay unchanged).
    Idle(Option<Box<(StepError, i64)>>),
}

impl NoticeKind {
    #[inline]
    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle(_))
    }

    #[inline]
    pub fn idle_error(&self) -> Option<&StepError> {
        match self {
            Self::Idle(Some(pair)) => Some(&pair.0),
            _ => None,
        }
    }

    #[inline]
    pub fn idle_created_ms(&self) -> i64 {
        match self {
            Self::Idle(Some(pair)) => pair.1,
            _ => 0,
        }
    }
}

impl Notice {
    pub(super) fn delivered(mut self, created: Option<i64>) -> Self {
        if let Some(created) = created && let NoticeKind::External(input) = &mut self.kind {
            Arc::make_mut(input).message["time"] = serde_json::json!({ "created": created });
        }
        self
    }

    #[inline]
    pub fn is_idle(&self) -> bool {
        self.kind.is_idle()
    }

    #[inline]
    pub fn idle_error(&self) -> Option<&StepError> {
        self.kind.idle_error()
    }

    #[inline]
    pub fn idle_created_ms(&self) -> i64 {
        self.kind.idle_created_ms()
    }
}

fn idle_created(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
        .filter(|&t| t > 0)
        .unwrap_or(0)
}

/// Retained output and exit metadata from a finished background shell notice.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShellFinished {
    pub body: Option<Arc<str>>,
    pub exit: Option<i64>,
    pub signal: Option<Box<str>>,
    pub timeout: bool,
    pub killed: bool,
    pub truncated: bool,
}

/// A synthetic message a background shell or subagent sends back when it ends, as Desktop's
/// timeline shows it: who (`Shell`, or the agent's name), how it ended, and what it was.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    /// The subagent's agent (`explore`); `None` for a shell.
    pub agent: Option<Box<str>>,
    pub subagent: bool,
    pub outcome: Outcome,
    /// Its `description`: the subagent's task, or the command that failed to start.
    pub data: Option<String>,
    /// Shown however Timeline detail places notices: it failed (`timelineNoticeRequired`).
    pub required: bool,
    /// The shell (`metadata.shellID`) or child session (`metadata.childID`) it came from.
    pub shell: Option<String>,
    pub child: Option<String>,
    /// Output and exit metadata retained for a background shell completion notice; `None` for
    /// subagents or sparse legacy shell notices.
    pub shell_result: Option<Arc<ShellFinished>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Finished>() == 104);

impl Finished {
    /// Heap bytes owned by this notice (excluding the inline `Finished` struct itself).
    pub fn heap_bytes(&self) -> usize {
        self.agent
            .as_deref()
            .map_or(0, str::len)
            .saturating_add(self.data.as_ref().map_or(0, String::capacity))
            .saturating_add(self.shell.as_ref().map_or(0, String::capacity))
            .saturating_add(self.child.as_ref().map_or(0, String::capacity))
            .saturating_add(self.shell_result.as_deref().map_or(0, |r| {
                std::mem::size_of_val(r)
                    .saturating_add(r.body.as_deref().map_or(0, str::len))
                    .saturating_add(r.signal.as_deref().map_or(0, str::len))
            }))
    }
}

/// Hard ceiling on retained background Code Mode script and shell notice output bytes in memory.
const MAX_JOB_BODY_BYTES: usize = 256 * 1024;
const JOB_BODY_ELLIPSIS: &str = "\n\u{2026}";

fn cap_body(raw: &str, trim_all: bool, drop_undefined: bool) -> (Option<Box<str>>, bool) {
    let body = if trim_all {
        raw.trim()
    } else {
        raw.trim_start_matches(['\r', '\n']).trim_end_matches(['\r', '\n'])
    };
    let check = body.trim();
    if check.is_empty() || (drop_undefined && check == "undefined") {
        return (None, false);
    }
    if body.len() <= MAX_JOB_BODY_BYTES {
        return (Some(body.into()), false);
    }
    let end = body.floor_char_boundary(MAX_JOB_BODY_BYTES - JOB_BODY_ELLIPSIS.len());
    let prefix = body[..end].trim_end();
    let mut capped = String::with_capacity(prefix.len() + JOB_BODY_ELLIPSIS.len());
    capped.push_str(prefix);
    capped.push_str(JOB_BODY_ELLIPSIS);
    (Some(capped.into_boxed_str()), true)
}

pub(super) fn cap_job_body(raw: &str) -> Option<Box<str>> {
    cap_body(raw, true, true).0
}

pub(super) fn cap_shell_body(raw: &str) -> (Option<Arc<str>>, bool) {
    let (body, truncated) = cap_body(raw, false, false);
    (body.map(|b| Arc::<str>::from(&*b)), truncated)
}

fn strip_shell_tail(raw: &str, output_len_utf16: Option<usize>) -> &str {
    let Some(target) = output_len_utf16 else {
        return raw;
    };
    let mut utf16 = 0usize;
    for (byte_idx, ch) in raw.char_indices() {
        if utf16 == target {
            return if raw[byte_idx..].starts_with("\n\n") { &raw[..byte_idx] } else { raw };
        }
        utf16 += ch.len_utf16();
        if utf16 > target {
            return raw;
        }
    }
    raw
}

fn parse_shell_finished(
    meta: &Value,
    bg: Option<&super::BackgroundResult>,
    raw_text: Option<&str>,
) -> Option<Arc<ShellFinished>> {
    let exit = meta["exit"].as_i64();
    let signal: Option<Box<str>> = meta["signal"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Into::into)
        .or_else(|| meta["signal"].as_i64().map(|n| n.to_string().into_boxed_str()));
    let timeout = meta["timeout"].as_bool().unwrap_or(false);
    let killed = meta["killed"].is_string() || meta["killed"].as_bool().unwrap_or(false);
    let mut truncated = meta["truncated"].as_bool().unwrap_or(false);
    let output_len = meta["outputLength"].as_u64().and_then(|n| usize::try_from(n).ok());
    let raw_body = match bg {
        Some(b) => Some(b.body.as_str()),
        None => raw_text.filter(|t| {
            !matches!(t.trim(), "" | "Shell finished" | "Shell failed" | "Shell cancelled")
        }),
    };
    let body = raw_body.and_then(|raw| {
        let (capped, did_cap) = cap_shell_body(strip_shell_tail(raw, output_len));
        truncated |= did_cap;
        capped
    });
    if body.is_none() && exit.is_none() && signal.is_none() && !timeout && !killed && !truncated {
        return None;
    }
    Some(Arc::new(ShellFinished { body, exit, signal, timeout, killed, truncated }))
}

fn script_notice_body(bg: Option<&super::BackgroundResult>, raw_text: Option<&str>) -> Option<Box<str>> {
    let raw = match bg {
        Some(b) => b.body.as_str(),
        None => {
            let t = raw_text?.trim();
            if matches!(t, "" | "Script finished" | "Script failed" | "Script cancelled") {
                return None;
            }
            t
        }
    };
    cap_job_body(raw)
}

/// How a background shell or subagent ended (`metadata.state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Error,
    Cancelled,
}

fn outcome_of(state: Option<&str>) -> Outcome {
    match state {
        Some("error") => Outcome::Error,
        Some("cancelled") => Outcome::Cancelled,
        _ => Outcome::Completed,
    }
}

/// A shell or subagent's synthetic message as a notice, or `None` when Desktop shows none: a
/// shell's with no description that didn't fail (`isNotice`, `timelineNoticeRequired`). A
/// subagent's report is always one, its own row in the timeline (anomalyco/opencode#64017).
/// Falls back to `<background-result>` / legacy `<shell>` / `<subagent>` XML attributes when
/// metadata fields are absent (anomalyco/opencode#64971).
fn finished(m: &Value, description: Option<&str>, subagent: bool, bg: Option<&super::BackgroundResult>) -> Option<NoticeKind> {
    let meta = &m["metadata"];
    let state = meta["state"].as_str().or_else(|| bg.and_then(|b| b.state.as_deref()));
    // Shell completion reports the process outcome in metadata, not its state (`shellResultFailed`).
    let shell_failed = meta["timeout"] == true || meta["exit"].as_i64().is_some_and(|e| e != 0);
    let required = state == Some("error") || (!subagent && state == Some("completed") && shell_failed);
    let data = description
        .or_else(|| {
            bg.and_then(|b| if subagent { b.description.as_deref() } else { b.command.as_deref() })
                .map(str::trim)
                .filter(|v| !v.is_empty())
        })
        .map(str::to_owned);
    if !subagent && data.is_none() && !required {
        return None;
    }
    let outcome = outcome_of(state);
    let id = |k: &str| meta[k].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    let shell_result = (!subagent).then(|| parse_shell_finished(meta, bg, m["text"].as_str())).flatten();
    Some(NoticeKind::Finished(Finished {
        agent: subagent.then(|| id("agent").map(String::into_boxed_str)).flatten(),
        subagent,
        outcome,
        data,
        required,
        shell: (!subagent).then(|| id("shellID").or_else(|| bg.and_then(|b| b.id.clone()))).flatten(),
        child: subagent.then(|| id("childID").or_else(|| bg.and_then(|b| b.session_id.clone()))).flatten(),
        shell_result,
    }))
}

/// A synthetic inbox item (`{id, type, payload, delivery}` or `{inboxID, item}`) as the notice
/// Desktop shows for it while it waits: a background shell or subagent that came back.
pub fn parse_inbox_notice(v: &Value) -> Option<Notice> {
    let (id, item) = if v["item"].is_object() { (&v["inboxID"], &v["item"]) } else { (&v["id"], v) };
    if item["type"] != "synthetic" {
        return None;
    }
    let kind = synthetic(&item["payload"], id.as_str()?, None)?;
    Some(Notice { id: s(id), kind })
}

fn model_ref(v: &Value) -> Option<Arc<ModelRef>> {
    v.is_object().then(|| intern_model(ModelRef::parse(v)))
}

fn instructions(sources: Vec<String>) -> NoticeKind {
    NoticeKind::Instructions { sources }
}

/// A notice message, or `None` for a type that isn't one or a notice the timeline doesn't show.
pub(super) fn parse(m: &Value) -> Option<Message> {
    let id = s(&m["id"]);
    let kind = kind(m["type"].as_str()?, m)?;
    Some(Message::Notice(Notice { id, kind }))
}

// Live events carry transport fields; project just the fields of SessionMessage.Synthetic.
fn synthetic(payload: &Value, id: &str, created: Option<&Value>) -> Option<NoticeKind> {
    let mut notice = kind("synthetic", payload)?;
    if let NoticeKind::External(input) = &mut notice {
        let message = &mut Arc::make_mut(input).message;
        if let Some(fields) = message.as_object_mut() {
            fields.retain(|k, _| matches!(k.as_str(), "text" | "description" | "metadata"));
        }
        message["id"] = id.into();
        message["type"] = "synthetic".into();
        if let Some(time) = created.and_then(Value::as_i64) {
            message["time"] = serde_json::json!({ "created": time });
        }
    }
    Some(notice)
}

fn kind(ty: &str, m: &Value) -> Option<NoticeKind> {
    let description = m["description"].as_str().map(str::trim).filter(|d| !d.is_empty());
    Some(match ty {
        "idle" => NoticeKind::Idle(
            (m["outcome"].as_str() == Some("failed"))
                .then(|| {
                    let err = StepError::parse(&m["error"]).filter(|e| !e.message.trim().is_empty())?;
                    Some(Box::new((err, idle_created(&m["time"]["created"]))))
                })
                .flatten(),
        ),
        "agent-switched" => NoticeKind::Agent { agent: s(&m["agent"]), previous: m["previous"].as_str().map(str::to_owned) },
        "model-switched" => NoticeKind::Model { model: intern_model(ModelRef::parse(&m["model"])), previous: model_ref(&m["previous"]) },
        "location-switched" => NoticeKind::Moved {
            directory: s(&m["location"]["directory"]),
            previous: m["previous"]["location"]["directory"].as_str().map(str::to_owned),
        },
        "system" => {
            let sources: Vec<String> = m["metadata"]["instructionSources"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect();
            if m["metadata"]["notice"] == "instructions" && !sources.is_empty() {
                return Some(instructions(sources));
            }
            match description.and_then(|d| d.strip_prefix("Instructions updated: ")) {
                Some(keys) => instructions(keys.split(',').map(str::trim).filter(|k| !k.is_empty()).map(str::to_owned).collect()),
                None => NoticeKind::Text(description.map_or_else(|| s(&m["text"]), str::to_owned)),
            }
        }
        "synthetic" => {
            if m["metadata"]["notice"] == "restart" || description == Some("Continuing after restart") {
                return Some(NoticeKind::Restart);
            }
            let bg = m["text"].as_str().and_then(super::parse_background_result);
            let source = m["metadata"]["source"].as_str();
            let is_subagent = source == Some("subagent")
                || (source.is_none() && matches!(&bg, Some(b) if b.kind == super::BackgroundResultKind::Subagent));
            let is_shell = source == Some("shell")
                || (source.is_none() && matches!(&bg, Some(b) if b.kind == super::BackgroundResultKind::Shell));
            if is_subagent || is_shell {
                return finished(m, description, is_subagent, bg.as_ref());
            }
            // Background Code Mode script notice (`timeline-next/row.tsx`, anomalyco/opencode#64741, #64971).
            let is_codemode = source == Some("codemode")
                || (source.is_none() && matches!(&bg, Some(b) if b.kind == super::BackgroundResultKind::CodeMode));
            if is_codemode {
                let id = m["metadata"]["jobID"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .or_else(|| bg.as_ref().and_then(super::BackgroundResult::target_id))
                    .unwrap_or("");
                let outcome = outcome_of(m["metadata"]["state"].as_str().or_else(|| bg.as_ref().and_then(|b| b.state.as_deref())));
                let body = script_notice_body(bg.as_ref(), m["text"].as_str());
                return Some(NoticeKind::Job {
                    id: id.to_owned(),
                    description: description.unwrap_or("Script").to_owned(),
                    script: Some(outcome),
                    required: outcome == Outcome::Error,
                    body,
                });
            }
            // Image, video, or unknown future `<background-result kind="...">` notices: tolerated
            // without crashing or dropping messages even when metadata/description are sparse.
            // Only legacy notices without a source infer a job from the body of the message.
            let job_id = m["metadata"]["jobID"]
                .as_str()
                .filter(|id| !id.is_empty())
                .or_else(|| bg.as_ref().filter(|_| source.is_none()).and_then(super::BackgroundResult::target_id));
            let state = m["metadata"]["state"].as_str().or_else(|| bg.as_ref().and_then(|b| b.state.as_deref()));
            let required = state == Some("error");
            if let Some(id) = job_id {
                let label = description
                    .map(str::to_owned)
                    .or_else(|| bg.as_ref().and_then(super::BackgroundResult::fallback_description))
                    .unwrap_or_else(|| id.to_owned());
                return Some(NoticeKind::Job { id: id.to_owned(), description: label, script: None, required, body: None });
            }
            // Plugins supply their own source. Core also uses synthetic messages for
            // internal context, goals, handoffs and scheduled/manual automations.
            let external = source.map(str::trim).filter(|src| {
                super::ExternalInput::ENABLED && m["metadata"]["notice"].is_null() && m["text"].is_string() && match *src {
                    "" | "goal" | "btw" | "generate_image" | "generate_video" => false,
                    "automation" => m["metadata"]["automation"]["trigger"] == "event",
                    _ => true,
                }
            });
            let text = description.or(external)
                .map(|d| {
                    if source == Some("automation")
                        && let Some(name) = m["metadata"]["automation"]["name"].as_str()
                        && let Some(full) = expand_automation_name(d, name)
                    {
                        return full;
                    }
                    d.to_owned()
                })
                .or_else(|| bg.as_ref().and_then(super::BackgroundResult::fallback_description))?;
            if external.is_some() {
                NoticeKind::External(Arc::new(super::ExternalInput::new(text, m.clone())))
            } else {
                NoticeKind::Text(text)
            }
        }
        _ => return None,
    })
}

/// Restores the full automation name in a synthetic wake notice whose `description` was clipped to
/// 48 UTF-16 code units by `AutomationEvent.description` (`packages/core/src/automation/event.ts`),
/// preserving any trailing ` · server/event[: summary]` suffix.
fn expand_automation_name(description: &str, raw_name: &str) -> Option<String> {
    const PREFIX: &str = "Automation \"";
    const LIMIT: usize = 48;
    // Every UTF-8 scalar uses at least as many bytes as UTF-16 code units.
    if raw_name.len() <= LIMIT {
        return None;
    }
    let rest = description.strip_prefix(PREFIX)?;
    if !rest.contains("\u{2026}\"") {
        return None;
    }
    let clean = clean_automation_line(raw_name);
    if rest.strip_prefix(clean.as_str()).is_some_and(|s| s == "\"" || s.starts_with("\" \u{00b7} ")) {
        return None;
    }
    let mut utf16 = 0usize;
    let mut head_end = 0usize;
    for (idx, ch) in clean.char_indices() {
        let next = utf16 + ch.len_utf16();
        if next < LIMIT {
            head_end = idx + ch.len_utf8();
        }
        utf16 = next;
        if utf16 > LIMIT {
            break;
        }
    }
    if utf16 <= LIMIT {
        return None;
    }
    let suffix = rest.strip_prefix(&clean[..head_end])?.strip_prefix("\u{2026}\"")?;
    if !suffix.is_empty() && !suffix.starts_with(" \u{00b7} ") {
        return None;
    }
    let mut out = String::with_capacity(PREFIX.len() + clean.len() + 1 + suffix.len());
    out.push_str(PREFIX);
    out.push_str(&clean);
    out.push('"');
    out.push_str(suffix);
    Some(out)
}

/// Matches `text.replace(/[\s\p{Cc}\p{Cf}]+/gu, " ").trim()` in `packages/core/src/automation/event.ts`.
fn clean_automation_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() || is_unicode_format(ch) {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

fn is_unicode_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{00ad}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// The notice a `session.*` event appends, under the id its message takes (`evt_` → `msg_`).
fn from_event(ty: &str, d: &Value) -> Option<Notice> {
    let id = d["eventID"].as_str()?.replacen("evt_", "msg_", 1);
    let kind = match ty {
        "session.agent.selected" => kind("agent-switched", d)?,
        "session.model.selected" => kind("model-switched", d)?,
        "session.moved" => kind("location-switched", d)?,
        "session.instructions.updated" => {
            d["text"].as_str()?;
            let sources = d["delta"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
            instructions(sources)
        }
        "session.synthetic" => synthetic(d, &id, d.get("eventCreated"))?,
        _ => return None,
    };
    Some(Notice { id, kind })
}

/// Whether `ty` is an event that appends a notice.
pub fn is_notice_event(ty: &str) -> bool {
    matches!(ty, "session.agent.selected" | "session.model.selected" | "session.moved" | "session.instructions.updated" | "session.synthetic")
}

impl Transcript {
    /// Applies a notice event; returns whether it added one.
    pub(super) fn apply_notice(&mut self, ty: &str, d: &Value) -> bool {
        let Some(n) = from_event(ty, d) else { return false };
        if self.contains_id(&n.id) {
            return false;
        }
        self.messages.push(Message::Notice(n));
        true
    }

    /// The run ended (`session.execution.*`): its idle marker, under the id its message takes.
    pub(super) fn apply_idle(&mut self, d: &Value, failed: bool) -> bool {
        let Some(id) = d["executionEventID"]
            .as_str()
            .filter(|e| !e.is_empty())
            .or_else(|| d["eventID"].as_str().filter(|e| !e.is_empty()))
            .map(|e| e.replacen("evt_", "msg_", 1))
        else {
            return false;
        };
        if self.contains_id(&id) {
            return false;
        }
        let error = failed
            .then(|| {
                let err = StepError::parse(&d["error"]).filter(|e| !e.message.trim().is_empty())?;
                Some(Box::new((err, idle_created(&d["eventCreated"]))))
            })
            .flatten();
        self.messages.push(Message::Notice(Notice { id, kind: NoticeKind::Idle(error) }));
        true
    }

    /// The running step's retry, if the server is waiting to try it again.
    pub fn retrying(&self) -> Option<&Retry> {
        self.messages.iter().rev().find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        })?.retry()
    }
}
