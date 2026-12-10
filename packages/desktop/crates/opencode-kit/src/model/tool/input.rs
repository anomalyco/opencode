//! Compact pre-extracted summary of a tool call's `input` JSON (`56 B` on 64-bit).
//! Common tool shapes fit inline inside [`InputDetail`] with zero extra heap allocation;
//! multi-field and non-built-in combinations spill canonically into cold boxed structs.

use std::borrow::Cow;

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
    pub mcp_args: Box<[(Box<str>, Box<str>)]>,
    pub generic_args: Box<[Box<str>]>,
}

impl CustomInputSummary {
    pub(crate) fn heap_bytes(&self) -> usize {
        let mcp = self.mcp_args.len().saturating_mul(std::mem::size_of::<(Box<str>, Box<str>)>());
        let mcp_s = self.mcp_args.iter().fold(0usize, |a, (k, v)| a.saturating_add(k.len()).saturating_add(v.len()));
        let generic = self.generic_args.len().saturating_mul(std::mem::size_of::<Box<str>>());
        let generic_s = self.generic_args.iter().fold(0usize, |a, s| a.saturating_add(s.len()));
        mcp.saturating_add(mcp_s).saturating_add(generic).saturating_add(generic_s)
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

impl InputScanResult {
    pub fn file_path(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::File { path, flags, .. } if *flags & FILE_RAW_PATH == 0 => path.as_deref(),
            InputDetail::Write { path, flags, .. } if *flags & WRITE_RAW_PATH == 0 => path.as_deref(),
            InputDetail::SearchPath { path, is_raw_path: false, .. } => path.as_deref(),
            InputDetail::SearchFull(s) if !s.is_raw_path => Some(&s.path),
            InputDetail::Overflow(o) => o.file_path.as_deref(),
            _ => None,
        }
    }

    pub fn raw_path(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::File { path, flags, .. } if *flags & FILE_RAW_PATH != 0 => path.as_deref(),
            InputDetail::Write { path, flags, .. } if *flags & WRITE_RAW_PATH != 0 => path.as_deref(),
            InputDetail::SearchPath { path, is_raw_path: true, .. } => path.as_deref(),
            InputDetail::SearchFull(s) if s.is_raw_path => Some(&s.path),
            InputDetail::Overflow(o) => o.raw_path.as_deref(),
            _ => None,
        }
    }

    /// Non-empty `filePath`, else non-empty `path` (`tools::path`).
    pub fn path(&self) -> Option<&str> {
        self.file_path()
            .filter(|s| !s.is_empty())
            .or_else(|| self.raw_path().filter(|s| !s.is_empty()))
    }

    /// Raw `filePath`, else raw `path` (preserving empty `"filePath": ""` for `tool_title` / `step_of`).
    pub fn raw_file_or_path(&self) -> Option<&str> {
        self.file_path().or_else(|| self.raw_path())
    }

