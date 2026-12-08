//! OpenCode's data as this app sees it: projects, sessions and transcripts, parsed leniently
//! from the server's JSON (`/api/project`, `/api/session`, `/api/session/:id/message`) and
//! kept current by the same events `/api/event` streams.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde_json::Value;

mod attachment;
mod automation;
mod background_result;
mod catalog;
pub mod cold_chunks;
mod compaction;
mod console_extensions;
mod inbox;
mod job;
mod notice;
mod parse;
mod pending;
mod plugin;
pub mod preview;
mod tool;
mod transcript;
pub mod turn;

pub use attachment::{Attachment, base64_decode, has_user_files, media_hash, parse_attachment, parse_user_attachments, prompt_extras_generation, retain_user_files_grace, set_user_files, user_files};
pub use automation::{AutomationAction, AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTarget, AutomationTime, AutomationTrigger, parse_automation, parse_automations};
pub use background_result::{BackgroundResult, BackgroundResultKind, parse_background_result};
pub use catalog::{AttachmentInput, FREE_GROUP_KEY, FreeSplit, Model, ModelGroup, split_free_models};
pub use cold_chunks::{COLD_CHUNK_TARGET_BYTES, ColdChunk, PackEffect, PackEvent, Packing, cold_user_message_ids};
pub(crate) use attachment::extras_changed;
use attachment::parse_attachments;
pub use compaction::{Compaction, CompactionStatus, background_compaction};
pub use console_extensions::{CONSOLE_URL, ConsoleMcp, ConsoleMcpLinks, ConsoleWorkspace, console_mcp_links, console_mcps, console_skill_link, console_workspace};
pub use inbox::{Delivery, Inbox, InboxChange, InboxItem, NoticeEffect, NoticeEvent, NoticeState, inbox_payload, parse_inbox_item, step_notice};
pub use job::{JobInfo, JobKind, JobKindFilter, JobListQuery, JobLoadPhase, JobStatus, JobTime, JobTracker, JobTrackerEffect, JobTrackerEvent, is_job_event, merge_job_list, parse_job, parse_job_updated, parse_jobs};
pub use notice::{Finished, Notice, NoticeKind, Outcome, Retry, StepError, is_notice_event, parse_inbox_notice};
pub use parse::{MessageStub, MessageStubKind, WireMessagePage, parse_fixture_json, parse_message, parse_messages, parse_projects, parse_session, parse_sessions, parse_wire_page};
pub use pending::{Field, FieldKind, FieldOption, Pending, parse_form, parse_permission};
pub use plugin::{PluginFeatures, PluginInfo, PluginSource, PluginState, SkillInfo, parse_plugin, parse_plugins, parse_skill, parse_skills, plugin_labels};
pub use tool::{CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, CollapsedCallSummary, CustomInputSummary, ExecuteGroupFacts, ExecuteScriptCounts, ExecuteSummary, FLATTEN_THRESHOLD, FileChangeStatus, InputScanResult, JobIdField, ToolDiagnosticSummary, ToolFileSummary, ToolPayload, ToolSummary, current_tool_name, is_chainable_patch, normalize_codemode_tool_name, one_line_prefix, split_tool_namespace, tool_error_metadata};
pub use transcript::{Transcript, UNSEEN};
pub use crate::project::{LocationInfo, ProjectMeta, add_project_sandbox, parse_location, parse_managed_worktrees, parse_project, parse_worktrees, project_git, project_meta, project_sandboxes, project_sandboxes_version, set_project_sandboxes};
pub use crate::quote::{CommentOrigin, FileComment, NoteComment, PromptComment, Quote, set_user_comments, user_comments};

#[derive(Clone, Debug)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// The project's root folder.
    pub directory: String,
    pub active: i64,
    pub icon: ProjectIcon,
}

/// The project's `icon`: a discovered image (`url`, usually a data URL), a chosen one
/// (`override`) or a chosen avatar colour. Empty strings when unset.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectIcon {
    pub url: String,
    pub override_url: String,
    pub color: String,
}

impl ProjectIcon {
    pub fn parse(v: &Value) -> ProjectIcon {
        ProjectIcon { url: s(&v["url"]), override_url: s(&v["override"]), color: s(&v["color"]) }
    }

