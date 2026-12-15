//! Compact pre-extracted summary of a tool call's `input` JSON (`56 B` on 64-bit).
//! Common tool shapes fit inline inside [`InputDetail`] with zero extra heap allocation;
//! multi-field and non-built-in combinations spill canonically into cold boxed structs.

mod accessors;
mod builder;

use std::borrow::Cow;

pub(crate) use builder::InputScanBuilder;

pub(crate) fn count_write_lines(content: &str) -> Option<u64> {
    if content.is_empty() {
        return None;
    }
    let newlines = content.bytes().filter(|&b| b == b'\n').count();
    Some((newlines + 1 - usize::from(content.ends_with('\n'))) as u64)
}

pub(crate) fn truncate_line(line: &str) -> String {
    if line.len() <= 120 {
        return line.to_owned();
    }
    let mut it = line.char_indices();
    if let Some((idx, _)) = it.nth(119)
        && it.next().is_some()
    {
        let mut out = String::with_capacity(idx + '…'.len_utf8());
        out.push_str(&line[..idx]);
        out.push('…');
        out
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

pub(crate) fn tool_title_from_scan(name: &str, scan: &InputScanResult) -> String {
    let short = |p: &str| {
        if p.split(crate::path::SEPARATORS).count() > 3 {
            crate::path::tail(p, 2).to_owned()
        } else {
            p.to_owned()
        }
    };
    let t: Option<Cow<'_, str>> = match name {
        "shell" | "bash" => scan.description().or_else(|| scan.command()).map(Cow::Borrowed),
        "read" | "write" | "edit" => scan.raw_file_or_path().map(|p| Cow::Owned(short(p))),
        "grep" | "glob" => scan.pattern().map(Cow::Borrowed),
        "task" | "subagent" => {
            scan.description().or_else(|| scan.prompt_title_line()).map(Cow::Borrowed)
        }
        "webfetch" => scan.url().map(Cow::Borrowed),
        "skill" => scan.input_name().or_else(|| scan.input_id()).map(Cow::Borrowed),
        _ => None,
    };
    let t = t.as_deref().unwrap_or("");
    let line = t.lines().next().unwrap_or("").trim();
    truncate_line(line)
}

/// Pre-formatted inline preview args for MCP / non-built-in tools so collapsed `mcp_tool` and
/// `lists::generic` rows never parse `input`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CustomInputSummary {
    pub arg_count: usize,
    pub has_complex_arg: bool,
    /// Precomputed check for ACP passthrough parent tools (`invoke_subagent`, `manage_subagents`,
    /// `manage_task`): true when `input` carries non-empty expandable detail (`prompt`,
    /// `model`, `workspace`, `conversationIds`, or `input`), so collapsed rows never parse `input`.
    pub has_acp_detail: bool,
    /// Bounded pre-scanned `model=...` / `workspace=...` inline trigger args for ACP
    /// `invoke_subagent`, kept separate from `generic_args` so non-ACP plugins stay unchanged.
    pub acp_model: Option<Box<str>>,
    pub acp_workspace: Option<Box<str>>,
    pub mcp_args: Box<[(Box<str>, Box<str>)]>,
    pub generic_args: Box<[Box<str>]>,
}

impl CustomInputSummary {
    pub(crate) fn heap_bytes(&self) -> usize {
        let mcp = self.mcp_args.len().saturating_mul(std::mem::size_of::<(Box<str>, Box<str>)>());
        let mcp_s = self.mcp_args.iter().fold(0usize, |a, (k, v)| a.saturating_add(k.len()).saturating_add(v.len()));
        let generic = self.generic_args.len().saturating_mul(std::mem::size_of::<Box<str>>());
        let generic_s = self.generic_args.iter().fold(0usize, |a, s| a.saturating_add(s.len()));
        mcp.saturating_add(mcp_s)
            .saturating_add(generic)
            .saturating_add(generic_s)
            .saturating_add(opt_str_bytes(&self.acp_model))
            .saturating_add(opt_str_bytes(&self.acp_workspace))
    }
}

#[inline]
pub(crate) fn opt_str_bytes(s: &Option<Box<str>>) -> usize {
    s.as_deref().map_or(0, str::len)
}

