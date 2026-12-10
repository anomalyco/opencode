//! Single-pass streaming raw-JSON metadata scanner, `"output"` byte-range splicer, and targeted
//! single-file `patch` reader for [`super::ToolPayload`].

use std::borrow::Cow;

use serde::de::{self, DeserializeSeed, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, value::RawValue};

use super::calls_scan::ToolCallsScan;
use super::summary::{
    FileChangeStatus, InputScanResult, JobIdField, MetaSummaryBuilder, ToolDiagnosticSummary,
    ToolFileSummary, is_chainable_patch, summarize_file_entry,
};
use super::{ColdStr, PayloadTail, SHELL_MESSAGE, TOOL_ERROR, TOOL_OUTPUT, TOOL_RAN, ToolPayloadInner};
use crate::model::parse::lenient::{Atom, KeyStr, drain_seq, hash64, lenient_arms, seq_visitor};

struct FileItemSeed {
    raw_index: usize,
}

impl<'de> DeserializeSeed<'de> for FileItemSeed {
    type Value = Option<ToolFileSummary>;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(usize);
        impl<'de> Visitor<'de> for V {
            lenient_arms!(Option<ToolFileSummary>, None);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut file: Option<Box<str>> = None;
                let mut additions: Option<Option<u64>> = None;
                let mut deletions: Option<Option<u64>> = None;
                let mut status: Option<Option<FileChangeStatus>> = None;
                let mut patch_info: Option<(bool, bool)> = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "file" => file = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                        "additions" => additions = Some(map.next_value::<Atom<'de>>()?.as_count()),
                        "deletions" => deletions = Some(map.next_value::<Atom<'de>>()?.as_count()),
                        "status" => {
                            status = Some(map.next_value::<Atom<'de>>()?.as_str().and_then(FileChangeStatus::parse));
                        }
                        "patch" => {
                            let a = map.next_value::<Atom<'de>>()?;
                            patch_info = Some(match a.as_str() {
                                Some(p) => (true, is_chainable_patch(p)),
                                None => (false, false),
                            });
                        }
                        _ => { map.next_value::<IgnoredAny>()?; }
                    }
                }
                Ok(summarize_file_entry(self.0, file, additions, deletions, status, patch_info))
            }
        }
        d.deserialize_any(V(self.raw_index))
    }
}

struct FilesScan(Option<usize>, Box<[ToolFileSummary]>);
seq_visitor!('de, FilesScan, FilesScan(None, Box::new([])), |seq| {
    let mut summaries = Vec::new();
    let mut idx = 0usize;
    while let Some(sum) = seq.next_element_seed(FileItemSeed { raw_index: idx })? {
        if let Some(s) = sum {
            summaries.push(s);
        }
        idx += 1;
    }
    Ok(FilesScan(Some(idx), summaries.into_boxed_slice()))
});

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