    /// The image to show for project `id`, as Desktop picks it (`getProjectAvatarSource`,
    /// `project-avatar.tsx:78-86`): a chosen image, else none when a colour is chosen, else
    /// OpenCode's favicon for OpenCode's own repo, else the discovered one.
    pub fn source(&self, id: &str) -> Option<&str> {
        if !self.override_url.is_empty() {
            return Some(&self.override_url);
        }
        if !self.color.is_empty() {
            return None;
        }
        if OPENCODE_PROJECT_IDS.contains(&id) {
            return Some(OPENCODE_FAVICON);
        }
        (!self.url.is_empty()).then_some(self.url.as_str())
    }
}

/// OpenCode's own repo (`project-avatar.tsx:72-76`): its ids hash the origin remote, V1's the
/// root commit. The repo holds no icon file the server would find, so Desktop names one.
const OPENCODE_PROJECT_IDS: [&str; 3] =
    ["012780c4098d08caa4ea8c479ed0a4690489f38d", "476fbfe6befa9e63ddd7f9ae71655999a0104256", "4b0ea68d7af9a6031a7ffda7ad66e0cb83315750"];

/// The drawing of `https://opencode.ai/favicon.svg` (`packages/ui/src/assets/favicon/favicon.svg`),
/// which Desktop loads for those ids: carried here, so it shows on the first frame and offline.
const OPENCODE_FAVICON: &str = "data:image/svg+xml;utf8,<svg width=\"512\" height=\"512\" viewBox=\"0 0 512 512\" fill=\"none\" xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"512\" height=\"512\" fill=\"#131010\"/><path d=\"M320 224V352H192V224H320Z\" fill=\"#5A5858\"/><path fill-rule=\"evenodd\" clip-rule=\"evenodd\" d=\"M384 416H128V96H384V416ZM320 160H192V352H320V160Z\" fill=\"white\"/></svg>";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
}

impl Tokens {
    pub(super) fn parse(v: &Value) -> Tokens {
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        Tokens {
            input: n(&v["input"]),
            output: n(&v["output"]),
            cache_read: n(&v["cache"]["read"]),
            cache_write: n(&v["cache"]["write"]),
            reasoning: n(&v["reasoning"]),
        }
    }
    /// Tokens in the context window for this step (`packages/schema/src/token-usage.ts:16-18`).
    pub fn context(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.output + self.reasoning
    }


}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelRef {
    pub id: String,
    pub provider: String,
    pub variant: String,
}

impl ModelRef {
    pub fn parse(v: &Value) -> ModelRef {
        ModelRef {
            id: s(&v["id"]),
            provider: s(&v["providerID"]),
            variant: s(&v["variant"]),
        }
    }

    /// The catalog's key for it: `provider:id` ([`Model::key`]).
    pub fn key(&self) -> String {
        format!("{}:{}", self.provider, self.id)
    }

    /// "claude-opus-5-5" → "Claude Opus 5.5".
    pub fn display(&self) -> String {
        let mut out = Vec::new();
        let parts: Vec<&str> = self.id.split('-').collect();
        let mut i = 0;
        while i < parts.len() {
            let p = parts[i];
            if p.chars().all(|c| c.is_ascii_digit()) {
                let mut num = p.to_owned();
                while i + 1 < parts.len() && parts[i + 1].chars().all(|c| c.is_ascii_digit()) && parts[i + 1].len() <= 2 {
                    num.push('.');
                    num.push_str(parts[i + 1]);
                    i += 1;
                }
                out.push(num);
            } else if p.eq_ignore_ascii_case("gpt") {
                out.push("GPT".into());
            } else {
                out.push(capitalize(p));
            }
            i += 1;
        }
        if out.is_empty() { "Default model".into() } else { out.join(" ") }
    }
}

pub fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// Whether a model effort/variant ID represents the default (unset) effort.
pub fn is_default_effort(s: &str) -> bool {
    s.is_empty() || s == "default"
}

