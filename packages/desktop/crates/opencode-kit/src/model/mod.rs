//! OpenCode's data as this app sees it: projects, sessions and transcripts, parsed leniently
//! from the server's JSON (`/api/project`, `/api/session`, `/api/session/:id/message`) and
//! kept current by the same events `/api/event` streams.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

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
mod pending;
mod plugin;
pub mod preview;
mod prose;
mod reasoning;
pub(crate) mod secret;
mod tool;
pub(crate) mod transcript;
pub mod turn;

pub use assistant::{Assistant, AssistantCold};
pub use attachment::{Attachment, base64_decode, has_user_files, media_hash, parse_attachment, parse_user_attachments, prompt_extras_generation, retain_user_files_grace_detached, set_user_files, user_files, user_files_bytes};
pub use automation::{AutomationAction, AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTarget, AutomationTime, AutomationTrigger, parse_automation, parse_automations};
pub use background_result::{BackgroundResult, BackgroundResultKind, parse_background_result};
pub use catalog::{AttachmentInput, FREE_GROUP_KEY, FreeSplit, Model, ModelGroup, ModelGroupName, ModelPromotion, ModelSpeed, split_free_models};
pub use cold_chunks::{COLD_CHUNK_TARGET_BYTES, ColdChunk, PackEffect, PackEvent, Packing};
pub(crate) use attachment::extras_changed;
use attachment::parse_attachments;
pub use compaction::{Compaction, CompactionStatus};
pub use console_extensions::{CONSOLE_URL, ConsoleMcp, ConsoleMcpLinks, ConsoleWorkspace, console_mcp_links, console_mcps, console_skill_link, console_workspace};
pub use go_refusal::{GoAction, GoActionKind, GoFundingSource, GoProduct, GoReason, GoRefusal, GoWindow, decode_go_limit_legacy, decode_go_refusal, has_raw_go_action, legacy_go_link, parse_iso_ms};
pub use inbox::{Delivery, Inbox, InboxChange, InboxItem, NoticeEffect, NoticeEvent, NoticeState, forget_inbox_payload, inbox_payload, parse_inbox_item, step_notice};
pub use intern::{
    InternedDir, InternedStr, InternedToolName, OptInternedStr, OptParentId, OptSharedStr,
    OptTimestamp, PackedTokens, SessionMetadata, SharedStr, intern_agent, intern_agent_opt,
    intern_directory, intern_model, intern_model_opt, intern_parent, intern_parent_opt,
    intern_project, intern_tool_name, interner_table_bytes, prune_interners,
};
pub use job::{JobInfo, JobKind, JobKindFilter, JobListQuery, JobLoadPhase, JobStatus, JobTime, JobTracker, JobTrackerEffect, JobTrackerEvent, in_session_tree, is_job_event, merge_job_list, parse_job, parse_job_updated, parse_jobs};
pub use notice::{Finished, Notice, NoticeKind, Outcome, Retry, StepError, is_notice_event, parse_inbox_notice};
pub use parse::{MessageStub, MessageStubKind, WireMessagePage, parse_fixture_json, parse_message, parse_messages, parse_projects, parse_session, parse_sessions, parse_wire_page};
pub use pending::{Field, FieldKind, FieldOption, Pending, parse_form, parse_permission};
pub use secret::{AttachedSecret, EnvSecretScope, EnvSecretSummary, SecretRequestMeta, is_valid_secret_name, normalize_secret_name, parse_attached_secrets, parse_secret_command_name, parse_secret_summaries, parse_secret_summary, set_user_secrets, user_secrets};
pub use plugin::{PluginFeatures, PluginInfo, PluginSource, PluginState, SkillInfo, parse_plugin, parse_plugins, parse_skill, parse_skills, plugin_labels};
pub use prose::{ProseText, ProseTopKind};
pub use reasoning::{ReasoningText, reasoning_heading};
pub use tool::{CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, CollapsedCallStatus, CollapsedCallSummary, CustomInputSummary, ExecuteGroupFacts, ExecuteScriptCounts, ExecuteSummary, FLATTEN_THRESHOLD, FileChangeStatus, InputScanResult, JobIdField, ToolDiagnosticSummary, ToolFileSummary, ToolPayload, ToolPayloadBytes, ToolSummary, current_tool_name, is_chainable_patch, normalize_codemode_tool_name, one_line_prefix, release_tls_zstd_contexts, split_tool_namespace, tool_error_metadata};
pub use transcript::{TextAppendProof, Transcript, UNSEEN};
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
pub fn is_default_effort(s: &str) -> bool { s.is_empty() || s == "default" }

