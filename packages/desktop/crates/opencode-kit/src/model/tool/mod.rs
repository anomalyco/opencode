//! Tool-call payload storage (`ToolPayload`: compact raw JSON + pre-extracted [`ToolSummary`],
//! materializing `serde_json::Value` on demand without retaining parsed `Value` caches) and
//! OpenCode metadata conventions (`opencode-kit.error`, `opencode-kit.ran`, `opencode-kit.output`,
//! `opencode-kit.shellMessage`).

mod bytes;
pub(crate) mod calls_scan;
pub mod codemode;
mod cold_str;
mod input;
mod output_scan;
pub use output_scan::websearch_page_parts;
pub(super) use output_scan::PlainAsciiScan;
mod prepared;
pub mod summary;
mod tail;
pub(crate) mod wire_scan;

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value, json};

use super::ToolStatus;
pub use bytes::ToolPayloadBytes;
pub use prepared::{
    PreparedToolCalled, PreparedToolFinish, PreparedToolPayload, PreparedToolProgress,
};
pub use codemode::{
    CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, CollapsedCallStatus, CollapsedCallSummary,
    ExecuteGroupFacts, ExecuteScriptCounts, ExecuteSources, ExecuteSummary, FLATTEN_THRESHOLD, current_tool_name,
    normalize_codemode_tool_name, split_tool_namespace,
};
pub(crate) use cold_str::{COLD_STR_MIN_BYTES, ColdStr};
pub use cold_str::release_tls_zstd_contexts;
pub use summary::{
    CustomInputSummary, FileChangeStatus, InputScanResult, JobIdField, ToolDiagnosticSummary,
    ToolFileSummary, ToolSummary, is_chainable_patch, one_line_prefix,
};
pub(crate) use tail::PayloadTail;

/// Where a failed tool call's error message is kept in its `metadata`.
pub(super) const TOOL_ERROR: &str = "opencode-kit.error";

/// Where a tool call's start, in Unix milliseconds, is kept in its `metadata`.
pub(super) const TOOL_RAN: &str = "opencode-kit.ran";

/// Where a finished tool call's text result is kept in its `metadata`.
pub(super) const TOOL_OUTPUT: &str = "opencode-kit.output";

/// Where a composer shell command's call is marked in its `metadata`.
pub(super) const SHELL_MESSAGE: &str = "opencode-kit.shellMessage";

pub(crate) struct ToolPayloadInner {
    pub(crate) summary: ToolSummary,
    pub(crate) input: ColdStr,
    pub(crate) metadata: ColdStr,
    pub(crate) tail: PayloadTail,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ToolPayloadInner>() <= 192);

impl ToolPayloadInner {
    #[inline]
    fn wire_ran(&self) -> Option<i64> {
        self.summary.has_wire_ran().then(|| self.summary.ran()).flatten()
    }

    fn materialize_input(&self) -> Value {
        let raw = self.input.as_cow();
        crate::json::from_str(&raw).unwrap_or(Value::Null)
    }

    fn materialize_metadata(&self) -> Value {
        let raw_meta = self.metadata.as_cow();
        let mut m = crate::json::from_str(&raw_meta).unwrap_or(Value::Null);
        if let Some(err) = self.tail.wire_error() {
            object(&mut m)[TOOL_ERROR] = Value::String(err.to_owned());
        }
        if let Some(out) = self.tail.content_output() {
            object(&mut m)[TOOL_OUTPUT] = Value::String(out.as_cow().into_owned());
        }
        if let Some(out) = self.tail.meta_output() {
            object(&mut m)["output"] = Value::String(out.as_cow().into_owned());
        } else if self.tail.content_output().is_some()
            && let Some(map) = m.as_object_mut()
        {
            map.remove("output");
        }
        if let Some(ran) = self.wire_ran() {
            object(&mut m)[TOOL_RAN] = Value::from(ran);
        }
        m
    }
}

