//! OpenCode's data as this app sees it: projects, sessions and transcripts, parsed leniently
//! from the server's JSON (`/api/project`, `/api/session`, `/api/session/:id/message`) and
//! kept current by the same events `/api/event` streams.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use rustc_hash::FxHashMap;
use serde_json::Value;

mod assistant;
mod attachment;
mod automation;
mod background_result;
mod catalog;
pub mod cold_chunks;
mod compaction;
mod console_extensions;
mod go_refusal;
pub(crate) mod inbox;
mod intern;
mod job;
mod notice;
mod parse;
mod parts;
mod pending;
mod plugin;
pub mod preview;
mod prose;
mod reasoning;
pub(crate) mod secret;
mod session;
mod tool;
pub(crate) mod transcript;
pub mod turn;

pub use assistant::{Assistant, AssistantCold};
pub use attachment::{Attachment, base64_decode, has_user_files, media_hash, parse_attachment, prompt_extras_generation, retain_user_files_grace_detached, set_user_files, user_file_mentions, user_files, user_files_bytes};
pub use automation::{AutomationAction, AutomationExpiry, AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTarget, AutomationTime, AutomationTrigger, AutomationUpdate, parse_automation, parse_automations};
pub use background_result::{BackgroundResult, BackgroundResultKind, parse_background_result};
pub use catalog::{AttachmentInput, FREE_GROUP_KEY, FreeSplit, Model, ModelGroup, ModelGroupName, ModelInputs, ModelPromotion, ModelSpeed, split_free_models};
pub use cold_chunks::{COLD_CHUNK_TARGET_BYTES, ColdChunk, PackEffect, PackEvent, Packing};
pub(crate) use attachment::extras_changed;
use attachment::parse_attachments;
pub use compaction::{Compaction, CompactionStatus};
pub use console_extensions::{CONSOLE_URL, ConsoleMcp, ConsoleMcpLinks, ConsoleWorkspace, console_mcp_links, console_mcps, console_skill_link, console_workspace};
pub use go_refusal::{GoAction, GoActionKind, GoFundingSource, GoProduct, GoReason, GoRefusal, GoWindow, decode_go_limit_legacy, decode_go_refusal, has_raw_go_action, legacy_go_link, parse_iso_ms};
pub use inbox::{Delivery, Inbox, InboxChange, InboxItem, InboxRead, NoticeEffect, NoticeEvent, NoticeState, forget_inbox_payload, inbox_payload, parse_inbox_item, step_notice};
pub use intern::{
    InternedDir, InternedStr, InternedToolName, OptInternedStr, OptParentId, OptSharedStr,
    OptTimestamp, PackedTokens, SharedStr, intern_agent, intern_agent_opt,
    intern_directory, intern_model, intern_model_opt, intern_parent, intern_parent_opt,
    intern_project, intern_tool_name, interner_table_bytes, prune_interners,
};
pub use job::{JobInfo, JobKind, JobKindFilter, JobListQuery, JobListScope, JobLoadPhase, JobProgress, JobStatus, JobTime, JobTracker, JobTrackerEffect, JobTrackerEvent, in_session_tree, is_job_event, merge_job_list, parse_job, parse_job_updated, parse_jobs};
pub use notice::{Finished, Notice, NoticeKind, Outcome, Retry, StepError, is_notice_event, parse_inbox_notice};
pub use parse::{MessageStub, MessageStubKind, WireMessagePage, parse_fixture_json, parse_message, parse_messages, parse_projects, parse_session, parse_sessions, parse_wire_page};
pub use parts::Parts;
pub use pending::{Field, FieldKind, FieldOption, Pending, PermissionAutomation, parse_form, parse_permission};
pub use secret::{AttachedSecret, EnvSecretScope, EnvSecretSummary, SecretRequestMeta, is_valid_secret_name, normalize_secret_name, parse_attached_secrets, parse_secret_command_name, parse_secret_summaries, parse_secret_summary, set_user_secrets, user_secrets};
pub use plugin::{PluginFeatures, PluginGuiDescriptor, PluginInfo, PluginSource, PluginState, SkillInfo, parse_plugin, parse_plugin_gui, parse_plugins, parse_skill, parse_skills, plugin_labels};
pub use prose::{ProseText, ProseTopKind};
pub use reasoning::{ReasoningText, reasoning_heading};
pub use session::{BrowserGrant, SessionCold, SessionInfo, SessionOutcome, SessionRare};
pub use tool::summary::WaitOutput;
pub use tool::{CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, CollapsedCallStatus, CollapsedCallSummary, CustomInputSummary, ExecuteGroupFacts, ExecuteScriptCounts, ExecuteSummary, FLATTEN_THRESHOLD, FileChangeStatus, InputScanResult, JobIdField, PreparedToolCalled, PreparedToolFinish, PreparedToolPayload, PreparedToolProgress, ToolDiagnosticSummary, ToolFileSummary, ToolPayload, ToolPayloadBytes, ToolSummary, current_tool_name, is_chainable_patch, normalize_codemode_tool_name, one_line_prefix, release_tls_zstd_contexts, split_tool_namespace, tool_error_metadata};
pub use transcript::{TextAppendProof, Transcript, UNSEEN, message_created};
pub use crate::project::{LocationInfo, ProjectMeta, add_project_sandbox, parse_location, parse_managed_worktrees, parse_project, parse_worktrees, project_git, project_git_version, project_meta, project_sandboxes, project_sandboxes_version, set_project_sandboxes};
pub use crate::quote::{CommentOrigin, DiffSide, FileComment, NoteComment, PromptComment, Quote, set_user_comments, user_comments};