/// Display label for a model effort/variant ID (`"xhigh"` -> `"XHigh"`, `"high-reasoning"` -> `"High Reasoning"`).
pub fn effort_label(s: &str) -> String {
    if s.eq_ignore_ascii_case("xhigh") {
        return "XHigh".into();
    }
    s.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(capitalize)
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Debug, Default)]
pub struct SessionInfo {
    pub id: String,
    pub parent: Option<String>,
    pub project: String,
    pub title: String,
    pub directory: String,
    pub updated: i64,
    pub model: ModelRef,
    pub cost: f64,
    /// When the session last went idle and when someone last viewed it (`time.idle`,
    /// `time.viewed`): unread while it went idle after the last view.
    pub idle: Option<i64>,
    pub viewed: Option<i64>,
    /// When its latest run started (`time.busy`).
    pub busy: Option<i64>,
    /// The session's agent, when it was created (`time.created`), and how its last run ended
    /// (`outcome`: "succeeded", "failed", "interrupted").
    pub agent: String,
    pub created: i64,
    pub outcome: Option<String>,
    /// The message a staged revert rewinds to (`revert.messageID`): it and everything after it is hidden.
    pub revert: Option<String>,
    /// When it was archived (`time.archived`).
    pub archived: Option<i64>,
    /// The session's `metadata`, which the server copies onto every child it starts.
    pub metadata: SessionMetadata,
    /// Whether a desktop holds the session's browser.
    pub browser: BrowserGrant,
}

/// Boxed optional JSON metadata for [`SessionInfo`].
///
/// Normalizes `Value::Null` and empty objects (`{}`) to `None`, shrinking `SessionInfo` inline
/// by 64 B on 64-bit targets (unboxed `serde_json::Value` with `preserve_order` is 72 B) and
/// avoiding an `IndexMap` heap allocation on sessions with no metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMetadata(Option<Box<Value>>);

impl SessionMetadata {
    /// Wraps `value`, storing `None` for `Value::Null` and empty objects (`{}`).
    pub fn from_value(value: Value) -> Self {
        if Self::is_empty_value(&value) { Self(None) } else { Self(Some(Box::new(value))) }
    }

    /// Clones `value` only when it is neither `Value::Null` nor an empty object (`{}`).
    pub fn from_ref(value: &Value) -> Self {
        if Self::is_empty_value(value) { Self(None) } else { Self(Some(Box::new(value.clone()))) }
    }

    fn is_empty_value(value: &Value) -> bool {
        matches!(value, Value::Null) || value.as_object().is_some_and(serde_json::Map::is_empty)
    }

    /// Borrows the stored JSON value, or a static `Value::Null` when absent.
    pub fn as_value(&self) -> &Value {
        static NULL: Value = Value::Null;
        self.0.as_deref().unwrap_or(&NULL)
    }

    /// Materializes an owned `Value` (`Value::Null` when absent).
    pub fn to_value(&self) -> Value {
        self.0.as_deref().cloned().unwrap_or(Value::Null)
    }

    /// True when no metadata is stored (`Null` or empty `{}`).
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }
}

impl std::ops::Deref for SessionMetadata {
    type Target = Value;

    fn deref(&self) -> &Value {
        self.as_value()
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SessionMetadata>() == 8);
    assert!(size_of::<SessionInfo>() <= 368);
};

/// Whether a desktop holds a session's browser: the server writes a grant into the session's
/// `permissions` (`browser` `*` `allow`) while a desktop is attached to it and revokes it when
/// that attachment ends (`packages/plugin-browser/src/connection.ts`; event `session.permissions`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrowserGrant {
    /// Details this window has not read from the server (a saved row, a placeholder): they say
    /// nothing about a grant (`packages/gui-plugins/src/browser/prompt-gate.ts` `unheld`).
    #[default]
    Unread,
    /// A desktop is attached: this window or another.
    Held,
    /// No desktop is attached.
    Free,
}

impl BrowserGrant {
    /// What a session's `permissions`, as the server sends them, say: it leaves them out of a
    /// session that has none.
    pub fn of(permissions: &Value) -> Self {
        let grant = |rule: &Value| rule["action"] == "browser" && rule["resource"] == "*" && rule["effect"] == "allow";
        if permissions.as_array().is_some_and(|rules| rules.iter().any(grant)) { Self::Held } else { Self::Free }
    }
}