    pub fn command(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Shell { command, .. } => command.as_deref(),
            InputDetail::Overflow(o) => o.command.as_deref(),
            _ => None,
        }
    }

    pub fn description(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Shell { description, .. }
            | InputDetail::SubagentInline { description, .. } => description.as_deref(),
            InputDetail::Subagent(s) => s.description.as_deref(),
            InputDetail::Overflow(o) => o.description.as_deref(),
            _ => None,
        }
    }

    pub fn pattern(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::SearchPath { pattern, .. }
            | InputDetail::SearchInclude { pattern, .. } => pattern.as_deref(),
            InputDetail::SearchFull(s) => s.pattern.as_deref(),
            InputDetail::Overflow(o) => o.pattern.as_deref(),
            _ => None,
        }
    }

    pub fn include(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::SearchInclude { include, .. } => Some(include),
            InputDetail::SearchFull(s) => Some(&s.include),
            InputDetail::Overflow(o) => o.include.as_deref(),
            _ => None,
        }
    }

    pub fn query(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Web { query, .. } => query.as_deref(),
            InputDetail::Overflow(o) => o.query.as_deref(),
            _ => None,
        }
    }

    pub fn namespace(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Web { namespace, .. } => namespace.as_deref(),
            InputDetail::Overflow(o) => o.namespace.as_deref(),
            _ => None,
        }
    }

    pub fn prompt_title_line(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Llm { prompt_title_line, .. }
            | InputDetail::SubagentInline { prompt_title_line, .. } => prompt_title_line.as_deref(),
            InputDetail::Subagent(s) => s.prompt_title_line.as_deref(),
            InputDetail::Overflow(o) => o.prompt_title_line.as_deref(),
            _ => None,
        }
    }

    pub fn llm_subtitle(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Llm { subtitle, .. } => subtitle.as_deref(),
            InputDetail::Overflow(o) => o.llm_subtitle.as_deref(),
            _ => None,
        }
    }

    pub fn url(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Url(u) => Some(u),
            InputDetail::Overflow(o) => o.url.as_deref(),
            _ => None,
        }
    }

    pub fn input_name(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Skill { name, .. } => name.as_deref(),
            InputDetail::Overflow(o) => o.input_name.as_deref(),
            _ => None,
        }
    }

    pub fn input_id(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Skill { id, .. } => id.as_deref(),
            InputDetail::Overflow(o) => o.input_id.as_deref(),
            _ => None,
        }
    }

    pub fn raw_agent(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Subagent(s) => s.raw_agent.as_deref(),
            InputDetail::Overflow(o) => o.raw_agent.as_deref(),
            _ => None,
        }
    }

    pub fn raw_subagent_type(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Subagent(s) => s.raw_subagent_type.as_deref(),
            InputDetail::Overflow(o) => o.raw_subagent_type.as_deref(),
            _ => None,
        }
    }

    pub fn input_session_id(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Subagent(s) => s.input_session_id.as_deref(),
            InputDetail::Overflow(o) => o.input_session_id.as_deref(),
            _ => None,
        }
    }

    pub fn offset(&self) -> Option<i64> {
        match &self.detail {
            InputDetail::File { offset, flags, .. } if *flags & FILE_HAS_OFFSET != 0 => Some(*offset),
            InputDetail::Overflow(o) => o.offset,
            _ => None,
        }
    }

    pub fn limit(&self) -> Option<i64> {
        match &self.detail {
            InputDetail::File { limit, flags, .. } if *flags & FILE_HAS_LIMIT != 0 => Some(*limit),
            InputDetail::Overflow(o) => o.limit,
            _ => None,
        }
    }

    pub fn questions_len(&self) -> Option<usize> {
        match &self.detail {
            InputDetail::Question(n) => Some(*n),
            InputDetail::Overflow(o) => o.questions_len,
            _ => None,
        }
    }

    pub fn code_first_line(&self) -> Option<&str> {
        match &self.detail {
            InputDetail::Execute(line) => Some(line),
            InputDetail::Overflow(o) => o.code_first_line.as_deref(),
            _ => None,
        }
    }

    pub fn write_lines(&self) -> Option<u64> {
        match &self.detail {
            InputDetail::Write { lines, flags, .. } if *flags & WRITE_HAS_LINES != 0 => Some(*lines),
            InputDetail::Overflow(o) => o.write_lines,
            _ => None,
        }
    }

    pub fn custom(&self) -> Option<&CustomInputSummary> {
        match &self.detail {
            InputDetail::Custom(c) => Some(c),
            InputDetail::Overflow(o) => o.custom.as_ref(),
            _ => None,
        }
    }

    /// Heap bytes of any cold variant struct boxed by this input summary.
    pub(crate) fn boxed_bytes(&self) -> usize {
        match &self.detail {
            InputDetail::SearchFull(_) => std::mem::size_of::<SearchFullInput>(),
            InputDetail::Subagent(_) => std::mem::size_of::<SubagentInput>(),
            InputDetail::Custom(_) => std::mem::size_of::<CustomInputSummary>(),
            InputDetail::Overflow(_) => std::mem::size_of::<InputFields>(),
            _ => 0,
        }
    }

    /// Full disjoint heap bytes owned by this input summary (cold boxes, boxed strings, slices),
    /// excluding `size_of::<Self>()` inline inside `ToolSummary`.
    pub(crate) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        match &self.detail {
            InputDetail::None | InputDetail::Question(_) => 0,
            InputDetail::File { path, .. } | InputDetail::Write { path, .. } => opt_str_bytes(path),
            InputDetail::Shell { command, description } => opt_str_bytes(command).saturating_add(opt_str_bytes(description)),
            InputDetail::Execute(s) | InputDetail::Url(s) => s.len(),
            InputDetail::SearchPath { pattern, path, .. } => opt_str_bytes(pattern).saturating_add(opt_str_bytes(path)),
            InputDetail::SearchInclude { pattern, include } => opt_str_bytes(pattern).saturating_add(include.len()),
            InputDetail::SearchFull(b) => size_of::<SearchFullInput>()
                .saturating_add(b.path.len()).saturating_add(opt_str_bytes(&b.pattern)).saturating_add(b.include.len()),
            InputDetail::Web { query, namespace } => opt_str_bytes(query).saturating_add(opt_str_bytes(namespace)),
            InputDetail::Llm { subtitle, prompt_title_line } => opt_str_bytes(subtitle).saturating_add(opt_str_bytes(prompt_title_line)),
            InputDetail::Skill { name, id } => opt_str_bytes(name).saturating_add(opt_str_bytes(id)),
            InputDetail::SubagentInline { description, prompt_title_line } => opt_str_bytes(description).saturating_add(opt_str_bytes(prompt_title_line)),
            InputDetail::Subagent(b) => size_of::<SubagentInput>()
                .saturating_add(opt_str_bytes(&b.description)).saturating_add(opt_str_bytes(&b.prompt_title_line))
                .saturating_add(opt_str_bytes(&b.raw_agent)).saturating_add(opt_str_bytes(&b.raw_subagent_type))
                .saturating_add(opt_str_bytes(&b.input_session_id)),
            InputDetail::Custom(b) => size_of::<CustomInputSummary>().saturating_add(b.heap_bytes()),
            InputDetail::Overflow(b) => [&b.file_path, &b.raw_path, &b.command, &b.description, &b.pattern, &b.include,
                &b.query, &b.namespace, &b.prompt_title_line, &b.llm_subtitle, &b.url, &b.input_name,
                &b.input_id, &b.raw_agent, &b.raw_subagent_type, &b.input_session_id, &b.code_first_line]
                .into_iter().fold(size_of::<InputFields>(), |a, s| a.saturating_add(opt_str_bytes(s)))
                .saturating_add(b.custom.as_ref().map_or(0, CustomInputSummary::heap_bytes)),
        }
    }
}

