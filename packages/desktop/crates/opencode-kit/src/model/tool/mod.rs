//! Tool-call payload storage (`ToolPayload`: compact raw JSON + pre-extracted [`ToolSummary`],
//! materializing `serde_json::Value` on demand without retaining parsed `Value` caches) and
//! OpenCode metadata conventions (`opencode-kit.error`, `opencode-kit.ran`, `opencode-kit.output`,
//! `opencode-kit.shellMessage`).

pub(crate) mod calls_scan;
pub mod codemode;
mod input;
pub mod summary;
pub(crate) mod wire_scan;

use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value, json};

use super::ToolStatus;
pub use codemode::{
    CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, CollapsedCallStatus, CollapsedCallSummary,
    ExecuteGroupFacts, ExecuteScriptCounts, ExecuteSummary, FLATTEN_THRESHOLD, current_tool_name,
    normalize_codemode_tool_name, split_tool_namespace,
};
use codemode::{is_shared_raw_json, shared_raw_json};
pub use summary::{
    CustomInputSummary, FileChangeStatus, InputScanResult, JobIdField, ToolDiagnosticSummary,
    ToolFileSummary, ToolSummary, is_chainable_patch, one_line_prefix,
};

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
    pub(crate) input: Arc<str>,
    pub(crate) metadata: Arc<str>,
    pub(crate) content_output: Option<Box<str>>,
    pub(crate) meta_output: Option<Box<str>>,
    pub(crate) wire_error: Option<Box<str>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ToolPayloadInner>() <= 192);

impl ToolPayloadInner {
    #[inline]
    fn wire_ran(&self) -> Option<i64> {
        self.summary.has_wire_ran().then(|| self.summary.ran()).flatten()
    }

    fn materialize_input(&self) -> Value {
        crate::json::from_str(&self.input).unwrap_or(Value::Null)
    }

    fn materialize_metadata(&self) -> Value {
        let mut m = crate::json::from_str(&self.metadata).unwrap_or(Value::Null);
        if let Some(err) = self.wire_error.as_deref() {
            object(&mut m)[TOOL_ERROR] = Value::String(err.to_owned());
        }
        if let Some(out) = self.content_output.as_deref() {
            object(&mut m)[TOOL_OUTPUT] = Value::String(out.to_owned());
        }
        if let Some(out) = self.meta_output.as_deref() {
            object(&mut m)["output"] = Value::String(out.to_owned());
        } else if self.content_output.is_some()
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

/// Read-only export-time byte attribution for one [`ToolPayload`] visit.
///
/// Separates unique tool-result output string bytes (`content_output` + `meta_output`) from
/// structural/summary/input/metadata/error overhead, deduplicating shared `Arc<ToolPayloadInner>`
/// and `Arc<str>` allocations without hashing or inspecting output text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolPayloadBytes {
    /// `true` when this `Arc<ToolPayloadInner>` was already visited in `seen`.
    pub shared: bool,
    /// Unique heap bytes of `content_output` + `meta_output` (`0` when `shared`).
    pub output_bytes: usize,
    /// Unique heap bytes of `ToolPayloadInner` + `ToolSummary` + `input` + `metadata` + `wire_error` (`0` when `shared`).
    pub other_bytes: usize,
    /// Logical byte length of `content_output` + `meta_output` on this visit (even when `shared`,
    /// for unique-vs-total reference diagnostics — never added into heap byte totals).
    pub total_output_bytes: usize,
    /// Whether non-empty `content_output` is present on this payload.
    pub has_content_output: bool,
    /// Whether non-empty `meta_output` is present on this payload.
    pub has_meta_output: bool,
}

/// Shareable (`Arc`-backed) tool payload holding a pre-extracted [`ToolSummary`] alongside compact
/// raw JSON slices (`"output"` stored once and spliced out of `metadata`). Keeping transcripts
/// packed as raw slices without retained `Value` trees cuts collapsed heap while keeping every
/// open tab resident for instant switching.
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
            && a.wire_error == b.wire_error
            && a.wire_ran() == b.wire_ran()
            && a.content_output == b.content_output
            && a.meta_output == b.meta_output
    }
}