impl SessionInfo {
    /// `metadata.seerProject`: the project session this one is, or was started under, and when
    /// it was marked.
    pub fn seer_project(&self) -> Option<(&str, i64)> {
        let m = &self.metadata.0.as_deref()?["seerProject"];
        Some((m["id"].as_str()?, m["since"].as_i64()?))
    }

    /// When it was last active: `time.updated`, else `time.created` (`updated ?? created`).
    pub fn active_ms(&self) -> i64 {
        if self.updated > 0 { self.updated } else { self.created }
    }

    pub fn unread(&self) -> bool {
        self.idle.is_some_and(|i| self.viewed.is_none_or(|v| i > v))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    Running,
    Completed,
    Error,
}

#[derive(Clone, Debug)]
pub enum Part {
    Text { text: String },
    Reasoning { text: String, started: i64, completed: Option<i64> },
    /// `files`: what the tool returned besides text, such as the image a `read` loaded.
    /// `payload`: the tool's raw input, metadata, output, error, and pre-extracted [`ToolSummary`].
    Tool { id: String, name: String, status: ToolStatus, title: String, files: Vec<Attachment>, payload: ToolPayload },
}

/// The child session a subagent call runs in, once the call names it.
pub fn subagent_session<'a>(input: &'a Value, metadata: &'a Value) -> Option<&'a str> {
    metadata["sessionID"].as_str().or_else(|| input["sessionID"].as_str()).filter(|s| !s.is_empty())
}

/// A message's model (`{ id, providerID, variant }`), when it names one.
pub(super) fn model_of(v: &Value) -> Option<ModelRef> {
    let m = ModelRef::parse(v);
    (!m.id.is_empty() || !m.provider.is_empty()).then_some(m)
}

/// User messages' creation times, by message id, as [`user_files`] keeps their files.
fn user_created_store() -> &'static Mutex<HashMap<String, i64>> {
    static STORE: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    STORE.get_or_init(Default::default)
}

/// What the stores beside `Message::User` keep by message id (its files, creation times, mentions,
/// path attachments, comments), kept only for the messages `keep` names: an app that lets go of a
/// transcript calls it, so those go too. A message parsed again fills them again.
pub fn retain_user_messages(keep: &dyn Fn(&str) -> bool) {
    let keep_live = |id: &str| keep(id) || cold_chunks::is_live_user_id(id);
    let mut dropped = attachment::retain_user_files(&keep_live);
    {
        let mut created = user_created_store().lock().unwrap_or_else(PoisonError::into_inner);
        let before = created.len();
        created.retain(|id, _| keep_live(id));
        if created.capacity() > created.len().saturating_mul(2).saturating_add(64) {
            created.shrink_to_fit();
        }
        dropped |= created.len() != before;
    }
    crate::mention::retain_user_messages(&keep_live);
    crate::quote::retain_user_comments(&keep_live);
    dropped |= inbox::retain_inbox_payloads(&keep_live);
    if dropped {
        // What was let go of a projection may have read: it projects again.
        extras_changed();
    }
}

/// When user message `id` was sent (ms), once known: a reply's duration runs from it.
pub fn user_created(id: &str) -> Option<i64> {
    user_created_store().lock().unwrap_or_else(PoisonError::into_inner).get(id).copied()
}

/// Records when user message `id` was sent (ms).
pub fn set_user_created(id: &str, at: i64) {
    user_created_store().lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_owned(), at);
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Message {
    User { id: String, text: String },
    Assistant(Assistant),
    /// A shell command run from the composer (`!`): `text` reads `$ command`, `failed` when it
    /// timed out or exited non-zero, and `step` holds it as the `shell` call Desktop draws it as
    /// (`SessionShellMessage`): its command, output and how it ended (`summary.shell_message`).
    Note { id: String, text: String, failed: bool, step: Box<Assistant> },
    Compaction(Compaction),
    /// A switched agent or model, a move, updated instructions, a restart.
    Notice(Notice),
}

/// Provider-supplied phase label on an assistant text part (`content.native.phase`,
/// anomalyco/opencode#64917): takes precedence over tool order when grouping commentary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextPhase {
    Commentary,
    FinalAnswer,
}

