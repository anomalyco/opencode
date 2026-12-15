//! Pre-extracted header and timeline-projection summary for [`super::ToolPayload`], built in one
//! streaming pass so collapsed rows, turn folding, activity labels, structural hashes, and
//! background scans never expand raw `input` or `metadata` JSON into `serde_json::Value` trees.

mod builder;
mod memory;

use std::num::NonZeroU64;

use super::codemode::ExecuteSummary;
pub(crate) use super::input::{
    InputScanBuilder, count_write_lines, tool_title_from_scan, truncate_line,
};
pub use super::input::{CustomInputSummary, InputScanResult, one_line_prefix};
pub(crate) use builder::{MetaSummaryBuilder, summarize_file_entry};

/// Fast-path precheck matching `tools::files::Source::contents` (`completePatchContents`):
/// true only when `p` is a single-hunk full-context patch starting at line 0 or 1.
pub fn is_chainable_patch(p: &str) -> bool {
    let full = p.starts_with("diff --git ")
        || p.lines().any(|l| l.starts_with("--- ") && l.ends_with('\t'));
    if !full {
        return false;
    }
    let mut hunks = p.lines().filter(|l| l.starts_with("@@ -"));
    let Some(h) = hunks.next() else { return false };
    if hunks.next().is_some() {
        return false;
    }
    let Some(rest) = h.strip_prefix("@@ -") else { return false };
    let mut parts = rest.split_whitespace();
    let ok_side = |s: Option<&str>| {
        let num = s.unwrap_or("").trim_start_matches('+').split(',').next().unwrap_or("");
        matches!(num, "0" | "1")
    };
    ok_side(parts.next()) && ok_side(parts.next())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileChangeStatus {
    Added,
    Deleted,
    Modified,
}

impl FileChangeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Modified => "modified",
        }
    }

    pub(super) fn parse(s: &str) -> Option<Self> {
        match s {
            "added" => Some(Self::Added),
            "deleted" => Some(Self::Deleted),
            "modified" => Some(Self::Modified),
            _ => None,
        }
    }
}

/// One severity-1 LSP diagnostic entry (up to 3 per file) extracted from `metadata.diagnostics`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDiagnosticSummary {
    pub file: Box<str>,
    pub line: u64,
    pub character: u64,
    pub message: Box<str>,
}

/// Compact summary of one entry in `metadata.files` without its `patch` diff text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolFileSummary {
    pub raw_index: usize,
    pub file: Box<str>,
    pub additions: u64,
    pub deletions: u64,
    pub status: Option<FileChangeStatus>,
    pub has_patch: bool,
    pub script_valid: bool,
    pub patch_card: bool,
    pub chainable_patch: bool,
}

impl ToolFileSummary {
    pub fn is_card(&self) -> bool { self.has_patch && (self.additions > 0 || self.deletions > 0) }
}

/// State of the `"jobID"` key in tool `metadata`: distinguishes absent (`shows_changes_summary`),
/// explicit `null`, and non-null (`script_summary_from` + string id extraction).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum JobIdField {
    #[default]
    Absent,
    Null,
    NonNull(Option<Box<str>>),
}

impl JobIdField {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::NonNull(Some(s)) => Some(s),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KnownStatus {
    None,
    Running,
    Completed,
    Exited,
    Killed,
    Timeout,
}

impl KnownStatus {
    fn from_opt(s: Option<&str>) -> Option<Self> {
        match s {
            None => Some(Self::None),
            Some("running") => Some(Self::Running),
            Some("completed") => Some(Self::Completed),
            Some("exited") => Some(Self::Exited),
            Some("killed") => Some(Self::Killed),
            Some("timeout") => Some(Self::Timeout),
            Some(_) => None,
        }
    }

