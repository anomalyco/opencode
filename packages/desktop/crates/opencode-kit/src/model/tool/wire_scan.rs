//! Single-pass streaming raw-JSON metadata scanner, dead-member byte-range splicer, and targeted
//! single-file `patch` reader for [`super::ToolPayload`].

use std::borrow::Cow;
use std::sync::Arc;

use serde::de::{self, DeserializeSeed, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, value::RawValue};

use super::calls_scan::{ToolCallsScan, ToolCallsScanSeed};
use super::summary::{
    FileChangeStatus, InputScanResult, JobIdField, MetaSummaryBuilder, ToolDiagnosticSummary,
    ToolFileSummary, is_chainable_patch, summarize_file_entry,
};
use super::{ColdStr, PayloadTail, SHELL_MESSAGE, TOOL_ERROR, TOOL_OUTPUT, TOOL_RAN, ToolPayloadInner};
use crate::model::parse::lenient::{Atom, KeyStr, drain_map, drain_seq, hash64_tool_parts, hash64_u64_i64, lenient_arms, map_visitor, seq_visitor};

/// Built-in file-mutation and script tools whose wire `metadata` may carry unread `"filediff"`,
/// top-level `"diff"`, and `files[*].{"before", "after"}` blobs (top-level or inside Code Mode
/// `toolCalls[*].metadata`). Custom / MCP tools are excluded so their metadata remains lossless.
pub(super) fn splices_file_diff_meta(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "edit" | "multiedit" | "write" | "patch" | "apply_patch" | "notebook_edit" | "execute"
    )
}

/// Built-in Code Mode execution tools whose wire `metadata.toolCalls[*]` may carry unread
/// `"output"` and non-flattened `"metadata"` blobs. Custom / MCP tools are excluded.
pub(super) fn splices_tool_calls_meta(tool_name: &str) -> bool {
    matches!(tool_name, "execute" | "codemode")
}

/// Two-step `metadata_hash` mixer so worker-prepared settled payloads (`wire_ran = None`) and
/// history-loaded payloads (`wire_ran = Some(ran)`) compute identical hashes in O(1).
#[inline]
pub(super) fn mix_ran_hash(base_hash: u64, wire_ran: Option<i64>) -> u64 {
    match wire_ran {
        Some(r) => hash64_u64_i64(base_hash, r),
        None => base_hash,
    }
}

/// Cold fallback used only when `MetaVisitor` fails (e.g. an overflowing sibling number such as
/// `"count": 1e999` or trailing bytes) so top-level object `"filediff"` detection matches the
/// standalone streaming check without running a second pass on valid metadata JSON.
#[cold]
fn has_filediff_object_fallback(raw_meta: &str) -> bool {
    // In RFC 8259 JSON, only `\uXXXX` escapes can spell the ASCII letters of `"filediff"`.
    if !raw_meta.contains("\"filediff\"") && !raw_meta.contains("\\u") {
        return false;
    }
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!(bool, false);
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<bool, A::Error> {
            drain_seq(seq)?;
            Ok(false)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            let mut found = false;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if !found && &*k == "filediff" {
                    let rv = map.next_value::<&'de RawValue>()?;
                    found = rv.get().trim_start().starts_with('{');
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(found)
        }
    }
    let mut de = serde_json::Deserializer::from_str(raw_meta);
    de.deserialize_any(V).unwrap_or(false)
}

#[derive(Default)]
struct FileItemFields {
    file: Option<Box<str>>,
    additions: Option<Option<u64>>,
    deletions: Option<Option<u64>>,
    status: Option<Option<FileChangeStatus>>,
    patch_info: Option<(bool, bool)>,
}

#[inline(never)]
fn is_file_item_atom_key(key: &str) -> bool {
    matches!(key, "file" | "additions" | "deletions" | "status" | "patch")
}

