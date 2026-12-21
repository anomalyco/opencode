//! The streaming accumulator that packs scanned input fields into an [`InputScanResult`].

use super::{
    FILE_HAS_LIMIT, FILE_HAS_OFFSET, FILE_RAW_PATH, InputDetail, InputFields, InputScanResult,
    SearchFullInput, SubagentInput, WRITE_HAS_LINES, WRITE_RAW_PATH,
};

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