/// Stack-only accumulator populated during streaming input JSON scan, then packed canonically into
/// [`InputScanResult`].
#[derive(Default)]
pub(crate) struct InputScanBuilder {
    pub(crate) input_hash: u64,
    pub(crate) empty_input: bool,
    pub(crate) has_code: bool,
    pub(crate) input_draws_card: bool,
    pub(crate) input_background: Option<bool>,
    pub(crate) f: InputFields,
}

impl InputScanBuilder {
    pub(crate) fn empty() -> Self {
        Self { empty_input: true, ..Default::default() }
    }

    pub(crate) fn has_non_empty_path(&self) -> bool {
        self.f.file_path.as_deref().is_some_and(|s| !s.is_empty())
            || self.f.raw_path.as_deref().is_some_and(|s| !s.is_empty())
    }

    pub(crate) fn finish(self) -> InputScanResult {
        const FP: u32 = 1 << 0;
        const RP: u32 = 1 << 1;
        const CMD: u32 = 1 << 2;
        const DESC: u32 = 1 << 3;
        const PAT: u32 = 1 << 4;
        const INC: u32 = 1 << 5;
        const QRY: u32 = 1 << 6;
        const NS: u32 = 1 << 7;
        const PRM: u32 = 1 << 8;
        const LLM: u32 = 1 << 9;
        const URL: u32 = 1 << 10;
        const NAME: u32 = 1 << 11;
        const ID: u32 = 1 << 12;
        const AGT: u32 = 1 << 13;
        const SUB: u32 = 1 << 14;
        const SID: u32 = 1 << 15;
        const OFF: u32 = 1 << 16;
        const LIM: u32 = 1 << 17;
        const QLEN: u32 = 1 << 18;
        const CODE: u32 = 1 << 19;
        const WLN: u32 = 1 << 20;
        const CUST: u32 = 1 << 21;

        let f = self.f;
        let b = |on: bool, bit: u32| if on { bit } else { 0 };
        let m = b(f.file_path.is_some(), FP)
            | b(f.raw_path.is_some(), RP)
            | b(f.command.is_some(), CMD)
            | b(f.description.is_some(), DESC)
            | b(f.pattern.is_some(), PAT)
            | b(f.include.is_some(), INC)
            | b(f.query.is_some(), QRY)
            | b(f.namespace.is_some(), NS)
            | b(f.prompt_title_line.is_some(), PRM)
            | b(f.llm_subtitle.is_some(), LLM)
            | b(f.url.is_some(), URL)
            | b(f.input_name.is_some(), NAME)
            | b(f.input_id.is_some(), ID)
            | b(f.raw_agent.is_some(), AGT)
            | b(f.raw_subagent_type.is_some(), SUB)
            | b(f.input_session_id.is_some(), SID)
            | b(f.offset.is_some(), OFF)
            | b(f.limit.is_some(), LIM)
            | b(f.questions_len.is_some(), QLEN)
            | b(f.code_first_line.is_some(), CODE)
            | b(f.write_lines.is_some(), WLN)
            | b(f.custom.is_some(), CUST);

        let one_path = (m & (FP | RP)) != (FP | RP);
        let detail = if m == 0 {
            InputDetail::None
        } else if one_path && m & !(FP | RP | OFF | LIM) == 0 {
            let mut flags = if f.raw_path.is_some() { FILE_RAW_PATH } else { 0 };
            let offset = f.offset.map_or(0, |v| {
                flags |= FILE_HAS_OFFSET;
                v
            });
            let limit = f.limit.map_or(0, |v| {
                flags |= FILE_HAS_LIMIT;
                v
            });
            InputDetail::File { path: f.file_path.or(f.raw_path), offset, limit, flags }
        } else if one_path && m & !(FP | RP | WLN) == 0 {
            let mut flags = if f.raw_path.is_some() { WRITE_RAW_PATH } else { 0 };
            let lines = f.write_lines.map_or(0, |v| {
                flags |= WRITE_HAS_LINES;
                v
            });
            InputDetail::Write { path: f.file_path.or(f.raw_path), lines, flags }
        } else if m & !(CMD | DESC) == 0 {
            InputDetail::Shell { command: f.command, description: f.description }
        } else if m == CODE {
            match f.code_first_line {
                Some(line) => InputDetail::Execute(line),
                None => InputDetail::None,
            }
        } else if one_path && m & !(FP | RP | PAT) == 0 {
            let is_raw_path = f.raw_path.is_some();
            InputDetail::SearchPath {
                pattern: f.pattern,
                path: f.file_path.or(f.raw_path),
                is_raw_path,
            }
        } else if m & !(PAT | INC) == 0 && f.include.is_some() {
            let Some(include) = f.include else { unreachable!() };
            InputDetail::SearchInclude { pattern: f.pattern, include }
        } else if one_path && m & !(FP | RP | PAT | INC) == 0 && f.include.is_some() && (m & (FP | RP) != 0) {
            let is_raw_path = f.raw_path.is_some();
            let (Some(path), Some(include)) = (f.file_path.or(f.raw_path), f.include) else {
                unreachable!()
            };
            InputDetail::SearchFull(Box::new(SearchFullInput {
                path,
                pattern: f.pattern,
                include,
                is_raw_path,
            }))
        } else if m & !(QRY | NS) == 0 {
            InputDetail::Web { query: f.query, namespace: f.namespace }
        } else if m == URL {
            let Some(u) = f.url else { unreachable!() };
            InputDetail::Url(u)
        } else if m & !(LLM | PRM) == 0 {
            InputDetail::Llm {
                subtitle: f.llm_subtitle,
                prompt_title_line: f.prompt_title_line,
            }
        } else if m & !(NAME | ID) == 0 {
            InputDetail::Skill { name: f.input_name, id: f.input_id }
        } else if m == QLEN {
            let Some(n) = f.questions_len else { unreachable!() };
            InputDetail::Question(n)
        } else if m & !(DESC | PRM) == 0 {
            InputDetail::SubagentInline {
                description: f.description,
                prompt_title_line: f.prompt_title_line,
            }
        } else if m & !(DESC | PRM | AGT | SUB | SID) == 0 {
            InputDetail::Subagent(Box::new(SubagentInput {
                description: f.description,
                prompt_title_line: f.prompt_title_line,
                raw_agent: f.raw_agent,
                raw_subagent_type: f.raw_subagent_type,
                input_session_id: f.input_session_id,
            }))
        } else if m == CUST {
            let Some(c) = f.custom else { unreachable!() };
            InputDetail::Custom(Box::new(c))
        } else {
            InputDetail::Overflow(Box::new(f))
        };
        InputScanResult {
            input_hash: self.input_hash,
            empty_input: self.empty_input,
            has_code: self.has_code,
            input_draws_card: self.input_draws_card,
            input_background: self.input_background,
            detail,
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<InputDetail>() == 40);
    assert!(std::mem::size_of::<InputScanResult>() <= 56);
};