#[inline(never)]
fn apply_file_item_atom(fields: &mut FileItemFields, key: &str, atom: Atom<'_>) {
    match key {
        "file" => fields.file = atom.into_boxed_str(),
        "additions" => fields.additions = Some(atom.as_count()),
        "deletions" => fields.deletions = Some(atom.as_count()),
        "status" => fields.status = Some(atom.as_str().and_then(FileChangeStatus::parse)),
        "patch" => fields.patch_info = Some(atom.as_str().map_or((false, false), |p| (true, is_chainable_patch(p)))),
        _ => {}
    }
}

struct FileItemSeed<'a> {
    raw_index: usize,
    raw_src: &'a str,
    splice_before_after: bool,
    spliced_members: &'a mut Vec<(usize, usize)>,
}

impl<'de> DeserializeSeed<'de> for FileItemSeed<'_> {
    type Value = Option<ToolFileSummary>;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V<'a> {
            raw_index: usize,
            raw_src: &'a str,
            splice_before_after: bool,
            spliced_members: &'a mut Vec<(usize, usize)>,
        }
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(Option<ToolFileSummary>, None);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = FileItemFields::default();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        key if is_file_item_atom_key(key) => {
                            apply_file_item_atom(&mut fields, key, map.next_value::<Atom<'de>>()?);
                        }
                        "before" | "after" if self.splice_before_after => {
                            let rv = map.next_value::<&'de RawValue>()?;
                            push_member_range(self.raw_src, rv.get(), self.spliced_members);
                        }
                        _ => { map.next_value::<IgnoredAny>()?; }
                    }
                }
                Ok(summarize_file_entry(self.raw_index, fields.file, fields.additions, fields.deletions, fields.status, fields.patch_info))
            }
        }
        d.deserialize_any(V {
            raw_index: self.raw_index,
            raw_src: self.raw_src,
            splice_before_after: self.splice_before_after,
            spliced_members: self.spliced_members,
        })
    }
}

struct FilesScan(Option<usize>, Box<[ToolFileSummary]>);

struct FilesScanSeed<'a> {
    raw_src: &'a str,
    splice_before_after: bool,
    spliced_members: &'a mut Vec<(usize, usize)>,
}

impl<'de> DeserializeSeed<'de> for FilesScanSeed<'_> {
    type Value = FilesScan;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V<'a> {
            raw_src: &'a str,
            splice_before_after: bool,
            spliced_members: &'a mut Vec<(usize, usize)>,
        }
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(FilesScan, FilesScan(None, Box::new([])));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(FilesScan(None, Box::new([])))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut summaries = Vec::new();
                let mut idx = 0usize;
                while let Some(sum) = seq.next_element_seed(FileItemSeed {
                    raw_index: idx,
                    raw_src: self.raw_src,
                    splice_before_after: self.splice_before_after,
                    spliced_members: self.spliced_members,
                })? {
                    if let Some(s) = sum {
                        summaries.push(s);
                    }
                    idx += 1;
                }
                Ok(FilesScan(Some(idx), summaries.into_boxed_slice()))
            }
        }
        d.deserialize_any(V {
            raw_src: self.raw_src,
            splice_before_after: self.splice_before_after,
            spliced_members: self.spliced_members,
        })
    }
}

struct LoadedScan(Option<usize>, Box<[Box<str>]>);
seq_visitor!('de, LoadedScan, LoadedScan(None, Box::new([])), |seq| {
    let mut len = 0usize;
    let mut paths = Vec::new();
    while let Some(item) = seq.next_element::<Atom<'de>>()? {
        if let Some(s) = item.into_boxed_str() {
            paths.push(s);
        }
        len += 1;
    }
    Ok(LoadedScan(Some(len), paths.into_boxed_slice()))
});

fn parse_diagnostics(raw: &str) -> Box<[ToolDiagnosticSummary]> {
    let Ok(Value::Object(files)) = crate::json::from_str(raw) else {
        return Box::new([]);
    };
    let mut out = Vec::new();
    for (file, list) in files {
        let Some(items) = list.as_array() else { continue };
        let file: Box<str> = file.into_boxed_str();
        for d in items.iter().filter(|d| d["severity"].as_i64() == Some(1)).take(3) {
            let start = &d["range"]["start"];
            out.push(ToolDiagnosticSummary {
                file: file.clone(),
                line: start["line"].as_u64().unwrap_or(0),
                character: start["character"].as_u64().unwrap_or(0),
                message: d["message"].as_str().unwrap_or("").into(),
            });
        }
    }
    out.into_boxed_slice()
}