/// Display label for a model effort/variant ID (`"xhigh"` -> `"XHigh"`, `"high-reasoning"` -> `"High Reasoning"`).
pub fn effort_label(s: &str) -> String {
    if s.eq_ignore_ascii_case("xhigh") {
        return "XHigh".into();
    }
    s.split(['-', '_']).filter(|w| !w.is_empty()).map(capitalize).collect::<Vec<_>>().join(" ")
}

/// How a session's latest run ended (`outcome`: `"succeeded"`, `"failed"`, `"interrupted"`).
/// Rare non-standard values spill losslessly to [`SessionRare::custom_outcome`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SessionOutcome {
    #[default]
    None = 0,
    Succeeded = 1,
    Failed = 2,
    Interrupted = 3,
    Custom = 4,
}

impl SessionOutcome {
    pub fn parse(raw: Option<&str>) -> (Self, Option<Box<str>>) {
        match raw {
            None => (Self::None, None),
            Some("succeeded") => (Self::Succeeded, None),
            Some("failed") => (Self::Failed, None),
            Some("interrupted") => (Self::Interrupted, None),
            Some(other) => (Self::Custom, Some(Box::from(other))),
        }
    }

    pub const fn as_known_str(self) -> Option<&'static str> {
        match self {
            Self::Succeeded => Some("succeeded"),
            Self::Failed => Some("failed"),
            Self::Interrupted => Some("interrupted"),
            Self::None | Self::Custom => None,
        }
    }
}

/// Staged revert and non-standard outcome strings boxed out of [`SessionCold`] (`8 B` when `None`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SessionRare {
    /// The message a staged revert rewinds to (`revert.messageID`): it and everything after it is hidden.
    pub revert: Option<Box<str>>,
    /// Fallback string when [`SessionInfo::outcome`] is [`SessionOutcome::Custom`].
    pub custom_outcome: Option<Box<str>>,
}

impl SessionRare {
    pub const fn is_empty(&self) -> bool {
        self.revert.is_none() && self.custom_outcome.is_none()
    }

    pub fn pack(revert: Option<Box<str>>, custom_outcome: Option<Box<str>>) -> Option<Box<Self>> {
        if revert.is_none() && custom_outcome.is_none() {
            None
        } else {
            Some(Box::new(Self { revert, custom_outcome }))
        }
    }
}

/// Rarely populated per-session fields boxed out of [`SessionInfo`] (`8 B` when `None`, `24 B` boxed).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SessionCold {
    /// When the session was archived (`time.archived`).
    pub archived: OptTimestamp,
    /// The session's `metadata`, which the server copies onto every child it starts.
    pub metadata: SessionMetadata,
    /// Staged revert boundary and non-standard outcome fallback (`8 B` when `None`).
    pub rare: Option<Box<SessionRare>>,
}

impl SessionCold {
    pub const fn is_empty(&self) -> bool {
        self.archived.is_none() && self.metadata.is_empty() && self.rare.is_none()
    }

    pub fn pack(
        revert: Option<Box<str>>,
        custom_outcome: Option<Box<str>>,
        archived: OptTimestamp,
        metadata: SessionMetadata,
    ) -> Option<Box<Self>> {
        let rare = SessionRare::pack(revert, custom_outcome);
        if archived.is_none() && metadata.is_empty() && rare.is_none() {
            None
        } else {
            Some(Box::new(Self { archived, metadata, rare }))
        }
    }
}

#[derive(Debug, Default)]
pub struct SessionInfo {
    pub id: SharedStr,
    pub parent: OptParentId,
    pub project: OptInternedStr,
    pub title: Box<str>,
    pub directory: InternedDir,
    pub updated: i64,
    pub model: Option<Arc<ModelRef>>,
    pub cost: f64,
    /// When the session last went idle and when someone last viewed it (`time.idle`,
    /// `time.viewed`): unread while it went idle after the last view.
    pub idle: OptTimestamp,
    pub viewed: OptTimestamp,
    /// When its latest run started (`time.busy`).
    pub busy: OptTimestamp,
    /// The session's agent, when it was created (`time.created`), and how its last run ended
    /// (`outcome`: "succeeded", "failed", "interrupted").
    pub agent: OptInternedStr,
    pub created: i64,
    /// Rarely populated fields (`archived`, `metadata`, plus boxed `rare` revert/custom outcome),
    /// boxed out of inline layout.
    pub cold: Option<Box<SessionCold>>,
    pub outcome: SessionOutcome,
    /// Whether a desktop holds the session's browser.
    pub browser: BrowserGrant,
}