/// Shareable (`Arc`-backed) tool payload holding a pre-extracted [`ToolSummary`] alongside compact
/// raw JSON slices (`"output"` stored once and spliced out of `metadata`, settled large strings
/// zstd/deflate-compressed on demand). Keeping transcripts packed without retained `Value` trees
/// cuts collapsed heap while keeping every open tab resident for instant switching.
#[derive(Clone)]
pub struct ToolPayload(Arc<ToolPayloadInner>);

impl std::fmt::Debug for ToolPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolPayload")
            .field("input_hash", &self.0.summary.input.input_hash)
            .field("metadata_hash", &self.0.summary.metadata_hash)
            .finish()
    }
}

impl Default for ToolPayload {
    fn default() -> Self {
        static EMPTY: OnceLock<ToolPayload> = OnceLock::new();
        EMPTY
            .get_or_init(|| Self::from_preview("", "null", "null", None, None, None, None))
            .clone()
    }
}

impl PartialEq for ToolPayload {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        let (a, b) = (&*self.0, &*other.0);
        a.summary.input.input_hash == b.summary.input.input_hash
            && a.summary.metadata_hash == b.summary.metadata_hash
            && a.input == b.input
            && a.metadata == b.metadata
            && a.wire_ran() == b.wire_ran()
            && a.tail == b.tail
    }
}