fn find_member_range(src: &str, val_raw: &str) -> Option<(usize, usize)> {
    let base = src.as_ptr() as usize;
    let sub = val_raw.as_ptr() as usize;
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

fn splice_out_members(src: &str, members: &[(usize, usize)]) -> String {
    if let &[(m_start, m_end)] = members {
        let (cut_start, cut_end) = single_cut_range(src, m_start, m_end);
        let mut out = String::with_capacity(src.len().saturating_sub(cut_end - cut_start));
        out.push_str(&src[..cut_start]);
        out.push_str(&src[cut_end..]);
        return out;
    }
    let mut buf = src.to_owned();
    for &(m_start, m_end) in members.iter().rev() {
        let (cut_start, cut_end) = single_cut_range(&buf, m_start, m_end);
        buf.replace_range(cut_start..cut_end, "");
    }
    buf
}

/// Scans `metadata_raw` JSON without building a `Value` tree, combining it with a pre-scanned
/// [`InputScanResult`] and splicing string `"output"` / `"opencode-kit.output"` (or any `"output"`
/// superseded by `content_output`) out of the retained raw slice so tool output text is stored once.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_metadata_with_input(
    input_raw: ColdStr,
    input: InputScanResult,
    metadata_raw: &str,
    wire_content_out: Option<Box<str>>,
    preset_meta_out: Option<Box<str>>,
    wire_error: Option<Box<str>>,
    wire_ran: Option<i64>,
    keep_meta_out: bool,
    compress: bool,
) -> ToolPayloadInner {
    let wire_has_content = wire_content_out.is_some();
    let mut meta = MetaSummaryBuilder::with_wire(wire_error.clone(), wire_ran);
    let mut scanned_content_out: Option<Box<str>> = None;
    let mut scanned_meta_out: Option<Box<str>> = None;
    let mut output_members: Vec<(usize, usize)> = Vec::new();

    struct MetaVisitor<'a> {
        raw_src: &'a str,
        wire_has_content: bool,
        keep_meta_out: bool,
        meta: &'a mut MetaSummaryBuilder,
        scanned_content_out: &'a mut Option<Box<str>>,
        scanned_meta_out: &'a mut Option<Box<str>>,
        output_members: &'a mut Vec<(usize, usize)>,
    }

    impl<'de> Visitor<'de> for MetaVisitor<'_> {
        lenient_arms!((), ());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
            drain_seq(seq)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                match &*k {
                    TOOL_ERROR => {
                        let a = map.next_value::<Atom<'de>>()?;
                        if self.meta.f.error.is_none() {
                            self.meta.f.error = a.into_boxed_str();
                        }
                    }
                    TOOL_RAN => {
                        let a = map.next_value::<Atom<'de>>()?;
                        if self.meta.ran.is_none() {
                            self.meta.ran = a.as_i64();
                        }
                    }
                    TOOL_OUTPUT => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        if self.wire_has_content {
                            if let Some(m) = find_member_range(self.raw_src, rv.get()) {
                                self.output_members.push(m);
                            }
                        } else {
                            let a: Atom<'_> = serde_json::from_str(rv.get()).map_err(de::Error::custom)?;
                            if let Some(s) = a.into_boxed_str() {
                                if let Some(m) = find_member_range(self.raw_src, rv.get()) {
                                    self.output_members.push(m);
                                }
                                *self.scanned_content_out = Some(s);
                            }
                        }
                    }
                    "output" => {
                        let rv = map.next_value::<&'de RawValue>()?;
                        if !self.keep_meta_out && (self.wire_has_content || self.scanned_content_out.is_some()) {
                            if let Some(m) = find_member_range(self.raw_src, rv.get()) {
                                self.output_members.push(m);
                            }
                        } else {
                            let a: Atom<'_> = serde_json::from_str(rv.get()).map_err(de::Error::custom)?;
                            if let Some(s) = a.into_boxed_str() {
                                if let Some(m) = find_member_range(self.raw_src, rv.get()) {
                                    self.output_members.push(m);
                                }
                                *self.scanned_meta_out = Some(s);
                            }
                        }
                    }
                    "files" => {
                        let FilesScan(flen, fitems) = map.next_value()?;
                        self.meta.f.files_len = flen;
                        self.meta.f.files = fitems;
                    }
                    "toolCalls" => {
                        let ToolCallsScan(exec) = map.next_value()?;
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
                    "count" => self.meta.f.meta_count = map.next_value::<Atom<'de>>()?.as_u64(),
                    "matches" => self.meta.f.meta_matches = map.next_value::<Atom<'de>>()?.as_u64(),
                    SHELL_MESSAGE => self.meta.shell_message = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "sessionID" => {
                        self.meta.f.meta_session_id = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "shellID" => self.meta.f.shell_id = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                    "jobID" => {
                        let a = map.next_value::<Atom<'de>>()?;
                        self.meta.f.job_id = if a.is_null() {
                            JobIdField::Null
                        } else {
                            JobIdField::NonNull(a.into_boxed_str())
                        };
                    }
                    "status" => self.meta.f.meta_status = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                    "name" => self.meta.f.meta_name = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty()),
                    "command" => {
                        self.meta.f.meta_command = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "exit" => self.meta.f.exit = map.next_value::<Atom<'de>>()?.as_i64(),
                    "timeout" => self.meta.timeout = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "interrupted" => self.meta.interrupted = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "truncated" => self.meta.truncated = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "error" => self.meta.meta_error = map.next_value::<Atom<'de>>()?.as_bool(),
                    "background" => self.meta.meta_background = map.next_value::<Atom<'de>>()?.as_bool(),
                    "repeatCount" => {
                        self.meta.f.repeat_count = map.next_value::<Atom<'de>>()?.as_u64().filter(|&n| n > 1);
                    }
                    "fromExecute" => self.meta.from_execute = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
                    "sourceCallID" => {
                        self.meta.f.source_call_id = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty());
                    }
                    "scriptError" => self.meta.script_error = map.next_value::<Atom<'de>>()?.as_bool() == Some(true),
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
            meta: &mut meta,
            scanned_content_out: &mut scanned_content_out,
            scanned_meta_out: &mut scanned_meta_out,
            output_members: &mut output_members,
        })
        .and_then(|()| de.end());

    let (content_out, mut meta_out) = if parsed.is_err() {
        meta = MetaSummaryBuilder::with_wire(wire_error.clone(), wire_ran);
        output_members.clear();
        (wire_content_out, preset_meta_out)
    } else {
        (wire_content_out.or(scanned_content_out), scanned_meta_out.or(preset_meta_out))
    };

    if !keep_meta_out && content_out.is_some() {
        meta_out = None;
    }

    let cleaned_meta: Cow<'_, str> =
        if !output_members.is_empty() && (content_out.is_some() || meta_out.is_some()) {
            Cow::Owned(splice_out_members(metadata_raw, &output_members))
        } else {
            Cow::Borrowed(metadata_raw)
        };

    let metadata_hash = hash64((
        &*cleaned_meta,
        content_out.as_deref(),
        meta_out.as_deref(),
        wire_error.as_deref(),
        wire_ran,
    ));
    let count_lines = input.has_code
        || meta.f.execute.is_some()
        || !matches!(meta.f.job_id, JobIdField::Absent)
        || cleaned_meta == "{}"
        || cleaned_meta == "null";
    let settled_output = content_out.as_deref().or(meta_out.as_deref());
    let out_facts = super::output_scan::scan_output_facts(
        settled_output,
        meta.f.job_id.as_str(),
        count_lines,
    );
    let summary = meta.finish(input, metadata_hash, out_facts);

    let metadata = if compress {
        ColdStr::compress_raw_json(&cleaned_meta)
    } else {
        ColdStr::from_raw_json_plain(&cleaned_meta)
    };
    let pack_opt = |opt: Option<Box<str>>| -> Option<ColdStr> {
        opt.map(|b| {
            if compress { ColdStr::compress_str(&b) } else { ColdStr::from_str_plain(&b) }
        })
    };
    let tail = PayloadTail::pack(pack_opt(content_out), pack_opt(meta_out), wire_error);

    ToolPayloadInner { summary, input: input_raw, metadata, tail }
}

/// Extracts ONLY `metadata.files[target_index].patch` via `RawValue` + `IgnoredAny`, skipping
/// sibling patches and `filediff` before/after file texts without building a `Value` tree.
pub(crate) fn extract_file_patch(metadata_raw: &str, target_index: usize) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Meta<'a> {
        #[serde(borrow, default)]
        files: Vec<&'a RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct FilePatch {
        #[serde(default)]
        patch: Value,
    }
    let meta = serde_json::from_str::<Meta<'_>>(metadata_raw).ok()?;
    match serde_json::from_str::<FilePatch>(meta.files.get(target_index)?.get()).ok()?.patch {
        Value::String(s) => Some(s),
        _ => None,
    }
}