impl TextPhase {
    pub(crate) fn from_str(s: &str) -> Option<Self> {
        match s {
            "commentary" => Some(Self::Commentary),
            "final_answer" => Some(Self::FinalAnswer),
            _ => None,
        }
    }

    pub fn parse(v: &Value) -> Option<Self> {
        v.as_str().and_then(Self::from_str)
    }
}

pub(super) fn next_part_gen() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Generation-tracked sequence of [`Part`]s on an [`Assistant`] step.
///
/// Dereferences to `&[Part]` for zero-overhead slice reads while keeping `items` and `gens`
/// private so every mutation automatically bumps that slot's `NonZeroU64` generation.
#[derive(Clone, Debug, Default)]
pub struct Parts {
    items: Vec<Part>,
    gens: Vec<u64>,
}

impl Parts {
    pub fn from_vec(mut items: Vec<Part>) -> Self {
        items.shrink_to_fit();
        let gens = (0..items.len()).map(|_| next_part_gen()).collect();
        Self { items, gens }
    }

    pub(super) fn gens(&self) -> &[u64] { &self.gens }

    pub(super) fn from_raw(mut items: Vec<Part>, mut gens: Vec<u64>) -> Self {
        items.shrink_to_fit();
        gens.shrink_to_fit();
        Self { items, gens }
    }

    pub fn gen_of(&self, index: usize) -> Option<NonZeroU64> {
        if self.gens.len() != self.items.len() {
            return None;
        }
        NonZeroU64::new(*self.gens.get(index)?)
    }

    pub fn restamp(&mut self) {
        self.gens.clear();
        self.gens.extend((0..self.items.len()).map(|_| next_part_gen()));
    }

    pub fn push(&mut self, part: Part) {
        self.items.push(part);
        self.gens.push(next_part_gen());
    }

    pub fn set(&mut self, index: usize, part: Part) {
        self.items[index] = part;
        self.gens[index] = next_part_gen();
    }

    pub fn update<R>(&mut self, index: usize, f: impl FnOnce(&mut Part) -> R) -> Option<R> {
        let item = self.items.get_mut(index)?;
        let out = f(item);
        if let Some(g) = self.gens.get_mut(index) {
            *g = next_part_gen();
        }
        Some(out)
    }

    pub fn update_first<R>(&mut self, f: impl FnOnce(&mut Part) -> R) -> Option<R> {
        self.update(0, f)
    }

    pub fn update_last<R>(&mut self, f: impl FnOnce(&mut Part) -> R) -> Option<R> {
        let last = self.items.len().checked_sub(1)?;
        self.update(last, f)
    }

    /// Visits each part mutably; bumps `part_gen` for every slot where `f` returns `true`.
    pub fn update_each(&mut self, mut f: impl FnMut(usize, &mut Part) -> bool) -> bool {
        let mut any = false;
        for (i, item) in self.items.iter_mut().enumerate() {
            if f(i, item) {
                if let Some(g) = self.gens.get_mut(i) {
                    *g = next_part_gen();
                }
                any = true;
            }
        }
        any
    }

    pub fn retain(&mut self, mut f: impl FnMut(&Part) -> bool) {
        let gens = &mut self.gens;
        let mut read = 0usize;
        let mut write = 0usize;
        self.items.retain(|part| {
            let keep = f(part);
            if keep {
                if write != read {
                    gens[write] = gens[read];
                }
                write += 1;
            }
            read += 1;
            keep
        });
        gens.truncate(write);
    }

    /// Trims excess doubling capacity on a settled step's part vectors and streamed text/reasoning
    /// buffers without bumping `part_gen` (contents are unchanged).
    pub(super) fn shrink_settled(&mut self) {
        for part in &mut self.items {
            match part {
                Part::Text { text } | Part::Reasoning { text, .. } => shrink_string_slack(text),
                Part::Tool { files, .. } if files.capacity() > files.len() => files.shrink_to_fit(),
                Part::Tool { .. } => {}
            }
        }
        if self.items.capacity() > self.items.len() {
            self.items.shrink_to_fit();
        }
        if self.gens.capacity() > self.gens.len() {
            self.gens.shrink_to_fit();
        }
    }
}

impl std::ops::Deref for Parts {
    type Target = [Part];

    fn deref(&self) -> &[Part] {
        &self.items
    }
}