    fn as_str(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Running => Some("running"),
            Self::Completed => Some("completed"),
            Self::Exited => Some("exited"),
            Self::Killed => Some("killed"),
            Self::Timeout => Some("timeout"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobIdState {
    Absent,
    Null,
    NonNull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CountKind {
    MetaCount,
    MetaMatches,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExecuteFilesMeta {
    exec: Option<Box<ExecuteSummary>>,
    files_len: usize,
    files: Box<[ToolFileSummary]>,
    job_id: Option<Box<str>>,
    clean_output_lines: u32,
    job_state: JobIdState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MetaFields {
    pub(crate) error: Option<Box<str>>,
    pub(crate) meta_session_id: Option<Box<str>>,
    pub(crate) shell_id: Option<Box<str>>,
    pub(crate) job_id: JobIdField,
    pub(crate) meta_status: Option<Box<str>>,
    pub(crate) meta_name: Option<Box<str>>,
    pub(crate) meta_command: Option<Box<str>>,
    pub(crate) meta_count: Option<u64>,
    pub(crate) meta_matches: Option<u64>,
    pub(crate) exit: Option<i64>,
    pub(crate) diagnostics: Box<[ToolDiagnosticSummary]>,
    pub(crate) repeat_count: Option<u64>,
    pub(crate) source_call_id: Option<Box<str>>,
    pub(crate) loaded_len: Option<u32>,
    pub(crate) loaded: Box<[Box<str>]>,
    pub(crate) files_len: Option<u32>,
    pub(crate) files: Box<[ToolFileSummary]>,
    pub(crate) execute: Option<Box<ExecuteSummary>>,
    pub(crate) clean_output_lines: u32,
    pub(crate) acp: Option<Box<AcpMeta>>,
    pub(crate) sources_hash: u64,
}

/// Boxed cold payload for `metadata.title` and ACP passthrough metadata (`acpBackend`,
/// `acpInput` flags, and bounded `model=...` / `workspace=...` inline trigger args) so
/// `MetaFields` stays within its 304 B lock and `ToolSummary` stays within 112 B.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AcpMeta {
    pub(crate) title: Option<Box<str>>,
    pub(crate) model: Option<Box<str>>,
    pub(crate) workspace: Option<Box<str>>,
    pub(crate) flags: u8,
}

pub(crate) const ACP_HAS_INPUT: u8 = 1 << 0;
pub(crate) const ACP_HAS_DETAIL: u8 = 1 << 1;
pub(crate) const ACP_IS_BACKEND: u8 = 1 << 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum MetaDetail {
    #[default]
    None,
    /// Plain-metadata tool carrying pre-extracted output facts (`clean_output_lines` for collapsed
    /// `execute` Output rows, `sources_hash` for `websearch` `sources_chip` hashing).
    OutputFacts { clean_output_lines: u32, sources_hash: u64 },
    /// `glob` (`metadata.count`) or `grep` (`metadata.matches`).
    Count { value: u64, kind: CountKind },
    /// `read` (`metadata.loaded`).
    Loaded { len: usize, items: Box<[Box<str>]> },
    /// `edit` / `write` / `patch` (`metadata.files`, no diagnostics).
    Files { len: usize, items: Box<[ToolFileSummary]> },
    /// `shell` / `bash` (`shellID`, `exit`, standard `status`).
    Shell { shell_id: Option<Box<str>>, exit: i64, has_exit: bool, status: KnownStatus },
    /// Synthetic flattened inner call (`sourceCallID`, optional `repeatCount > 1`, standard `status`).
    Synthetic { source_call_id: Option<Box<str>>, repeat_count: Option<NonZeroU64>, status: KnownStatus },
    /// `subagent` / `task` (`sessionID`, optional standard `status`).
    Subagent { session_id: Box<str>, status: KnownStatus },
    /// `skill` (`metadata.name`).
    Skill(Box<str>),
    /// ACP passthrough parent tool (`metadata.title` and/or `metadata.acpInput` flags/args).
    Title(Box<AcpMeta>),
    /// Simple failed call (`error` only).
    Error(Box<str>),
    /// `execute` (`metadata.toolCalls` and/or `metadata.jobID`, plus `clean_output_lines` in padding).
    Execute {
        exec: Option<Box<ExecuteSummary>>,
        job_id: Option<Box<str>>,
        job_state: JobIdState,
        clean_output_lines: u32,
    },
    /// `execute` that also reports `metadata.files`.
    ExecuteFiles(Box<ExecuteFilesMeta>),
    /// Arbitrary multi-field combination not covered by a compact variant.
    Overflow(Box<MetaFields>),
}

const BIT_FROM_EXECUTE: u8 = 1 << 0;
const BIT_HAS_RAN: u8 = 1 << 1;
const BIT_WIRE_RAN: u8 = 1 << 2;
const BIT_HAS_CLEAN_OUTPUT: u8 = 1 << 3;
const BIT_OUTPUT_HAS_URLS: u8 = 1 << 4;
const BIT_BG_PLACEHOLDER: u8 = 1 << 5;
const WAIT_SHIFT: u32 = 6;

/// A claimed job result is delivered here instead of in a separate notice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum WaitOutput {
    #[default]
    StatusOnly,
    Result,
    FailedResult,
}

#[derive(Clone, Copy, Debug, Default, Eq)]
struct SummaryBits(u8);

impl PartialEq for SummaryBits {
    fn eq(&self, other: &Self) -> bool { (self.0 & !BIT_WIRE_RAN) == (other.0 & !BIT_WIRE_RAN) }
}

/// Complete collapsed/projection summary for a [`super::ToolPayload`] (`112 B` on 64-bit).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolSummary {
    pub input: InputScanResult,
    pub metadata_hash: u64,
    ran_raw: i64,
    meta: MetaDetail,
    pub shell_message: bool,
    pub timeout: bool,
    pub interrupted: bool,
    pub truncated: bool,
    pub script_error: bool,
    pub meta_error: Option<bool>,
    pub meta_background: Option<bool>,
    bits: SummaryBits,
}

macro_rules! meta_accessors {
    ($($(#[$attr:meta])* $vis:vis fn $name:ident(&self) -> $ret:ty { $($pat:pat => $val:expr),+ ; _ => $def:expr })*) => {
        $(
            $(#[$attr])*
            $vis fn $name(&self) -> $ret {
                match &self.meta { $($pat => $val,)+ _ => $def }
            }
        )*
    };
}

impl ToolSummary {
    /// Rebinds a worker-prepared settled [`ToolSummary`] to the existing running tool call's
    /// `input`, `ran` timestamp, and `metadata_hash` in O(1) without rescanning or decompressing.
    pub(crate) fn rebind_from_running(
        &mut self,
        input: InputScanResult,
        ran: Option<i64>,
        metadata_hash: u64,
        keep_clean_output_lines: bool,
    ) {
        self.input = input;
        self.metadata_hash = metadata_hash;
        if let Some(r) = ran {
            self.ran_raw = r;
            self.bits.0 |= BIT_HAS_RAN | BIT_WIRE_RAN;
        }
        if !keep_clean_output_lines {
            match &mut self.meta {
                MetaDetail::OutputFacts { clean_output_lines, sources_hash } => {
                    *clean_output_lines = 0;
                    if *sources_hash == 0 {
                        self.meta = MetaDetail::None;
                    }
                }
                MetaDetail::Execute { clean_output_lines, .. } => *clean_output_lines = 0,
                MetaDetail::ExecuteFiles(ef) => ef.clean_output_lines = 0,
                MetaDetail::Overflow(o) => o.clean_output_lines = 0,
                _ => {}
            }
        }
    }

    /// Derived single-line tool title from `(name, self.input)`.
    pub fn title(&self, name: &str) -> String { tool_title_from_scan(name, &self.input) }
    pub fn ran(&self) -> Option<i64> { (self.bits.0 & BIT_HAS_RAN != 0).then_some(self.ran_raw) }
    pub(crate) fn has_wire_ran(&self) -> bool { self.bits.0 & BIT_WIRE_RAN != 0 }
    pub fn from_execute(&self) -> bool { self.bits.0 & BIT_FROM_EXECUTE != 0 }
    /// Whether settled output is non-empty after stripping ANSI + trimming and != `"undefined"`.
    pub fn has_clean_output(&self) -> bool { self.bits.0 & BIT_HAS_CLEAN_OUTPUT != 0 }
    /// Whether settled output (`<= 8192 B`) contains at least one `http(s)://` URL.
    pub fn output_has_urls(&self) -> bool { self.bits.0 & BIT_OUTPUT_HAS_URLS != 0 }
    /// Whether settled output matches the server's backgrounded `execute` placeholder for `jobID`.
    pub fn is_bg_placeholder(&self) -> bool { self.bits.0 & BIT_BG_PLACEHOLDER != 0 }
    pub fn wait_output(&self) -> WaitOutput {
        match self.bits.0 >> WAIT_SHIFT {
            1 => WaitOutput::Result,
            2 => WaitOutput::FailedResult,
            _ => WaitOutput::StatusOnly,
        }
    }
    /// Precomputed `\n`-delimited line count of cleaned, trimmed output for collapsed `execute` rows.
    pub fn clean_output_lines(&self) -> Option<usize> {
        let n = match &self.meta {
            MetaDetail::OutputFacts { clean_output_lines, .. }
            | MetaDetail::Execute { clean_output_lines, .. } => *clean_output_lines,
            MetaDetail::ExecuteFiles(ef) => ef.clean_output_lines,
            MetaDetail::Overflow(o) => o.clean_output_lines,
            _ => 0,
        };
        (n > 0).then_some(n as usize)
    }
    /// Precomputed deterministic structural hash of `## [title](url)` websearch result URLs.
    pub fn websearch_sources_hash(&self) -> u64 {
        match &self.meta {
            MetaDetail::OutputFacts { sources_hash, .. } => *sources_hash,
            MetaDetail::Overflow(o) => o.sources_hash,
            _ => 0,
        }
    }

    meta_accessors! {
        pub fn error(&self) -> Option<&str> { MetaDetail::Error(e) => Some(e), MetaDetail::Overflow(o) => o.error.as_deref(); _ => None }
        pub fn meta_session_id(&self) -> Option<&str> { MetaDetail::Subagent { session_id, .. } => Some(session_id), MetaDetail::Overflow(o) => o.meta_session_id.as_deref(); _ => None }
        pub fn shell_id(&self) -> Option<&str> { MetaDetail::Shell { shell_id, .. } => shell_id.as_deref(), MetaDetail::Overflow(o) => o.shell_id.as_deref(); _ => None }
        pub fn job_id_str(&self) -> Option<&str> { MetaDetail::Execute { job_id, job_state: JobIdState::NonNull, .. } => job_id.as_deref(), MetaDetail::ExecuteFiles(ef) => if ef.job_state == JobIdState::NonNull { ef.job_id.as_deref() } else { None }, MetaDetail::Overflow(o) => o.job_id.as_str(); _ => None }
        pub fn job_id_is_absent(&self) -> bool { MetaDetail::Execute { job_state, .. } => *job_state == JobIdState::Absent, MetaDetail::ExecuteFiles(ef) => ef.job_state == JobIdState::Absent, MetaDetail::Overflow(o) => matches!(o.job_id, JobIdField::Absent); _ => true }
        pub fn job_id_is_non_null(&self) -> bool { MetaDetail::Execute { job_state, .. } => *job_state == JobIdState::NonNull, MetaDetail::ExecuteFiles(ef) => ef.job_state == JobIdState::NonNull, MetaDetail::Overflow(o) => matches!(o.job_id, JobIdField::NonNull(_)); _ => false }
        pub fn meta_status(&self) -> Option<&str> { MetaDetail::Shell { status, .. } | MetaDetail::Synthetic { status, .. } | MetaDetail::Subagent { status, .. } => status.as_str(), MetaDetail::Overflow(o) => o.meta_status.as_deref(); _ => None }
        pub fn meta_name(&self) -> Option<&str> { MetaDetail::Skill(n) => Some(n), MetaDetail::Overflow(o) => o.meta_name.as_deref(); _ => None }
        pub fn meta_title(&self) -> Option<&str> { MetaDetail::Title(a) => a.title.as_deref(), MetaDetail::Overflow(o) => o.acp.as_deref().and_then(|a| a.title.as_deref()); _ => None }
        pub fn has_acp_input(&self) -> bool { MetaDetail::Title(a) => a.flags & ACP_HAS_INPUT != 0, MetaDetail::Overflow(o) => o.acp.as_deref().is_some_and(|a| a.flags & ACP_HAS_INPUT != 0); _ => false }
        pub fn is_acp_backend(&self) -> bool { MetaDetail::Title(a) => a.flags & ACP_IS_BACKEND != 0, MetaDetail::Overflow(o) => o.acp.as_deref().is_some_and(|a| a.flags & ACP_IS_BACKEND != 0); _ => false }
        pub fn acp_meta_model(&self) -> Option<&str> { MetaDetail::Title(a) => a.model.as_deref(), MetaDetail::Overflow(o) => o.acp.as_deref().and_then(|a| a.model.as_deref()); _ => None }
        pub fn acp_meta_workspace(&self) -> Option<&str> { MetaDetail::Title(a) => a.workspace.as_deref(), MetaDetail::Overflow(o) => o.acp.as_deref().and_then(|a| a.workspace.as_deref()); _ => None }
        pub fn meta_command(&self) -> Option<&str> { MetaDetail::Overflow(o) => o.meta_command.as_deref(); _ => None }
        pub fn meta_count(&self) -> Option<u64> { MetaDetail::Count { value, kind: CountKind::MetaCount } => Some(*value), MetaDetail::Overflow(o) => o.meta_count; _ => None }
        pub fn meta_matches(&self) -> Option<u64> { MetaDetail::Count { value, kind: CountKind::MetaMatches } => Some(*value), MetaDetail::Overflow(o) => o.meta_matches; _ => None }
        pub fn exit(&self) -> Option<i64> { MetaDetail::Shell { exit, has_exit: true, .. } => Some(*exit), MetaDetail::Overflow(o) => o.exit; _ => None }
        pub fn diagnostics(&self) -> &[ToolDiagnosticSummary] { MetaDetail::Overflow(o) => &o.diagnostics; _ => &[] }
        pub fn repeat_count(&self) -> Option<u64> { MetaDetail::Synthetic { repeat_count, .. } => repeat_count.map(NonZeroU64::get), MetaDetail::Overflow(o) => o.repeat_count; _ => None }
        /// Raw non-empty `metadata.sourceCallID` regardless of `fromExecute`.
        pub fn raw_source_call_id(&self) -> Option<&str> { MetaDetail::Synthetic { source_call_id, .. } => source_call_id.as_deref(), MetaDetail::Overflow(o) => o.source_call_id.as_deref(); _ => None }
        pub fn loaded_len(&self) -> Option<usize> { MetaDetail::Loaded { len, .. } => Some(*len), MetaDetail::Overflow(o) => o.loaded_len.map(|n| n as usize); _ => None }
        pub fn loaded(&self) -> &[Box<str>] { MetaDetail::Loaded { items, .. } => items, MetaDetail::Overflow(o) => &o.loaded; _ => &[] }
        pub fn files_len(&self) -> Option<usize> { MetaDetail::Files { len, .. } => Some(*len), MetaDetail::ExecuteFiles(ef) => Some(ef.files_len), MetaDetail::Overflow(o) => o.files_len.map(|n| n as usize); _ => None }
        pub fn files(&self) -> &[ToolFileSummary] { MetaDetail::Files { items, .. } => items, MetaDetail::ExecuteFiles(ef) => &ef.files, MetaDetail::Overflow(o) => &o.files; _ => &[] }
        pub fn execute(&self) -> Option<&ExecuteSummary> { MetaDetail::Execute { exec, .. } => exec.as_deref(), MetaDetail::ExecuteFiles(ef) => ef.exec.as_deref(), MetaDetail::Overflow(o) => o.execute.as_deref(); _ => None }
    }

    pub fn include(&self) -> Option<&str> { self.input.include().filter(|s| !s.is_empty()) }
    pub fn query(&self) -> Option<&str> { self.input.query().filter(|s| !s.is_empty()) }
    pub fn namespace(&self) -> Option<&str> { self.input.namespace().map(str::trim).filter(|s| !s.is_empty()) }
    pub fn llm_subtitle(&self) -> Option<&str> { self.input.llm_subtitle() }

    /// Subtitle fallback order for `tools::lists::generic`: first non-empty of
    /// `["description", "query", "url", "path", "pattern", "name"]`.
    pub fn generic_subtitle(&self) -> Option<&str> {
        [
            self.input.description(),
            self.input.query(),
            self.input.url(),
            self.input.raw_path(),
            self.input.pattern(),
            self.input.input_name(),
        ]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
    }

    /// Non-empty `input["agent"]`, else non-empty `input["subagent_type"]` (`events::tool_event`).
    pub fn agent_non_empty(&self) -> Option<&str> {
        self.input
            .raw_agent()
            .filter(|s| !s.is_empty())
            .or_else(|| self.input.raw_subagent_type().filter(|s| !s.is_empty()))
    }

    /// `input["agent"].as_str().or(input["subagent_type"].as_str()).unwrap_or("")` (`subagents::cache`).
    pub fn agent_or_subagent_type(&self) -> &str {
        self.input.raw_agent().or_else(|| self.input.raw_subagent_type()).unwrap_or("")
    }

    pub fn input_session_id(&self) -> Option<&str> { self.input.input_session_id().filter(|s| !s.is_empty()) }

    pub fn subagent_session(&self) -> Option<&str> {
        self.meta_session_id().filter(|s| !s.is_empty()).or_else(|| self.input_session_id())
    }

    pub fn command(&self) -> Option<&str> {
        self.input.command().filter(|s| !s.is_empty()).or_else(|| self.meta_command().filter(|s| !s.is_empty()))
    }

    /// `skill_name`: non-empty `metadata.name`, else `input.id`, else `input.name`.
    pub fn skill_name(&self) -> Option<&str> {
        self.meta_name()
            .filter(|s| !s.is_empty())
            .or_else(|| self.input.input_id().filter(|s| !s.is_empty()))
            .or_else(|| self.input.input_name().filter(|s| !s.is_empty()))
    }

    pub fn source_call_id(&self) -> Option<&str> {
        self.from_execute().then(|| self.raw_source_call_id().filter(|s| !s.is_empty())).flatten()
    }

    /// Matches `tools::files::draws_card`.
    pub fn draws_card(&self) -> bool {
        if self.files_len().is_some_and(|n| n > 0) {
            return self.files().iter().any(|f| f.patch_card);
        }
        self.input.input_draws_card
    }

    /// O(1) check for whether an ACP passthrough parent tool has expandable detail in `input` or
    /// `metadata.acpInput` without parsing raw JSON.
    pub fn has_acp_detail(&self) -> bool {
        let meta_detail = match &self.meta {
            MetaDetail::Title(a) => a.flags & ACP_HAS_DETAIL != 0,
            MetaDetail::Overflow(o) => o.acp.as_deref().is_some_and(|a| a.flags & ACP_HAS_DETAIL != 0),
            _ => false,
        };
        meta_detail || self.input.custom().is_some_and(|ci| ci.has_acp_detail)
    }

    pub fn execute_has_error_call(&self) -> bool { self.execute().is_some_and(|e| e.has_error_call) }

    pub(crate) fn has_compressible(&self) -> bool {
        self.execute().is_some_and(ExecuteSummary::has_compressible)
    }

    pub(crate) fn compress_in_place(&mut self) -> bool {
        let exec = match &mut self.meta {
            MetaDetail::Execute { exec, .. } => exec.as_deref_mut(),
            MetaDetail::ExecuteFiles(ef) => ef.exec.as_deref_mut(),
            MetaDetail::Overflow(o) => o.execute.as_deref_mut(),
            _ => None,
        };
        exec.is_some_and(ExecuteSummary::compress_in_place)
    }

    pub(crate) fn compressed_meta_count(&self) -> u8 {
        self.execute().map_or(0, ExecuteSummary::compressed_meta_count)
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<MetaDetail>() == 32);
    assert!(std::mem::size_of::<ToolSummary>() <= 112);
    assert!(std::mem::size_of::<ToolFileSummary>() == 48);
    assert!(std::mem::size_of::<ToolDiagnosticSummary>() == 48);
    assert!(std::mem::size_of::<ExecuteFilesMeta>() <= 56);
    assert!(std::mem::size_of::<MetaFields>() <= 304);
    assert!(std::mem::size_of::<MetaSummaryBuilder>() <= 336);
};