pub(super) fn subslice_offset(outer: &str, inner: &str) -> Option<usize> {
    let start = inner.as_ptr().addr().checked_sub(outer.as_ptr().addr())?;
    let end = start.checked_add(inner.len())?;
    (outer.get(start..end) == Some(inner)).then_some(start)
}

pub(super) fn find_member_range(src: &str, val_raw: &str) -> Option<(usize, usize)> {
    let base = src.as_ptr().addr();
    let sub = val_raw.as_ptr().addr();
    let val_start = sub.checked_sub(base)?;
    let val_end = val_start.checked_add(val_raw.len())?;
    if src.get(val_start..val_end) != Some(val_raw) {
        return None;
    }
    let b = src.as_bytes();
    let mut i = val_start;
    while i > 0 && b[i - 1].is_ascii_whitespace() { i -= 1; }
    if i == 0 || b[i - 1] != b':' { return None; }
    i -= 1;
    while i > 0 && b[i - 1].is_ascii_whitespace() { i -= 1; }
    if i == 0 || b[i - 1] != b'"' { return None; }
    i -= 1;
    while i > 0 {
        i -= 1;
        if b[i] == b'"' {
            let mut bs = 0usize;
            let mut k = i;
            while k > 0 && b[k - 1] == b'\\' { bs += 1; k -= 1; }
            if bs.is_multiple_of(2) {
                return Some((i, val_end));
            }
        }
    }
    None
}

#[inline(never)]
pub(super) fn push_member_range(src: &str, raw: &str, members: &mut Vec<(usize, usize)>) {
    if let Some(m) = find_member_range(src, raw) {
        members.push(m);
    }
}

#[inline(never)]
fn record_meta_output(
    raw_src: &str,
    raw: &str,
    drop_value: bool,
    slot: &mut Option<Box<str>>,
    spliced_members: &mut Vec<(usize, usize)>,
) -> Result<(), serde_json::Error> {
    if drop_value {
        push_member_range(raw_src, raw, spliced_members);
        return Ok(());
    }
    if let Some(s) = serde_json::from_str::<Atom<'_>>(raw)?.into_boxed_str() {
        push_member_range(raw_src, raw, spliced_members);
        *slot = Some(s);
    }
    Ok(())
}

#[inline(never)]
fn is_meta_atom_key(key: &str) -> bool {
    matches!(
        key,
        TOOL_ERROR | TOOL_RAN | "count" | "matches" | SHELL_MESSAGE | "sessionID" | "shellID"
            | "jobID" | "status" | "name" | "command" | "exit" | "timeout" | "interrupted"
            | "truncated" | "error" | "background" | "repeatCount" | "fromExecute"
            | "sourceCallID" | "scriptError"
    )
}

#[inline(never)]
fn apply_meta_atom(meta: &mut MetaSummaryBuilder, key: &str, atom: Atom<'_>) {
    match key {
        TOOL_ERROR if meta.f.error.is_none() => meta.f.error = atom.into_boxed_str(),
        TOOL_RAN if meta.ran.is_none() => meta.ran = atom.as_i64(),
        "count" => meta.f.meta_count = atom.as_u64(),
        "matches" => meta.f.meta_matches = atom.as_u64(),
        SHELL_MESSAGE => meta.shell_message = atom.as_bool() == Some(true),
        "sessionID" => meta.f.meta_session_id = atom.into_boxed_str().filter(|x| !x.is_empty()),
        "shellID" => meta.f.shell_id = atom.into_boxed_str(),
        "jobID" => meta.f.job_id = if atom.is_null() { JobIdField::Null } else { JobIdField::NonNull(atom.into_boxed_str()) },
        "status" => meta.f.meta_status = atom.into_boxed_str(),
        "name" => meta.f.meta_name = atom.into_boxed_str().filter(|x| !x.is_empty()),
        "command" => meta.f.meta_command = atom.into_boxed_str().filter(|x| !x.is_empty()),
        "exit" => meta.f.exit = atom.as_i64(),
        "timeout" => meta.timeout = atom.as_bool() == Some(true),
        "interrupted" => meta.interrupted = atom.as_bool() == Some(true),
        "truncated" => meta.truncated = atom.as_bool() == Some(true),
        "error" => meta.meta_error = atom.as_bool(),
        "background" => meta.meta_background = atom.as_bool(),
        "repeatCount" => meta.f.repeat_count = atom.as_u64().filter(|&n| n > 1),
        "fromExecute" => meta.from_execute = atom.as_bool() == Some(true),
        "sourceCallID" => meta.f.source_call_id = atom.into_boxed_str().filter(|x| !x.is_empty()),
        "scriptError" => meta.script_error = atom.as_bool() == Some(true),
        _ => {}
    }
}