const FILE_RAW_PATH: u8 = 1 << 0;
const FILE_HAS_OFFSET: u8 = 1 << 1;
const FILE_HAS_LIMIT: u8 = 1 << 2;
const WRITE_RAW_PATH: u8 = 1 << 0;
const WRITE_HAS_LINES: u8 = 1 << 1;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SearchFullInput {
    path: Box<str>,
    pattern: Option<Box<str>>,
    include: Box<str>,
    is_raw_path: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SubagentInput {
    description: Option<Box<str>>,
    prompt_title_line: Option<Box<str>>,
    raw_agent: Option<Box<str>>,
    raw_subagent_type: Option<Box<str>>,
    input_session_id: Option<Box<str>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InputFields {
    pub(crate) file_path: Option<Box<str>>,
    pub(crate) raw_path: Option<Box<str>>,
    pub(crate) command: Option<Box<str>>,
    pub(crate) description: Option<Box<str>>,
    pub(crate) pattern: Option<Box<str>>,
    pub(crate) include: Option<Box<str>>,
    pub(crate) query: Option<Box<str>>,
    pub(crate) namespace: Option<Box<str>>,
    pub(crate) prompt_title_line: Option<Box<str>>,
    pub(crate) llm_subtitle: Option<Box<str>>,
    pub(crate) url: Option<Box<str>>,
    pub(crate) input_name: Option<Box<str>>,
    pub(crate) input_id: Option<Box<str>>,
    pub(crate) raw_agent: Option<Box<str>>,
    pub(crate) raw_subagent_type: Option<Box<str>>,
    pub(crate) input_session_id: Option<Box<str>>,
    pub(crate) offset: Option<i64>,
    pub(crate) limit: Option<i64>,
    pub(crate) questions_len: Option<usize>,
    pub(crate) code_first_line: Option<Box<str>>,
    pub(crate) write_lines: Option<u64>,
    pub(crate) custom: Option<CustomInputSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum InputDetail {
    #[default]
    None,
    /// `read`, `edit`, `multiedit`, `list`: optional single path with optional `offset` / `limit`.
    File { path: Option<Box<str>>, offset: i64, limit: i64, flags: u8 },
    /// `write`: optional single path with optional `write_lines`.
    Write { path: Option<Box<str>>, lines: u64, flags: u8 },
    /// `shell` / `bash`: `command` and/or `description`.
    Shell { command: Option<Box<str>>, description: Option<Box<str>> },
    /// `execute`: `code_first_line`.
    Execute(Box<str>),
    /// `glob` / `grep`: `pattern` and/or single path (no `include`).
    SearchPath { pattern: Option<Box<str>>, path: Option<Box<str>>, is_raw_path: bool },
    /// `grep`: optional `pattern` and `include` (no path).
    SearchInclude { pattern: Option<Box<str>>, include: Box<str> },
    /// `grep`: single path + `include` + optional `pattern`.
    SearchFull(Box<SearchFullInput>),
    /// `websearch` / `codemode_search`: `query` and/or `namespace`.
    Web { query: Option<Box<str>>, namespace: Option<Box<str>> },
    /// `webfetch`: `url`.
    Url(Box<str>),
    /// `codemode_llm` / `llm`: `llm_subtitle` and/or `prompt_title_line`.
    Llm { subtitle: Option<Box<str>>, prompt_title_line: Option<Box<str>> },
    /// `skill`: `input_name` and/or `input_id`.
    Skill { name: Option<Box<str>>, id: Option<Box<str>> },
    /// `question`: `questions_len`.
    Question(usize),
    /// `subagent` / `task` with only `description` / `prompt_title_line`.
    SubagentInline { description: Option<Box<str>>, prompt_title_line: Option<Box<str>> },
    /// `subagent` / `task` carrying agent / session metadata.
    Subagent(Box<SubagentInput>),
    /// Non-built-in / MCP tool when no built-in summary input keys were populated.
    Custom(Box<CustomInputSummary>),
    /// Arbitrary multi-field combination not covered by a compact variant.
    Overflow(Box<InputFields>),
}

/// Compact pre-extracted summary of a tool call's `input` JSON (`56 B` on 64-bit).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputScanResult {
    pub input_hash: u64,
    pub empty_input: bool,
    pub has_code: bool,
    pub input_draws_card: bool,
    pub input_background: Option<bool>,
    detail: InputDetail,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<InputDetail>() == 40);
    assert!(std::mem::size_of::<InputScanResult>() <= 56);
};