fn json_or_null(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

impl ToolPayload {
    pub fn new(name: &str, input: Value, metadata: Value) -> Self {
        Self::from_values(name, &input, &metadata, None, None, None)
    }

    pub(super) fn from_values(
        name: &str,
        input: &Value,
        metadata: &Value,
        content_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) -> Self {
        Self::from_preview(name, &json_or_null(input), &json_or_null(metadata), content_output, None, error, ran)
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
        let in_scan = calls_scan::scan_input_json(name, input_raw);
        let keep_meta_out = meta_output.is_some();
        let inner = wire_scan::scan_metadata_with_input(
            shared_raw_json(input_raw),
            in_scan,
            metadata_raw,
            content_output,
            meta_output,
            error,
            ran,
            keep_meta_out,
        );
        Self(Arc::new(inner))
    }

    pub fn from_synthetic(
        call: &CollapsedCallSummary,
        parent_id: &str,
        call_error: Option<String>,
    ) -> Self {
        let mut meta = if call.status == CollapsedCallStatus::Completed
            && let Some(raw) = call.metadata.as_deref()
            && let Ok(Value::Object(map)) = crate::json::from_str::<Value>(raw)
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
            Arc::clone(&call.norm_input),
            call.input_summary.clone(),
            &meta_raw,
            None,
            None,
            wire_error,
            None,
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

    pub fn output(&self, status: &ToolStatus) -> Option<&str> {
        match status {
            ToolStatus::Running => self.0.meta_output.as_deref(),
            _ => self.0.content_output.as_deref().or(self.0.meta_output.as_deref()),
        }
    }

    /// Raw stored metadata JSON slice (`"output"` spliced out).
    #[inline]
    pub fn raw_metadata(&self) -> &str {
        &self.0.metadata
    }

    /// Approximate heap bytes retained by this payload's inline summary, boxed cold summary
    /// variants, raw JSON slices, and output/error strings.
    #[inline]
    pub fn retained_bytes(&self) -> usize {
        let i = &self.0;
        let input_len = if is_shared_raw_json(&i.input) { 0 } else { i.input.len() };
        let meta_len = if is_shared_raw_json(&i.metadata) { 0 } else { i.metadata.len() };
        std::mem::size_of::<ToolPayloadInner>()
            .saturating_add(i.summary.boxed_bytes())
            .saturating_add(input_len)
            .saturating_add(meta_len)
            .saturating_add(i.content_output.as_deref().map_or(0, str::len))
            .saturating_add(i.meta_output.as_deref().map_or(0, str::len))
            .saturating_add(i.wire_error.as_deref().map_or(0, str::len))
    }

    /// Full export-time heap bytes owned by this payload (including every owned `Box<str>`,
    /// `Vec`, `ExecuteSummary`, and `CollapsedCallSummary` slice inside `ToolSummary`), skipping
    /// shared global `"{}"` / `"null"` input and metadata singletons so breakdown export never
    /// over-counts.
    pub fn heap_bytes(&self) -> usize {
        let i = &self.0;
        let input_len = if is_shared_raw_json(&i.input) { 0 } else { i.input.len() };
        let meta_len = if is_shared_raw_json(&i.metadata) { 0 } else { i.metadata.len() };
        std::mem::size_of::<ToolPayloadInner>()
            .saturating_add(i.summary.heap_bytes())
            .saturating_add(input_len)
            .saturating_add(meta_len)
            .saturating_add(i.content_output.as_deref().map_or(0, str::len))
            .saturating_add(i.meta_output.as_deref().map_or(0, str::len))
            .saturating_add(i.wire_error.as_deref().map_or(0, str::len))
    }

    /// Export-time read-only attribution of this payload's heap bytes, deduplicating shared
    /// `Arc<ToolPayloadInner>` and `Arc<str>` allocations through `seen` without hashing or
    /// reading output contents.
    pub fn attributed_bytes(&self, seen: &mut std::collections::HashSet<usize>) -> ToolPayloadBytes {
        let i = &self.0;
        let content_len = i.content_output.as_deref().map_or(0, str::len);
        let meta_len = i.meta_output.as_deref().map_or(0, str::len);
        let total_output_bytes = content_len.saturating_add(meta_len);
        let has_content_output = content_len > 0;
        let has_meta_output = meta_len > 0;
        if !seen.insert(Arc::as_ptr(&self.0) as usize) {
            return ToolPayloadBytes {
                shared: true,
                output_bytes: 0,
                other_bytes: 0,
                total_output_bytes,
                has_content_output,
                has_meta_output,
            };
        }
        let arc_str_bytes = |arc: &Arc<str>, seen: &mut std::collections::HashSet<usize>| {
            if arc.is_empty() || is_shared_raw_json(arc) {
                0
            } else if seen.insert(Arc::as_ptr(arc).cast::<()>() as usize) {
                arc.len()
            } else {
                0
            }
        };
        let input_len = arc_str_bytes(&i.input, seen);
        let meta_len_raw = arc_str_bytes(&i.metadata, seen);
        let other_bytes = std::mem::size_of::<ToolPayloadInner>()
            .saturating_add(i.summary.heap_bytes_dedup(Some(seen)))
            .saturating_add(input_len)
            .saturating_add(meta_len_raw)
            .saturating_add(i.wire_error.as_deref().map_or(0, str::len));
        ToolPayloadBytes {
            shared: false,
            output_bytes: total_output_bytes,
            other_bytes,
            total_output_bytes,
            has_content_output,
            has_meta_output,
        }
    }

    /// Materializes `input` as a `serde_json::Value` on demand without pinning it in a cache.
    pub fn input(&self) -> Value {
        self.0.materialize_input()
    }

    /// Materializes `metadata` as a `serde_json::Value` on demand without pinning it in a cache.
    pub fn metadata(&self) -> Value {
        self.0.materialize_metadata()
    }

    /// Targeted streaming extraction of `metadata.files[raw_index].patch` without building `Value`.
    pub fn file_patch(&self, raw_index: usize) -> Option<String> {
        wire_scan::extract_file_patch(&self.0.metadata, raw_index)
    }

    pub(super) fn write_preview(&self, w: &mut super::preview::W) {
        w.s(&self.0.input);
        w.s(&self.0.metadata);
        w.os(self.0.content_output.as_deref());
        w.os(self.0.meta_output.as_deref());
        w.os(self.0.wire_error.as_deref());
        w.oi(self.0.wire_ran());
    }

    fn rebuild_metadata(
        &mut self,
        meta_raw: &str,
        content_out: Option<Box<str>>,
        meta_out: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
        keep_meta_out: bool,
    ) {
        let inner = wire_scan::scan_metadata_with_input(
            Arc::clone(&self.0.input),
            self.0.summary.input.clone(),
            meta_raw,
            content_out,
            meta_out,
            error,
            ran,
            keep_meta_out,
        );
        *self = Self(Arc::new(inner));
    }

    /// Mutates `metadata` without re-parsing or re-scanning `input`.
    pub fn update_metadata(&mut self, f: impl FnOnce(&mut Value)) {
        let mut meta = self.metadata();
        f(&mut meta);
        self.rebuild_metadata(&json_or_null(&meta), None, None, None, None, true);
    }

    pub(super) fn set_called(&mut self, name: &str, new_input: &Value, now: i64) {
        *self = Self::from_preview(
            name,
            &json_or_null(new_input),
            &self.0.metadata,
            self.0.content_output.clone(),
            self.0.meta_output.clone(),
            self.0.wire_error.clone(),
            Some(now),
        );
    }

    /// SSE `session.tool.progress` hot path: scans only the incoming `new_meta`, reusing the
    /// existing `input` slice, `InputScanResult`, and `opencode-kit.*` virtual fields while
    /// preserving any streamed `"output"` even if `content_output` was already set.
    pub(super) fn replace_metadata(&mut self, new_meta: &Value) {
        let content_out = self.0.content_output.clone();
        let err = self.0.summary.error().map(Box::from);
        let ran = self.0.summary.ran();
        self.rebuild_metadata(&json_or_null(new_meta), content_out, None, err, ran, true);
    }

    pub(super) fn finish_call(
        &mut self,
        new_meta: Option<&Value>,
        err: Option<&Value>,
        content: &Value,
    ) {
        let err_box = err
            .and_then(|e| e["message"].as_str().or_else(|| e.as_str()))
            .map(Box::from)
            .or_else(|| self.0.summary.error().map(Box::from));
        let content_out = extract_tool_output(content).or_else(|| self.0.content_output.clone());
        let ran = self.0.summary.ran();
        match new_meta {
            Some(nm) => self.rebuild_metadata(&json_or_null(nm), content_out, None, err_box, ran, false),
            None => {
                let (prev_meta, prev_meta_out) = (Arc::clone(&self.0.metadata), self.0.meta_output.clone());
                self.rebuild_metadata(&prev_meta, content_out, prev_meta_out, err_box, ran, false);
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
    let payload = ToolPayload::new("shell", input, metadata);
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