fn single_cut_range(src: &str, m_start: usize, m_end: usize) -> (usize, usize) {
    let b = src.as_bytes();
    let mut after = m_end;
    while after < b.len() && b[after].is_ascii_whitespace() { after += 1; }
    if b.get(after) == Some(&b',') {
        let mut cut_end = after + 1;
        while cut_end < b.len() && b[cut_end].is_ascii_whitespace() { cut_end += 1; }
        return (m_start, cut_end);
    }
    let mut before = m_start;
    while before > 0 && b[before - 1].is_ascii_whitespace() { before -= 1; }
    if before > 0 && b[before - 1] == b',' { ((before - 1), m_end) } else { (m_start, m_end) }
}

fn is_comma_gap(gap: &[u8]) -> bool {
    let mut seen_comma = false;
    for &b in gap {
        if b == b',' {
            if seen_comma {
                return false;
            }
            seen_comma = true;
        } else if !b.is_ascii_whitespace() {
            return false;
        }
    }
    seen_comma
}

fn normalize_empty_obj(out: String) -> String {
    let trimmed = out.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && bytes[0] == b'{'
        && bytes[bytes.len() - 1] == b'}'
        && bytes[1..bytes.len() - 1].iter().all(u8::is_ascii_whitespace)
    {
        "{}".to_owned()
    } else {
        out
    }
}

/// Removes all recorded JSON object members from `src` in a single O(N) forward copy.
///
/// Adjacent spliced siblings within the same JSON object (separated only by ASCII whitespace and
/// one comma) are coalesced into a single run before computing comma cuts, guaranteeing valid JSON
/// across leading, middle, trailing, consecutive, nested, and all-members-spliced cases.
pub(super) fn splice_out_members(src: &str, members: &mut [(usize, usize)]) -> String {
    let b = src.as_bytes();
    if let &mut [(m_start, m_end)] = members {
        if m_start >= m_end || m_end > b.len() {
            return src.to_owned();
        }
        let (cut_start, cut_end) = single_cut_range(src, m_start, m_end);
        let mut out = String::with_capacity(src.len().saturating_sub(cut_end - cut_start));
        out.push_str(&src[..cut_start]);
        out.push_str(&src[cut_end..]);
        return normalize_empty_obj(out);
    }
    members.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let mut cuts: Vec<(usize, usize)> = Vec::with_capacity(members.len());
    let mut run: Option<(usize, usize)> = None;
    let mut cut_total = 0usize;
    for &(m_start, m_end) in &*members {
        if m_start >= m_end || m_end > b.len() {
            continue;
        }
        match run {
            Some((r_start, r_end)) => {
                if m_end <= r_end {
                    continue;
                }
                if m_start < r_end || is_comma_gap(&b[r_end..m_start]) {
                    run = Some((r_start, m_end));
                } else {
                    let (cs, ce) = single_cut_range(src, r_start, r_end);
                    cut_total = cut_total.saturating_add(ce - cs);
                    cuts.push((cs, ce));
                    run = Some((m_start, m_end));
                }
            }
            None => run = Some((m_start, m_end)),
        }
    }
    if let Some((r_start, r_end)) = run {
        let (cs, ce) = single_cut_range(src, r_start, r_end);
        cut_total = cut_total.saturating_add(ce - cs);
        cuts.push((cs, ce));
    }
    let mut out = String::with_capacity(src.len().saturating_sub(cut_total));
    let mut cursor = 0usize;
    for (cut_start, cut_end) in cuts {
        if cut_start > cursor {
            out.push_str(&src[cursor..cut_start]);
        }
        cursor = cursor.max(cut_end);
    }
    out.push_str(&src[cursor..]);
    normalize_empty_obj(out)
}

