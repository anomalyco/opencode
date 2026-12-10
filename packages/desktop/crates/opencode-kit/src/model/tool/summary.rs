//! Pre-extracted header and timeline-projection summary for [`super::ToolPayload`], built in one
//! streaming pass so collapsed rows, turn folding, activity labels, structural hashes, and
//! background scans never expand raw `input` or `metadata` JSON into `serde_json::Value` trees.

use std::num::NonZeroU64;

use super::codemode::ExecuteSummary;
pub(crate) use super::input::{
    InputScanBuilder, count_write_lines, tool_title_from_scan, truncate_line,
};
pub use super::input::{CustomInputSummary, InputScanResult, one_line_prefix};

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
    pub(crate) loaded_len: Option<usize>,
    pub(crate) loaded: Box<[Box<str>]>,
    pub(crate) files_len: Option<usize>,
    pub(crate) files: Box<[ToolFileSummary]>,
    pub(crate) execute: Option<Box<ExecuteSummary>>,
    pub(crate) clean_output_lines: u32,
    pub(crate) sources_hash: u64,
}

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
        pub fn meta_command(&self) -> Option<&str> { MetaDetail::Overflow(o) => o.meta_command.as_deref(); _ => None }
        pub fn meta_count(&self) -> Option<u64> { MetaDetail::Count { value, kind: CountKind::MetaCount } => Some(*value), MetaDetail::Overflow(o) => o.meta_count; _ => None }
        pub fn meta_matches(&self) -> Option<u64> { MetaDetail::Count { value, kind: CountKind::MetaMatches } => Some(*value), MetaDetail::Overflow(o) => o.meta_matches; _ => None }
        pub fn exit(&self) -> Option<i64> { MetaDetail::Shell { exit, has_exit: true, .. } => Some(*exit), MetaDetail::Overflow(o) => o.exit; _ => None }
        pub fn diagnostics(&self) -> &[ToolDiagnosticSummary] { MetaDetail::Overflow(o) => &o.diagnostics; _ => &[] }
        pub fn repeat_count(&self) -> Option<u64> { MetaDetail::Synthetic { repeat_count, .. } => repeat_count.map(NonZeroU64::get), MetaDetail::Overflow(o) => o.repeat_count; _ => None }
        /// Raw non-empty `metadata.sourceCallID` regardless of `fromExecute`.
        pub fn raw_source_call_id(&self) -> Option<&str> { MetaDetail::Synthetic { source_call_id, .. } => source_call_id.as_deref(), MetaDetail::Overflow(o) => o.source_call_id.as_deref(); _ => None }
        pub fn loaded_len(&self) -> Option<usize> { MetaDetail::Loaded { len, .. } => Some(*len), MetaDetail::Overflow(o) => o.loaded_len; _ => None }
        pub fn loaded(&self) -> &[Box<str>] { MetaDetail::Loaded { items, .. } => items, MetaDetail::Overflow(o) => &o.loaded; _ => &[] }
        pub fn files_len(&self) -> Option<usize> { MetaDetail::Files { len, .. } => Some(*len), MetaDetail::ExecuteFiles(ef) => Some(ef.files_len), MetaDetail::Overflow(o) => o.files_len; _ => None }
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

    /// Heap bytes of cold sub-structs boxed by this summary (plus any nested `InputScanResult`
    /// overflow boxes inside `ExecuteSummary::collapsed`).
    pub(crate) fn boxed_bytes(&self) -> usize {
        let meta_box = match &self.meta {
            MetaDetail::ExecuteFiles(_) => std::mem::size_of::<ExecuteFilesMeta>(),
            MetaDetail::Overflow(_) => std::mem::size_of::<MetaFields>(),
            _ => 0,
        };
        let exec_inner = self.execute().map_or(0, |e| {
            e.collapsed.as_deref().map_or(0, |list| {
                list.iter().fold(0usize, |acc, c| {
                    acc.saturating_add(c.input_summary.boxed_bytes()).saturating_add(
                        c.metadata.as_deref().map_or(0, |m| {
                            std::mem::size_of::<super::ColdStr>().saturating_add(m.resident_bytes())
                        }),
                    )
                })
            })
        });
        self.input.boxed_bytes().saturating_add(meta_box).saturating_add(exec_inner)
    }

    /// Full disjoint heap bytes owned by this summary (cold boxes, `ExecuteSummary`, collapsed
    /// inner call slices, boxed strings, and `Vec` capacities), excluding inline `size_of::<Self>()`.
    pub(crate) fn heap_bytes(&self) -> usize { self.heap_bytes_dedup(None) }

    pub(crate) fn heap_bytes_dedup(&self, mut seen: Option<&mut std::collections::HashSet<usize>>) -> usize {
        use std::mem::size_of;
        use std::sync::Arc;
        use super::input::opt_str_bytes as os;
        let slice_str = |s: &[Box<str>]| s.iter().fold(s.len().saturating_mul(size_of::<Box<str>>()), |a, x| a.saturating_add(x.len()));
        let files_b = |s: &[ToolFileSummary]| s.iter().fold(s.len().saturating_mul(size_of::<ToolFileSummary>()), |a, f| a.saturating_add(f.file.len()));
        let diags_b = |s: &[ToolDiagnosticSummary]| s.iter().fold(s.len().saturating_mul(size_of::<ToolDiagnosticSummary>()), |a, d| a.saturating_add(d.file.len()).saturating_add(d.message.len()));
        let exec_b = |opt: &Option<Box<ExecuteSummary>>, seen: &mut Option<&mut std::collections::HashSet<usize>>| opt.as_deref().map_or(0, |e| {
            let collapsed = e.collapsed.as_deref().map_or(0, |list| {
                list.iter().fold(list.len().saturating_mul(size_of::<super::codemode::CollapsedCallSummary>()), |a, c| {
                    let norm = if c.norm_input.is_empty() || super::codemode::is_shared_raw_json(&c.norm_input) {
                        0
                    } else if seen.as_deref_mut().is_none_or(|s| s.insert(Arc::as_ptr(&c.norm_input).cast::<()>() as usize)) {
                        c.norm_input.len()
                    } else { 0 };
                    let meta_b = c.metadata.as_deref().map_or(0, |m| {
                        let inner = match seen.as_deref_mut() {
                            Some(s) => m.resident_bytes_dedup(s),
                            None => m.resident_bytes(),
                        };
                        size_of::<super::ColdStr>().saturating_add(inner)
                    });
                    a.saturating_add(c.tool.len()).saturating_add(norm)
                        .saturating_add(c.input_summary.heap_bytes()).saturating_add(meta_b)
                })
            });
            size_of::<ExecuteSummary>()
                .saturating_add(slice_str(&e.running_shell_commands))
                .saturating_add(slice_str(&e.script.namespaces))
                .saturating_add(slice_str(&e.group.reads))
                .saturating_add(slice_str(&e.group.tools))
                .saturating_add(collapsed)
        });
        let meta = match &self.meta {
            MetaDetail::None | MetaDetail::OutputFacts { .. } | MetaDetail::Count { .. } => 0,
            MetaDetail::Loaded { items, .. } => slice_str(items),
            MetaDetail::Files { items, .. } => files_b(items),
            MetaDetail::Shell { shell_id, .. } => os(shell_id),
            MetaDetail::Synthetic { source_call_id, .. } => os(source_call_id),
            MetaDetail::Subagent { session_id, .. } => session_id.len(),
            MetaDetail::Skill(s) | MetaDetail::Error(s) => s.len(),
            MetaDetail::Execute { exec, job_id, .. } => exec_b(exec, &mut seen).saturating_add(os(job_id)),
            MetaDetail::ExecuteFiles(ef) => size_of::<ExecuteFilesMeta>()
                .saturating_add(exec_b(&ef.exec, &mut seen)).saturating_add(files_b(&ef.files))
                .saturating_add(os(&ef.job_id)),
            MetaDetail::Overflow(o) => [&o.error, &o.meta_session_id, &o.shell_id, &o.meta_status, &o.meta_name, &o.meta_command, &o.source_call_id]
                .into_iter().fold(size_of::<MetaFields>(), |a, s| a.saturating_add(os(s)))
                .saturating_add(o.job_id.as_str().map_or(0, str::len))
                .saturating_add(diags_b(&o.diagnostics)).saturating_add(slice_str(&o.loaded))
                .saturating_add(files_b(&o.files)).saturating_add(exec_b(&o.execute, &mut seen)),
        };
        self.input.heap_bytes().saturating_add(meta)
    }
}

