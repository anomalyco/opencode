//! Pre-extracted header and timeline-projection summary for [`super::ToolPayload`], built in one
//! streaming pass so collapsed rows, turn folding, activity labels, structural hashes, and
//! background scans never expand raw `input` or `metadata` JSON into `serde_json::Value` trees.

use std::borrow::Cow;

use super::codemode::ExecuteSummary;

pub(crate) fn count_write_lines(content: &str) -> Option<u64> {
    if content.is_empty() {
        return None;
    }
    let newlines = content.bytes().filter(|&b| b == b'\n').count();
    Some((newlines + 1 - usize::from(content.ends_with('\n'))) as u64)
}

pub(crate) fn truncate_line(line: &str) -> String {
    if line.chars().count() > 120 {
        line.chars().take(119).collect::<String>() + "…"
    } else {
        line.to_owned()
    }
}

/// Collapses runs of whitespace to single spaces, stopping as soon as more than `max_chars`
/// characters would be emitted without scanning the remainder of large tool arguments.
pub fn one_line_prefix(s: &str, max_chars: usize) -> (String, bool) {
    let mut out = String::with_capacity(s.len().min(max_chars.saturating_mul(4)));
    let mut count = 0usize;
    for word in s.split_whitespace() {
        if !out.is_empty() {
            if count >= max_chars {
                return (out, true);
            }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count >= max_chars {
                return (out, true);
            }
            out.push(ch);
            count += 1;
        }
    }
    (out, false)
}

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
    pub fn is_card(&self) -> bool {
        self.has_patch && (self.additions > 0 || self.deletions > 0)
    }
}

/// Pre-formatted inline preview args for MCP / non-built-in tools so collapsed `mcp_tool` and
/// `lists::generic` rows never parse `input`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CustomInputSummary {
    pub arg_count: usize,
    pub has_complex_arg: bool,
    pub mcp_args: Box<[(Box<str>, Box<str>)]>,
    pub generic_args: Box<[Box<str>]>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputScanResult {
    pub input_hash: u64,
    pub empty_input: bool,
    pub file_path: Option<Box<str>>,
    pub raw_path: Option<Box<str>>,
    pub command: Option<Box<str>>,
    pub description: Option<Box<str>>,
    pub pattern: Option<Box<str>>,
    pub include: Option<Box<str>>,
    pub query: Option<Box<str>>,
    pub namespace: Option<Box<str>>,
    pub prompt_title_line: Option<Box<str>>,
    pub llm_subtitle: Option<Box<str>>,
    pub url: Option<Box<str>>,
    pub input_name: Option<Box<str>>,
    pub input_id: Option<Box<str>>,
    pub raw_agent: Option<Box<str>>,
    pub raw_subagent_type: Option<Box<str>>,
    pub input_session_id: Option<Box<str>>,
    pub input_background: Option<bool>,
    pub offset: Option<i64>,
    pub limit: Option<i64>,
    pub questions_len: Option<usize>,
    pub has_code: bool,
    pub code_first_line: Option<Box<str>>,
    pub input_draws_card: bool,
    pub write_lines: Option<u64>,
    pub custom: Option<Box<CustomInputSummary>>,
}

impl InputScanResult {
    /// Non-empty `filePath`, else non-empty `path` (`tools::path`).
    pub fn path(&self) -> Option<&str> {
        self.file_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.raw_path.as_deref().filter(|s| !s.is_empty()))
    }

    /// Raw `filePath`, else raw `path` (preserving empty `"filePath": ""` for `tool_title` / `step_of`).
    pub fn raw_file_or_path(&self) -> Option<&str> {
        self.file_path.as_deref().or(self.raw_path.as_deref())
    }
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

/// Complete collapsed/projection summary for a [`super::ToolPayload`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolSummary {
    pub input: InputScanResult,
    pub metadata_hash: u64,
    pub error: Option<Box<str>>,
    pub ran: Option<i64>,
    pub shell_message: bool,
    pub meta_session_id: Option<Box<str>>,
    pub shell_id: Option<Box<str>>,
    pub job_id: JobIdField,
    pub meta_status: Option<Box<str>>,
    pub meta_name: Option<Box<str>>,
    pub meta_command: Option<Box<str>>,
    pub meta_count: Option<u64>,
    pub meta_matches: Option<u64>,
    pub exit: Option<i64>,
    pub timeout: bool,
    pub interrupted: bool,
    pub truncated: bool,
    pub diagnostics: Box<[ToolDiagnosticSummary]>,
    pub meta_error: Option<bool>,
    pub meta_background: Option<bool>,
    pub repeat_count: Option<u64>,
    pub from_execute: bool,
    pub source_call_id: Option<Box<str>>,
    pub script_error: bool,
    pub loaded_len: Option<usize>,
    pub loaded: Box<[Box<str>]>,
    pub files_len: Option<usize>,
    pub files: Box<[ToolFileSummary]>,
    pub execute: Option<Box<ExecuteSummary>>,
}