/// Scans `metadata_raw` JSON without building a `Value` tree, combining it with a pre-scanned
/// [`InputScanResult`] and splicing string `"output"` / `"opencode-kit.output"` (or any `"output"`
/// superseded by `content_output`) plus unread built-in wire bloat (`"filediff"`, top-level `"diff"`,
/// `files[*].{"before","after"}` on file-mutation/script tools, and `toolCalls[*].{"output","metadata"}`
/// on Code Mode tools when not needed for flattened synthetic parts) out of the retained raw slice
/// in one O(N) forward copy. Custom / MCP tool metadata is preserved losslessly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_metadata_with_input(
    tool_name: &str, input_raw: ColdStr, input: InputScanResult, metadata_raw: &str,
    wire_content_out: Option<&str>, preset_meta_out: Option<Box<str>>, wire_error: Option<Box<str>>,
    wire_ran: Option<i64>, keep_meta_out: bool, compress: bool,
) -> ToolPayloadInner {
    scan_metadata_with_filediff(tool_name, input_raw, input, metadata_raw, None, wire_content_out, preset_meta_out, wire_error, wire_ran, keep_meta_out, compress).0
}

/// Same as [`scan_metadata_with_input`], also returning whether `metadata_raw` contained a
/// top-level JSON object `"filediff"` member (before dead-member splicing) in a single pass on
/// valid metadata JSON, falling back only if the combined visitor or trailing-data check fails.
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_metadata_with_filediff(
    tool_name: &str, input_raw: ColdStr, input: InputScanResult, metadata_raw: &str,
    shared_raw: Option<&Arc<str>>, wire_content_out: Option<&str>, preset_meta_out: Option<Box<str>>,
    wire_error: Option<Box<str>>, wire_ran: Option<i64>, keep_meta_out: bool, compress: bool,
) -> (ToolPayloadInner, bool) {
    scan_metadata_inner(tool_name, input_raw, input, metadata_raw, shared_raw, wire_content_out, None, preset_meta_out, wire_error, wire_ran, keep_meta_out, compress)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_metadata_inner(
    tool_name: &str,
    input_raw: ColdStr,
    input: InputScanResult,
    metadata_raw: &str,
    shared_raw: Option<&Arc<str>>,
    wire_content_out: Option<&str>,
    wire_content_pre: Option<super::output_scan::PlainAsciiScan>,
    preset_meta_out: Option<Box<str>>,
    wire_error: Option<Box<str>>,
    wire_ran: Option<i64>,
    keep_meta_out: bool,
    compress: bool,
) -> (ToolPayloadInner, bool) {
    let wire_has_content = wire_content_out.is_some();
    let splice_file_diffs = splices_file_diff_meta(tool_name);
    let splice_tool_calls = splices_tool_calls_meta(tool_name);
    let mut meta = MetaSummaryBuilder::with_wire(wire_error.clone(), wire_ran);
    let mut has_filediff_object = false;
    let mut scanned_content_out: Option<Box<str>> = None;
    let mut scanned_meta_out: Option<Box<str>> = None;
    let mut spliced_members: Vec<(usize, usize)> = Vec::new();

    struct MetaVisitor<'a> {
        raw_src: &'a str,
        wire_has_content: bool,
        keep_meta_out: bool,
        splice_file_diffs: bool,
        execute: bool,
        splice_tool_calls: bool,
        compress: bool,
        meta: &'a mut MetaSummaryBuilder,
        has_filediff_object: &'a mut bool,
        scanned_content_out: &'a mut Option<Box<str>>,
        scanned_meta_out: &'a mut Option<Box<str>>,
        spliced_members: &'a mut Vec<(usize, usize)>,
    }

    impl<'de> Visitor<'de> for MetaVisitor<'_> {
        lenient_arms!((), ());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
            drain_seq(seq)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match &*k {
                    TOOL_OUTPUT => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        record_meta_output(self.raw_src, rv.get(), self.wire_has_content, self.scanned_content_out, self.spliced_members).map_err(de::Error::custom)?;
                    }
                    "output" => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        let drop_val = !self.keep_meta_out && (self.wire_has_content || self.scanned_content_out.is_some());
                        record_meta_output(self.raw_src, rv.get(), drop_val, self.scanned_meta_out, self.spliced_members).map_err(de::Error::custom)?;
                    }
                    "filediff" => {
                        let raw = map.next_value::<&'de RawValue>()?.get();
                        *self.has_filediff_object |= raw.trim_start().starts_with('{');
                        if self.splice_file_diffs {
                            push_member_range(self.raw_src, raw, self.spliced_members);
                        }
                    }
                    "diff" if self.splice_file_diffs => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        push_member_range(self.raw_src, rv.get(), self.spliced_members);
                    }
                    "files" => {
                        let FilesScan(flen, fitems) = map.next_value_seed(FilesScanSeed {
                            raw_src: self.raw_src,
                            splice_before_after: self.splice_file_diffs,
                            spliced_members: self.spliced_members,
                        })?;
                        self.meta.f.files_len = flen;
                        self.meta.f.files = fitems;
                    }
                    "mcpApp" if !self.execute => {
                        self.meta.mcp_app = map.next_value::<&'de RawValue>()?.get().starts_with('{');
                    }
                    "toolCalls" => {
                        let ToolCallsScan(exec, app) = map.next_value_seed(ToolCallsScanSeed {
                            raw_src: self.raw_src,
                            splice_dead: self.splice_tool_calls,
                            compress: self.compress,
                            spliced_members: self.spliced_members,
                        })?;
                        if self.execute { self.meta.mcp_app = app; }
                        self.meta.f.execute = exec.map(Box::new);
                    }
                    "loaded" => {
                        let LoadedScan(llen, litems) = map.next_value()?;
                        self.meta.f.loaded_len = llen;
                        self.meta.f.loaded = litems;
                    }
                    "diagnostics" => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        self.meta.f.diagnostics = parse_diagnostics(rv.get());
                    }
                    key if is_meta_atom_key(key) => {
                        apply_meta_atom(self.meta, key, map.next_value::<Atom<'de>>()?);
                    }
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(())
        }
    }

    let mut de = serde_json::Deserializer::from_str(metadata_raw);
    let parsed = de
        .deserialize_any(MetaVisitor {
            raw_src: metadata_raw,
            wire_has_content,
            keep_meta_out,
            splice_file_diffs,
            execute: tool_name == "execute",
            splice_tool_calls,
            compress,
            meta: &mut meta,
            has_filediff_object: &mut has_filediff_object,
            scanned_content_out: &mut scanned_content_out,
            scanned_meta_out: &mut scanned_meta_out,
            spliced_members: &mut spliced_members,
        })
        .and_then(|()| de.end());

    let (content_out, mut meta_out) = if parsed.is_err() {
        meta = MetaSummaryBuilder::with_wire(wire_error.clone(), wire_ran);
        has_filediff_object = has_filediff_object_fallback(metadata_raw);
        spliced_members.clear();
        (wire_content_out.map(Cow::Borrowed), preset_meta_out)
    } else {
        let co = wire_content_out
            .map(Cow::Borrowed)
            .or_else(|| scanned_content_out.map(|b| Cow::Owned(b.into_string())));
        (co, scanned_meta_out.or(preset_meta_out))
    };

    if !keep_meta_out && content_out.is_some() {
        meta_out = None;
    }

    let cleaned_meta: Cow<'_, str> = if !spliced_members.is_empty() {
        Cow::Owned(splice_out_members(metadata_raw, &mut spliced_members))
    } else {
        Cow::Borrowed(metadata_raw)
    };

    let base_hash = hash64_tool_parts(
        &cleaned_meta,
        content_out.as_deref(),
        meta_out.as_deref(),
        wire_error.as_deref(),
    );
    let metadata_hash = mix_ran_hash(base_hash, wire_ran);
    let count_lines = input.has_code
        || meta.f.execute.is_some()
        || !matches!(meta.f.job_id, JobIdField::Absent)
        || cleaned_meta == "{}"
        || cleaned_meta == "null";
    let settled_output = content_out.as_deref().or(meta_out.as_deref());
    let out_facts = super::output_scan::scan_output_facts(
        tool_name,
        settled_output,
        meta.f.job_id.as_str(),
        count_lines,
        wire_content_out.and(wire_content_pre),
    );
    let summary = meta.finish(input, metadata_hash, out_facts);

    debug_assert!(shared_raw.is_none_or(|arc| arc.as_ref() == metadata_raw));
    let metadata = if compress {
        ColdStr::compress_raw_json(&cleaned_meta)
    } else if matches!(cleaned_meta, Cow::Borrowed(_))
        && !matches!(&*cleaned_meta, "" | "{}" | "null")
        && let Some(arc) = shared_raw
    {
        ColdStr::from_arc(Arc::clone(arc))
    } else {
        ColdStr::from_raw_json_plain(&cleaned_meta)
    };
    let pack_str = |s: &str| {
        if compress { ColdStr::compress_str(s) } else { ColdStr::from_str_plain(s) }
    };
    let tail = PayloadTail::pack(content_out.as_deref().map(pack_str), meta_out.as_deref().map(pack_str), wire_error);

    (ToolPayloadInner { summary, input: input_raw, metadata, tail }, has_filediff_object)
}