/// Stack-only accumulator populated during streaming metadata JSON scan, then packed canonically
/// into [`ToolSummary`].
#[derive(Default)]
pub(crate) struct MetaSummaryBuilder {
    pub(crate) ran: Option<i64>,
    wire_ran: bool,
    pub(crate) shell_message: bool,
    pub(crate) timeout: bool,
    pub(crate) interrupted: bool,
    pub(crate) truncated: bool,
    pub(crate) meta_error: Option<bool>,
    pub(crate) meta_background: Option<bool>,
    pub(crate) from_execute: bool,
    pub(crate) script_error: bool,
    pub(crate) f: MetaFields,
}

impl MetaSummaryBuilder {
    pub(crate) fn with_wire(error: Option<Box<str>>, ran: Option<i64>) -> Self {
        Self {
            ran,
            wire_ran: ran.is_some(),
            f: MetaFields { error, ..Default::default() },
            ..Default::default()
        }
    }

    pub(crate) fn finish(
        self,
        input: InputScanResult,
        metadata_hash: u64,
        out: super::output_scan::OutputFacts,
    ) -> ToolSummary {
        const ERR: u32 = 1 << 0;
        const SID: u32 = 1 << 1;
        const SHID: u32 = 1 << 2;
        const JID: u32 = 1 << 3;
        const ST: u32 = 1 << 4;
        const NAME: u32 = 1 << 5;
        const CMD: u32 = 1 << 6;
        const CNT: u32 = 1 << 7;
        const MAT: u32 = 1 << 8;
        const EXIT: u32 = 1 << 9;
        const DIAG: u32 = 1 << 10;
        const REP: u32 = 1 << 11;
        const SRC: u32 = 1 << 12;
        const LOAD: u32 = 1 << 13;
        const FILES: u32 = 1 << 14;
        const EXEC: u32 = 1 << 15;

        let mut f = self.f;
        let b = |on: bool, bit: u32| if on { bit } else { 0 };
        let m = b(f.error.is_some(), ERR)
            | b(f.meta_session_id.is_some(), SID)
            | b(f.shell_id.is_some(), SHID)
            | b(!matches!(f.job_id, JobIdField::Absent), JID)
            | b(f.meta_status.is_some(), ST)
            | b(f.meta_name.is_some(), NAME)
            | b(f.meta_command.is_some(), CMD)
            | b(f.meta_count.is_some(), CNT)
            | b(f.meta_matches.is_some(), MAT)
            | b(f.exit.is_some(), EXIT)
            | b(!f.diagnostics.is_empty(), DIAG)
            | b(f.repeat_count.is_some(), REP)
            | b(f.source_call_id.is_some(), SRC)
            | b(f.loaded_len.is_some() || !f.loaded.is_empty(), LOAD)
            | b(f.files_len.is_some() || !f.files.is_empty(), FILES)
            | b(f.execute.is_some(), EXEC);

        let known_st = KnownStatus::from_opt(f.meta_status.as_deref());
        let nz_repeat = f.repeat_count.map(NonZeroU64::new);
        let src = out.sources_hash;
        let lines = out.clean_output_lines;
        let meta = if m == 0 {
            if lines > 0 || src != 0 {
                MetaDetail::OutputFacts { clean_output_lines: lines, sources_hash: src }
            } else {
                MetaDetail::None
            }
        } else if src == 0 && m == CNT && let Some(value) = f.meta_count {
            MetaDetail::Count { value, kind: CountKind::MetaCount }
        } else if src == 0 && m == MAT && let Some(value) = f.meta_matches {
            MetaDetail::Count { value, kind: CountKind::MetaMatches }
        } else if src == 0 && m == LOAD && let Some(len) = f.loaded_len {
            MetaDetail::Loaded { len, items: f.loaded }
        } else if src == 0 && m == FILES && let Some(len) = f.files_len {
            MetaDetail::Files { len, items: f.files }
        } else if src == 0 && m == NAME {
            let Some(name) = f.meta_name else { unreachable!() };
            MetaDetail::Skill(name)
        } else if src == 0 && m == ERR {
            let Some(err) = f.error else { unreachable!() };
            MetaDetail::Error(err)
        } else if src == 0 && let Some(status) = known_st && m & !(SHID | EXIT | ST) == 0 {
            let (exit, has_exit) = f.exit.map_or((0, false), |v| (v, true));
            MetaDetail::Shell { shell_id: f.shell_id, exit, has_exit, status }
        } else if src == 0
            && let Some(status) = known_st
            && m & !(SRC | REP | ST) == 0
            && nz_repeat.is_none_or(|o| o.is_some())
        {
            MetaDetail::Synthetic {
                source_call_id: f.source_call_id,
                repeat_count: nz_repeat.flatten(),
                status,
            }
        } else if src == 0 && let Some(status) = known_st && m & !(SID | ST) == 0 && f.meta_session_id.is_some() {
            let Some(session_id) = f.meta_session_id else { unreachable!() };
            MetaDetail::Subagent { session_id, status }
        } else if src == 0 && m & !(EXEC | JID) == 0 {
            let (job_id, job_state) = match f.job_id {
                JobIdField::Absent => (None, JobIdState::Absent),
                JobIdField::Null => (None, JobIdState::Null),
                JobIdField::NonNull(s) => (s, JobIdState::NonNull),
            };
            MetaDetail::Execute { exec: f.execute, job_id, job_state, clean_output_lines: lines }
        } else if src == 0 && m & !(EXEC | FILES | JID) == 0 && let Some(files_len) = f.files_len {
            let (job_id, job_state) = match f.job_id {
                JobIdField::Absent => (None, JobIdState::Absent),
                JobIdField::Null => (None, JobIdState::Null),
                JobIdField::NonNull(s) => (s, JobIdState::NonNull),
            };
            MetaDetail::ExecuteFiles(Box::new(ExecuteFilesMeta {
                exec: f.execute,
                files_len,
                files: f.files,
                job_id,
                clean_output_lines: lines,
                job_state,
            }))
        } else {
            f.clean_output_lines = lines;
            f.sources_hash = src;
            MetaDetail::Overflow(Box::new(f))
        };

        let mut bits = 0u8;
        if self.from_execute { bits |= BIT_FROM_EXECUTE; }
        let ran_raw = match self.ran {
            Some(r) => { bits |= BIT_HAS_RAN; r }
            None => 0,
        };
        if self.wire_ran { bits |= BIT_WIRE_RAN; }
        if out.has_clean_output { bits |= BIT_HAS_CLEAN_OUTPUT; }
        if out.has_urls { bits |= BIT_OUTPUT_HAS_URLS; }
        if out.is_bg_placeholder { bits |= BIT_BG_PLACEHOLDER; }
        ToolSummary {
            input,
            metadata_hash,
            ran_raw,
            meta,
            shell_message: self.shell_message,
            timeout: self.timeout,
            interrupted: self.interrupted,
            truncated: self.truncated,
            script_error: self.script_error,
            meta_error: self.meta_error,
            meta_background: self.meta_background,
            bits: SummaryBits(bits),
        }
    }
}