#[derive(Clone, Debug)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// The project's root folder.
    pub directory: String,
    pub active: i64,
    pub icon: ProjectIcon,
}

impl Project {
    /// Trims excess doubling slack on the project's immutable identifier and folder strings.
    pub fn shrink_to_fit(&mut self) {
        if self.id.capacity() > self.id.len() {
            self.id.shrink_to_fit();
        }
        if self.name.capacity() > self.name.len() {
            self.name.shrink_to_fit();
        }
        if self.directory.capacity() > self.directory.len() {
            self.directory.shrink_to_fit();
        }
    }
}

/// The project's `icon`: a discovered image (`url`, usually a data URL), a chosen one
/// (`override`) or a chosen avatar colour. Backed by `Option<Arc<str>>` (`OptSharedStr`) so
/// unset fields allocate 0 B and cloning a `Project` never copies multi-KiB data URLs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectIcon {
    pub url: OptSharedStr,
    pub override_url: OptSharedStr,
    pub color: OptSharedStr,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<ProjectIcon>() == 48);

impl ProjectIcon {
    pub fn parse(v: &Value) -> ProjectIcon {
        ProjectIcon {
            url: OptSharedStr::new(v["url"].as_str().unwrap_or("")),
            override_url: OptSharedStr::new(v["override"].as_str().unwrap_or("")),
            color: OptSharedStr::new(v["color"].as_str().unwrap_or("")),
        }
    }