fn json_or_null(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

impl ToolPayload {
    pub fn new(name: &str, input: Value, metadata: Value) -> Self {
        Self::from_values_settled(name, &input, &metadata, None, None, None, false)
    }

    pub(super) fn from_values(
        name: &str,
        input: &Value,
        metadata: &Value,
        content_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) -> Self {
        Self::from_values_settled(name, input, metadata, content_output, error, ran, false)
    }

    pub(super) fn from_values_settled(
        name: &str,
        input: &Value,
        metadata: &Value,
        content_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
        settled: bool,
    ) -> Self {
        Self::from_preview_settled(
            name,
            &json_or_null(input),
            &json_or_null(metadata),
            content_output,
            None,
            error,
            ran,
            settled,
        )
    }

    pub(super) fn from_preview(
        name: &str,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<Box<str>>,
        meta_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) -> Self {
        Self::from_preview_settled(
            name,
            input_raw,
            metadata_raw,
            content_output,
            meta_output,
            error,
            ran,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_preview_settled(
        name: &str,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<Box<str>>,
        meta_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
        settled: bool,
    ) -> Self {
        let in_scan = calls_scan::scan_input_json(name, input_raw);
        let keep_meta_out = meta_output.is_some();
        let input_cold = if settled {
            ColdStr::compress_raw_json(input_raw)
        } else {
            ColdStr::from_raw_json_plain(input_raw)
        };
        let inner = wire_scan::scan_metadata_with_input(
            name,
            input_cold,
            in_scan,
            metadata_raw,
            content_output.as_deref(),
            meta_output,
            error,
            ran,
            keep_meta_out,
            settled,
        );
        Self(Arc::new(inner))
    }

    /// Like [`Self::from_preview_settled`], accepting borrowed `content_output`, `meta_output`,
    /// and `error` slices. When `metadata_raw` is `"null"` or `"{}"` (no JSON keys to scan or
    /// splice), skips `serde_json` scanning and builds [`ColdStr`] outputs directly from the
    /// borrowed slices without intermediate `String`/`Box<str>` allocations.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_preview_borrowed(
        name: &str,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<&str>,
        meta_output: Option<&str>,
        error: Option<&str>,
        ran: Option<i64>,
        settled: bool,
    ) -> Self {
        Self::from_preview_borrowed_prescanned(name, input_raw, metadata_raw, content_output, None, meta_output, error, ran, settled)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_preview_borrowed_prescanned(
        name: &str,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<&str>,
        content_pre: Option<PlainAsciiScan>,
        meta_output: Option<&str>,
        error: Option<&str>,
        ran: Option<i64>,
        settled: bool,
    ) -> Self {
        if !matches!(metadata_raw, "null" | "{}") {
            let in_scan = calls_scan::scan_input_json(name, input_raw);
            let input_cold = if settled {
                ColdStr::compress_raw_json(input_raw)
            } else {
                ColdStr::from_raw_json_plain(input_raw)
            };
            let (inner, _) = wire_scan::scan_metadata_inner(
                name,
                input_cold,
                in_scan,
                metadata_raw,
                None,
                content_output,
                content_pre,
                meta_output.map(Box::from),
                error.map(Box::from),
                ran,
                meta_output.is_some(),
                settled,
            );
            return Self(Arc::new(inner));
        }
        let in_scan = calls_scan::scan_input_json(name, input_raw);
        let input_cold = if settled {
            ColdStr::compress_raw_json(input_raw)
        } else {
            ColdStr::from_raw_json_plain(input_raw)
        };
        let base_hash = crate::model::parse::lenient::hash64_tool_parts(
            metadata_raw,
            content_output,
            meta_output,
            error,
        );
        let metadata_hash = wire_scan::mix_ran_hash(base_hash, ran);
        let out_facts = output_scan::scan_output_facts(name, content_output.or(meta_output), None, true, content_output.and(content_pre));
        let wire_error: Option<Box<str>> = error.map(Box::from);
        let summary = summary::MetaSummaryBuilder::with_wire(wire_error.clone(), ran).finish(
            in_scan,
            metadata_hash,
            out_facts,
        );
        let pack_opt = |opt: Option<&str>| {
            opt.map(|s| if settled { ColdStr::compress_str(s) } else { ColdStr::from_str_plain(s) })
        };
        let tail = PayloadTail::pack(pack_opt(content_output), pack_opt(meta_output), wire_error);
        Self(Arc::new(ToolPayloadInner {
            summary,
            input: input_cold,
            metadata: ColdStr::from_raw_json_plain(metadata_raw),
            tail,
        }))
    }

    pub fn from_synthetic(
        call: &CollapsedCallSummary,
        parent_id: &str,
        call_error: Option<String>,
    ) -> Self {
        let mut meta = if call.status == CollapsedCallStatus::Completed
            && let Some(raw) = call.metadata()
            && let Ok(Value::Object(map)) = crate::json::from_str::<Value>(&raw)
        {
            map
        } else {
            Map::with_capacity(4)
        };
        meta.insert("fromExecute".into(), Value::Bool(true));
        meta.insert("sourceCallID".into(), Value::String(parent_id.to_owned()));
        if call.count > 1 {
            meta.insert("repeatCount".into(), Value::Number(call.count.into()));
        }
        if call.tool.as_ref() == "subagent" && call.status == CollapsedCallStatus::Completed {
            meta.insert("status".into(), Value::String("completed".into()));
        }
        let meta_raw = serde_json::to_string(&Value::Object(meta)).unwrap_or_else(|_| "{}".into());
        let wire_error = call_error
            .or_else(|| (call.status == CollapsedCallStatus::Interrupted).then(|| "Tool execution interrupted".to_owned()))
            .map(String::into_boxed_str);
        let inner = wire_scan::scan_metadata_with_input(
            &call.tool,
            ColdStr::from_arc(Arc::clone(&call.norm_input)),
            call.input_summary.clone(),
            &meta_raw,
            None,
            None,
            wire_error,
            None,
            false,
            false,
        );
        Self(Arc::new(inner))
    }

    pub fn from_synthetic_script_error(parent_id: &str, error: &str) -> Self {
        Self::new(
            "execute",
            json!({}),
            json!({
                "fromExecute": true,
                "sourceCallID": parent_id,
                "scriptError": true,
                TOOL_ERROR: error,
            }),
        )
    }

    pub fn title(&self, name: &str) -> String {
        self.0.summary.title(name)
    }

    #[inline]
    pub fn summary(&self) -> &ToolSummary {
        &self.0.summary
    }

    /// Whether this payload carries a `content_output` slot (wire `content` text or
    /// `opencode-kit.output`). When `false`, [`ToolSummary::has_clean_output`] and
    /// [`ToolSummary::clean_output_lines`] were scanned from `meta_output` alone.
    #[inline]
    pub fn has_content_output(&self) -> bool {
        self.0.tail.content_output().is_some()
    }

    #[inline]
    fn output_slot(&self, status: &ToolStatus) -> Option<&ColdStr> {
        match status {
            ToolStatus::Running => self.0.tail.meta_output(),
            _ => self.0.tail.content_output().or_else(|| self.0.tail.meta_output()),
        }
    }

    pub fn output(&self, status: &ToolStatus) -> Option<Cow<'_, str>> {
        self.output_slot(status).map(ColdStr::as_cow)
    }

    /// Clones the backing `Arc<str>` for [`Self::output`] in O(1) when stored uncompressed
    /// (`Plain` or `Incompressible`), returning `None` when absent, empty, or compressed.
    #[inline]
    pub fn output_arc(&self, status: &ToolStatus) -> Option<Arc<str>> {
        self.output_slot(status).and_then(ColdStr::as_arc)
    }

    /// Bounded UTF-8 prefix of [`Self::output`] (at most `max_bytes` bytes), streaming only the
    /// leading bytes when compressed instead of inflating multi-MB payloads.
    pub fn output_prefix(&self, status: &ToolStatus, max_bytes: usize) -> Option<Cow<'_, str>> {
        self.output_slot(status).map(|s| s.prefix(max_bytes))
    }

    /// Uncompressed byte length of [`Self::output`] in O(1) without decompressing.
    #[inline]
    pub fn output_len(&self, status: &ToolStatus) -> usize {
        self.output_slot(status).map_or(0, ColdStr::raw_len)
    }

    /// Raw stored metadata JSON slice, decompressing on demand if cold.
    ///
    /// `"output"` / `"opencode-kit.output"` are always spliced out into `PayloadTail`. For built-in
    /// file-mutation/script tools (`edit`, `multiedit`, `write`, `patch`, `apply_patch`,
    /// `notebook_edit`, `execute`) unread `"filediff"`, top-level `"diff"`, and
    /// `files[*].{"before", "after"}` are also spliced out; for Code Mode tools (`execute`,
    /// `codemode`) unread `toolCalls[*]."output"` and non-flattened `toolCalls[*]."metadata"` are
    /// spliced out. Custom / MCP tool metadata is retained losslessly.
    #[inline]
    pub fn raw_metadata(&self) -> Cow<'_, str> {
        self.0.metadata.as_cow()
    }

    /// Compresses settled `Plain` fields (`>= 512 B`, ratio `< 7/8`) in place when uniquely owned,
    /// or replaces the inner `Arc` only when at least one field shrinks.
    pub(super) fn compress_settled(&mut self) {
        if !self.0.input.can_compress()
            && !self.0.metadata.can_compress()
            && !self.0.tail.has_compressible()
            && !self.0.summary.has_compressible()
        {
            return;
        }
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            inner.input.compress_in_place();
            inner.metadata.compress_in_place();
            inner.tail.compress_in_place();
            inner.summary.compress_in_place();
        } else {
            let mut input = self.0.input.clone();
            let mut metadata = self.0.metadata.clone();
            let mut tail = self.0.tail.clone();
            let mut summary = self.0.summary.clone();
            // Bitwise `|` avoids short-circuiting so every field is compressed in one pass.
            let changed = input.compress_in_place()
                | metadata.compress_in_place()
                | tail.compress_in_place()
                | summary.compress_in_place();
            if changed {
                self.0 = Arc::new(ToolPayloadInner { summary, input, metadata, tail });
            }
        }
    }

    /// Materializes `input` as a `serde_json::Value` on demand without pinning it in a cache.
    pub fn input(&self) -> Value {
        self.0.materialize_input()
    }

    /// Materializes `metadata` as a `serde_json::Value` on demand without pinning it in a cache.
    /// Re-attaches `"output"` and `opencode-kit.*` virtual keys; built-in tools' unread wire blobs
    /// documented on [`Self::raw_metadata`] remain omitted, while custom / MCP tool metadata is
    /// returned losslessly.
    pub fn metadata(&self) -> Value {
        self.0.materialize_metadata()
    }

    /// Targeted streaming extraction of `metadata.files[raw_index].patch` without building `Value`.
    pub fn file_patch(&self, raw_index: usize) -> Option<String> {
        self.0.metadata.with_str(|raw| wire_scan::extract_file_patch(raw, raw_index))
    }

    /// Batched streaming extraction of `metadata.files[i].patch` for each index in `raw_indices`,
    /// decompressing and scanning `metadata` once. Unsorted or duplicate indices are accepted and
    /// returned in the caller's original order.
    pub fn file_patches_for(&self, raw_indices: &[usize]) -> Vec<Option<String>> {
        if raw_indices.is_empty() {
            return Vec::new();
        }
        if let [raw_index] = *raw_indices {
            return vec![self.file_patch(raw_index)];
        }
        if raw_indices.windows(2).all(|w| w[0] < w[1]) {
            let mut out = vec![None; raw_indices.len()];
            self.0.metadata.with_str(|raw| wire_scan::extract_file_patches(raw, raw_indices, &mut out));
            return out;
        }
        let mut order: Vec<usize> = (0..raw_indices.len()).collect();
        order.sort_unstable_by_key(|&i| raw_indices[i]);
        let mut unique = Vec::with_capacity(raw_indices.len());
        for &i in &order {
            let idx = raw_indices[i];
            if unique.last().copied() != Some(idx) {
                unique.push(idx);
            }
        }
        let mut extracted = vec![None; unique.len()];
        self.0.metadata.with_str(|raw| wire_scan::extract_file_patches(raw, &unique, &mut extracted));
        let mut out = vec![None; raw_indices.len()];
        let mut u = 0usize;
        for (k, &orig) in order.iter().enumerate() {
            if order.get(k + 1).is_none_or(|&next| raw_indices[next] != raw_indices[orig]) {
                out[orig] = extracted[u].take();
                u += 1;
            } else {
                out[orig] = extracted[u].clone();
            }
        }
        out
    }

    pub(super) fn write_preview(&self, w: &mut super::preview::W) {
        // Stream compressed fields straight into the wire buffer (and skip decompression when sizing).
        w.cold_str(&self.0.input);
        w.cold_str(&self.0.metadata);
        w.opt_cold_str(self.0.tail.content_output());
        w.opt_cold_str(self.0.tail.meta_output());
        w.os(self.0.tail.wire_error());
        w.oi(self.0.wire_ran());
    }

    #[allow(clippy::too_many_arguments)]
    fn rebuild_metadata(
        &mut self,
        name: &str,
        meta_raw: &str,
        content_out: Option<Box<str>>,
        meta_out: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
        keep_meta_out: bool,
        compress: bool,
    ) {
        let mut input = self.0.input.clone();
        if compress {
            input.compress_in_place();
        }
        let inner = wire_scan::scan_metadata_with_input(
            name,
            input,
            self.0.summary.input.clone(),
            meta_raw,
            content_out.as_deref(),
            meta_out,
            error,
            ran,
            keep_meta_out,
            compress,
        );
        *self = Self(Arc::new(inner));
    }

    /// Mutates `metadata` without re-parsing or re-scanning `input`.
    pub fn update_metadata(&mut self, f: impl FnOnce(&mut Value)) {
        let mut meta = self.metadata();
        f(&mut meta);
        self.rebuild_metadata("", &json_or_null(&meta), None, None, None, None, true, false);
    }

    pub(super) fn set_called(&mut self, name: &str, new_input: &Value, now: i64) {
        let prev_meta = self.0.metadata.clone();
        let meta_cow = prev_meta.as_cow();
        let content_out = self
            .0
            .tail
            .content_output()
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let meta_out = self
            .0
            .tail
            .meta_output()
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let wire_error = self.0.tail.wire_error().map(Box::from);
        *self = Self::from_preview_settled(
            name,
            &json_or_null(new_input),
            &meta_cow,
            content_out,
            meta_out,
            wire_error,
            Some(now),
            false,
        );
    }

    /// SSE `session.tool.progress` hot path: scans only the incoming `new_meta`, reusing the
    /// existing `input` slice, `InputScanResult`, and `opencode-kit.*` virtual fields while
    /// preserving any streamed `"output"` even if `content_output` was already set.
    /// Never compresses while running so streaming deltas pay zero compression overhead.
    pub(super) fn replace_metadata(&mut self, name: &str, new_meta: &Value) {
        self.replace_metadata_raw(name, &json_or_null(new_meta));
    }

    /// Zero-DOM SSE `session.tool.progress` hot path: scans raw JSON object `meta_raw` directly
    /// without parsing a `serde_json::Value` tree or re-serializing via `json_or_null`.
    pub(super) fn replace_metadata_raw(&mut self, name: &str, meta_raw: &str) {
        let content_out = self
            .0
            .tail
            .content_output()
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let err = self.0.summary.error().map(Box::from);
        let ran = self.0.summary.ran();
        self.rebuild_metadata(name, meta_raw, content_out, None, err, ran, true, false);
    }

    pub(super) fn finish_call(
        &mut self,
        name: &str,
        new_meta: Option<&Value>,
        err: Option<&Value>,
        content: &Value,
    ) {
        let err_box = err
            .and_then(|e| e["message"].as_str().or_else(|| e.as_str()))
            .map(Box::from)
            .or_else(|| self.0.summary.error().map(Box::from));
        let content_out = extract_tool_output(content).or_else(|| {
            self.0
                .tail
                .content_output()
                .map(|c| c.as_cow().into_owned().into_boxed_str())
        });
        let ran = self.0.summary.ran();
        match new_meta {
            Some(nm) => self.rebuild_metadata(name, &json_or_null(nm), content_out, None, err_box, ran, false, true),
            None => {
                let prev_meta = self.0.metadata.clone();
                let prev_meta_cow = prev_meta.as_cow();
                let prev_meta_out = self
                    .0
                    .tail
                    .meta_output()
                    .map(|c| c.as_cow().into_owned().into_boxed_str());
                self.rebuild_metadata(name, &prev_meta_cow, content_out, prev_meta_out, err_box, ran, false, true);
            }
        }
    }
}