impl From<Vec<Part>> for Parts {
    fn from(items: Vec<Part>) -> Self {
        Self::from_vec(items)
    }
}

impl<const N: usize> From<[Part; N]> for Parts {
    fn from(items: [Part; N]) -> Self {
        Self::from_vec(Vec::from(items))
    }
}

impl FromIterator<Part> for Parts {
    fn from_iter<I: IntoIterator<Item = Part>>(iter: I) -> Self {
        Self::from_vec(iter.into_iter().collect())
    }
}

impl<'a> IntoIterator for &'a Parts {
    type Item = &'a Part;
    type IntoIter = std::slice::Iter<'a, Part>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl IntoIterator for Parts {
    type Item = Part;
    type IntoIter = std::vec::IntoIter<Part>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Assistant {
    pub id: String,
    pub completed: Option<i64>,
    pub parts: Parts,
    /// Optional provider `native.phase` labels by `parts` index (empty unless the provider sent one).
    pub text_phases: Vec<(usize, TextPhase)>,
    pub cost: f64,
    /// What the step reported as it finished (`tokens`); none while it streams, or when it
    /// ended without them.
    pub tokens: Option<Tokens>,
    pub error: Option<String>,
    /// The error's details, beside its message in `error`.
    pub failure: Option<StepError>,
    /// The server is waiting to try this step again.
    pub retry: Option<Retry>,
    /// When it started, or 0 when unknown.
    pub created: i64,
    /// When the provider streamed its first output token (`time.firstToken`); none before then,
    /// or for steps recorded before the server kept it.
    pub first_token: Option<i64>,
    /// When the provider's response body ended (`time.streamed`), before its tools ran.
    pub streamed: Option<i64>,
    /// The model that ran it (`model` in `/api` and `session.step.started`), as Desktop's reply
    /// footer names it; `None` until known.
    pub model: Option<ModelRef>,
    /// The agent that ran it, as the footer names it when agents are shown.
    pub agent: Option<String>,
    /// The files the step changed, by path (`snapshot.files`), for its turn's Changed files.
    pub changed: Vec<String>,
}

impl Assistant {
    pub fn part_gen(&self, part: usize) -> Option<NonZeroU64> {
        self.parts.gen_of(part)
    }

    pub(super) fn restamp_parts(&mut self) {
        self.parts.restamp();
    }

    pub(super) fn push_part(&mut self, part: Part) {
        self.parts.push(part);
    }

    pub(super) fn shrink_settled(&mut self) {
        self.parts.shrink_settled();
        if self.text_phases.capacity() > self.text_phases.len() {
            self.text_phases.shrink_to_fit();
        }
        if self.changed.capacity() > self.changed.len() {
            self.changed.shrink_to_fit();
        }
    }

    pub fn text_phase(&self, part: usize) -> Option<TextPhase> {
        self.text_phases.iter().find_map(|&(idx, phase)| (idx == part).then_some(phase))
    }

    pub fn set_text_phase(&mut self, part: usize, phase: TextPhase) {
        if let Some((_, existing)) = self.text_phases.iter_mut().find(|(idx, _)| *idx == part) {
            *existing = phase;
        } else {
            self.text_phases.push((part, phase));
        }
    }
}

impl Message {
    pub fn id(&self) -> &str {
        match self {
            Message::User { id, .. } | Message::Note { id, .. } => id,
            Message::Assistant(a) => &a.id,
            Message::Compaction(c) => &c.id,
            Message::Notice(n) => &n.id,
        }
    }
}

pub(super) fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_owned()
}

/// Shrinks a settled `String` only when excess doubling capacity is significant
/// (`cap >= len * 2` with `>= 256 B` slack, or `>= 4096 B` slack). Never called while streaming.
pub(super) fn shrink_string_slack(s: &mut String) {
    let slack = s.capacity().saturating_sub(s.len());
    if slack >= 4096 || (slack >= 256 && s.capacity() >= s.len().saturating_mul(2)) {
        s.shrink_to_fit();
    }
}

/// A JSON array's strings.
pub(super) fn strings(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect();
    out.shrink_to_fit();
    out
}

pub(super) fn i(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0)
}

pub fn tokens_short(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}