pub(crate) fn summarize_file_entry(
    raw_index: usize,
    file: Option<Box<str>>,
    additions: Option<Option<u64>>,
    deletions: Option<Option<u64>>,
    status: Option<Option<FileChangeStatus>>,
    patch_info: Option<(bool, bool)>,
) -> Option<ToolFileSummary> {
    let file = file?;
    let add_ok = additions.is_none_or(|a| a.is_some());
    let del_ok = deletions.is_none_or(|d| d.is_some());
    let st_ok = status.is_none_or(|s| s.is_some());
    let patch_ok = patch_info.is_none_or(|(is_str, _)| is_str);
    let script_valid = !file.is_empty() && add_ok && del_ok && st_ok && patch_ok;
    let add_val = additions.flatten().unwrap_or(0);
    let del_val = deletions.flatten().unwrap_or(0);
    let (has_patch, chainable_patch) = match patch_info {
        Some((true, ch)) => (true, ch),
        _ => (false, false),
    };
    let st_val = status.flatten();
    let patch_card = has_patch
        && matches!(additions, Some(Some(_)))
        && matches!(deletions, Some(Some(_)))
        && st_val.is_some()
        && (add_val > 0 || del_val > 0);
    Some(ToolFileSummary {
        raw_index,
        file,
        additions: add_val,
        deletions: del_val,
        status: st_val,
        has_patch,
        script_valid,
        patch_card,
        chainable_patch,
    })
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
