//! Field accessors and heap accounting of [`InputScanResult`].

use super::{
    CustomInputSummary, FILE_HAS_LIMIT, FILE_HAS_OFFSET, FILE_RAW_PATH, InputDetail, InputFields,
    InputScanResult, SearchFullInput, SubagentInput, WRITE_HAS_LINES, WRITE_RAW_PATH, opt_str_bytes,
};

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