impl ToolSummary {
    pub fn include(&self) -> Option<&str> {
        self.input.include.as_deref().filter(|s| !s.is_empty())
    }

    pub fn query(&self) -> Option<&str> {
        self.input.query.as_deref().filter(|s| !s.is_empty())
    }

    pub fn namespace(&self) -> Option<&str> {
        self.input.namespace.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }

    pub fn llm_subtitle(&self) -> Option<&str> {
        self.input.llm_subtitle.as_deref()
    }

    /// Subtitle fallback order for `tools::lists::generic`: first non-empty of
    /// `["description", "query", "url", "path", "pattern", "name"]`.
    pub fn generic_subtitle(&self) -> Option<&str> {
        [
            self.input.description.as_deref(),
            self.input.query.as_deref(),
            self.input.url.as_deref(),
            self.input.raw_path.as_deref(),
            self.input.pattern.as_deref(),
            self.input.input_name.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
    }

    /// Non-empty `input["agent"]`, else non-empty `input["subagent_type"]` (`events::tool_event`).
    pub fn agent_non_empty(&self) -> Option<&str> {
        self.input
            .raw_agent
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.input.raw_subagent_type.as_deref().filter(|s| !s.is_empty()))
    }

    /// `input["agent"].as_str().or(input["subagent_type"].as_str()).unwrap_or("")` (`subagents::cache`).
    pub fn agent_or_subagent_type(&self) -> &str {
        self.input
            .raw_agent
            .as_deref()
            .or(self.input.raw_subagent_type.as_deref())
            .unwrap_or("")
    }

    pub fn input_session_id(&self) -> Option<&str> {
        self.input.input_session_id.as_deref().filter(|s| !s.is_empty())
    }

    pub fn subagent_session(&self) -> Option<&str> {
        self.meta_session_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.input_session_id())
    }

    pub fn command(&self) -> Option<&str> {
        self.input
            .command
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.meta_command.as_deref().filter(|s| !s.is_empty()))
    }

    /// `skill_name`: non-empty `metadata.name`, else `input.id`, else `input.name`.
    pub fn skill_name(&self) -> Option<&str> {
        self.meta_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.input.input_id.as_deref().filter(|s| !s.is_empty()))
            .or_else(|| self.input.input_name.as_deref().filter(|s| !s.is_empty()))
    }

    pub fn source_call_id(&self) -> Option<&str> {
        self.from_execute
            .then(|| self.source_call_id.as_deref().filter(|s| !s.is_empty()))
            .flatten()
    }

    /// Matches `tools::files::draws_card`.
    pub fn draws_card(&self) -> bool {
        if self.files_len.is_some_and(|n| n > 0) {
            return self.files.iter().any(|f| f.patch_card);
        }
        self.input.input_draws_card
    }

    pub fn execute_has_error_call(&self) -> bool {
        self.execute.as_ref().is_some_and(|e| e.has_error_call)
    }
}

pub(crate) fn tool_title_from_scan(name: &str, scan: &InputScanResult) -> String {
    let short = |p: &str| {
        if p.split(crate::path::SEPARATORS).count() > 3 {
            crate::path::tail(p, 2).to_owned()
        } else {
            p.to_owned()
        }
    };
    let t: Option<Cow<'_, str>> = match name {
        "shell" | "bash" => scan.description.as_deref().or(scan.command.as_deref()).map(Cow::Borrowed),
        "read" | "write" | "edit" => scan.raw_file_or_path().map(|p| Cow::Owned(short(p))),
        "grep" | "glob" => scan.pattern.as_deref().map(Cow::Borrowed),
        "task" | "subagent" => scan.description.as_deref().or(scan.prompt_title_line.as_deref()).map(Cow::Borrowed),
        "webfetch" => scan.url.as_deref().map(Cow::Borrowed),
        "skill" => scan.input_name.as_deref().or(scan.input_id.as_deref()).map(Cow::Borrowed),
        _ => None,
    };
    let t = t.as_deref().unwrap_or("");
    let line = t.lines().next().unwrap_or("").trim();
    truncate_line(line)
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