    /// The image to show for project `id`, as Desktop picks it (`getProjectAvatarSource`,
    /// `project-avatar.tsx:78-86`): a chosen image, else none when a colour is chosen, else
    /// OpenCode's favicon for OpenCode's own repo, else the discovered one.
    pub fn source(&self, id: &str) -> Option<&str> {
        if !self.override_url.is_empty() {
            return Some(self.override_url.as_str());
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
const OPENCODE_PROJECT_IDS: [&str; 3] = [
    "012780c4098d08caa4ea8c479ed0a4690489f38d",
    "476fbfe6befa9e63ddd7f9ae71655999a0104256",
    "4b0ea68d7af9a6031a7ffda7ad66e0cb83315750",
];

/// The drawing of `https://opencode.ai/favicon.svg` (`packages/ui/src/assets/favicon/favicon.svg`),
/// which Desktop loads for those ids: carried here, so it shows on the first frame and offline.
const OPENCODE_FAVICON: &str = "data:image/svg+xml;utf8,<svg width=\"512\" height=\"512\" viewBox=\"0 0 512 512\" fill=\"none\" xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"512\" height=\"512\" fill=\"#131010\"/><path d=\"M320 224V352H192V224H320Z\" fill=\"#5A5858\"/><path fill-rule=\"evenodd\" clip-rule=\"evenodd\" d=\"M384 416H128V96H384V416ZM320 160H192V352H320V160Z\" fill=\"white\"/></svg>";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
    pub fn context(&self) -> u64 { self.input + self.cache_read + self.cache_write + self.output + self.reasoning }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ModelRef {
    pub id: String,
    pub provider: String,
    pub variant: String,
}

impl ModelRef {
    pub fn parse(v: &Value) -> ModelRef {
        ModelRef { id: s(&v["id"]), provider: s(&v["providerID"]), variant: s(&v["variant"]) }
    }

    pub fn is_empty(&self) -> bool { self.id.is_empty() && self.provider.is_empty() && self.variant.is_empty() }

    /// The catalog's key for it: `provider:id` ([`Model::key`]).
    pub fn key(&self) -> String { format!("{}:{}", self.provider, self.id) }

    /// "claude-opus-5-5" → "Claude Opus 5.5".
    pub fn display(&self) -> String {
        if self.id.is_empty() {
            return "Default model".into();
        }
        let mut out = Vec::new();
        let parts: Vec<&str> = self.id.split('-').filter(|p| !p.is_empty()).collect();
        let mut i = 0;
        while i < parts.len() {
            let p = parts[i];
            if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) {
                let mut num = p.to_owned();
                while i + 1 < parts.len()
                    && !parts[i + 1].is_empty()
                    && parts[i + 1].chars().all(|c| c.is_ascii_digit())
                    && parts[i + 1].len() <= 2
                {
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
pub fn is_default_effort(s: &str) -> bool { s.is_empty() || s == "default" }

/// Display label for a model effort/variant ID (`"xhigh"` -> `"XHigh"`, `"high-reasoning"` -> `"High Reasoning"`).
pub fn effort_label(s: &str) -> String {
    if s.eq_ignore_ascii_case("xhigh") {
        return "XHigh".into();
    }
    s.split(['-', '_']).filter(|w| !w.is_empty()).map(capitalize).collect::<Vec<_>>().join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    Running,
    Completed,
    Error,
}

/// Compact boxed payload of [`Part::Tool`] (`56 B` on 64-bit targets).
#[derive(Clone, Debug)]
pub struct ToolPart {
    pub id: Box<str>,
    pub name: InternedToolName,
    /// The tool's raw input, metadata, output, error, and pre-extracted [`ToolSummary`].
    pub payload: ToolPayload,
    /// What the tool returned besides text, such as the image a `read` loaded (`None` when empty).
    pub files: Option<Box<[Attachment]>>,
    pub status: ToolStatus,
}

impl ToolPart {
    #[inline] pub fn files(&self) -> &[Attachment] { self.files.as_deref().unwrap_or(&[]) }
    pub fn set_files(&mut self, files: Vec<Attachment>) { self.files = (!files.is_empty()).then(|| files.into_boxed_slice()); }
    /// Derived single-line tool title from `(name, payload.summary().input)`.
    #[inline] pub fn title(&self) -> String { self.payload.title(&self.name) }
}

#[derive(Clone, Debug)]
pub enum Part {
    Text { text: ProseText },
    Reasoning { text: ReasoningText, started: i64, completed: OptTimestamp },
    Tool(Box<ToolPart>),
}

impl Part {
    pub fn tool(
        id: impl Into<Box<str>>,
        name: impl AsRef<str>,
        status: ToolStatus,
        files: Vec<Attachment>,
        payload: ToolPayload,
    ) -> Self {
        Self::Tool(Box::new(ToolPart {
            id: id.into(),
            name: intern_tool_name(name.as_ref()),
            payload,
            files: (!files.is_empty()).then(|| files.into_boxed_slice()),
            status,
        }))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Part>() <= 40);
    assert!(size_of::<ToolPart>() == 56);
};

/// The child session a subagent call runs in, once the call names it.
pub fn subagent_session<'a>(input: &'a Value, metadata: &'a Value) -> Option<&'a str> {
    metadata["sessionID"].as_str().or_else(|| input["sessionID"].as_str()).filter(|s| !s.is_empty())
}

/// A message's model (`{ id, providerID, variant }`), when it names one, interned across steps.
pub(super) fn model_of(v: &Value) -> Option<Arc<ModelRef>> {
    let m = ModelRef::parse(v);
    (!m.id.is_empty() || !m.provider.is_empty()).then(|| intern_model(m))
}

/// Per-user-message creation times kept side by side in [`USER_CREATED_STORE`] so `model` and
/// `mention` share one map and key allocation while preserving each API's exact semantics.
/// `mention` is strictly positive when present (`0` means unset).
#[derive(Clone, Copy)]
pub(crate) struct UserCreated {
    model: Option<i64>,
    mention: i64,
}

pub(crate) static USER_CREATED_STORE: OnceLock<Mutex<FxHashMap<String, UserCreated>>> = OnceLock::new();
static USER_CREATED_COUNT: AtomicUsize = AtomicUsize::new(0);
static USER_CREATED_GEN: AtomicU64 = AtomicU64::new(0);

/// Moves whenever a user message's stored send time (`model` or `mention`) is inserted,
/// updated to a different value, restored, or evicted. Separate from [`prompt_extras_generation`].
pub fn user_created_generation() -> u64 { USER_CREATED_GEN.load(Ordering::Acquire) }

fn user_created_changed() { USER_CREATED_GEN.fetch_add(1, Ordering::AcqRel); }

/// User messages' creation times, by message id, as [`user_files`] keeps their files.
fn user_created_store() -> &'static Mutex<FxHashMap<String, UserCreated>> { USER_CREATED_STORE.get_or_init(Default::default) }

static USER_AGENT_STORE: OnceLock<RwLock<FxHashMap<String, InternedStr>>> = OnceLock::new();
static USER_AGENT_COUNT: AtomicUsize = AtomicUsize::new(0);

/// User messages' selected agents, by message id, from `metadata.agent` or a local send echo.
fn user_agent_store() -> &'static RwLock<FxHashMap<String, InternedStr>> {
    USER_AGENT_STORE.get_or_init(Default::default)
}

/// The agent a user message's `metadata.agent` names, when known.
pub fn user_agent(id: &str) -> Option<InternedStr> {
    if USER_AGENT_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    user_agent_store()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .cloned()
}

/// Records the agent a user message was sent with (`metadata.agent`).
pub fn set_user_agent(id: &str, agent: &str) {
    if agent.is_empty() {
        return;
    }
    let agent = intern_agent(agent);
    let mut store = user_agent_store().write().unwrap_or_else(PoisonError::into_inner);
    if store.get(id).is_some_and(|old| *old == agent) {
        return;
    }
    store.insert(id.to_owned(), agent);
    USER_AGENT_COUNT.store(store.len(), Ordering::Release);
    drop(store);
    extras_changed();
}

fn retain_user_agents(keep: &dyn Fn(&str) -> bool) -> bool {
    if USER_AGENT_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let mut store = user_agent_store().write().unwrap_or_else(PoisonError::into_inner);
    let before = store.len();
    store.retain(|id, _| keep(id));
    USER_AGENT_COUNT.store(store.len(), Ordering::Release);
    if store.capacity() > store.len().saturating_mul(2).saturating_add(64) {
        store.shrink_to_fit();
    }
    drop(store);
    before != USER_AGENT_COUNT.load(Ordering::Acquire)
}

pub(crate) fn user_agent_store_bytes() -> usize {
    let Some(lock) = USER_AGENT_STORE.get() else {
        return 0;
    };
    let store = lock.read().unwrap_or_else(PoisonError::into_inner);
    store
        .capacity()
        .saturating_mul(size_of::<String>() + size_of::<InternedStr>() + 1)
        .saturating_add(store.keys().fold(0usize, |acc, k| acc.saturating_add(k.capacity())))
}

/// Whether any process-global user-message metadata store (`USER_FILES`, `USER_CREATED_STORE`,
/// `USER_AGENT_STORE`, mentions/paths, comments, secrets, or inbox payloads) currently holds
/// entries. Callers may short-circuit collecting live user message IDs when `false` and call
/// [`prune_interners`] directly.
pub fn has_user_message_entries() -> bool {
    attachment::has_user_files()
        || USER_CREATED_COUNT.load(Ordering::Acquire) > 0
        || USER_AGENT_COUNT.load(Ordering::Acquire) > 0
        || crate::mention::has_entries()
        || crate::quote::has_entries()
        || secret::has_entries()
        || inbox::has_payloads()
}

/// Like [`retain_user_messages`], returning evicted `USER_FILES` attachment slices so callers can
/// drop multi-MiB inline blobs off the UI thread.
pub fn retain_user_messages_detached(keep: &dyn Fn(&str) -> bool) -> Vec<Arc<[Attachment]>> {
    let keep_live = |id: &str| keep(id) || cold_chunks::is_live_user_id(id);
    let evicted = attachment::retain_user_files_detached(&keep_live);
    let mut dropped = !evicted.is_empty();
    if USER_CREATED_COUNT.load(Ordering::Acquire) > 0 {
        let mut created = user_created_store().lock().unwrap_or_else(PoisonError::into_inner);
        let before = created.len();
        let mut dropped_model = false;
        created.retain(|id, entry| {
            let live = keep_live(id);
            dropped_model |= !live && entry.model.is_some();
            live
        });
        USER_CREATED_COUNT.store(created.len(), Ordering::Release);
        if created.len() != before { user_created_changed(); }
        if created.capacity() > created.len().saturating_mul(2).saturating_add(64) { created.shrink_to_fit(); }
        dropped |= dropped_model;
    }
    dropped |= retain_user_agents(&keep_live);
    crate::mention::retain_user_messages(&keep_live);
    crate::quote::retain_user_comments(&keep_live);
    secret::retain_user_secrets(&keep_live);
    dropped |= inbox::retain_inbox_payloads(&keep_live);
    prune_interners();
    if dropped { extras_changed(); }
    evicted
}

/// What the stores beside `Message::User` keep by message id (its files, creation times, mentions,
/// path attachments, comments), kept only for the messages `keep` names.
pub fn retain_user_messages(keep: &dyn Fn(&str) -> bool) { drop(retain_user_messages_detached(keep)); }

/// When user message `id` was sent (ms), once known: a reply's duration runs from it.
pub fn user_created(id: &str) -> Option<i64> {
    if USER_CREATED_COUNT.load(Ordering::Acquire) == 0 { return None; }
    user_created_store().lock().unwrap_or_else(PoisonError::into_inner).get(id).and_then(|e| e.model)
}

/// Positive creation time recorded via `mention::set_user_created`, sharing [`USER_CREATED_STORE`].
pub(crate) fn mention_user_created(id: &str) -> Option<i64> {
    if USER_CREATED_COUNT.load(Ordering::Acquire) == 0 { return None; }
    user_created_store()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .and_then(|e| (e.mention > 0).then_some(e.mention))
}

/// Records when user message `id` was sent (ms).
pub fn set_user_created(id: &str, at: i64) {
    set_user_created_pair(id, Some(at), None);
}

/// Updates the `model` and/or positive `mention` timestamp slots for `id` in one lookup.
pub(crate) fn set_user_created_pair(id: &str, model: Option<i64>, mention: Option<i64>) {
    let mention = mention.filter(|&at| at > 0);
    if model.is_none() && mention.is_none() { return; }
    let mut store = user_created_store().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(slot) = store.get_mut(id) {
        let mut changed = false;
        if let Some(at) = model && slot.model != Some(at) {
            slot.model = Some(at);
            changed = true;
        }
        if let Some(at) = mention && slot.mention != at {
            slot.mention = at;
            changed = true;
        }
        if changed { user_created_changed(); }
        return;
    }
    store.insert(id.to_owned(), UserCreated { model, mention: mention.unwrap_or(0) });
    USER_CREATED_COUNT.store(store.len(), Ordering::Release);
    user_created_changed();
}

/// Seeds `id`'s send time (ms) from a preview without overwriting an existing entry.
pub(crate) fn restore_user_created(id: &str, at: i64) {
    let mut store = user_created_store().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(slot) = store.get_mut(id) {
        if slot.model.is_none() {
            slot.model = Some(at);
            user_created_changed();
        }
        return;
    }
    store.insert(id.to_owned(), UserCreated { model: Some(at), mention: 0 });
    USER_CREATED_COUNT.store(store.len(), Ordering::Release);
    user_created_changed();
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Message {
    User { id: String, text: ProseText },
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

    pub fn parse(v: &Value) -> Option<Self> { v.as_str().and_then(Self::from_str) }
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

pub(super) fn s(v: &Value) -> String { v.as_str().unwrap_or("").to_owned() }

/// Shrinks a settled `String` when excess doubling capacity is significant
/// (`>= 64 B` slack, or `cap >= len * 2` with `>= 16 B` slack). Never called while streaming.
pub(super) fn shrink_string_slack(s: &mut String) {
    let slack = s.capacity().saturating_sub(s.len());
    if slack >= 64 || (slack >= 16 && s.capacity() >= s.len().saturating_mul(2)) {
        s.shrink_to_fit();
    }
}

/// A JSON array's strings.
pub(super) fn strings(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect();
    out.shrink_to_fit();
    out
}

pub(super) fn i(v: &Value) -> i64 { v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0) }

pub fn tokens_short(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}