impl Clone for SessionInfo {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            parent: self.parent.clone(),
            project: self.project.clone(),
            title: self.title.clone(),
            directory: self.directory.share(),
            updated: self.updated,
            model: self.model.clone(),
            cost: self.cost,
            idle: self.idle,
            viewed: self.viewed,
            busy: self.busy,
            agent: self.agent.clone(),
            created: self.created,
            outcome: self.outcome,
            cold: self.cold.clone(),
            browser: self.browser,
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SessionMetadata>() == 8);
    assert!(size_of::<SessionRare>() == 32);
    assert!(size_of::<SessionCold>() == 24);
    assert!(size_of::<SessionInfo>() == 136);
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
    /// When it was last active: `time.updated`, else `time.created` (`updated ?? created`).
    pub fn active_ms(&self) -> i64 { if self.updated > 0 { self.updated } else { self.created } }
    pub fn unread(&self) -> bool { self.idle.is_some_and(|i| self.viewed.is_none_or(|v| i > v)) }
    #[inline] pub fn model_ref(&self) -> Option<&ModelRef> { self.model.as_deref() }
    #[inline] pub fn revert(&self) -> Option<&str> { self.cold.as_deref().and_then(|c| c.rare.as_deref()).and_then(|r| r.revert.as_deref()) }
    #[inline] pub fn has_revert(&self) -> bool { self.revert().is_some() }
    #[inline] pub fn archived(&self) -> OptTimestamp { self.cold.as_deref().map_or(OptTimestamp::NONE, |c| c.archived) }
    #[inline] pub fn is_archived(&self) -> bool { self.archived().is_some() }
    #[inline] pub fn metadata(&self) -> &SessionMetadata { self.cold.as_deref().map_or(&SessionMetadata::EMPTY, |c| &c.metadata) }
    #[inline] pub fn cold(&self) -> Option<&SessionCold> { self.cold.as_deref() }

    #[inline]
    pub fn outcome_str(&self) -> Option<&str> {
        match self.outcome {
            SessionOutcome::Custom => self.cold.as_deref().and_then(|c| c.rare.as_deref()).and_then(|r| r.custom_outcome.as_deref()),
            other => other.as_known_str(),
        }
    }

    fn update_rare(&mut self, value: Option<Box<str>>, slot: impl FnOnce(&mut SessionRare) -> &mut Option<Box<str>>) {
        if let Some(v) = value {
            let cold = self.cold.get_or_insert_with(Default::default);
            *slot(cold.rare.get_or_insert_with(Default::default)) = Some(v);
        } else if let Some(cold) = self.cold.as_deref_mut() {
            if let Some(rare) = cold.rare.as_deref_mut() {
                *slot(rare) = None;
                if rare.is_empty() {
                    cold.rare = None;
                }
            }
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }

    pub fn set_outcome(&mut self, value: Option<&str>) {
        let (outcome, custom) = SessionOutcome::parse(value);
        self.outcome = outcome;
        self.update_rare(custom, |r| &mut r.custom_outcome);
    }

    pub fn set_revert(&mut self, value: Option<String>) {
        self.update_rare(value.map(Box::<str>::from), |r| &mut r.revert);
    }

    pub fn set_archived(&mut self, archived: OptTimestamp) {
        if archived.is_some() {
            self.cold.get_or_insert_with(Default::default).archived = archived;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.archived = OptTimestamp::NONE;
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }

    pub fn set_metadata(&mut self, metadata: SessionMetadata) {
        if !metadata.is_empty() {
            self.cold.get_or_insert_with(Default::default).metadata = metadata;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.metadata = SessionMetadata::EMPTY;
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }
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

pub(crate) static USER_CREATED_STORE: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();

/// User messages' creation times, by message id, as [`user_files`] keeps their files.
fn user_created_store() -> &'static Mutex<HashMap<String, i64>> { USER_CREATED_STORE.get_or_init(Default::default) }

/// Like [`retain_user_messages`], returning evicted `USER_FILES` attachment slices so callers can
/// drop multi-MiB inline blobs off the UI thread.
pub fn retain_user_messages_detached(keep: &dyn Fn(&str) -> bool) -> Vec<Arc<[Attachment]>> {
    let keep_live = |id: &str| keep(id) || cold_chunks::is_live_user_id(id);
    let evicted = attachment::retain_user_files_detached(&keep_live);
    let mut dropped = !evicted.is_empty();
    {
        let mut created = user_created_store().lock().unwrap_or_else(PoisonError::into_inner);
        let before = created.len();
        created.retain(|id, _| keep_live(id));
        if created.capacity() > created.len().saturating_mul(2).saturating_add(64) { created.shrink_to_fit(); }
        dropped |= created.len() != before;
    }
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
    user_created_store().lock().unwrap_or_else(PoisonError::into_inner).get(id).copied()
}

/// Records when user message `id` was sent (ms).
pub fn set_user_created(id: &str, at: i64) {
    user_created_store().lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_owned(), at);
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
        if self.gens.len() != self.items.len() { return None; }
        NonZeroU64::new(*self.gens.get(index)?)
    }

    pub fn restamp(&mut self) {
        self.gens.clear();
        self.gens.extend((0..self.items.len()).map(|_| next_part_gen()));
    }

    pub fn push(&mut self, part: Part) { self.items.push(part); self.gens.push(next_part_gen()); }
    pub fn set(&mut self, index: usize, part: Part) { self.items[index] = part; self.gens[index] = next_part_gen(); }

    pub fn update<R>(&mut self, index: usize, f: impl FnOnce(&mut Part) -> R) -> Option<R> {
        let out = f(self.items.get_mut(index)?);
        if let Some(g) = self.gens.get_mut(index) { *g = next_part_gen(); }
        Some(out)
    }

    pub fn update_first<R>(&mut self, f: impl FnOnce(&mut Part) -> R) -> Option<R> { self.update(0, f) }
    pub fn update_last<R>(&mut self, f: impl FnOnce(&mut Part) -> R) -> Option<R> { self.update(self.items.len().checked_sub(1)?, f) }

    /// Visits each part mutably; bumps `part_gen` for every slot where `f` returns `true`.
    pub fn update_each(&mut self, mut f: impl FnMut(usize, &mut Part) -> bool) -> bool {
        let mut any = false;
        for (i, item) in self.items.iter_mut().enumerate() {
            if f(i, item) {
                if let Some(g) = self.gens.get_mut(i) { *g = next_part_gen(); }
                any = true;
            }
        }
        any
    }

    pub fn retain(&mut self, mut f: impl FnMut(&Part) -> bool) {
        let gens = &mut self.gens;
        let (mut read, mut write) = (0usize, 0usize);
        self.items.retain(|part| {
            let keep = f(part);
            if keep {
                if write != read { gens[write] = gens[read]; }
                write += 1;
            }
            read += 1;
            keep
        });
        gens.truncate(write);
    }

    /// Trims excess doubling capacity on a settled step's part vectors, settles text and reasoning
    /// parts into precomputed/compressed `ColdStr` storage, and compresses settled
    /// `Completed | Error` tool payloads, without bumping `part_gen` (logical contents are
    /// unchanged).
    pub(super) fn shrink_settled(&mut self) {
        for part in &mut self.items {
            match part {
                Part::Text { text } => {
                    text.settle();
                }
                Part::Reasoning { text, .. } => {
                    text.settle();
                }
                Part::Tool(tool)
                    if matches!(tool.status, ToolStatus::Completed | ToolStatus::Error) =>
                {
                    tool.payload.compress_settled();
                }
                Part::Tool(_) => {}
            }
        }
        if self.items.capacity() > self.items.len() { self.items.shrink_to_fit(); }
        if self.gens.capacity() > self.gens.len() { self.gens.shrink_to_fit(); }
    }
}

impl std::ops::Deref for Parts {
    type Target = [Part];
    fn deref(&self) -> &[Part] { &self.items }
}

impl From<Vec<Part>> for Parts { fn from(items: Vec<Part>) -> Self { Self::from_vec(items) } }
impl<const N: usize> From<[Part; N]> for Parts { fn from(items: [Part; N]) -> Self { Self::from_vec(Vec::from(items)) } }
impl FromIterator<Part> for Parts { fn from_iter<I: IntoIterator<Item = Part>>(iter: I) -> Self { Self::from_vec(iter.into_iter().collect()) } }

impl<'a> IntoIterator for &'a Parts {
    type Item = &'a Part;
    type IntoIter = std::slice::Iter<'a, Part>;
    fn into_iter(self) -> Self::IntoIter { self.items.iter() }
}

impl IntoIterator for Parts {
    type Item = Part;
    type IntoIter = std::vec::IntoIter<Part>;
    fn into_iter(self) -> Self::IntoIter { self.items.into_iter() }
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