/// The `metadata` of a call that failed with `message`, for a failed call made up to show an
/// error card.
pub fn tool_error_metadata(message: &str) -> Value {
    json!({ TOOL_ERROR: message })
}

pub(super) fn extract_tool_output(content: &Value) -> Option<Box<str>> {
    let texts: Vec<&str> = content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["type"] == "text")
        .filter_map(|c| c["text"].as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n").into_boxed_str())
}

/// A `shell` message (`SessionMessageShell`) as the one-call step Desktop's
/// `SessionShellMessage` renders.
pub(super) fn shell_step(id: &str, m: &Value) -> super::Assistant {
    let status_str = m["status"].as_str().unwrap_or("running");
    let mut metadata = json!({
        "shellID": m["shellID"],
        "status": status_str,
        "exit": m["exit"],
        "truncated": m["output"]["truncated"],
        "output": m["output"]["output"].as_str().unwrap_or(""),
        SHELL_MESSAGE: true,
    });
    if status_str == "timeout" {
        metadata["timeout"] = true.into();
    }
    let input = json!({ "command": m["command"].as_str().unwrap_or("") });
    let status = if status_str == "running" { ToolStatus::Running } else { ToolStatus::Completed };
    let settled = status != ToolStatus::Running;
    let payload = ToolPayload::from_values_settled("shell", &input, &metadata, None, None, None, settled);
    super::Assistant {
        id: id.to_owned(),
        completed: super::OptTimestamp::from_option(m["time"]["completed"].as_i64()),
        created: m["time"]["created"].as_i64().unwrap_or(0),
        parts: vec![super::Part::tool(id, "shell", status, Vec::new(), payload)].into(),
        ..Default::default()
    }
}

fn object(metadata: &mut Value) -> &mut Value {
    if !metadata.is_object() {
        *metadata = Value::Object(Default::default());
    }
    metadata
}