/// Scans an inner built-in file-mutation/script `toolCalls[*].metadata` JSON object and splices
/// unread `"filediff"`, `"diff"`, and `files[*].{"before","after"}` blobs (plus `"output"` and
/// `"opencode-kit.output"` when `splice_output` is true — strictly for file-mutation tools, never
/// nested `"execute"` calls whose runtime errors read `output`) without building a `Value` tree.
/// Returns both the cleaned JSON slice and the byte ranges relative to `raw_meta` so the parent
/// `execute` metadata buffer can splice the exact same inner ranges in its single O(N) pass.
pub(super) fn splice_inner_file_diff_meta(raw_meta: &str, splice_output: bool) -> (Cow<'_, str>, Vec<(usize, usize)>) {
    struct InnerFileSeed<'a> {
        raw_src: &'a str,
        members: &'a mut Vec<(usize, usize)>,
    }
    impl<'de> DeserializeSeed<'de> for InnerFileSeed<'_> {
        type Value = ();
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            struct V<'a> { raw_src: &'a str, members: &'a mut Vec<(usize, usize)> }
            impl<'de> Visitor<'de> for V<'_> {
                lenient_arms!((), ());
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> { drain_seq(seq) }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                        match &*k {
                            "before" | "after" => {
                                let rv = map.next_value::<&'de RawValue>()?;
                                push_member_range(self.raw_src, rv.get(), self.members);
                            }
                            _ => { map.next_value::<IgnoredAny>()?; }
                        }
                    }
                    Ok(())
                }
            }
            d.deserialize_any(V { raw_src: self.raw_src, members: self.members })
        }
    }
    struct InnerFilesSeed<'a> {
        raw_src: &'a str,
        members: &'a mut Vec<(usize, usize)>,
    }
    impl<'de> DeserializeSeed<'de> for InnerFilesSeed<'_> {
        type Value = ();
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            struct V<'a> { raw_src: &'a str, members: &'a mut Vec<(usize, usize)> }
            impl<'de> Visitor<'de> for V<'_> {
                lenient_arms!((), ());
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> { drain_map(map) }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                    while seq.next_element_seed(InnerFileSeed { raw_src: self.raw_src, members: self.members })?.is_some() {}
                    Ok(())
                }
            }
            d.deserialize_any(V { raw_src: self.raw_src, members: self.members })
        }
    }
    struct V<'a> { raw_src: &'a str, splice_output: bool, members: &'a mut Vec<(usize, usize)> }
    impl<'de> Visitor<'de> for V<'_> {
        lenient_arms!((), ());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> { drain_seq(seq) }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match &*k {
                    "filediff" | "diff" => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        push_member_range(self.raw_src, rv.get(), self.members);
                    }
                    "output" | TOOL_OUTPUT if self.splice_output => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        push_member_range(self.raw_src, rv.get(), self.members);
                    }
                    "files" => {
                        map.next_value_seed(InnerFilesSeed { raw_src: self.raw_src, members: self.members })?;
                    }
                    _ => { map.next_value::<IgnoredAny>()?; }
                }
            }
            Ok(())
        }
    }
    let mut members = Vec::new();
    let mut de = serde_json::Deserializer::from_str(raw_meta);
    if de.deserialize_any(V { raw_src: raw_meta, splice_output, members: &mut members }).and_then(|()| de.end()).is_err()
        || members.is_empty()
    {
        return (Cow::Borrowed(raw_meta), Vec::new());
    }
    let mut local = members.clone();
    let cleaned = splice_out_members(raw_meta, &mut local);
    (Cow::Owned(cleaned), members)
}

