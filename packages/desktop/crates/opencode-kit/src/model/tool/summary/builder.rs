use std::num::NonZeroU64;

use super::{
    BIT_BG_PLACEHOLDER, BIT_FROM_EXECUTE, BIT_HAS_CLEAN_OUTPUT, BIT_HAS_RAN, BIT_OUTPUT_HAS_URLS,
    BIT_WIRE_RAN, WAIT_SHIFT, CountKind, ExecuteFilesMeta, FileChangeStatus, InputScanResult, JobIdField,
    JobIdState, KnownStatus, MetaDetail, MetaFields, SummaryBits, ToolFileSummary, ToolSummary,
};
use crate::model::tool::output_scan::OutputFacts;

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
        out: OutputFacts,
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
        const TITLE: u32 = 1 << 16;

        let mut f = self.f;
        let b = |on: bool, bit: u32| if on { bit } else { 0 };
        let m = b(f.error.is_some(), ERR)
            | b(f.meta_session_id.is_some(), SID)
            | b(f.shell_id.is_some(), SHID)
            | b(!matches!(f.job_id, JobIdField::Absent), JID)
            | b(f.meta_status.is_some(), ST)
            | b(f.meta_name.is_some(), NAME)
            | b(f.acp.is_some(), TITLE)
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
            MetaDetail::Loaded { len: len as usize, items: f.loaded }
        } else if src == 0 && m == FILES && let Some(len) = f.files_len {
            MetaDetail::Files { len: len as usize, items: f.files }
        } else if src == 0 && m == NAME {
            let Some(name) = f.meta_name else { unreachable!() };
            MetaDetail::Skill(name)
        } else if src == 0 && m == TITLE {
            let Some(acp) = f.acp else { unreachable!() };
            MetaDetail::Title(acp)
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
                files_len: files_len as usize,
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
        bits |= (out.wait as u8) << WAIT_SHIFT;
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