/// Streams `metadata.files[target_index].patch` without building a `Vec<&RawValue>` or `Value` DOM.
pub(crate) fn extract_file_patch(metadata_raw: &str, target_index: usize) -> Option<String> {
    let mut out = [None];
    extract_file_patches(metadata_raw, &[target_index], &mut out);
    out[0].take()
}

/// Streams `metadata.files[i].patch` for strictly ascending `targets` into `out` in one pass.
/// Skips non-target elements and sibling keys via `IgnoredAny`, drains the full JSON document so
/// `de.end()` validates trailing syntax, and applies last-wins on duplicate `"files"`/`"patch"` keys.
pub(super) fn extract_file_patches(metadata_raw: &str, targets: &[usize], out: &mut [Option<String>]) {
    out.fill(None);
    if targets.is_empty() { return; }
    struct FilePatch(Option<String>);
    map_visitor!('de, FilePatch, FilePatch(None), |map| {
        let mut patch = None;
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            if &*k == "patch" { patch = map.next_value::<crate::json::lenient::StrictLenientString>()?.0; } else { map.next_value::<IgnoredAny>()?; }
        }
        Ok(FilePatch(patch))
    });
    struct Files<'a>(&'a [usize], &'a mut [Option<String>]);
    impl<'de> DeserializeSeed<'de> for Files<'_> {
        type Value = ();
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> { self.1.fill(None); d.deserialize_any(self) }
    }
    impl<'de> Visitor<'de> for Files<'_> {
        lenient_arms!((), ());
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> { drain_map(map) }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            let (mut idx, mut pos) = (0usize, 0usize);
            while let Some(&target) = self.0.get(pos) {
                if idx == target {
                    let Some(FilePatch(patch)) = seq.next_element()? else { return Ok(()); };
                    if let Some(slot) = self.1.get_mut(pos) { *slot = patch; }
                    pos += 1;
                } else if seq.next_element::<IgnoredAny>()?.is_none() { return Ok(()); }
                idx += 1;
            }
            drain_seq(seq)
        }
    }
    struct Meta<'a>(&'a [usize], &'a mut [Option<String>]);
    impl<'de> Visitor<'de> for Meta<'_> {
        lenient_arms!((), ());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> { drain_seq(seq) }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if &*k == "files" { map.next_value_seed(Files(self.0, self.1))?; } else { map.next_value::<IgnoredAny>()?; }
            }
            Ok(())
        }
    }
    let mut de = serde_json::Deserializer::from_str(metadata_raw);
    if de.deserialize_any(Meta(targets, out)).and_then(|()| de.end()).is_err() { out.fill(None); }
}
